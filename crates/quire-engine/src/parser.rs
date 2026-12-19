use crate::error::{PdfError, Result};
use crate::lexer::{Lexer, Token, is_whitespace};
use crate::object::{ObjRef, PdfDict, PdfObject, PdfStream};

const MAX_PARSE_DEPTH: usize = 64;

pub fn parse_object(lexer: &mut Lexer<'_>) -> Result<PdfObject> {
    parse_object_depth(lexer, 0)
}

fn parse_object_depth(lexer: &mut Lexer<'_>, depth: usize) -> Result<PdfObject> {
    if depth > MAX_PARSE_DEPTH {
        return Err(PdfError::RecursionLimit);
    }

    let tok_offset = lexer.pos;
    match lexer.next_token()? {
        Token::Name(n) => Ok(PdfObject::Name(n)),
        Token::LiteralString(s) | Token::HexString(s) => Ok(PdfObject::String(s)),
        Token::Real(r) => Ok(PdfObject::Real(r)),
        Token::Integer(n) => {
            // Look ahead for indirect reference: `<num> <generation> R`
            let saved = lexer.pos;
            if n >= 0
                && let Ok(num) = u32::try_from(n)
                && let Ok(Token::Integer(g)) = lexer.next_token()
                && g >= 0
                && let Ok(generation) = u16::try_from(g)
                && let Ok(Token::Keyword(ref kw)) = lexer.next_token()
                && kw == "R"
            {
                return Ok(PdfObject::Reference(ObjRef { num, generation }));
            }
            lexer.pos = saved;
            Ok(PdfObject::Integer(n))
        }
        Token::ArrayStart => {
            let mut items = Vec::new();
            loop {
                let saved = lexer.pos;
                match lexer.next_token()? {
                    Token::ArrayEnd => return Ok(PdfObject::Array(items)),
                    Token::Eof => {
                        return Err(PdfError::Syntax {
                            offset: tok_offset,
                            message: "unterminated array".to_string(),
                        });
                    }
                    _ => {
                        lexer.pos = saved;
                        items.push(parse_object_depth(lexer, depth + 1)?);
                    }
                }
            }
        }
        Token::DictStart => {
            let dict = parse_dict_body(lexer, tok_offset, depth)?;
            // Look ahead for `stream` keyword to produce a PdfStream.
            let saved = lexer.pos;
            if let Ok(Token::Keyword(ref kw)) = lexer.next_token()
                && kw == "stream"
            {
                let data = read_stream_data(lexer, &dict)?;
                return Ok(PdfObject::Stream(PdfStream { dict, data }));
            }
            lexer.pos = saved;
            Ok(PdfObject::Dictionary(dict))
        }
        Token::Keyword(kw) => match kw.as_str() {
            "true" => Ok(PdfObject::Bool(true)),
            "false" => Ok(PdfObject::Bool(false)),
            "null" => Ok(PdfObject::Null),
            other => Err(PdfError::Syntax {
                offset: tok_offset,
                message: format!("unexpected keyword '{other}'"),
            }),
        },
        other => Err(PdfError::Syntax {
            offset: tok_offset,
            message: format!("unexpected token {other:?}"),
        }),
    }
}

pub fn parse_dict_body(lexer: &mut Lexer<'_>, start_offset: usize, depth: usize) -> Result<PdfDict> {
    let mut dict = PdfDict::new();
    loop {
        let key = match lexer.next_token()? {
            Token::DictEnd => return Ok(dict),
            Token::Name(n) => n,
            Token::Eof => {
                return Err(PdfError::Syntax {
                    offset: start_offset,
                    message: "unterminated dictionary".to_string(),
                });
            }
            other => {
                return Err(PdfError::Syntax {
                    offset: lexer.pos,
                    message: format!("expected dictionary key name, got {other:?}"),
                });
            }
        };
        let value = parse_object_depth(lexer, depth + 1)?;
        dict.insert(key, value);
    }
}

/// Reads stream payload immediately following the `stream` keyword.
///
/// Per ISO 32000 §7.3.8.1, `stream` MUST be followed by either `\r\n` or `\n`
/// (not arbitrary whitespace).
fn read_stream_data(lexer: &mut Lexer<'_>, dict: &PdfDict) -> Result<Vec<u8>> {
    let bytes = lexer.data();
    let mut stream_start = lexer.pos;

    if bytes.get(stream_start) == Some(&b'\r') && bytes.get(stream_start + 1) == Some(&b'\n') {
        stream_start += 2;
    } else if bytes.get(stream_start) == Some(&b'\n') {
        stream_start += 1;
    } else if bytes.get(stream_start) == Some(&b'\r') {
        // Tolerate bare CR in slightly non-conforming files.
        stream_start += 1;
    }

    // Fast path: direct integer /Length verified against `endstream`.
    if let Some(len_i64) = dict.get("Length").and_then(PdfObject::as_i64)
        && len_i64 >= 0
    {
        let len = len_i64 as usize;
        if let Some(stream_end) = stream_start.checked_add(len)
            && stream_end <= bytes.len()
        {
            let mut after = stream_end;
            while after < bytes.len() && is_whitespace(bytes[after]) {
                after += 1;
            }
            if bytes[after..].starts_with(b"endstream") {
                lexer.pos = after + b"endstream".len();
                return Ok(bytes[stream_start..stream_end].to_vec());
            }
        }
    }

    // Fallback: scan forward for `endstream` (handles indirect /Length or imprecise lengths).
    let haystack = &bytes[stream_start..];
    let rel_end = find_subslice(haystack, b"endstream").ok_or_else(|| PdfError::Syntax {
        offset: stream_start,
        message: "missing 'endstream'".to_string(),
    })?;
    let mut stream_end = stream_start + rel_end;
    if stream_end >= stream_start + 2 && &bytes[stream_end - 2..stream_end] == b"\r\n" {
        stream_end -= 2;
    } else if stream_end > stream_start
        && (bytes[stream_end - 1] == b'\n' || bytes[stream_end - 1] == b'\r')
    {
        stream_end -= 1;
    }
    lexer.pos = stream_start + rel_end + b"endstream".len();
    Ok(bytes[stream_start..stream_end].to_vec())
}

pub fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

pub fn parse_indirect_object(data: &[u8], offset: usize) -> Result<(ObjRef, PdfObject)> {
    let mut lexer = Lexer::new_at(data, offset);
    let num_tok = lexer.next_token()?;
    let gen_tok = lexer.next_token()?;
    let obj_tok = lexer.next_token()?;

    let (num, generation) = match (num_tok, gen_tok, obj_tok) {
        (Token::Integer(n), Token::Integer(g), Token::Keyword(ref kw))
            if n >= 0 && g >= 0 && kw == "obj" =>
        {
            let num = u32::try_from(n).map_err(|_| PdfError::Syntax {
                offset,
                message: format!("object number out of range: {n}"),
            })?;
            let generation = u16::try_from(g).map_err(|_| PdfError::Syntax {
                offset,
                message: format!("generation number out of range: {g}"),
            })?;
            (num, generation)
        }
        other => {
            return Err(PdfError::Syntax {
                offset,
                message: format!("expected '<num> <gen> obj', got {other:?}"),
            });
        }
    };

    let obj = parse_object(&mut lexer)?;
    Ok((ObjRef { num, generation }, obj))
}
