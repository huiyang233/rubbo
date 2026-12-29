use std::cell::RefCell;
use std::fmt::{self, Display};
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

thread_local! {
    static LAST_RICH_ERROR: RefCell<Option<Error>> = const { RefCell::new(None) };
}

/// 1-byte `Copy` internal error code (no `Drop` glue, no unwind pads, zero `sret`
/// on every primitive, `&str`, and struct `__Field` return!).
/// Rich error payloads (custom messages, depth limits, invalid lengths) are stored in
/// a thread-local slot strictly on cold error paths and never touched on success.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TinyError {
    Eof = 1,
    Syntax = 2,
    ExpectedInteger = 3,
    ExpectedString = 4,
    ExpectedEnum = 5,
    Rich = 6,
}

pub type FastResult<T> = std::result::Result<T, TinyError>;

impl From<TinyError> for Error {
    #[cold]
    #[inline(never)]
    fn from(e: TinyError) -> Self {
        e.into_error()
    }
}

const _: () = assert!(std::mem::size_of::<TinyError>() == 1);
const _: () = assert!(std::mem::size_of::<FastResult<()>>() == 1);
const _: () = assert!(std::mem::size_of::<FastResult<bool>>() <= 2);
const _: () = assert!(std::mem::size_of::<FastResult<char>>() <= 8);
const _: () = assert!(std::mem::size_of::<FastResult<&str>>() == 16);

impl TinyError {
    #[cold]
    #[inline(never)]
    pub fn into_error(self) -> Error {
        match self {
            TinyError::Eof => Error::Eof,
            TinyError::Syntax => Error::Syntax,
            TinyError::ExpectedInteger => Error::ExpectedInteger,
            TinyError::ExpectedString => Error::ExpectedString,
            TinyError::ExpectedEnum => Error::ExpectedEnum,
            TinyError::Rich => LAST_RICH_ERROR
                .with(|cell| cell.borrow_mut().take())
                .unwrap_or(Error::Syntax),
        }
    }

    #[cold]
    #[inline(never)]
    fn store_rich(err: Error) -> Self {
        LAST_RICH_ERROR.with(|cell| {
            *cell.borrow_mut() = Some(err);
        });
        TinyError::Rich
    }

    #[inline(always)]
    pub fn eof() -> Self {
        TinyError::Eof
    }

    #[inline(always)]
    pub fn syntax() -> Self {
        TinyError::Syntax
    }

    #[inline(always)]
    pub fn expected_integer() -> Self {
        TinyError::ExpectedInteger
    }

    #[inline(always)]
    pub fn expected_string() -> Self {
        TinyError::ExpectedString
    }

    #[inline(always)]
    pub fn expected_enum() -> Self {
        TinyError::ExpectedEnum
    }

    #[cold]
    #[inline(never)]
    pub fn depth_limit(max: usize) -> Self {
        Self::store_rich(Error::DepthLimitExceeded(max))
    }

    #[cold]
    #[inline(never)]
    pub fn invalid_length(v: i32) -> Self {
        Self::store_rich(Error::InvalidLength(v))
    }

    #[cold]
    #[inline(never)]
    pub fn message(msg: String) -> Self {
        Self::store_rich(Error::Message(msg))
    }

    #[cold]
    #[inline(never)]
    pub fn unsupported(msg: String) -> Self {
        Self::store_rich(Error::UnsupportedType(msg))
    }
}

impl Display for TinyError {
    #[cold]
    #[inline(never)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TinyError::Eof => f.write_str("Eof"),
            TinyError::Syntax => f.write_str("Syntax"),
            TinyError::ExpectedInteger => f.write_str("Expected Integer"),
            TinyError::ExpectedString => f.write_str("Expected String"),
            TinyError::ExpectedEnum => f.write_str("Expected Enum"),
            TinyError::Rich => LAST_RICH_ERROR.with(|cell| {
                if let Some(ref e) = *cell.borrow() {
                    Display::fmt(e, f)
                } else {
                    f.write_str("Syntax")
                }
            }),
        }
    }
}

impl std::error::Error for TinyError {}

impl ser::Error for TinyError {
    #[cold]
    #[inline(never)]
    fn custom<T: Display>(msg: T) -> Self {
        Self::store_rich(Error::Message(msg.to_string()))
    }
}

impl de::Error for TinyError {
    #[cold]
    #[inline(never)]
    fn custom<T: Display>(msg: T) -> Self {
        Self::store_rich(Error::Message(msg.to_string()))
    }
}
