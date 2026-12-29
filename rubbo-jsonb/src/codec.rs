//! Native zero-overhead JSONB direct codec (`JsonbEncode` / `JsonbDecode`).
//!
//! Unlike Serde's generic `MapAccess` loop (which forces per-field `Option<T>`,
//! key-string validation, and a `FieldVisitor` dispatch switch on every field),
//! `#[derive(JsonbEncode, JsonbDecode)]` generates:
//!
//! - **Single-pass unchecked encoding** backed by an exact `jsonb_checked_max_size()`
//!   pre-pass, eliminating all per-field capacity checks and intermediate copies,
//!   and writing compile-time pre-encoded key bytes with single word stores.
//! - **Speculative straight-line decoding** that matches pre-encoded wire keys via
//!   single unaligned word comparisons and writes values directly into struct fields
//!   with zero `Option<T>` wrappers or loops, while falling back seamlessly to a
//!   full FastJson2-compatible out-of-order decoder (`BC_TYPED_ANY`, `BC_SYMBOL`,
//!   arbitrary field order, UTF-16/Latin-1/Decimal/DateTime, unknown-field skipping).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::hash::BuildHasher;
use std::marker::PhantomData;

use crate::constants::*;
use crate::de::DEFAULT_MAX_DEPTH;
use crate::error::{FastResult, Result, TinyError};
use crate::simd::{from_utf8_fast, is_ascii_slice, is_ascii_with_slack, write_short_str_fused};

const MAX_SYMBOLS: usize = 65536;
const MAX_PREALLOC_SEQ: usize = 4096;

/// Trailing write-slack bytes guaranteed past `jsonb_checked_max_size()` so partial
/// word stores (`u32`/`u64` advancing by 3..7 bytes) are always strictly in-bounds.
pub const ENCODE_TAIL_SLACK: usize = 8;

// ============================================================================
// Public Entry Points
// ============================================================================

/// Encodes `value` directly into a newly allocated `Vec<u8>` with a single
/// allocation and zero per-field capacity checks.
#[inline]
pub fn encode_to_vec<T: JsonbEncode + ?Sized>(value: &T) -> Result<Vec<u8>> {
    let max_size = value.jsonb_checked_max_size().map_err(TinyError::into_error)?;
    let alloc_cap = max_size
        .checked_add(ENCODE_TAIL_SLACK)
        .ok_or_else(|| crate::error::Error::UnsupportedType("Encoded size overflow".to_string()))?;
    let mut out = Vec::with_capacity(alloc_cap);
    let base = out.as_mut_ptr();
    // SAFETY: `out` has capacity >= `max_size + ENCODE_TAIL_SLACK`.
    let end = unsafe { value.jsonb_encode_unchecked(base) };
    let written = end as usize - base as usize;
    debug_assert!(written <= max_size);
    // SAFETY: `written` bytes have been initialized in `out[..written]`.
    unsafe { out.set_len(written) };
    Ok(out)
}

/// Encodes `value` directly into a caller-provided `Vec<u8>` (appending to it),
/// reserving space once up front and performing zero per-field capacity checks.
#[inline]
pub fn encode_to_vec_into<T: JsonbEncode + ?Sized>(value: &T, buf: &mut Vec<u8>) -> Result<()> {
    let max_size = value.jsonb_checked_max_size().map_err(TinyError::into_error)?;
    let reserve_len = max_size
        .checked_add(ENCODE_TAIL_SLACK)
        .ok_or_else(|| crate::error::Error::UnsupportedType("Encoded size overflow".to_string()))?;
    buf.reserve(reserve_len);
    let old_len = buf.len();
    let base = buf.as_mut_ptr();
    // SAFETY: `buf.capacity() - old_len >= max_size + ENCODE_TAIL_SLACK`.
    let start = unsafe { base.add(old_len) };
    let end = unsafe { value.jsonb_encode_unchecked(start) };
    let written = end as usize - start as usize;
    debug_assert!(written <= max_size);
    // SAFETY: `old_len + written` bytes are initialized and <= capacity.
    unsafe { buf.set_len(old_len + written) };
    Ok(())
}

/// Encodes `value` into a `Vec<u8>` pre-allocated with at least `capacity` bytes.
#[inline]
pub fn encode_to_vec_with_capacity<T: JsonbEncode + ?Sized>(
    value: &T,
    capacity: usize,
) -> Result<Vec<u8>> {
    let max_size = value.jsonb_checked_max_size().map_err(TinyError::into_error)?;
    let min_cap = max_size
        .checked_add(ENCODE_TAIL_SLACK)
        .ok_or_else(|| crate::error::Error::UnsupportedType("Encoded size overflow".to_string()))?;
    let mut out = Vec::with_capacity(capacity.max(min_cap));
    let base = out.as_mut_ptr();
    let end = unsafe { value.jsonb_encode_unchecked(base) };
    let written = end as usize - base as usize;
    debug_assert!(written <= max_size);
    unsafe { out.set_len(written) };
    Ok(out)
}

/// Decodes `T` directly from a JSONB byte slice using the speculative fast path
/// with full FastJson2 compatibility fallback.
#[inline]
pub fn decode_from_slice<'de, T: JsonbDecode<'de>>(input: &'de [u8]) -> Result<T> {
    decode_from_slice_with_max_depth(input, DEFAULT_MAX_DEPTH)
}

/// Decodes `T` directly from a JSONB byte slice with a custom recursion depth limit.
#[inline]
pub fn decode_from_slice_with_max_depth<'de, T: JsonbDecode<'de>>(
    input: &'de [u8],
    max_depth: usize,
) -> Result<T> {
    let mut reader = Reader::with_max_depth(input, max_depth);
    let mut p = reader.cur;
    let end = reader.end;
    let res = T::jsonb_decode_cursor(&mut p, end, &mut reader);
    reader.cur = p;
    res.map_err(TinyError::into_error)
}

// ============================================================================
// Core Traits
// ============================================================================

/// Direct zero-overhead JSONB encoder trait (implemented for primitives, collections,
/// and generated by `#[derive(JsonbEncode)]`).
pub trait JsonbEncode {
    /// True if `jsonb_checked_max_size()` is always `Ok(Self::FIXED_MAX_SIZE)` with no
    /// runtime validation needed.
    const IS_FIXED_SIZE: bool = false;
    /// Compile-time upper bound on encoded byte length when `IS_FIXED_SIZE` is true.
    const FIXED_MAX_SIZE: usize = 0;

    /// Returns a guaranteed upper bound on the bytes `jsonb_encode_unchecked` will emit,
    /// while validating fallible constraints (`u64 <= i64::MAX`, lengths `<= i32::MAX`).
    fn jsonb_checked_max_size(&self) -> FastResult<usize>;

    /// Encodes `self` into `dst` without capacity checks and returns the advanced pointer.
    ///
    /// # Safety
    /// `dst` must be valid for writes of at least `self.jsonb_checked_max_size()? + ENCODE_TAIL_SLACK` bytes.
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8;
}

/// Direct zero-overhead JSONB decoder trait (implemented for primitives, collections,
/// and generated by `#[derive(JsonbDecode)]`).
pub trait JsonbDecode<'de>: Sized {
    /// Whether decoding this type can recursively decode nested containers (`BC_OBJECT` / `BC_ARRAY`).
    /// Leaf types (`false`) skip depth-counter updates on their fast path with zero security loss.
    const MAY_RECURSE: bool = false;

    /// Returns `Some(default_val)` when a missing field of this type should default
    /// (e.g. `Option<T>` defaults to `None`), matching Serde/FastJson2 behavior.
    #[inline(always)]
    fn jsonb_missing_default() -> Option<Self> {
        None
    }

    /// Decodes `Self` using local register cursor `(p, end)` with fallback access to `r`.
    fn jsonb_decode_cursor(
        p: &mut *const u8,
        end: *const u8,
        r: &mut Reader<'de>,
    ) -> FastResult<Self>;

    /// Decodes `Self` directly from `Reader<'de>`.
    #[inline(always)]
    fn jsonb_decode(r: &mut Reader<'de>) -> FastResult<Self> {
        let mut p = r.cur;
        let end = r.end;
        let res = Self::jsonb_decode_cursor(&mut p, end, r);
        r.cur = p;
        res
    }
}

// ============================================================================
// Low-Level Unchecked Encoding Helpers (used by impls & derive macro)
// ============================================================================

/// Writes a single byte at `dst` and returns `dst.add(1)`.
///
/// # Safety
/// `dst` must be valid for writing at least 1 byte.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_u8(dst: *mut u8, b: u8) -> *mut u8 {
    unsafe {
        *dst = b;
        dst.add(1)
    }
}

/// Writes a native-endian `u16` unaligned at `dst` and returns `dst.add(2)`.
///
/// # Safety
/// `dst` must be valid for writing at least 2 bytes.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_u16_ne(dst: *mut u8, v: u16) -> *mut u8 {
    unsafe {
        (dst as *mut u16).write_unaligned(v);
        dst.add(2)
    }
}

/// Writes a `u32` unaligned at `dst` and advances by `advance` bytes.
///
/// # Safety
/// `dst` must be valid for writing at least `max(4, advance)` bytes.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_u32_partial(dst: *mut u8, v: u32, advance: usize) -> *mut u8 {
    unsafe {
        (dst as *mut u32).write_unaligned(v);
        dst.add(advance)
    }
}

/// Writes a `u64` unaligned at `dst` and advances by `advance` bytes.
///
/// # Safety
/// `dst` must be valid for writing at least `max(8, advance)` bytes.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_u64_partial(dst: *mut u8, v: u64, advance: usize) -> *mut u8 {
    unsafe {
        (dst as *mut u64).write_unaligned(v);
        dst.add(advance)
    }
}

/// Copies a static byte slice to `dst` and returns `dst.add(bytes.len())`.
///
/// # Safety
/// `dst` must be valid for writing at least `bytes.len()` bytes and must not overlap `bytes`.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_const_bytes(dst: *mut u8, bytes: &'static [u8]) -> *mut u8 {
    let len = bytes.len();
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, len);
        dst.add(len)
    }
}

/// Encodes an `i32` in FastJson2 JSONB format directly into `p`.
///
/// # Safety
/// `p` must have at least 8 bytes of writable capacity (5 bytes payload + 3 bytes slack for
/// unaligned word stores).
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_i32_unchecked(p: *mut u8, v: i32) -> *mut u8 {
    unsafe {
        if v.wrapping_add(16) as u32 <= 63 {
            *p = v as u8;
            p.add(1)
        } else if v.wrapping_add(2048) as u32 <= 4095 {
            (p as *mut u16).write_unaligned((v.wrapping_add(0x3800) as u16).to_be());
            p.add(2)
        } else if v.wrapping_add(262_144) as u32 <= 524_287 {
            let enc = ((v.wrapping_add(0x0044_0000) as u32) << 8).to_be();
            (p as *mut u32).write_unaligned(enc);
            p.add(3)
        } else {
            #[cfg(target_endian = "little")]
            {
                let word = (BC_INT32 as u64) | (((v as u32).to_be() as u64) << 8);
                (p as *mut u64).write_unaligned(word);
            }
            #[cfg(target_endian = "big")]
            {
                *p = BC_INT32;
                (p.add(1) as *mut u32).write_unaligned(v as u32);
            }
            p.add(5)
        }
    }
}

/// Encodes an `i64` in FastJson2 JSONB format directly into `p`.
///
/// # Safety
/// `p` must have at least 9 bytes of writable capacity.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_i64_unchecked(p: *mut u8, v: i64) -> *mut u8 {
    unsafe {
        if v.wrapping_add(8) as u64 <= 23 {
            *p = v.wrapping_add(BC_INT64_NUM_ZERO as i64) as u8;
            p.add(1)
        } else if v.wrapping_add(2048) as u64 <= 4095 {
            (p as *mut u16).write_unaligned((v.wrapping_add(0xD000) as u16).to_be());
            p.add(2)
        } else if v.wrapping_add(262_144) as u64 <= 524_287 {
            let enc = ((v.wrapping_add(0x00C4_0000) as u32) << 8).to_be();
            (p as *mut u32).write_unaligned(enc);
            p.add(3)
        } else if v >= (i32::MIN as i64) && v <= (i32::MAX as i64) {
            #[cfg(target_endian = "little")]
            {
                let word = (BC_INT64_INT as u64) | (((v as i32 as u32).to_be() as u64) << 8);
                (p as *mut u64).write_unaligned(word);
            }
            #[cfg(target_endian = "big")]
            {
                *p = BC_INT64_INT;
                (p.add(1) as *mut u32).write_unaligned(v as i32 as u32);
            }
            p.add(5)
        } else {
            *p = BC_INT64;
            (p.add(1) as *mut u64).write_unaligned((v as u64).to_be());
            p.add(9)
        }
    }
}

/// Encodes a `char` in FastJson2 JSONB format directly into `p`.
///
/// # Safety
/// `p` must have at least 6 bytes of writable capacity.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_char_unchecked(p: *mut u8, v: char) -> *mut u8 {
    let cp = v as u32;
    unsafe {
        if cp <= 47 {
            (p as *mut u16).write_unaligned(u16::from_ne_bytes([BC_CHAR, cp as u8]));
            p.add(2)
        } else if cp <= 2047 {
            let enc = (0x9038_0000u32 + (cp << 8)).to_be();
            (p as *mut u32).write_unaligned(enc);
            p.add(3)
        } else if cp <= 262_143 {
            let enc = (0x9044_0000u32 + cp).to_be();
            (p as *mut u32).write_unaligned(enc);
            p.add(4)
        } else {
            *p = BC_CHAR;
            *p.add(1) = BC_INT32;
            (p.add(2) as *mut u32).write_unaligned(cp.to_be());
            p.add(6)
        }
    }
}

/// Encodes an `f32` in FastJson2 JSONB format directly into `p`.
///
/// # Safety
/// `p` must have at least 8 bytes of writable capacity.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_f32_unchecked(p: *mut u8, v: f32) -> *mut u8 {
    let int_val = v as i32;
    if (int_val as f32) == v
        && (int_val.wrapping_add(262_144) as u32) <= 524_287
        && v.to_bits() != (-0.0f32).to_bits()
    {
        return unsafe { write_f32_int_cold(p, int_val) };
    }
    unsafe {
        #[cfg(target_endian = "little")]
        {
            let word = (BC_FLOAT as u64) | ((v.to_bits().to_be() as u64) << 8);
            (p as *mut u64).write_unaligned(word);
        }
        #[cfg(target_endian = "big")]
        {
            *p = BC_FLOAT;
            (p.add(1) as *mut u32).write_unaligned(v.to_bits());
        }
        p.add(5)
    }
}

#[cold]
#[inline(never)]
unsafe fn write_f32_int_cold(p: *mut u8, int_val: i32) -> *mut u8 {
    unsafe {
        *p = BC_FLOAT_INT;
        write_i32_unchecked(p.add(1), int_val)
    }
}

/// Encodes an `f64` in FastJson2 JSONB format directly into `p`.
///
/// # Safety
/// `p` must have at least 10 bytes of writable capacity.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_f64_unchecked(p: *mut u8, v: f64) -> *mut u8 {
    let int_val = v as i32;
    if (int_val as f64) == v {
        return unsafe { write_f64_int_cold(p, v, int_val) };
    }
    unsafe {
        *p = BC_DOUBLE;
        (p.add(1) as *mut u64).write_unaligned(v.to_bits().to_be());
        p.add(9)
    }
}

#[cold]
#[inline(never)]
unsafe fn write_f64_int_cold(p: *mut u8, v: f64, int_val: i32) -> *mut u8 {
    let bits = v.to_bits();
    unsafe {
        if bits == 0 {
            *p = BC_DOUBLE_NUM_0;
            p.add(1)
        } else if bits == 1.0f64.to_bits() {
            *p = BC_DOUBLE_NUM_1;
            p.add(1)
        } else if int_val != 0 {
            *p = BC_DOUBLE_LONG;
            write_i64_unchecked(p.add(1), int_val as i64)
        } else {
            *p = BC_DOUBLE;
            (p.add(1) as *mut u64).write_unaligned(bits.to_be());
            p.add(9)
        }
    }
}

/// Encodes a `&str` in FastJson2 JSONB format directly into `p`.
///
/// # Safety
/// `p` must have at least `s.len() + 8` bytes of writable capacity.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_str_unchecked(p: *mut u8, s: &str) -> *mut u8 {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len <= 47 {
        let written = unsafe { write_short_str_fused(p, bytes.as_ptr(), len) };
        return unsafe { p.add(written) };
    }
    unsafe { write_long_str_unchecked_cold(p, bytes) }
}

#[cold]
#[inline(never)]
unsafe fn write_long_str_unchecked_cold(p: *mut u8, bytes: &[u8]) -> *mut u8 {
    let len = bytes.len();
    unsafe {
        *p = if is_ascii_slice(bytes) {
            BC_STR_ASCII
        } else {
            BC_STR_UTF8
        };
        let p = write_i32_unchecked(p.add(1), len as i32);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, len);
        p.add(len)
    }
}

/// Encodes a JSONB array header for `len` elements directly into `p`.
///
/// # Safety
/// `p` must have at least 9 bytes of writable capacity.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn write_array_header_unchecked(p: *mut u8, len: usize) -> *mut u8 {
    unsafe {
        if len <= 15 {
            *p = BC_ARRAY_FIX_0 + len as u8;
            p.add(1)
        } else {
            *p = BC_ARRAY;
            write_i32_unchecked(p.add(1), len as i32)
        }
    }
}

// ============================================================================
// Low-Level Speculative Key-Matching Helpers (used by derive macro)
// ============================================================================

/// Matches a 1..=4 byte pre-encoded wire key using a single unaligned `u32` load.
/// Safe whenever `end - p >= 4` (if `< 4`, returns `false` and caller falls back).
///
/// # Safety
/// `p` and `end` must point into the same allocation with `p <= end`, and `[p, end)` must be
/// valid for reads.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn match_key_u32(p: *const u8, end: *const u8, expected: u32, mask: u32) -> bool {
    if (end as usize - p as usize) < 4 {
        return false;
    }
    let word = unsafe { (p as *const u32).read_unaligned() };
    (word & mask) == expected
}

/// Matches an exact 4-byte pre-encoded wire key using a single unaligned `u32` load.
///
/// # Safety
/// `p` and `end` must point into the same allocation with `p <= end`, and `[p, end)` must be
/// valid for reads.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn match_key_u32_exact(p: *const u8, end: *const u8, expected: u32) -> bool {
    if (end as usize - p as usize) < 4 {
        return false;
    }
    unsafe { (p as *const u32).read_unaligned() == expected }
}

/// Matches a 5..=7 byte pre-encoded wire key using a single unaligned `u64` load + mask.
/// Safe whenever `end - p >= 8` (if `< 8`, returns `false` and caller falls back).
///
/// # Safety
/// `p` and `end` must point into the same allocation with `p <= end`, and `[p, end)` must be
/// valid for reads.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn match_key_u64(p: *const u8, end: *const u8, expected: u64, mask: u64) -> bool {
    if (end as usize - p as usize) < 8 {
        return false;
    }
    let word = unsafe { (p as *const u64).read_unaligned() };
    (word & mask) == expected
}

/// Matches an exact 8-byte pre-encoded wire key using a single unaligned `u64` load.
///
/// # Safety
/// `p` and `end` must point into the same allocation with `p <= end`, and `[p, end)` must be
/// valid for reads.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn match_key_u64_exact(p: *const u8, end: *const u8, expected: u64) -> bool {
    if (end as usize - p as usize) < 8 {
        return false;
    }
    unsafe { (p as *const u64).read_unaligned() == expected }
}

/// Matches a 9..=16 byte pre-encoded wire key using two overlapping unaligned `u64` loads.
/// Requires ZERO trailing slack past `wire_len`.
///
/// # Safety
/// `p` and `end` must point into the same allocation with `p <= end`, `[p, end)` must be valid
/// for reads, and `wire_len` must be in `8..=16`.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn match_key_u64_overlap(
    p: *const u8,
    end: *const u8,
    first: u64,
    last: u64,
    wire_len: usize,
) -> bool {
    if (end as usize - p as usize) < wire_len {
        return false;
    }
    unsafe {
        let a = (p as *const u64).read_unaligned();
        let b = (p.add(wire_len - 8) as *const u64).read_unaligned();
        ((a ^ first) | (b ^ last)) == 0
    }
}

/// Matches an arbitrary-length pre-encoded wire key.
///
/// # Safety
/// `p` and `end` must point into the same allocation with `p <= end`, and `[p, end)` must be
/// valid for reads.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn match_key_slice(p: *const u8, end: *const u8, expected: &'static [u8]) -> bool {
    let len = expected.len();
    if (end as usize - p as usize) < len {
        return false;
    }
    let slice = unsafe { std::slice::from_raw_parts(p, len) };
    slice == expected
}

// ============================================================================
// Reader<'de> (Full FastJson2-Compatible State & Cold Fallback Helpers)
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

/// Direct JSONB binary reader supporting zero-copy slicing, symbol tables,
/// `BC_TYPED_ANY`, and full FastJson2 wire compatibility.
pub struct Reader<'de> {
    pub cur: *const u8,
    pub end: *const u8,
    remaining_depth: u32,
    max_depth: u32,
    symbols: Option<Box<SymbolTable<'de>>>,
    _marker: PhantomData<&'de [u8]>,
}

impl<'de> Drop for Reader<'de> {
    #[inline(always)]
    fn drop(&mut self) {
        if self.symbols.is_some() {
            self.drop_symbols_cold();
        }
    }
}

impl<'de> Reader<'de> {
    #[cold]
    #[inline(never)]
    fn drop_symbols_cold(&mut self) {
        self.symbols = None;
    }

    #[inline(always)]
    pub fn new(input: &'de [u8]) -> Self {
        Self::with_max_depth(input, DEFAULT_MAX_DEPTH)
    }

    #[inline(always)]
    pub fn with_max_depth(input: &'de [u8], max_depth: usize) -> Self {
        let cur = input.as_ptr();
        let end = unsafe { cur.add(input.len()) };
        let capped = max_depth.min(u32::MAX as usize) as u32;
        Reader {
            cur,
            end,
            remaining_depth: capped,
            max_depth: capped,
            symbols: None,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn avail(&self) -> usize {
        self.end as usize - self.cur as usize
    }

    #[inline(always)]
    pub fn enter_recursion(&mut self) -> FastResult<()> {
        if self.remaining_depth == 0 {
            return Err(TinyError::depth_limit(self.max_depth as usize));
        }
        self.remaining_depth -= 1;
        Ok(())
    }

    #[inline(always)]
    pub fn exit_recursion(&mut self) {
        self.remaining_depth += 1;
    }

    #[inline(always)]
    pub fn peek(&self) -> FastResult<u8> {
        if self.cur < self.end {
            Ok(unsafe { *self.cur })
        } else {
            Err(TinyError::eof())
        }
    }

    #[inline(always)]
    pub fn next_byte(&mut self) -> FastResult<u8> {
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
    pub fn read_bytes(&mut self, len: usize) -> FastResult<&'de [u8]> {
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
    pub fn read_len(&mut self) -> FastResult<usize> {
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
        let v = self.read_i32_any()?;
        if v < 0 {
            return Err(TinyError::invalid_length(v));
        }
        Ok(v as usize)
    }

    /// Skips any leading `BC_TYPED_ANY` wrappers (enforcing depth limits).
    #[cold]
    #[inline(never)]
    pub fn skip_typed_any(&mut self) -> FastResult<()> {
        let mut typed_depth = 0u32;
        while self.cur < self.end && unsafe { *self.cur } == BC_TYPED_ANY {
            if typed_depth >= self.remaining_depth {
                return Err(TinyError::depth_limit(self.max_depth as usize));
            }
            typed_depth += 1;
            self.read_typed_any_header()?;
        }
        Ok(())
    }

    /// Consumes leading `BC_TYPED_ANY` (if any) and then expects `BC_OBJECT`.
    #[cold]
    #[inline(never)]
    pub fn expect_object_start(&mut self) -> FastResult<()> {
        if self.peek()? == BC_TYPED_ANY {
            self.skip_typed_any()?;
        }
        if self.next_byte()? != BC_OBJECT {
            return Err(TinyError::syntax());
        }
        Ok(())
    }

    /// Checks whether the next byte is `BC_OBJECT_END`; if so, consumes it and returns `true`.
    #[inline(always)]
    pub fn consume_object_end(&mut self) -> FastResult<bool> {
        let cur = self.cur;
        if cur >= self.end {
            return Err(TinyError::eof());
        }
        if unsafe { *cur } == BC_OBJECT_END {
            self.cur = unsafe { cur.add(1) };
            return Ok(true);
        }
        Ok(false)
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
            let _ = self.read_i32_any()?;
            Ok(())
        } else if Self::is_string_marker(next) {
            let type_name = self.read_raw_string()?;
            if let Ok(after) = self.peek()
                && let Some(int_len) = Self::int32_encoded_len(after)
                && int_len < self.avail()
            {
                let id = self.read_i32_any()?;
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
    fn latin1_to_string(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            s.push(b as char);
        }
        s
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
    pub fn read_raw_string(&mut self) -> FastResult<Cow<'de, str>> {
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
                if unsafe { is_ascii_with_slack(bytes.as_ptr(), len, len) } {
                    Ok(Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(bytes) }))
                } else {
                    Ok(Cow::Owned(Self::latin1_to_string(bytes)))
                }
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
                let id = self.read_i32_any()?;
                self.record_symbol(id, s.clone())?;
            }
            Ok(s)
        } else if Self::is_int32_marker(next) {
            let id = self.read_i32_any()?;
            self.lookup_symbol_cow(id)
        } else {
            Err(TinyError::syntax())
        }
    }

    /// Reads an object key (supporting `BC_STR_ASCII_FIX`, `BC_SYMBOL`, UTF-8, UTF-16, Latin-1).
    #[inline]
    pub fn read_object_key(&mut self) -> FastResult<Cow<'de, str>> {
        let b = self.peek()?;
        let fix_len = b.wrapping_sub(BC_STR_ASCII_FIX_MIN);
        if fix_len <= 47 {
            let len = fix_len as usize;
            let data = unsafe { self.cur.add(1) };
            let avail = self.end as usize - data as usize;
            if len > avail {
                return Err(TinyError::eof());
            }
            self.cur = unsafe { data.add(len) };
            let slice = unsafe { std::slice::from_raw_parts(data, len) };
            if unsafe { is_ascii_with_slack(data, len, avail) } {
                return Ok(Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(slice) }));
            }
            return Ok(Cow::Owned(Self::latin1_to_string(slice)));
        }
        if b == BC_SYMBOL {
            return self.read_symbol();
        }
        self.read_raw_string()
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
        let scale = self.read_i32_any()?;
        let unscaled_str = match self.peek()? {
            BC_BIGINT => {
                self.cur = unsafe { self.cur.add(1) };
                let bytes = self.read_bigint_bytes()?;
                Self::bigint_be_to_decimal_string(bytes)
            }
            BC_BIGINT_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                self.read_i64_any()?.to_string()
            }
            _ => self.read_i64_any()?.to_string(),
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
        Ok(format!("{:04}-{:02}-{:02}", year, b[2], b[3]))
    }

    #[cold]
    #[inline(never)]
    fn read_local_time_string(&mut self) -> FastResult<String> {
        let b = self.read_bytes(3)?;
        let nano = self.read_i32_any()?;
        Ok(format!(
            "{:02}:{:02}:{:02}{}",
            b[0],
            b[1],
            b[2],
            Self::format_nano(nano)
        ))
    }

    #[cold]
    #[inline(never)]
    fn read_local_datetime_string(&mut self) -> FastResult<String> {
        let b = self.read_bytes(7)?;
        let year = i16::from_be_bytes([b[0], b[1]]);
        let nano = self.read_i32_any()?;
        Ok(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}",
            year,
            b[2],
            b[3],
            b[4],
            b[5],
            b[6],
            Self::format_nano(nano)
        ))
    }

    #[cold]
    #[inline(never)]
    fn read_zoned_datetime_string(&mut self) -> FastResult<String> {
        let dt = self.read_local_datetime_string()?;
        let zone = self.read_object_key()?;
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
                let epoch_seconds = self.read_i64_any()?;
                let nano = self.read_i32_any()?;
                Ok(epoch_seconds
                    .saturating_mul(1000)
                    .saturating_add((nano / 1_000_000) as i64))
            }
            _ => Err(TinyError::syntax()),
        }
    }

    #[cold]
    #[inline(never)]
    fn read_i32_any(&mut self) -> FastResult<i32> {
        if self.peek()? == BC_TYPED_ANY {
            self.skip_typed_any()?;
        }
        let b = self.next_byte()?;
        if b.wrapping_add(16) <= 63 {
            Ok((b as i8) as i32)
        } else if b <= BC_INT32_BYTE_MAX {
            let b1 = self.next_byte()?;
            Ok((((b as i32) - (BC_INT32_BYTE_ZERO as i32)) << 8) | (b1 as i32))
        } else if b <= BC_INT32_SHORT_MAX {
            let lo = self.read_u16_be()?;
            Ok((((b as i32) - (BC_INT32_SHORT_ZERO as i32)) << 16) | (lo as i32))
        } else if b == BC_INT32 {
            Ok(self.read_u32_be()? as i32)
        } else if b == BC_INT8 {
            Ok((self.next_byte()? as i8) as i32)
        } else if b == BC_INT16 {
            Ok((self.read_u16_be()? as i16) as i32)
        } else {
            self.cur = unsafe { self.cur.sub(1) };
            let v64 = self.read_i64_any()?;
            i32::try_from(v64).map_err(|_| TinyError::expected_integer())
        }
    }

    #[cold]
    #[inline(never)]
    fn read_i64_any(&mut self) -> FastResult<i64> {
        if self.peek()? == BC_TYPED_ANY {
            self.skip_typed_any()?;
        }
        let b = self.peek()?;
        match b {
            BC_INT64 => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(self.read_u64_be()? as i64)
            }
            BC_INT64_INT => {
                self.cur = unsafe { self.cur.add(1) };
                Ok((self.read_u32_be()? as i32) as i64)
            }
            BC_INT64_NUM_MIN..=BC_INT64_NUM_MAX => {
                self.cur = unsafe { self.cur.add(1) };
                Ok((b as i64) - (BC_INT64_NUM_ZERO as i64))
            }
            BC_INT64_BYTE_MIN..=BC_INT64_BYTE_MAX => {
                self.cur = unsafe { self.cur.add(1) };
                let b1 = self.next_byte()?;
                Ok((((b as i64) - (BC_INT64_BYTE_ZERO as i64)) << 8) | (b1 as i64))
            }
            BC_INT64_SHORT_MIN..=BC_INT64_SHORT_MAX => {
                self.cur = unsafe { self.cur.add(1) };
                let lo = self.read_u16_be()?;
                Ok((((b as i64) - (BC_INT64_SHORT_ZERO as i64)) << 16) | (lo as i64))
            }
            0xf0..=0xff | 0x00..=0x2f | 0x30..=0x3f | 0x40..=0x47 | BC_INT32 | BC_INT8 | BC_INT16 => {
                Ok(self.read_i32_any()? as i64)
            }
            BC_BIGINT_LONG | BC_DECIMAL_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                self.read_i64_any()
            }
            BC_BIGINT => {
                self.cur = unsafe { self.cur.add(1) };
                let bytes = self.read_bigint_bytes()?;
                Self::bigint_be_to_i128(bytes)
                    .and_then(|v| i64::try_from(v).ok())
                    .ok_or_else(TinyError::expected_integer)
            }
            BC_TIMESTAMP_MILLIS
            | BC_TIMESTAMP_SECONDS
            | BC_TIMESTAMP_MINUTES
            | BC_TIMESTAMP => {
                self.cur = unsafe { self.cur.add(1) };
                self.read_timestamp_millis(b)
            }
            _ => Err(TinyError::expected_integer()),
        }
    }

    #[cold]
    #[inline(never)]
    fn read_f64_any(&mut self) -> FastResult<f64> {
        if self.peek()? == BC_TYPED_ANY {
            self.skip_typed_any()?;
        }
        match self.peek()? {
            BC_DOUBLE => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(f64::from_bits(self.read_u64_be()?))
            }
            BC_DOUBLE_NUM_0 => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(0.0)
            }
            BC_DOUBLE_NUM_1 => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(1.0)
            }
            BC_DOUBLE_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(self.read_i64_any()? as f64)
            }
            BC_FLOAT => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(f32::from_bits(self.read_u32_be()?) as f64)
            }
            BC_FLOAT_INT => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(self.read_i32_any()? as f64)
            }
            BC_DECIMAL => {
                self.cur = unsafe { self.cur.add(1) };
                let s = self.read_decimal_as_string()?;
                s.parse::<f64>().map_err(|_| TinyError::syntax())
            }
            BC_DECIMAL_LONG | BC_BIGINT_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(self.read_i64_any()? as f64)
            }
            _ => Ok(self.read_i64_any()? as f64),
        }
    }

    #[cold]
    #[inline(never)]
    fn read_f32_any(&mut self) -> FastResult<f32> {
        if self.peek()? == BC_TYPED_ANY {
            self.skip_typed_any()?;
        }
        match self.peek()? {
            BC_FLOAT => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(f32::from_bits(self.read_u32_be()?))
            }
            BC_FLOAT_INT => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(self.read_i32_any()? as f32)
            }
            _ => Ok(self.read_f64_any()? as f32),
        }
    }

    #[cold]
    #[inline(never)]
    fn read_string_any(&mut self) -> FastResult<String> {
        if self.peek()? == BC_TYPED_ANY {
            self.skip_typed_any()?;
        }
        let b = self.peek()?;
        match b {
            0x49..=0x78
            | BC_STR_ASCII
            | BC_STR_UTF8
            | BC_STR_UTF16
            | BC_STR_UTF16LE
            | BC_STR_UTF16BE => Ok(self.read_raw_string()?.into_owned()),
            BC_SYMBOL => Ok(self.read_symbol()?.into_owned()),
            BC_REFERENCE => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(self.read_object_key()?.into_owned())
            }
            BC_LOCAL_DATE => {
                self.cur = unsafe { self.cur.add(1) };
                self.read_local_date_string()
            }
            BC_LOCAL_TIME => {
                self.cur = unsafe { self.cur.add(1) };
                self.read_local_time_string()
            }
            BC_LOCAL_DATETIME => {
                self.cur = unsafe { self.cur.add(1) };
                self.read_local_datetime_string()
            }
            BC_TIMESTAMP_WITH_TIMEZONE => {
                self.cur = unsafe { self.cur.add(1) };
                self.read_zoned_datetime_string()
            }
            BC_DECIMAL => {
                self.cur = unsafe { self.cur.add(1) };
                self.read_decimal_as_string()
            }
            BC_DECIMAL_LONG | BC_BIGINT_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(self.read_i64_any()?.to_string())
            }
            BC_BIGINT => {
                self.cur = unsafe { self.cur.add(1) };
                let bytes = self.read_bigint_bytes()?;
                Ok(Self::bigint_be_to_decimal_string(bytes))
            }
            BC_TIMESTAMP_MILLIS
            | BC_TIMESTAMP_SECONDS
            | BC_TIMESTAMP_MINUTES
            | BC_TIMESTAMP => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(self.read_timestamp_millis(b)?.to_string())
            }
            0xf0..=0xff
            | 0x00..=0x2f
            | 0x30..=0x3f
            | 0x40..=0x47
            | BC_INT32
            | BC_INT8
            | BC_INT16 => Ok(self.read_i32_any()?.to_string()),
            BC_INT64_NUM_MIN..=BC_INT64_NUM_MAX
            | BC_INT64
            | BC_INT64_INT
            | BC_INT64_BYTE_MIN..=BC_INT64_BYTE_MAX
            | BC_INT64_SHORT_MIN..=BC_INT64_SHORT_MAX => Ok(self.read_i64_any()?.to_string()),
            _ => Err(TinyError::expected_string()),
        }
    }

    /// Skips any JSONB value without allocating (enforcing depth limits).
    #[cold]
    #[inline(never)]
    pub fn skip_value(&mut self) -> FastResult<()> {
        self.enter_recursion()?;
        let res = self.skip_value_inner();
        self.exit_recursion();
        res
    }

    fn skip_value_inner(&mut self) -> FastResult<()> {
        let b = self.peek()?;
        match b {
            BC_NULL | BC_FALSE | BC_TRUE | BC_DOUBLE_NUM_0 | BC_DOUBLE_NUM_1 => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(())
            }
            0xf0..=0xff | 0x00..=0x2f | BC_INT64_NUM_MIN..=BC_INT64_NUM_MAX => {
                self.cur = unsafe { self.cur.add(1) };
                Ok(())
            }
            BC_INT8 | 0x30..=0x3f | BC_INT64_BYTE_MIN..=BC_INT64_BYTE_MAX => {
                let _ = self.read_bytes(2)?;
                Ok(())
            }
            BC_INT16 | 0x40..=0x47 | BC_INT64_SHORT_MIN..=BC_INT64_SHORT_MAX => {
                let _ = self.read_bytes(3)?;
                Ok(())
            }
            BC_INT32 | BC_INT64_INT | BC_FLOAT | BC_TIMESTAMP_SECONDS | BC_TIMESTAMP_MINUTES => {
                let _ = self.read_bytes(5)?;
                Ok(())
            }
            BC_INT64 | BC_DOUBLE | BC_TIMESTAMP_MILLIS => {
                let _ = self.read_bytes(9)?;
                Ok(())
            }
            BC_FLOAT_INT | BC_CHAR => {
                self.cur = unsafe { self.cur.add(1) };
                let _ = self.read_i32_any()?;
                Ok(())
            }
            BC_DOUBLE_LONG | BC_DECIMAL_LONG | BC_BIGINT_LONG => {
                self.cur = unsafe { self.cur.add(1) };
                let _ = self.read_i64_any()?;
                Ok(())
            }
            BC_BIGINT | BC_BINARY | BC_STR_ASCII | BC_STR_UTF8 | BC_STR_UTF16
            | BC_STR_UTF16LE | BC_STR_UTF16BE | BC_STR_GB18030 => {
                self.cur = unsafe { self.cur.add(1) };
                let len = self.read_len()?;
                let _ = self.read_bytes(len)?;
                Ok(())
            }
            BC_DECIMAL => {
                self.cur = unsafe { self.cur.add(1) };
                let _ = self.read_i32_any()?;
                match self.peek()? {
                    BC_BIGINT => {
                        self.cur = unsafe { self.cur.add(1) };
                        let len = self.read_len()?;
                        let _ = self.read_bytes(len)?;
                        Ok(())
                    }
                    BC_BIGINT_LONG => {
                        self.cur = unsafe { self.cur.add(1) };
                        let _ = self.read_i64_any()?;
                        Ok(())
                    }
                    _ => {
                        let _ = self.read_i64_any()?;
                        Ok(())
                    }
                }
            }
            0x49..=0x78 => {
                let len = (b - BC_STR_ASCII_FIX_MIN) as usize;
                let _ = self.read_bytes(1 + len)?;
                Ok(())
            }
            BC_SYMBOL => {
                let _ = self.read_symbol()?;
                Ok(())
            }
            BC_REFERENCE => {
                self.cur = unsafe { self.cur.add(1) };
                let _ = self.read_object_key()?;
                Ok(())
            }
            BC_LOCAL_DATE => {
                let _ = self.read_bytes(5)?;
                Ok(())
            }
            BC_LOCAL_TIME => {
                let _ = self.read_bytes(4)?;
                let _ = self.read_i32_any()?;
                Ok(())
            }
            BC_LOCAL_DATETIME => {
                let _ = self.read_bytes(8)?;
                let _ = self.read_i32_any()?;
                Ok(())
            }
            BC_TIMESTAMP_WITH_TIMEZONE => {
                let _ = self.read_bytes(8)?;
                let _ = self.read_i32_any()?;
                let _ = self.read_object_key()?;
                Ok(())
            }
            BC_TIMESTAMP => {
                self.cur = unsafe { self.cur.add(1) };
                let _ = self.read_i64_any()?;
                let _ = self.read_i32_any()?;
                Ok(())
            }
            BC_TYPED_ANY => {
                self.skip_typed_any()?;
                self.skip_value_inner()
            }
            BC_ARRAY_FIX_0..=BC_ARRAY_FIX_15 => {
                let len = (b - BC_ARRAY_FIX_0) as usize;
                self.cur = unsafe { self.cur.add(1) };
                for _ in 0..len {
                    self.skip_value()?;
                }
                Ok(())
            }
            BC_ARRAY => {
                self.cur = unsafe { self.cur.add(1) };
                let len = self.read_len()?;
                for _ in 0..len {
                    self.skip_value()?;
                }
                Ok(())
            }
            BC_OBJECT => {
                self.cur = unsafe { self.cur.add(1) };
                while !self.consume_object_end()? {
                    let _ = self.read_object_key()?;
                    self.skip_value()?;
                }
                Ok(())
            }
            _ => Err(TinyError::syntax()),
        }
    }
}

// ============================================================================
// Primitive & Standard Library Impls
// ============================================================================

impl JsonbEncode for bool {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 1;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(1)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_u8(dst, BC_FALSE + (*self as u8)) }
    }
}

impl<'de> JsonbDecode<'de> for bool {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if cur < end {
            let b = unsafe { *cur };
            if b == BC_TRUE || b == BC_FALSE {
                *p = unsafe { cur.add(1) };
                return Ok(b == BC_TRUE);
            }
        }
        let (v, next) = decode_bool_slow(cur, r)?;
        *p = next;
        Ok(v)
    }
}

#[cold]
#[inline(never)]
fn decode_bool_slow<'de>(cur: *const u8, r: &mut Reader<'de>) -> FastResult<(bool, *const u8)> {
    r.cur = cur;
    if r.peek()? == BC_TYPED_ANY {
        r.skip_typed_any()?;
    }
    let b = r.next_byte()?;
    match b {
        BC_TRUE => Ok((true, r.cur)),
        BC_FALSE => Ok((false, r.cur)),
        _ => Err(TinyError::syntax()),
    }
}

impl JsonbEncode for i8 {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 2;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(2)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_u16_ne(dst, u16::from_ne_bytes([BC_INT8, *self as u8])) }
    }
}

impl<'de> JsonbDecode<'de> for i8 {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if (end as usize - cur as usize) >= 2 && unsafe { *cur } == BC_INT8 {
            let v = unsafe { *cur.add(1) as i8 };
            *p = unsafe { cur.add(2) };
            return Ok(v);
        }
        let (v, next) = decode_i8_slow(cur, r)?;
        *p = next;
        Ok(v)
    }
}

#[cold]
#[inline(never)]
fn decode_i8_slow<'de>(cur: *const u8, r: &mut Reader<'de>) -> FastResult<(i8, *const u8)> {
    r.cur = cur;
    let v = r.read_i32_any()?;
    let out = i8::try_from(v).map_err(|_| TinyError::expected_integer())?;
    Ok((out, r.cur))
}

impl JsonbEncode for i16 {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 3;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(3)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        let be = self.to_be_bytes();
        unsafe { write_u32_partial(dst, u32::from_ne_bytes([BC_INT16, be[0], be[1], 0]), 3) }
    }
}

impl<'de> JsonbDecode<'de> for i16 {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if (end as usize - cur as usize) >= 3 && unsafe { *cur } == BC_INT16 {
            let v = i16::from_be(unsafe { (cur.add(1) as *const i16).read_unaligned() });
            *p = unsafe { cur.add(3) };
            return Ok(v);
        }
        let (v, next) = decode_i16_slow(cur, r)?;
        *p = next;
        Ok(v)
    }
}

#[cold]
#[inline(never)]
fn decode_i16_slow<'de>(cur: *const u8, r: &mut Reader<'de>) -> FastResult<(i16, *const u8)> {
    r.cur = cur;
    let v = r.read_i32_any()?;
    let out = i16::try_from(v).map_err(|_| TinyError::expected_integer())?;
    Ok((out, r.cur))
}

impl JsonbEncode for i32 {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 5;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(5)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_i32_unchecked(dst, *self) }
    }
}

impl<'de> JsonbDecode<'de> for i32 {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        let avail = end as usize - cur as usize;
        if b.wrapping_add(16) <= 63 {
            *p = unsafe { cur.add(1) };
            return Ok((b as i8) as i32);
        }
        if b <= BC_INT32_BYTE_MAX {
            if avail < 2 {
                return Err(TinyError::eof());
            }
            let b1 = unsafe { *cur.add(1) };
            *p = unsafe { cur.add(2) };
            return Ok((((b as i32) - (BC_INT32_BYTE_ZERO as i32)) << 8) | (b1 as i32));
        }
        if b <= BC_INT32_SHORT_MAX {
            if avail < 3 {
                return Err(TinyError::eof());
            }
            let lo = u16::from_be(unsafe { (cur.add(1) as *const u16).read_unaligned() });
            *p = unsafe { cur.add(3) };
            return Ok((((b as i32) - (BC_INT32_SHORT_ZERO as i32)) << 16) | (lo as i32));
        }
        if b == BC_INT32 {
            if avail < 5 {
                return Err(TinyError::eof());
            }
            *p = unsafe { cur.add(5) };
            return Ok(i32::from_be(unsafe { (cur.add(1) as *const i32).read_unaligned() }));
        }
        let (v, next) = decode_i32_slow(cur, r)?;
        *p = next;
        Ok(v)
    }
}

#[cold]
#[inline(never)]
fn decode_i32_slow<'de>(cur: *const u8, r: &mut Reader<'de>) -> FastResult<(i32, *const u8)> {
    r.cur = cur;
    let v = r.read_i32_any()?;
    Ok((v, r.cur))
}

impl JsonbEncode for i64 {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 9;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(9)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_i64_unchecked(dst, *self) }
    }
}

impl<'de> JsonbDecode<'de> for i64 {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        let avail = end as usize - cur as usize;
        if b == BC_INT64 {
            if avail < 9 {
                return Err(TinyError::eof());
            }
            *p = unsafe { cur.add(9) };
            return Ok(i64::from_be(unsafe { (cur.add(1) as *const i64).read_unaligned() }));
        }
        if (BC_INT64_SHORT_MIN..=BC_INT64_NUM_MAX).contains(&b) {
            if b >= BC_INT64_NUM_MIN {
                *p = unsafe { cur.add(1) };
                return Ok((b as i64) - (BC_INT64_NUM_ZERO as i64));
            }
            if b >= BC_INT64_BYTE_MIN {
                if avail < 2 {
                    return Err(TinyError::eof());
                }
                let b1 = unsafe { *cur.add(1) };
                *p = unsafe { cur.add(2) };
                return Ok((((b as i64) - (BC_INT64_BYTE_ZERO as i64)) << 8) | (b1 as i64));
            }
            if avail < 3 {
                return Err(TinyError::eof());
            }
            let lo = u16::from_be(unsafe { (cur.add(1) as *const u16).read_unaligned() });
            *p = unsafe { cur.add(3) };
            return Ok((((b as i64) - (BC_INT64_SHORT_ZERO as i64)) << 16) | (lo as i64));
        }
        let (v, next) = decode_i64_slow(cur, r)?;
        *p = next;
        Ok(v)
    }
}

#[cold]
#[inline(never)]
fn decode_i64_slow<'de>(cur: *const u8, r: &mut Reader<'de>) -> FastResult<(i64, *const u8)> {
    r.cur = cur;
    let v = r.read_i64_any()?;
    Ok((v, r.cur))
}

impl JsonbEncode for u8 {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 2;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(2)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_i32_unchecked(dst, *self as i32) }
    }
}

impl<'de> JsonbDecode<'de> for u8 {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let v = i32::jsonb_decode_cursor(p, end, r)?;
        u8::try_from(v).map_err(|_| TinyError::expected_integer())
    }
}

impl JsonbEncode for u16 {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 3;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(3)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_i32_unchecked(dst, *self as i32) }
    }
}

impl<'de> JsonbDecode<'de> for u16 {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let v = i32::jsonb_decode_cursor(p, end, r)?;
        u16::try_from(v).map_err(|_| TinyError::expected_integer())
    }
}

impl JsonbEncode for u32 {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 9;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(9)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        let v = *self;
        unsafe {
            if v <= (i32::MAX as u32) {
                write_i32_unchecked(dst, v as i32)
            } else {
                write_i64_unchecked(dst, v as i64)
            }
        }
    }
}

impl<'de> JsonbDecode<'de> for u32 {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let v = i64::jsonb_decode_cursor(p, end, r)?;
        u32::try_from(v).map_err(|_| TinyError::expected_integer())
    }
}

impl JsonbEncode for u64 {
    const IS_FIXED_SIZE: bool = false;
    const FIXED_MAX_SIZE: usize = 9;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        if *self <= (i64::MAX as u64) {
            Ok(9)
        } else {
            Err(TinyError::unsupported(format!(
                "u64 value {} exceeds i64::MAX in JSONB",
                *self
            )))
        }
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_i64_unchecked(dst, *self as i64) }
    }
}

impl<'de> JsonbDecode<'de> for u64 {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if cur < end && unsafe { *cur } == BC_BIGINT {
            return decode_u64_bigint_cold(p, r);
        }
        let v = i64::jsonb_decode_cursor(p, end, r)?;
        u64::try_from(v).map_err(|_| TinyError::expected_integer())
    }
}

#[cold]
#[inline(never)]
fn decode_u64_bigint_cold<'de>(p: &mut *const u8, r: &mut Reader<'de>) -> FastResult<u64> {
    r.cur = unsafe { (*p).add(1) };
    let bytes = r.read_bigint_bytes()?;
    *p = r.cur;
    Reader::bigint_be_to_i128(bytes)
        .and_then(|v| u64::try_from(v).ok())
        .ok_or_else(TinyError::expected_integer)
}

impl<'de> JsonbDecode<'de> for i128 {
    #[cold]
    fn jsonb_decode_cursor(p: &mut *const u8, _end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        r.cur = *p;
        if r.peek()? == BC_BIGINT {
            r.cur = unsafe { r.cur.add(1) };
            let bytes = r.read_bigint_bytes()?;
            *p = r.cur;
            return Reader::bigint_be_to_i128(bytes).ok_or_else(TinyError::expected_integer);
        }
        let v = r.read_i64_any()?;
        *p = r.cur;
        Ok(v as i128)
    }
}

impl JsonbEncode for f32 {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 5;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(5)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_f32_unchecked(dst, *self) }
    }
}

impl<'de> JsonbDecode<'de> for f32 {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if (end as usize - cur as usize) >= 5 && unsafe { *cur } == BC_FLOAT {
            let bits = u32::from_be(unsafe { (cur.add(1) as *const u32).read_unaligned() });
            *p = unsafe { cur.add(5) };
            return Ok(f32::from_bits(bits));
        }
        let (v, next) = decode_f32_slow(cur, r)?;
        *p = next;
        Ok(v)
    }
}

#[cold]
#[inline(never)]
fn decode_f32_slow<'de>(cur: *const u8, r: &mut Reader<'de>) -> FastResult<(f32, *const u8)> {
    r.cur = cur;
    let v = r.read_f32_any()?;
    Ok((v, r.cur))
}

impl JsonbEncode for f64 {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 9;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(9)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_f64_unchecked(dst, *self) }
    }
}

impl<'de> JsonbDecode<'de> for f64 {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if (end as usize - cur as usize) >= 9 && unsafe { *cur } == BC_DOUBLE {
            let bits = u64::from_be(unsafe { (cur.add(1) as *const u64).read_unaligned() });
            *p = unsafe { cur.add(9) };
            return Ok(f64::from_bits(bits));
        }
        let (v, next) = decode_f64_slow(cur, r)?;
        *p = next;
        Ok(v)
    }
}

#[cold]
#[inline(never)]
fn decode_f64_slow<'de>(cur: *const u8, r: &mut Reader<'de>) -> FastResult<(f64, *const u8)> {
    r.cur = cur;
    let v = r.read_f64_any()?;
    Ok((v, r.cur))
}

impl JsonbEncode for char {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 6;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(6)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_char_unchecked(dst, *self) }
    }
}

impl<'de> JsonbDecode<'de> for char {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        let avail = end as usize - cur as usize;
        if avail >= 3 && unsafe { *cur } == BC_CHAR {
            let b1 = unsafe { *cur.add(1) };
            if b1.wrapping_sub(0x38) <= 7 {
                let b2 = unsafe { *cur.add(2) };
                *p = unsafe { cur.add(3) };
                let cp = (((b1 - 0x38) as u32) << 8) | (b2 as u32);
                return Ok(unsafe { char::from_u32_unchecked(cp) });
            }
            if avail >= 4 && b1.wrapping_sub(0x44) <= 3 {
                let lo = u16::from_be(unsafe { (cur.add(2) as *const u16).read_unaligned() });
                *p = unsafe { cur.add(4) };
                let cp = (((b1 - 0x44) as u32) << 16) | (lo as u32);
                return char::from_u32(cp).ok_or_else(TinyError::syntax);
            }
        }
        let (v, next) = decode_char_slow(cur, r)?;
        *p = next;
        Ok(v)
    }
}

#[cold]
#[inline(never)]
fn decode_char_slow<'de>(cur: *const u8, r: &mut Reader<'de>) -> FastResult<(char, *const u8)> {
    r.cur = cur;
    if r.peek()? == BC_TYPED_ANY {
        r.skip_typed_any()?;
    }
    if r.next_byte()? != BC_CHAR {
        return Err(TinyError::syntax());
    }
    let code = r.read_i32_any()?;
    let c = u32::try_from(code)
        .ok()
        .and_then(char::from_u32)
        .ok_or_else(TinyError::syntax)?;
    Ok((c, r.cur))
}

impl JsonbEncode for () {
    const IS_FIXED_SIZE: bool = true;
    const FIXED_MAX_SIZE: usize = 1;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        Ok(1)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_u8(dst, BC_NULL) }
    }
}

impl<'de> JsonbDecode<'de> for () {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, _r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if cur >= end {
            return Err(TinyError::eof());
        }
        if unsafe { *cur } == BC_NULL {
            *p = unsafe { cur.add(1) };
            Ok(())
        } else {
            Err(TinyError::expected_enum())
        }
    }
}

impl JsonbEncode for str {
    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        let len = self.len();
        if len <= 47 {
            return Ok(2 + len);
        }
        if len > (i32::MAX as usize) {
            return Err(TinyError::unsupported(format!(
                "String length {} exceeds i32::MAX",
                len
            )));
        }
        Ok(6 + len)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_str_unchecked(dst, self) }
    }
}

impl JsonbEncode for String {
    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        self.as_str().jsonb_checked_max_size()
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_str_unchecked(dst, self.as_str()) }
    }
}

impl<'de> JsonbDecode<'de> for &'de str {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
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
            if unsafe { is_ascii_with_slack(data, len, avail) } {
                *p = unsafe { data.add(len) };
                let slice = unsafe { std::slice::from_raw_parts(data, len) };
                return Ok(unsafe { std::str::from_utf8_unchecked(slice) });
            }
            return Err(TinyError::expected_string());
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
                    *p = unsafe { data.add(len) };
                    let slice = unsafe { std::slice::from_raw_parts(data, len) };
                    return from_utf8_fast(slice).ok_or_else(TinyError::syntax);
                }
            }
        }
        let (s, next) = decode_borrowed_str_slow(cur, r)?;
        *p = next;
        Ok(s)
    }
}

#[cold]
#[inline(never)]
fn decode_borrowed_str_slow<'de>(cur: *const u8, r: &mut Reader<'de>) -> FastResult<(&'de str, *const u8)> {
    r.cur = cur;
    if r.peek()? == BC_TYPED_ANY {
        r.skip_typed_any()?;
    }
    let cow = r.read_object_key()?;
    match cow {
        Cow::Borrowed(s) => Ok((s, r.cur)),
        Cow::Owned(_) => Err(TinyError::expected_string()),
    }
}

impl<'de> JsonbDecode<'de> for String {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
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
            if unsafe { is_ascii_with_slack(data, len, avail) } {
                *p = unsafe { data.add(len) };
                let slice = unsafe { std::slice::from_raw_parts(data, len) };
                return Ok(unsafe { std::str::from_utf8_unchecked(slice) }.to_owned());
            }
            *p = unsafe { data.add(len) };
            let slice = unsafe { std::slice::from_raw_parts(data, len) };
            return Ok(Reader::latin1_to_string(slice));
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
                    *p = unsafe { data.add(len) };
                    let slice = unsafe { std::slice::from_raw_parts(data, len) };
                    let s = from_utf8_fast(slice).ok_or_else(TinyError::syntax)?;
                    return Ok(s.to_owned());
                }
            }
        }
        let (s, next) = decode_string_slow(cur, r)?;
        *p = next;
        Ok(s)
    }
}

#[cold]
#[inline(never)]
fn decode_string_slow<'de>(cur: *const u8, r: &mut Reader<'de>) -> FastResult<(String, *const u8)> {
    r.cur = cur;
    let s = r.read_string_any()?;
    Ok((s, r.cur))
}

impl<'a> JsonbEncode for Cow<'a, str> {
    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        self.as_ref().jsonb_checked_max_size()
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { write_str_unchecked(dst, self.as_ref()) }
    }
}

impl<'de> JsonbDecode<'de> for Cow<'de, str> {
    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if cur < end {
            let b = unsafe { *cur };
            let fix_len = b.wrapping_sub(BC_STR_ASCII_FIX_MIN);
            if fix_len <= 47 {
                let len = fix_len as usize;
                let data = unsafe { cur.add(1) };
                let avail = end as usize - data as usize;
                if len > avail {
                    return Err(TinyError::eof());
                }
                *p = unsafe { data.add(len) };
                let slice = unsafe { std::slice::from_raw_parts(data, len) };
                if unsafe { is_ascii_with_slack(data, len, avail) } {
                    return Ok(Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(slice) }));
                }
                return Ok(Cow::Owned(Reader::latin1_to_string(slice)));
            }
        }
        r.cur = *p;
        if r.peek()? == BC_TYPED_ANY {
            r.skip_typed_any()?;
        }
        let b = r.peek()?;
        let res = if Reader::is_string_marker(b) || b == BC_SYMBOL {
            r.read_object_key()
        } else {
            r.read_string_any().map(Cow::Owned)
        };
        *p = r.cur;
        res
    }
}

impl<T: JsonbEncode> JsonbEncode for Option<T> {
    const IS_FIXED_SIZE: bool = T::IS_FIXED_SIZE;
    const FIXED_MAX_SIZE: usize = if T::FIXED_MAX_SIZE > 1 { T::FIXED_MAX_SIZE } else { 1 };

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        match self {
            Some(v) => v.jsonb_checked_max_size(),
            None => Ok(1),
        }
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        match self {
            Some(v) => unsafe { v.jsonb_encode_unchecked(dst) },
            None => unsafe { write_u8(dst, BC_NULL) },
        }
    }
}

impl<'de, T: JsonbDecode<'de>> JsonbDecode<'de> for Option<T> {
    const MAY_RECURSE: bool = T::MAY_RECURSE;

    #[inline(always)]
    fn jsonb_missing_default() -> Option<Self> {
        Some(None)
    }

    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if cur >= end {
            return Err(TinyError::eof());
        }
        if unsafe { *cur } == BC_NULL {
            *p = unsafe { cur.add(1) };
            return Ok(None);
        }
        T::jsonb_decode_cursor(p, end, r).map(Some)
    }
}

impl<T: JsonbEncode + ?Sized> JsonbEncode for &T {
    const IS_FIXED_SIZE: bool = T::IS_FIXED_SIZE;
    const FIXED_MAX_SIZE: usize = T::FIXED_MAX_SIZE;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        (**self).jsonb_checked_max_size()
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { (**self).jsonb_encode_unchecked(dst) }
    }
}

impl<T: JsonbEncode + ?Sized> JsonbEncode for Box<T> {
    // Indirection can be recursive (e.g. `struct Node { next: Option<Box<Node>> }`),
    // so do not reference `T::IS_FIXED_SIZE` / `T::FIXED_MAX_SIZE` in const evaluation.
    const IS_FIXED_SIZE: bool = false;
    const FIXED_MAX_SIZE: usize = 0;

    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        (**self).jsonb_checked_max_size()
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { (**self).jsonb_encode_unchecked(dst) }
    }
}

impl<'de, T: JsonbDecode<'de>> JsonbDecode<'de> for Box<T> {
    const MAY_RECURSE: bool = true;

    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        T::jsonb_decode_cursor(p, end, r).map(Box::new)
    }
}

impl<T: JsonbEncode> JsonbEncode for [T] {
    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        let len = self.len();
        if len > (i32::MAX as usize) {
            return Err(TinyError::unsupported(format!(
                "Sequence length {} exceeds i32::MAX",
                len
            )));
        }
        let header = if len <= 15 { 1 } else { 6 };
        if T::IS_FIXED_SIZE {
            return len
                .checked_mul(T::FIXED_MAX_SIZE)
                .and_then(|n| n.checked_add(header))
                .ok_or_else(|| TinyError::unsupported("Sequence encoded size overflow".to_string()));
        }
        let mut total = header;
        for item in self {
            total = total
                .checked_add(item.jsonb_checked_max_size()?)
                .ok_or_else(|| {
                    TinyError::unsupported("Sequence encoded size overflow".to_string())
                })?;
        }
        Ok(total)
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        let mut p = unsafe { write_array_header_unchecked(dst, self.len()) };
        for item in self {
            p = unsafe { item.jsonb_encode_unchecked(p) };
        }
        p
    }
}

impl<T: JsonbEncode> JsonbEncode for Vec<T> {
    #[inline(always)]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        self.as_slice().jsonb_checked_max_size()
    }

    #[inline(always)]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        unsafe { self.as_slice().jsonb_encode_unchecked(dst) }
    }
}

/// Panic- and error-safe guard for initializing a pre-allocated `Vec<T>` via raw pointer
/// writes without per-element `Vec::push` capacity checks.
struct VecWriteGuard<T> {
    vec: Vec<T>,
    written: usize,
}

impl<T> Drop for VecWriteGuard<T> {
    #[inline(always)]
    fn drop(&mut self) {
        unsafe { self.vec.set_len(self.written) };
    }
}

impl<'de, T: JsonbDecode<'de>> JsonbDecode<'de> for Vec<T> {
    const MAY_RECURSE: bool = true;

    #[inline(always)]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        let cur = *p;
        if cur >= end {
            return Err(TinyError::eof());
        }
        let b = unsafe { *cur };
        let len = {
            let fix = b.wrapping_sub(BC_ARRAY_FIX_0);
            if fix <= 15 {
                *p = unsafe { cur.add(1) };
                fix as usize
            } else if b == BC_ARRAY {
                r.cur = unsafe { cur.add(1) };
                let l = r.read_len()?;
                *p = r.cur;
                l
            } else {
                r.cur = cur;
                if b == BC_TYPED_ANY {
                    r.skip_typed_any()?;
                }
                let b2 = r.next_byte()?;
                let fix2 = b2.wrapping_sub(BC_ARRAY_FIX_0);
                let l = if fix2 <= 15 {
                    fix2 as usize
                } else if b2 == BC_ARRAY {
                    r.read_len()?
                } else {
                    return Err(TinyError::syntax());
                };
                *p = r.cur;
                l
            }
        };

        r.enter_recursion()?;
        let res = if len <= MAX_PREALLOC_SEQ {
            let mut guard = VecWriteGuard {
                vec: Vec::with_capacity(len),
                written: 0,
            };
            let base: *mut T = guard.vec.as_mut_ptr();
            let mut cur_p = *p;
            let mut i = 0usize;
            while i < len {
                match T::jsonb_decode_cursor(&mut cur_p, end, r) {
                    Ok(val) => {
                        unsafe { base.add(i).write(val) };
                        i += 1;
                        guard.written = i;
                    }
                    Err(e) => {
                        *p = cur_p;
                        r.exit_recursion();
                        return Err(e);
                    }
                }
            }
            *p = cur_p;
            let mut g = std::mem::ManuallyDrop::new(guard);
            unsafe { g.vec.set_len(len) };
            Ok(unsafe { std::ptr::read(&g.vec) })
        } else {
            let mut out = Vec::with_capacity(MAX_PREALLOC_SEQ);
            let mut cur_p = *p;
            for _ in 0..len {
                match T::jsonb_decode_cursor(&mut cur_p, end, r) {
                    Ok(val) => out.push(val),
                    Err(e) => {
                        *p = cur_p;
                        r.exit_recursion();
                        return Err(e);
                    }
                }
            }
            *p = cur_p;
            Ok(out)
        };
        r.exit_recursion();
        res
    }
}

impl<V: JsonbEncode, S: BuildHasher> JsonbEncode for HashMap<String, V, S> {
    #[inline]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        let mut total = 2usize; // BC_OBJECT + BC_OBJECT_END
        for (k, v) in self {
            let ksz = k.jsonb_checked_max_size()?;
            let vsz = v.jsonb_checked_max_size()?;
            total = total
                .checked_add(ksz)
                .and_then(|n| n.checked_add(vsz))
                .ok_or_else(|| TinyError::unsupported("Map encoded size overflow".to_string()))?;
        }
        Ok(total)
    }

    #[inline]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        let mut p = unsafe { write_u8(dst, BC_OBJECT) };
        for (k, v) in self {
            p = unsafe { k.jsonb_encode_unchecked(p) };
            p = unsafe { v.jsonb_encode_unchecked(p) };
        }
        unsafe { write_u8(p, BC_OBJECT_END) }
    }
}

impl<'de, V: JsonbDecode<'de>, S: BuildHasher + Default> JsonbDecode<'de>
    for HashMap<String, V, S>
{
    const MAY_RECURSE: bool = true;

    #[inline]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        r.cur = *p;
        r.expect_object_start()?;
        r.enter_recursion()?;
        let mut map = HashMap::with_hasher(S::default());
        let mut cur_p = r.cur;
        let res = loop {
            if cur_p >= end {
                break Err(TinyError::eof());
            }
            if unsafe { *cur_p } == BC_OBJECT_END {
                cur_p = unsafe { cur_p.add(1) };
                break Ok(map);
            }
            let k = match String::jsonb_decode_cursor(&mut cur_p, end, r) {
                Ok(k) => k,
                Err(e) => break Err(e),
            };
            let v = match V::jsonb_decode_cursor(&mut cur_p, end, r) {
                Ok(v) => v,
                Err(e) => break Err(e),
            };
            map.insert(k, v);
        };
        r.exit_recursion();
        *p = cur_p;
        r.cur = cur_p;
        res
    }
}

impl<V: JsonbEncode> JsonbEncode for BTreeMap<String, V> {
    #[inline]
    fn jsonb_checked_max_size(&self) -> FastResult<usize> {
        let mut total = 2usize;
        for (k, v) in self {
            let ksz = k.jsonb_checked_max_size()?;
            let vsz = v.jsonb_checked_max_size()?;
            total = total
                .checked_add(ksz)
                .and_then(|n| n.checked_add(vsz))
                .ok_or_else(|| TinyError::unsupported("Map encoded size overflow".to_string()))?;
        }
        Ok(total)
    }

    #[inline]
    unsafe fn jsonb_encode_unchecked(&self, dst: *mut u8) -> *mut u8 {
        let mut p = unsafe { write_u8(dst, BC_OBJECT) };
        for (k, v) in self {
            p = unsafe { k.jsonb_encode_unchecked(p) };
            p = unsafe { v.jsonb_encode_unchecked(p) };
        }
        unsafe { write_u8(p, BC_OBJECT_END) }
    }
}

impl<'de, V: JsonbDecode<'de>> JsonbDecode<'de> for BTreeMap<String, V> {
    const MAY_RECURSE: bool = true;

    #[inline]
    fn jsonb_decode_cursor(p: &mut *const u8, end: *const u8, r: &mut Reader<'de>) -> FastResult<Self> {
        r.cur = *p;
        r.expect_object_start()?;
        r.enter_recursion()?;
        let mut map = BTreeMap::new();
        let mut cur_p = r.cur;
        let res = loop {
            if cur_p >= end {
                break Err(TinyError::eof());
            }
            if unsafe { *cur_p } == BC_OBJECT_END {
                cur_p = unsafe { cur_p.add(1) };
                break Ok(map);
            }
            let k = match String::jsonb_decode_cursor(&mut cur_p, end, r) {
                Ok(k) => k,
                Err(e) => break Err(e),
            };
            let v = match V::jsonb_decode_cursor(&mut cur_p, end, r) {
                Ok(v) => v,
                Err(e) => break Err(e),
            };
            map.insert(k, v);
        };
        r.exit_recursion();
        *p = cur_p;
        r.cur = cur_p;
        res
    }
}
