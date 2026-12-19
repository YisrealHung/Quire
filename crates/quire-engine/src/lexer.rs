use crate::error::{PdfError, Result};

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Name(String),
    LiteralString(Vec<u8>),
    HexString(Vec<u8>),
    Integer(i64),
    Real(f64),
    DictStart,
    DictEnd,
    ArrayStart,
    ArrayEnd,
    Keyword(String),
    Eof,
}

#[inline]
pub fn is_whitespace(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

#[inline]
pub fn is_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub struct Lexer<'a> {
    data: &'a [u8],
    pub pos: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn new_at(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos: pos.min(data.len()),
        }
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    pub fn remaining(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    pub fn is_eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    pub fn peek_byte(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    pub fn skip_whitespace_and_comments(&mut self) {
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_whitespace(b) {
                self.pos += 1;
            } else if b == b'%' {
                self.pos += 1;
                while self.pos < self.data.len() {
                    let cb = self.data[self.pos];
                    self.pos += 1;
                    if cb == b'\n' || cb == b'\r' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    pub fn next_token(&mut self) -> Result<Token> {
        self.skip_whitespace_and_comments();
        let Some(&b) = self.data.get(self.pos) else {
            return Ok(Token::Eof);
        };

        match b {
            b'/' => self.read_name(),
            b'(' => self.read_literal_string(),
            b'<' => {
                if self.data.get(self.pos + 1) == Some(&b'<') {
                    self.pos += 2;
                    Ok(Token::DictStart)
                } else {
                    self.read_hex_string()
                }
            }
            b'>' => {
                if self.data.get(self.pos + 1) == Some(&b'>') {
                    self.pos += 2;
                    Ok(Token::DictEnd)
                } else {
                    let offset = self.pos;
                    self.pos += 1;
                    Err(PdfError::Syntax {
                        offset,
                        message: "unexpected '>'".to_string(),
                    })
                }
            }
            b'[' => {
                self.pos += 1;
                Ok(Token::ArrayStart)
            }
            b']' => {
                self.pos += 1;
                Ok(Token::ArrayEnd)
            }
            b'{' | b'}' => {
                // Rare PostScript calculator function delimiters; expose as keywords.
                self.pos += 1;
                Ok(Token::Keyword((b as char).to_string()))
            }
            b'0'..=b'9' | b'+' | b'-' | b'.' => self.read_number_or_keyword(),
            _ => self.read_keyword(),
        }
    }

    fn read_name(&mut self) -> Result<Token> {
        self.pos += 1; // skip '/'
        let mut bytes = Vec::new();
        while let Some(&b) = self.data.get(self.pos) {
            if is_whitespace(b) || is_delimiter(b) {
                break;
            }
            if b == b'#'
                && let (Some(&h1), Some(&h2)) =
                    (self.data.get(self.pos + 1), self.data.get(self.pos + 2))
                && let (Some(v1), Some(v2)) = (hex_val(h1), hex_val(h2))
            {
                bytes.push((v1 << 4) | v2);
                self.pos += 3;
                continue;
            }
            bytes.push(b);
            self.pos += 1;
        }
        let name = match std::str::from_utf8(&bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => encoding_rs::GB18030.decode(&bytes).0.into_owned(),
        };
        Ok(Token::Name(name))
    }

    fn read_literal_string(&mut self) -> Result<Token> {
        let start = self.pos;
        self.pos += 1; // skip '('
        let mut out = Vec::new();
        let mut depth: usize = 1;

        while let Some(&b) = self.data.get(self.pos) {
            self.pos += 1;
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(Token::LiteralString(out));
                    }
                    out.push(b')');
                }
                b'\r' => {
                    if self.data.get(self.pos) == Some(&b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                b'\\' => {
                    let Some(&esc) = self.data.get(self.pos) else {
                        return Err(PdfError::Syntax {
                            offset: start,
                            message: "unterminated escape in literal string".to_string(),
                        });
                    };
                    self.pos += 1;
                    match esc {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            if self.data.get(self.pos) == Some(&b'\n') {
                                self.pos += 1;
                            }
                            // line continuation: emit nothing
                        }
                        b'\n' => {
                            // line continuation: emit nothing
                        }
                        b'0'..=b'7' => {
                            let mut val = (esc - b'0') as u32;
                            for _ in 0..2 {
                                if let Some(&d) = self.data.get(self.pos)
                                    && (b'0'..=b'7').contains(&d)
                                {
                                    val = val * 8 + (d - b'0') as u32;
                                    self.pos += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                other => out.push(other),
            }
        }

        Err(PdfError::Syntax {
            offset: start,
            message: "unterminated literal string".to_string(),
        })
    }

    fn read_hex_string(&mut self) -> Result<Token> {
        let start = self.pos;
        self.pos += 1; // skip '<'
        let mut out = Vec::new();
        let mut high: Option<u8> = None;

        while let Some(&b) = self.data.get(self.pos) {
            self.pos += 1;
            if b == b'>' {
                if let Some(h) = high {
                    out.push(h << 4);
                }
                return Ok(Token::HexString(out));
            }
            if is_whitespace(b) {
                continue;
            }
            let Some(v) = hex_val(b) else {
                return Err(PdfError::Syntax {
                    offset: self.pos - 1,
                    message: format!("invalid hex digit 0x{b:02X} in hex string"),
                });
            };
            match high {
                None => high = Some(v),
                Some(h) => {
                    out.push((h << 4) | v);
                    high = None;
                }
            }
        }

        Err(PdfError::Syntax {
            offset: start,
            message: "unterminated hex string".to_string(),
        })
    }

    fn read_number_or_keyword(&mut self) -> Result<Token> {
        let start = self.pos;
        let mut has_dot = false;
        let mut has_digit = false;

        while let Some(&b) = self.data.get(self.pos) {
            if is_whitespace(b) || is_delimiter(b) {
                break;
            }
            if b.is_ascii_digit() {
                has_digit = true;
                self.pos += 1;
            } else if b == b'.' && !has_dot {
                has_dot = true;
                self.pos += 1;
            } else if (b == b'+' || b == b'-') && self.pos == start {
                self.pos += 1;
            } else {
                // Not a pure number; consume rest as keyword.
                while let Some(&kb) = self.data.get(self.pos) {
                    if is_whitespace(kb) || is_delimiter(kb) {
                        break;
                    }
                    self.pos += 1;
                }
                let s = String::from_utf8_lossy(&self.data[start..self.pos]).into_owned();
                return Ok(Token::Keyword(s));
            }
        }

        let s = std::str::from_utf8(&self.data[start..self.pos]).unwrap_or("");
        if !has_digit {
            return Ok(Token::Keyword(s.to_string()));
        }
        if has_dot {
            s.parse::<f64>()
                .map(Token::Real)
                .map_err(|_| PdfError::Syntax {
                    offset: start,
                    message: format!("invalid real number '{s}'"),
                })
        } else if let Ok(i) = s.parse::<i64>() {
            Ok(Token::Integer(i))
        } else {
            // Overflowing integer fallback to Real
            s.parse::<f64>()
                .map(Token::Real)
                .map_err(|_| PdfError::Syntax {
                    offset: start,
                    message: format!("invalid number '{s}'"),
                })
        }
    }

    fn read_keyword(&mut self) -> Result<Token> {
        let start = self.pos;
        while let Some(&b) = self.data.get(self.pos) {
            if is_whitespace(b) || is_delimiter(b) {
                break;
            }
            self.pos += 1;
        }
        let s = String::from_utf8_lossy(&self.data[start..self.pos]).into_owned();
        Ok(Token::Keyword(s))
    }
}
