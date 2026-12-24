//! Raw-deflate, zlib, and ZLB decompression wrappers with output size caps.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::{DeflateDecoder, ZlibDecoder};
use flate2::write::DeflateEncoder;

use crate::internal::byte_reader::read_u32_le_at;

/// Maximum decompressed output size (128 MiB) to guard against zip bombs.
pub(crate) const MAX_INFLATED_SIZE: usize = 128 * 1024 * 1024;

/// Length of the marker preceding the frames of a ZLB block.
const ZLB_MARKER_SIZE: usize = 16;
/// Length of a ZLB frame header (`u32` uncompressed size + `u32` compressed size).
const ZLB_FRAME_HEADER_SIZE: usize = 8;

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

/// Compresses `uncompressed` using raw deflate (no zlib header).
pub(crate) fn deflate_raw(uncompressed: &[u8]) -> Option<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(uncompressed).ok()?;
    encoder.finish().ok()
}

/// Decompresses a ZLB block: a 16-byte marker followed by one or more frames, whose
/// contents are concatenated.
///
/// Each frame holds a `u32` uncompressed size, a `u32` compressed size and a zlib or
/// raw-deflate payload. A frame header with both sizes zero ends the block; it is
/// optional. Returns `None` if any frame is truncated, corrupt or does not match its
/// declared size.
pub(crate) fn inflate_zlb(zlb_block: &[u8]) -> Option<Vec<u8>> {
    let mut rest = zlb_block.get(ZLB_MARKER_SIZE..)?;
    if rest.len() < ZLB_FRAME_HEADER_SIZE {
        return None;
    }
    let mut out = Vec::new();
    while !rest.is_empty() {
        let usz = usize::try_from(read_u32_le_at(rest, 0)?).ok()?;
        let csz = usize::try_from(read_u32_le_at(rest, 4)?).ok()?;
        if usz == 0 && csz == 0 {
            break;
        }
        if usz == 0 || csz == 0 || usz > MAX_INFLATED_SIZE.checked_sub(out.len())? {
            return None;
        }
        let end = ZLB_FRAME_HEADER_SIZE.checked_add(csz)?;
        let payload = rest.get(ZLB_FRAME_HEADER_SIZE..end)?;
        let frame = match inflate_zlib(payload, usz) {
            Some(res) => res.data,
            None => read_capped(DeflateDecoder::new(payload), usz)?,
        };
        if frame.len() != usz {
            return None;
        }
        out.extend_from_slice(&frame);
        rest = rest.get(end..)?;
    }
    Some(out)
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

    fn push_zlb_frame(block: &mut Vec<u8>, data: &[u8]) {
        let compressed = zlib_compress(data);
        block.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        block.extend_from_slice(&u32::try_from(compressed.len()).unwrap().to_le_bytes());
        block.extend_from_slice(&compressed);
    }

    #[test]
    fn inflate_zlb_concatenates_frames() {
        let mut block = vec![0u8; 16];
        push_zlb_frame(&mut block, b"first ");
        push_zlb_frame(&mut block, b"second");
        assert_eq!(inflate_zlb(&block).unwrap(), b"first second");
        assert!(inflate_zlb(&block[..block.len() - 1]).is_none());

        block.extend_from_slice(&[0u8; 8]);
        assert_eq!(inflate_zlb(&block).unwrap(), b"first second");
        assert_eq!(inflate_zlb(&[0u8; 24]).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn inflate_zlb_rejects_wrong_declared_size() {
        let mut block = vec![0u8; 16];
        push_zlb_frame(&mut block, b"payload");
        block[16] = 6;
        assert!(inflate_zlb(&block).is_none());
    }
}
