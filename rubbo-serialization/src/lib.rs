use serde::{Serialize, Deserialize};
use rubbo_core::{Error, Result};

/// Serialization trait for pluggable serialization strategies
pub trait Serialization: Send + Sync {
    fn serialize<T: Serialize>(&self, obj: &T) -> Result<Vec<u8>>;
    fn deserialize<T: for<'a> Deserialize<'a>>(&self, data: &[u8]) -> Result<T>;
    fn name(&self) -> &'static str;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SerializationType {
    #[cfg(feature = "fastjson")]
    Fastjson,
    #[cfg(feature = "fastjson2")]
    Fastjson2,
    #[cfg(feature = "hessian2")]
    Hessian2,
}

impl SerializationType {
    pub fn as_str(&self) -> &'static str {
        match self {
            #[cfg(feature = "fastjson")]
            SerializationType::Fastjson => "fastjson",
            #[cfg(feature = "fastjson2")]
            SerializationType::Fastjson2 => "fastjson2",
            #[cfg(feature = "hessian2")]
            SerializationType::Hessian2 => "hessian2",
            #[allow(unreachable_patterns)]
            _ => unreachable!("No serialization feature enabled"),
        }
    }
}

pub fn is_supported(name: &str) -> bool {
    #[cfg(feature = "fastjson")]
    if name == "fastjson" {
        return true;
    }
    
    #[cfg(feature = "fastjson2")]
    if name == "fastjson2" {
        return true; // Implemented as alias to fastjson for now
    }

    #[cfg(feature = "hessian2")]
    if name == "hessian2" {
        return true;
    }
    
    // Add other supported serializations here
    
    false
}

pub enum SerializerImpl {
    #[cfg(feature = "fastjson")]
    FastJson(FastJsonSerialization),
    #[cfg(feature = "fastjson2")]
    FastJson2(FastJson2Serialization),
    #[cfg(feature = "hessian2")]
    Hessian2(Hessian2Serialization),
}

impl SerializerImpl {
    pub fn serialize<T: Serialize>(&self, obj: &T) -> Result<Vec<u8>> {
        match self {
            #[cfg(feature = "fastjson")]
            SerializerImpl::FastJson(s) => s.serialize(obj),
            #[cfg(feature = "fastjson2")]
            SerializerImpl::FastJson2(s) => s.serialize(obj),
            #[cfg(feature = "hessian2")]
            SerializerImpl::Hessian2(s) => s.serialize(obj),
            #[allow(unreachable_patterns)]
            _ => unreachable!("No serialization feature enabled"),
        }
    }

    pub fn deserialize<T: for<'a> Deserialize<'a>>(&self, data: &[u8]) -> Result<T> {
        match self {
            #[cfg(feature = "fastjson")]
            SerializerImpl::FastJson(s) => s.deserialize(data),
            #[cfg(feature = "fastjson2")]
            SerializerImpl::FastJson2(s) => s.deserialize(data),
            #[cfg(feature = "hessian2")]
            SerializerImpl::Hessian2(s) => s.deserialize(data),
            #[allow(unreachable_patterns)]
            _ => unreachable!("No serialization feature enabled"),
        }
    }
}

pub fn get_serializer(name: &str) -> Option<SerializerImpl> {
    #[cfg(feature = "fastjson")]
    if name == "fastjson" {
        return Some(SerializerImpl::FastJson(FastJsonSerialization::new()));
    }

    #[cfg(feature = "fastjson2")]
    if name == "fastjson2" {
        return Some(SerializerImpl::FastJson2(FastJson2Serialization::new()));
    }

    #[cfg(feature = "hessian2")]
    if name == "hessian2" {
        return Some(SerializerImpl::Hessian2(Hessian2Serialization::new()));
    }
    
    None
}

/// FastJson implementation of Serialization (using serde_json underneath)
#[cfg(feature = "fastjson")]
#[derive(Debug, Default, Clone, Copy)]
pub struct FastJsonSerialization;

#[cfg(feature = "fastjson")]
impl FastJsonSerialization {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(feature = "fastjson")]
impl Serialization for FastJsonSerialization {
    fn serialize<T: Serialize>(&self, obj: &T) -> Result<Vec<u8>> {
        serde_json::to_vec(obj).map_err(|e| Error::Serialization(e.to_string()))
    }

    fn deserialize<T: for<'a> Deserialize<'a>>(&self, data: &[u8]) -> Result<T> {
        serde_json::from_slice(data).map_err(|e| Error::Serialization(e.to_string()))
    }

    fn name(&self) -> &'static str {
        "fastjson"
    }
}

/// FastJson2 implementation of Serialization
#[cfg(feature = "fastjson2")]
#[derive(Debug, Default, Clone, Copy)]
pub struct FastJson2Serialization;

#[cfg(feature = "fastjson2")]
impl FastJson2Serialization {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(feature = "fastjson2")]
impl Serialization for FastJson2Serialization {
    fn serialize<T: Serialize>(&self, obj: &T) -> Result<Vec<u8>> {
        rubbo_jsonb::to_vec(obj).map_err(|e| Error::Serialization(e.to_string()))
    }

    fn deserialize<T: for<'a> Deserialize<'a>>(&self, data: &[u8]) -> Result<T> {
        rubbo_jsonb::from_slice(data).map_err(|e| Error::Serialization(e.to_string()))
    }

    fn name(&self) -> &'static str {
        "fastjson2"
    }
}

/// Hessian2 implementation of Serialization
#[cfg(feature = "hessian2")]
#[derive(Debug, Default, Clone, Copy)]
pub struct Hessian2Serialization;

#[cfg(feature = "hessian2")]
impl Hessian2Serialization {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(feature = "hessian2")]
impl Serialization for Hessian2Serialization {
    fn serialize<T: Serialize>(&self, obj: &T) -> Result<Vec<u8>> {
        serde_hessian::ser::to_vec(obj).map_err(|e| Error::Serialization(e.to_string()))
    }

    fn deserialize<T: for<'a> Deserialize<'a>>(&self, data: &[u8]) -> Result<T> {
        let decoder = hessian_rs::de::Deserializer::new(data);
        let mut de = serde_hessian::de::Deserializer::new(decoder);
        T::deserialize(&mut de).map_err(|e| Error::Serialization(e.to_string()))
    }

    fn name(&self) -> &'static str {
        "hessian2"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize, Deserialize, Debug, PartialEq)]
    struct TestStruct {
        id: i32,
        name: String,
    }

    #[test]
    fn test_fastjson_serialization() {
        let serializer = FastJsonSerialization::new();
        let data = TestStruct {
            id: 1,
            name: "rubbo".to_string(),
        };

        // Serialize
        let bytes = serializer.serialize(&data).unwrap();
        assert!(!bytes.is_empty());

        // Deserialize
        let decoded: TestStruct = serializer.deserialize(&bytes).unwrap();
        assert_eq!(data, decoded);
    }

    #[test]
    fn test_supported() {
        assert!(is_supported("fastjson"));
        assert!(!is_supported("protobuf"));
    }
}
