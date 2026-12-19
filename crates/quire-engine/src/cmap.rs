use crate::document::PdfDocument;
use crate::lexer::{Lexer, Token};
use crate::object::PdfObject;
use std::collections::HashMap;

/// Parsed `/ToUnicode` CMap mapping raw character codes (1- or 2-byte) to Unicode strings.
#[derive(Clone, Debug, Default)]
pub struct ToUnicodeMap {
    map: HashMap<u32, String>,
}

impl ToUnicodeMap {
    pub fn parse(bytes: &[u8]) -> Self {
        let mut map = HashMap::new();
        let mut lexer = Lexer::new(bytes);
        let mut tokens: Vec<Token> = Vec::new();
        while let Ok(tok) = lexer.next_token() {
            if matches!(tok, Token::Eof) {
                break;
            }
            tokens.push(tok);
        }

        let mut i = 0;
        while i < tokens.len() {
            match &tokens[i] {
                Token::Keyword(kw) if kw == "beginbfchar" => {
                    i += 1;
                    while i < tokens.len() {
                        if matches!(&tokens[i], Token::Keyword(k) if k == "endbfchar") {
                            i += 1;
                            break;
                        }
                        if i + 1 < tokens.len()
                            && let (Token::HexString(src), Token::HexString(dst)) =
                                (&tokens[i], &tokens[i + 1])
                        {
                            let code = bytes_to_u32(src);
                            let s = decode_utf16be(dst);
                            if !s.is_empty() {
                                map.insert(code, s);
                            }
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                }
                Token::Keyword(kw) if kw == "beginbfrange" => {
                    i += 1;
                    while i < tokens.len() {
                        if matches!(&tokens[i], Token::Keyword(k) if k == "endbfrange") {
                            i += 1;
                            break;
                        }
                        if i + 2 < tokens.len()
                            && let (Token::HexString(lo_b), Token::HexString(hi_b)) =
                                (&tokens[i], &tokens[i + 1])
                        {
                            let lo = bytes_to_u32(lo_b);
                            let hi = bytes_to_u32(hi_b);
                            match &tokens[i + 2] {
                                Token::HexString(dst_start) => {
                                    let mut dst_units = bytes_to_u16_vec(dst_start);
                                    if !dst_units.is_empty() && hi >= lo && hi - lo <= 4096 {
                                        for offset in 0..=(hi - lo) {
                                            let s = String::from_utf16_lossy(&dst_units);
                                            if !s.is_empty() {
                                                map.insert(lo + offset, s);
                                            }
                                            if let Some(last) = dst_units.last_mut() {
                                                *last = last.wrapping_add(1);
                                            }
                                        }
                                    }
                                    i += 3;
                                }
                                Token::ArrayStart => {
                                    i += 3;
                                    let mut code = lo;
                                    while i < tokens.len() {
                                        if matches!(&tokens[i], Token::ArrayEnd) {
                                            i += 1;
                                            break;
                                        }
                                        if let Token::HexString(dst) = &tokens[i]
                                            && code <= hi
                                        {
                                            let s = decode_utf16be(dst);
                                            if !s.is_empty() {
                                                map.insert(code, s);
                                            }
                                            code = code.saturating_add(1);
                                        }
                                        i += 1;
                                    }
                                }
                                _ => {
                                    i += 1;
                                }
                            }
                        } else {
                            i += 1;
                        }
                    }
                }
                _ => i += 1,
            }
        }

        Self { map }
    }

    pub fn lookup(&self, code: u32) -> Option<&str> {
        self.map.get(&code).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

fn bytes_to_u32(bytes: &[u8]) -> u32 {
    let mut val = 0u32;
    for &b in bytes {
        val = (val << 8) | b as u32;
    }
    val
}

fn bytes_to_u16_vec(bytes: &[u8]) -> Vec<u16> {
    if bytes.len() == 1 {
        return vec![bytes[0] as u16];
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i + 1 < bytes.len() {
        out.push(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        i += 2;
    }
    out
}

fn decode_utf16be(bytes: &[u8]) -> String {
    let units = bytes_to_u16_vec(bytes);
    String::from_utf16_lossy(&units)
}

#[derive(Clone, Debug)]
pub struct SingleByteEncoding {
    chars: [Option<char>; 256],
    names: [Option<String>; 256],
}

impl Default for SingleByteEncoding {
    fn default() -> Self {
        Self::win_ansi()
    }
}

impl SingleByteEncoding {
    pub fn win_ansi() -> Self {
        let mut chars = [None; 256];
        let mut names = std::array::from_fn(|_| None);
        for c in 0x20u8..=0x7E {
            chars[c as usize] = Some(c as char);
        }
        for c in 0xA0u8..=0xFF {
            chars[c as usize] = Some(c as char);
        }
        let cp1252: &[(u8, char)] = &[
            (0x80, '\u{20AC}'), // Euro
            (0x82, '\u{201A}'),
            (0x83, '\u{0192}'),
            (0x84, '\u{201E}'),
            (0x85, '\u{2026}'),
            (0x86, '\u{2020}'),
            (0x87, '\u{2021}'),
            (0x88, '\u{02C6}'),
            (0x89, '\u{2030}'),
            (0x8A, '\u{0160}'),
            (0x8B, '\u{2039}'),
            (0x8C, '\u{0152}'),
            (0x8E, '\u{017D}'),
            (0x91, '\u{2018}'),
            (0x92, '\u{2019}'),
            (0x93, '\u{201C}'),
            (0x94, '\u{201D}'),
            (0x95, '\u{2022}'),
            (0x96, '\u{2013}'),
            (0x97, '\u{2014}'),
            (0x98, '\u{02DC}'),
            (0x99, '\u{2122}'),
            (0x9A, '\u{0161}'),
            (0x9B, '\u{203A}'),
            (0x9C, '\u{0153}'),
            (0x9E, '\u{017E}'),
            (0x9F, '\u{0178}'),
        ];
        for &(code, ch) in cp1252 {
            chars[code as usize] = Some(ch);
        }
        names[0x20] = Some("space".to_string());
        Self { chars, names }
    }

    pub fn mac_roman() -> Self {
        let mut chars = [None; 256];
        let names = std::array::from_fn(|_| None);
        for c in 0x20u8..=0x7E {
            chars[c as usize] = Some(c as char);
        }
        const HIGH: [char; 128] = [
            '\u{00C4}', '\u{00C5}', '\u{00C7}', '\u{00C9}', '\u{00D1}', '\u{00D6}', '\u{00DC}', '\u{00E1}',
            '\u{00E0}', '\u{00E2}', '\u{00E4}', '\u{00E3}', '\u{00E5}', '\u{00E7}', '\u{00E9}', '\u{00E8}',
            '\u{00EA}', '\u{00EB}', '\u{00ED}', '\u{00EC}', '\u{00EE}', '\u{00EF}', '\u{00F1}', '\u{00F3}',
            '\u{00F2}', '\u{00F4}', '\u{00F6}', '\u{00F5}', '\u{00FA}', '\u{00F9}', '\u{00FB}', '\u{00FC}',
            '\u{2020}', '\u{00B0}', '\u{00A2}', '\u{00A3}', '\u{00A7}', '\u{2022}', '\u{00B6}', '\u{00DF}',
            '\u{00AE}', '\u{00A9}', '\u{2122}', '\u{00B4}', '\u{00A8}', '\u{2260}', '\u{00C6}', '\u{00D8}',
            '\u{221E}', '\u{00B1}', '\u{2264}', '\u{2265}', '\u{00A5}', '\u{00B5}', '\u{2202}', '\u{2211}',
            '\u{220F}', '\u{03C0}', '\u{222B}', '\u{00AA}', '\u{00BA}', '\u{03A9}', '\u{00E6}', '\u{00F8}',
            '\u{00BF}', '\u{00A1}', '\u{00AC}', '\u{221A}', '\u{0192}', '\u{2248}', '\u{2206}', '\u{00AB}',
            '\u{00BB}', '\u{2026}', '\u{00A0}', '\u{00C0}', '\u{00C3}', '\u{00D5}', '\u{0152}', '\u{0153}',
            '\u{2013}', '\u{2014}', '\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}', '\u{00F7}', '\u{25CA}',
            '\u{00FF}', '\u{0178}', '\u{2044}', '\u{20AC}', '\u{2039}', '\u{203A}', '\u{FB01}', '\u{FB02}',
            '\u{2021}', '\u{00B7}', '\u{201A}', '\u{201E}', '\u{2030}', '\u{00C2}', '\u{00CA}', '\u{00C1}',
            '\u{00CB}', '\u{00C8}', '\u{00CD}', '\u{00CE}', '\u{00CF}', '\u{00CC}', '\u{00D3}', '\u{00D4}',
            '\u{F8FF}', '\u{00D2}', '\u{00DA}', '\u{00DB}', '\u{00D9}', '\u{0131}', '\u{02C6}', '\u{02DC}',
            '\u{00AF}', '\u{02D8}', '\u{02D9}', '\u{02DA}', '\u{00B8}', '\u{02DD}', '\u{02DB}', '\u{02C7}',
        ];
        for (i, ch) in HIGH.into_iter().enumerate() {
            chars[0x80 + i] = Some(ch);
        }
        Self { chars, names }
    }

    pub fn standard() -> Self {
        let mut enc = Self::win_ansi();
        let overrides: &[(u8, char)] = &[
            (0x27, '\u{2019}'),
            (0x60, '\u{2018}'),
            (0xA4, '\u{2044}'),
            (0xA8, '\u{00A4}'),
            (0xA9, '\''),
            (0xAA, '\u{201C}'),
            (0xAE, '\u{FB01}'),
            (0xAF, '\u{FB02}'),
            (0xB1, '\u{2013}'),
            (0xB2, '\u{2020}'),
            (0xB3, '\u{2021}'),
            (0xB4, '\u{00B7}'),
            (0xB7, '\u{2022}'),
            (0xB8, '\u{201A}'),
            (0xB9, '\u{201E}'),
            (0xBA, '\u{201D}'),
            (0xBC, '\u{2026}'),
            (0xBD, '\u{2030}'),
            (0xBF, '\u{00BF}'),
            (0xD0, '\u{2014}'),
            (0xE1, '\u{00C6}'),
            (0xE8, '\u{0141}'),
            (0xE9, '\u{00D8}'),
            (0xEA, '\u{0152}'),
            (0xF1, '\u{00E6}'),
            (0xF5, '\u{0131}'),
            (0xF8, '\u{0142}'),
            (0xF9, '\u{00F8}'),
            (0xFA, '\u{0153}'),
            (0xFB, '\u{00DF}'),
        ];
        for &(code, ch) in overrides {
            enc.chars[code as usize] = Some(ch);
        }
        enc
    }

    pub fn from_pdf_encoding(doc: &PdfDocument, obj: Option<&PdfObject>) -> Self {
        let Some(raw) = obj else {
            return Self::win_ansi();
        };
        let resolved = doc.resolve(raw).unwrap_or_else(|_| raw.clone());
        match resolved {
            PdfObject::Name(name) => Self::by_name(&name),
            PdfObject::Dictionary(dict) => {
                let mut enc = dict
                    .get("BaseEncoding")
                    .and_then(|o| doc.resolve(o).ok())
                    .and_then(|o| o.as_name().map(str::to_owned))
                    .map(|n| Self::by_name(&n))
                    .unwrap_or_else(Self::standard);

                if let Some(diffs_obj) = dict.get("Differences")
                    && let Ok(diffs_val) = doc.resolve(diffs_obj)
                    && let Some(diffs) = diffs_val.as_array()
                {
                    let mut code: usize = 0;
                    for item in diffs {
                        match item {
                            PdfObject::Integer(n) if *n >= 0 => {
                                code = (*n as usize).min(255);
                            }
                            PdfObject::Name(gname) => {
                                if code < 256 {
                                    enc.names[code] = Some(gname.clone());
                                    enc.chars[code] = glyph_name_to_char(gname);
                                    code += 1;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                enc
            }
            _ => Self::win_ansi(),
        }
    }

    fn by_name(name: &str) -> Self {
        match name {
            "MacRomanEncoding" => Self::mac_roman(),
            "StandardEncoding" => Self::standard(),
            _ => Self::win_ansi(),
        }
    }

    pub fn code_to_char(&self, code: u8) -> Option<char> {
        self.chars[code as usize]
    }

    pub fn code_to_glyph_name(&self, code: u8) -> Option<&str> {
        self.names[code as usize].as_deref()
    }

    pub fn code_to_glyph_name_or_default(&self, code: u8) -> Option<String> {
        if let Some(ref name) = self.names[code as usize] {
            return Some(name.clone());
        }
        let ch = self.chars[code as usize]?;
        let name = match ch {
            ' ' => "space",
            '!' => "exclam",
            '"' => "quotedbl",
            '#' => "numbersign",
            '$' => "dollar",
            '%' => "percent",
            '&' => "ampersand",
            '\'' => "quotesingle",
            '(' => "parenleft",
            ')' => "parenright",
            '*' => "asterisk",
            '+' => "plus",
            ',' => "comma",
            '-' => "hyphen",
            '.' => "period",
            '/' => "slash",
            '0' => "zero",
            '1' => "one",
            '2' => "two",
            '3' => "three",
            '4' => "four",
            '5' => "five",
            '6' => "six",
            '7' => "seven",
            '8' => "eight",
            '9' => "nine",
            ':' => "colon",
            ';' => "semicolon",
            '<' => "less",
            '=' => "equal",
            '>' => "greater",
            '?' => "question",
            '@' => "at",
            '[' => "bracketleft",
            '\\' => "backslash",
            ']' => "bracketright",
            '^' => "asciicircum",
            '_' => "underscore",
            '`' => "grave",
            '{' => "braceleft",
            '|' => "bar",
            '}' => "braceright",
            '~' => "asciitilde",
            'A'..='Z' | 'a'..='z' => return Some(ch.to_string()),
            _ => return None,
        };
        Some(name.to_string())
    }
}

/// Core Adobe Glyph List mapping (ASCII, Latin-1, ligatures, punctuation, math/Greek, `uniXXXX`).
pub fn glyph_name_to_char(name: &str) -> Option<char> {
    if name.len() == 1 {
        return name.chars().next();
    }
    if let Some(hex) = name.strip_prefix("uni")
        && hex.len() == 4
        && let Ok(v) = u32::from_str_radix(hex, 16)
    {
        return char::from_u32(v);
    }
    if let Some(hex) = name.strip_prefix('u')
        && (4..=6).contains(&hex.len())
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
        && let Ok(v) = u32::from_str_radix(hex, 16)
    {
        return char::from_u32(v);
    }

    match name {
        "space" | "nbspace" => Some(' '),
        "exclam" => Some('!'),
        "quotedbl" => Some('"'),
        "numbersign" => Some('#'),
        "dollar" => Some('$'),
        "percent" => Some('%'),
        "ampersand" => Some('&'),
        "quotesingle" => Some('\''),
        "quoteright" => Some('\u{2019}'),
        "quoteleft" => Some('\u{2018}'),
        "quotedblleft" => Some('\u{201C}'),
        "quotedblright" => Some('\u{201D}'),
        "quotedblbase" => Some('\u{201E}'),
        "quotesinglbase" => Some('\u{201A}'),
        "guilsinglleft" => Some('\u{2039}'),
        "guilsinglright" => Some('\u{203A}'),
        "guillemotleft" => Some('\u{00AB}'),
        "guillemotright" => Some('\u{00BB}'),
        "parenleft" => Some('('),
        "parenright" => Some(')'),
        "asterisk" => Some('*'),
        "plus" => Some('+'),
        "comma" => Some(','),
        "hyphen" => Some('-'),
        "minus" => Some('\u{2212}'),
        "endash" => Some('\u{2013}'),
        "emdash" => Some('\u{2014}'),
        "period" => Some('.'),
        "slash" => Some('/'),
        "fraction" => Some('\u{2044}'),
        "zero" => Some('0'),
        "one" => Some('1'),
        "two" => Some('2'),
        "three" => Some('3'),
        "four" => Some('4'),
        "five" => Some('5'),
        "six" => Some('6'),
        "seven" => Some('7'),
        "eight" => Some('8'),
        "nine" => Some('9'),
        "colon" => Some(':'),
        "semicolon" => Some(';'),
        "less" => Some('<'),
        "equal" => Some('='),
        "greater" => Some('>'),
        "question" => Some('?'),
        "at" => Some('@'),
        "bracketleft" => Some('['),
        "backslash" => Some('\\'),
        "bracketright" => Some(']'),
        "asciicircum" => Some('^'),
        "underscore" => Some('_'),
        "grave" => Some('`'),
        "braceleft" => Some('{'),
        "bar" => Some('|'),
        "braceright" => Some('}'),
        "asciitilde" => Some('~'),
        "bullet" => Some('\u{2022}'),
        "periodcentered" => Some('\u{00B7}'),
        "ellipsis" => Some('\u{2026}'),
        "dagger" => Some('\u{2020}'),
        "daggerdbl" => Some('\u{2021}'),
        "perthousand" => Some('\u{2030}'),
        "Euro" => Some('\u{20AC}'),
        "copyright" => Some('\u{00A9}'),
        "registered" => Some('\u{00AE}'),
        "trademark" => Some('\u{2122}'),
        "degree" => Some('\u{00B0}'),
        "section" => Some('\u{00A7}'),
        "paragraph" => Some('\u{00B6}'),
        "plusminus" => Some('\u{00B1}'),
        "multiply" => Some('\u{00D7}'),
        "divide" => Some('\u{00F7}'),
        "lessequal" => Some('\u{2264}'),
        "greaterequal" => Some('\u{2265}'),
        "notequal" => Some('\u{2260}'),
        "approxequal" => Some('\u{2248}'),
        "infinity" => Some('\u{221E}'),
        "arrowright" => Some('\u{2192}'),
        "arrowleft" => Some('\u{2190}'),
        "arrowup" => Some('\u{2191}'),
        "arrowdown" => Some('\u{2193}'),
        "arrowdblright" => Some('\u{21D2}'),
        "fi" => Some('\u{FB01}'),
        "fl" => Some('\u{FB02}'),
        "ff" => Some('\u{FB00}'),
        "ffi" => Some('\u{FB03}'),
        "ffl" => Some('\u{FB04}'),
        "dotlessi" => Some('\u{0131}'),
        "germandbls" => Some('\u{00DF}'),
        "ae" => Some('\u{00E6}'),
        "AE" => Some('\u{00C6}'),
        "oe" => Some('\u{0153}'),
        "OE" => Some('\u{0152}'),
        "oslash" => Some('\u{00F8}'),
        "Oslash" => Some('\u{00D8}'),
        "lslash" => Some('\u{0142}'),
        "Lslash" => Some('\u{0141}'),
        "adieresis" => Some('\u{00E4}'),
        "odieresis" => Some('\u{00F6}'),
        "udieresis" => Some('\u{00FC}'),
        "Adieresis" => Some('\u{00C4}'),
        "Odieresis" => Some('\u{00D6}'),
        "Udieresis" => Some('\u{00DC}'),
        "eacute" => Some('\u{00E9}'),
        "egrave" => Some('\u{00E8}'),
        "aacute" => Some('\u{00E1}'),
        "agrave" => Some('\u{00E0}'),
        "ccedilla" => Some('\u{00E7}'),
        "ntilde" => Some('\u{00F1}'),
        "alpha" => Some('\u{03B1}'),
        "beta" => Some('\u{03B2}'),
        "gamma" => Some('\u{03B3}'),
        "delta" => Some('\u{03B4}'),
        "epsilon" => Some('\u{03B5}'),
        "lambda" => Some('\u{03BB}'),
        "mu" => Some('\u{03BC}'),
        "pi" => Some('\u{03C0}'),
        "sigma" => Some('\u{03C3}'),
        "tau" => Some('\u{03C4}'),
        "omega" => Some('\u{03C9}'),
        "Delta" => Some('\u{0394}'),
        "Sigma" => Some('\u{03A3}'),
        "Omega" => Some('\u{03A9}'),
        "summation" => Some('\u{2211}'),
        "product" => Some('\u{220F}'),
        "integral" => Some('\u{222B}'),
        "radical" => Some('\u{221A}'),
        "partialdiff" => Some('\u{2202}'),
        "element" => Some('\u{2208}'),
        "universal" => Some('\u{2200}'),
        "existential" => Some('\u{2203}'),
        "circumflex" => Some('\u{02C6}'),
        "tilde" => Some('\u{02DC}'),
        "acute" => Some('\u{00B4}'),
        "dieresis" => Some('\u{00A8}'),
        "cedilla" => Some('\u{00B8}'),
        "macron" => Some('\u{00AF}'),
        _ => None,
    }
}
