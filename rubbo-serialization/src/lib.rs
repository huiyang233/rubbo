use serde::{Serialize, Deserialize};
use rubbo_core::{Error, Result};

#[cfg(feature = "protobuf")]
pub mod protobuf;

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
    #[cfg(feature = "protobuf")]
    Protobuf,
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
            #[cfg(feature = "protobuf")]
            SerializationType::Protobuf => "protobuf",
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

    #[cfg(feature = "protobuf")]
    if name == "protobuf" {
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
    #[cfg(feature = "protobuf")]
    Protobuf(ProtobufSerialization),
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
            #[cfg(feature = "protobuf")]
            SerializerImpl::Protobuf(s) => s.serialize(obj),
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
            #[cfg(feature = "protobuf")]
            SerializerImpl::Protobuf(s) => s.deserialize(data),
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

    #[cfg(feature = "protobuf")]
    if name == "protobuf" {
        return Some(SerializerImpl::Protobuf(ProtobufSerialization::new()));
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

/// Schema-less Protobuf3 implementation of Serialization (auto-maps Serde structs to Protobuf3 wire format)
#[cfg(feature = "protobuf")]
#[derive(Debug, Default, Clone, Copy)]
pub struct ProtobufSerialization;

#[cfg(feature = "protobuf")]
impl ProtobufSerialization {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(feature = "protobuf")]
impl Serialization for ProtobufSerialization {
    fn serialize<T: Serialize>(&self, obj: &T) -> Result<Vec<u8>> {
        protobuf::to_vec(obj).map_err(|e| Error::Serialization(e.to_string()))
    }

    fn deserialize<T: for<'a> Deserialize<'a>>(&self, data: &[u8]) -> Result<T> {
        protobuf::from_slice(data).map_err(|e| Error::Serialization(e.to_string()))
    }

    fn name(&self) -> &'static str {
        "protobuf"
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
        #[cfg(feature = "protobuf")]
        assert!(is_supported("protobuf"));
        #[cfg(not(feature = "protobuf"))]
        assert!(!is_supported("protobuf"));
    }

    #[cfg(feature = "protobuf")]
    #[test]
    fn test_protobuf_roundtrip_and_prost_wire_compat() {
        use prost::Message as _;
        use std::collections::HashMap;

        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        struct SerdeUser {
            id: i64,
            name: String,
            active: bool,
            score: f64,
            rating: f32,
            tags: Vec<String>,
            nums: Vec<i32>,
            meta: HashMap<String, i32>,
            note: Option<String>,
        }

        #[derive(Clone, PartialEq, prost::Message)]
        struct ProstUser {
            #[prost(int64, tag = "1")]
            id: i64,
            #[prost(string, tag = "2")]
            name: String,
            #[prost(bool, tag = "3")]
            active: bool,
            #[prost(double, tag = "4")]
            score: f64,
            #[prost(float, tag = "5")]
            rating: f32,
            #[prost(string, repeated, tag = "6")]
            tags: Vec<String>,
            #[prost(int32, repeated, tag = "7")]
            nums: Vec<i32>,
            #[prost(map = "string, int32", tag = "8")]
            meta: HashMap<String, i32>,
            #[prost(string, optional, tag = "9")]
            note: Option<String>,
        }

        let mut meta = HashMap::new();
        meta.insert("k1".to_string(), 100);
        meta.insert("k2".to_string(), -42);

        let serde_user = SerdeUser {
            id: 123456789012345,
            name: "你好 Rubbo 🚀".to_string(),
            active: true,
            score: 99.75,
            rating: 4.5,
            tags: vec!["rpc".into(), "proto3".into()],
            nums: vec![-100, 0, 1, 2048, i32::MAX],
            meta: meta.clone(),
            note: Some("hello".into()),
        };

        let serializer = ProtobufSerialization::new();

        // 1. Serde -> Protobuf3 -> Serde roundtrip
        let wire = serializer.serialize(&serde_user).unwrap();
        let decoded: SerdeUser = serializer.deserialize(&wire).unwrap();
        assert_eq!(serde_user, decoded);

        // 2. Serde -> Protobuf3 -> prost::Message (real standard Protobuf3 verification!)
        let prost_decoded = ProstUser::decode(wire.as_slice()).unwrap();
        assert_eq!(prost_decoded.id, serde_user.id);
        assert_eq!(prost_decoded.name, serde_user.name);
        assert_eq!(prost_decoded.active, serde_user.active);
        assert_eq!(prost_decoded.score, serde_user.score);
        assert_eq!(prost_decoded.rating, serde_user.rating);
        assert_eq!(prost_decoded.tags, serde_user.tags);
        assert_eq!(prost_decoded.nums, serde_user.nums);
        assert_eq!(prost_decoded.meta, serde_user.meta);
        assert_eq!(prost_decoded.note, serde_user.note);

        // 3. prost::Message (with packed repeated nums & omitted default zeros!) -> Serde
        let prost_wire = prost_decoded.encode_to_vec();
        let from_prost: SerdeUser = serializer.deserialize(&prost_wire).unwrap();
        assert_eq!(from_prost, serde_user);

        // 4. Proto3 implicit default-zero fields omitted by prost (empty wire bytes!)
        let empty_prost = ProstUser::default().encode_to_vec();
        assert!(empty_prost.is_empty());
        let zero_user: SerdeUser = serializer.deserialize(&empty_prost).unwrap();
        assert_eq!(
            zero_user,
            SerdeUser {
                id: 0,
                name: String::new(),
                active: false,
                score: 0.0,
                rating: 0.0,
                tags: vec![],
                nums: vec![],
                meta: HashMap::new(),
                note: None,
            }
        );

        // 5. Explicit sparse tag override via #[serde(rename = "5")] + forward-compat unknown fields
        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        struct SparseSerde {
            id: i32,
            #[serde(rename = "5")]
            label: String,
            extra: u64, // auto becomes tag 6
        }
        #[derive(Clone, PartialEq, prost::Message)]
        struct SparseProst {
            #[prost(int32, tag = "1")]
            id: i32,
            #[prost(string, tag = "5")]
            label: String,
            #[prost(uint64, tag = "6")]
            extra: u64,
        }
        let sp = SparseSerde {
            id: 7,
            label: "sparse".into(),
            extra: u64::MAX,
        };
        let sp_bytes = serializer.serialize(&sp).unwrap();
        let sp_prost = SparseProst::decode(sp_bytes.as_slice()).unwrap();
        assert_eq!(sp_prost.id, 7);
        assert_eq!(sp_prost.label, "sparse");
        assert_eq!(sp_prost.extra, u64::MAX);
        assert_eq!(
            serializer.deserialize::<SparseSerde>(&sp_prost.encode_to_vec()).unwrap(),
            sp
        );

        // 6. Enums (unit + data variants), nested structs, top-level primitives & i128/u128
        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        enum Mode {
            Fast(i32),
            Unit,
            Tuple(String, bool),
            Struct { x: i64, y: String },
        }
        for m in [
            Mode::Fast(42),
            Mode::Unit,
            Mode::Tuple("ok".into(), true),
            Mode::Struct {
                x: -999,
                y: "hi".into(),
            },
        ] {
            let b = serializer.serialize(&m).unwrap();
            assert_eq!(serializer.deserialize::<Mode>(&b).unwrap(), m);
        }

        let big_u128 = u128::MAX;
        assert_eq!(
            serializer
                .deserialize::<u128>(&serializer.serialize(&big_u128).unwrap())
                .unwrap(),
            big_u128
        );
        let big_i128 = i128::MIN;
        assert_eq!(
            serializer
                .deserialize::<i128>(&serializer.serialize(&big_i128).unwrap())
                .unwrap(),
            big_i128
        );
    }
}
