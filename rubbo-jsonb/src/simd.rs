//! High-throughput SWAR and SIMD helpers for ASCII checking, UTF-8 validation,
//! and fused short-string encoding/copying.

use crate::constants::{BC_STR_ASCII_FIX_MIN, BC_STR_UTF8};

const HIGH_BIT_U64: u64 = 0x8080_8080_8080_8080;
const HIGH_BIT_U32: u32 = 0x8080_8080;
const HIGH_BIT_U16: u16 = 0x8080;

/// Fast inline ASCII check optimized for struct identifiers (`len <= 8` in 5 instructions,
/// `9..=16` in 4 instructions, `> 16` out-of-line so callers stay small and inlineable).
///
/// # Safety
/// `ptr` must be valid for reads of `avail` bytes, and `len <= avail`.
#[inline(always)]
pub unsafe fn is_ascii_with_slack(ptr: *const u8, len: usize, avail: usize) -> bool {
    if len <= 8 {
        if len == 0 {
            return true;
        }
        if avail >= 8 {
            let word = unsafe { (ptr as *const u64).read_unaligned() };
            #[cfg(target_endian = "little")]
            let mask = HIGH_BIT_U64 >> ((8 - len) << 3);
            #[cfg(target_endian = "big")]
            let mask = HIGH_BIT_U64 << ((8 - len) << 3);
            return (word & mask) == 0;
        }
        return unsafe { is_ascii_1_to_7_cold(ptr, len) };
    }
    if len <= 16 {
        let a = unsafe { (ptr as *const u64).read_unaligned() };
        let b = unsafe { (ptr.add(len - 8) as *const u64).read_unaligned() };
        return ((a | b) & HIGH_BIT_U64) == 0;
    }
    unsafe { is_ascii_gt16(ptr, len) }
}

/// Checks whether `bytes` is pure ASCII without requiring readable slack past `bytes.len()`.
#[inline(always)]
pub fn is_ascii_slice(bytes: &[u8]) -> bool {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    if len <= 8 {
        if len == 0 {
            return true;
        }
        if len == 8 {
            let w = unsafe { (ptr as *const u64).read_unaligned() };
            return (w & HIGH_BIT_U64) == 0;
        }
        return unsafe { is_ascii_1_to_7_inline(ptr, len) };
    }
    if len <= 16 {
        let a = unsafe { (ptr as *const u64).read_unaligned() };
        let b = unsafe { (ptr.add(len - 8) as *const u64).read_unaligned() };
        return ((a | b) & HIGH_BIT_U64) == 0;
    }
    unsafe { is_ascii_gt16(ptr, len) }
}

/// # Safety
/// `ptr` must be valid for reads of `len` bytes, with `1 <= len <= 7`.
#[inline(always)]
unsafe fn is_ascii_1_to_7_inline(ptr: *const u8, len: usize) -> bool {
    unsafe {
        if len >= 4 {
            let a = (ptr as *const u32).read_unaligned();
            let b = (ptr.add(len - 4) as *const u32).read_unaligned();
            ((a | b) & HIGH_BIT_U32) == 0
        } else if len >= 2 {
            let a = (ptr as *const u16).read_unaligned();
            let b = (ptr.add(len - 2) as *const u16).read_unaligned();
            ((a | b) & HIGH_BIT_U16) == 0
        } else {
            *ptr < 0x80
        }
    }
}

#[cold]
#[inline(never)]
unsafe fn is_ascii_1_to_7_cold(ptr: *const u8, len: usize) -> bool {
    unsafe { is_ascii_1_to_7_inline(ptr, len) }
}

/// Out-of-line SWAR/SIMD ASCII scan for strings > 16 bytes (keeps hot callers compact).
///
/// # Safety
/// `ptr` must be valid for reads of `len` bytes, with `len > 16`.
#[inline(never)]
unsafe fn is_ascii_gt16(mut ptr: *const u8, len: usize) -> bool {
    unsafe {
        if len <= 32 {
            let a0 = (ptr as *const u64).read_unaligned();
            let a1 = (ptr.add(8) as *const u64).read_unaligned();
            let tail = ptr.add(len - 16);
            let b0 = (tail as *const u64).read_unaligned();
            let b1 = (tail.add(8) as *const u64).read_unaligned();
            return (((a0 | a1) | (b0 | b1)) & HIGH_BIT_U64) == 0;
        }
        if len <= 48 {
            let a0 = (ptr as *const u64).read_unaligned();
            let a1 = (ptr.add(8) as *const u64).read_unaligned();
            let a2 = (ptr.add(16) as *const u64).read_unaligned();
            let a3 = (ptr.add(24) as *const u64).read_unaligned();
            let tail = ptr.add(len - 16);
            let b0 = (tail as *const u64).read_unaligned();
            let b1 = (tail.add(8) as *const u64).read_unaligned();
            return ((((a0 | a1) | (a2 | a3)) | (b0 | b1)) & HIGH_BIT_U64) == 0;
        }
    }

    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let end = ptr.add(len);
        let mut acc0 = vdupq_n_u8(0);
        let mut acc1 = vdupq_n_u8(0);
        while (end as usize - ptr as usize) >= 32 {
            let v0 = vld1q_u8(ptr);
            let v1 = vld1q_u8(ptr.add(16));
            acc0 = vorrq_u8(acc0, v0);
            acc1 = vorrq_u8(acc1, v1);
            ptr = ptr.add(32);
        }
        let rem = end as usize - ptr as usize;
        if rem >= 16 {
            acc0 = vorrq_u8(acc0, vld1q_u8(ptr));
        }
        acc1 = vorrq_u8(acc1, vld1q_u8(end.sub(16)));
        let combined = vorrq_u8(acc0, acc1);
        vmaxvq_u8(combined) < 0x80
    }

    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::*;
        let end = ptr.add(len);
        let mut acc = _mm_setzero_si128();
        while (end as usize - ptr as usize) >= 32 {
            let v0 = _mm_loadu_si128(ptr as *const __m128i);
            let v1 = _mm_loadu_si128(ptr.add(16) as *const __m128i);
            acc = _mm_or_si128(acc, _mm_or_si128(v0, v1));
            ptr = ptr.add(32);
        }
        let rem = end as usize - ptr as usize;
        if rem >= 16 {
            acc = _mm_or_si128(acc, _mm_loadu_si128(ptr as *const __m128i));
        }
        acc = _mm_or_si128(acc, _mm_loadu_si128(end.sub(16) as *const __m128i));
        _mm_movemask_epi8(acc) == 0
    }

    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    unsafe {
        let end = ptr.add(len);
        let mut acc = 0u64;
        while (end as usize - ptr as usize) >= 32 {
            let a0 = (ptr as *const u64).read_unaligned();
            let a1 = (ptr.add(8) as *const u64).read_unaligned();
            let a2 = (ptr.add(16) as *const u64).read_unaligned();
            let a3 = (ptr.add(24) as *const u64).read_unaligned();
            acc |= (a0 | a1) | (a2 | a3);
            ptr = ptr.add(32);
        }
        while (end as usize - ptr as usize) >= 8 {
            acc |= (ptr as *const u64).read_unaligned();
            ptr = ptr.add(8);
        }
        acc |= (end.sub(8) as *const u64).read_unaligned();
        (acc & HIGH_BIT_U64) == 0
    }
}

/// Fused ASCII check + JSONB short-string encoding for `len <= 47`.
/// Hot inline path covers `len <= 15` (4..=15 in 2 overlapping loads/stores);
/// `16..=47` is outlined so `serialize_str` stays small enough to inline into structs.
///
/// # Safety
/// - `src` must be valid for reads of `len` bytes (`len <= 47`).
/// - `dst` must be valid for writes of at least `2 + len` bytes.
#[inline(always)]
pub unsafe fn write_short_str_fused(dst: *mut u8, src: *const u8, len: usize) -> usize {
    debug_assert!(len <= 47);
    unsafe {
        if len <= 15 {
            if len >= 8 {
                let a = (src as *const u64).read_unaligned();
                let b = (src.add(len - 8) as *const u64).read_unaligned();
                let is_ascii = ((a | b) & HIGH_BIT_U64) == 0;
                let off = if is_ascii {
                    *dst = BC_STR_ASCII_FIX_MIN + len as u8;
                    1
                } else {
                    *dst = BC_STR_UTF8;
                    *dst.add(1) = len as u8;
                    2
                };
                (dst.add(off) as *mut u64).write_unaligned(a);
                (dst.add(off + len - 8) as *mut u64).write_unaligned(b);
                return off + len;
            }
            if len >= 4 {
                let a = (src as *const u32).read_unaligned();
                let b = (src.add(len - 4) as *const u32).read_unaligned();
                let is_ascii = ((a | b) & HIGH_BIT_U32) == 0;
                let off = if is_ascii {
                    *dst = BC_STR_ASCII_FIX_MIN + len as u8;
                    1
                } else {
                    *dst = BC_STR_UTF8;
                    *dst.add(1) = len as u8;
                    2
                };
                (dst.add(off) as *mut u32).write_unaligned(a);
                (dst.add(off + len - 4) as *mut u32).write_unaligned(b);
                return off + len;
            }
            return write_short_str_0_to_3(dst, src, len);
        }
        write_short_str_16_to_47(dst, src, len)
    }
}

#[inline(never)]
unsafe fn write_short_str_0_to_3(dst: *mut u8, src: *const u8, len: usize) -> usize {
    unsafe {
        if len >= 2 {
            let a = (src as *const u16).read_unaligned();
            let b = (src.add(len - 2) as *const u16).read_unaligned();
            let off = if ((a | b) & HIGH_BIT_U16) == 0 {
                *dst = BC_STR_ASCII_FIX_MIN + len as u8;
                1
            } else {
                *dst = BC_STR_UTF8;
                *dst.add(1) = len as u8;
                2
            };
            (dst.add(off) as *mut u16).write_unaligned(a);
            (dst.add(off + len - 2) as *mut u16).write_unaligned(b);
            return off + len;
        }
        if len == 1 {
            let b0 = *src;
            if b0 < 0x80 {
                *dst = BC_STR_ASCII_FIX_MIN + 1;
                *dst.add(1) = b0;
                return 2;
            }
            *dst = BC_STR_UTF8;
            *dst.add(1) = 1;
            *dst.add(2) = b0;
            return 3;
        }
        *dst = BC_STR_ASCII_FIX_MIN;
        1
    }
}

#[inline(never)]
unsafe fn write_short_str_16_to_47(dst: *mut u8, src: *const u8, len: usize) -> usize {
    unsafe {
        if len <= 31 {
            let a0 = (src as *const u64).read_unaligned();
            let a1 = (src.add(8) as *const u64).read_unaligned();
            let tail = src.add(len - 16);
            let b0 = (tail as *const u64).read_unaligned();
            let b1 = (tail.add(8) as *const u64).read_unaligned();
            let off = if (((a0 | a1) | (b0 | b1)) & HIGH_BIT_U64) == 0 {
                *dst = BC_STR_ASCII_FIX_MIN + len as u8;
                1
            } else {
                *dst = BC_STR_UTF8;
                *dst.add(1) = len as u8;
                2
            };
            let d = dst.add(off);
            (d as *mut u64).write_unaligned(a0);
            (d.add(8) as *mut u64).write_unaligned(a1);
            let dt = d.add(len - 16);
            (dt as *mut u64).write_unaligned(b0);
            (dt.add(8) as *mut u64).write_unaligned(b1);
            return off + len;
        }
        let a0 = (src as *const u64).read_unaligned();
        let a1 = (src.add(8) as *const u64).read_unaligned();
        let a2 = (src.add(16) as *const u64).read_unaligned();
        let a3 = (src.add(24) as *const u64).read_unaligned();
        let tail = src.add(len - 16);
        let b0 = (tail as *const u64).read_unaligned();
        let b1 = (tail.add(8) as *const u64).read_unaligned();
        let off = if ((((a0 | a1) | (a2 | a3)) | (b0 | b1)) & HIGH_BIT_U64) == 0 {
            *dst = BC_STR_ASCII_FIX_MIN + len as u8;
            1
        } else {
            *dst = BC_STR_UTF8;
            *dst.add(1) = len as u8;
            2
        };
        let d = dst.add(off);
        (d as *mut u64).write_unaligned(a0);
        (d.add(8) as *mut u64).write_unaligned(a1);
        (d.add(16) as *mut u64).write_unaligned(a2);
        (d.add(24) as *mut u64).write_unaligned(a3);
        let dt = d.add(len - 16);
        (dt as *mut u64).write_unaligned(b0);
        (dt.add(8) as *mut u64).write_unaligned(b1);
        off + len
    }
}

/// Fast UTF-8 validation optimized for short CJK + ASCII mixed strings commonly carried
/// in `BC_STR_UTF8`, falling back to `std::str::from_utf8` for other multi-byte sequences.
#[inline(always)]
pub fn from_utf8_fast(bytes: &[u8]) -> Option<&str> {
    let mut ptr = bytes.as_ptr();
    let end = unsafe { ptr.add(bytes.len()) };

    // `BC_STR_UTF8` payloads are non-ASCII by definition (frequently 3-byte CJK U+1000..=U+CFFF).
    // Validate 2 CJK chars (6 bytes) per step using a single unaligned u64 load when >= 8 bytes remain.
    #[cfg(target_endian = "little")]
    while (end as usize - ptr as usize) >= 8 {
        let w = unsafe { (ptr as *const u64).read_unaligned() };
        let b0 = w as u8;
        let b3 = (w >> 24) as u8;
        if (b0.wrapping_sub(0xE1) <= 0x0B)
            && (b3.wrapping_sub(0xE1) <= 0x0B)
            && ((w & 0x0000_C0C0_00C0_C000) == 0x0000_8080_0080_8000)
        {
            ptr = unsafe { ptr.add(6) };
            continue;
        }
        break;
    }

    while ptr < end {
        let b0 = unsafe { *ptr };
        if b0 < 0x80 {
            ptr = unsafe { ptr.add(1) };
        } else if b0.wrapping_sub(0xE1) <= 0x0B {
            if (end as usize - ptr as usize) < 3 {
                return None;
            }
            let cont = unsafe { (ptr.add(1) as *const u16).read_unaligned() };
            if (cont & 0xC0C0) != 0x8080 {
                return None;
            }
            ptr = unsafe { ptr.add(3) };
        } else {
            return validate_utf8_tail_cold(bytes, ptr as usize - bytes.as_ptr() as usize);
        }
    }
    Some(unsafe { std::str::from_utf8_unchecked(bytes) })
}

#[cold]
#[inline(never)]
fn validate_utf8_tail_cold(bytes: &[u8], offset: usize) -> Option<&str> {
    if std::str::from_utf8(&bytes[offset..]).is_ok() {
        Some(unsafe { std::str::from_utf8_unchecked(bytes) })
    } else {
        None
    }
}
