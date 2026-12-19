use crate::object::{ObjRef, PdfDict, PdfObject};
use std::collections::HashMap;

/// Standard 32-byte PDF password padding string (ISO 32000-1 §7.6.3.3).
const PDF_PADDING: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
    0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CipherMethod {
    None,
    Rc4,
    Aes128,
}

#[derive(Clone, Debug)]
pub struct StandardDecryptor {
    file_key: Vec<u8>,
    stm_method: CipherMethod,
    str_method: CipherMethod,
    encrypt_metadata: bool,
    crypt_filters: HashMap<String, CipherMethod>,
}

impl StandardDecryptor {
    /// Builds a decryptor from a PDF `/Encrypt` dictionary, trailer `/ID[0]`, and user password.
    ///
    /// Supports Standard Security Handler revisions R=2, R=3, R=4 (V=1, V=2, V=4) with RC4 and
    /// AES-128-CBC. Returns `None` for unsupported handlers/versions or wrong passwords.
    pub fn from_encrypt_dict(
        encrypt_dict: &PdfDict,
        file_id0: &[u8],
        password: &[u8],
    ) -> Option<Self> {
        if let Some(filter) = encrypt_dict.get("Filter").and_then(PdfObject::as_name)
            && filter != "Standard"
        {
            return None;
        }

        let v = encrypt_dict.get("V").and_then(PdfObject::as_i64)?;
        let r = encrypt_dict.get("R").and_then(PdfObject::as_i64)?;
        if !matches!(v, 1 | 2 | 4) || !matches!(r, 2..=4) {
            return None;
        }

        let o = encrypt_dict.get("O").and_then(PdfObject::as_bytes)?;
        let u = encrypt_dict.get("U").and_then(PdfObject::as_bytes)?;
        let p = encrypt_dict.get("P").and_then(PdfObject::as_i64)?;
        if o.len() < 32 {
            return None;
        }
        let min_u = if r >= 3 { 16 } else { 32 };
        if u.len() < min_u {
            return None;
        }

        let encrypt_metadata = !matches!(encrypt_dict.get("EncryptMetadata"), Some(PdfObject::Bool(false)));

        let mut crypt_filters = HashMap::new();
        crypt_filters.insert("Identity".to_string(), CipherMethod::None);
        let mut cf_key_len_bytes: Option<usize> = None;

        if v == 4
            && let Some(cf_dict) = encrypt_dict.get("CF").and_then(PdfObject::as_dict)
        {
            for (name, val) in cf_dict {
                if let Some(entry) = val.as_dict() {
                    let method = match entry.get("CFM").and_then(PdfObject::as_name) {
                        Some("V2") => CipherMethod::Rc4,
                        Some("AESV2") => CipherMethod::Aes128,
                        _ => CipherMethod::None,
                    };
                    crypt_filters.insert(name.clone(), method);
                    if cf_key_len_bytes.is_none()
                        && let Some(l) = entry.get("Length").and_then(PdfObject::as_i64)
                        && l > 0
                    {
                        let len = l as usize;
                        // Per ISO 32000-1 Table 25, /CF /Length is in bytes (typically 5..16),
                        // though some writers emit bits (e.g. 128).
                        cf_key_len_bytes = Some(if len >= 40 { len / 8 } else { len });
                    }
                }
            }
        }

        let (stm_method, str_method) = if v == 4 {
            let stm_name = encrypt_dict
                .get("StmF")
                .and_then(PdfObject::as_name)
                .unwrap_or("Identity");
            let str_name = encrypt_dict
                .get("StrF")
                .and_then(PdfObject::as_name)
                .unwrap_or("Identity");
            (
                crypt_filters
                    .get(stm_name)
                    .copied()
                    .unwrap_or(CipherMethod::None),
                crypt_filters
                    .get(str_name)
                    .copied()
                    .unwrap_or(CipherMethod::None),
            )
        } else {
            (CipherMethod::Rc4, CipherMethod::Rc4)
        };

        let key_len = match v {
            1 => 5,
            2 => {
                if let Some(bits) = encrypt_dict.get("Length").and_then(PdfObject::as_i64)
                    && bits >= 40
                {
                    (bits as usize / 8).clamp(5, 16)
                } else {
                    5
                }
            }
            4 => {
                if let Some(len) = encrypt_dict.get("Length").and_then(PdfObject::as_i64)
                    && len > 0
                {
                    let l = len as usize;
                    let bytes = if l >= 40 { l / 8 } else { l };
                    bytes.clamp(5, 16)
                } else if let Some(bytes) = cf_key_len_bytes {
                    bytes.clamp(5, 16)
                } else {
                    16
                }
            }
            _ => return None,
        };

        // Algorithm 2: Computing the encryption key.
        let padded_pw = pad_password(password);
        let mut h_input = Vec::with_capacity(32 + 32 + 4 + file_id0.len() + 4);
        h_input.extend_from_slice(&padded_pw);
        h_input.extend_from_slice(&o[..32]);
        h_input.extend_from_slice(&(p as i32).to_le_bytes());
        h_input.extend_from_slice(file_id0);
        if r >= 4 && !encrypt_metadata {
            h_input.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        }
        let mut digest = md5(&h_input);
        if r >= 3 {
            for _ in 0..50 {
                digest = md5(&digest[..key_len]);
            }
        }
        let file_key = digest[..key_len].to_vec();

        // Algorithm 4 (R=2) / Algorithm 5 (R=3/4): Verify user password against /U.
        let verified = if r == 2 {
            rc4(&file_key, &PDF_PADDING) == u[..32]
        } else {
            let mut u_input = Vec::with_capacity(32 + file_id0.len());
            u_input.extend_from_slice(&PDF_PADDING);
            u_input.extend_from_slice(file_id0);
            let u_hash = md5(&u_input);
            let mut val = rc4(&file_key, &u_hash);
            let mut round_key = vec![0u8; file_key.len()];
            for i in 1u8..=19 {
                for (dst, &src) in round_key.iter_mut().zip(file_key.iter()) {
                    *dst = src ^ i;
                }
                val = rc4(&round_key, &val);
            }
            val[..16] == u[..16]
        };

        if !verified {
            return None;
        }

        Some(Self {
            file_key,
            stm_method,
            str_method,
            encrypt_metadata,
            crypt_filters,
        })
    }

    /// Decrypts raw bytes belonging to `obj_num`/`gen_num` using ISO 32000-1 Algorithm 1.
    pub fn decrypt_bytes(
        &self,
        obj_num: u32,
        gen_num: u16,
        method: CipherMethod,
        data: &[u8],
    ) -> Vec<u8> {
        if method == CipherMethod::None || data.is_empty() {
            return data.to_vec();
        }

        let mut key_input = Vec::with_capacity(self.file_key.len() + 9);
        key_input.extend_from_slice(&self.file_key);
        let obj_le = obj_num.to_le_bytes();
        key_input.extend_from_slice(&obj_le[..3]);
        let gen_le = gen_num.to_le_bytes();
        key_input.extend_from_slice(&gen_le[..2]);
        if method == CipherMethod::Aes128 {
            key_input.extend_from_slice(b"sAlT");
        }
        let digest = md5(&key_input);
        let obj_key_len = (self.file_key.len() + 5).min(16);
        let obj_key = &digest[..obj_key_len];

        match method {
            CipherMethod::None => data.to_vec(),
            CipherMethod::Rc4 => rc4(obj_key, data),
            CipherMethod::Aes128 => {
                if data.len() < 16 {
                    return Vec::new();
                }
                let mut key16 = [0u8; 16];
                key16[..obj_key.len()].copy_from_slice(obj_key);
                let mut iv = [0u8; 16];
                iv.copy_from_slice(&data[..16]);
                aes128_cbc_decrypt(&key16, &iv, &data[16..])
            }
        }
    }

    /// Recursively decrypts strings and stream payloads inside an indirect object.
    pub fn decrypt_object(&self, obj: &mut PdfObject, obj_ref: ObjRef) {
        match obj {
            PdfObject::String(bytes) => {
                if self.str_method != CipherMethod::None {
                    *bytes = self.decrypt_bytes(
                        obj_ref.num,
                        obj_ref.generation,
                        self.str_method,
                        bytes,
                    );
                }
            }
            PdfObject::Array(items) => {
                for item in items {
                    self.decrypt_object(item, obj_ref);
                }
            }
            PdfObject::Dictionary(dict) => {
                for val in dict.values_mut() {
                    self.decrypt_object(val, obj_ref);
                }
            }
            PdfObject::Stream(stream) => {
                for val in stream.dict.values_mut() {
                    self.decrypt_object(val, obj_ref);
                }

                let stream_type = stream.dict.get("Type").and_then(PdfObject::as_name);
                if stream_type == Some("XRef") {
                    return;
                }
                if !self.encrypt_metadata && stream_type == Some("Metadata") {
                    return;
                }

                let method = self.stream_cipher_method(&stream.dict);
                if method != CipherMethod::None {
                    stream.data = self.decrypt_bytes(
                        obj_ref.num,
                        obj_ref.generation,
                        method,
                        &stream.data,
                    );
                }
            }
            _ => {}
        }
    }

    fn stream_cipher_method(&self, dict: &PdfDict) -> CipherMethod {
        let first_is_crypt = match dict.get("Filter") {
            Some(PdfObject::Name(n)) => n == "Crypt",
            Some(PdfObject::Array(arr)) => arr.first().and_then(PdfObject::as_name) == Some("Crypt"),
            _ => false,
        };
        if !first_is_crypt {
            return self.stm_method;
        }

        let parms_dict = match dict.get("DecodeParms") {
            Some(PdfObject::Dictionary(d)) => Some(d),
            Some(PdfObject::Array(arr)) => arr.first().and_then(PdfObject::as_dict),
            _ => None,
        };
        let cf_name = parms_dict
            .and_then(|d| d.get("Name"))
            .and_then(PdfObject::as_name)
            .unwrap_or("Identity");
        self.crypt_filters
            .get(cf_name)
            .copied()
            .unwrap_or(CipherMethod::None)
    }
}

fn pad_password(password: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let take = password.len().min(32);
    out[..take].copy_from_slice(&password[..take]);
    if take < 32 {
        out[take..].copy_from_slice(&PDF_PADDING[..32 - take]);
    }
    out
}

/// Pure-Rust MD5 digest (RFC 1321).
pub(crate) fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (idx, word) in m.iter_mut().enumerate() {
            let off = idx * 4;
            *word = u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }

        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// Pure-Rust RC4 stream cipher.
pub(crate) fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    if key.is_empty() {
        return data.to_vec();
    }
    let mut s = [0u8; 256];
    for (i, slot) in s.iter_mut().enumerate() {
        *slot = i as u8;
    }
    let mut j: usize = 0;
    for i in 0..256 {
        j = (j + s[i] as usize + key[i % key.len()] as usize) & 0xFF;
        s.swap(i, j);
    }

    let mut i: usize = 0;
    j = 0;
    let mut out = Vec::with_capacity(data.len());
    for &b in data {
        i = (i + 1) & 0xFF;
        j = (j + s[i] as usize) & 0xFF;
        s.swap(i, j);
        let k = s[(s[i] as usize + s[j] as usize) & 0xFF];
        out.push(b ^ k);
    }
    out
}

const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const AES_INV_SBOX: [u8; 256] = [
    0x52, 0x09, 0x6a, 0xd5, 0x30, 0x36, 0xa5, 0x38, 0xbf, 0x40, 0xa3, 0x9e, 0x81, 0xf3, 0xd7, 0xfb,
    0x7c, 0xe3, 0x39, 0x82, 0x9b, 0x2f, 0xff, 0x87, 0x34, 0x8e, 0x43, 0x44, 0xc4, 0xde, 0xe9, 0xcb,
    0x54, 0x7b, 0x94, 0x32, 0xa6, 0xc2, 0x23, 0x3d, 0xee, 0x4c, 0x95, 0x0b, 0x42, 0xfa, 0xc3, 0x4e,
    0x08, 0x2e, 0xa1, 0x66, 0x28, 0xd9, 0x24, 0xb2, 0x76, 0x5b, 0xa2, 0x49, 0x6d, 0x8b, 0xd1, 0x25,
    0x72, 0xf8, 0xf6, 0x64, 0x86, 0x68, 0x98, 0x16, 0xd4, 0xa4, 0x5c, 0xcc, 0x5d, 0x65, 0xb6, 0x92,
    0x6c, 0x70, 0x48, 0x50, 0xfd, 0xed, 0xb9, 0xda, 0x5e, 0x15, 0x46, 0x57, 0xa7, 0x8d, 0x9d, 0x84,
    0x90, 0xd8, 0xab, 0x00, 0x8c, 0xbc, 0xd3, 0x0a, 0xf7, 0xe4, 0x58, 0x05, 0xb8, 0xb3, 0x45, 0x06,
    0xd0, 0x2c, 0x1e, 0x8f, 0xca, 0x3f, 0x0f, 0x02, 0xc1, 0xaf, 0xbd, 0x03, 0x01, 0x13, 0x8a, 0x6b,
    0x3a, 0x91, 0x11, 0x41, 0x4f, 0x67, 0xdc, 0xea, 0x97, 0xf2, 0xcf, 0xce, 0xf0, 0xb4, 0xe6, 0x73,
    0x96, 0xac, 0x74, 0x22, 0xe7, 0xad, 0x35, 0x85, 0xe2, 0xf9, 0x37, 0xe8, 0x1c, 0x75, 0xdf, 0x6e,
    0x47, 0xf1, 0x1a, 0x71, 0x1d, 0x29, 0xc5, 0x89, 0x6f, 0xb7, 0x62, 0x0e, 0xaa, 0x18, 0xbe, 0x1b,
    0xfc, 0x56, 0x3e, 0x4b, 0xc6, 0xd2, 0x79, 0x20, 0x9a, 0xdb, 0xc0, 0xfe, 0x78, 0xcd, 0x5a, 0xf4,
    0x1f, 0xdd, 0xa8, 0x33, 0x88, 0x07, 0xc7, 0x31, 0xb1, 0x12, 0x10, 0x59, 0x27, 0x80, 0xec, 0x5f,
    0x60, 0x51, 0x7f, 0xa9, 0x19, 0xb5, 0x4a, 0x0d, 0x2d, 0xe5, 0x7a, 0x9f, 0x93, 0xc9, 0x9c, 0xef,
    0xa0, 0xe0, 0x3b, 0x4d, 0xae, 0x2a, 0xf5, 0xb0, 0xc8, 0xeb, 0xbb, 0x3c, 0x83, 0x53, 0x99, 0x61,
    0x17, 0x2b, 0x04, 0x7e, 0xba, 0x77, 0xd6, 0x26, 0xe1, 0x69, 0x14, 0x63, 0x55, 0x21, 0x0c, 0x7d,
];

const AES_RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (((x >> 7) & 1) * 0x1b)
}

#[inline]
fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

fn aes128_expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut rk = [[0u8; 16]; 11];
    rk[0] = *key;
    for r in 1..=10 {
        let prev = rk[r - 1];
        let mut cur = [0u8; 16];
        // RotWord + SubWord + Rcon
        cur[0] = prev[0] ^ AES_SBOX[prev[13] as usize] ^ AES_RCON[r - 1];
        cur[1] = prev[1] ^ AES_SBOX[prev[14] as usize];
        cur[2] = prev[2] ^ AES_SBOX[prev[15] as usize];
        cur[3] = prev[3] ^ AES_SBOX[prev[12] as usize];
        for i in 4..16 {
            cur[i] = prev[i] ^ cur[i - 4];
        }
        rk[r] = cur;
    }
    rk
}

fn aes128_decrypt_block(rk: &[[u8; 16]; 11], block: &[u8; 16]) -> [u8; 16] {
    let mut s = [0u8; 16];
    for i in 0..16 {
        s[i] = block[i] ^ rk[10][i];
    }

    for r in (1..=9).rev() {
        inv_shift_rows(&mut s);
        for b in &mut s {
            *b = AES_INV_SBOX[*b as usize];
        }
        for i in 0..16 {
            s[i] ^= rk[r][i];
        }
        inv_mix_columns(&mut s);
    }

    inv_shift_rows(&mut s);
    for b in &mut s {
        *b = AES_INV_SBOX[*b as usize];
    }
    for i in 0..16 {
        s[i] ^= rk[0][i];
    }
    s
}

#[cfg(test)]
fn aes128_encrypt_block(rk: &[[u8; 16]; 11], block: &[u8; 16]) -> [u8; 16] {
    let mut s = [0u8; 16];
    for i in 0..16 {
        s[i] = block[i] ^ rk[0][i];
    }

    for round_key in rk.iter().take(10).skip(1) {
        for b in &mut s {
            *b = AES_SBOX[*b as usize];
        }
        shift_rows(&mut s);
        mix_columns(&mut s);
        for i in 0..16 {
            s[i] ^= round_key[i];
        }
    }

    for b in &mut s {
        *b = AES_SBOX[*b as usize];
    }
    shift_rows(&mut s);
    for i in 0..16 {
        s[i] ^= rk[10][i];
    }
    s
}

#[cfg(test)]
fn shift_rows(s: &mut [u8; 16]) {
    let t = *s;
    // Row 1
    s[1] = t[5];
    s[5] = t[9];
    s[9] = t[13];
    s[13] = t[1];
    // Row 2
    s[2] = t[10];
    s[6] = t[14];
    s[10] = t[2];
    s[14] = t[6];
    // Row 3
    s[3] = t[15];
    s[7] = t[3];
    s[11] = t[7];
    s[15] = t[11];
}

#[cfg(test)]
fn mix_columns(s: &mut [u8; 16]) {
    for c in 0..4 {
        let i = c * 4;
        let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
        s[i] = gmul(a0, 2) ^ gmul(a1, 3) ^ a2 ^ a3;
        s[i + 1] = a0 ^ gmul(a1, 2) ^ gmul(a2, 3) ^ a3;
        s[i + 2] = a0 ^ a1 ^ gmul(a2, 2) ^ gmul(a3, 3);
        s[i + 3] = gmul(a0, 3) ^ a1 ^ a2 ^ gmul(a3, 2);
    }
}

fn inv_shift_rows(s: &mut [u8; 16]) {
    let t = *s;
    // Row 1 (right shift by 1)
    s[1] = t[13];
    s[5] = t[1];
    s[9] = t[5];
    s[13] = t[9];
    // Row 2 (right shift by 2)
    s[2] = t[10];
    s[6] = t[14];
    s[10] = t[2];
    s[14] = t[6];
    // Row 3 (right shift by 3)
    s[3] = t[7];
    s[7] = t[11];
    s[11] = t[15];
    s[15] = t[3];
}

fn inv_mix_columns(s: &mut [u8; 16]) {
    for c in 0..4 {
        let i = c * 4;
        let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
        s[i] = gmul(a0, 0x0e) ^ gmul(a1, 0x0b) ^ gmul(a2, 0x0d) ^ gmul(a3, 0x09);
        s[i + 1] = gmul(a0, 0x09) ^ gmul(a1, 0x0e) ^ gmul(a2, 0x0b) ^ gmul(a3, 0x0d);
        s[i + 2] = gmul(a0, 0x0d) ^ gmul(a1, 0x09) ^ gmul(a2, 0x0e) ^ gmul(a3, 0x0b);
        s[i + 3] = gmul(a0, 0x0b) ^ gmul(a1, 0x0d) ^ gmul(a2, 0x09) ^ gmul(a3, 0x0e);
    }
}

/// Pure-Rust AES-128-CBC decryption with PKCS#7 unpadding.
pub(crate) fn aes128_cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], ciphertext: &[u8]) -> Vec<u8> {
    let usable = ciphertext.len() & !15;
    if usable == 0 {
        return Vec::new();
    }
    let rk = aes128_expand_key(key);
    let mut prev = *iv;
    let mut out = Vec::with_capacity(usable);

    for chunk in ciphertext[..usable].chunks_exact(16) {
        let mut blk = [0u8; 16];
        blk.copy_from_slice(chunk);
        let mut dec = aes128_decrypt_block(&rk, &blk);
        for i in 0..16 {
            dec[i] ^= prev[i];
        }
        out.extend_from_slice(&dec);
        prev = blk;
    }

    if let Some(&pad) = out.last() {
        let pad_len = pad as usize;
        if (1..=16).contains(&pad_len)
            && pad_len <= out.len()
            && out[out.len() - pad_len..].iter().all(|&b| b == pad)
        {
            out.truncate(out.len() - pad_len);
        }
    }

    out
}

#[cfg(test)]
pub(crate) fn aes128_cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let rk = aes128_expand_key(key);
    let pad_len = 16 - (plaintext.len() % 16);
    let mut padded = Vec::with_capacity(plaintext.len() + pad_len);
    padded.extend_from_slice(plaintext);
    padded.resize(plaintext.len() + pad_len, pad_len as u8);

    let mut prev = *iv;
    let mut out = Vec::with_capacity(padded.len());
    for chunk in padded.chunks_exact(16) {
        let mut blk = [0u8; 16];
        for i in 0..16 {
            blk[i] = chunk[i] ^ prev[i];
        }
        let enc = aes128_encrypt_block(&rk, &blk);
        out.extend_from_slice(&enc);
        prev = enc;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(s.len() / 2);
        let bytes = s.as_bytes();
        let mut i = 0;
        while i + 1 < bytes.len() {
            let pair = std::str::from_utf8(&bytes[i..i + 2]).unwrap();
            out.push(u8::from_str_radix(pair, 16).unwrap());
            i += 2;
        }
        out
    }

    #[test]
    fn md5_rfc1321_vectors() {
        assert_eq!(md5(b"").as_slice(), hex("d41d8cd98f00b204e9800998ecf8427e").as_slice());
        assert_eq!(md5(b"a").as_slice(), hex("0cc175b9c0f1b6a831c399e269772661").as_slice());
        assert_eq!(md5(b"abc").as_slice(), hex("900150983cd24fb0d6963f7d28e17f72").as_slice());
        assert_eq!(
            md5(b"message digest").as_slice(),
            hex("f96b697d7cb7938d525a2f31aaf161d0").as_slice()
        );
        assert_eq!(
            md5(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789").as_slice(),
            hex("d174ab98d277d9f5a5611c2c9f419d9f").as_slice()
        );
    }

    #[test]
    fn rc4_known_vectors() {
        assert_eq!(rc4(b"Key", b"Plaintext"), hex("bbf316e8d940af0ad3"));
        assert_eq!(rc4(b"Wiki", b"pedia"), hex("1021bf0420"));
        let ct = rc4(b"Secret", b"Attack at dawn");
        assert_eq!(rc4(b"Secret", &ct), b"Attack at dawn");
    }

    #[test]
    fn aes128_fips197_and_cbc_roundtrip() {
        // FIPS 197 Appendix B test vector
        let key: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
        let pt: [u8; 16] = hex("3243f6a8885a308d313198a2e0370734").try_into().unwrap();
        let expected_ct: [u8; 16] = hex("3925841d02dc09fbdc118597196a0b32").try_into().unwrap();
        let rk = aes128_expand_key(&key);
        assert_eq!(aes128_encrypt_block(&rk, &pt), expected_ct);
        assert_eq!(aes128_decrypt_block(&rk, &expected_ct), pt);

        // CBC roundtrip with PKCS#7 padding
        let iv: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        for msg in [
            b"".as_slice(),
            b"short".as_slice(),
            b"exact16bytesmsg!".as_slice(),
            b"1 0 0 rg 10 10 80 80 re f".as_slice(),
        ] {
            let ct = aes128_cbc_encrypt(&key, &iv, msg);
            let dec = aes128_cbc_decrypt(&key, &iv, &ct);
            assert_eq!(dec, msg);
        }

        // Guard against short/malformed ciphertext
        assert!(aes128_cbc_decrypt(&key, &iv, b"tiny").is_empty());
    }

    fn compute_v4_r4_keys(
        user_pw: &[u8],
        owner_hash: &[u8; 32],
        p: i32,
        file_id0: &[u8],
        encrypt_metadata: bool,
    ) -> ([u8; 16], [u8; 32]) {
        let padded_pw = pad_password(user_pw);
        let mut h_in = Vec::new();
        h_in.extend_from_slice(&padded_pw);
        h_in.extend_from_slice(owner_hash);
        h_in.extend_from_slice(&p.to_le_bytes());
        h_in.extend_from_slice(file_id0);
        if !encrypt_metadata {
            h_in.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        }
        let mut digest = md5(&h_in);
        for _ in 0..50 {
            digest = md5(&digest);
        }
        let mut u_in = Vec::new();
        u_in.extend_from_slice(&PDF_PADDING);
        u_in.extend_from_slice(file_id0);
        let mut val = rc4(&digest, &md5(&u_in));
        let mut rk = [0u8; 16];
        for i in 1u8..=19 {
            for (d, &s) in rk.iter_mut().zip(digest.iter()) {
                *d = s ^ i;
            }
            val = rc4(&rk, &val);
        }
        let mut u = [0u8; 32];
        u[..16].copy_from_slice(&val);
        (digest, u)
    }

    fn to_hex_upper(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02X}")).collect()
    }

    fn build_encrypted_v4_pdf(cfm: &str, encrypt_metadata: bool, content: &[u8]) -> Vec<u8> {
        use crate::{PdfDocument, RenderOptions, render_page};
        let _ = (PdfDocument::from_bytes, render_page, RenderOptions::default);

        let file_id0: [u8; 16] = [
            0x7c, 0x5c, 0x8d, 0x5a, 0x78, 0xa6, 0x48, 0x3d, 0x98, 0x1b, 0x86, 0x0b, 0xaa, 0xad,
            0xc0, 0x7d,
        ];
        let o = [0xAAu8; 32];
        let p: i32 = -2096;
        let (file_key, u) = compute_v4_r4_keys(b"", &o, p, &file_id0, encrypt_metadata);

        // Encrypt content stream object 4 0
        let mut key_in = Vec::new();
        key_in.extend_from_slice(&file_key);
        key_in.extend_from_slice(&4u32.to_le_bytes()[..3]);
        key_in.extend_from_slice(&0u16.to_le_bytes()[..2]);
        let enc_content = if cfm == "AESV2" {
            key_in.extend_from_slice(b"sAlT");
            let obj_key = md5(&key_in);
            let iv: [u8; 16] = [0x11; 16];
            let mut out = Vec::from(iv);
            out.extend_from_slice(&aes128_cbc_encrypt(&obj_key, &iv, content));
            out
        } else {
            let obj_key = md5(&key_in);
            rc4(&obj_key, content)
        };

        let mut out = Vec::new();
        let mut offsets = vec![0usize];
        out.extend_from_slice(b"%PDF-1.7\n");

        offsets.push(out.len());
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

        offsets.push(out.len());
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

        offsets.push(out.len());
        out.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>\nendobj\n",
        );

        offsets.push(out.len());
        out.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", enc_content.len()).as_bytes(),
        );
        out.extend_from_slice(&enc_content);
        out.extend_from_slice(b"\nendstream\nendobj\n");

        offsets.push(out.len());
        let enc_dict = format!(
            "5 0 obj\n<< /Filter /Standard /V 4 /R 4 /Length 128 /P {p} /O <{}> /U <{}> /EncryptMetadata {} /StmF /StdCF /StrF /StdCF /CF << /StdCF << /AuthEvent /DocOpen /CFM /{cfm} /Length 16 >> >> >>\nendobj\n",
            to_hex_upper(&o),
            to_hex_upper(&u),
            if encrypt_metadata { "true" } else { "false" }
        );
        out.extend_from_slice(enc_dict.as_bytes());

        let xref_off = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for &off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        let id_hex = to_hex_upper(&file_id0);
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R /Encrypt 5 0 R /ID [<{id_hex}> <{id_hex}>] >>\nstartxref\n{xref_off}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn v4_r4_rc4_128_encrypt_metadata_false_renders() {
        use crate::{DiagnosticCategory, PdfDocument, RenderOptions, render_page};
        let pdf = build_encrypted_v4_pdf("V2", false, b"1 0 0 rg 10 10 80 80 re f");
        let doc = PdfDocument::from_bytes(pdf).unwrap();
        assert!(doc.is_encrypted());
        assert!(doc.is_decrypted());
        let page = render_page(
            &doc,
            0,
            &RenderOptions {
                dpi: 72.0,
                ..RenderOptions::default()
            },
        )
        .unwrap();
        assert_eq!(page.pixel_rgba(50, 50), Some([255, 0, 0, 255]));
        assert!(
            !page
                .diagnostics
                .unsupported_counts
                .contains_key(&(DiagnosticCategory::Other, "Encrypt".to_string()))
        );
    }

    #[test]
    fn v4_r4_aes128_cbc_renders() {
        use crate::{DiagnosticCategory, PdfDocument, RenderOptions, render_page};
        let pdf = build_encrypted_v4_pdf("AESV2", true, b"0 0 1 rg 10 10 80 80 re f");
        let doc = PdfDocument::from_bytes(pdf).unwrap();
        assert!(doc.is_encrypted());
        assert!(doc.is_decrypted());
        let page = render_page(
            &doc,
            0,
            &RenderOptions {
                dpi: 72.0,
                ..RenderOptions::default()
            },
        )
        .unwrap();
        assert_eq!(page.pixel_rgba(50, 50), Some([0, 0, 255, 255]));
        assert!(
            !page
                .diagnostics
                .unsupported_counts
                .contains_key(&(DiagnosticCategory::Other, "Encrypt".to_string()))
        );
    }
}
