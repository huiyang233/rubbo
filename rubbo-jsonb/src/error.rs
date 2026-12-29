use std::fmt::Display;
use serde::{de, ser};
use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Error, Debug)]
pub enum Error {
    #[error("Message: {0}")]
    Message(String),
    #[error("Eof")]
    Eof,
    #[error("Syntax")]
    Syntax,
    #[error("Expected Boolean")]
    ExpectedBoolean,
    #[error("Expected Integer")]
    ExpectedInteger,
    #[error("Expected String")]
    ExpectedString,
    #[error("Expected Array")]
    ExpectedArray,
    #[error("Expected Map")]
    ExpectedMap,
    #[error("Expected Enum")]
    ExpectedEnum,
    #[error("Trailing Characters")]
    TrailingCharacters,
    #[error("Unsupported Type: {0}")]
    UnsupportedType(String),
    #[error("Recursion depth limit exceeded (max {0})")]
    DepthLimitExceeded(usize),
    #[error("Invalid length: {0}")]
    InvalidLength(i32),
}

impl ser::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Error::Message(msg.to_string())
    }
}

impl de::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Error::Message(msg.to_string())
    }
}
