use crate::cmap::{SingleByteEncoding, ToUnicodeMap};
use crate::content::{ContentOp, parse_content_stream};
use crate::diagnostics::PageDiagnostics;
use crate::document::PdfDocument;
use crate::filters::decode_stream;
use crate::object::{PdfDict, PdfObject};
use encoding_rs::{BIG5, EUC_KR, Encoding, GB18030, SHIFT_JIS};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use tiny_skia::{Path, PathBuilder, Transform};
use ttf_parser::{Face, GlyphId, OutlineBuilder, PlatformId};

pub struct Type3Font {
    pub font_matrix: Transform,
    pub resources: Option<PdfDict>,
    char_proc_refs: HashMap<String, PdfObject>,
    parsed_procs: RwLock<HashMap<String, Option<Arc<Vec<ContentOp>>>>>,
}

impl std::fmt::Debug for Type3Font {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Type3Font")
            .field("font_matrix", &self.font_matrix)
            .field("char_proc_count", &self.char_proc_refs.len())
            .finish()
    }
}

impl Type3Font {
    fn from_pdf_dict(doc: &PdfDocument, dict: &PdfDict) -> Self {
        let font_matrix = dict
            .get("FontMatrix")
            .and_then(|o| doc.resolve(o).ok())
            .and_then(|o| {
                let arr = o.as_array()?;
                if arr.len() >= 6 {
                    Some(Transform::from_row(
                        arr[0].as_f64()? as f32,
                        arr[1].as_f64()? as f32,
                        arr[2].as_f64()? as f32,
                        arr[3].as_f64()? as f32,
                        arr[4].as_f64()? as f32,
                        arr[5].as_f64()? as f32,
                    ))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| Transform::from_row(0.001, 0.0, 0.0, 0.001, 0.0, 0.0));

        let resources = dict
            .get("Resources")
            .and_then(|o| doc.resolve(o).ok())
            .and_then(|o| o.as_dict().cloned());

        let mut char_proc_refs = HashMap::new();
        if let Some(cp_obj) = dict.get("CharProcs")
            && let Ok(cp_val) = doc.resolve(cp_obj)
            && let Some(cp_dict) = cp_val.as_dict()
        {
            for (k, v) in cp_dict {
                char_proc_refs.insert(k.clone(), v.clone());
            }
        }

        Self {
            font_matrix,
            resources,
            char_proc_refs,
            parsed_procs: RwLock::new(HashMap::new()),
        }
    }

    pub fn char_proc_ops(
        &self,
        doc: &PdfDocument,
        glyph_name: &str,
    ) -> Option<Arc<Vec<ContentOp>>> {
        if let Ok(cache) = self.parsed_procs.read()
            && let Some(cached) = cache.get(glyph_name)
        {
            return cached.clone();
        }

        let ops = self
            .char_proc_refs
            .get(glyph_name)
            .and_then(|obj| doc.resolve(obj).ok())
            .and_then(|obj| obj.as_stream().cloned())
            .and_then(|stream| decode_stream(&stream).ok())
            .map(|bytes| {
                let mut diag = PageDiagnostics::new();
                Arc::new(parse_content_stream(&bytes, &mut diag))
            });

        if let Ok(mut cache) = self.parsed_procs.write() {
            cache.insert(glyph_name.to_string(), ops.clone());
        }
        ops
    }
}

#[derive(Clone, Debug)]
enum CidToGidMap {
    Identity,
    Table(Vec<u16>),
}

impl CidToGidMap {
    fn map(&self, cid: u32) -> Option<GlyphId> {
        match self {
            CidToGidMap::Identity => u16::try_from(cid).ok().map(GlyphId),
            CidToGidMap::Table(table) => table.get(cid as usize).copied().map(GlyphId),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TextDecodingMode {
    SingleByte,
    Cid2Byte,
    Mbcs(&'static Encoding),
    Utf16Be,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum CjkHint {
    None,
    ScSerif,
    ScSans,
    TcSerif,
    TcSans,
    Jp,
    Kr,
}

#[derive(Clone, Debug)]
struct FontWidths {
    default_width: f32,
    map: HashMap<u32, f32>,
}

impl FontWidths {
    fn width_for_code(&self, code: u32) -> Option<f32> {
        self.map.get(&code).copied()
    }
}

#[derive(Clone, Debug)]
pub struct GlyphItem {
    pub code: u32,
    pub glyph_id: Option<GlyphId>,
    pub width_1000: f32,
    pub is_space: bool,
}

#[derive(Clone, Debug)]
enum FontFormat {
    Sfnt {
        data: Arc<Vec<u8>>,
        face_index: u32,
    },
    Cff {
        data: Arc<Vec<u8>>,
        /// Maps CID -> GlyphId for CID-keyed CFF fonts (from the CFF charset).
        /// Empty for SID-keyed (non-CID) CFF fonts.
        cid_to_gid: HashMap<u16, GlyphId>,
    },
    Type3,
}

#[derive(Clone, Debug)]
pub struct ResolvedFont {
    pub base_font: String,
    pub subtype: String,
    pub is_cid: bool,
    pub is_embedded: bool,
    pub is_symbolic: bool,
    pub decoding_mode: TextDecodingMode,
    pub units_per_em: f32,
    format: FontFormat,
    encoding: SingleByteEncoding,
    to_unicode: Option<ToUnicodeMap>,
    cid_to_gid: CidToGidMap,
    widths: FontWidths,
    missing_width: f32,
    has_pdf_widths: bool,
    type3: Option<Arc<Type3Font>>,
}

impl ResolvedFont {
    pub fn from_pdf_dict(doc: &PdfDocument, dict: &PdfDict) -> Option<Self> {
        let subtype = dict
            .get("Subtype")
            .and_then(PdfObject::as_name)
            .unwrap_or("Unknown")
            .to_string();
        let base_font = dict
            .get("BaseFont")
            .and_then(PdfObject::as_name)
            .unwrap_or("Helvetica")
            .to_string();

        let to_unicode = dict
            .get("ToUnicode")
            .and_then(|o| doc.resolve(o).ok())
            .and_then(|o| o.as_stream().cloned())
            .and_then(|s| decode_stream(&s).ok())
            .map(|bytes| ToUnicodeMap::parse(&bytes));

        if subtype == "Type0" {
            let desc_obj = dict
                .get("DescendantFonts")
                .and_then(|o| doc.resolve(o).ok())
                .and_then(|o| o.as_array().and_then(|a| a.first().cloned()));
            let desc_dict = desc_obj
                .and_then(|o| doc.resolve(&o).ok())
                .and_then(|o| o.as_dict().cloned())
                .unwrap_or_default();

            let widths = parse_cid_widths(doc, &desc_dict);
            let default_w = widths.default_width;
            let has_pdf_widths = !widths.map.is_empty();
            let cid_to_gid = parse_cid_to_gid_map(doc, &desc_dict);

            let enc_name = dict
                .get("Encoding")
                .and_then(|o| doc.resolve(o).ok())
                .and_then(|o| o.as_name().map(str::to_owned))
                .unwrap_or_default();
            let ordering = desc_dict
                .get("CIDSystemInfo")
                .and_then(|o| doc.resolve(o).ok())
                .and_then(|o| {
                    o.as_dict()?
                        .get("Ordering")
                        .and_then(|x| x.as_bytes().map(|b| String::from_utf8_lossy(b).into_owned()))
                })
                .unwrap_or_default();

            let (decoding_mode, cjk_hint) = detect_type0_encoding(&enc_name, &ordering, &base_font);
            let (format, is_embedded, units_per_em) =
                load_font_data(doc, &desc_dict, &base_font, cjk_hint)?;

            Some(Self {
                base_font,
                subtype,
                is_cid: true,
                is_embedded,
                is_symbolic: false,
                decoding_mode,
                units_per_em,
                format,
                encoding: SingleByteEncoding::win_ansi(),
                to_unicode,
                cid_to_gid,
                widths,
                missing_width: default_w,
                has_pdf_widths,
                type3: None,
            })
        } else if subtype == "Type3" {
            let encoding = SingleByteEncoding::from_pdf_encoding(doc, dict.get("Encoding"));
            let (widths, missing_width) = parse_simple_widths(doc, dict);
            let has_pdf_widths = !widths.map.is_empty();
            let type3 = Arc::new(Type3Font::from_pdf_dict(doc, dict));

            Some(Self {
                base_font,
                subtype,
                is_cid: false,
                is_embedded: true,
                is_symbolic: false,
                decoding_mode: TextDecodingMode::SingleByte,
                units_per_em: 1000.0,
                format: FontFormat::Type3,
                encoding,
                to_unicode,
                cid_to_gid: CidToGidMap::Identity,
                widths,
                missing_width,
                has_pdf_widths,
                type3: Some(type3),
            })
        } else {
            let encoding = SingleByteEncoding::from_pdf_encoding(doc, dict.get("Encoding"));
            let (widths, missing_width) = parse_simple_widths(doc, dict);
            let has_pdf_widths = !widths.map.is_empty();
            let flags = dict
                .get("FontDescriptor")
                .and_then(|o| doc.resolve(o).ok())
                .and_then(|o| o.as_dict()?.get("Flags").and_then(PdfObject::as_i64))
                .unwrap_or(0);
            let is_symbolic = (flags & 4) != 0;

            let cjk_hint = detect_cjk_hint_from_name(&base_font);
            let (format, is_embedded, units_per_em) =
                load_font_data(doc, dict, &base_font, cjk_hint)?;

            let decoding_mode = if !is_embedded {
                match cjk_hint {
                    CjkHint::ScSerif | CjkHint::ScSans => TextDecodingMode::Mbcs(GB18030),
                    CjkHint::TcSerif | CjkHint::TcSans => TextDecodingMode::Mbcs(BIG5),
                    CjkHint::Jp => TextDecodingMode::Mbcs(SHIFT_JIS),
                    CjkHint::Kr => TextDecodingMode::Mbcs(EUC_KR),
                    CjkHint::None => TextDecodingMode::SingleByte,
                }
            } else {
                TextDecodingMode::SingleByte
            };

            Some(Self {
                base_font,
                subtype,
                is_cid: false,
                is_embedded,
                is_symbolic,
                decoding_mode,
                units_per_em,
                format,
                encoding,
                to_unicode,
                cid_to_gid: CidToGidMap::Identity,
                widths,
                missing_width,
                has_pdf_widths,
                type3: None,
            })
        }
    }

    pub fn type3(&self) -> Option<&Type3Font> {
        self.type3.as_deref()
    }

    pub fn type3_glyph_name(&self, code: u8) -> Option<String> {
        self.encoding.code_to_glyph_name_or_default(code)
    }

    pub fn raw_width_for_code(&self, code: u32) -> Option<f32> {
        self.widths.width_for_code(code)
    }

    pub fn decode_text(&self, bytes: &[u8]) -> Vec<GlyphItem> {
        if let FontFormat::Cff {
            data,
            cid_to_gid: cff_cid_map,
        } = &self.format
        {
            return self.decode_text_cff(bytes, data, cff_cid_map);
        }

        let face = match &self.format {
            FontFormat::Sfnt { data, face_index } => Face::parse(data, *face_index).ok(),
            _ => None,
        };
        let mut items = Vec::new();

        match self.decoding_mode {
            TextDecodingMode::Mbcs(enc) => {
                let (decoded, _, _) = enc.decode(bytes);
                for ch in decoded.chars() {
                    let code = ch as u32;
                    let is_space = ch == ' ';
                    let gid = face
                        .as_ref()
                        .and_then(|f| lookup_unicode_cmap(f, ch).or_else(|| f.glyph_index(ch)));
                    // For non-ASCII wide CJK glyphs in legacy simple fonts whose PDF /Widths are
                    // single-byte 500s, prefer the true font advance so full-width glyphs don't overlap.
                    let width_1000 = if ch.is_ascii() {
                        self.resolve_width(code, gid, face.as_ref())
                    } else if let (Some(g), Some(f)) = (gid, face.as_ref())
                        && let Some(adv) = f.glyph_hor_advance(g)
                    {
                        (adv as f32) * 1000.0 / self.units_per_em.max(1.0)
                    } else {
                        1000.0
                    };
                    items.push(GlyphItem {
                        code,
                        glyph_id: gid,
                        width_1000,
                        is_space,
                    });
                }
            }
            TextDecodingMode::Utf16Be => {
                let mut units = Vec::with_capacity(bytes.len() / 2);
                let mut i = 0;
                while i + 1 < bytes.len() {
                    units.push(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
                    i += 2;
                }
                let decoded = String::from_utf16_lossy(&units);
                for ch in decoded.chars() {
                    let code = ch as u32;
                    let is_space = ch == ' ';
                    let gid = face
                        .as_ref()
                        .and_then(|f| lookup_unicode_cmap(f, ch).or_else(|| f.glyph_index(ch)));
                    let width_1000 = self.resolve_width(code, gid, face.as_ref());
                    items.push(GlyphItem {
                        code,
                        glyph_id: gid,
                        width_1000,
                        is_space,
                    });
                }
            }
            TextDecodingMode::Cid2Byte => {
                let mut i = 0;
                while i + 1 < bytes.len() {
                    let code = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as u32;
                    i += 2;
                    let unicode_ch = self
                        .to_unicode
                        .as_ref()
                        .and_then(|m| m.lookup(code))
                        .and_then(|s| s.chars().next());
                    let is_space = unicode_ch == Some(' ') || code == 0x0020;

                    let gid = face.as_ref().and_then(|f| {
                        if self.is_embedded {
                            if let Some(g) = self.cid_to_gid.map(code)
                                && g.0 != 0
                                && g.0 < f.number_of_glyphs()
                            {
                                return Some(g);
                            }
                            if let Some(ch) = unicode_ch
                                && let Some(g) = f.glyph_index(ch)
                            {
                                return Some(g);
                            }
                            None
                        } else {
                            unicode_ch.and_then(|ch| f.glyph_index(ch))
                        }
                    });

                    let width_1000 = self.resolve_width(code, gid, face.as_ref());
                    items.push(GlyphItem {
                        code,
                        glyph_id: gid,
                        width_1000,
                        is_space,
                    });
                }
            }
            TextDecodingMode::SingleByte => {
                for &b in bytes {
                    let code = b as u32;
                    let unicode_ch = self
                        .to_unicode
                        .as_ref()
                        .and_then(|m| m.lookup(code))
                        .and_then(|s| s.chars().next())
                        .or_else(|| self.encoding.code_to_char(b));
                    let is_space = b == 0x20 || unicode_ch == Some(' ');

                    let gid = face.as_ref().and_then(|f| {
                        if self.is_embedded {
                            // Per ISO 32000 §9.6.6.4: symbolic embedded TrueType fonts map raw byte codes
                            // through Windows Symbol (3, 0) using 0xF000+code or MacRoman (1, 0) directly.
                            if self.is_symbolic {
                                if let Some(g) =
                                    lookup_cmap_subtable(f, PlatformId::Windows, 0, 0xF000 + code)
                                {
                                    return Some(g);
                                }
                                if let Some(g) =
                                    lookup_cmap_subtable(f, PlatformId::Windows, 0, code)
                                {
                                    return Some(g);
                                }
                                if let Some(g) =
                                    lookup_cmap_subtable(f, PlatformId::Macintosh, 0, code)
                                {
                                    return Some(g);
                                }
                            }
                            if let Some(name) = self.encoding.code_to_glyph_name(b)
                                && let Some(g) = f.glyph_index_by_name(name)
                                && g.0 != 0
                            {
                                return Some(g);
                            }
                            if let Some(ch) = unicode_ch {
                                if let Some(g) = lookup_unicode_cmap(f, ch) {
                                    return Some(g);
                                }
                                if let Some(g) = f.glyph_index(ch)
                                    && g.0 != 0
                                {
                                    return Some(g);
                                }
                            }
                            if let Some(g) =
                                lookup_cmap_subtable(f, PlatformId::Windows, 0, 0xF000 + code)
                            {
                                return Some(g);
                            }
                            if let Some(g) =
                                lookup_cmap_subtable(f, PlatformId::Macintosh, 0, code)
                            {
                                return Some(g);
                            }
                            if let Some(g) = f.glyph_index(b as char)
                                && g.0 != 0
                            {
                                return Some(g);
                            }
                            let direct = GlyphId(b as u16);
                            if direct.0 != 0 && direct.0 < f.number_of_glyphs() {
                                return Some(direct);
                            }
                            None
                        } else {
                            unicode_ch.and_then(|ch| f.glyph_index(ch))
                        }
                    });

                    let width_1000 = self.resolve_width(code, gid, face.as_ref());
                    items.push(GlyphItem {
                        code,
                        glyph_id: gid,
                        width_1000,
                        is_space,
                    });
                }
            }
        }

        items
    }

    fn decode_text_cff(
        &self,
        bytes: &[u8],
        data: &[u8],
        cff_cid_map: &HashMap<u16, GlyphId>,
    ) -> Vec<GlyphItem> {
        let cff = ttf_parser::cff::Table::parse(data);
        let mut items = Vec::new();

        match self.decoding_mode {
            TextDecodingMode::Cid2Byte | TextDecodingMode::Utf16Be => {
                let mut i = 0;
                while i + 1 < bytes.len() {
                    let code = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as u32;
                    i += 2;
                    let unicode_ch = self
                        .to_unicode
                        .as_ref()
                        .and_then(|m| m.lookup(code))
                        .and_then(|s| s.chars().next());
                    let is_space = unicode_ch == Some(' ') || code == 0x0020;

                    let gid = cff.as_ref().and_then(|table| {
                        if !cff_cid_map.is_empty() {
                            if let Ok(cid) = u16::try_from(code)
                                && let Some(&g) = cff_cid_map.get(&cid)
                                && g.0 != 0
                            {
                                return Some(g);
                            }
                            None
                        } else if let Some(g) = self.cid_to_gid.map(code)
                            && g.0 != 0
                            && g.0 < table.number_of_glyphs()
                        {
                            Some(g)
                        } else {
                            None
                        }
                    });

                    let width_1000 = self.resolve_cff_width(code, gid, cff.as_ref());
                    items.push(GlyphItem {
                        code,
                        glyph_id: gid,
                        width_1000,
                        is_space,
                    });
                }
            }
            TextDecodingMode::SingleByte | TextDecodingMode::Mbcs(_) => {
                for &b in bytes {
                    let code = b as u32;
                    let unicode_ch = self
                        .to_unicode
                        .as_ref()
                        .and_then(|m| m.lookup(code))
                        .and_then(|s| s.chars().next())
                        .or_else(|| self.encoding.code_to_char(b));
                    let is_space = b == 0x20 || unicode_ch == Some(' ');

                    let gid = cff.as_ref().and_then(|table| {
                        if let Some(name) = self.encoding.code_to_glyph_name(b)
                            && let Some(g) = table.glyph_index_by_name(name)
                            && g.0 != 0
                        {
                            return Some(g);
                        }
                        if let Some(g) = table.glyph_index(b)
                            && g.0 != 0
                        {
                            return Some(g);
                        }
                        let direct = GlyphId(b as u16);
                        if direct.0 != 0 && direct.0 < table.number_of_glyphs() {
                            return Some(direct);
                        }
                        None
                    });

                    let width_1000 = self.resolve_cff_width(code, gid, cff.as_ref());
                    items.push(GlyphItem {
                        code,
                        glyph_id: gid,
                        width_1000,
                        is_space,
                    });
                }
            }
        }

        items
    }

    fn resolve_cff_width(
        &self,
        code: u32,
        gid: Option<GlyphId>,
        cff: Option<&ttf_parser::cff::Table<'_>>,
    ) -> f32 {
        if let Some(w) = self.widths.width_for_code(code) {
            return w;
        }
        if let (Some(g), Some(table)) = (gid, cff)
            && let Some(adv) = table.glyph_width(g)
        {
            return (adv as f32) * 1000.0 / self.units_per_em.max(1.0);
        }
        if self.has_pdf_widths {
            self.missing_width
        } else {
            self.widths.default_width
        }
    }

    fn resolve_width(&self, code: u32, gid: Option<GlyphId>, face: Option<&Face<'_>>) -> f32 {
        if let Some(w) = self.widths.width_for_code(code) {
            return w;
        }
        if let (Some(g), Some(f)) = (gid, face)
            && let Some(adv) = f.glyph_hor_advance(g)
        {
            return (adv as f32) * 1000.0 / self.units_per_em.max(1.0);
        }
        if self.has_pdf_widths {
            self.missing_width
        } else {
            self.widths.default_width
        }
    }

    pub fn outline_glyph(&self, gid: GlyphId) -> Option<Path> {
        let mut builder = SkiaOutlineBuilder {
            pb: PathBuilder::new(),
        };
        match &self.format {
            FontFormat::Sfnt { data, face_index } => {
                let face = Face::parse(data, *face_index).ok()?;
                face.outline_glyph(gid, &mut builder)?;
            }
            FontFormat::Cff { data, .. } => {
                let cff = ttf_parser::cff::Table::parse(data)?;
                cff.outline(gid, &mut builder).ok()?;
            }
            FontFormat::Type3 => return None,
        }
        builder.pb.finish()
    }
}

fn detect_type0_encoding(
    enc_name: &str,
    ordering: &str,
    base_font: &str,
) -> (TextDecodingMode, CjkHint) {
    let e = enc_name.to_ascii_lowercase();
    let o = ordering.to_ascii_lowercase();

    if e.contains("rksj") || e.contains("shift") {
        return (TextDecodingMode::Mbcs(SHIFT_JIS), CjkHint::Jp);
    }
    if e.contains("gbk") || e.contains("gb-euc") || e.contains("gbpc") {
        return (TextDecodingMode::Mbcs(GB18030), CjkHint::ScSerif);
    }
    if e.contains("b5") || e.contains("big5") {
        return (TextDecodingMode::Mbcs(BIG5), CjkHint::TcSerif);
    }
    if e.contains("ksc") || e.contains("uhc") {
        return (TextDecodingMode::Mbcs(EUC_KR), CjkHint::Kr);
    }
    if e.contains("utf16") {
        let hint = if e.contains("unijis") {
            CjkHint::Jp
        } else if e.contains("unigb") {
            CjkHint::ScSerif
        } else if e.contains("unicns") {
            CjkHint::TcSerif
        } else if e.contains("uniks") {
            CjkHint::Kr
        } else {
            detect_cjk_hint_from_name(base_font)
        };
        return (TextDecodingMode::Utf16Be, hint);
    }

    let hint = if o.contains("gb") {
        CjkHint::ScSerif
    } else if o.contains("cns") {
        CjkHint::TcSerif
    } else if o.contains("japan") {
        CjkHint::Jp
    } else if o.contains("korea") {
        CjkHint::Kr
    } else {
        detect_cjk_hint_from_name(base_font)
    };
    (TextDecodingMode::Cid2Byte, hint)
}

fn detect_cjk_hint_from_name(base_font: &str) -> CjkHint {
    let lower = base_font.to_ascii_lowercase();
    if lower.contains("gb2312")
        || lower.contains("gbk")
        || lower.contains("simsun")
        || lower.contains("nsimsun")
        || lower.contains("fangsong")
        || lower.contains("kaiti")
        || lower.contains("stsong")
        || lower.contains("notoserifsc")
        || lower.contains("sourcehanserifsc")
        || lower.contains("sourcehanserifcn")
        || base_font.contains("宋体")
        || base_font.contains("仿宋")
        || base_font.contains("楷体")
    {
        CjkHint::ScSerif
    } else if lower.contains("simhei")
        || lower.contains("yahei")
        || lower.contains("msyh")
        || lower.contains("cjksc")
        || lower.contains("notosanssc")
        || lower.contains("sourcehansanssc")
        || lower.contains("sourcehansanscn")
        || base_font.contains("黑体")
        || base_font.contains("微软雅黑")
    {
        CjkHint::ScSans
    } else if lower.contains("mingliu")
        || lower.contains("pmingliu")
        || lower.contains("notoseriftc")
        || lower.contains("sourcehanseriftc")
        || lower.contains("sourcehanseriftw")
        || base_font.contains("細明")
        || base_font.contains("新細明")
    {
        CjkHint::TcSerif
    } else if lower.contains("jhenghei")
        || lower.contains("msjh")
        || lower.contains("cjktc")
        || lower.contains("notosanstc")
        || lower.contains("sourcehansanstc")
        || lower.contains("sourcehansanstw")
        || base_font.contains("微軟正黑")
    {
        CjkHint::TcSans
    } else if lower.contains("heisei")
        || lower.contains("msgothic")
        || lower.contains("msmincho")
        || lower.contains("yugoth")
        || lower.contains("meiryo")
        || lower.contains("hiragino")
        || lower.contains("cjkjp")
        || lower.contains("notosansjp")
        || lower.contains("notoserifjp")
        || lower.contains("sourcehansansjp")
        || lower.contains("sourcehanserifjp")
    {
        CjkHint::Jp
    } else if lower.contains("malgun")
        || lower.contains("batang")
        || lower.contains("gulim")
        || lower.contains("cjkkr")
        || lower.contains("notosanskr")
        || lower.contains("notoserifkr")
        || lower.contains("sourcehansanskr")
        || lower.contains("sourcehanserifkr")
    {
        CjkHint::Kr
    } else {
        CjkHint::None
    }
}

fn lookup_cmap_subtable(
    face: &Face<'_>,
    platform_id: PlatformId,
    encoding_id: u16,
    code: u32,
) -> Option<GlyphId> {
    let cmap = face.tables().cmap?;
    for sub in cmap.subtables {
        if sub.platform_id == platform_id
            && sub.encoding_id == encoding_id
            && let Some(gid) = sub.glyph_index(code)
            && gid.0 != 0
        {
            return Some(gid);
        }
    }
    None
}

fn lookup_unicode_cmap(face: &Face<'_>, ch: char) -> Option<GlyphId> {
    let cmap = face.tables().cmap?;
    let cp = ch as u32;
    for sub in cmap.subtables {
        if ((sub.platform_id == PlatformId::Windows && matches!(sub.encoding_id, 1 | 10))
            || sub.platform_id == PlatformId::Unicode)
            && let Some(gid) = sub.glyph_index(cp)
            && gid.0 != 0
        {
            return Some(gid);
        }
    }
    None
}

struct SkiaOutlineBuilder {
    pb: PathBuilder,
}

impl OutlineBuilder for SkiaOutlineBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        self.pb.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.pb.line_to(x, y);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.pb.quad_to(x1, y1, x, y);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.pb.cubic_to(x1, y1, x2, y2, x, y);
    }

    fn close(&mut self) {
        self.pb.close();
    }
}

fn load_font_data(
    doc: &PdfDocument,
    dict: &PdfDict,
    base_font: &str,
    cjk_hint: CjkHint,
) -> Option<(FontFormat, bool, f32)> {
    // 1. Try embedded TrueType (/FontFile2), OpenType (/FontFile3), or raw CFF (/FontFile3)
    if let Some(desc_obj) = dict.get("FontDescriptor")
        && let Ok(desc_val) = doc.resolve(desc_obj)
        && let Some(desc) = desc_val.as_dict()
    {
        for key in ["FontFile2", "FontFile3"] {
            if let Some(ff_obj) = desc.get(key)
                && let Ok(ff_val) = doc.resolve(ff_obj)
                && let Some(stream) = ff_val.as_stream()
                && let Ok(bytes) = decode_stream(stream)
            {
                if let Ok(face) = Face::parse(&bytes, 0) {
                    let upem = face.units_per_em() as f32;
                    return Some((
                        FontFormat::Sfnt {
                            data: Arc::new(bytes),
                            face_index: 0,
                        },
                        true,
                        upem.max(1.0),
                    ));
                }
                if let Some(cff) = ttf_parser::cff::Table::parse(&bytes) {
                    let mat = cff.matrix();
                    let upem = if mat.sx.is_finite() && mat.sx.abs() > 1e-6 {
                        1.0 / mat.sx.abs()
                    } else {
                        1000.0
                    };
                    let mut cid_to_gid = HashMap::new();
                    for g in 0..cff.number_of_glyphs() {
                        let gid = GlyphId(g);
                        if let Some(cid) = cff.glyph_cid(gid) {
                            cid_to_gid.insert(cid, gid);
                        }
                    }
                    return Some((
                        FontFormat::Cff {
                            data: Arc::new(bytes),
                            cid_to_gid,
                        },
                        true,
                        upem.max(1.0),
                    ));
                }
            }
        }
    }

    // 2. Fallback to Windows system font matching CJK hint or Western style heuristics.
    let fallback = system_fallback_font(base_font, cjk_hint)?;
    let face = Face::parse(&fallback, 0).ok()?;
    let upem = face.units_per_em() as f32;
    Some((
        FontFormat::Sfnt {
            data: fallback,
            face_index: 0,
        },
        false,
        upem.max(1.0),
    ))
}

fn parse_cid_to_gid_map(doc: &PdfDocument, desc_dict: &PdfDict) -> CidToGidMap {
    let Some(raw) = desc_dict.get("CIDToGIDMap") else {
        return CidToGidMap::Identity;
    };
    let Ok(resolved) = doc.resolve(raw) else {
        return CidToGidMap::Identity;
    };
    match resolved {
        PdfObject::Name(n) if n == "Identity" => CidToGidMap::Identity,
        PdfObject::Stream(s) => {
            if let Ok(bytes) = decode_stream(&s) {
                let mut table = Vec::with_capacity(bytes.len() / 2);
                let mut i = 0;
                while i + 1 < bytes.len() {
                    table.push(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
                    i += 2;
                }
                CidToGidMap::Table(table)
            } else {
                CidToGidMap::Identity
            }
        }
        _ => CidToGidMap::Identity,
    }
}

fn parse_simple_widths(doc: &PdfDocument, dict: &PdfDict) -> (FontWidths, f32) {
    let mut map = HashMap::new();
    let missing_width = dict
        .get("FontDescriptor")
        .and_then(|o| doc.resolve(o).ok())
        .and_then(|o| {
            o.as_dict()?
                .get("MissingWidth")
                .and_then(PdfObject::as_f64)
                .map(|v| v as f32)
        })
        .unwrap_or(500.0);

    if let (Some(fc_obj), Some(w_obj)) = (dict.get("FirstChar"), dict.get("Widths"))
        && let (Ok(fc_val), Ok(w_val)) = (doc.resolve(fc_obj), doc.resolve(w_obj))
        && let (Some(fc), Some(arr)) = (fc_val.as_i64(), w_val.as_array())
        && fc >= 0
    {
        for (idx, item) in arr.iter().enumerate() {
            if let Some(w) = item.as_f64() {
                map.insert(fc as u32 + idx as u32, w as f32);
            }
        }
    }

    (
        FontWidths {
            default_width: missing_width,
            map,
        },
        missing_width,
    )
}

fn parse_cid_widths(doc: &PdfDocument, desc_dict: &PdfDict) -> FontWidths {
    let default_width = desc_dict
        .get("DW")
        .and_then(|o| doc.resolve(o).ok())
        .and_then(|o| o.as_f64().map(|v| v as f32))
        .unwrap_or(1000.0);
    let mut map = HashMap::new();

    if let Some(w_obj) = desc_dict.get("W")
        && let Ok(w_val) = doc.resolve(w_obj)
        && let Some(arr) = w_val.as_array()
    {
        let mut i = 0;
        while i < arr.len() {
            let Some(start) = arr[i].as_i64().filter(|&n| n >= 0) else {
                i += 1;
                continue;
            };
            if i + 1 >= arr.len() {
                break;
            }
            match &arr[i + 1] {
                PdfObject::Array(widths) => {
                    for (idx, item) in widths.iter().enumerate() {
                        if let Some(w) = item.as_f64() {
                            map.insert(start as u32 + idx as u32, w as f32);
                        }
                    }
                    i += 2;
                }
                PdfObject::Integer(end) if i + 2 < arr.len() => {
                    if let Some(w) = arr[i + 2].as_f64()
                        && *end >= start
                        && *end - start <= 4096
                    {
                        for c in start..=*end {
                            map.insert(c as u32, w as f32);
                        }
                    }
                    i += 3;
                }
                _ => i += 1,
            }
        }
    }

    FontWidths { default_width, map }
}

struct SystemFonts {
    sans: [Option<Arc<Vec<u8>>>; 4],
    serif: [Option<Arc<Vec<u8>>>; 4],
    mono: [Option<Arc<Vec<u8>>>; 4],
    ui: Option<Arc<Vec<u8>>>,
    cjk_sc_serif: Option<Arc<Vec<u8>>>,
    cjk_sc_sans: Option<Arc<Vec<u8>>>,
    cjk_tc_serif: Option<Arc<Vec<u8>>>,
    cjk_tc_sans: Option<Arc<Vec<u8>>>,
    cjk_jp: Option<Arc<Vec<u8>>>,
    cjk_kr: Option<Arc<Vec<u8>>>,
}

fn read_win_font(name: &str) -> Option<Arc<Vec<u8>>> {
    #[cfg(windows)]
    {
        let path = format!("C:\\Windows\\Fonts\\{name}");
        std::fs::read(path).ok().map(Arc::new)
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        None
    }
}

fn system_fonts() -> &'static SystemFonts {
    static CACHE: OnceLock<SystemFonts> = OnceLock::new();
    CACHE.get_or_init(|| SystemFonts {
        sans: [
            read_win_font("arial.ttf"),
            read_win_font("arialbd.ttf"),
            read_win_font("ariali.ttf"),
            read_win_font("arialbi.ttf"),
        ],
        serif: [
            read_win_font("times.ttf"),
            read_win_font("timesbd.ttf"),
            read_win_font("timesi.ttf"),
            read_win_font("timesbi.ttf"),
        ],
        mono: [
            read_win_font("cour.ttf"),
            read_win_font("courbd.ttf"),
            read_win_font("couri.ttf"),
            read_win_font("courbi.ttf"),
        ],
        ui: read_win_font("segoeui.ttf"),
        cjk_sc_serif: read_win_font("simsun.ttc").or_else(|| read_win_font("msyh.ttc")),
        cjk_sc_sans: read_win_font("msyh.ttc").or_else(|| read_win_font("simsun.ttc")),
        cjk_tc_serif: read_win_font("mingliu.ttc").or_else(|| read_win_font("msjh.ttc")),
        cjk_tc_sans: read_win_font("msjh.ttc").or_else(|| read_win_font("mingliu.ttc")),
        cjk_jp: read_win_font("msgothic.ttc").or_else(|| read_win_font("YuGothR.ttc")),
        cjk_kr: read_win_font("malgun.ttf"),
    })
}

fn system_fallback_font(base_font: &str, cjk_hint: CjkHint) -> Option<Arc<Vec<u8>>> {
    let sf = system_fonts();
    match cjk_hint {
        CjkHint::ScSerif => {
            if let Some(f) = sf.cjk_sc_serif.clone() {
                return Some(f);
            }
        }
        CjkHint::ScSans => {
            if let Some(f) = sf.cjk_sc_sans.clone() {
                return Some(f);
            }
        }
        CjkHint::TcSerif => {
            if let Some(f) = sf.cjk_tc_serif.clone() {
                return Some(f);
            }
        }
        CjkHint::TcSans => {
            if let Some(f) = sf.cjk_tc_sans.clone() {
                return Some(f);
            }
        }
        CjkHint::Jp => {
            if let Some(f) = sf.cjk_jp.clone() {
                return Some(f);
            }
        }
        CjkHint::Kr => {
            if let Some(f) = sf.cjk_kr.clone() {
                return Some(f);
            }
        }
        CjkHint::None => {}
    }

    let lower = base_font.to_ascii_lowercase();
    let is_bold = lower.contains("bold")
        || lower.contains("medi")
        || lower.contains("black")
        || lower.contains("heavy")
        || lower.contains("-bd");
    let is_italic = lower.contains("ital") || lower.contains("obliq") || lower.contains("slant");
    let style_idx = match (is_bold, is_italic) {
        (false, false) => 0,
        (true, false) => 1,
        (false, true) => 2,
        (true, true) => 3,
    };

    let family = if lower.contains("cour")
        || lower.contains("mono")
        || lower.contains("consol")
        || lower.contains("cmtt")
    {
        &sf.mono
    } else if lower.contains("times")
        || lower.contains("serif")
        || lower.contains("roman")
        || lower.contains("nimbus")
        || lower.contains("palatino")
        || lower.contains("georgia")
        || lower.contains("cmr")
        || lower.contains("cmsy")
        || lower.contains("cmmi")
    {
        &sf.serif
    } else {
        &sf.sans
    };

    family[style_idx]
        .clone()
        .or_else(|| family[0].clone())
        .or_else(|| sf.sans[0].clone())
        .or_else(|| sf.ui.clone())
}
