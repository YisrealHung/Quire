use std::collections::BTreeMap;
use std::fmt;

/// Indirect object reference (`<num> <generation> R`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjRef {
    pub num: u32,
    pub generation: u16,
}

impl fmt::Display for ObjRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} R", self.num, self.generation)
    }
}

pub type PdfDict = BTreeMap<String, PdfObject>;

#[derive(Clone, Debug, PartialEq)]
pub struct PdfStream {
    pub dict: PdfDict,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PdfObject {
    Null,
    Bool(bool),
    Integer(i64),
    Real(f64),
    Name(String),
    String(Vec<u8>),
    Array(Vec<PdfObject>),
    Dictionary(PdfDict),
    Stream(PdfStream),
    Reference(ObjRef),
}

impl PdfObject {
    pub fn as_dict(&self) -> Option<&PdfDict> {
        match self {
            PdfObject::Dictionary(d) => Some(d),
            PdfObject::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[PdfObject]> {
        match self {
            PdfObject::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_name(&self) -> Option<&str> {
        match self {
            PdfObject::Name(n) => Some(n.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            PdfObject::Integer(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            PdfObject::Integer(i) => Some(*i as f64),
            PdfObject::Real(r) => Some(*r),
            _ => None,
        }
    }

    pub fn as_ref(&self) -> Option<ObjRef> {
        match self {
            PdfObject::Reference(r) => Some(*r),
            _ => None,
        }
    }

    pub fn as_stream(&self) -> Option<&PdfStream> {
        match self {
            PdfObject::Stream(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            PdfObject::String(b) => Some(b.as_slice()),
            _ => None,
        }
    }
}

impl fmt::Display for PdfObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PdfObject::Null => write!(f, "null"),
            PdfObject::Bool(b) => write!(f, "{b}"),
            PdfObject::Integer(i) => write!(f, "{i}"),
            PdfObject::Real(r) => {
                if r.fract() == 0.0 && r.abs() < 1e9 {
                    write!(f, "{r:.1}")
                } else {
                    write!(f, "{r}")
                }
            }
            PdfObject::Name(n) => write!(f, "/{n}"),
            PdfObject::String(bytes) => {
                let text = String::from_utf8_lossy(bytes);
                if bytes.iter().all(|&b| b.is_ascii_graphic() || b == b' ') {
                    write!(f, "({text})")
                } else {
                    write!(f, "<")?;
                    for b in bytes {
                        write!(f, "{b:02X}")?;
                    }
                    write!(f, ">")
                }
            }
            PdfObject::Array(items) => {
                write!(f, "[")?;
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{item}")?;
                }
                write!(f, "]")
            }
            PdfObject::Dictionary(dict) => {
                write!(f, "<<")?;
                for (k, v) in dict {
                    write!(f, " /{k} {v}")?;
                }
                write!(f, " >>")
            }
            PdfObject::Stream(s) => write!(f, "<<stream {} bytes>>", s.data.len()),
            PdfObject::Reference(r) => write!(f, "{r}"),
        }
    }
}
