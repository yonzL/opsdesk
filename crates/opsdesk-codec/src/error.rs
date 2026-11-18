use std::fmt;

#[derive(Debug)]
pub enum CodecError {
    Unsupported(String),
    InvalidFrame(String),
    Io(std::io::Error),
    Process(String),
    Encode(String),
    Decode(String),
    Parse(String),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(s) => write!(f, "unsupported: {s}"),
            Self::InvalidFrame(s) => write!(f, "invalid frame: {s}"),
            Self::Io(e) => write!(f, "io: {e}"),
            Self::Process(s) => write!(f, "process: {s}"),
            Self::Encode(s) => write!(f, "encode: {s}"),
            Self::Decode(s) => write!(f, "decode: {s}"),
            Self::Parse(s) => write!(f, "parse: {s}"),
        }
    }
}

impl std::error::Error for CodecError {}

impl From<std::io::Error> for CodecError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}
