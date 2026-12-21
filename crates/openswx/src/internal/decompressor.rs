//! Raw-deflate, zlib, and ZLB decompression wrappers with output size caps.

use std::io::Read;

use flate2::read::{DeflateDecoder, ZlibDecoder};

use crate::internal::byte_reader::read_u32_le_at;

/// Maximum decompressed output size (128 MiB) to guard against zip bombs.
pub(crate) const MAX_INFLATED_SIZE: usize = 128 * 1024 * 1024;

const ZLB_HEADER_SIZE: usize = 24;
const ZLB_UNCOMPRESSED_SIZE_OFFSET: usize = 16;
const ZLB_COMPRESSED_SIZE_OFFSET: usize = 20;

/// Result of inflating a zlib stream, including consumed input bytes.
pub(crate) struct InflateZlibResult {
    pub(crate) data: Vec<u8>,
    pub(crate) consumed_size: usize,
}

fn read_capped<R: Read>(mut reader: R, hint: usize) -> Option<Vec<u8>> {
    if hint > MAX_INFLATED_SIZE {
        return None;
    }
    let cap = if hint > 0 { hint.min(64 * 1024) } else { 4096 };
    let mut out = Vec::with_capacity(cap);
    let mut chunk = [0u8; 8192];

    loop {
        let n = reader.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        let new_len = out.len().checked_add(n)?;
        if new_len > MAX_INFLATED_SIZE {
            return None;
        }
        let slice = chunk.get(..n)?;
        out.extend_from_slice(slice);
    }
    Some(out)
}

/// Decompresses raw deflate data (no zlib header, `wbits = -15`).
pub(crate) fn inflate_raw(compressed: &[u8]) -> Option<Vec<u8>> {
    if compressed.is_empty() {
        return Some(Vec::new());
    }
    let decoder = DeflateDecoder::new(compressed);
    read_capped(decoder, 0)
}

/// Decompresses a standard zlib-wrapped deflate stream, returning the inflated
/// bytes and the number of compressed input bytes consumed.
pub(crate) fn inflate_zlib(
    compressed: &[u8],
    hint_uncompressed: usize,
) -> Option<InflateZlibResult> {
    if compressed.is_empty() {
        return Some(InflateZlibResult {
            data: Vec::new(),
            consumed_size: 0,
        });
    }
    if hint_uncompressed > MAX_INFLATED_SIZE {
        return None;
    }
    let mut decoder = ZlibDecoder::new(compressed);
    let data = read_capped(&mut decoder, hint_uncompressed)?;
    let consumed_size = usize::try_from(decoder.total_in()).ok()?;
    Some(InflateZlibResult {
        data,
        consumed_size,
    })
}

/// Decompresses a ZLB block (16-byte hash + `u32` uncompressed size + `u32`
/// compressed size + raw deflate payload).
#[allow(dead_code)]
pub(crate) fn inflate_zlb(zlb_block: &[u8]) -> Option<Vec<u8>> {
    if zlb_block.len() < ZLB_HEADER_SIZE {
        return None;
    }
    let usz = usize::try_from(read_u32_le_at(zlb_block, ZLB_UNCOMPRESSED_SIZE_OFFSET)?).ok()?;
    let csz = usize::try_from(read_u32_le_at(zlb_block, ZLB_COMPRESSED_SIZE_OFFSET)?).ok()?;
    let end = ZLB_HEADER_SIZE.checked_add(csz)?;
    let payload = zlb_block.get(ZLB_HEADER_SIZE..end)?;
    if payload.is_empty() {
        return Some(Vec::new());
    }
    let decoder = DeflateDecoder::new(payload);
    read_capped(decoder, usz)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::{DeflateEncoder, ZlibEncoder};

    use super::*;

    fn raw_deflate(data: &[u8]) -> Vec<u8> {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    fn zlib_compress(data: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn inflate_raw_roundtrip_and_errors() {
        let input = b"Hello SolidWorks raw deflate payload!";
        let compressed = raw_deflate(input);
        assert_eq!(inflate_raw(&compressed).unwrap(), input);
        assert_eq!(inflate_raw(&[]).unwrap(), Vec::<u8>::new());
        assert!(inflate_raw(&[0xFF, 0xFF, 0xFF, 0xFF]).is_none());
    }

    #[test]
    fn inflate_zlib_roundtrip_and_consumed_bytes() {
        let input = b"Parasolid transmit payload";
        let mut compressed = zlib_compress(input);
        let expected_consumed = compressed.len();
        compressed.extend_from_slice(b"TRAILING");

        let res = inflate_zlib(&compressed, input.len()).unwrap();
        assert_eq!(res.data, input);
        assert_eq!(res.consumed_size, expected_consumed);
        assert!(inflate_zlib(&[0x00, 0x01, 0x02], 0).is_none());
    }

    #[test]
    fn inflate_zlb_roundtrip_and_truncated() {
        let input = b"ZLB block contents";
        let compressed = raw_deflate(input);
        let mut block = vec![0u8; 16];
        block.extend_from_slice(&u32::try_from(input.len()).unwrap().to_le_bytes());
        block.extend_from_slice(&u32::try_from(compressed.len()).unwrap().to_le_bytes());
        block.extend_from_slice(&compressed);

        assert_eq!(inflate_zlb(&block).unwrap(), input);
        assert!(inflate_zlb(&block[..10]).is_none());
        assert!(inflate_zlb(&block[..block.len() - 1]).is_none());
    }
}
