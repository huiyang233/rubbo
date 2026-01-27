use bytes::{Buf, BufMut, BytesMut};
use tokio_util::codec::{Decoder, Encoder};
use std::io::{self, Cursor};

pub const HEADER_LENGTH: usize = 16;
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

pub struct DubboCodec;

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
             // TODO: robust skip logic
             return Err(io::Error::new(io::ErrorKind::InvalidData, format!("Invalid magic number: {:x}", magic)));
        }
        
        let flag = cursor.get_u8();
        let status = cursor.get_u8();
        let request_id = cursor.get_u64();
        let data_len = cursor.get_u32() as usize;
        
        if src.len() < HEADER_LENGTH + data_len {
            src.reserve(HEADER_LENGTH + data_len - src.len());
            return Ok(None);
        }
        
        src.advance(HEADER_LENGTH);
        let data = src.split_to(data_len);
        
        Ok(Some((Header {
            magic,
            flag,
            status,
            request_id,
            data_len: data_len as u32,
        }, data)))
    }
}

impl Encoder<(Header, Vec<u8>)> for DubboCodec {
    type Error = io::Error;

    fn encode(&mut self, item: (Header, Vec<u8>), dst: &mut BytesMut) -> Result<(), Self::Error> {
        let (header, data) = item;
        dst.reserve(HEADER_LENGTH + data.len());
        
        dst.put_u16(header.magic);
        dst.put_u8(header.flag);
        dst.put_u8(header.status);
        dst.put_u64(header.request_id);
        dst.put_u32(data.len() as u32);
        dst.put_slice(&data);
        
        Ok(())
    }
}
