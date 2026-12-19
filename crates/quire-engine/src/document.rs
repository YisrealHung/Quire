use crate::crypto::StandardDecryptor;
use crate::diagnostics::{DiagnosticCategory, PageDiagnostics};
use crate::error::{PdfError, Result};
use crate::filters::decode_stream;
use crate::font::ResolvedFont;
use crate::lexer::{Lexer, Token};
use crate::object::{ObjRef, PdfDict, PdfObject};
use crate::parser::{parse_indirect_object, parse_object};
use crate::xref::{XRefEntry, XRefKind, XRefTable, parse_xref};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, RwLock};

const MAX_RESOLVE_DEPTH: usize = 32;

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    pub fn width(&self) -> f32 {
        (self.x1 - self.x0).abs()
    }

    pub fn height(&self) -> f32 {
        (self.y1 - self.y0).abs()
    }

    pub fn from_objects(objs: &[PdfObject]) -> Option<Self> {
        if objs.len() < 4 {
            return None;
        }
        let a = objs[0].as_f64()? as f32;
        let b = objs[1].as_f64()? as f32;
        let c = objs[2].as_f64()? as f32;
        let d = objs[3].as_f64()? as f32;
        Some(Rect {
            x0: a.min(c),
            y0: b.min(d),
            x1: a.max(c),
            y1: b.max(d),
        })
    }
}

#[derive(Clone, Debug)]
pub struct PageInfo {
    pub index: usize,
    pub obj_ref: Option<ObjRef>,
    pub media_box: Rect,
    pub crop_box: Option<Rect>,
    pub rotate: i32,
    pub resources: PdfDict,
    pub contents: Option<PdfObject>,
    pub annots: Vec<PdfObject>,
}

pub struct PdfDocument {
    data: Arc<Vec<u8>>,
    pub version: String,
    pub xref: XRefTable,
    decryptor: Option<StandardDecryptor>,
    encrypt_obj_ref: Option<ObjRef>,
    obj_stm_cache: RwLock<HashMap<u32, Vec<(u32, PdfObject)>>>,
    font_cache: RwLock<HashMap<ObjRef, Arc<ResolvedFont>>>,
    pages: Vec<PageInfo>,
}

impl PdfDocument {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_password(path, b"")
    }

    pub fn open_with_password(path: impl AsRef<Path>, password: &[u8]) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes_with_password(bytes, password)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::from_bytes_with_password(bytes, b"")
    }

    pub fn from_bytes_with_password(bytes: Vec<u8>, password: &[u8]) -> Result<Self> {
        let version = parse_header_version(&bytes)?;
        let xref = parse_xref(&bytes)?;
        let mut doc = Self {
            data: Arc::new(bytes),
            version,
            xref,
            decryptor: None,
            encrypt_obj_ref: None,
            obj_stm_cache: RwLock::new(HashMap::new()),
            font_cache: RwLock::new(HashMap::new()),
            pages: Vec::new(),
        };

        if let Some(enc_entry) = doc.xref.trailer.get("Encrypt").cloned() {
            doc.encrypt_obj_ref = enc_entry.as_ref();
            if let Ok(enc_obj) = doc.resolve(&enc_entry)
                && let Some(enc_dict) = enc_obj.as_dict()
            {
                let file_id0 = doc
                    .xref
                    .trailer
                    .get("ID")
                    .and_then(|id_obj| doc.resolve(id_obj).ok())
                    .and_then(|id_val| {
                        id_val
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(PdfObject::as_bytes)
                            .map(|b| b.to_vec())
                    })
                    .unwrap_or_default();
                doc.decryptor =
                    StandardDecryptor::from_encrypt_dict(enc_dict, &file_id0, password);
            }
        }

        let pages = doc.collect_pages()?;
        doc.pages = pages;
        Ok(doc)
    }

    pub fn xref_kind(&self) -> XRefKind {
        self.xref.kind
    }

    pub fn is_encrypted(&self) -> bool {
        self.xref.trailer.contains_key("Encrypt")
    }

    pub fn is_decrypted(&self) -> bool {
        self.decryptor.is_some()
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn pages(&self) -> &[PageInfo] {
        &self.pages
    }

    pub fn page(&self, page_index: usize) -> Result<&PageInfo> {
        self.pages.get(page_index).ok_or(PdfError::PageOutOfRange {
            page: page_index,
            total: self.pages.len(),
        })
    }

    pub fn resolve(&self, obj: &PdfObject) -> Result<PdfObject> {
        self.resolve_depth(obj, 0)
    }

    pub fn resolve_ref(&self, obj_ref: ObjRef) -> Result<PdfObject> {
        self.resolve_ref_depth(obj_ref, 0)
    }

    fn resolve_depth(&self, obj: &PdfObject, depth: usize) -> Result<PdfObject> {
        if depth > MAX_RESOLVE_DEPTH {
            return Err(PdfError::RecursionLimit);
        }
        match obj {
            PdfObject::Reference(r) => self.resolve_ref_depth(*r, depth + 1),
            other => Ok(other.clone()),
        }
    }

    fn resolve_ref_depth(&self, obj_ref: ObjRef, depth: usize) -> Result<PdfObject> {
        if depth > MAX_RESOLVE_DEPTH {
            return Err(PdfError::RecursionLimit);
        }
        let entry = self
            .xref
            .entries
            .get(&obj_ref.num)
            .ok_or(PdfError::ObjectNotFound(obj_ref))?;

        match *entry {
            XRefEntry::Free => Err(PdfError::ObjectNotFound(obj_ref)),
            XRefEntry::InUse { offset, .. } => {
                let (found_ref, mut obj) = parse_indirect_object(&self.data, offset)?;
                if let Some(ref dec) = self.decryptor
                    && Some(found_ref) != self.encrypt_obj_ref
                {
                    dec.decrypt_object(&mut obj, found_ref);
                }
                Ok(obj)
            }
            XRefEntry::Compressed { obj_stm_num, index } => {
                self.resolve_compressed_object(obj_stm_num, obj_ref.num, index)
            }
        }
    }

    fn resolve_compressed_object(
        &self,
        obj_stm_num: u32,
        target_num: u32,
        index: usize,
    ) -> Result<PdfObject> {
        if let Ok(cache) = self.obj_stm_cache.read()
            && let Some(items) = cache.get(&obj_stm_num)
        {
            if let Some((num, obj)) = items.get(index)
                && *num == target_num
            {
                return Ok(obj.clone());
            }
            if let Some((_, obj)) = items.iter().find(|(n, _)| *n == target_num) {
                return Ok(obj.clone());
            }
        }

        let stm_obj = self.resolve_ref_depth(
            ObjRef {
                num: obj_stm_num,
                generation: 0,
            },
            1,
        )?;
        let stream = stm_obj
            .as_stream()
            .ok_or_else(|| PdfError::InvalidXRef(format!("object {obj_stm_num} is not an /ObjStm")))?;

        let n = stream
            .dict
            .get("N")
            .and_then(PdfObject::as_i64)
            .unwrap_or(0)
            .max(0) as usize;
        let first = stream
            .dict
            .get("First")
            .and_then(PdfObject::as_i64)
            .unwrap_or(0)
            .max(0) as usize;

        let decoded = decode_stream(stream)?;
        let mut header_lexer = Lexer::new(&decoded[..first.min(decoded.len())]);
        let mut header = Vec::with_capacity(n);
        for _ in 0..n {
            let (Token::Integer(num), Token::Integer(rel_off)) =
                (header_lexer.next_token()?, header_lexer.next_token()?)
            else {
                break;
            };
            if num >= 0 && rel_off >= 0 {
                header.push((num as u32, rel_off as usize));
            }
        }

        let mut items = Vec::with_capacity(header.len());
        for (obj_num, rel_off) in header {
            let abs_off = first.saturating_add(rel_off);
            if abs_off >= decoded.len() {
                continue;
            }
            let mut obj_lexer = Lexer::new_at(&decoded, abs_off);
            if let Ok(obj) = parse_object(&mut obj_lexer) {
                items.push((obj_num, obj));
            }
        }

        let found = items
            .get(index)
            .filter(|(num, _)| *num == target_num)
            .or_else(|| items.iter().find(|(num, _)| *num == target_num))
            .map(|(_, obj)| obj.clone());

        if let Ok(mut cache) = self.obj_stm_cache.write() {
            cache.insert(obj_stm_num, items);
        }

        found.ok_or(PdfError::ObjectNotFound(ObjRef {
            num: target_num,
            generation: 0,
        }))
    }

    fn collect_pages(&self) -> Result<Vec<PageInfo>> {
        let root_ref = self
            .xref
            .trailer
            .get("Root")
            .ok_or_else(|| PdfError::InvalidXRef("missing /Root".to_string()))?;
        let root = self.resolve(root_ref)?;
        let root_dict = root
            .as_dict()
            .ok_or_else(|| PdfError::InvalidXRef("/Root is not a dictionary".to_string()))?;
        let pages_entry = root_dict
            .get("Pages")
            .ok_or_else(|| PdfError::InvalidXRef("Catalog missing /Pages".to_string()))?;

        let mut pages = Vec::new();
        let mut visited = HashSet::new();
        let default_media = Rect {
            x0: 0.0,
            y0: 0.0,
            x1: 612.0,
            y1: 792.0,
        };
        let inherited = InheritedPageAttrs {
            media_box: Some(default_media),
            crop_box: None,
            rotate: 0,
            resources: PdfDict::new(),
        };

        self.walk_page_node(pages_entry, &inherited, &mut visited, &mut pages)?;
        Ok(pages)
    }

    fn walk_page_node(
        &self,
        node_obj: &PdfObject,
        inherited: &InheritedPageAttrs,
        visited: &mut HashSet<ObjRef>,
        out: &mut Vec<PageInfo>,
    ) -> Result<()> {
        let obj_ref = node_obj.as_ref();
        if let Some(r) = obj_ref
            && !visited.insert(r)
        {
            return Ok(());
        }

        let resolved = self.resolve(node_obj)?;
        let dict = match resolved.as_dict() {
            Some(d) => d,
            None => return Ok(()),
        };

        let mut attrs = inherited.clone();
        if let Some(mb_obj) = dict.get("MediaBox")
            && let Ok(mb_res) = self.resolve(mb_obj)
            && let Some(arr) = mb_res.as_array()
            && let Some(rect) = Rect::from_objects(arr)
        {
            attrs.media_box = Some(rect);
        }
        if let Some(cb_obj) = dict.get("CropBox")
            && let Ok(cb_res) = self.resolve(cb_obj)
            && let Some(arr) = cb_res.as_array()
            && let Some(rect) = Rect::from_objects(arr)
        {
            attrs.crop_box = Some(rect);
        }
        if let Some(rot_obj) = dict.get("Rotate")
            && let Ok(rot_res) = self.resolve(rot_obj)
            && let Some(rot) = rot_res.as_i64()
        {
            attrs.rotate = rot.rem_euclid(360) as i32;
        }
        if let Some(res_obj) = dict.get("Resources")
            && let Ok(res_val) = self.resolve(res_obj)
            && let Some(res_dict) = res_val.as_dict()
        {
            for (k, v) in res_dict {
                attrs.resources.insert(k.clone(), v.clone());
            }
        }

        let node_type = dict.get("Type").and_then(PdfObject::as_name);
        match node_type {
            Some("Pages") => {
                if let Some(kids_obj) = dict.get("Kids") {
                    let kids_val = self.resolve(kids_obj)?;
                    if let Some(kids) = kids_val.as_array() {
                        for kid in kids {
                            self.walk_page_node(kid, &attrs, visited, out)?;
                        }
                    }
                }
            }
            Some("Page") => {
                let page_index = out.len();
                let annots = dict
                    .get("Annots")
                    .and_then(|o| self.resolve(o).ok())
                    .and_then(|o| o.as_array().map(|a| a.to_vec()))
                    .unwrap_or_default();
                out.push(PageInfo {
                    index: page_index,
                    obj_ref,
                    media_box: attrs.media_box.unwrap_or(Rect {
                        x0: 0.0,
                        y0: 0.0,
                        x1: 612.0,
                        y1: 792.0,
                    }),
                    crop_box: attrs.crop_box,
                    rotate: attrs.rotate,
                    resources: attrs.resources,
                    contents: dict.get("Contents").cloned(),
                    annots,
                });
            }
            _ => {
                // Tolerate nodes missing /Type by checking for /Kids vs leaf.
                if let Some(kids_obj) = dict.get("Kids") {
                    let kids_val = self.resolve(kids_obj)?;
                    if let Some(kids) = kids_val.as_array() {
                        for kid in kids {
                            self.walk_page_node(kid, &attrs, visited, out)?;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    pub fn page_content_bytes(
        &self,
        page_index: usize,
        diag: &mut PageDiagnostics,
    ) -> Result<Vec<u8>> {
        let page = self.page(page_index)?;
        let Some(ref contents) = page.contents else {
            return Ok(Vec::new());
        };

        let resolved = self.resolve(contents)?;
        let stream_objs: Vec<PdfObject> = match resolved {
            PdfObject::Stream(_) => vec![resolved],
            PdfObject::Array(arr) => {
                let mut list = Vec::with_capacity(arr.len());
                for item in arr {
                    match self.resolve(&item) {
                        Ok(o) => list.push(o),
                        Err(e) => diag.warn(format!("failed to resolve content stream item: {e}")),
                    }
                }
                list
            }
            other => {
                diag.warn(format!("unexpected /Contents object type: {other}"));
                return Ok(Vec::new());
            }
        };

        let mut combined = Vec::new();
        for (idx, obj) in stream_objs.iter().enumerate() {
            let Some(stream) = obj.as_stream() else {
                diag.warn(format!("content stream item #{idx} is not a stream"));
                continue;
            };
            match decode_stream(stream) {
                Ok(bytes) => {
                    if !combined.is_empty() {
                        combined.push(b' ');
                    }
                    combined.extend_from_slice(&bytes);
                }
                Err(PdfError::UnsupportedFeature { category, name }) if category == "Filter" => {
                    diag.record_unsupported(DiagnosticCategory::Filter, name);
                }
                Err(e) => {
                    diag.warn(format!("failed to decode content stream #{idx}: {e}"));
                }
            }
        }

        Ok(combined)
    }

    pub fn resolve_font(&self, obj: &PdfObject) -> Option<Arc<ResolvedFont>> {
        if let Some(obj_ref) = obj.as_ref()
            && let Ok(cache) = self.font_cache.read()
            && let Some(cached) = cache.get(&obj_ref)
        {
            return Some(Arc::clone(cached));
        }

        let resolved = self.resolve(obj).ok()?;
        let dict = resolved.as_dict()?;
        let font = Arc::new(ResolvedFont::from_pdf_dict(self, dict)?);

        if let Some(obj_ref) = obj.as_ref()
            && let Ok(mut cache) = self.font_cache.write()
        {
            cache.insert(obj_ref, Arc::clone(&font));
        }
        Some(font)
    }

    /// Scans page `/Resources` for unsupported fonts, XObjects, and color spaces.
    pub fn inspect_page_resources(&self, page_index: usize, diag: &mut PageDiagnostics) {
        if self.is_encrypted() && !self.is_decrypted() {
            diag.record_unsupported(DiagnosticCategory::Other, "Encrypt");
            diag.warn(
                "Document contains /Encrypt dictionary (encrypted content is not decrypted)",
            );
        }

        let Ok(page) = self.page(page_index) else {
            return;
        };

        // /Font — supports TrueType, Type0, Type1, MMType1, and Type3
        if let Some(fonts_obj) = page.resources.get("Font")
            && let Ok(fonts_val) = self.resolve(fonts_obj)
            && let Some(fonts_dict) = fonts_val.as_dict()
        {
            for font_val in fonts_dict.values() {
                if let Ok(resolved) = self.resolve(font_val)
                    && let Some(fd) = resolved.as_dict()
                {
                    let subtype = fd
                        .get("Subtype")
                        .and_then(PdfObject::as_name)
                        .unwrap_or("Unknown");
                    if !matches!(subtype, "TrueType" | "Type0" | "Type1" | "MMType1" | "Type3") {
                        diag.record_unsupported(DiagnosticCategory::FontSubtype, subtype);
                    }
                }
            }
        }

        // /XObject — Phase 4 supports Form and Image XObjects
        if let Some(xobj_obj) = page.resources.get("XObject")
            && let Ok(xobj_val) = self.resolve(xobj_obj)
            && let Some(xobj_dict) = xobj_val.as_dict()
        {
            for xo_val in xobj_dict.values() {
                if let Ok(resolved) = self.resolve(xo_val)
                    && let Some(xd) = resolved.as_dict()
                {
                    let subtype = xd
                        .get("Subtype")
                        .and_then(PdfObject::as_name)
                        .unwrap_or("Unknown");
                    if !matches!(subtype, "Form" | "Image") {
                        diag.record_unsupported(DiagnosticCategory::XObjectSubtype, subtype);
                    }
                }
            }
        }

        // /ColorSpace
        if let Some(cs_obj) = page.resources.get("ColorSpace")
            && let Ok(cs_val) = self.resolve(cs_obj)
            && let Some(cs_dict) = cs_val.as_dict()
        {
            for cs_entry in cs_dict.values() {
                if let Ok(resolved) = self.resolve(cs_entry) {
                    let name = match &resolved {
                        PdfObject::Name(n) => n.as_str(),
                        PdfObject::Array(a) => a.first().and_then(PdfObject::as_name).unwrap_or("Unknown"),
                        _ => "Unknown",
                    };
                    if !matches!(name, "DeviceGray" | "DeviceRGB" | "DeviceCMYK") {
                        diag.record_unsupported(DiagnosticCategory::ColorSpace, name);
                    }
                }
            }
        }
    }

    pub fn summarize_resources(&self, page_index: usize) -> PageResourceSummary {
        let mut summary = PageResourceSummary::default();
        let Ok(page) = self.page(page_index) else {
            return summary;
        };

        if let Some(fonts_obj) = page.resources.get("Font")
            && let Ok(fonts_val) = self.resolve(fonts_obj)
            && let Some(fonts_dict) = fonts_val.as_dict()
        {
            for (k, v) in fonts_dict {
                let desc = self
                    .resolve(v)
                    .ok()
                    .and_then(|o| {
                        let d = o.as_dict()?;
                        let sub = d.get("Subtype").and_then(PdfObject::as_name).unwrap_or("?");
                        let base = d.get("BaseFont").and_then(PdfObject::as_name).unwrap_or("?");
                        Some(format!("{sub} ({base})"))
                    })
                    .unwrap_or_else(|| "unresolved".to_string());
                summary.fonts.push((k.clone(), desc));
            }
        }

        if let Some(xo_obj) = page.resources.get("XObject")
            && let Ok(xo_val) = self.resolve(xo_obj)
            && let Some(xo_dict) = xo_val.as_dict()
        {
            for (k, v) in xo_dict {
                let desc = self
                    .resolve(v)
                    .ok()
                    .and_then(|o| {
                        let d = o.as_dict()?;
                        let sub = d.get("Subtype").and_then(PdfObject::as_name).unwrap_or("?");
                        Some(sub.to_string())
                    })
                    .unwrap_or_else(|| "unresolved".to_string());
                summary.xobjects.push((k.clone(), desc));
            }
        }

        if let Some(cs_obj) = page.resources.get("ColorSpace")
            && let Ok(cs_val) = self.resolve(cs_obj)
            && let Some(cs_dict) = cs_val.as_dict()
        {
            for (k, v) in cs_dict {
                let desc = self
                    .resolve(v)
                    .ok()
                    .map(|o| match o {
                        PdfObject::Name(n) => n,
                        PdfObject::Array(a) => a
                            .first()
                            .and_then(PdfObject::as_name)
                            .unwrap_or("?")
                            .to_string(),
                        other => other.to_string(),
                    })
                    .unwrap_or_else(|| "unresolved".to_string());
                summary.color_spaces.push((k.clone(), desc));
            }
        }

        summary
    }
}

#[derive(Clone, Debug, Default)]
pub struct PageResourceSummary {
    pub fonts: Vec<(String, String)>,
    pub xobjects: Vec<(String, String)>,
    pub color_spaces: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
struct InheritedPageAttrs {
    media_box: Option<Rect>,
    crop_box: Option<Rect>,
    rotate: i32,
    resources: PdfDict,
}

fn parse_header_version(bytes: &[u8]) -> Result<String> {
    let search_len = bytes.len().min(1024);
    let prefix = &bytes[..search_len];
    let marker = b"%PDF-";
    let start = prefix
        .windows(marker.len())
        .position(|w| w == marker)
        .ok_or(PdfError::InvalidHeader)?;
    let ver_start = start + marker.len();
    let ver_end = bytes[ver_start..]
        .iter()
        .position(|&b| b == b'\r' || b == b'\n' || b == b' ')
        .map(|rel| ver_start + rel)
        .unwrap_or((ver_start + 3).min(bytes.len()));
    Ok(String::from_utf8_lossy(&bytes[ver_start..ver_end]).into_owned())
}
