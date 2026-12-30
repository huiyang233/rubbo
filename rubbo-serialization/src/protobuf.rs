//! Schema-less Serde-to-Protobuf3 wire format serializer and deserializer.
//!
//! Maps Rust structs directly to standard Protobuf3 wire format without requiring `.proto` files,
//! `build.rs`, or `protoc`:
//! - Struct fields are automatically assigned 1-based field tags (`1, 2, 3, ...`) in declaration
//!   order. To explicitly pin or skip a tag number (e.g., to match a sparse `.proto` schema),
//!   annotate the field with `#[serde(rename = "5")]`.
//! - Encodes standard Protobuf3 wire types: Varint (`0`), 64-bit (`1`), Length-delimited (`2`),
//!   and 32-bit (`5`).
//! - Supports both unpacked and packed repeated fields (`Vec<T>`), Protobuf3 `map<K, V>` entries
//!   (`HashMap`/`BTreeMap`), nested structs, unit and data `enum`s, `Option<T>`, and Protobuf3
//!   implicit default-zero values for omitted fields.

use serde::de::{self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};
use serde::ser::{
    self, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
    SerializeTupleStruct, SerializeTupleVariant,
};
use serde::{Deserialize, Deserializer as _, Serialize};
use std::fmt;

const WIRE_VARINT: u8 = 0;
const WIRE_64BIT: u8 = 1;
const WIRE_LEN: u8 = 2;
const WIRE_32BIT: u8 = 5;

const MAX_FIELD_NUMBER: u32 = (1 << 29) - 1; // 536,870,911 per Protobuf spec
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone)]
pub struct ProtoError(pub String);

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProtoError {}

impl ser::Error for ProtoError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        ProtoError(msg.to_string())
    }
}

impl de::Error for ProtoError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        ProtoError(msg.to_string())
    }
}

pub type ProtoResult<T> = std::result::Result<T, ProtoError>;

/// Serialize any `serde::Serialize` value into standard Protobuf3 wire format.
///
/// Top-level structs encode directly as a Protobuf3 message (compatible with `prost::Message`).
/// Top-level non-struct values (primitives, `Vec`, `Option`, `HashMap`, `enum`) are wrapped as
/// field tag `1` of a single-field Protobuf3 message.
pub fn to_vec<T: Serialize + ?Sized>(value: &T) -> ProtoResult<Vec<u8>> {
    let mut buf = Vec::with_capacity(64);
    value.serialize(TopLevelSerializer { buf: &mut buf })?;
    Ok(buf)
}

/// Deserialize a Protobuf3 wire buffer into any `serde::Deserialize` type.
pub fn from_slice<'de, T: Deserialize<'de>>(bytes: &'de [u8]) -> ProtoResult<T> {
    T::deserialize(TopLevelDeserializer {
        bytes,
        depth: MAX_DEPTH,
    })
}

// ============================================================================
// Low-level Protobuf3 varint & tag helpers
// ============================================================================

#[inline]
fn encode_varint(mut v: u64, buf: &mut Vec<u8>) {
    while v >= 0x80 {
        buf.push((v as u8) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

#[inline]
fn encode_tag(field_num: u32, wire_type: u8, buf: &mut Vec<u8>) {
    encode_varint(((field_num as u64) << 3) | (wire_type as u64), buf);
}

#[inline]
fn decode_varint(input: &[u8], pos: &mut usize) -> ProtoResult<u64> {
    let mut result: u64 = 0;
    let mut shift: u32 = 0;
    let len = input.len();
    while *pos < len {
        let b = input[*pos];
        *pos += 1;
        if shift == 63 && b > 1 {
            return Err(ProtoError("varint overflow".into()));
        }
        result |= ((b & 0x7f) as u64) << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift >= 64 {
            return Err(ProtoError("varint overflow".into()));
        }
    }
    Err(ProtoError("unexpected EOF while decoding varint".into()))
}

#[inline]
fn parse_explicit_tag(name: &str) -> Option<u32> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = name.parse::<u32>().ok()?;
    if (1..=MAX_FIELD_NUMBER).contains(&n) {
        Some(n)
    } else {
        None
    }
}

#[inline]
fn next_field_tag(name: &str, next_tag: &mut u32) -> ProtoResult<u32> {
    let tag = if let Some(explicit) = parse_explicit_tag(name) {
        explicit
    } else {
        *next_tag
    };
    if tag == 0 || tag > MAX_FIELD_NUMBER {
        return Err(ProtoError(format!("invalid protobuf field tag: {}", tag)));
    }
    *next_tag = tag.saturating_add(1);
    Ok(tag)
}

fn build_field_tag_table(fields: &'static [&'static str]) -> ProtoResult<Vec<u32>> {
    let mut tags = Vec::with_capacity(fields.len());
    let mut next_tag = 1u32;
    for &name in fields {
        tags.push(next_field_tag(name, &mut next_tag)?);
    }
    Ok(tags)
}

#[inline]
fn write_length_prefixed(
    field_num: u32,
    buf: &mut Vec<u8>,
    write_body: impl FnOnce(&mut Vec<u8>) -> ProtoResult<()>,
) -> ProtoResult<()> {
    let mut sub = Vec::with_capacity(32);
    write_body(&mut sub)?;
    encode_tag(field_num, WIRE_LEN, buf);
    encode_varint(sub.len() as u64, buf);
    buf.extend_from_slice(&sub);
    Ok(())
}

// ============================================================================
// Serializer
// ============================================================================

/// Top-level serializer: structs write fields directly (no outer wrapper);
/// non-struct values write as tag 1.
struct TopLevelSerializer<'a> {
    buf: &'a mut Vec<u8>,
}

impl<'a> ser::Serializer for TopLevelSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    type SerializeSeq = RepeatedFieldSerializer<'a>;
    type SerializeTuple = IndexedMessageSerializer<'a>;
    type SerializeTupleStruct = IndexedMessageSerializer<'a>;
    type SerializeTupleVariant = NestedVariantTupleSerializer<'a>;
    type SerializeMap = ProtoMapSerializer<'a>;
    type SerializeStruct = MessageStructSerializer<'a>;
    type SerializeStructVariant = NestedVariantStructSerializer<'a>;

    fn serialize_bool(self, v: bool) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_bool(v)
    }
    fn serialize_i8(self, v: i8) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_i8(v)
    }
    fn serialize_i16(self, v: i16) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_i16(v)
    }
    fn serialize_i32(self, v: i32) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_i32(v)
    }
    fn serialize_i64(self, v: i64) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_i64(v)
    }
    fn serialize_i128(self, v: i128) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_i128(v)
    }
    fn serialize_u8(self, v: u8) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_u8(v)
    }
    fn serialize_u16(self, v: u16) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_u16(v)
    }
    fn serialize_u32(self, v: u32) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_u32(v)
    }
    fn serialize_u64(self, v: u64) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_u64(v)
    }
    fn serialize_u128(self, v: u128) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_u128(v)
    }
    fn serialize_f32(self, v: f32) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_f32(v)
    }
    fn serialize_f64(self, v: f64) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_f64(v)
    }
    fn serialize_char(self, v: char) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_char(v)
    }
    fn serialize_str(self, v: &str) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_str(v)
    }
    fn serialize_bytes(self, v: &[u8]) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_bytes(v)
    }
    fn serialize_none(self) -> ProtoResult<()> {
        Ok(())
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_some(value)
    }
    fn serialize_unit(self) -> ProtoResult<()> {
        Ok(())
    }
    fn serialize_unit_struct(self, _name: &'static str) -> ProtoResult<()> {
        Ok(())
    }
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
    ) -> ProtoResult<()> {
        FieldSerializer::new(self.buf, 1).serialize_u32(variant_index)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> ProtoResult<()> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        value: &T,
    ) -> ProtoResult<()> {
        write_length_prefixed(2, self.buf, |sub| {
            value.serialize(FieldSerializer::new(sub, variant_index + 1))
        })
    }
    fn serialize_seq(self, _len: Option<usize>) -> ProtoResult<Self::SerializeSeq> {
        Ok(RepeatedFieldSerializer {
            buf: self.buf,
            field_num: 1,
        })
    }
    fn serialize_tuple(self, _len: usize) -> ProtoResult<Self::SerializeTuple> {
        Ok(IndexedMessageSerializer {
            buf: self.buf,
            next_tag: 1,
        })
    }
    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> ProtoResult<Self::SerializeTupleStruct> {
        Ok(IndexedMessageSerializer {
            buf: self.buf,
            next_tag: 1,
        })
    }
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> ProtoResult<Self::SerializeTupleVariant> {
        Ok(NestedVariantTupleSerializer {
            outer: self.buf,
            outer_field_num: 2,
            variant_tag: variant_index + 1,
            sub: Vec::with_capacity(32),
            next_tag: 1,
        })
    }
    fn serialize_map(self, _len: Option<usize>) -> ProtoResult<Self::SerializeMap> {
        Ok(ProtoMapSerializer {
            buf: self.buf,
            field_num: 1,
            entry_buf: Vec::with_capacity(32),
        })
    }
    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> ProtoResult<Self::SerializeStruct> {
        Ok(MessageStructSerializer {
            buf: self.buf,
            next_tag: 1,
        })
    }
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> ProtoResult<Self::SerializeStructVariant> {
        Ok(NestedVariantStructSerializer {
            outer: self.buf,
            outer_field_num: 2,
            variant_tag: variant_index + 1,
            sub: Vec::with_capacity(32),
            next_tag: 1,
        })
    }
}

/// Serializer for a single field inside a Protobuf message at `field_num`.
struct FieldSerializer<'a> {
    buf: &'a mut Vec<u8>,
    field_num: u32,
    in_seq: bool,
}

impl<'a> FieldSerializer<'a> {
    #[inline]
    fn new(buf: &'a mut Vec<u8>, field_num: u32) -> Self {
        Self {
            buf,
            field_num,
            in_seq: false,
        }
    }
}

impl<'a> ser::Serializer for FieldSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    type SerializeSeq = FieldSeqSerializer<'a>;
    type SerializeTuple = NestedIndexedMessageSerializer<'a>;
    type SerializeTupleStruct = NestedIndexedMessageSerializer<'a>;
    type SerializeTupleVariant = NestedVariantTupleSerializer<'a>;
    type SerializeMap = ProtoMapSerializer<'a>;
    type SerializeStruct = NestedStructSerializer<'a>;
    type SerializeStructVariant = NestedVariantStructSerializer<'a>;

    fn serialize_bool(self, v: bool) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        self.buf.push(u8::from(v));
        Ok(())
    }
    fn serialize_i8(self, v: i8) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        encode_varint(v as i64 as u64, self.buf);
        Ok(())
    }
    fn serialize_i16(self, v: i16) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        encode_varint(v as i64 as u64, self.buf);
        Ok(())
    }
    fn serialize_i32(self, v: i32) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        encode_varint(v as i64 as u64, self.buf);
        Ok(())
    }
    fn serialize_i64(self, v: i64) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        encode_varint(v as u64, self.buf);
        Ok(())
    }
    fn serialize_i128(self, v: i128) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_LEN, self.buf);
        encode_varint(16, self.buf);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn serialize_u8(self, v: u8) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        encode_varint(v as u64, self.buf);
        Ok(())
    }
    fn serialize_u16(self, v: u16) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        encode_varint(v as u64, self.buf);
        Ok(())
    }
    fn serialize_u32(self, v: u32) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        encode_varint(v as u64, self.buf);
        Ok(())
    }
    fn serialize_u64(self, v: u64) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        encode_varint(v, self.buf);
        Ok(())
    }
    fn serialize_u128(self, v: u128) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_LEN, self.buf);
        encode_varint(16, self.buf);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn serialize_f32(self, v: f32) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_32BIT, self.buf);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn serialize_f64(self, v: f64) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_64BIT, self.buf);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn serialize_char(self, v: char) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        encode_varint(v as u32 as u64, self.buf);
        Ok(())
    }
    fn serialize_str(self, v: &str) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_LEN, self.buf);
        encode_varint(v.len() as u64, self.buf);
        self.buf.extend_from_slice(v.as_bytes());
        Ok(())
    }
    fn serialize_bytes(self, v: &[u8]) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_LEN, self.buf);
        encode_varint(v.len() as u64, self.buf);
        self.buf.extend_from_slice(v);
        Ok(())
    }
    fn serialize_none(self) -> ProtoResult<()> {
        if self.in_seq {
            // Preserve element position for Vec<Option<T>> as an empty submessage
            encode_tag(self.field_num, WIRE_LEN, self.buf);
            self.buf.push(0);
        }
        Ok(())
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> ProtoResult<()> {
        if self.in_seq {
            write_length_prefixed(self.field_num, self.buf, |sub| {
                value.serialize(FieldSerializer::new(sub, 1))
            })
        } else {
            value.serialize(self)
        }
    }
    fn serialize_unit(self) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_LEN, self.buf);
        self.buf.push(0);
        Ok(())
    }
    fn serialize_unit_struct(self, _name: &'static str) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_LEN, self.buf);
        self.buf.push(0);
        Ok(())
    }
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
    ) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_VARINT, self.buf);
        encode_varint(variant_index as u64, self.buf);
        Ok(())
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> ProtoResult<()> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        value: &T,
    ) -> ProtoResult<()> {
        write_length_prefixed(self.field_num, self.buf, |sub| {
            value.serialize(FieldSerializer::new(sub, variant_index + 1))
        })
    }
    fn serialize_seq(self, _len: Option<usize>) -> ProtoResult<Self::SerializeSeq> {
        if self.in_seq {
            Ok(FieldSeqSerializer::Nested {
                outer: self.buf,
                field_num: self.field_num,
                sub: Vec::with_capacity(32),
            })
        } else {
            Ok(FieldSeqSerializer::Flat {
                buf: self.buf,
                field_num: self.field_num,
            })
        }
    }
    fn serialize_tuple(self, _len: usize) -> ProtoResult<Self::SerializeTuple> {
        Ok(NestedIndexedMessageSerializer {
            outer: self.buf,
            field_num: self.field_num,
            sub: Vec::with_capacity(32),
            next_tag: 1,
        })
    }
    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> ProtoResult<Self::SerializeTupleStruct> {
        Ok(NestedIndexedMessageSerializer {
            outer: self.buf,
            field_num: self.field_num,
            sub: Vec::with_capacity(32),
            next_tag: 1,
        })
    }
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> ProtoResult<Self::SerializeTupleVariant> {
        Ok(NestedVariantTupleSerializer {
            outer: self.buf,
            outer_field_num: self.field_num,
            variant_tag: variant_index + 1,
            sub: Vec::with_capacity(32),
            next_tag: 1,
        })
    }
    fn serialize_map(self, _len: Option<usize>) -> ProtoResult<Self::SerializeMap> {
        Ok(ProtoMapSerializer {
            buf: self.buf,
            field_num: self.field_num,
            entry_buf: Vec::with_capacity(32),
        })
    }
    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> ProtoResult<Self::SerializeStruct> {
        Ok(NestedStructSerializer {
            outer: self.buf,
            field_num: self.field_num,
            sub: Vec::with_capacity(64),
            next_tag: 1,
        })
    }
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> ProtoResult<Self::SerializeStructVariant> {
        Ok(NestedVariantStructSerializer {
            outer: self.buf,
            outer_field_num: self.field_num,
            variant_tag: variant_index + 1,
            sub: Vec::with_capacity(64),
            next_tag: 1,
        })
    }
}

struct MessageStructSerializer<'a> {
    buf: &'a mut Vec<u8>,
    next_tag: u32,
}

impl<'a> SerializeStruct for MessageStructSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> ProtoResult<()> {
        let tag = next_field_tag(key, &mut self.next_tag)?;
        value.serialize(FieldSerializer::new(self.buf, tag))
    }

    fn end(self) -> ProtoResult<()> {
        Ok(())
    }
}

struct NestedStructSerializer<'a> {
    outer: &'a mut Vec<u8>,
    field_num: u32,
    sub: Vec<u8>,
    next_tag: u32,
}

impl<'a> SerializeStruct for NestedStructSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> ProtoResult<()> {
        let tag = next_field_tag(key, &mut self.next_tag)?;
        value.serialize(FieldSerializer::new(&mut self.sub, tag))
    }

    fn end(self) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_LEN, self.outer);
        encode_varint(self.sub.len() as u64, self.outer);
        self.outer.extend_from_slice(&self.sub);
        Ok(())
    }
}

struct IndexedMessageSerializer<'a> {
    buf: &'a mut Vec<u8>,
    next_tag: u32,
}

impl<'a> SerializeTuple for IndexedMessageSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> ProtoResult<()> {
        let tag = self.next_tag;
        self.next_tag += 1;
        value.serialize(FieldSerializer::new(self.buf, tag))
    }

    fn end(self) -> ProtoResult<()> {
        Ok(())
    }
}

impl<'a> SerializeTupleStruct for IndexedMessageSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> ProtoResult<()> {
        let tag = self.next_tag;
        self.next_tag += 1;
        value.serialize(FieldSerializer::new(self.buf, tag))
    }

    fn end(self) -> ProtoResult<()> {
        Ok(())
    }
}

struct NestedIndexedMessageSerializer<'a> {
    outer: &'a mut Vec<u8>,
    field_num: u32,
    sub: Vec<u8>,
    next_tag: u32,
}

impl<'a> SerializeTuple for NestedIndexedMessageSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> ProtoResult<()> {
        let tag = self.next_tag;
        self.next_tag += 1;
        value.serialize(FieldSerializer::new(&mut self.sub, tag))
    }

    fn end(self) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_LEN, self.outer);
        encode_varint(self.sub.len() as u64, self.outer);
        self.outer.extend_from_slice(&self.sub);
        Ok(())
    }
}

impl<'a> SerializeTupleStruct for NestedIndexedMessageSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> ProtoResult<()> {
        let tag = self.next_tag;
        self.next_tag += 1;
        value.serialize(FieldSerializer::new(&mut self.sub, tag))
    }

    fn end(self) -> ProtoResult<()> {
        encode_tag(self.field_num, WIRE_LEN, self.outer);
        encode_varint(self.sub.len() as u64, self.outer);
        self.outer.extend_from_slice(&self.sub);
        Ok(())
    }
}

struct RepeatedFieldSerializer<'a> {
    buf: &'a mut Vec<u8>,
    field_num: u32,
}

impl<'a> SerializeSeq for RepeatedFieldSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> ProtoResult<()> {
        value.serialize(FieldSerializer {
            buf: self.buf,
            field_num: self.field_num,
            in_seq: true,
        })
    }

    fn end(self) -> ProtoResult<()> {
        Ok(())
    }
}

enum FieldSeqSerializer<'a> {
    Flat {
        buf: &'a mut Vec<u8>,
        field_num: u32,
    },
    Nested {
        outer: &'a mut Vec<u8>,
        field_num: u32,
        sub: Vec<u8>,
    },
}

impl<'a> SerializeSeq for FieldSeqSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> ProtoResult<()> {
        match self {
            FieldSeqSerializer::Flat { buf, field_num } => value.serialize(FieldSerializer {
                buf,
                field_num: *field_num,
                in_seq: true,
            }),
            FieldSeqSerializer::Nested { sub, .. } => value.serialize(FieldSerializer {
                buf: sub,
                field_num: 1,
                in_seq: true,
            }),
        }
    }

    fn end(self) -> ProtoResult<()> {
        match self {
            FieldSeqSerializer::Flat { .. } => Ok(()),
            FieldSeqSerializer::Nested {
                outer,
                field_num,
                sub,
            } => {
                encode_tag(field_num, WIRE_LEN, outer);
                encode_varint(sub.len() as u64, outer);
                outer.extend_from_slice(&sub);
                Ok(())
            }
        }
    }
}

struct ProtoMapSerializer<'a> {
    buf: &'a mut Vec<u8>,
    field_num: u32,
    entry_buf: Vec<u8>,
}

impl<'a> SerializeMap for ProtoMapSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> ProtoResult<()> {
        self.entry_buf.clear();
        key.serialize(FieldSerializer::new(&mut self.entry_buf, 1))
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> ProtoResult<()> {
        value.serialize(FieldSerializer::new(&mut self.entry_buf, 2))?;
        encode_tag(self.field_num, WIRE_LEN, self.buf);
        encode_varint(self.entry_buf.len() as u64, self.buf);
        self.buf.extend_from_slice(&self.entry_buf);
        Ok(())
    }

    fn end(self) -> ProtoResult<()> {
        Ok(())
    }
}

struct NestedVariantTupleSerializer<'a> {
    outer: &'a mut Vec<u8>,
    outer_field_num: u32,
    variant_tag: u32,
    sub: Vec<u8>,
    next_tag: u32,
}

impl<'a> SerializeTupleVariant for NestedVariantTupleSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> ProtoResult<()> {
        let tag = self.next_tag;
        self.next_tag += 1;
        value.serialize(FieldSerializer::new(&mut self.sub, tag))
    }

    fn end(self) -> ProtoResult<()> {
        write_length_prefixed(self.outer_field_num, self.outer, |wrap| {
            encode_tag(self.variant_tag, WIRE_LEN, wrap);
            encode_varint(self.sub.len() as u64, wrap);
            wrap.extend_from_slice(&self.sub);
            Ok(())
        })
    }
}

struct NestedVariantStructSerializer<'a> {
    outer: &'a mut Vec<u8>,
    outer_field_num: u32,
    variant_tag: u32,
    sub: Vec<u8>,
    next_tag: u32,
}

impl<'a> SerializeStructVariant for NestedVariantStructSerializer<'a> {
    type Ok = ();
    type Error = ProtoError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> ProtoResult<()> {
        let tag = next_field_tag(key, &mut self.next_tag)?;
        value.serialize(FieldSerializer::new(&mut self.sub, tag))
    }

    fn end(self) -> ProtoResult<()> {
        write_length_prefixed(self.outer_field_num, self.outer, |wrap| {
            encode_tag(self.variant_tag, WIRE_LEN, wrap);
            encode_varint(self.sub.len() as u64, wrap);
            wrap.extend_from_slice(&self.sub);
            Ok(())
        })
    }
}

// ============================================================================
// Wire message scanner (zero-copy view over parsed Protobuf3 fields)
// ============================================================================

#[derive(Clone, Copy)]
enum RawValue<'de> {
    Varint(u64),
    Fixed64(u64),
    Fixed32(u32),
    Bytes(&'de [u8]),
}

#[derive(Clone, Copy)]
struct WireField<'de> {
    tag: u32,
    value: RawValue<'de>,
}

fn scan_message<'de>(bytes: &'de [u8]) -> ProtoResult<Vec<WireField<'de>>> {
    let mut fields = Vec::new();
    let mut pos = 0usize;
    let len = bytes.len();
    while pos < len {
        let key = decode_varint(bytes, &mut pos)?;
        let tag_u64 = key >> 3;
        if tag_u64 == 0 || tag_u64 > MAX_FIELD_NUMBER as u64 {
            return Err(ProtoError(format!("invalid protobuf tag: {}", tag_u64)));
        }
        let tag = tag_u64 as u32;
        let wire_type = (key & 0x07) as u8;
        let value = match wire_type {
            WIRE_VARINT => RawValue::Varint(decode_varint(bytes, &mut pos)?),
            WIRE_64BIT => {
                if pos + 8 > len {
                    return Err(ProtoError("unexpected EOF in 64-bit field".into()));
                }
                let v = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
                pos += 8;
                RawValue::Fixed64(v)
            }
            WIRE_LEN => {
                let l = decode_varint(bytes, &mut pos)? as usize;
                if pos.checked_add(l).is_none_or(|end| end > len) {
                    return Err(ProtoError("unexpected EOF in length-delimited field".into()));
                }
                let slice = &bytes[pos..pos + l];
                pos += l;
                RawValue::Bytes(slice)
            }
            WIRE_32BIT => {
                if pos + 4 > len {
                    return Err(ProtoError("unexpected EOF in 32-bit field".into()));
                }
                let v = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap());
                pos += 4;
                RawValue::Fixed32(v)
            }
            other => {
                return Err(ProtoError(format!(
                    "unsupported protobuf wire type: {}",
                    other
                )));
            }
        };
        fields.push(WireField { tag, value });
    }
    Ok(fields)
}

#[inline]
fn next_depth(depth: usize) -> ProtoResult<usize> {
    depth
        .checked_sub(1)
        .ok_or_else(|| ProtoError("protobuf nesting depth limit exceeded".into()))
}

// ============================================================================
// Deserializer
// ============================================================================

struct TopLevelDeserializer<'de> {
    bytes: &'de [u8],
    depth: usize,
}

impl<'de> TopLevelDeserializer<'de> {
    fn tag1_deserializer(self) -> ProtoResult<FieldGroupDeserializer<'de>> {
        let fields = scan_message(self.bytes)?;
        let vals: Vec<RawValue<'de>> = fields
            .into_iter()
            .filter(|f| f.tag == 1)
            .map(|f| f.value)
            .collect();
        Ok(FieldGroupDeserializer {
            values: vals,
            depth: self.depth,
            in_seq: false,
        })
    }
}

macro_rules! forward_top_to_tag1 {
    ($($method:ident),* $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
                self.tag1_deserializer()?.$method(visitor)
            }
        )*
    };
}

impl<'de> de::Deserializer<'de> for TopLevelDeserializer<'de> {
    type Error = ProtoError;

    forward_top_to_tag1!(
        deserialize_any,
        deserialize_bool,
        deserialize_i8,
        deserialize_i16,
        deserialize_i32,
        deserialize_i64,
        deserialize_i128,
        deserialize_u8,
        deserialize_u16,
        deserialize_u32,
        deserialize_u64,
        deserialize_u128,
        deserialize_f32,
        deserialize_f64,
        deserialize_char,
        deserialize_str,
        deserialize_string,
        deserialize_bytes,
        deserialize_byte_buf,
        deserialize_option,
        deserialize_unit,
        deserialize_seq,
        deserialize_map,
        deserialize_identifier,
        deserialize_ignored_any,
    );

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        let fields = scan_message(self.bytes)?;
        visitor.visit_seq(IndexedMessageSeqAccess {
            fields,
            len,
            idx: 0,
            depth: next_depth(self.depth)?,
        })
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> ProtoResult<V::Value> {
        let wire_fields = scan_message(self.bytes)?;
        let tag_table = build_field_tag_table(fields)?;
        visitor.visit_map(MessageStructMapAccess {
            field_names: fields,
            tag_table,
            wire_fields,
            idx: 0,
            depth: next_depth(self.depth)?,
        })
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> ProtoResult<V::Value> {
        let fields = scan_message(self.bytes)?;
        let depth = next_depth(self.depth)?;
        if let Some(f) = fields.iter().rev().find(|f| f.tag == 2)
            && let RawValue::Bytes(sub) = f.value
        {
            let sub_fields = scan_message(sub)?;
            return visitor.visit_enum(ProtoEnumAccess::Data {
                fields: sub_fields,
                depth,
            });
        }
        let idx = match fields.iter().rev().find(|f| f.tag == 1).map(|f| f.value) {
            Some(RawValue::Varint(v)) => v as u32,
            None => 0,
            Some(_) => return Err(ProtoError("invalid wire type for unit enum".into())),
        };
        visitor.visit_enum(ProtoEnumAccess::Unit(idx))
    }
}

/// Visits each declared field of a Protobuf message struct (in field order).
/// Missing fields yield `DefaultZeroDeserializer` for Protobuf3 implicit defaults.
struct MessageStructMapAccess<'de> {
    field_names: &'static [&'static str],
    tag_table: Vec<u32>,
    wire_fields: Vec<WireField<'de>>,
    idx: usize,
    depth: usize,
}

impl<'de> MapAccess<'de> for MessageStructMapAccess<'de> {
    type Error = ProtoError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> ProtoResult<Option<K::Value>> {
        if self.idx >= self.field_names.len() {
            return Ok(None);
        }
        let name = self.field_names[self.idx];
        seed.deserialize(de::value::BorrowedStrDeserializer::<ProtoError>::new(name))
            .map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> ProtoResult<V::Value> {
        let tag = self.tag_table[self.idx];
        self.idx += 1;
        let vals: Vec<RawValue<'de>> = self
            .wire_fields
            .iter()
            .filter(|f| f.tag == tag)
            .map(|f| f.value)
            .collect();
        if vals.is_empty() {
            seed.deserialize(DefaultZeroDeserializer { depth: self.depth })
        } else {
            seed.deserialize(FieldGroupDeserializer {
                values: vals,
                depth: self.depth,
                in_seq: false,
            })
        }
    }
}

struct IndexedMessageSeqAccess<'de> {
    fields: Vec<WireField<'de>>,
    len: usize,
    idx: usize,
    depth: usize,
}

impl<'de> SeqAccess<'de> for IndexedMessageSeqAccess<'de> {
    type Error = ProtoError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> ProtoResult<Option<T::Value>> {
        if self.idx >= self.len {
            return Ok(None);
        }
        let tag = (self.idx as u32) + 1;
        self.idx += 1;
        let vals: Vec<RawValue<'de>> = self
            .fields
            .iter()
            .filter(|f| f.tag == tag)
            .map(|f| f.value)
            .collect();
        if vals.is_empty() {
            seed.deserialize(DefaultZeroDeserializer { depth: self.depth })
                .map(Some)
        } else {
            seed.deserialize(FieldGroupDeserializer {
                values: vals,
                depth: self.depth,
                in_seq: false,
            })
            .map(Some)
        }
    }
}

/// Deserializer for all wire occurrences belonging to a single field tag.
struct FieldGroupDeserializer<'de> {
    values: Vec<RawValue<'de>>,
    depth: usize,
    in_seq: bool,
}

impl<'de> FieldGroupDeserializer<'de> {
    fn last_value(&self) -> Option<RawValue<'de>> {
        self.values.last().copied()
    }

    fn expect_varint(&self) -> ProtoResult<u64> {
        match self.last_value() {
            Some(RawValue::Varint(v)) => Ok(v),
            None => Ok(0),
            Some(_) => Err(ProtoError("expected varint wire type".into())),
        }
    }

    fn expect_bytes(&self) -> ProtoResult<&'de [u8]> {
        match self.last_value() {
            Some(RawValue::Bytes(b)) => Ok(b),
            None => Ok(&[]),
            Some(_) => Err(ProtoError("expected length-delimited wire type".into())),
        }
    }
}

impl<'de> de::Deserializer<'de> for FieldGroupDeserializer<'de> {
    type Error = ProtoError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        match self.last_value() {
            None => visitor.visit_unit(),
            Some(RawValue::Varint(v)) => visitor.visit_u64(v),
            Some(RawValue::Fixed64(v)) => visitor.visit_f64(f64::from_bits(v)),
            Some(RawValue::Fixed32(v)) => visitor.visit_f32(f32::from_bits(v)),
            Some(RawValue::Bytes(b)) => match std::str::from_utf8(b) {
                Ok(s) => visitor.visit_borrowed_str(s),
                Err(_) => visitor.visit_borrowed_bytes(b),
            },
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_bool(self.expect_varint()? != 0)
    }
    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i8(self.expect_varint()? as i64 as i8)
    }
    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i16(self.expect_varint()? as i64 as i16)
    }
    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i32(self.expect_varint()? as i64 as i32)
    }
    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i64(self.expect_varint()? as i64)
    }
    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        match self.last_value() {
            None => visitor.visit_i128(0),
            Some(RawValue::Varint(v)) => visitor.visit_i128(v as i64 as i128),
            Some(RawValue::Bytes(b)) if b.len() == 16 => {
                visitor.visit_i128(i128::from_le_bytes(b.try_into().unwrap()))
            }
            _ => Err(ProtoError("expected 16-byte or varint i128".into())),
        }
    }
    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u8(self.expect_varint()? as u8)
    }
    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u16(self.expect_varint()? as u16)
    }
    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u32(self.expect_varint()? as u32)
    }
    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u64(self.expect_varint()?)
    }
    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        match self.last_value() {
            None => visitor.visit_u128(0),
            Some(RawValue::Varint(v)) => visitor.visit_u128(v as u128),
            Some(RawValue::Bytes(b)) if b.len() == 16 => {
                visitor.visit_u128(u128::from_le_bytes(b.try_into().unwrap()))
            }
            _ => Err(ProtoError("expected 16-byte or varint u128".into())),
        }
    }
    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        match self.last_value() {
            None => visitor.visit_f32(0.0),
            Some(RawValue::Fixed32(bits)) => visitor.visit_f32(f32::from_bits(bits)),
            _ => Err(ProtoError("expected 32-bit float wire type".into())),
        }
    }
    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        match self.last_value() {
            None => visitor.visit_f64(0.0),
            Some(RawValue::Fixed64(bits)) => visitor.visit_f64(f64::from_bits(bits)),
            _ => Err(ProtoError("expected 64-bit double wire type".into())),
        }
    }
    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        let cp = self.expect_varint()? as u32;
        let c = char::from_u32(cp)
            .ok_or_else(|| ProtoError(format!("invalid unicode scalar value: {}", cp)))?;
        visitor.visit_char(c)
    }
    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        let b = self.expect_bytes()?;
        let s = std::str::from_utf8(b).map_err(|e| ProtoError(format!("invalid UTF-8: {}", e)))?;
        visitor.visit_borrowed_str(s)
    }
    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        self.deserialize_str(visitor)
    }
    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_borrowed_bytes(self.expect_bytes()?)
    }
    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_borrowed_bytes(self.expect_bytes()?)
    }
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        if self.values.is_empty() {
            return visitor.visit_none();
        }
        if self.in_seq {
            let b = self.expect_bytes()?;
            if b.is_empty() {
                return visitor.visit_none();
            }
            let sub = TopLevelDeserializer {
                bytes: b,
                depth: next_depth(self.depth)?,
            };
            return visitor.visit_some(sub.tag1_deserializer()?);
        }
        visitor.visit_some(self)
    }
    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_unit()
    }
    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        visitor.visit_unit()
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        visitor.visit_newtype_struct(self)
    }
    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        if self.in_seq {
            let b = self.expect_bytes()?;
            let fields = scan_message(b)?;
            let vals: Vec<RawValue<'de>> = fields
                .into_iter()
                .filter(|f| f.tag == 1)
                .map(|f| f.value)
                .collect();
            return visitor.visit_seq(RepeatedSeqAccess {
                values: vals,
                idx: 0,
                packed_buf: &[],
                packed_pos: 0,
                depth: next_depth(self.depth)?,
            });
        }
        visitor.visit_seq(RepeatedSeqAccess {
            values: self.values,
            idx: 0,
            packed_buf: &[],
            packed_pos: 0,
            depth: next_depth(self.depth)?,
        })
    }
    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        let b = self.expect_bytes()?;
        TopLevelDeserializer {
            bytes: b,
            depth: next_depth(self.depth)?,
        }
        .deserialize_tuple(len, visitor)
    }
    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        let b = self.expect_bytes()?;
        TopLevelDeserializer {
            bytes: b,
            depth: next_depth(self.depth)?,
        }
        .deserialize_tuple_struct(name, len, visitor)
    }
    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_map(ProtoMapAccess {
            entries: self.values,
            idx: 0,
            current_val: None,
            depth: next_depth(self.depth)?,
        })
    }
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> ProtoResult<V::Value> {
        let b = self.expect_bytes()?;
        TopLevelDeserializer {
            bytes: b,
            depth: next_depth(self.depth)?,
        }
        .deserialize_struct(name, fields, visitor)
    }
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> ProtoResult<V::Value> {
        match self.last_value() {
            None => visitor.visit_enum(ProtoEnumAccess::Unit(0)),
            Some(RawValue::Varint(v)) => visitor.visit_enum(ProtoEnumAccess::Unit(v as u32)),
            Some(RawValue::Bytes(b)) => {
                let fields = scan_message(b)?;
                visitor.visit_enum(ProtoEnumAccess::Data {
                    fields,
                    depth: next_depth(self.depth)?,
                })
            }
            Some(_) => Err(ProtoError("invalid wire type for enum".into())),
        }
    }
    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        self.deserialize_str(visitor)
    }
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_unit()
    }
}

/// Sequence access supporting BOTH unpacked repeated fields AND Protobuf3 packed repeated fields.
struct RepeatedSeqAccess<'de> {
    values: Vec<RawValue<'de>>,
    idx: usize,
    packed_buf: &'de [u8],
    packed_pos: usize,
    depth: usize,
}

impl<'de> SeqAccess<'de> for RepeatedSeqAccess<'de> {
    type Error = ProtoError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> ProtoResult<Option<T::Value>> {
        if self.packed_pos < self.packed_buf.len() {
            return seed
                .deserialize(PackedElemDeserializer {
                    buf: self.packed_buf,
                    pos: &mut self.packed_pos,
                })
                .map(Some);
        }
        if self.idx >= self.values.len() {
            return Ok(None);
        }
        let raw = self.values[self.idx];
        self.idx += 1;
        match raw {
            RawValue::Bytes(b) => {
                // Could be a length-delimited element (String/Struct/bytes) OR a packed scalar array.
                // `MaybePackedElemDeserializer` inspects which `deserialize_*` method the element calls.
                let mut consumed_packed = false;
                let mut pos = 0usize;
                let val = seed.deserialize(MaybePackedElemDeserializer {
                    bytes: b,
                    pos: &mut pos,
                    is_packed: &mut consumed_packed,
                    depth: self.depth,
                })?;
                if consumed_packed && pos < b.len() {
                    self.packed_buf = b;
                    self.packed_pos = pos;
                }
                Ok(Some(val))
            }
            other => seed
                .deserialize(FieldGroupDeserializer {
                    values: vec![other],
                    depth: self.depth,
                    in_seq: true,
                })
                .map(Some),
        }
    }
}

struct PackedElemDeserializer<'a, 'de> {
    buf: &'de [u8],
    pos: &'a mut usize,
}

impl<'a, 'de> PackedElemDeserializer<'a, 'de> {
    fn next_varint(&mut self) -> ProtoResult<u64> {
        decode_varint(self.buf, self.pos)
    }
}

impl<'a, 'de> de::Deserializer<'de> for PackedElemDeserializer<'a, 'de> {
    type Error = ProtoError;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> ProtoResult<V::Value> {
        Err(ProtoError("cannot deserialize_any from packed repeated".into()))
    }
    fn deserialize_bool<V: Visitor<'de>>(mut self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_bool(self.next_varint()? != 0)
    }
    fn deserialize_i8<V: Visitor<'de>>(mut self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i8(self.next_varint()? as i64 as i8)
    }
    fn deserialize_i16<V: Visitor<'de>>(mut self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i16(self.next_varint()? as i64 as i16)
    }
    fn deserialize_i32<V: Visitor<'de>>(mut self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i32(self.next_varint()? as i64 as i32)
    }
    fn deserialize_i64<V: Visitor<'de>>(mut self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i64(self.next_varint()? as i64)
    }
    fn deserialize_u8<V: Visitor<'de>>(mut self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u8(self.next_varint()? as u8)
    }
    fn deserialize_u16<V: Visitor<'de>>(mut self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u16(self.next_varint()? as u16)
    }
    fn deserialize_u32<V: Visitor<'de>>(mut self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u32(self.next_varint()? as u32)
    }
    fn deserialize_u64<V: Visitor<'de>>(mut self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u64(self.next_varint()?)
    }
    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        if *self.pos + 4 > self.buf.len() {
            return Err(ProtoError("unexpected EOF in packed f32".into()));
        }
        let bits = u32::from_le_bytes(self.buf[*self.pos..*self.pos + 4].try_into().unwrap());
        *self.pos += 4;
        visitor.visit_f32(f32::from_bits(bits))
    }
    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        if *self.pos + 8 > self.buf.len() {
            return Err(ProtoError("unexpected EOF in packed f64".into()));
        }
        let bits = u64::from_le_bytes(self.buf[*self.pos..*self.pos + 8].try_into().unwrap());
        *self.pos += 8;
        visitor.visit_f64(f64::from_bits(bits))
    }
    fn deserialize_char<V: Visitor<'de>>(mut self, visitor: V) -> ProtoResult<V::Value> {
        let cp = self.next_varint()? as u32;
        let c = char::from_u32(cp)
            .ok_or_else(|| ProtoError(format!("invalid unicode scalar: {}", cp)))?;
        visitor.visit_char(c)
    }
    fn deserialize_enum<V: Visitor<'de>>(
        mut self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> ProtoResult<V::Value> {
        let idx = self.next_varint()? as u32;
        visitor.visit_enum(ProtoEnumAccess::Unit(idx))
    }

    serde::forward_to_deserialize_any! {
        i128 u128 str string bytes byte_buf option unit unit_struct newtype_struct
        seq tuple tuple_struct map struct identifier ignored_any
    }
}

struct MaybePackedElemDeserializer<'a, 'de> {
    bytes: &'de [u8],
    pos: &'a mut usize,
    is_packed: &'a mut bool,
    depth: usize,
}

macro_rules! forward_packed_scalar {
    ($($method:ident),* $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
                *self.is_packed = true;
                PackedElemDeserializer {
                    buf: self.bytes,
                    pos: self.pos,
                }
                .$method(visitor)
            }
        )*
    };
}

macro_rules! forward_unpacked_len {
    ($($method:ident),* $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
                FieldGroupDeserializer {
                    values: vec![RawValue::Bytes(self.bytes)],
                    depth: self.depth,
                    in_seq: true,
                }
                .$method(visitor)
            }
        )*
    };
}

impl<'a, 'de> de::Deserializer<'de> for MaybePackedElemDeserializer<'a, 'de> {
    type Error = ProtoError;

    forward_packed_scalar!(
        deserialize_bool,
        deserialize_i8,
        deserialize_i16,
        deserialize_i32,
        deserialize_i64,
        deserialize_u8,
        deserialize_u16,
        deserialize_u32,
        deserialize_u64,
        deserialize_f32,
        deserialize_f64,
        deserialize_char,
    );

    forward_unpacked_len!(
        deserialize_any,
        deserialize_i128,
        deserialize_u128,
        deserialize_str,
        deserialize_string,
        deserialize_bytes,
        deserialize_byte_buf,
        deserialize_option,
        deserialize_unit,
        deserialize_seq,
        deserialize_map,
        deserialize_identifier,
        deserialize_ignored_any,
    );

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        FieldGroupDeserializer {
            values: vec![RawValue::Bytes(self.bytes)],
            depth: self.depth,
            in_seq: true,
        }
        .deserialize_unit_struct(name, visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        FieldGroupDeserializer {
            values: vec![RawValue::Bytes(self.bytes)],
            depth: self.depth,
            in_seq: true,
        }
        .deserialize_tuple(len, visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        FieldGroupDeserializer {
            values: vec![RawValue::Bytes(self.bytes)],
            depth: self.depth,
            in_seq: true,
        }
        .deserialize_tuple_struct(name, len, visitor)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> ProtoResult<V::Value> {
        FieldGroupDeserializer {
            values: vec![RawValue::Bytes(self.bytes)],
            depth: self.depth,
            in_seq: true,
        }
        .deserialize_struct(name, fields, visitor)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> ProtoResult<V::Value> {
        FieldGroupDeserializer {
            values: vec![RawValue::Bytes(self.bytes)],
            depth: self.depth,
            in_seq: true,
        }
        .deserialize_enum(name, variants, visitor)
    }
}

/// Decodes Protobuf3 `map<K, V>` repeated MapEntry submessages (`{1: key, 2: value}`).
struct ProtoMapAccess<'de> {
    entries: Vec<RawValue<'de>>,
    idx: usize,
    current_val: Option<Vec<RawValue<'de>>>,
    depth: usize,
}

impl<'de> MapAccess<'de> for ProtoMapAccess<'de> {
    type Error = ProtoError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> ProtoResult<Option<K::Value>> {
        if self.idx >= self.entries.len() {
            return Ok(None);
        }
        let RawValue::Bytes(entry_bytes) = self.entries[self.idx] else {
            return Err(ProtoError("expected length-delimited map entry".into()));
        };
        self.idx += 1;
        let fields = scan_message(entry_bytes)?;
        let mut keys = Vec::new();
        let mut vals = Vec::new();
        for f in fields {
            if f.tag == 1 {
                keys.push(f.value);
            } else if f.tag == 2 {
                vals.push(f.value);
            }
        }
        self.current_val = Some(vals);
        if keys.is_empty() {
            seed.deserialize(DefaultZeroDeserializer { depth: self.depth })
                .map(Some)
        } else {
            seed.deserialize(FieldGroupDeserializer {
                values: keys,
                depth: self.depth,
                in_seq: false,
            })
            .map(Some)
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> ProtoResult<V::Value> {
        let vals = self.current_val.take().unwrap_or_default();
        if vals.is_empty() {
            seed.deserialize(DefaultZeroDeserializer { depth: self.depth })
        } else {
            seed.deserialize(FieldGroupDeserializer {
                values: vals,
                depth: self.depth,
                in_seq: false,
            })
        }
    }
}

/// Enum deserializer supporting unit variants (varint index) and data variants (tag = idx + 1).
enum ProtoEnumAccess<'de> {
    Unit(u32),
    Data {
        fields: Vec<WireField<'de>>,
        depth: usize,
    },
}

impl<'de> EnumAccess<'de> for ProtoEnumAccess<'de> {
    type Error = ProtoError;
    type Variant = ProtoVariantAccess<'de>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> ProtoResult<(V::Value, Self::Variant)> {
        match self {
            ProtoEnumAccess::Unit(idx) => {
                let val = seed.deserialize(de::value::U32Deserializer::<ProtoError>::new(idx))?;
                Ok((
                    val,
                    ProtoVariantAccess {
                        payload: None,
                        depth: 0,
                    },
                ))
            }
            ProtoEnumAccess::Data { fields, depth } => {
                if fields.is_empty() {
                    let v = seed.deserialize(de::value::U32Deserializer::<ProtoError>::new(0))?;
                    return Ok((
                        v,
                        ProtoVariantAccess {
                            payload: None,
                            depth,
                        },
                    ));
                }
                let first_tag = fields[0].tag;
                let variant_index = first_tag - 1;
                let vals: Vec<RawValue<'de>> = fields
                    .into_iter()
                    .filter(|f| f.tag == first_tag)
                    .map(|f| f.value)
                    .collect();
                let val = seed.deserialize(de::value::U32Deserializer::<ProtoError>::new(
                    variant_index,
                ))?;
                Ok((
                    val,
                    ProtoVariantAccess {
                        payload: Some(vals),
                        depth,
                    },
                ))
            }
        }
    }
}

struct ProtoVariantAccess<'de> {
    payload: Option<Vec<RawValue<'de>>>,
    depth: usize,
}

impl<'de> VariantAccess<'de> for ProtoVariantAccess<'de> {
    type Error = ProtoError;

    fn unit_variant(self) -> ProtoResult<()> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> ProtoResult<T::Value> {
        match self.payload {
            Some(vals) if !vals.is_empty() => seed.deserialize(FieldGroupDeserializer {
                values: vals,
                depth: self.depth,
                in_seq: false,
            }),
            _ => seed.deserialize(DefaultZeroDeserializer { depth: self.depth }),
        }
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> ProtoResult<V::Value> {
        let vals = self.payload.unwrap_or_default();
        FieldGroupDeserializer {
            values: vals,
            depth: self.depth,
            in_seq: false,
        }
        .deserialize_tuple(len, visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> ProtoResult<V::Value> {
        let vals = self.payload.unwrap_or_default();
        FieldGroupDeserializer {
            values: vals,
            depth: self.depth,
            in_seq: false,
        }
        .deserialize_struct("", fields, visitor)
    }
}

/// Yields Protobuf3 implicit zero/default values for omitted fields
/// (`0`, `0.0`, `false`, `""`, `[]`, `{}`, `None`, or default nested struct).
struct DefaultZeroDeserializer {
    depth: usize,
}

impl<'de> de::Deserializer<'de> for DefaultZeroDeserializer {
    type Error = ProtoError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_unit()
    }
    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_bool(false)
    }
    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i8(0)
    }
    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i16(0)
    }
    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i32(0)
    }
    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i64(0)
    }
    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_i128(0)
    }
    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u8(0)
    }
    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u16(0)
    }
    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u32(0)
    }
    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u64(0)
    }
    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_u128(0)
    }
    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_f32(0.0)
    }
    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_f64(0.0)
    }
    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_char('\0')
    }
    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_borrowed_str("")
    }
    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_borrowed_str("")
    }
    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_borrowed_bytes(&[])
    }
    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_borrowed_bytes(&[])
    }
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_none()
    }
    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_unit()
    }
    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        visitor.visit_unit()
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        visitor.visit_newtype_struct(self)
    }
    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_seq(EmptySeqAccess)
    }
    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        visitor.visit_seq(IndexedMessageSeqAccess {
            fields: Vec::new(),
            len,
            idx: 0,
            depth: next_depth(self.depth)?,
        })
    }
    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> ProtoResult<V::Value> {
        self.deserialize_tuple(len, visitor)
    }
    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_map(EmptyMapAccess)
    }
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> ProtoResult<V::Value> {
        let tag_table = build_field_tag_table(fields)?;
        visitor.visit_map(MessageStructMapAccess {
            field_names: fields,
            tag_table,
            wire_fields: Vec::new(),
            idx: 0,
            depth: next_depth(self.depth)?,
        })
    }
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> ProtoResult<V::Value> {
        visitor.visit_enum(ProtoEnumAccess::Unit(0))
    }
    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_borrowed_str("")
    }
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> ProtoResult<V::Value> {
        visitor.visit_unit()
    }
}

struct EmptySeqAccess;
impl<'de> SeqAccess<'de> for EmptySeqAccess {
    type Error = ProtoError;
    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        _seed: T,
    ) -> ProtoResult<Option<T::Value>> {
        Ok(None)
    }
}

struct EmptyMapAccess;
impl<'de> MapAccess<'de> for EmptyMapAccess {
    type Error = ProtoError;
    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, _seed: K) -> ProtoResult<Option<K::Value>> {
        Ok(None)
    }
    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, _seed: V) -> ProtoResult<V::Value> {
        unreachable!()
    }
}
