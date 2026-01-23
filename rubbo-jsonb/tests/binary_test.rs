use rubbo_jsonb::{to_vec, from_slice};
use serde::{Serialize, Deserialize, Serializer, Deserializer};

#[derive(Debug, PartialEq)]
struct BinaryWrapper(Vec<u8>);

impl Serialize for BinaryWrapper {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for BinaryWrapper {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = BinaryWrapper;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("bytes")
            }
            fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E>
            where E: serde::de::Error {
                Ok(BinaryWrapper(v.to_vec()))
            }
            fn visit_byte_buf<E>(self, v: Vec<u8>) -> Result<Self::Value, E>
            where E: serde::de::Error {
                Ok(BinaryWrapper(v))
            }
        }
        deserializer.deserialize_bytes(Visitor)
    }
}

#[test]
fn test_binary() {
    let val = BinaryWrapper(vec![1, 2, 3, 4]);
    let encoded = to_vec(&val).unwrap();
    // 0x91 = BC_BINARY
    assert_eq!(encoded[0], 0x91);
    
    // Check length
    // encoded[1] should be length (4)
    // 4 is encoded as 0x04 (since it's small int32, 0x04 is within range?)
    // Wait, serialize_i32: -16..47 -> v as u8.
    // So 4 -> 0x04.
    assert_eq!(encoded[1], 4);
    
    assert_eq!(&encoded[2..], &[1, 2, 3, 4]);
    
    let decoded: BinaryWrapper = from_slice(&encoded).unwrap();
    assert_eq!(val, decoded);
}
