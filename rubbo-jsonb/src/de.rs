use std::borrow::Cow;
use std::collections::HashMap;
use std::marker::PhantomData;
use serde::{de, Deserialize};
use crate::constants::*;
use crate::error::{Error, FastResult, Result, TinyError};
use crate::simd::{from_utf8_fast, is_ascii_with_slack};

pub const DEFAULT_MAX_DEPTH: usize = 128;
const MAX_SYMBOLS: usize = 65536;
const MAX_PREALLOC_SEQ: usize = 4096;

// ============================================================================
// Zero-copy Symbol Table (O(1) dense array for sequential FastJson2 IDs)
// ============================================================================

struct SymbolTable<'de> {
    dense: Vec<Option<Cow<'de, str>>>,
    sparse: HashMap<i32, Cow<'de, str>>,
    count: usize,
}

impl<'de> SymbolTable<'de> {
    fn new() -> Self {
        SymbolTable {
            dense: Vec::with_capacity(32),
            sparse: HashMap::new(),
            count: 0,
        }
    }

    fn insert(&mut self, id: i32, name: Cow<'de, str>) -> FastResult<()> {
        if id >= 0 {
            let idx = id as usize;
            if idx < MAX_SYMBOLS && idx <= self.dense.len() + 64 {
                if idx >= self.dense.len() {
                    if self.count >= MAX_SYMBOLS {
                        return Err(TinyError::message(format!(
                            "Symbol table limit exceeded (max {})",
                            MAX_SYMBOLS
                        )));
                    }
                    self.dense.resize_with(idx + 1, || None);
                }
                if self.dense[idx].is_none() {
                    if self.count >= MAX_SYMBOLS {
                        return Err(TinyError::message(format!(
                            "Symbol table limit exceeded (max {})",
                            MAX_SYMBOLS
                        )));
                    }
                    self.count += 1;
                }
                self.dense[idx] = Some(name);
                return Ok(());
            }
        }
        if !self.sparse.contains_key(&id) {
            if self.count >= MAX_SYMBOLS {
                return Err(TinyError::message(format!(
                    "Symbol table limit exceeded (max {})",
                    MAX_SYMBOLS
                )));
            }
            self.count += 1;
        }
        self.sparse.insert(id, name);
        Ok(())
    }

    fn get(&self, id: i32) -> Option<&Cow<'de, str>> {
        if id >= 0
            && let Some(Some(s)) = self.dense.get(id as usize)
        {
            return Some(s);
        }
        self.sparse.get(&id)
    }
}

// ============================================================================
// Core FastDeserializer (2-pointer cursor + 1-byte Copy TinyError)
// ============================================================================

pub(crate) struct FastDeserializer<'de> {
    cur: *const u8,
    end: *const u8,
    remaining_depth: u32,
    max_depth: u32,
    symbols: Option<Box<SymbolTable<'de>>>,
    _marker: PhantomData<&'de [u8]>,
}

impl<'de> FastDeserializer<'de> {
    #[inline(always)]
    pub(crate) fn with_max_depth(input: &'de [u8], max_depth: usize) -> Self {
        let cur = input.as_ptr();
        let end = unsafe { cur.add(input.len()) };
        let capped = max_depth.min(u32::MAX as usize) as u32;
        FastDeserializer {
            cur,
            end,
            remaining_depth: capped,
            max_depth: capped,
            symbols: None,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    fn avail(&self) -> usize {
        self.end as usize - self.cur as usize
    }

    #[inline(always)]
    fn enter_recursion(&mut self) -> FastResult<()> {
        if self.remaining_depth == 0 {
            return Err(TinyError::depth_limit(self.max_depth as usize));
        }
        self.remaining_depth -= 1;
        Ok(())
    }

    #[inline(always)]
    fn exit_recursion(&mut self) {
        self.remaining_depth += 1;
    }

    #[inline(always)]
    fn peek(&self) -> FastResult<u8> {
        if self.cur < self.end {
            Ok(unsafe { *self.cur })
        } else {
            Err(TinyError::eof())
        }
    }

    #[inline(always)]
    fn next_byte(&mut self) -> FastResult<u8> {
        let cur = self.cur;
        if cur < self.end {
            let b = unsafe { *cur };
            self.cur = unsafe { cur.add(1) };
            Ok(b)
        } else {
            Err(TinyError::eof())
        }
    }

    #[inline(always)]
    fn read_bytes(&mut self, len: usize) -> FastResult<&'de [u8]> {
        let cur = self.cur;
        if len > (self.end as usize - cur as usize) {
            return Err(TinyError::eof());
        }
        self.cur = unsafe { cur.add(len) };
        Ok(unsafe { std::slice::from_raw_parts(cur, len) })
    }

    #[inline(always)]
    fn read_u16_be(&mut self) -> FastResult<u16> {
        let cur = self.cur;
        if (self.end as usize - cur as usize) < 2 {
            return Err(TinyError::eof());
        }
        self.cur = unsafe { cur.add(2) };
        Ok(u16::from_be(unsafe { (cur as *const u16).read_unaligned() }))
    }

    #[inline(always)]
    fn read_u32_be(&mut self) -> FastResult<u32> {
        let cur = self.cur;
        if (self.end as usize - cur as usize) < 4 {
            return Err(TinyError::eof());
        }
        self.cur = unsafe { cur.add(4) };
        Ok(u32::from_be(unsafe { (cur as *const u32).read_unaligned() }))
    }

    #[inline(always)]
    fn read_u64_be(&mut self) -> FastResult<u64> {
        let cur = self.cur;
        if (self.end as usize - cur as usize) < 8 {
            return Err(TinyError::eof());
        }
        self.cur = unsafe { cur.add(8) };
        Ok(u64::from_be(unsafe { (cur as *const u64).read_unaligned() }))
    }

    #[cold]
    #[inline(never)]
    fn record_symbol(&mut self, id: i32, name: Cow<'de, str>) -> FastResult<()> {
        let table = self
            .symbols
            .get_or_insert_with(|| Box::new(SymbolTable::new()));
        table.insert(id, name)
    }

    #[cold]
    #[inline(never)]
    fn lookup_symbol_cow(&self, id: i32) -> FastResult<Cow<'de, str>> {
        self.symbols
            .as_deref()
            .and_then(|t| t.get(id))
            .cloned()
            .ok_or_else(|| TinyError::message(format!("Unknown symbol id: {}", id)))
    }

    #[inline(always)]
    fn is_int32_marker(b: u8) -> bool {
        b.wrapping_add(16) <= (BC_INT32 + 16)
    }

    #[inline(always)]
    fn int32_encoded_len(b: u8) -> Option<usize> {
        let shifted = b.wrapping_add(16);
        if shifted <= 63 {
            Some(1)
        } else if shifted <= 79 {
            Some(2)
        } else if shifted <= 87 {
            Some(3)
        } else if shifted == 88 {
            Some(5)
        } else {
            None
        }
    }

    #[inline(always)]
    fn is_string_marker(b: u8) -> bool {
        b.wrapping_sub(BC_STR_ASCII_FIX_MIN) <= (BC_STR_UTF16BE - BC_STR_ASCII_FIX_MIN)
    }

    #[inline]
    fn read_i32(&mut self) -> FastResult<i32> {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        let avail = end as usize - cur as usize;
        if b.wrapping_add(16) <= 63 {
            self.cur = unsafe { cur.add(1) };
            Ok((b as i8) as i32)
        } else if b <= BC_INT32_BYTE_MAX {
            if avail < 2 {
                return Err(TinyError::eof());
            }
            let b1 = unsafe { *cur.add(1) };
            self.cur = unsafe { cur.add(2) };
            Ok((((b as i32) - (BC_INT32_BYTE_ZERO as i32)) << 8) | (b1 as i32))
        } else if b <= BC_INT32_SHORT_MAX {
            if avail < 3 {
                return Err(TinyError::eof());
            }
            let lo = u16::from_be(unsafe { (cur.add(1) as *const u16).read_unaligned() });
            self.cur = unsafe { cur.add(3) };
            Ok((((b as i32) - (BC_INT32_SHORT_ZERO as i32)) << 16) | (lo as i32))
        } else if b == BC_INT32 {
            if avail < 5 {
                return Err(TinyError::eof());
            }
            self.cur = unsafe { cur.add(5) };
            Ok(i32::from_be(unsafe { (cur.add(1) as *const i32).read_unaligned() }))
        } else if b == BC_INT8 {
            if avail < 2 {
                return Err(TinyError::eof());
            }
            let v = unsafe { *cur.add(1) as i8 as i32 };
            self.cur = unsafe { cur.add(2) };
            Ok(v)
        } else if b == BC_INT16 {
            if avail < 3 {
                return Err(TinyError::eof());
            }
            let v = i16::from_be(unsafe { (cur.add(1) as *const i16).read_unaligned() }) as i32;
            self.cur = unsafe { cur.add(3) };
            Ok(v)
        } else {
            Err(TinyError::expected_integer())
        }
    }

    #[inline]
    fn read_i64(&mut self) -> FastResult<i64> {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        let avail = end as usize - cur as usize;
        if b == BC_INT64 {
            if avail < 9 {
                return Err(TinyError::eof());
            }
            self.cur = unsafe { cur.add(9) };
            Ok(i64::from_be(unsafe { (cur.add(1) as *const i64).read_unaligned() }))
        } else if (BC_INT64_NUM_MIN..=BC_INT64_NUM_MAX).contains(&b) {
            self.cur = unsafe { cur.add(1) };
            Ok((b as i64) - (BC_INT64_NUM_ZERO as i64))
        } else if (BC_INT64_BYTE_MIN..=BC_INT64_BYTE_MAX).contains(&b) {
            if avail < 2 {
                return Err(TinyError::eof());
            }
            let b1 = unsafe { *cur.add(1) };
            self.cur = unsafe { cur.add(2) };
            Ok((((b as i64) - (BC_INT64_BYTE_ZERO as i64)) << 8) | (b1 as i64))
        } else if (BC_INT64_SHORT_MIN..=BC_INT64_SHORT_MAX).contains(&b) {
            if avail < 3 {
                return Err(TinyError::eof());
            }
            let lo = u16::from_be(unsafe { (cur.add(1) as *const u16).read_unaligned() });
            self.cur = unsafe { cur.add(3) };
            Ok((((b as i64) - (BC_INT64_SHORT_ZERO as i64)) << 16) | (lo as i64))
        } else if b == BC_INT64_INT {
            if avail < 5 {
                return Err(TinyError::eof());
            }
            self.cur = unsafe { cur.add(5) };
            Ok(i32::from_be(unsafe { (cur.add(1) as *const i32).read_unaligned() }) as i64)
        } else {
            self.read_i32().map(|v| v as i64)
        }
    }

    #[inline(always)]
    fn read_len(&mut self) -> FastResult<usize> {
        let cur = self.cur;
        if cur >= self.end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        if b <= BC_INT32_NUM_MAX {
            self.cur = unsafe { cur.add(1) };
            return Ok(b as usize);
        }
        self.read_len_slow()
    }

    #[cold]
    #[inline(never)]
    fn read_len_slow(&mut self) -> FastResult<usize> {
        let v = self.read_i32()?;
        if v < 0 {
            return Err(TinyError::invalid_length(v));
        }
        Ok(v as usize)
    }

    #[cold]
    #[inline(never)]
    fn latin1_to_string(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            s.push(b as char);
        }
        s
    }

    #[cold]
    #[inline(never)]
    fn visit_latin1_cold<V>(&self, data: *const u8, len: usize, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        visitor.visit_string(Self::latin1_to_string(slice))
    }

    #[inline]
    fn decode_latin1(bytes: &'de [u8]) -> Cow<'de, str> {
        let len = bytes.len();
        if unsafe { is_ascii_with_slack(bytes.as_ptr(), len, len) } {
            Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(bytes) })
        } else {
            Cow::Owned(Self::latin1_to_string(bytes))
        }
    }

    #[cold]
    #[inline(never)]
    fn decode_utf16(bytes: &[u8], little_endian: bool) -> FastResult<String> {
        if !bytes.len().is_multiple_of(2) {
            return Err(TinyError::syntax());
        }
        let iter = bytes.as_chunks::<2>().0.iter().map(|chunk| {
            if little_endian {
                u16::from_le_bytes(*chunk)
            } else {
                u16::from_be_bytes(*chunk)
            }
        });
        char::decode_utf16(iter)
            .collect::<std::result::Result<String, _>>()
            .map_err(|_| TinyError::syntax())
    }

    #[inline]
    fn read_raw_string(&mut self) -> FastResult<Cow<'de, str>> {
        let b = self.next_byte()?;
        let fix_len = b.wrapping_sub(BC_STR_ASCII_FIX_MIN);
        if fix_len <= 47 {
            let len = fix_len as usize;
            let avail = self.avail();
            if len > avail {
                return Err(TinyError::eof());
            }
            let data = self.cur;
            self.cur = unsafe { data.add(len) };
            let slice = unsafe { std::slice::from_raw_parts(data, len) };
            if unsafe { is_ascii_with_slack(data, len, avail) } {
                return Ok(Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(slice) }));
            }
            return Ok(Cow::Owned(Self::latin1_to_string(slice)));
        }
        match b {
            BC_STR_UTF8 => {
                let len = self.read_len()?;
                let bytes = self.read_bytes(len)?;
                let s = from_utf8_fast(bytes).ok_or_else(TinyError::syntax)?;
                Ok(Cow::Borrowed(s))
            }
            BC_STR_ASCII => {
                let len = self.read_len()?;
                let bytes = self.read_bytes(len)?;
                Ok(Self::decode_latin1(bytes))
            }
            BC_STR_UTF16LE => {
                let len = self.read_len()?;
                let bytes = self.read_bytes(len)?;
                Ok(Cow::Owned(Self::decode_utf16(bytes, true)?))
            }
            BC_STR_UTF16BE => {
                let len = self.read_len()?;
                let bytes = self.read_bytes(len)?;
                Ok(Cow::Owned(Self::decode_utf16(bytes, false)?))
            }
            BC_STR_UTF16 => {
                let len = self.read_len()?;
                let bytes = self.read_bytes(len)?;
                if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
                    Ok(Cow::Owned(Self::decode_utf16(&bytes[2..], true)?))
                } else if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
                    Ok(Cow::Owned(Self::decode_utf16(&bytes[2..], false)?))
                } else {
                    Ok(Cow::Owned(Self::decode_utf16(bytes, false)?))
                }
            }
            _ => Err(TinyError::expected_string()),
        }
    }

    #[cold]
    #[inline(never)]
    fn read_symbol(&mut self) -> FastResult<Cow<'de, str>> {
        let marker = self.next_byte()?;
        debug_assert_eq!(marker, BC_SYMBOL);
        let next = self.peek()?;
        if Self::is_string_marker(next) {
            let s = self.read_raw_string()?;
            if let Ok(after) = self.peek()
                && Self::is_int32_marker(after)
            {
                let id = self.read_i32()?;
                self.record_symbol(id, s.clone())?;
            }
            Ok(s)
        } else if Self::is_int32_marker(next) {
            let id = self.read_i32()?;
            self.lookup_symbol_cow(id)
        } else {
            Err(TinyError::syntax())
        }
    }

    #[inline]
    fn read_string_or_symbol(&mut self) -> FastResult<Cow<'de, str>> {
        match self.peek()? {
            BC_SYMBOL => self.read_symbol(),
            b if FastDeserializer::is_string_marker(b) => self.read_raw_string(),
            _ => Err(TinyError::expected_string()),
        }
    }

    #[cold]
    #[inline(never)]
    fn read_typed_any_header(&mut self) -> FastResult<()> {
        let marker = self.next_byte()?;
        debug_assert_eq!(marker, BC_TYPED_ANY);

        let next = self.peek()?;
        if next == BC_SYMBOL {
            let _ = self.read_symbol()?;
            Ok(())
        } else if Self::is_int32_marker(next) {
            let _id = self.read_i32()?;
            Ok(())
        } else if Self::is_string_marker(next) {
            let type_name = self.read_raw_string()?;
            if let Ok(after) = self.peek()
                && let Some(int_len) = Self::int32_encoded_len(after)
                && int_len < self.avail()
            {
                let id = self.read_i32()?;
                self.record_symbol(id, type_name)?;
            }
            Ok(())
        } else if next == BC_REFERENCE {
            self.skip_reference_chain()
        } else {
            Err(TinyError::unsupported(
                "TypedAny type name must be string or symbol".to_string(),
            ))
        }
    }

    #[cold]
    #[inline(never)]
    fn skip_reference_chain(&mut self) -> FastResult<()> {
        self.enter_recursion()?;
        let res = match self.peek()? {
            BC_REFERENCE => {
                self.cur = unsafe { self.cur.add(1) };
                self.skip_reference_chain()
            }
            b if Self::is_string_marker(b) => {
                let _ = self.read_raw_string()?;
                Ok(())
            }
            _ => Err(TinyError::syntax()),
        };
        self.exit_recursion();
        res
    }

    #[cold]
    #[inline(never)]
    fn read_bigint_bytes(&mut self) -> FastResult<&'de [u8]> {
        let len = self.read_len()?;
        self.read_bytes(len)
    }

    #[cold]
    #[inline(never)]
    fn bigint_be_to_decimal_string(bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return "0".to_string();
        }
        let negative = (bytes[0] & 0x80) != 0;
        let mut mag: Vec<u8> = if negative {
            let mut inv: Vec<u8> = bytes.iter().map(|&b| !b).collect();
            let mut carry = 1u16;
            for b in inv.iter_mut().rev() {
                let sum = (*b as u16) + carry;
                *b = (sum & 0xff) as u8;
                carry = sum >> 8;
            }
            if carry != 0 {
                inv.insert(0, carry as u8);
            }
            inv
        } else {
            bytes.to_vec()
        };

        while mag.len() > 1 && mag[0] == 0 {
            mag.remove(0);
        }
        if mag.len() == 1 && mag[0] == 0 {
            return "0".to_string();
        }

        let mut digits = Vec::new();
        while !mag.is_empty() {
            let mut rem = 0u32;
            let mut next = Vec::with_capacity(mag.len());
            for &b in &mag {
                let cur = (rem << 8) | (b as u32);
                let q = (cur / 10) as u8;
                rem = cur % 10;
                if !next.is_empty() || q != 0 {
                    next.push(q);
                }
            }
            digits.push((b'0' + rem as u8) as char);
            mag = next;
        }
        if negative {
            digits.push('-');
        }
        digits.into_iter().rev().collect()
    }

    #[cold]
    #[inline(never)]
    fn bigint_be_to_i128(bytes: &[u8]) -> Option<i128> {
        if bytes.is_empty() {
            return Some(0);
        }
        let negative = (bytes[0] & 0x80) != 0;
        let mut slice = bytes;
        while slice.len() > 1 {
            if (!negative && slice[0] == 0x00 && (slice[1] & 0x80) == 0)
                || (negative && slice[0] == 0xFF && (slice[1] & 0x80) != 0)
            {
                slice = &slice[1..];
            } else {
                break;
            }
        }
        if slice.len() > 16 {
            return None;
        }
        let fill = if negative { 0xFF } else { 0x00 };
        let mut buf = [fill; 16];
        buf[16 - slice.len()..].copy_from_slice(slice);
        Some(i128::from_be_bytes(buf))
    }

    #[cold]
    #[inline(never)]
    fn read_decimal_as_string(&mut self) -> FastResult<String> {
        let scale = self.read_i32()?;
        let unscaled_str = match self.peek()? {
            BC_BIGINT => {
                self.cur = unsafe { self.cur.add(1) };
                let bytes = self.read_bigint_bytes()?;
                Self::bigint_be_to_decimal_string(bytes)
            }
            BC_BIGINT_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                self.read_i64()?.to_string()
            }
            _ => self.read_i64()?.to_string(),
        };

        if scale == 0 {
            return Ok(unscaled_str);
        }

        let (neg, digits) = if let Some(rest) = unscaled_str.strip_prefix('-') {
            (true, rest)
        } else {
            (false, unscaled_str.as_str())
        };

        let mut out = String::new();
        if neg {
            out.push('-');
        }
        if scale > 0 {
            let scale_usize = scale as usize;
            if digits.len() <= scale_usize {
                out.push_str("0.");
                for _ in 0..(scale_usize - digits.len()) {
                    out.push('0');
                }
                out.push_str(digits);
            } else {
                let split = digits.len() - scale_usize;
                out.push_str(&digits[..split]);
                out.push('.');
                out.push_str(&digits[split..]);
            }
        } else {
            let zeros = scale.unsigned_abs() as usize;
            if zeros > 1024 {
                return Err(TinyError::invalid_length(scale));
            }
            out.push_str(digits);
            for _ in 0..zeros {
                out.push('0');
            }
        }
        Ok(out)
    }

    #[cold]
    fn format_nano(nano: i32) -> String {
        if nano <= 0 {
            return String::new();
        }
        let s = format!("{:09}", nano);
        let trimmed = s.trim_end_matches('0');
        format!(".{}", trimmed)
    }

    #[cold]
    #[inline(never)]
    fn read_local_date_string(&mut self) -> FastResult<String> {
        let b = self.read_bytes(4)?;
        let year = i16::from_be_bytes([b[0], b[1]]);
        let month = b[2];
        let day = b[3];
        Ok(format!("{:04}-{:02}-{:02}", year, month, day))
    }

    #[cold]
    #[inline(never)]
    fn read_local_time_string(&mut self) -> FastResult<String> {
        let b = self.read_bytes(3)?;
        let hour = b[0];
        let minute = b[1];
        let second = b[2];
        let nano = self.read_i32()?;
        Ok(format!(
            "{:02}:{:02}:{:02}{}",
            hour,
            minute,
            second,
            Self::format_nano(nano)
        ))
    }

    #[cold]
    #[inline(never)]
    fn read_local_datetime_string(&mut self) -> FastResult<String> {
        let b = self.read_bytes(7)?;
        let year = i16::from_be_bytes([b[0], b[1]]);
        let month = b[2];
        let day = b[3];
        let hour = b[4];
        let minute = b[5];
        let second = b[6];
        let nano = self.read_i32()?;
        Ok(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}",
            year,
            month,
            day,
            hour,
            minute,
            second,
            Self::format_nano(nano)
        ))
    }

    #[cold]
    #[inline(never)]
    fn read_zoned_datetime_string(&mut self) -> FastResult<String> {
        let dt = self.read_local_datetime_string()?;
        let zone = self.read_string_or_symbol()?;
        if zone == "Z" || zone.starts_with('+') || zone.starts_with('-') {
            Ok(format!("{}{}", dt, zone))
        } else {
            Ok(format!("{}[{}]", dt, zone))
        }
    }

    #[cold]
    #[inline(never)]
    fn read_timestamp_millis(&mut self, tag: u8) -> FastResult<i64> {
        match tag {
            BC_TIMESTAMP_MILLIS => Ok(self.read_u64_be()? as i64),
            BC_TIMESTAMP_SECONDS => Ok((self.read_u32_be()? as i32 as i64) * 1000),
            BC_TIMESTAMP_MINUTES => Ok((self.read_u32_be()? as i32 as i64) * 60_000),
            BC_TIMESTAMP => {
                let epoch_seconds = self.read_i64()?;
                let nano = self.read_i32()?;
                Ok(epoch_seconds
                    .saturating_mul(1000)
                    .saturating_add((nano / 1_000_000) as i64))
            }
            _ => Err(TinyError::syntax()),
        }
    }

    #[cold]
    #[inline(never)]
    fn deserialize_any_cold<V>(&mut self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_any(self, visitor)
    }

    #[cold]
    #[inline(never)]
    fn deserialize_i64_slow<V>(&mut self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        let avail = end as usize - cur as usize;
        if b == BC_INT64_INT {
            if avail < 5 {
                return Err(TinyError::eof());
            }
            self.cur = unsafe { cur.add(5) };
            return visitor.visit_i64(i32::from_be(unsafe { (cur.add(1) as *const i32).read_unaligned() }) as i64);
        }
        if Self::is_int32_marker(b) {
            return visitor.visit_i64(self.read_i32()? as i64);
        }
        self.deserialize_any_cold(visitor)
    }

    #[cold]
    #[inline(never)]
    fn deserialize_f32_slow<V>(&mut self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        if self.peek()? == BC_FLOAT_INT {
            self.cur = unsafe { self.cur.add(1) };
            return visitor.visit_f32(self.read_i32()? as f32);
        }
        self.deserialize_any_cold(visitor)
    }

    #[cold]
    #[inline(never)]
    fn deserialize_f64_slow<V>(&mut self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        match self.peek()? {
            BC_DOUBLE_NUM_0 => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_f64(0.0)
            }
            BC_DOUBLE_NUM_1 => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_f64(1.0)
            }
            BC_DOUBLE_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_f64(self.read_i64()? as f64)
            }
            _ => self.deserialize_any_cold(visitor),
        }
    }

    #[cold]
    #[inline(never)]
    fn deserialize_char_slow<V>(&mut self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        if self.peek()? == BC_CHAR {
            self.cur = unsafe { self.cur.add(1) };
            let code = self.read_i32()?;
            let c = u32::try_from(code)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(TinyError::syntax)?;
            return visitor.visit_char(c);
        }
        self.deserialize_any_cold(visitor)
    }

    #[inline(never)]
    fn deserialize_str_slow<V>(&mut self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        if b == BC_STR_UTF8 {
            let avail = end as usize - cur as usize;
            if avail >= 2 {
                let b1 = unsafe { *cur.add(1) };
                if b1 <= BC_INT32_NUM_MAX {
                    let len = b1 as usize;
                    if 2 + len > avail {
                        return Err(TinyError::eof());
                    }
                    let data = unsafe { cur.add(2) };
                    self.cur = unsafe { data.add(len) };
                    let slice = unsafe { std::slice::from_raw_parts(data, len) };
                    let s = from_utf8_fast(slice).ok_or_else(TinyError::syntax)?;
                    return visitor.visit_borrowed_str(s);
                }
            }
            self.cur = unsafe { cur.add(1) };
            let len = self.read_len()?;
            let bytes = self.read_bytes(len)?;
            let s = from_utf8_fast(bytes).ok_or_else(TinyError::syntax)?;
            return visitor.visit_borrowed_str(s);
        }
        self.deserialize_str_very_slow(visitor, b)
    }

    #[cold]
    #[inline(never)]
    fn deserialize_str_very_slow<V>(&mut self, visitor: V, b: u8) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        match b {
            BC_SYMBOL => match self.read_symbol()? {
                Cow::Borrowed(s) => visitor.visit_borrowed_str(s),
                Cow::Owned(s) => visitor.visit_string(s),
            },
            BC_STR_ASCII | BC_STR_UTF16 | BC_STR_UTF16LE | BC_STR_UTF16BE => {
                match self.read_raw_string()? {
                    Cow::Borrowed(s) => visitor.visit_borrowed_str(s),
                    Cow::Owned(s) => visitor.visit_string(s),
                }
            }
            BC_DECIMAL => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_string(self.read_decimal_as_string()?)
            }
            BC_DECIMAL_LONG | BC_BIGINT_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_string(self.read_i64()?.to_string())
            }
            BC_BIGINT => {
                self.cur = unsafe { self.cur.add(1) };
                let bytes = self.read_bigint_bytes()?;
                visitor.visit_string(Self::bigint_be_to_decimal_string(bytes))
            }
            0xf0..=0xff
            | 0x00..=0x2f
            | 0x30..=0x3f
            | 0x40..=0x47
            | BC_INT32
            | BC_INT8
            | BC_INT16 => {
                let i = self.read_i32()?;
                visitor.visit_string(i.to_string())
            }
            BC_INT64_NUM_MIN..=BC_INT64_NUM_MAX
            | BC_INT64
            | BC_INT64_INT
            | BC_INT64_BYTE_MIN..=BC_INT64_BYTE_MAX
            | BC_INT64_SHORT_MIN..=BC_INT64_SHORT_MAX => {
                let i = self.read_i64()?;
                visitor.visit_string(i.to_string())
            }
            BC_TIMESTAMP_MILLIS
            | BC_TIMESTAMP_SECONDS
            | BC_TIMESTAMP_MINUTES
            | BC_TIMESTAMP => {
                self.cur = unsafe { self.cur.add(1) };
                let millis = self.read_timestamp_millis(b)?;
                visitor.visit_string(millis.to_string())
            }
            _ => self.deserialize_any_cold(visitor),
        }
    }

    fn deserialize_any_inner<V>(&mut self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let b = self.peek()?;
        match b {
            BC_NULL => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_none()
            }
            BC_TRUE => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_bool(true)
            }
            BC_FALSE => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_bool(false)
            }
            BC_INT8 => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_i8(self.next_byte()? as i8)
            }
            BC_INT16 => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_i16(self.read_u16_be()? as i16)
            }
            0xf0..=0xff | 0x00..=0x2f | 0x30..=0x3f | 0x40..=0x47 | BC_INT32 => {
                visitor.visit_i32(self.read_i32()?)
            }
            BC_INT64_NUM_MIN..=BC_INT64_NUM_MAX
            | BC_INT64
            | BC_INT64_INT
            | BC_INT64_BYTE_MIN..=BC_INT64_BYTE_MAX
            | BC_INT64_SHORT_MIN..=BC_INT64_SHORT_MAX => visitor.visit_i64(self.read_i64()?),
            BC_FLOAT => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_f32(f32::from_bits(self.read_u32_be()?))
            }
            BC_FLOAT_INT => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_f32(self.read_i32()? as f32)
            }
            BC_DOUBLE => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_f64(f64::from_bits(self.read_u64_be()?))
            }
            BC_DOUBLE_NUM_0 => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_f64(0.0)
            }
            BC_DOUBLE_NUM_1 => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_f64(1.0)
            }
            BC_DOUBLE_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_f64(self.read_i64()? as f64)
            }
            BC_BIGINT_LONG | BC_DECIMAL_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_i64(self.read_i64()?)
            }
            BC_BIGINT => {
                self.cur = unsafe { self.cur.add(1) };
                let bytes = self.read_bigint_bytes()?;
                if let Some(v) = Self::bigint_be_to_i128(bytes) {
                    if let Ok(v64) = i64::try_from(v) {
                        visitor.visit_i64(v64)
                    } else if let Ok(u64v) = u64::try_from(v) {
                        visitor.visit_u64(u64v)
                    } else {
                        visitor.visit_i128(v)
                    }
                } else {
                    visitor.visit_string(Self::bigint_be_to_decimal_string(bytes))
                }
            }
            BC_DECIMAL => {
                self.cur = unsafe { self.cur.add(1) };
                let s = self.read_decimal_as_string()?;
                let f = s.parse::<f64>().map_err(|_| TinyError::syntax())?;
                visitor.visit_f64(f)
            }
            BC_LOCAL_DATE => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_string(self.read_local_date_string()?)
            }
            BC_LOCAL_TIME => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_string(self.read_local_time_string()?)
            }
            BC_LOCAL_DATETIME => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_string(self.read_local_datetime_string()?)
            }
            BC_TIMESTAMP_WITH_TIMEZONE => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_string(self.read_zoned_datetime_string()?)
            }
            BC_TIMESTAMP_MILLIS
            | BC_TIMESTAMP_SECONDS
            | BC_TIMESTAMP_MINUTES
            | BC_TIMESTAMP => {
                self.cur = unsafe { self.cur.add(1) };
                let millis = self.read_timestamp_millis(b)?;
                visitor.visit_i64(millis)
            }
            BC_BINARY => {
                self.cur = unsafe { self.cur.add(1) };
                let len = self.read_len()?;
                let bytes = self.read_bytes(len)?;
                visitor.visit_borrowed_bytes(bytes)
            }
            BC_TYPED_ANY => {
                let mut typed_depth = 0u32;
                while self.peek()? == BC_TYPED_ANY {
                    if typed_depth >= self.remaining_depth {
                        return Err(TinyError::depth_limit(self.max_depth as usize));
                    }
                    typed_depth += 1;
                    self.read_typed_any_header()?;
                }
                self.deserialize_any_inner(visitor)
            }
            BC_REFERENCE => {
                self.cur = unsafe { self.cur.add(1) };
                match self.read_string_or_symbol()? {
                    Cow::Borrowed(s) => visitor.visit_borrowed_str(s),
                    Cow::Owned(s) => visitor.visit_string(s),
                }
            }
            BC_CHAR => {
                self.cur = unsafe { self.cur.add(1) };
                let code = self.read_i32()?;
                let c = u32::try_from(code)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(TinyError::syntax)?;
                visitor.visit_char(c)
            }
            0x49..=0x78
            | BC_STR_ASCII
            | BC_STR_UTF8
            | BC_STR_UTF16
            | BC_STR_UTF16LE
            | BC_STR_UTF16BE
            | BC_SYMBOL => match self.read_string_or_symbol()? {
                Cow::Borrowed(s) => visitor.visit_borrowed_str(s),
                Cow::Owned(s) => visitor.visit_string(s),
            },
            BC_ARRAY_FIX_0..=BC_ARRAY_FIX_15 => {
                let len = (self.next_byte()? - BC_ARRAY_FIX_0) as usize;
                visitor.visit_seq(SeqAccess::new(self, len))
            }
            BC_ARRAY => {
                self.cur = unsafe { self.cur.add(1) };
                let len = self.read_len()?;
                visitor.visit_seq(SeqAccess::new(self, len))
            }
            BC_OBJECT => {
                self.cur = unsafe { self.cur.add(1) };
                visitor.visit_map(MapAccess::new(self))
            }
            _ => Err(TinyError::syntax()),
        }
    }
}

impl<'de> de::Deserializer<'de> for &mut FastDeserializer<'de> {
    type Error = TinyError;

    #[inline]
    fn deserialize_any<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.enter_recursion()?;
        let res = self.deserialize_any_inner(visitor);
        self.exit_recursion();
        res
    }

    #[inline(always)]
    fn deserialize_bool<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        if cur >= self.end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        if b == BC_TRUE || b == BC_FALSE {
            self.cur = unsafe { cur.add(1) };
            return visitor.visit_bool(b == BC_TRUE);
        }
        self.deserialize_any_cold(visitor)
    }

    #[inline(always)]
    fn deserialize_i8<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        if unsafe { *cur } == BC_INT8 {
            if (end as usize - cur as usize) < 2 {
                return Err(TinyError::eof());
            }
            let v = unsafe { *cur.add(1) as i8 };
            self.cur = unsafe { cur.add(2) };
            return visitor.visit_i8(v);
        }
        self.deserialize_any_cold(visitor)
    }

    #[inline(always)]
    fn deserialize_i16<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        if unsafe { *cur } == BC_INT16 {
            if (end as usize - cur as usize) < 3 {
                return Err(TinyError::eof());
            }
            let v = i16::from_be(unsafe { (cur.add(1) as *const i16).read_unaligned() });
            self.cur = unsafe { cur.add(3) };
            return visitor.visit_i16(v);
        }
        self.deserialize_any_cold(visitor)
    }

    #[inline(always)]
    fn deserialize_i32<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        let avail = end as usize - cur as usize;
        let val = if b.wrapping_add(16) <= 63 {
            self.cur = unsafe { cur.add(1) };
            (b as i8) as i32
        } else if b <= BC_INT32_BYTE_MAX {
            if avail < 2 {
                return Err(TinyError::eof());
            }
            let b1 = unsafe { *cur.add(1) };
            self.cur = unsafe { cur.add(2) };
            (((b as i32) - (BC_INT32_BYTE_ZERO as i32)) << 8) | (b1 as i32)
        } else if b <= BC_INT32_SHORT_MAX {
            if avail < 3 {
                return Err(TinyError::eof());
            }
            let lo = u16::from_be(unsafe { (cur.add(1) as *const u16).read_unaligned() });
            self.cur = unsafe { cur.add(3) };
            (((b as i32) - (BC_INT32_SHORT_ZERO as i32)) << 16) | (lo as i32)
        } else if b == BC_INT32 {
            if avail < 5 {
                return Err(TinyError::eof());
            }
            self.cur = unsafe { cur.add(5) };
            i32::from_be(unsafe { (cur.add(1) as *const i32).read_unaligned() })
        } else {
            return self.deserialize_any_cold(visitor);
        };
        visitor.visit_i32(val)
    }

    #[inline(always)]
    fn deserialize_i64<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        let avail = end as usize - cur as usize;
        let val = if b == BC_INT64 {
            if avail < 9 {
                return Err(TinyError::eof());
            }
            self.cur = unsafe { cur.add(9) };
            i64::from_be(unsafe { (cur.add(1) as *const i64).read_unaligned() })
        } else if (BC_INT64_SHORT_MIN..=BC_INT64_NUM_MAX).contains(&b) {
            if b >= BC_INT64_NUM_MIN {
                self.cur = unsafe { cur.add(1) };
                (b as i64) - (BC_INT64_NUM_ZERO as i64)
            } else if b >= BC_INT64_BYTE_MIN {
                if avail < 2 {
                    return Err(TinyError::eof());
                }
                let b1 = unsafe { *cur.add(1) };
                self.cur = unsafe { cur.add(2) };
                (((b as i64) - (BC_INT64_BYTE_ZERO as i64)) << 8) | (b1 as i64)
            } else {
                if avail < 3 {
                    return Err(TinyError::eof());
                }
                let lo = u16::from_be(unsafe { (cur.add(1) as *const u16).read_unaligned() });
                self.cur = unsafe { cur.add(3) };
                (((b as i64) - (BC_INT64_SHORT_ZERO as i64)) << 16) | (lo as i64)
            }
        } else {
            return self.deserialize_i64_slow(visitor);
        };
        visitor.visit_i64(val)
    }

    #[inline]
    fn deserialize_i128<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any_cold(visitor)
    }

    #[inline(always)]
    fn deserialize_u8<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_i32(visitor)
    }

    #[inline(always)]
    fn deserialize_u16<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_i32(visitor)
    }

    #[inline(always)]
    fn deserialize_u32<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_i64(visitor)
    }

    #[inline(always)]
    fn deserialize_u64<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_i64(visitor)
    }

    #[inline]
    fn deserialize_u128<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any_cold(visitor)
    }

    #[inline(always)]
    fn deserialize_f32<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        if unsafe { *cur } == BC_FLOAT {
            if (end as usize - cur as usize) < 5 {
                return Err(TinyError::eof());
            }
            let bits = u32::from_be(unsafe { (cur.add(1) as *const u32).read_unaligned() });
            self.cur = unsafe { cur.add(5) };
            return visitor.visit_f32(f32::from_bits(bits));
        }
        self.deserialize_f32_slow(visitor)
    }

    #[inline(always)]
    fn deserialize_f64<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        if unsafe { *cur } == BC_DOUBLE {
            if (end as usize - cur as usize) < 9 {
                return Err(TinyError::eof());
            }
            let bits = u64::from_be(unsafe { (cur.add(1) as *const u64).read_unaligned() });
            self.cur = unsafe { cur.add(9) };
            return visitor.visit_f64(f64::from_bits(bits));
        }
        self.deserialize_f64_slow(visitor)
    }

    #[inline(always)]
    fn deserialize_char<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        let avail = end as usize - cur as usize;
        if avail >= 3 && unsafe { *cur } == BC_CHAR {
            let b1 = unsafe { *cur.add(1) };
            if b1.wrapping_sub(0x38) <= 7 {
                let b2 = unsafe { *cur.add(2) };
                self.cur = unsafe { cur.add(3) };
                let cp = (((b1 - 0x38) as u32) << 8) | (b2 as u32);
                return visitor.visit_char(unsafe { char::from_u32_unchecked(cp) });
            }
            if avail >= 4 && b1.wrapping_sub(0x44) <= 3 {
                let lo = u16::from_be(unsafe { (cur.add(2) as *const u16).read_unaligned() });
                self.cur = unsafe { cur.add(4) };
                let cp = (((b1 - 0x44) as u32) << 16) | (lo as u32);
                let c = char::from_u32(cp).ok_or_else(TinyError::syntax)?;
                return visitor.visit_char(c);
            }
        }
        self.deserialize_char_slow(visitor)
    }

    #[inline(always)]
    fn deserialize_str<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        let fix_len = b.wrapping_sub(BC_STR_ASCII_FIX_MIN);
        if fix_len <= 47 {
            let len = fix_len as usize;
            let data = unsafe { cur.add(1) };
            let avail = end as usize - data as usize;
            if len > avail {
                return Err(TinyError::eof());
            }
            self.cur = unsafe { data.add(len) };
            if unsafe { is_ascii_with_slack(data, len, avail) } {
                let slice = unsafe { std::slice::from_raw_parts(data, len) };
                return visitor.visit_borrowed_str(unsafe { std::str::from_utf8_unchecked(slice) });
            }
            return self.visit_latin1_cold(data, len, visitor);
        }
        if b == BC_STR_UTF8 {
            let avail = end as usize - cur as usize;
            if avail >= 2 {
                let b1 = unsafe { *cur.add(1) };
                if b1 <= BC_INT32_NUM_MAX {
                    let len = b1 as usize;
                    if 2 + len > avail {
                        return Err(TinyError::eof());
                    }
                    let data = unsafe { cur.add(2) };
                    self.cur = unsafe { data.add(len) };
                    let slice = unsafe { std::slice::from_raw_parts(data, len) };
                    let s = from_utf8_fast(slice).ok_or_else(TinyError::syntax)?;
                    return visitor.visit_borrowed_str(s);
                }
            }
        }
        self.deserialize_str_slow(visitor)
    }

    #[inline(always)]
    fn deserialize_string<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_str(visitor)
    }

    #[inline(always)]
    fn deserialize_bytes<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        if self.peek()? == BC_BINARY {
            self.cur = unsafe { self.cur.add(1) };
            let len = self.read_len()?;
            let bytes = self.read_bytes(len)?;
            return visitor.visit_borrowed_bytes(bytes);
        }
        self.deserialize_any_cold(visitor)
    }

    #[inline(always)]
    fn deserialize_byte_buf<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_bytes(visitor)
    }

    #[inline(always)]
    fn deserialize_option<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        if self.peek()? == BC_NULL {
            self.cur = unsafe { self.cur.add(1) };
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    #[inline(always)]
    fn deserialize_unit<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        if self.peek()? == BC_NULL {
            self.cur = unsafe { self.cur.add(1) };
            visitor.visit_unit()
        } else {
            Err(TinyError::expected_enum())
        }
    }

    #[inline(always)]
    fn deserialize_unit_struct<V>(self, _name: &'static str, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_unit(visitor)
    }

    #[inline(always)]
    fn deserialize_newtype_struct<V>(self, _name: &'static str, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    #[inline(always)]
    fn deserialize_seq<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let b = self.peek()?;
        let fix = b.wrapping_sub(BC_ARRAY_FIX_0);
        if fix <= 15 {
            self.enter_recursion()?;
            self.cur = unsafe { self.cur.add(1) };
            let res = visitor.visit_seq(SeqAccess::new(self, fix as usize));
            self.exit_recursion();
            return res;
        }
        if b == BC_ARRAY {
            self.enter_recursion()?;
            self.cur = unsafe { self.cur.add(1) };
            let res = match self.read_len() {
                Ok(len) => visitor.visit_seq(SeqAccess::new(self, len)),
                Err(e) => Err(e),
            };
            self.exit_recursion();
            return res;
        }
        self.deserialize_any_cold(visitor)
    }

    #[inline(always)]
    fn deserialize_tuple<V>(self, _len: usize, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_seq(visitor)
    }

    #[inline(always)]
    fn deserialize_tuple_struct<V>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_seq(visitor)
    }

    #[inline(always)]
    fn deserialize_map<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        if cur < self.end && unsafe { *cur } == BC_OBJECT {
            self.enter_recursion()?;
            self.cur = unsafe { cur.add(1) };
            let res = visitor.visit_map(MapAccess::new(self));
            self.exit_recursion();
            return res;
        }
        self.deserialize_any_cold(visitor)
    }

    #[inline(always)]
    fn deserialize_struct<V>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_map(visitor)
    }

    #[inline]
    fn deserialize_enum<V>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.enter_recursion()?;
        let res = match self.peek()? {
            BC_TYPED_ANY => {
                self.read_typed_any_header()?;
                de::Deserializer::deserialize_enum(&mut *self, name, variants, visitor)
            }
            BC_OBJECT => {
                self.cur = unsafe { self.cur.add(1) };
                let val = visitor.visit_enum(EnumObjectAccess::new(self))?;
                if self.next_byte()? != BC_OBJECT_END {
                    return Err(TinyError::syntax());
                }
                Ok(val)
            }
            BC_SYMBOL => {
                let s = self.read_symbol()?;
                visitor.visit_enum(de::value::StrDeserializer::<TinyError>::new(&s))
            }
            b if FastDeserializer::is_string_marker(b) => {
                let s = self.read_raw_string()?;
                visitor.visit_enum(de::value::StrDeserializer::<TinyError>::new(&s))
            }
            _ => Err(TinyError::expected_enum()),
        };
        self.exit_recursion();
        res
    }

    #[inline(always)]
    fn deserialize_identifier<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        let cur = self.cur;
        let end = self.end;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        let fix_len = b.wrapping_sub(BC_STR_ASCII_FIX_MIN);
        if fix_len <= 47 {
            let len = fix_len as usize;
            let data = unsafe { cur.add(1) };
            let avail = end as usize - data as usize;
            if len > avail {
                return Err(TinyError::eof());
            }
            self.cur = unsafe { data.add(len) };
            if unsafe { is_ascii_with_slack(data, len, avail) } {
                let slice = unsafe { std::slice::from_raw_parts(data, len) };
                return visitor.visit_borrowed_str(unsafe { std::str::from_utf8_unchecked(slice) });
            }
            return self.visit_latin1_cold(data, len, visitor);
        }
        self.deserialize_str_slow(visitor)
    }

    #[inline]
    fn deserialize_ignored_any<V>(self, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        self.deserialize_any_cold(visitor)
    }
}

struct EnumObjectAccess<'a, 'de> {
    de: &'a mut FastDeserializer<'de>,
}

impl<'a, 'de> EnumObjectAccess<'a, 'de> {
    #[inline(always)]
    fn new(de: &'a mut FastDeserializer<'de>) -> Self {
        EnumObjectAccess { de }
    }
}

impl<'a, 'de> de::EnumAccess<'de> for EnumObjectAccess<'a, 'de> {
    type Error = TinyError;
    type Variant = Self;

    #[inline(always)]
    fn variant_seed<V>(self, seed: V) -> FastResult<(V::Value, Self::Variant)>
    where
        V: de::DeserializeSeed<'de>,
    {
        let val = seed.deserialize(&mut *self.de)?;
        Ok((val, self))
    }
}

impl<'a, 'de> de::VariantAccess<'de> for EnumObjectAccess<'a, 'de> {
    type Error = TinyError;

    #[inline(always)]
    fn unit_variant(self) -> FastResult<()> {
        de::Deserialize::deserialize(&mut *self.de)
    }

    #[inline(always)]
    fn newtype_variant_seed<T>(self, seed: T) -> FastResult<T::Value>
    where
        T: de::DeserializeSeed<'de>,
    {
        seed.deserialize(&mut *self.de)
    }

    #[inline(always)]
    fn tuple_variant<V>(self, _len: usize, visitor: V) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_seq(&mut *self.de, visitor)
    }

    #[inline(always)]
    fn struct_variant<V>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> FastResult<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_map(&mut *self.de, visitor)
    }
}

struct SeqAccess<'a, 'de> {
    de: &'a mut FastDeserializer<'de>,
    remaining: usize,
}

impl<'a, 'de> SeqAccess<'a, 'de> {
    #[inline(always)]
    fn new(de: &'a mut FastDeserializer<'de>, remaining: usize) -> Self {
        SeqAccess { de, remaining }
    }
}

impl<'a, 'de> de::SeqAccess<'de> for SeqAccess<'a, 'de> {
    type Error = TinyError;

    #[inline(always)]
    fn next_element_seed<T>(&mut self, seed: T) -> FastResult<Option<T::Value>>
    where
        T: de::DeserializeSeed<'de>,
    {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.de).map(Some)
    }

    #[inline(always)]
    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining.min(MAX_PREALLOC_SEQ))
    }
}

struct MapAccess<'a, 'de> {
    de: &'a mut FastDeserializer<'de>,
}

impl<'a, 'de> MapAccess<'a, 'de> {
    #[inline(always)]
    fn new(de: &'a mut FastDeserializer<'de>) -> Self {
        MapAccess { de }
    }
}

impl<'a, 'de> de::MapAccess<'de> for MapAccess<'a, 'de> {
    type Error = TinyError;

    #[inline(always)]
    fn next_key_seed<K>(&mut self, seed: K) -> FastResult<Option<K::Value>>
    where
        K: de::DeserializeSeed<'de>,
    {
        let cur = self.de.cur;
        if cur >= self.de.end {
            return Err(TinyError::eof());
        }
        if unsafe { *cur } == BC_OBJECT_END {
            self.de.cur = unsafe { cur.add(1) };
            return Ok(None);
        }
        seed.deserialize(&mut *self.de).map(Some)
    }

    #[inline(always)]
    fn next_value_seed<V>(&mut self, seed: V) -> FastResult<V::Value>
    where
        V: de::DeserializeSeed<'de>,
    {
        seed.deserialize(&mut *self.de)
    }
}

// ============================================================================
// Public Deserialization Entry Points & Backward-Compatible Wrapper
// ============================================================================

#[inline]
pub fn from_slice<'a, T>(s: &'a [u8]) -> Result<T>
where
    T: Deserialize<'a>,
{
    let mut deserializer = FastDeserializer::with_max_depth(s, DEFAULT_MAX_DEPTH);
    T::deserialize(&mut deserializer).map_err(TinyError::into_error)
}

pub struct Deserializer<'de> {
    inner: FastDeserializer<'de>,
}

impl<'de> Deserializer<'de> {
    #[inline]
    pub fn new(input: &'de [u8]) -> Self {
        Self::with_max_depth(input, DEFAULT_MAX_DEPTH)
    }

    #[inline]
    pub fn with_max_depth(input: &'de [u8], max_depth: usize) -> Self {
        Deserializer {
            inner: FastDeserializer::with_max_depth(input, max_depth),
        }
    }
}

impl<'de> de::Deserializer<'de> for &mut Deserializer<'de> {
    type Error = Error;

    #[inline]
    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_any(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_bool<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_bool(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_i8<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_i8(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_i16<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_i16(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_i32<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_i32(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_i64<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_i64(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_i128<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_i128(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_u8<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_u8(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_u16<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_u16(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_u32<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_u32(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_u64<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_u64(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_u128<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_u128(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_f32<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_f32(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_f64<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_f64(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_char<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_char(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_str<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_str(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_string<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_string(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_bytes<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_bytes(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_byte_buf<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_byte_buf(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_option(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_unit<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_unit(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_unit_struct<V>(self, name: &'static str, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_unit_struct(&mut self.inner, name, visitor)
            .map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_newtype_struct<V>(self, name: &'static str, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_newtype_struct(&mut self.inner, name, visitor)
            .map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_seq<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_seq(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_tuple<V>(self, len: usize, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_tuple(&mut self.inner, len, visitor)
            .map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_tuple_struct<V>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_tuple_struct(&mut self.inner, name, len, visitor)
            .map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_map<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_map(&mut self.inner, visitor).map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_struct<V>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_struct(&mut self.inner, name, fields, visitor)
            .map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_enum<V>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_enum(&mut self.inner, name, variants, visitor)
            .map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_identifier<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_identifier(&mut self.inner, visitor)
            .map_err(TinyError::into_error)
    }

    #[inline]
    fn deserialize_ignored_any<V>(self, visitor: V) -> Result<V::Value>
    where
        V: de::Visitor<'de>,
    {
        de::Deserializer::deserialize_ignored_any(&mut self.inner, visitor)
            .map_err(TinyError::into_error)
    }
}
