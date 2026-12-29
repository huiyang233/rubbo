use serde::Serialize;

fn serialize_error_to_string<S, E>(e: &E, serializer: S) -> std::result::Result<S::Ok, S::Error>
where
    S: serde::Serializer,
    E: std::fmt::Display,
{
    serializer.serialize_str(&e.to_string())
}

#[derive(thiserror::Error, Debug, Serialize)]
#[non_exhaustive]
pub enum Error {
    #[error("IO error: {0}")]
    Io(
        #[from]
        #[serde(serialize_with = "serialize_error_to_string")]
        std::io::Error,
    ),
    #[error("Serialization error: {0}")]
    Serialization(String),
    #[error("Registry error: {0}")]
    Registry(String),
    #[error("RPC error: {0}")]
    Rpc(String),
    #[error("No provider available for service {0}")]
    NoProvider(String),
    #[error("Timeout error: {0}")]
    Timeout(String),
    #[error("Protocol error: {0}")]
    Protocol(String),
    #[error("Invalid argument: {0}")]
    InvalidArgument(String),
    #[error("Other error: {0}")]
    Other(String),
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Serialization(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
