use crate::error::{PdfError, Result};
use crate::object::{PdfDict, PdfObject, PdfStream};
use flate2::read::{DeflateDecoder, ZlibDecoder};
use std::io::Read;
use weezl::{BitOrder, decode::Decoder as LzwDecoder};

pub fn decode_stream(stream: &PdfStream) -> Result<Vec<u8>> {
    let filters = stream_filters(stream)?;
    if filters.is_empty() {
        return Ok(stream.data.clone());
    }

    let parms_list: Vec<Option<&PdfDict>> = match stream.dict.get("DecodeParms") {
        None => vec![None; filters.len()],
        Some(PdfObject::Dictionary(d)) => vec![Some(d)],
        Some(PdfObject::Array(arr)) => arr.iter().map(PdfObject::as_dict).collect(),
        Some(_) => vec![None; filters.len()],
    };

    let mut current = stream.data.clone();
    for (idx, filter) in filters.iter().enumerate() {
        let parms = parms_list.get(idx).copied().flatten();
        current = apply_filter(filter, &current, parms)?;
    }
    Ok(current)
}

pub fn stream_filters(stream: &PdfStream) -> Result<Vec<String>> {
    match stream.dict.get("Filter") {
        None => Ok(Vec::new()),
        Some(PdfObject::Name(n)) => Ok(vec![n.clone()]),
        Some(PdfObject::Array(arr)) => Ok(arr
            .iter()
            .filter_map(PdfObject::as_name)
            .map(ToOwned::to_owned)
            .collect()),
        Some(other) => Err(PdfError::StreamDecode(format!(
            "invalid /Filter value: {other}"
        ))),
    }
}

fn apply_filter(name: &str, data: &[u8], parms: Option<&PdfDict>) -> Result<Vec<u8>> {
    match name {
        "FlateDecode" | "Fl" => {
            let raw = decode_flate(data)?;
            apply_predictor_if_needed(raw, parms, "FlateDecode")
        }
        "LZWDecode" | "LZW" => {
            let early_change = parms
                .and_then(|p| p.get("EarlyChange"))
                .and_then(PdfObject::as_i64)
                .unwrap_or(1);
            let raw = decode_lzw(data, early_change != 0)?;
            apply_predictor_if_needed(raw, parms, "LZWDecode")
        }
        "RunLengthDecode" | "RL" => decode_run_length(data),
        "CCITTFaxDecode" | "CCF" => decode_ccitt_fax(data, parms),
        "ASCIIHexDecode" | "AHx" => decode_ascii_hex(data),
        "ASCII85Decode" | "A85" => decode_ascii_85(data),
        "Crypt" => Ok(data.to_vec()),
        other => Err(PdfError::UnsupportedFeature {
            category: "Filter".to_string(),
            name: other.to_string(),
        }),
    }
}

fn apply_predictor_if_needed(
    raw: Vec<u8>,
    parms: Option<&PdfDict>,
    filter_name: &str,
) -> Result<Vec<u8>> {
    let Some(p) = parms else {
        return Ok(raw);
    };
    let predictor = p
        .get("Predictor")
        .and_then(PdfObject::as_i64)
        .unwrap_or(1);
    if (10..=15).contains(&predictor) {
        let columns = p
            .get("Columns")
            .and_then(PdfObject::as_i64)
            .unwrap_or(1)
            .max(1) as usize;
        let colors = p
            .get("Colors")
            .and_then(PdfObject::as_i64)
            .unwrap_or(1)
            .max(1) as usize;
        let bpc = p
            .get("BitsPerComponent")
            .and_then(PdfObject::as_i64)
            .unwrap_or(8)
            .max(1) as usize;
        unfilter_png_predictor(&raw, columns, colors, bpc)
    } else if predictor == 2 {
        let columns = p
            .get("Columns")
            .and_then(PdfObject::as_i64)
            .unwrap_or(1)
            .max(1) as usize;
        let colors = p
            .get("Colors")
            .and_then(PdfObject::as_i64)
            .unwrap_or(1)
            .max(1) as usize;
        let bpc = p
            .get("BitsPerComponent")
            .and_then(PdfObject::as_i64)
            .unwrap_or(8)
            .max(1) as usize;
        Ok(unfilter_tiff_predictor2(&raw, columns, colors, bpc))
    } else if predictor == 1 {
        Ok(raw)
    } else {
        Err(PdfError::StreamDecode(format!(
            "unsupported {filter_name} Predictor {predictor}"
        )))
    }
}

pub fn decode_flate(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    if ZlibDecoder::new(data).read_to_end(&mut out).is_ok() {
        return Ok(out);
    }
    out.clear();
    DeflateDecoder::new(data)
        .read_to_end(&mut out)
        .map_err(|e| PdfError::StreamDecode(format!("FlateDecode failed: {e}")))?;
    Ok(out)
}

pub fn decode_lzw(data: &[u8], early_change: bool) -> Result<Vec<u8>> {
    let mut decoder = if early_change {
        LzwDecoder::with_tiff_size_switch(BitOrder::Msb, 8)
    } else {
        LzwDecoder::new(BitOrder::Msb, 8)
    };
    decoder
        .decode(data)
        .map_err(|e| PdfError::StreamDecode(format!("LZWDecode failed: {e:?}")))
}

pub fn decode_ccitt_fax(data: &[u8], parms: Option<&PdfDict>) -> Result<Vec<u8>> {
    let k = parms
        .and_then(|p| p.get("K"))
        .and_then(PdfObject::as_i64)
        .unwrap_or(0);
    let columns = parms
        .and_then(|p| p.get("Columns"))
        .and_then(PdfObject::as_i64)
        .unwrap_or(1728)
        .max(1) as u32;
    let rows = parms
        .and_then(|p| p.get("Rows"))
        .and_then(PdfObject::as_i64)
        .unwrap_or(0)
        .max(0) as usize;
    let black_is_1 = parms
        .and_then(|p| p.get("BlackIs1"))
        .and_then(|o| match o {
            PdfObject::Bool(b) => Some(*b),
            _ => None,
        })
        .unwrap_or(false);

    let row_bytes = (columns as usize).div_ceil(8);
    let mut out = Vec::new();
    let mut line_count = 0usize;

    let mut push_line = |transitions: &[u32]| {
        if rows > 0 && line_count >= rows {
            return;
        }
        let mut row = vec![0u8; row_bytes];
        for (x, color) in fax::decoder::pels(transitions, columns).enumerate() {
            let bit = match (color, black_is_1) {
                (fax::Color::Black, false) => 0u8,
                (fax::Color::White, false) => 1u8,
                (fax::Color::Black, true) => 1u8,
                (fax::Color::White, true) => 0u8,
            };
            if bit == 1 {
                row[x / 8] |= 1 << (7 - (x % 8));
            }
        }
        out.extend_from_slice(&row);
        line_count += 1;
    };

    if k < 0 {
        let height_opt = if rows > 0 { Some(rows as u32) } else { None };
        let _ = fax::decoder::decode_g4(data.iter().copied(), columns, height_opt, |t| {
            push_line(t);
        });
    } else {
        let _ = fax::decoder::decode_g3(data.iter().copied(), |t| {
            push_line(t);
        });
    }

    if out.is_empty() && rows > 0 {
        return Err(PdfError::StreamDecode(
            "CCITTFaxDecode produced 0 scanlines".to_string(),
        ));
    }

    // Pad missing trailing rows with white (or black if BlackIs1) if short.
    if rows > 0 && line_count < rows {
        let pad_byte = if black_is_1 { 0x00 } else { 0xFF };
        out.resize(rows * row_bytes, pad_byte);
    }

    Ok(out)
}

pub fn decode_run_length(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let len = data[i];
        i += 1;
        match len {
            0..=127 => {
                let count = (len as usize) + 1;
                if i + count > data.len() {
                    out.extend_from_slice(&data[i..]);
                    break;
                }
                out.extend_from_slice(&data[i..i + count]);
                i += count;
            }
            128 => break, // EOD
            129..=255 => {
                let count = 257usize - (len as usize);
                let Some(&byte) = data.get(i) else {
                    break;
                };
                i += 1;
                out.resize(out.len() + count, byte);
            }
        }
    }
    Ok(out)
}

fn unfilter_tiff_predictor2(data: &[u8], columns: usize, colors: usize, bpc: usize) -> Vec<u8> {
    if bpc != 8 || columns == 0 || colors == 0 {
        return data.to_vec();
    }
    let row_bytes = columns * colors;
    let mut out = data.to_vec();
    for row in out.chunks_mut(row_bytes) {
        for i in colors..row.len() {
            row[i] = row[i].wrapping_add(row[i - colors]);
        }
    }
    out
}

fn unfilter_png_predictor(data: &[u8], columns: usize, colors: usize, bpc: usize) -> Result<Vec<u8>> {
    let bpp = (colors * bpc).div_ceil(8).max(1);
    let row_bytes = (columns * colors * bpc).div_ceil(8);
    let stride = row_bytes + 1;

    if row_bytes == 0 || data.is_empty() {
        return Ok(Vec::new());
    }
    if !data.len().is_multiple_of(stride) {
        return Err(PdfError::StreamDecode(format!(
            "PNG predictor data length {} is not a multiple of stride {}",
            data.len(),
            stride
        )));
    }

    let rows = data.len() / stride;
    let mut out = Vec::with_capacity(rows * row_bytes);
    let mut prev = vec![0u8; row_bytes];
    let mut curr = vec![0u8; row_bytes];

    for r in 0..rows {
        let src = &data[r * stride..(r + 1) * stride];
        let filter_type = src[0];
        let row_src = &src[1..];

        match filter_type {
            0 => curr.copy_from_slice(row_src),
            1 => {
                for i in 0..row_bytes {
                    let left = if i >= bpp { curr[i - bpp] } else { 0 };
                    curr[i] = row_src[i].wrapping_add(left);
                }
            }
            2 => {
                for i in 0..row_bytes {
                    curr[i] = row_src[i].wrapping_add(prev[i]);
                }
            }
            3 => {
                for i in 0..row_bytes {
                    let left = if i >= bpp { curr[i - bpp] as u16 } else { 0 };
                    let up = prev[i] as u16;
                    curr[i] = row_src[i].wrapping_add(((left + up) / 2) as u8);
                }
            }
            4 => {
                for i in 0..row_bytes {
                    let a = if i >= bpp { curr[i - bpp] } else { 0 };
                    let b = prev[i];
                    let c = if i >= bpp { prev[i - bpp] } else { 0 };
                    curr[i] = row_src[i].wrapping_add(paeth_predictor(a, b, c));
                }
            }
            other => {
                return Err(PdfError::StreamDecode(format!(
                    "invalid PNG predictor filter byte {other} at row {r}"
                )));
            }
        }

        out.extend_from_slice(&curr);
        std::mem::swap(&mut prev, &mut curr);
    }

    Ok(out)
}

#[inline]
fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let ai = a as i32;
    let bi = b as i32;
    let ci = c as i32;
    let p = ai + bi - ci;
    let pa = (p - ai).abs();
    let pb = (p - bi).abs();
    let pc = (p - ci).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

pub fn decode_ascii_hex(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut high: Option<u8> = None;

    for &b in data {
        if b == b'>' {
            break;
        }
        if b.is_ascii_whitespace() || b == 0 {
            continue;
        }
        let v = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => {
                return Err(PdfError::StreamDecode(format!(
                    "invalid ASCIIHexDecode byte 0x{b:02X}"
                )));
            }
        };
        match high {
            None => high = Some(v),
            Some(h) => {
                out.push((h << 4) | v);
                high = None;
            }
        }
    }
    if let Some(h) = high {
        out.push(h << 4);
    }
    Ok(out)
}

pub fn decode_ascii_85(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut group = [0u8; 5];
    let mut count = 0usize;
    let mut i = 0usize;

    while i < data.len() {
        let b = data[i];
        i += 1;
        if b.is_ascii_whitespace() || b == 0 {
            continue;
        }
        if b == b'~' {
            if data.get(i) == Some(&b'>') {
                break;
            }
            return Err(PdfError::StreamDecode(
                "unexpected '~' in ASCII85Decode stream".to_string(),
            ));
        }
        if b == b'z' {
            if count != 0 {
                return Err(PdfError::StreamDecode(
                    "'z' inside partial ASCII85Decode group".to_string(),
                ));
            }
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&b) {
            return Err(PdfError::StreamDecode(format!(
                "invalid ASCII85Decode byte 0x{b:02X}"
            )));
        }
        group[count] = b - b'!';
        count += 1;
        if count == 5 {
            let mut val: u64 = 0;
            for &d in &group {
                val = val * 85 + d as u64;
            }
            let val32 = u32::try_from(val).map_err(|_| {
                PdfError::StreamDecode("ASCII85Decode group overflow".to_string())
            })?;
            out.extend_from_slice(&val32.to_be_bytes());
            count = 0;
        }
    }

    if count > 0 {
        if count == 1 {
            return Err(PdfError::StreamDecode(
                "invalid single trailing byte in ASCII85Decode".to_string(),
            ));
        }
        for d in &mut group[count..] {
            *d = 84; // pad with 'u' - '!'
        }
        let mut val: u64 = 0;
        for &d in &group {
            val = val * 85 + d as u64;
        }
        let val32 = u32::try_from(val)
            .map_err(|_| PdfError::StreamDecode("ASCII85Decode final group overflow".to_string()))?;
        let bytes = val32.to_be_bytes();
        out.extend_from_slice(&bytes[..count - 1]);
    }

    Ok(out)
}
