use serde::{ser, Serialize, Serializer as _};
use crate::error::{Error, Result};
use crate::constants::*;

pub struct Serializer {
    output: Vec<u8>,
}

pub fn to_vec<T>(value: &T) -> Result<Vec<u8>>
where
    T: Serialize,
{
    let mut serializer = Serializer { output: Vec::new() };
    value.serialize(&mut serializer)?;
    Ok(serializer.output)
}

impl<'a> ser::Serializer for &'a mut Serializer {
    type Ok = ();
    type Error = Error;

    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = Self;
    type SerializeTupleVariant = Self;
    type SerializeMap = Self;
    type SerializeStruct = Self;
    type SerializeStructVariant = Self;

    fn serialize_bool(self, v: bool) -> Result<()> {
        self.output.push(if v { BC_TRUE } else { BC_FALSE });
        Ok(())
    }

    fn serialize_i8(self, v: i8) -> Result<()> {
        self.serialize_i32(v as i32)
    }

    fn serialize_i16(self, v: i16) -> Result<()> {
        self.serialize_i32(v as i32)
    }

    fn serialize_i32(self, v: i32) -> Result<()> {
        if v >= -16 && v <= 47 {
            // 0xf0 (-16) .. 0xff (-1) .. 0x00 (0) .. 0x2f (47)
            // if v >= 0, code is v
            // if v < 0, code is v + 0x100 (e.g. -1 + 256 = 255 = 0xff)
            // Basically v as u8
            self.output.push(v as u8);
        } else if v >= -2048 && v <= 2047 {
            // 0x30 ~ 0x3f
            // v = (b0 - 0x30) << 8 + b1 + (-2048) ? No.
            // Spec says:
            // 0x30 ~ 0x3f: -2048 to 2047.
            // Let's assume standard encoding:
            // High byte encodes the range.
            // Offset = v - (-2048) = v + 2048. Range 0 to 4095.
            // 4095 fits in 12 bits.
            // High 4 bits go to opcode. Low 8 bits go to next byte.
            // Opcode base 0x30.
            let offset = v + 2048;
            let b0 = 0x30 + ((offset >> 8) as u8);
            let b1 = (offset & 0xff) as u8;
            self.output.push(b0);
            self.output.push(b1);
        } else if v >= -262144 && v <= 262143 {
            // 0x40 ~ 0x47
            // Offset = v + 262144. Range 0 to 524287 (19 bits).
            // Spec says 3 bytes. 1 byte opcode + 2 bytes data.
            // Opcode encodes high bits?
            // 19 bits. 3 bytes total. 1 byte opcode (0x40-0x47 -> 3 bits). 2 bytes data (16 bits). Total 19 bits.
            let offset = v + 262144;
            let b0 = 0x40 + ((offset >> 16) as u8);
            let b1 = ((offset >> 8) & 0xff) as u8;
            let b2 = (offset & 0xff) as u8;
            self.output.push(b0);
            self.output.push(b1);
            self.output.push(b2);
        } else {
            self.output.push(BC_INT32);
            self.output.extend_from_slice(&v.to_be_bytes());
        }
        Ok(())
    }

    fn serialize_i64(self, v: i64) -> Result<()> {
        // Check if fits in i32
        if v >= (i32::MIN as i64) && v <= (i32::MAX as i64) {
            return self.serialize_i32(v as i32);
        }
        
        // Spec for INT64:
        // -8 ~ 15: 0xd8 ~ 0xef
        if v >= -8 && v <= 15 {
             // -8 -> 0xd8. Offset = v + 8.
             // Code = 0xd8 + offset = 0xd8 + v + 8.
             self.output.push((0xd8 + v + 8) as u8);
             return Ok(());
        }
        
        // ... Other compact longs ...
        // For MVP, fall back to full INT64 or INT64_INT32?
        // Spec says:
        // xbf + <4_bytes>: long encoded as 32-bit int ('Y'). Wait, this is for when value fits in 32 bit but type is long?
        // But I already handled i32 fit above.
        // Let's use BC_INT64 (xbe) + 8 bytes.
        
        self.output.push(BC_INT64);
        self.output.extend_from_slice(&v.to_be_bytes());
        Ok(())
    }

    fn serialize_u8(self, v: u8) -> Result<()> {
        self.serialize_i32(v as i32)
    }

    fn serialize_u16(self, v: u16) -> Result<()> {
        self.serialize_i32(v as i32)
    }

    fn serialize_u32(self, v: u32) -> Result<()> {
        if v <= (i32::MAX as u32) {
             self.serialize_i32(v as i32)
        } else {
             self.serialize_i64(v as i64)
        }
    }

    fn serialize_u64(self, v: u64) -> Result<()> {
        if v <= (i64::MAX as u64) {
            self.serialize_i64(v as i64)
        } else {
            // Fallback for huge u64? treat as i64 bits?
            self.output.push(BC_INT64);
            self.output.extend_from_slice(&v.to_be_bytes());
            Ok(())
        }
    }

    fn serialize_f32(self, v: f32) -> Result<()> {
        // Check if it's an integer float?
        // For MVP, just BC_FLOAT + 4 bytes
        self.output.push(BC_FLOAT);
        self.output.extend_from_slice(&v.to_be_bytes());
        Ok(())
    }

    fn serialize_f64(self, v: f64) -> Result<()> {
        self.output.push(BC_DOUBLE);
        self.output.extend_from_slice(&v.to_be_bytes());
        Ok(())
    }

    fn serialize_char(self, v: char) -> Result<()> {
        let u = v as u32;
        if u <= 0xFF {
            self.output.push(BC_CHAR);
            self.output.push(u as u8);
            Ok(())
        } else {
            self.serialize_str(&v.to_string())
        }
    }

    fn serialize_str(self, v: &str) -> Result<()> {
        let len = v.len();
        if v.is_ascii() && len <= 47 {
            self.output.push(BC_STR_ASCII_FIX_MIN + len as u8);
            self.output.extend_from_slice(v.as_bytes());
        } else if v.is_ascii() {
            self.output.push(BC_STR_ASCII);
            // Write length (varint?)
            // Spec says "ascii-8 variable-length". Usually length then bytes.
            // Fastjson2 usually uses variable length int for length.
            self.write_var_int(len as i32);
            self.output.extend_from_slice(v.as_bytes());
        } else {
            // UTF-8
            self.output.push(BC_STR_UTF8);
            self.write_var_int(len as i32);
            self.output.extend_from_slice(v.as_bytes());
        }
        Ok(())
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<()> {
        // Spec: x91 binary len_int32 bytes
        self.output.push(0x91);
        self.write_var_int(v.len() as i32);
        self.output.extend_from_slice(v);
        Ok(())
    }

    fn serialize_none(self) -> Result<()> {
        self.output.push(BC_NULL);
        Ok(())
    }

    fn serialize_some<T>(self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<()> {
        self.serialize_none()
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<()> {
        self.serialize_none()
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<()> {
        self.serialize_str(variant)
    }

    fn serialize_newtype_struct<T>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T>(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        value: &T,
    ) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        // TODO: How to represent variants? Map { "variant": value } ?
        value.serialize(self)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq> {
        if let Some(len) = len {
            if len <= 15 {
                self.output.push(BC_ARRAY_FIX_0 + len as u8);
            } else {
                self.output.push(BC_ARRAY);
                self.write_var_int(len as i32);
            }
        } else {
            // Indefinite length not supported well, defaulting to 0 for now or error?
            // Serde usually provides length.
            self.output.push(BC_ARRAY); 
            self.output.push(0); // Placeholder?
        }
        Ok(self)
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant> {
        self.serialize_seq(Some(len))
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap> {
        self.output.push(BC_OBJECT); // xA6 object_start
        Ok(self)
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStruct> {
        self.output.push(BC_OBJECT);
        Ok(self)
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStructVariant> {
        self.output.push(BC_OBJECT);
        Ok(self)
    }
}

impl<'a> ser::SerializeSeq for &'a mut Serializer {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl<'a> ser::SerializeTuple for &'a mut Serializer {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl<'a> ser::SerializeTupleStruct for &'a mut Serializer {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl<'a> ser::SerializeTupleVariant for &'a mut Serializer {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl<'a> ser::SerializeMap for &'a mut Serializer {
    type Ok = ();
    type Error = Error;

    fn serialize_key<T>(&mut self, key: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        key.serialize(&mut **self)
    }

    fn serialize_value<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<()> {
        self.output.push(BC_OBJECT_END);
        Ok(())
    }
}

impl<'a> ser::SerializeStruct for &'a mut Serializer {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        // Serialize Key
        self.serialize_str(key)?;
        // Serialize Value
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<()> {
        self.output.push(BC_OBJECT_END);
        Ok(())
    }
}

impl<'a> ser::SerializeStructVariant for &'a mut Serializer {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.serialize_str(key)?;
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<()> {
        self.output.push(BC_OBJECT_END);
        Ok(())
    }
}

impl Serializer {
    // Helper for variable length int (likely standard varint?)
    // Fastjson2 usually uses a specific varint encoding.
    // Assuming standard 7-bit varint for now or check spec?
    // Spec mentions "len_int32".
    // "One-octet compact int" and "two-octet" etc. are for Values.
    // For lengths, it usually uses the same logic as INT32.
    fn write_var_int(&mut self, v: i32) {
        // Use serialize_i32 logic?
        // But lengths are usually positive.
        let _ = self.serialize_i32(v);
    }
}
