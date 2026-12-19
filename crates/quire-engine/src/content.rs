use crate::diagnostics::PageDiagnostics;
use crate::lexer::{Lexer, Token, is_whitespace};
use crate::object::PdfObject;
use crate::parser::parse_object;
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub struct ContentOp {
    pub operator: String,
    pub operands: Vec<PdfObject>,
}

impl fmt::Display for ContentOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for op in &self.operands {
            write!(f, "{op} ")?;
        }
        write!(f, "{}", self.operator)
    }
}

pub fn parse_content_stream(bytes: &[u8], diag: &mut PageDiagnostics) -> Vec<ContentOp> {
    let mut ops = Vec::new();
    let mut operands = Vec::new();
    let mut lexer = Lexer::new(bytes);

    loop {
        let saved = lexer.pos;
        let tok = match lexer.next_token() {
            Ok(t) => t,
            Err(e) => {
                diag.warn(format!("content stream lex error: {e}"));
                // Advance at least one byte to prevent infinite loops on corrupt streams.
                if lexer.pos == saved && !lexer.is_eof() {
                    lexer.pos += 1;
                }
                continue;
            }
        };

        match tok {
            Token::Eof => break,
            Token::Keyword(kw) => match kw.as_str() {
                "true" => operands.push(PdfObject::Bool(true)),
                "false" => operands.push(PdfObject::Bool(false)),
                "null" => operands.push(PdfObject::Null),
                "BI" => {
                    skip_inline_image(&mut lexer, diag);
                    ops.push(ContentOp {
                        operator: "BI".to_string(),
                        operands: Vec::new(),
                    });
                    operands.clear();
                }
                _ => {
                    ops.push(ContentOp {
                        operator: kw,
                        operands: std::mem::take(&mut operands),
                    });
                }
            },
            _ => {
                lexer.pos = saved;
                match parse_object(&mut lexer) {
                    Ok(obj) => operands.push(obj),
                    Err(e) => {
                        diag.warn(format!("content stream parse error: {e}"));
                        if lexer.pos == saved && !lexer.is_eof() {
                            lexer.pos += 1;
                        }
                    }
                }
            }
        }
    }

    if !operands.is_empty() {
        diag.warn(format!(
            "content stream ended with {} dangling operand(s)",
            operands.len()
        ));
    }

    ops
}

/// Skips an inline image (`BI <dict> ID <raw bytes> EI`) so parsing stays synchronized.
fn skip_inline_image(lexer: &mut Lexer<'_>, diag: &mut PageDiagnostics) {
    let bytes = lexer.data();
    let mut found_id = false;
    while !lexer.is_eof() {
        match lexer.next_token() {
            Ok(Token::Keyword(ref kw)) if kw == "ID" => {
                found_id = true;
                break;
            }
            Ok(Token::Eof) => break,
            Ok(_) => {}
            Err(_) => {
                lexer.pos += 1;
            }
        }
    }

    if !found_id {
        diag.warn("inline image 'BI' missing 'ID' marker".to_string());
        return;
    }

    // Consume single whitespace byte after `ID`.
    if lexer.peek_byte().is_some_and(is_whitespace) {
        lexer.pos += 1;
    }

    // Scan for whitespace + "EI" + (whitespace or EOF).
    let mut i = lexer.pos;
    while i + 2 <= bytes.len() {
        if i > lexer.pos
            && is_whitespace(bytes[i - 1])
            && &bytes[i..i + 2] == b"EI"
            && bytes.get(i + 2).is_none_or(|&b| is_whitespace(b))
        {
            lexer.pos = i + 2;
            return;
        }
        i += 1;
    }

    lexer.pos = bytes.len();
    diag.warn("inline image 'BI' missing 'EI' terminator".to_string());
}
