use serde::{de, Deserialize};
use tracing::debug;
use crate::error::{Error, Result};
use crate::constants::*;

pub const DEFAULT_MAX_DEPTH: usize = 128;

pub struct Deserializer<'de> {
    input: &'de [u8],
    position: usize,
    depth: usize,
    max_depth: usize,
}

impl<'de> Deserializer<'de> {
    pub fn new(input: &'de [u8]) -> Self {
        Self::with_max_depth(input, DEFAULT_MAX_DEPTH)
    }

    pub fn with_max_depth(input: &'de [u8], max_depth: usize) -> Self {
        Deserializer {
            input,
            position: 0,
            depth: 0,
            max_depth,
        }
    }

    #[inline]
    fn enter_recursion(&mut self) -> Result<()> {
        if self.depth >= self.max_depth {
            return Err(Error::DepthLimitExceeded(self.max_depth));
        }
        self.depth += 1;
        Ok(())
    }

    #[inline]
    fn exit_recursion(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn peek(&self) -> Result<u8> {
        if self.position >= self.input.len() {
            return Err(Error::Eof);
        }
        Ok(self.input[self.position])
    }

    fn peek_offset(&self, offset: usize) -> Result<u8> {
        let idx = self.position.checked_add(offset).ok_or(Error::Eof)?;
        if idx >= self.input.len() {
            return Err(Error::Eof);
        }
        Ok(self.input[idx])
    }

    fn next_byte(&mut self) -> Result<u8> {
        let b = self.peek()?;
        self.position += 1;
        Ok(b)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'de [u8]> {
        let end = self.position.checked_add(len).ok_or(Error::Eof)?;
        if end > self.input.len() {
            return Err(Error::Eof);
        }
        let slice = &self.input[self.position..end];
        self.position = end;
        Ok(slice)
    }

    fn read_i32(&mut self) -> Result<i32> {
        let b = self.next_byte()?;
        if b >= BC_INT32_NUM_MIN || b <= BC_INT32_NUM_MAX { // 0xf0 - 0x2f
            // -16 to 47
            // if b >= 0xf0 (240), it's negative.
            if b >= 0xf0 {
                Ok((b as i8) as i32) // 240 -> -16
            } else {
                Ok(b as i32)
            }
        } else if (BC_INT32_BYTE_MIN..=BC_INT32_BYTE_MAX).contains(&b) { // 0x30 - 0x3f
            // 2 bytes. -2048 to 2047.
            let b1 = self.next_byte()?;
            let offset = (((b - 0x30) as i32) << 8) | (b1 as i32);
            Ok(offset - 2048)
        } else if (BC_INT32_SHORT_MIN..=BC_INT32_SHORT_MAX).contains(&b) { // 0x40 - 0x47
            // 3 bytes. -262144 to 262143.
            let b1 = self.next_byte()?;
            let b2 = self.next_byte()?;
            let offset = (((b - 0x40) as i32) << 16) | ((b1 as i32) << 8) | (b2 as i32);
            Ok(offset - 262144)
        } else if b == BC_INT32 {
            let bytes = self.read_bytes(4)?;
            let v = i32::from_be_bytes(bytes.try_into().unwrap());
            Ok(v)
        } else {
            Err(Error::ExpectedInteger)
        }
    }

    fn read_i64(&mut self) -> Result<i64> {
        let b = self.next_byte()?;
        match b {
            BC_INT64_NUM_MIN..=BC_INT64_NUM_MAX => { // 0xd8 - 0xef
                 Ok((b as i64) - 0xd8_i64 - 8)
            },
            BC_INT64_BYTE_MIN..=BC_INT64_BYTE_MAX => { // 0xc8 - 0xd7
                 let b1 = self.next_byte()?;
                 let offset = (((b - BC_INT64_BYTE_MIN) as i64) << 8) | (b1 as i64);
                 Ok(offset - 0x800)
            },
            BC_INT64_SHORT_MIN..=BC_INT64_SHORT_MAX => { // 0xc0 - 0xc7
                 let b1 = self.next_byte()?;
                 let b2 = self.next_byte()?;
                 let offset = (((b - BC_INT64_SHORT_MIN) as i64) << 16) | ((b1 as i64) << 8) | (b2 as i64);
                 Ok(offset - 0x40000)
            },
            BC_INT64 => {
                 let bytes = self.read_bytes(8)?;
                 Ok(i64::from_be_bytes(bytes.try_into().unwrap()))
            },
            BC_INT64_INT32 => { // 0xbf
                 let bytes = self.read_bytes(4)?;
                 Ok(i32::from_be_bytes(bytes.try_into().unwrap()) as i64)
            },
            // Fallback to i32 encoding
            0xf0..=0xff | 0x00..=0x2f => { 
                if b >= 0xf0 { Ok((b as i8) as i64) } else { Ok(b as i64) }
            },
            0x30..=0x3f => {
                let b1 = self.next_byte()?;
                let offset = (((b - 0x30) as i32) << 8) | (b1 as i32);
                Ok((offset - 2048) as i64)
            },
            0x40..=0x47 => {
                let b1 = self.next_byte()?;
                let b2 = self.next_byte()?;
                let offset = (((b - 0x40) as i32) << 16) | ((b1 as i32) << 8) | (b2 as i32);
                Ok((offset - 262144) as i64)
            },
            BC_INT32 => {
                let bytes = self.read_bytes(4)?;
                Ok(i32::from_be_bytes(bytes.try_into().unwrap()) as i64)
            },
            _ => Err(Error::ExpectedInteger)
        }
    }
    
    // Helper to read string length or generic int
    fn read_len(&mut self) -> Result<usize> {
        let v = self.read_i32()?;
        if v < 0 {
            return Err(Error::InvalidLength(v));
        }
        Ok(v as usize)
    }

    fn skip_string(&mut self) -> Result<()> {
        self.enter_recursion()?;
        let res = self.skip_string_inner();
        self.exit_recursion();
        res
    }

    fn skip_string_inner(&mut self) -> Result<()> {
        let b = self.peek()?;
        debug!("DEBUG: skip_string peek byte: {:02x}", b);
        match b {
            0x49..=0x78 => {
                self.position += 1;
                let len = (b - BC_STR_ASCII_FIX_MIN) as usize;
                let _ = self.read_bytes(len)?;
                Ok(())
            },
            BC_STR_ASCII | BC_STR_UTF8 => {
                self.position += 1;
                let len = self.read_len()?;
                let _ = self.read_bytes(len)?;
                Ok(())
            },
            BC_REFERENCE => {
                self.position += 1;
                self.skip_string()
            },
            // Handle Symbol (int32)
            0xf0..=0xff | 0x00..=0x2f | 0x30..=0x3f | 0x40..=0x47 | BC_INT32 => {
                let _ = self.read_i32()?;
                Ok(())
            },
            _ => Err(Error::Syntax)
        }
    }
}

pub fn from_slice<'a, T>(s: &'a [u8]) -> Result<T>
where
    T: Deserialize<'a>,
{
    let mut deserializer = Deserializer::new(s);
    let t = T::deserialize(&mut deserializer)?;
    if deserializer.position < deserializer.input.len() {
        // Ignored trailing characters for now or error?
        // return Err(Error::TrailingCharacters);
    }
    Ok(t)
}

impl<'de> Deserializer<'de> {
    fn deserialize_any_inner<V>(&mut self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let b = self.peek()?;
        match b {
            BC_NULL => {
                self.position += 1;
                visitor.visit_none()
            },
            BC_TRUE => {
                self.position += 1;
                visitor.visit_bool(true)
            },
            BC_FALSE => {
                self.position += 1;
                visitor.visit_bool(false)
            },
            // Int32
            0xf0..=0xff | 0x00..=0x2f | 0x30..=0x3f | 0x40..=0x47 | BC_INT32 => {
                visitor.visit_i32(self.read_i32()?)
            },
            // Int64
            0xd8..=0xef | BC_INT64 | BC_INT64_INT32 | BC_INT64_BYTE_MIN..=BC_INT64_BYTE_MAX | BC_INT64_SHORT_MIN..=BC_INT64_SHORT_MAX => {
                 visitor.visit_i64(self.read_i64()?)
            },
            // Float
            BC_FLOAT => {
                 self.position += 1;
                 let bytes = self.read_bytes(4)?;
                 let v = f32::from_be_bytes(bytes.try_into().unwrap());
                 visitor.visit_f32(v)
            },
            BC_FLOAT_INT => {
                 self.position += 1;
                 let i = self.read_i32()?;
                 visitor.visit_f32(i as f32)
            },
            // Double
            BC_DOUBLE => {
                 self.position += 1;
                 let bytes = self.read_bytes(8)?;
                 let v = f64::from_be_bytes(bytes.try_into().unwrap());
                 visitor.visit_f64(v)
            },
            BC_DOUBLE_NUM_0 => {
                 self.position += 1;
                 visitor.visit_f64(0.0)
            },
            BC_DOUBLE_NUM_1 => {
                 self.position += 1;
                 visitor.visit_f64(1.0)
            },
            BC_DOUBLE_LONG => {
                 self.position += 1;
                 let i = self.read_i64()?;
                 visitor.visit_f64(i as f64)
            },
            // Binary
            BC_BINARY => {
                 self.position += 1;
                 let len = self.read_len()?;
                 let bytes = self.read_bytes(len)?;
                 visitor.visit_borrowed_bytes(bytes)
            },
            // Typed Any
            BC_TYPED_ANY => {
                if tracing::enabled!(tracing::Level::DEBUG) {
                    debug!("DEBUG: Hit BC_TYPED_ANY at pos {}", self.position);
                    let start_print = self.position;
                    let end_print = std::cmp::min(self.input.len(), self.position + 50);
                    let bytes_hex: Vec<String> = self.input[start_print..end_print].iter().map(|b| format!("{:02x}", b)).collect();
                    debug!("DEBUG: Bytes after 0x92: {}", bytes_hex.join(" "));
                }

                self.position += 1;
                // Skip type name
                match self.skip_string() {
                    Ok(()) => {}
                    Err(e @ Error::DepthLimitExceeded(_)) | Err(e @ Error::InvalidLength(_)) => {
                        return Err(e);
                    }
                    Err(_) => {
                        return Err(Error::UnsupportedType(
                            "TypedAny type name must be string".to_string(),
                        ));
                    }
                }

                // Check for potential Object ID or extra marker (0x00) followed by Object (0xa6)
                if self.position.checked_add(1).is_some_and(|p| p < self.input.len()) {
                    let b = self.input[self.position];
                    let next = self.input[self.position + 1];
                    if b == 0x00 && next == BC_OBJECT {
                        debug!("DEBUG: Skipping Object ID 0x00 before BC_OBJECT");
                        self.position += 1;
                    }
                }

                // Deserialize value
                de::Deserializer::deserialize_any(self, visitor)
            },
            // Reference
            BC_REFERENCE => {
                 // return Err(Error::UnsupportedType("Reference (0x93)".to_string()));
                 // Treat reference as a string for now if it's encountered as a value
                 self.position += 1;
                 // Read the reference string
                 let b = self.peek()?;
                 match b {
                    0x49..=0x78 | BC_STR_ASCII | BC_STR_UTF8 => {
                        let len = if (BC_STR_ASCII_FIX_MIN..=BC_STR_ASCII_FIX_MAX).contains(&b) {
                             self.position += 1;
                             (b - BC_STR_ASCII_FIX_MIN) as usize
                        } else {
                             self.position += 1;
                             self.read_len()?
                        };
                        let s = std::str::from_utf8(self.read_bytes(len)?).map_err(|_| Error::Syntax)?;
                        visitor.visit_borrowed_str(s)
                    }
                    _ => Err(Error::Syntax)
                 }
            },
            // Char
            BC_CHAR => {
                self.position += 1;
                let b = self.next_byte()?;
                visitor.visit_char(b as char)
            },
            // String
            0x49..=0x78 => { // Fixed len ascii
                 let len = (self.next_byte()? - BC_STR_ASCII_FIX_MIN) as usize;
                 let s = std::str::from_utf8(self.read_bytes(len)?).map_err(|_| Error::Syntax)?;
                 visitor.visit_borrowed_str(s)
            },
            BC_STR_ASCII | BC_STR_UTF8 => {
                 self.position += 1;
                 let len = self.read_len()?;
                 let s = std::str::from_utf8(self.read_bytes(len)?).map_err(|_| Error::Syntax)?;
                 visitor.visit_borrowed_str(s)
            },
            // Array
            0x94..=0xa3 => { // Fix array
                 let len = (self.next_byte()? - BC_ARRAY_FIX_0) as usize;
                 visitor.visit_seq(SeqAccess::new(self, len))
            },
            BC_ARRAY => {
                 self.position += 1;
                 let len = self.read_len()?;
                 visitor.visit_seq(SeqAccess::new(self, len))
            },
            // Object
            BC_OBJECT => {
                 self.position += 1; // Skip start
                 visitor.visit_map(MapAccess::new(self))
            },
            // Unknown marker 0x7f (seen in logs before field name)
            0x7f => {
                debug!("DEBUG: Skipping unknown marker 0x7f at pos {}", self.position);
                self.position += 1;
                de::Deserializer::deserialize_any(self, visitor)
            },
            _ => Err(Error::Syntax),
        }
    }
}

impl<'de> de::Deserializer<'de> for &mut Deserializer<'de> {
    type Error = Error;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.enter_recursion()?;
        let res = self.deserialize_any_inner(visitor);
        self.exit_recursion();
        res
    }

    fn deserialize_bool<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_i8<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_i16<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_i32<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_i64<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_u8<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_u16<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_u32<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_u64<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_f32<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_f64<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_char<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        if self.peek()? == BC_CHAR {
            self.position += 1;
            let b = self.next_byte()?;
            visitor.visit_char(b as char)
        } else {
            self.deserialize_any(visitor)
        }
    }

    fn deserialize_str<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        // Try to read as string first, if it's an integer, convert to string
        let b = self.peek()?;
        match b {
            0xf0..=0xff | 0x00..=0x2f | 0x30..=0x3f | 0x40..=0x47 | BC_INT32 => {
                 // Check if it's a marker (integer) followed by a string
                 let next_is_string = if let Ok(next_b) = self.peek_offset(1) {
                     matches!(next_b, 0x49..=0x78 | BC_STR_ASCII | BC_STR_UTF8 | BC_REFERENCE)
                 } else {
                     false
                 };

                 if next_is_string {
                     debug!("DEBUG: Skipping integer marker {:02x} before string", b);
                     // Skip the integer
                     self.read_i32()?;
                     // Deserialize the actual string
                     return self.deserialize_any(visitor);
                 }

                 // It's an integer (possibly a Symbol index) and NOT followed by a string.
                 // Treat as value and convert to string.
                 let i = self.read_i32()?;
                 visitor.visit_string(i.to_string())
            },
            0xd8..=0xef | BC_INT64 | BC_INT64_INT32 | BC_INT64_BYTE_MIN..=BC_INT64_BYTE_MAX | BC_INT64_SHORT_MIN..=BC_INT64_SHORT_MAX => {
                 let i = self.read_i64()?;
                 visitor.visit_string(i.to_string())
            },
            _ => self.deserialize_any(visitor)
        }
    }

    fn deserialize_string<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_byte_buf<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        if self.peek()? == BC_NULL {
            self.position += 1;
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_unit<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        if self.peek()? == BC_NULL {
            self.position += 1;
            visitor.visit_unit()
        } else {
            Err(Error::ExpectedEnum)
        }
    }

    fn deserialize_unit_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_tuple<V>(self, _len: usize, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }

    fn deserialize_struct<V>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_map(visitor)
    }

    fn deserialize_enum<V>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        // Enum usually serialized as string or map
        self.deserialize_any(visitor)
    }

    fn deserialize_identifier<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }
}

struct SeqAccess<'a, 'de> {
    de: &'a mut Deserializer<'de>,
    len: usize,
    idx: usize,
}

impl<'a, 'de> SeqAccess<'a, 'de> {
    fn new(de: &'a mut Deserializer<'de>, len: usize) -> Self {
        SeqAccess { de, len, idx: 0 }
    }
}

impl<'a, 'de> de::SeqAccess<'de> for SeqAccess<'a, 'de> {
    type Error = Error;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>>
    where
        T: de::DeserializeSeed<'de>,
    {
        if self.idx >= self.len {
            return Ok(None);
        }
        self.idx += 1;
        seed.deserialize(&mut *self.de).map(Some)
    }
}

struct MapAccess<'a, 'de> {
    de: &'a mut Deserializer<'de>,
}

impl<'a, 'de> MapAccess<'a, 'de> {
    fn new(de: &'a mut Deserializer<'de>) -> Self {
        MapAccess { de }
    }
}

impl<'a, 'de> de::MapAccess<'de> for MapAccess<'a, 'de> {
    type Error = Error;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>>
    where
        K: de::DeserializeSeed<'de>,
    {
        if self.de.peek()? == BC_OBJECT_END {
            self.de.position += 1;
            return Ok(None);
        }
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value>
    where
        V: de::DeserializeSeed<'de>,
    {
        // Lookahead for integer markers (Field ID/Symbol) before the value.
        // Fastjson2 sometimes inserts an integer marker (e.g. 0x01, 0x02) before the value.
        // We need to skip it if it's NOT the value itself.
        // Logic: If current byte is integer, and NEXT byte is NOT a valid field boundary (Key start or Object End),
        // then current byte is likely a marker (because if it were the value, next byte MUST be a field boundary).
        
        let b = self.de.peek()?;
        let int_byte_len = match b {
            0xf0..=0xff | 0x00..=0x2f => Some(1),
            0x30..=0x3f => Some(2),
            0x40..=0x47 => Some(3),
            BC_INT32 => Some(5),
            _ => None,
        };

        if let Some(offset) = int_byte_len
            && let Ok(next_b) = self.de.peek_offset(offset)
        {
            // Valid Field Boundaries: String (Key), 0x7f (Marker), BC_OBJECT_END
            let is_boundary = matches!(
                next_b,
                0x49..=0x78 | BC_STR_ASCII | BC_STR_UTF8 | BC_REFERENCE | 0x7f | BC_OBJECT_END
            );

            if !is_boundary {
                debug!(
                    "DEBUG: MapAccess skipping integer marker {:02x} before value (next is {:02x})",
                    b, next_b
                );
                self.de.read_i32()?; // Consume marker
            }
        }

        seed.deserialize(&mut *self.de)
    }
}
