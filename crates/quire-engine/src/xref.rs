use crate::error::{PdfError, Result};
use crate::filters::decode_stream;
use crate::lexer::{Lexer, Token, is_whitespace};
use crate::object::{ObjRef, PdfDict, PdfObject};
use crate::parser::{find_subslice, parse_dict_body, parse_indirect_object, parse_object};
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XRefEntry {
    Free,
    InUse { offset: usize, generation: u16 },
    Compressed { obj_stm_num: u32, index: usize },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum XRefKind {
    Table,
    Stream,
    Hybrid,
    Recovered,
}

impl fmt::Display for XRefKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            XRefKind::Table => write!(f, "Table"),
            XRefKind::Stream => write!(f, "Stream"),
            XRefKind::Hybrid => write!(f, "Hybrid"),
            XRefKind::Recovered => write!(f, "Recovered"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct XRefTable {
    pub entries: HashMap<u32, XRefEntry>,
    pub trailer: PdfDict,
    pub kind: XRefKind,
}

pub fn parse_xref(data: &[u8]) -> Result<XRefTable> {
    match try_parse_xref(data) {
        Ok(table) => Ok(table),
        Err(_) => recover_xref(data),
    }
}

fn try_parse_xref(data: &[u8]) -> Result<XRefTable> {
    let startxref_offset = find_startxref(data)?;
    let mut entries: HashMap<u32, XRefEntry> = HashMap::new();
    let mut trailer: PdfDict = PdfDict::new();
    let mut visited: HashSet<usize> = HashSet::new();
    let mut saw_table = false;
    let mut saw_stream = false;

    let mut next_offset = Some(startxref_offset);
    while let Some(offset) = next_offset {
        if !visited.insert(offset) {
            break;
        }
        if offset >= data.len() {
            return Err(PdfError::InvalidXRef(format!(
                "xref offset {offset} beyond file length {}",
                data.len()
            )));
        }

        let mut lexer = Lexer::new_at(data, offset);
        lexer.skip_whitespace_and_comments();
        let peek_pos = lexer.pos;

        let section_trailer = if data[peek_pos..].starts_with(b"xref")
            && data
                .get(peek_pos + 4)
                .is_none_or(|&b| is_whitespace(b))
        {
            saw_table = true;
            parse_xref_table_section(data, peek_pos, &mut entries)?
        } else {
            saw_stream = true;
            parse_xref_stream_section(data, peek_pos, &mut entries)?
        };

        // Hybrid xref: table trailer points to /XRefStm containing compressed objects.
        if let Some(xref_stm_off) = section_trailer
            .get("XRefStm")
            .and_then(PdfObject::as_i64)
            .and_then(|v| usize::try_from(v).ok())
            && visited.insert(xref_stm_off)
            && xref_stm_off < data.len()
        {
            saw_stream = true;
            let _ = parse_xref_stream_section(data, xref_stm_off, &mut entries);
        }

        // Preserve newer trailer keys; only fill missing keys from older /Prev trailers.
        for (k, v) in &section_trailer {
            trailer.entry(k.clone()).or_insert_with(|| v.clone());
        }

        next_offset = section_trailer
            .get("Prev")
            .and_then(PdfObject::as_i64)
            .and_then(|v| usize::try_from(v).ok());
    }

    if !trailer.contains_key("Root") {
        return Err(PdfError::InvalidXRef("missing /Root in trailer".to_string()));
    }

    let kind = match (saw_table, saw_stream) {
        (true, true) => XRefKind::Hybrid,
        (false, true) => XRefKind::Stream,
        _ => XRefKind::Table,
    };

    Ok(XRefTable {
        entries,
        trailer,
        kind,
    })
}

fn find_startxref(data: &[u8]) -> Result<usize> {
    let tail_len = data.len().min(4096);
    let tail_start = data.len() - tail_len;
    let tail = &data[tail_start..];
    let marker = b"startxref";

    let rel = tail
        .windows(marker.len())
        .rposition(|w| w == marker)
        .ok_or_else(|| PdfError::InvalidXRef("missing 'startxref' marker".to_string()))?;

    let mut lexer = Lexer::new_at(data, tail_start + rel + marker.len());
    match lexer.next_token()? {
        Token::Integer(off) if off >= 0 => usize::try_from(off)
            .map_err(|_| PdfError::InvalidXRef("startxref offset overflow".to_string())),
        other => Err(PdfError::InvalidXRef(format!(
            "expected integer after startxref, got {other:?}"
        ))),
    }
}

fn parse_xref_table_section(
    data: &[u8],
    offset: usize,
    entries: &mut HashMap<u32, XRefEntry>,
) -> Result<PdfDict> {
    let mut lexer = Lexer::new_at(data, offset);
    match lexer.next_token()? {
        Token::Keyword(ref kw) if kw == "xref" => {}
        other => {
            return Err(PdfError::InvalidXRef(format!(
                "expected 'xref', got {other:?}"
            )));
        }
    }

    loop {
        let tok = lexer.next_token()?;
        match tok {
            Token::Keyword(ref kw) if kw == "trailer" => {
                let trailer_obj = parse_object(&mut lexer)?;
                return trailer_obj
                    .as_dict()
                    .cloned()
                    .ok_or_else(|| PdfError::InvalidXRef("trailer is not a dictionary".to_string()));
            }
            Token::Integer(start_num_i64) => {
                let start_num = u32::try_from(start_num_i64).map_err(|_| {
                    PdfError::InvalidXRef(format!("invalid xref start object number {start_num_i64}"))
                })?;
                let count = match lexer.next_token()? {
                    Token::Integer(c) if c >= 0 => c as u32,
                    other => {
                        return Err(PdfError::InvalidXRef(format!(
                            "expected subsection count, got {other:?}"
                        )));
                    }
                };
                for i in 0..count {
                    let entry_off = match lexer.next_token()? {
                        Token::Integer(v) if v >= 0 => v as usize,
                        other => {
                            return Err(PdfError::InvalidXRef(format!(
                                "expected xref entry offset, got {other:?}"
                            )));
                        }
                    };
                    let entry_gen = match lexer.next_token()? {
                        Token::Integer(v) if v >= 0 => u16::try_from(v).unwrap_or(0),
                        other => {
                            return Err(PdfError::InvalidXRef(format!(
                                "expected xref entry generation, got {other:?}"
                            )));
                        }
                    };
                    let flag = match lexer.next_token()? {
                        Token::Keyword(kw) => kw,
                        other => {
                            return Err(PdfError::InvalidXRef(format!(
                                "expected xref flag 'n' or 'f', got {other:?}"
                            )));
                        }
                    };
                    let obj_num = start_num + i;
                    // Newer sections are parsed first; don't overwrite with older /Prev entries.
                    entries.entry(obj_num).or_insert_with(|| match flag.as_str() {
                        "n" => XRefEntry::InUse {
                            offset: entry_off,
                            generation: entry_gen,
                        },
                        _ => XRefEntry::Free,
                    });
                }
            }
            other => {
                return Err(PdfError::InvalidXRef(format!(
                    "unexpected token in xref table: {other:?}"
                )));
            }
        }
    }
}

fn parse_xref_stream_section(
    data: &[u8],
    offset: usize,
    entries: &mut HashMap<u32, XRefEntry>,
) -> Result<PdfDict> {
    let (_obj_ref, obj) = parse_indirect_object(data, offset)?;
    let stream = obj
        .as_stream()
        .ok_or_else(|| PdfError::InvalidXRef("xref stream object is not a stream".to_string()))?;

    let stream_type = stream.dict.get("Type").and_then(PdfObject::as_name);
    if stream_type != Some("XRef") {
        return Err(PdfError::InvalidXRef(format!(
            "expected /Type /XRef stream, got {stream_type:?}"
        )));
    }

    let size = stream
        .dict
        .get("Size")
        .and_then(PdfObject::as_i64)
        .ok_or_else(|| PdfError::InvalidXRef("xref stream missing /Size".to_string()))?;

    let w_arr = stream
        .dict
        .get("W")
        .and_then(PdfObject::as_array)
        .ok_or_else(|| PdfError::InvalidXRef("xref stream missing /W".to_string()))?;
    if w_arr.len() != 3 {
        return Err(PdfError::InvalidXRef(format!(
            "xref stream /W must have 3 elements, got {}",
            w_arr.len()
        )));
    }
    let w1 = w_arr[0].as_i64().unwrap_or(0).max(0) as usize;
    let w2 = w_arr[1].as_i64().unwrap_or(0).max(0) as usize;
    let w3 = w_arr[2].as_i64().unwrap_or(0).max(0) as usize;
    let entry_len = w1 + w2 + w3;
    if entry_len == 0 {
        return Err(PdfError::InvalidXRef("xref stream /W sums to 0".to_string()));
    }

    let index_pairs: Vec<(u32, u32)> = match stream.dict.get("Index").and_then(PdfObject::as_array) {
        Some(arr) => {
            let mut pairs = Vec::new();
            let mut iter = arr.iter();
            while let (Some(start), Some(count)) = (iter.next(), iter.next()) {
                if let (Some(s), Some(c)) = (start.as_i64(), count.as_i64())
                    && s >= 0
                    && c >= 0
                {
                    pairs.push((s as u32, c as u32));
                }
            }
            pairs
        }
        None => vec![(0, size.max(0) as u32)],
    };

    let decoded = decode_stream(stream)?;
    let mut cursor = 0usize;

    for (start_num, count) in index_pairs {
        for i in 0..count {
            if cursor + entry_len > decoded.len() {
                break;
            }
            let f1 = if w1 == 0 {
                1
            } else {
                read_be_u64(&decoded[cursor..cursor + w1])
            };
            let f2 = read_be_u64(&decoded[cursor + w1..cursor + w1 + w2]);
            let f3 = read_be_u64(&decoded[cursor + w1 + w2..cursor + entry_len]);
            cursor += entry_len;

            let obj_num = start_num + i;
            entries.entry(obj_num).or_insert_with(|| match f1 {
                0 => XRefEntry::Free,
                1 => XRefEntry::InUse {
                    offset: f2 as usize,
                    generation: f3 as u16,
                },
                2 => XRefEntry::Compressed {
                    obj_stm_num: f2 as u32,
                    index: f3 as usize,
                },
                _ => XRefEntry::Free,
            });
        }
    }

    Ok(stream.dict.clone())
}

#[inline]
fn read_be_u64(bytes: &[u8]) -> u64 {
    let mut val = 0u64;
    for &b in bytes {
        val = (val << 8) | b as u64;
    }
    val
}

/// Fallback scanner for damaged PDFs whose `startxref` or `xref` table is corrupt.
fn recover_xref(data: &[u8]) -> Result<XRefTable> {
    let mut entries = HashMap::new();
    let mut trailer = PdfDict::new();
    let mut pos = 0usize;

    while pos < data.len() {
        let line_start = pos;
        let line_end = data[pos..]
            .iter()
            .position(|&b| b == b'\n' || b == b'\r')
            .map(|r| pos + r)
            .unwrap_or(data.len());
        let line = &data[line_start..line_end];

        if let Some(obj_ref) = try_parse_obj_header(line) {
            entries.insert(
                obj_ref.num,
                XRefEntry::InUse {
                    offset: line_start,
                    generation: obj_ref.generation,
                },
            );
            // If this object is a Catalog, remember it as a fallback /Root.
            if !trailer.contains_key("Root")
                && let Ok((_, obj)) = parse_indirect_object(data, line_start)
                && obj.as_dict().and_then(|d| d.get("Type")).and_then(PdfObject::as_name)
                    == Some("Catalog")
            {
                trailer.insert("Root".to_string(), PdfObject::Reference(obj_ref));
            }
        }

        pos = line_end;
        while pos < data.len() && (data[pos] == b'\r' || data[pos] == b'\n') {
            pos += 1;
        }
    }

    // Also try to grab the last `trailer << ... >>` dictionary if present.
    if let Some(t_pos) = find_last_subslice(data, b"trailer") {
        let mut lexer = Lexer::new_at(data, t_pos + b"trailer".len());
        if let Ok(Token::DictStart) = lexer.next_token()
            && let Ok(dict) = parse_dict_body(&mut lexer, t_pos, 0)
        {
            for (k, v) in dict {
                trailer.insert(k, v);
            }
        }
    }

    // Check if an XRef stream has /Root in case there was no classic trailer.
    if !trailer.contains_key("Root")
        && let Some(idx) = find_subslice(data, b"/Root")
        && idx < data.len()
    {
        let mut lexer = Lexer::new_at(data, idx + b"/Root".len());
        if let Ok(obj) = parse_object(&mut lexer)
            && let Some(r) = obj.as_ref()
        {
            trailer.insert("Root".to_string(), PdfObject::Reference(r));
        }
    }

    if !trailer.contains_key("Root") {
        return Err(PdfError::InvalidXRef(
            "could not locate /Root in PDF".to_string(),
        ));
    }

    Ok(XRefTable {
        entries,
        trailer,
        kind: XRefKind::Recovered,
    })
}

fn find_last_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

fn try_parse_obj_header(line: &[u8]) -> Option<ObjRef> {
    let mut lexer = Lexer::new(line);
    let Token::Integer(n) = lexer.next_token().ok()? else {
        return None;
    };
    let Token::Integer(g) = lexer.next_token().ok()? else {
        return None;
    };
    let Token::Keyword(kw) = lexer.next_token().ok()? else {
        return None;
    };
    if kw == "obj" && n >= 0 && g >= 0 {
        Some(ObjRef {
            num: u32::try_from(n).ok()?,
            generation: u16::try_from(g).ok()?,
        })
    } else {
        None
    }
}
