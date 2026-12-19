use crate::object::ObjRef;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PdfError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid PDF header")]
    InvalidHeader,

    #[error("invalid xref: {0}")]
    InvalidXRef(String),

    #[error("syntax error at byte {offset}: {message}")]
    Syntax { offset: usize, message: String },

    #[error("object not found: {0}")]
    ObjectNotFound(ObjRef),

    #[error("recursion depth limit exceeded")]
    RecursionLimit,

    #[error("stream decode error: {0}")]
    StreamDecode(String),

    #[error("unsupported {category}: {name}")]
    UnsupportedFeature { category: String, name: String },

    #[error("page index {page} out of range (total pages: {total})")]
    PageOutOfRange { page: usize, total: usize },

    #[error("render error: {0}")]
    Render(String),
}

pub type Result<T> = std::result::Result<T, PdfError>;
