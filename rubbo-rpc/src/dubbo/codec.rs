use bytes::{Buf, BufMut, Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder};
use std::io::{self, Cursor};

pub const HEADER_LENGTH: usize = 16;
pub const DEFAULT_MAX_FRAME_LENGTH: usize = 8 * 1024 * 1024; // 8 MiB (Dubbo default)
pub const MAGIC: u16 = 0xdabb;
pub const MAGIC_HIGH: u8 = 0xda;
pub const MAGIC_LOW: u8 = 0xbb;

pub const FLAG_REQUEST: u8 = 0x80;
pub const FLAG_TWOWAY: u8 = 0x40;
pub const FLAG_EVENT: u8 = 0x20;
pub const SERIALIZATION_MASK: u8 = 0x1f;

#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub magic: u16,
    pub flag: u8,
    pub status: u8,
    pub request_id: u64,
    pub data_len: u32,
}

impl Default for Header {
    fn default() -> Self {
        Self {
            magic: MAGIC,
            flag: FLAG_REQUEST | FLAG_TWOWAY,
            status: 0,
            request_id: 0,
            data_len: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DubboCodec {
    max_frame_length: usize,
}

impl Default for DubboCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl DubboCodec {
    pub fn new() -> Self {
        Self {
            max_frame_length: DEFAULT_MAX_FRAME_LENGTH,
        }
    }

    pub fn with_max_frame_length(max_frame_length: usize) -> Self {
        Self { max_frame_length }
    }
}

impl Decoder for DubboCodec {
    type Item = (Header, BytesMut);
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        if src.len() < HEADER_LENGTH {
            return Ok(None);
        }

        let mut cursor = Cursor::new(&src[..]);
        let magic = cursor.get_u16();

        if magic != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid magic number: {:x}", magic),
            ));
        }

        let flag = cursor.get_u8();
        let status = cursor.get_u8();
        let request_id = cursor.get_u64();
        let data_len = cursor.get_u32() as usize;

        if data_len > self.max_frame_length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Frame payload length {} exceeds maximum allowed {}",
                    data_len, self.max_frame_length
                ),
            ));
        }

        let total_len = HEADER_LENGTH.checked_add(data_len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Frame length overflow")
        })?;

        if src.len() < total_len {
            src.reserve(total_len - src.len());
            return Ok(None);
        }

        src.advance(HEADER_LENGTH);
        let data = src.split_to(data_len);

        Ok(Some((
            Header {
                magic,
                flag,
                status,
                request_id,
                data_len: data_len as u32,
            },
            data,
        )))
    }
}

impl Encoder<(Header, Bytes)> for DubboCodec {
    type Error = io::Error;

    fn encode(&mut self, item: (Header, Bytes), dst: &mut BytesMut) -> Result<(), Self::Error> {
        let (header, data) = item;
        if data.len() > self.max_frame_length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Outgoing frame payload length {} exceeds maximum allowed {}",
                    data.len(),
                    self.max_frame_length
                ),
            ));
        }
        let data_len = u32::try_from(data.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "Outgoing frame exceeds u32::MAX")
        })?;

        dst.reserve(HEADER_LENGTH + data.len());
        dst.put_u16(header.magic);
        dst.put_u8(header.flag);
        dst.put_u8(header.status);
        dst.put_u64(header.request_id);
        dst.put_u32(data_len);
        dst.put_slice(&data);

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reject_oversized_frame_dos() {
        let mut codec = DubboCodec::with_max_frame_length(1024);
        let mut buf = BytesMut::new();
        buf.put_u16(MAGIC);
        buf.put_u8(FLAG_REQUEST | FLAG_TWOWAY);
        buf.put_u8(0);
        buf.put_u64(1);
        buf.put_u32(u32::MAX); // 4 GiB DoS attempt

        let err = codec.decode(&mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn test_roundtrip_frame() {
        let mut codec = DubboCodec::new();
        let mut buf = BytesMut::new();
        let header = Header {
            request_id: 42,
            ..Default::default()
        };
        let payload = Bytes::from_static(b"hello dubbo");
        codec.encode((header, payload.clone()), &mut buf).unwrap();

        let (decoded_hdr, decoded_body) = codec.decode(&mut buf).unwrap().unwrap();
        assert_eq!(decoded_hdr.request_id, 42);
        assert_eq!(decoded_body.as_ref(), payload.as_ref());
    }
}
