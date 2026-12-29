pub mod error;
pub mod constants;
pub mod ser;
pub mod de;
pub mod codec;
pub(crate) mod simd;

pub use error::{Error, Result};
pub use ser::{to_vec, to_vec_into, to_vec_with_capacity, Serializer};
pub use de::{from_slice, Deserializer};
pub use codec::{
    decode_from_slice, decode_from_slice_with_max_depth, encode_to_vec, encode_to_vec_into,
    encode_to_vec_with_capacity, JsonbDecode, JsonbEncode, Reader,
};

#[cfg(feature = "derive")]
pub use rubbo_jsonb_derive::{JsonbDecode, JsonbEncode};
