use std::mem::MaybeUninit;
use serde::{ser, Serialize, Serializer as _};
use crate::constants::*;
use crate::error::{Error, FastResult, Result, TinyError};
use crate::simd::{is_ascii_slice, write_short_str_fused};

const STACK_BUF_SIZE: usize = 2048;

// ============================================================================
// Raw-pointer write targets (zero-cost monomorphized)
// ============================================================================

trait WriteTarget {
    /// Grows backing storage so at least `needed` bytes are writable past `cur`.
    /// Returns updated `(ptr, end)`.
    ///
    /// # Safety
    /// `cur` must be the current write cursor previously returned by this target.
    unsafe fn grow(&mut self, cur: *mut u8, needed: usize) -> (*mut u8, *mut u8);

    /// Synchronizes written length back to the backing container (if applicable).
    ///
    /// # Safety
    /// `cur` must be the current write cursor previously returned by this target.
    unsafe fn sync(&mut self, cur: *mut u8);
}

struct VecTarget<'a> {
    vec: &'a mut Vec<u8>,
}

impl<'a> WriteTarget for VecTarget<'a> {
    #[cold]
    #[inline(never)]
    unsafe fn grow(&mut self, cur: *mut u8, needed: usize) -> (*mut u8, *mut u8) {
        unsafe {
            let base = self.vec.as_mut_ptr();
            let written = cur as usize - base as usize;
            self.vec.set_len(written);
            self.vec.reserve(needed.max(64));
            let new_base = self.vec.as_mut_ptr();
            let cap = self.vec.capacity();
            (new_base.add(written), new_base.add(cap))
        }
    }

    #[inline(always)]
    unsafe fn sync(&mut self, cur: *mut u8) {
        unsafe {
            let base = self.vec.as_mut_ptr();
            let written = cur as usize - base as usize;
            self.vec.set_len(written);
        }
    }
}

struct StackTarget {
    base: *mut u8,
    heap: Vec<u8>,
}

impl StackTarget {
    #[inline(always)]
    unsafe fn into_vec(mut self, cur: *mut u8) -> Vec<u8> {
        unsafe {
            if self.heap.capacity() == 0 {
                let len = cur as usize - self.base as usize;
                let mut out = Vec::with_capacity(len);
                std::ptr::copy_nonoverlapping(self.base, out.as_mut_ptr(), len);
                out.set_len(len);
                out
            } else {
                let len = cur as usize - self.heap.as_mut_ptr() as usize;
                self.heap.set_len(len);
                self.heap
            }
        }
    }
}

impl WriteTarget for StackTarget {
    #[cold]
    #[inline(never)]
    unsafe fn grow(&mut self, cur: *mut u8, needed: usize) -> (*mut u8, *mut u8) {
        unsafe {
            if self.heap.capacity() == 0 {
                let written = cur as usize - self.base as usize;
                let min_cap = written.saturating_add(needed.max(256));
                let new_cap = min_cap.max(8192).next_power_of_two();
                let mut heap = Vec::with_capacity(new_cap);
                std::ptr::copy_nonoverlapping(self.base, heap.as_mut_ptr(), written);
                heap.set_len(written);
                let new_base = heap.as_mut_ptr();
                let cap = heap.capacity();
                self.heap = heap;
                (new_base.add(written), new_base.add(cap))
            } else {
                let base = self.heap.as_mut_ptr();
                let written = cur as usize - base as usize;
                self.heap.set_len(written);
                self.heap.reserve(needed.max(256));
                let new_base = self.heap.as_mut_ptr();
                let cap = self.heap.capacity();
                (new_base.add(written), new_base.add(cap))
            }
        }
    }

    #[inline(always)]
    unsafe fn sync(&mut self, _cur: *mut u8) {}
}

// ============================================================================
// Shared primitive encoding helpers operating on `(ptr, end)` cursor
// ============================================================================

#[inline(always)]
unsafe fn encode_i32_unchecked(p: *mut u8, v: i32) -> *mut u8 {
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
            *p = BC_INT32;
            (p.add(1) as *mut u32).write_unaligned((v as u32).to_be());
            p.add(5)
        }
    }
}

#[inline(always)]
unsafe fn encode_i64_unchecked(p: *mut u8, v: i64) -> *mut u8 {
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
            *p = BC_INT64_INT;
            (p.add(1) as *mut u32).write_unaligned((v as i32 as u32).to_be());
            p.add(5)
        } else {
            *p = BC_INT64;
            (p.add(1) as *mut u64).write_unaligned((v as u64).to_be());
            p.add(9)
        }
    }
}

#[inline(always)]
unsafe fn encode_char_unchecked(p: *mut u8, v: char) -> *mut u8 {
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

#[inline(always)]
unsafe fn encode_tag_u32_be_unchecked(p: *mut u8, tag: u8, val: u32) -> *mut u8 {
    unsafe {
        #[cfg(target_endian = "little")]
        {
            let word = (tag as u64) | ((val.to_be() as u64) << 8);
            (p as *mut u64).write_unaligned(word);
        }
        #[cfg(target_endian = "big")]
        {
            *p = tag;
            (p.add(1) as *mut u32).write_unaligned(val);
        }
        p.add(5)
    }
}

#[inline(always)]
unsafe fn encode_tag_u64_be_unchecked(p: *mut u8, tag: u8, val: u64) -> *mut u8 {
    unsafe {
        *p = tag;
        (p.add(1) as *mut u64).write_unaligned(val.to_be());
        p.add(9)
    }
}

// ============================================================================
// Core FastSerializer + Register-Promoted StructGuard
// ============================================================================

struct FastSerializer<W: WriteTarget> {
    ptr: *mut u8,
    end: *mut u8,
    target: W,
}

impl<W: WriteTarget> Drop for FastSerializer<W> {
    #[inline(always)]
    fn drop(&mut self) {
        unsafe {
            self.target.sync(self.ptr);
        }
    }
}

impl<'a> FastSerializer<VecTarget<'a>> {
    #[inline(always)]
    fn for_vec(vec: &'a mut Vec<u8>) -> Self {
        let len = vec.len();
        let cap = vec.capacity();
        let base = vec.as_mut_ptr();
        unsafe {
            FastSerializer {
                ptr: base.add(len),
                end: base.add(cap),
                target: VecTarget { vec },
            }
        }
    }
}

impl FastSerializer<StackTarget> {
    #[inline(always)]
    unsafe fn for_stack(base: *mut u8, cap: usize) -> Self {
        unsafe {
            FastSerializer {
                ptr: base,
                end: base.add(cap),
                target: StackTarget {
                    base,
                    heap: Vec::new(),
                },
            }
        }
    }

    #[inline(always)]
    fn finish_to_vec(self) -> Vec<u8> {
        let this = std::mem::ManuallyDrop::new(self);
        let ptr = this.ptr;
        let target = unsafe { std::ptr::read(&this.target) };
        unsafe { target.into_vec(ptr) }
    }
}

impl<W: WriteTarget> FastSerializer<W> {
    #[inline(always)]
    fn reserve_ptr(&mut self, needed: usize) -> *mut u8 {
        let p = self.ptr;
        if (self.end as usize - p as usize) < needed {
            return self.grow_cold(needed);
        }
        p
    }

    #[cold]
    #[inline(never)]
    fn grow_cold(&mut self, needed: usize) -> *mut u8 {
        let (ptr, end) = unsafe { self.target.grow(self.ptr, needed) };
        self.ptr = ptr;
        self.end = end;
        ptr
    }

    #[cold]
    #[inline(never)]
    fn grow_from_cold(&mut self, cur: *mut u8, needed: usize) -> (*mut u8, *mut u8) {
        let (ptr, end) = unsafe { self.target.grow(cur, needed) };
        self.ptr = ptr;
        self.end = end;
        (ptr, end)
    }

    #[inline(always)]
    fn write_u8(&mut self, b: u8) {
        let p = self.reserve_ptr(1);
        unsafe {
            *p = b;
            self.ptr = p.add(1);
        }
    }

    #[inline(always)]
    fn write_u16_ne(&mut self, v: u16) {
        let p = self.reserve_ptr(2);
        unsafe {
            (p as *mut u16).write_unaligned(v);
            self.ptr = p.add(2);
        }
    }

    #[inline(always)]
    fn write_u32_partial(&mut self, v: u32, advance: usize) {
        let p = self.reserve_ptr(4);
        unsafe {
            (p as *mut u32).write_unaligned(v);
            self.ptr = p.add(advance);
        }
    }

    #[inline(always)]
    fn write_u64_partial(&mut self, v: u64, advance: usize) {
        let p = self.reserve_ptr(8);
        unsafe {
            (p as *mut u64).write_unaligned(v);
            self.ptr = p.add(advance);
        }
    }

    #[inline(always)]
    fn write_i32_raw(&mut self, v: i32) {
        let p = self.reserve_ptr(5);
        self.ptr = unsafe { encode_i32_unchecked(p, v) };
    }

    #[inline(always)]
    fn write_i64_raw(&mut self, v: i64) {
        let p = self.reserve_ptr(9);
        self.ptr = unsafe { encode_i64_unchecked(p, v) };
    }

    #[inline(always)]
    fn write_const_key(&mut self, key: &'static str) -> FastResult<()> {
        let bytes = key.as_bytes();
        let len = bytes.len();
        if len <= 7 && is_ascii_slice(bytes) {
            if len <= 3 {
                let mut buf = [0u8; 4];
                buf[0] = BC_STR_ASCII_FIX_MIN + len as u8;
                let mut i = 0;
                while i < len {
                    buf[1 + i] = bytes[i];
                    i += 1;
                }
                self.write_u32_partial(u32::from_ne_bytes(buf), 1 + len);
            } else {
                let mut buf = [0u8; 8];
                buf[0] = BC_STR_ASCII_FIX_MIN + len as u8;
                let mut i = 0;
                while i < len {
                    buf[1 + i] = bytes[i];
                    i += 1;
                }
                self.write_u64_partial(u64::from_ne_bytes(buf), 1 + len);
            }
            return Ok(());
        }
        self.write_str_raw(key)
    }

    #[inline(always)]
    fn write_str_raw(&mut self, v: &str) -> FastResult<()> {
        let bytes = v.as_bytes();
        let len = bytes.len();
        if len <= 47 {
            let p = self.reserve_ptr(2 + len);
            let written = unsafe { write_short_str_fused(p, bytes.as_ptr(), len) };
            self.ptr = unsafe { p.add(written) };
            return Ok(());
        }
        self.write_long_str_cold(bytes)
    }

    #[cold]
    #[inline(never)]
    fn write_long_str_cold(&mut self, bytes: &[u8]) -> FastResult<()> {
        let len = bytes.len();
        let len_i32 = i32::try_from(len).map_err(|_| {
            TinyError::unsupported(format!("String length {} exceeds i32::MAX", len))
        })?;
        self.reserve_ptr(6 + len);
        let tag = if is_ascii_slice(bytes) {
            BC_STR_ASCII
        } else {
            BC_STR_UTF8
        };
        self.write_u8(tag);
        self.write_i32_raw(len_i32);
        let p = self.ptr;
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, len);
            self.ptr = p.add(len);
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn write_f64_int_cold(&mut self, v: f64, int_val: i32) {
        let bits = v.to_bits();
        if bits == 0 {
            self.write_u8(BC_DOUBLE_NUM_0);
        } else if bits == 1.0f64.to_bits() {
            self.write_u8(BC_DOUBLE_NUM_1);
        } else if int_val != 0 {
            self.write_u8(BC_DOUBLE_LONG);
            self.write_i64_raw(int_val as i64);
        } else {
            let p = self.reserve_ptr(9);
            self.ptr = unsafe { encode_tag_u64_be_unchecked(p, BC_DOUBLE, bits) };
        }
    }

    #[cold]
    #[inline(never)]
    fn write_f32_int_cold(&mut self, int_val: i32) {
        self.write_u8(BC_FLOAT_INT);
        self.write_i32_raw(int_val);
    }
}

// ============================================================================
// Register-Promoted StructGuard: keeps `(ptr, end)` in non-escaping local SSA
// registers throughout `T::serialize`, allowing LLVM to eliminate per-field
// capacity checks and all intermediate memory traffic to `FastSerializer`!
// ============================================================================

struct StructGuard<'a, W: WriteTarget> {
    ptr: *mut u8,
    end: *mut u8,
    parent: &'a mut FastSerializer<W>,
}

impl<'a, W: WriteTarget> Drop for StructGuard<'a, W> {
    #[inline(always)]
    fn drop(&mut self) {
        self.parent.ptr = self.ptr;
        self.parent.end = self.end;
    }
}

impl<'a, W: WriteTarget> StructGuard<'a, W> {
    #[inline(always)]
    fn reserve_ptr(&mut self, needed: usize) -> *mut u8 {
        let p = self.ptr;
        if (self.end as usize - p as usize) < needed {
            let (np, ne) = self.parent.grow_from_cold(p, needed.max(128));
            self.ptr = np;
            self.end = ne;
            return np;
        }
        p
    }

    #[inline(always)]
    fn write_const_key(&mut self, key: &'static str) -> FastResult<()> {
        let bytes = key.as_bytes();
        let len = bytes.len();
        if len <= 7 && is_ascii_slice(bytes) {
            if len <= 3 {
                let mut buf = [0u8; 4];
                buf[0] = BC_STR_ASCII_FIX_MIN + len as u8;
                let mut i = 0;
                while i < len {
                    buf[1 + i] = bytes[i];
                    i += 1;
                }
                let p = self.reserve_ptr(4);
                unsafe {
                    (p as *mut u32).write_unaligned(u32::from_ne_bytes(buf));
                    self.ptr = p.add(1 + len);
                }
            } else {
                let mut buf = [0u8; 8];
                buf[0] = BC_STR_ASCII_FIX_MIN + len as u8;
                let mut i = 0;
                while i < len {
                    buf[1 + i] = bytes[i];
                    i += 1;
                }
                let p = self.reserve_ptr(8);
                unsafe {
                    (p as *mut u64).write_unaligned(u64::from_ne_bytes(buf));
                    self.ptr = p.add(1 + len);
                }
            }
            return Ok(());
        }
        self.write_str_raw(key)
    }

    #[inline(always)]
    fn write_str_raw(&mut self, v: &str) -> FastResult<()> {
        let bytes = v.as_bytes();
        let len = bytes.len();
        if len <= 47 {
            let p = self.reserve_ptr(2 + len + 96);
            let written = unsafe { write_short_str_fused(p, bytes.as_ptr(), len) };
            self.ptr = unsafe { p.add(written) };
            return Ok(());
        }
        self.parent.ptr = self.ptr;
        self.parent.end = self.end;
        let res = self.parent.write_long_str_cold(bytes);
        self.ptr = self.parent.ptr;
        self.end = self.parent.end;
        res
    }

    #[inline(always)]
    fn sync_to_parent(&mut self) {
        self.parent.ptr = self.ptr;
        self.parent.end = self.end;
    }
}

/// Bridges compound values nested inside a `StructGuard` back to `FastSerializer`
/// without creating recursive generic types, syncing `(ptr, end)` back on drop.
struct SyncBack<'b, W: WriteTarget> {
    outer_ptr: &'b mut *mut u8,
    outer_end: &'b mut *mut u8,
    parent: &'b mut FastSerializer<W>,
}

impl<'b, W: WriteTarget> Drop for SyncBack<'b, W> {
    #[inline(always)]
    fn drop(&mut self) {
        *self.outer_ptr = self.parent.ptr;
        *self.outer_end = self.parent.end;
    }
}

impl<'b, W: WriteTarget> ser::SerializeSeq for SyncBack<'b, W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_element<T>(&mut self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut *self.parent)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        Ok(())
    }
}

impl<'b, W: WriteTarget> ser::SerializeTuple for SyncBack<'b, W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_element<T>(&mut self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut *self.parent)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        Ok(())
    }
}

impl<'b, W: WriteTarget> ser::SerializeTupleStruct for SyncBack<'b, W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_field<T>(&mut self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut *self.parent)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        Ok(())
    }
}

impl<'b, W: WriteTarget> ser::SerializeTupleVariant for SyncBack<'b, W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_field<T>(&mut self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut *self.parent)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        self.parent.write_u8(BC_OBJECT_END);
        Ok(())
    }
}

impl<'b, W: WriteTarget> ser::SerializeMap for SyncBack<'b, W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_key<T>(&mut self, key: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        key.serialize(&mut *self.parent)
    }

    #[inline(always)]
    fn serialize_value<T>(&mut self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut *self.parent)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        self.parent.write_u8(BC_OBJECT_END);
        Ok(())
    }
}

impl<'b, W: WriteTarget> ser::SerializeStruct for SyncBack<'b, W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        self.parent.write_const_key(key)?;
        value.serialize(&mut *self.parent)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        self.parent.write_u8(BC_OBJECT_END);
        Ok(())
    }
}

impl<'b, W: WriteTarget> ser::SerializeStructVariant for SyncBack<'b, W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        self.parent.write_const_key(key)?;
        value.serialize(&mut *self.parent)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        self.parent.write_u16_ne(u16::from_ne_bytes([BC_OBJECT_END, BC_OBJECT_END]));
        Ok(())
    }
}

impl<'a, W: WriteTarget> ser::SerializeStruct for StructGuard<'a, W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        self.write_const_key(key)?;
        value.serialize(&mut *self)
    }

    #[inline(always)]
    fn end(mut self) -> FastResult<()> {
        let p = self.reserve_ptr(1);
        unsafe {
            *p = BC_OBJECT_END;
            self.ptr = p.add(1);
        }
        Ok(())
    }
}

impl<'b, 'a, W: WriteTarget> ser::Serializer for &'b mut StructGuard<'a, W> {
    type Ok = ();
    type Error = TinyError;

    type SerializeSeq = SyncBack<'b, W>;
    type SerializeTuple = SyncBack<'b, W>;
    type SerializeTupleStruct = SyncBack<'b, W>;
    type SerializeTupleVariant = SyncBack<'b, W>;
    type SerializeMap = SyncBack<'b, W>;
    type SerializeStruct = SyncBack<'b, W>;
    type SerializeStructVariant = SyncBack<'b, W>;

    #[inline(always)]
    fn serialize_bool(self, v: bool) -> FastResult<()> {
        let p = self.reserve_ptr(1);
        unsafe {
            *p = BC_FALSE + (v as u8);
            self.ptr = p.add(1);
        }
        Ok(())
    }

    #[inline(always)]
    fn serialize_i8(self, v: i8) -> FastResult<()> {
        let p = self.reserve_ptr(2);
        unsafe {
            (p as *mut u16).write_unaligned(u16::from_ne_bytes([BC_INT8, v as u8]));
            self.ptr = p.add(2);
        }
        Ok(())
    }

    #[inline(always)]
    fn serialize_i16(self, v: i16) -> FastResult<()> {
        let be = v.to_be_bytes();
        let p = self.reserve_ptr(4);
        unsafe {
            (p as *mut u32).write_unaligned(u32::from_ne_bytes([BC_INT16, be[0], be[1], 0]));
            self.ptr = p.add(3);
        }
        Ok(())
    }

    #[inline(always)]
    fn serialize_i32(self, v: i32) -> FastResult<()> {
        let p = self.reserve_ptr(5);
        self.ptr = unsafe { encode_i32_unchecked(p, v) };
        Ok(())
    }

    #[inline(always)]
    fn serialize_i64(self, v: i64) -> FastResult<()> {
        let p = self.reserve_ptr(9);
        self.ptr = unsafe { encode_i64_unchecked(p, v) };
        Ok(())
    }

    #[inline(always)]
    fn serialize_u8(self, v: u8) -> FastResult<()> {
        let p = self.reserve_ptr(5);
        self.ptr = unsafe { encode_i32_unchecked(p, v as i32) };
        Ok(())
    }

    #[inline(always)]
    fn serialize_u16(self, v: u16) -> FastResult<()> {
        let p = self.reserve_ptr(5);
        self.ptr = unsafe { encode_i32_unchecked(p, v as i32) };
        Ok(())
    }

    #[inline(always)]
    fn serialize_u32(self, v: u32) -> FastResult<()> {
        if v <= (i32::MAX as u32) {
            let p = self.reserve_ptr(5);
            self.ptr = unsafe { encode_i32_unchecked(p, v as i32) };
        } else {
            let p = self.reserve_ptr(9);
            self.ptr = unsafe { encode_i64_unchecked(p, v as i64) };
        }
        Ok(())
    }

    #[inline(always)]
    fn serialize_u64(self, v: u64) -> FastResult<()> {
        if v <= (i64::MAX as u64) {
            let p = self.reserve_ptr(9);
            self.ptr = unsafe { encode_i64_unchecked(p, v as i64) };
            Ok(())
        } else {
            Err(TinyError::unsupported(format!(
                "u64 value {} exceeds i64::MAX in JSONB",
                v
            )))
        }
    }

    #[inline(always)]
    fn serialize_f32(self, v: f32) -> FastResult<()> {
        let int_val = v as i32;
        if (int_val as f32) == v
            && (int_val.wrapping_add(262_144) as u32) <= 524_287
            && v.to_bits() != (-0.0f32).to_bits()
        {
            self.parent.ptr = self.ptr;
            self.parent.end = self.end;
            self.parent.write_f32_int_cold(int_val);
            self.ptr = self.parent.ptr;
            self.end = self.parent.end;
            return Ok(());
        }
        let p = self.reserve_ptr(8);
        self.ptr = unsafe { encode_tag_u32_be_unchecked(p, BC_FLOAT, v.to_bits()) };
        Ok(())
    }

    #[inline(always)]
    fn serialize_f64(self, v: f64) -> FastResult<()> {
        let int_val = v as i32;
        if (int_val as f64) == v {
            self.parent.ptr = self.ptr;
            self.parent.end = self.end;
            self.parent.write_f64_int_cold(v, int_val);
            self.ptr = self.parent.ptr;
            self.end = self.parent.end;
            return Ok(());
        }
        let p = self.reserve_ptr(9);
        self.ptr = unsafe { encode_tag_u64_be_unchecked(p, BC_DOUBLE, v.to_bits()) };
        Ok(())
    }

    #[inline(always)]
    fn serialize_char(self, v: char) -> FastResult<()> {
        let p = self.reserve_ptr(6);
        self.ptr = unsafe { encode_char_unchecked(p, v) };
        Ok(())
    }

    #[inline(always)]
    fn serialize_str(self, v: &str) -> FastResult<()> {
        self.write_str_raw(v)
    }

    #[inline(always)]
    fn serialize_bytes(self, v: &[u8]) -> FastResult<()> {
        self.sync_to_parent();
        let res = (&mut *self.parent).serialize_bytes(v);
        self.ptr = self.parent.ptr;
        self.end = self.parent.end;
        res
    }

    #[inline(always)]
    fn serialize_none(self) -> FastResult<()> {
        let p = self.reserve_ptr(1);
        unsafe {
            *p = BC_NULL;
            self.ptr = p.add(1);
        }
        Ok(())
    }

    #[inline(always)]
    fn serialize_some<T>(self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    #[inline(always)]
    fn serialize_unit(self) -> FastResult<()> {
        self.serialize_none()
    }

    #[inline(always)]
    fn serialize_unit_struct(self, _name: &'static str) -> FastResult<()> {
        self.serialize_none()
    }

    #[inline(always)]
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> FastResult<()> {
        self.write_const_key(variant)
    }

    #[inline(always)]
    fn serialize_newtype_struct<T>(self, _name: &'static str, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    #[inline]
    fn serialize_newtype_variant<T>(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        self.sync_to_parent();
        let res = (&mut *self.parent).serialize_newtype_variant(name, variant_index, variant, value);
        self.ptr = self.parent.ptr;
        self.end = self.parent.end;
        res
    }

    #[inline(always)]
    fn serialize_seq(self, len: Option<usize>) -> FastResult<Self::SerializeSeq> {
        self.sync_to_parent();
        (&mut *self.parent).serialize_seq(len)?;
        Ok(SyncBack {
            outer_ptr: &mut self.ptr,
            outer_end: &mut self.end,
            parent: &mut *self.parent,
        })
    }

    #[inline(always)]
    fn serialize_tuple(self, len: usize) -> FastResult<Self::SerializeTuple> {
        self.serialize_seq(Some(len))
    }

    #[inline(always)]
    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> FastResult<Self::SerializeTupleStruct> {
        self.serialize_seq(Some(len))
    }

    #[inline]
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> FastResult<Self::SerializeTupleVariant> {
        self.sync_to_parent();
        self.parent.write_u8(BC_OBJECT);
        self.parent.write_const_key(variant)?;
        (&mut *self.parent).serialize_seq(Some(len))?;
        Ok(SyncBack {
            outer_ptr: &mut self.ptr,
            outer_end: &mut self.end,
            parent: &mut *self.parent,
        })
    }

    #[inline(always)]
    fn serialize_map(self, _len: Option<usize>) -> FastResult<Self::SerializeMap> {
        self.sync_to_parent();
        self.parent.write_u8(BC_OBJECT);
        Ok(SyncBack {
            outer_ptr: &mut self.ptr,
            outer_end: &mut self.end,
            parent: &mut *self.parent,
        })
    }

    #[inline(always)]
    fn serialize_struct(self, _name: &'static str, len: usize) -> FastResult<Self::SerializeStruct> {
        self.sync_to_parent();
        self.parent.reserve_ptr(len.min(64) * 16 + 16);
        self.parent.write_u8(BC_OBJECT);
        Ok(SyncBack {
            outer_ptr: &mut self.ptr,
            outer_end: &mut self.end,
            parent: &mut *self.parent,
        })
    }

    #[inline]
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        _len: usize,
    ) -> FastResult<Self::SerializeStructVariant> {
        self.sync_to_parent();
        self.parent.write_u8(BC_OBJECT);
        self.parent.write_const_key(variant)?;
        self.parent.write_u8(BC_OBJECT);
        Ok(SyncBack {
            outer_ptr: &mut self.ptr,
            outer_end: &mut self.end,
            parent: &mut *self.parent,
        })
    }
}

impl<'a, W: WriteTarget> ser::Serializer for &'a mut FastSerializer<W> {
    type Ok = ();
    type Error = TinyError;

    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = Self;
    type SerializeTupleVariant = Self;
    type SerializeMap = Self;
    type SerializeStruct = StructGuard<'a, W>;
    type SerializeStructVariant = Self;

    #[inline(always)]
    fn serialize_bool(self, v: bool) -> FastResult<()> {
        self.write_u8(BC_FALSE + (v as u8));
        Ok(())
    }

    #[inline(always)]
    fn serialize_i8(self, v: i8) -> FastResult<()> {
        self.write_u16_ne(u16::from_ne_bytes([BC_INT8, v as u8]));
        Ok(())
    }

    #[inline(always)]
    fn serialize_i16(self, v: i16) -> FastResult<()> {
        let be = v.to_be_bytes();
        self.write_u32_partial(u32::from_ne_bytes([BC_INT16, be[0], be[1], 0]), 3);
        Ok(())
    }

    #[inline(always)]
    fn serialize_i32(self, v: i32) -> FastResult<()> {
        self.write_i32_raw(v);
        Ok(())
    }

    #[inline(always)]
    fn serialize_i64(self, v: i64) -> FastResult<()> {
        self.write_i64_raw(v);
        Ok(())
    }

    #[inline(always)]
    fn serialize_u8(self, v: u8) -> FastResult<()> {
        self.write_i32_raw(v as i32);
        Ok(())
    }

    #[inline(always)]
    fn serialize_u16(self, v: u16) -> FastResult<()> {
        self.write_i32_raw(v as i32);
        Ok(())
    }

    #[inline(always)]
    fn serialize_u32(self, v: u32) -> FastResult<()> {
        if v <= (i32::MAX as u32) {
            self.write_i32_raw(v as i32);
        } else {
            self.write_i64_raw(v as i64);
        }
        Ok(())
    }

    #[inline(always)]
    fn serialize_u64(self, v: u64) -> FastResult<()> {
        if v <= (i64::MAX as u64) {
            self.write_i64_raw(v as i64);
            Ok(())
        } else {
            Err(TinyError::unsupported(format!(
                "u64 value {} exceeds i64::MAX in JSONB",
                v
            )))
        }
    }

    #[inline(always)]
    fn serialize_f32(self, v: f32) -> FastResult<()> {
        let int_val = v as i32;
        if (int_val as f32) == v
            && (int_val.wrapping_add(262_144) as u32) <= 524_287
            && v.to_bits() != (-0.0f32).to_bits()
        {
            self.write_f32_int_cold(int_val);
            return Ok(());
        }
        let p = self.reserve_ptr(8);
        self.ptr = unsafe { encode_tag_u32_be_unchecked(p, BC_FLOAT, v.to_bits()) };
        Ok(())
    }

    #[inline(always)]
    fn serialize_f64(self, v: f64) -> FastResult<()> {
        let int_val = v as i32;
        if (int_val as f64) == v {
            self.write_f64_int_cold(v, int_val);
            return Ok(());
        }
        let p = self.reserve_ptr(9);
        self.ptr = unsafe { encode_tag_u64_be_unchecked(p, BC_DOUBLE, v.to_bits()) };
        Ok(())
    }

    #[inline(always)]
    fn serialize_char(self, v: char) -> FastResult<()> {
        let p = self.reserve_ptr(6);
        self.ptr = unsafe { encode_char_unchecked(p, v) };
        Ok(())
    }

    #[inline(always)]
    fn serialize_str(self, v: &str) -> FastResult<()> {
        self.write_str_raw(v)
    }

    #[inline(always)]
    fn serialize_bytes(self, v: &[u8]) -> FastResult<()> {
        let len = v.len();
        let len_i32 = i32::try_from(len).map_err(|_| {
            TinyError::unsupported(format!("Binary length {} exceeds i32::MAX", len))
        })?;
        self.reserve_ptr(6 + len);
        self.write_u8(BC_BINARY);
        self.write_i32_raw(len_i32);
        let p = self.ptr;
        unsafe {
            std::ptr::copy_nonoverlapping(v.as_ptr(), p, len);
            self.ptr = p.add(len);
        }
        Ok(())
    }

    #[inline(always)]
    fn serialize_none(self) -> FastResult<()> {
        self.write_u8(BC_NULL);
        Ok(())
    }

    #[inline(always)]
    fn serialize_some<T>(self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    #[inline(always)]
    fn serialize_unit(self) -> FastResult<()> {
        self.write_u8(BC_NULL);
        Ok(())
    }

    #[inline(always)]
    fn serialize_unit_struct(self, _name: &'static str) -> FastResult<()> {
        self.write_u8(BC_NULL);
        Ok(())
    }

    #[inline(always)]
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> FastResult<()> {
        self.write_const_key(variant)
    }

    #[inline(always)]
    fn serialize_newtype_struct<T>(self, _name: &'static str, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    #[inline]
    fn serialize_newtype_variant<T>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        self.write_u8(BC_OBJECT);
        self.write_const_key(variant)?;
        value.serialize(&mut *self)?;
        self.write_u8(BC_OBJECT_END);
        Ok(())
    }

    #[inline(always)]
    fn serialize_seq(self, len: Option<usize>) -> FastResult<Self::SerializeSeq> {
        if let Some(len) = len {
            if len <= 15 {
                self.write_u8(BC_ARRAY_FIX_0 + len as u8);
            } else {
                let len_i32 = i32::try_from(len).map_err(|_| {
                    TinyError::unsupported(format!("Sequence length {} exceeds i32::MAX", len))
                })?;
                self.write_u8(BC_ARRAY);
                self.write_i32_raw(len_i32);
            }
            Ok(self)
        } else {
            Err(TinyError::unsupported(
                "Indefinite length sequences are not supported in JSONB".to_string(),
            ))
        }
    }

    #[inline(always)]
    fn serialize_tuple(self, len: usize) -> FastResult<Self::SerializeTuple> {
        self.serialize_seq(Some(len))
    }

    #[inline(always)]
    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> FastResult<Self::SerializeTupleStruct> {
        self.serialize_seq(Some(len))
    }

    #[inline]
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> FastResult<Self::SerializeTupleVariant> {
        self.write_u8(BC_OBJECT);
        self.write_const_key(variant)?;
        self.serialize_seq(Some(len))
    }

    #[inline(always)]
    fn serialize_map(self, _len: Option<usize>) -> FastResult<Self::SerializeMap> {
        self.write_u8(BC_OBJECT);
        Ok(self)
    }

    #[inline(always)]
    fn serialize_struct(self, _name: &'static str, len: usize) -> FastResult<Self::SerializeStruct> {
        let p = self.reserve_ptr(len.min(64) * 16 + 16);
        let end = self.end;
        let next = unsafe {
            *p = BC_OBJECT;
            p.add(1)
        };
        Ok(StructGuard {
            ptr: next,
            end,
            parent: self,
        })
    }

    #[inline]
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        _len: usize,
    ) -> FastResult<Self::SerializeStructVariant> {
        self.write_u8(BC_OBJECT);
        self.write_const_key(variant)?;
        self.write_u8(BC_OBJECT);
        Ok(self)
    }
}

impl<W: WriteTarget> ser::SerializeSeq for &mut FastSerializer<W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_element<T>(&mut self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        Ok(())
    }
}

impl<W: WriteTarget> ser::SerializeTuple for &mut FastSerializer<W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_element<T>(&mut self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        Ok(())
    }
}

impl<W: WriteTarget> ser::SerializeTupleStruct for &mut FastSerializer<W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_field<T>(&mut self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        Ok(())
    }
}

impl<W: WriteTarget> ser::SerializeTupleVariant for &mut FastSerializer<W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_field<T>(&mut self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        self.write_u8(BC_OBJECT_END);
        Ok(())
    }
}

impl<W: WriteTarget> ser::SerializeMap for &mut FastSerializer<W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_key<T>(&mut self, key: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        key.serialize(&mut **self)
    }

    #[inline(always)]
    fn serialize_value<T>(&mut self, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        self.write_u8(BC_OBJECT_END);
        Ok(())
    }
}

impl<W: WriteTarget> ser::SerializeStructVariant for &mut FastSerializer<W> {
    type Ok = ();
    type Error = TinyError;

    #[inline(always)]
    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> FastResult<()>
    where
        T: ?Sized + Serialize,
    {
        self.write_const_key(key)?;
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> FastResult<()> {
        self.write_u16_ne(u16::from_ne_bytes([BC_OBJECT_END, BC_OBJECT_END]));
        Ok(())
    }
}

// ============================================================================
// Public Serialization Functions & Backward-Compatible Serializer Wrapper
// ============================================================================

/// Serializes `value` into a newly allocated `Vec<u8>`.
/// Uses a zero-overhead stack buffer for payloads up to 2 KiB and spills
/// cleanly to a heap `Vec<u8>` (returned directly without a final copy) for larger payloads.
#[inline]
pub fn to_vec<T>(value: &T) -> Result<Vec<u8>>
where
    T: Serialize,
{
    let mut stack = MaybeUninit::<[u8; STACK_BUF_SIZE]>::uninit();
    let mut ser =
        unsafe { FastSerializer::for_stack(stack.as_mut_ptr() as *mut u8, STACK_BUF_SIZE) };
    match value.serialize(&mut ser) {
        Ok(()) => Ok(ser.finish_to_vec()),
        Err(e) => Err(e.into_error()),
    }
}

/// Serializes `value` into a `Vec<u8>` pre-allocated with `capacity`.
#[inline]
pub fn to_vec_with_capacity<T>(value: &T, capacity: usize) -> Result<Vec<u8>>
where
    T: Serialize,
{
    let mut buf = Vec::with_capacity(capacity);
    to_vec_into(value, &mut buf)?;
    Ok(buf)
}

/// Serializes `value` directly into a caller-provided buffer (appending to it),
/// enabling zero-allocation buffer reuse across calls.
#[inline]
pub fn to_vec_into<T>(value: &T, buf: &mut Vec<u8>) -> Result<()>
where
    T: Serialize,
{
    let mut ser = FastSerializer::for_vec(buf);
    let res = value.serialize(&mut ser);
    drop(ser);
    res.map_err(TinyError::into_error)
}

/// Public Serde serializer owning an output `Vec<u8>`.
pub struct Serializer {
    output: Vec<u8>,
}

impl Serializer {
    #[inline]
    pub fn with_capacity(cap: usize) -> Self {
        Serializer {
            output: Vec::with_capacity(cap),
        }
    }

    #[inline]
    pub fn into_inner(self) -> Vec<u8> {
        self.output
    }

    #[inline(always)]
    fn with_fast<F, R>(&mut self, f: F) -> Result<R>
    where
        F: FnOnce(&mut FastSerializer<VecTarget<'_>>) -> FastResult<R>,
    {
        let mut fast = FastSerializer::for_vec(&mut self.output);
        let res = f(&mut fast);
        drop(fast);
        res.map_err(TinyError::into_error)
    }
}

impl ser::Serializer for &mut Serializer {
    type Ok = ();
    type Error = Error;

    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = Self;
    type SerializeTupleVariant = Self;
    type SerializeMap = Self;
    type SerializeStruct = Self;
    type SerializeStructVariant = Self;

    #[inline(always)]
    fn serialize_bool(self, v: bool) -> Result<()> {
        self.with_fast(|s| s.serialize_bool(v))
    }

    #[inline(always)]
    fn serialize_i8(self, v: i8) -> Result<()> {
        self.with_fast(|s| s.serialize_i8(v))
    }

    #[inline(always)]
    fn serialize_i16(self, v: i16) -> Result<()> {
        self.with_fast(|s| s.serialize_i16(v))
    }

    #[inline(always)]
    fn serialize_i32(self, v: i32) -> Result<()> {
        self.with_fast(|s| s.serialize_i32(v))
    }

    #[inline(always)]
    fn serialize_i64(self, v: i64) -> Result<()> {
        self.with_fast(|s| s.serialize_i64(v))
    }

    #[inline(always)]
    fn serialize_u8(self, v: u8) -> Result<()> {
        self.with_fast(|s| s.serialize_u8(v))
    }

    #[inline(always)]
    fn serialize_u16(self, v: u16) -> Result<()> {
        self.with_fast(|s| s.serialize_u16(v))
    }

    #[inline(always)]
    fn serialize_u32(self, v: u32) -> Result<()> {
        self.with_fast(|s| s.serialize_u32(v))
    }

    #[inline(always)]
    fn serialize_u64(self, v: u64) -> Result<()> {
        self.with_fast(|s| s.serialize_u64(v))
    }

    #[inline(always)]
    fn serialize_f32(self, v: f32) -> Result<()> {
        self.with_fast(|s| s.serialize_f32(v))
    }

    #[inline(always)]
    fn serialize_f64(self, v: f64) -> Result<()> {
        self.with_fast(|s| s.serialize_f64(v))
    }

    #[inline(always)]
    fn serialize_char(self, v: char) -> Result<()> {
        self.with_fast(|s| s.serialize_char(v))
    }

    #[inline(always)]
    fn serialize_str(self, v: &str) -> Result<()> {
        self.with_fast(|s| s.serialize_str(v))
    }

    #[inline(always)]
    fn serialize_bytes(self, v: &[u8]) -> Result<()> {
        self.with_fast(|s| s.serialize_bytes(v))
    }

    #[inline(always)]
    fn serialize_none(self) -> Result<()> {
        self.with_fast(|s| s.serialize_none())
    }

    #[inline(always)]
    fn serialize_some<T>(self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    #[inline(always)]
    fn serialize_unit(self) -> Result<()> {
        self.with_fast(|s| s.serialize_unit())
    }

    #[inline(always)]
    fn serialize_unit_struct(self, name: &'static str) -> Result<()> {
        self.with_fast(|s| s.serialize_unit_struct(name))
    }

    #[inline(always)]
    fn serialize_unit_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
    ) -> Result<()> {
        self.with_fast(|s| s.serialize_unit_variant(name, variant_index, variant))
    }

    #[inline(always)]
    fn serialize_newtype_struct<T>(self, _name: &'static str, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    #[inline]
    fn serialize_newtype_variant<T>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.output.push(BC_OBJECT);
        self.serialize_str(variant)?;
        value.serialize(&mut *self)?;
        self.output.push(BC_OBJECT_END);
        Ok(())
    }

    #[inline(always)]
    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq> {
        self.with_fast(|s| s.serialize_seq(len).map(|_| ()))?;
        Ok(self)
    }

    #[inline(always)]
    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple> {
        self.serialize_seq(Some(len))
    }

    #[inline(always)]
    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct> {
        self.serialize_seq(Some(len))
    }

    #[inline]
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant> {
        self.output.push(BC_OBJECT);
        self.serialize_str(variant)?;
        self.serialize_seq(Some(len))
    }

    #[inline(always)]
    fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap> {
        self.output.push(BC_OBJECT);
        Ok(self)
    }

    #[inline(always)]
    fn serialize_struct(self, _name: &'static str, _len: usize) -> Result<Self::SerializeStruct> {
        self.output.push(BC_OBJECT);
        Ok(self)
    }

    #[inline]
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStructVariant> {
        self.output.push(BC_OBJECT);
        self.serialize_str(variant)?;
        self.output.push(BC_OBJECT);
        Ok(self)
    }
}

impl ser::SerializeSeq for &mut Serializer {
    type Ok = ();
    type Error = Error;

    #[inline(always)]
    fn serialize_element<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl ser::SerializeTuple for &mut Serializer {
    type Ok = ();
    type Error = Error;

    #[inline(always)]
    fn serialize_element<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl ser::SerializeTupleStruct for &mut Serializer {
    type Ok = ();
    type Error = Error;

    #[inline(always)]
    fn serialize_field<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl ser::SerializeTupleVariant for &mut Serializer {
    type Ok = ();
    type Error = Error;

    #[inline(always)]
    fn serialize_field<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> Result<()> {
        self.output.push(BC_OBJECT_END);
        Ok(())
    }
}

impl ser::SerializeMap for &mut Serializer {
    type Ok = ();
    type Error = Error;

    #[inline(always)]
    fn serialize_key<T>(&mut self, key: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        key.serialize(&mut **self)
    }

    #[inline(always)]
    fn serialize_value<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> Result<()> {
        self.output.push(BC_OBJECT_END);
        Ok(())
    }
}

impl ser::SerializeStruct for &mut Serializer {
    type Ok = ();
    type Error = Error;

    #[inline(always)]
    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.serialize_str(key)?;
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> Result<()> {
        self.output.push(BC_OBJECT_END);
        Ok(())
    }
}

impl ser::SerializeStructVariant for &mut Serializer {
    type Ok = ();
    type Error = Error;

    #[inline(always)]
    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.serialize_str(key)?;
        value.serialize(&mut **self)
    }

    #[inline(always)]
    fn end(self) -> Result<()> {
        self.output.extend_from_slice(&[BC_OBJECT_END, BC_OBJECT_END]);
        Ok(())
    }
}
