//! Bounds-checked, cursor-based little-endian binary reader.

/// Cursor-based binary reader over an immutable byte slice.
///
/// All multi-byte reads are little-endian, matching the SolidWorks file format.
/// Read methods return `None` on out-of-bounds access without advancing the cursor.
#[derive(Debug, Clone)]
pub(crate) struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    /// Creates a new reader positioned at byte 0.
    pub(crate) const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Returns the number of unread bytes remaining.
    pub(crate) const fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    /// Returns the current byte offset.
    pub(crate) const fn pos(&self) -> usize {
        self.pos
    }

    /// Advances the cursor by `n` bytes if in bounds; otherwise does nothing.
    pub(crate) fn skip(&mut self, n: usize) {
        if let Some(end) = self.pos.checked_add(n)
            && end <= self.data.len()
        {
            self.pos = end;
        }
    }

    /// Seeks to an absolute byte offset if `offset <= data.len()`.
    pub(crate) fn seek_to(&mut self, offset: usize) {
        if offset <= self.data.len() {
            self.pos = offset;
        }
    }

    /// Reads a single `u8`.
    pub(crate) fn read_u8(&mut self) -> Option<u8> {
        let byte = *self.data.get(self.pos)?;
        self.pos = self.pos.checked_add(1)?;
        Some(byte)
    }

    /// Reads a little-endian `u16`.
    pub(crate) fn read_u16_le(&mut self) -> Option<u16> {
        let bytes = self.read_slice(2)?;
        let arr: [u8; 2] = bytes.try_into().ok()?;
        Some(u16::from_le_bytes(arr))
    }

    /// Reads a little-endian `u32`.
    pub(crate) fn read_u32_le(&mut self) -> Option<u32> {
        let bytes = self.read_slice(4)?;
        let arr: [u8; 4] = bytes.try_into().ok()?;
        Some(u32::from_le_bytes(arr))
    }

    /// Reads a little-endian `u64`.
    #[allow(dead_code)]
    pub(crate) fn read_u64_le(&mut self) -> Option<u64> {
        let bytes = self.read_slice(8)?;
        let arr: [u8; 8] = bytes.try_into().ok()?;
        Some(u64::from_le_bytes(arr))
    }

    /// Returns a sub-slice of the next `n` bytes and advances the cursor.
    pub(crate) fn read_slice(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    /// Reads `n_units` UTF-16LE code units and converts BMP characters to UTF-8.
    /// Null code units (`0x0000`) and unpaired surrogates are skipped.
    pub(crate) fn read_utf16_le(&mut self, n_units: usize) -> Option<String> {
        let byte_len = n_units.checked_mul(2)?;
        let bytes = self.read_slice(byte_len)?;
        let mut result = String::with_capacity(n_units);
        for chunk in bytes.chunks_exact(2) {
            let arr: [u8; 2] = chunk.try_into().ok()?;
            let cp = u16::from_le_bytes(arr);
            if cp == 0 {
                continue;
            }
            if let Some(ch) = char::from_u32(u32::from(cp)) {
                result.push(ch);
            }
        }
        Some(result)
    }
}

/// Reads a little-endian `u32` at an absolute byte offset, or `None` on out-of-bounds.
pub(crate) fn read_u32_le_at(buf: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes = buf.get(offset..end)?;
    let arr: [u8; 4] = bytes.try_into().ok()?;
    Some(u32::from_le_bytes(arr))
}

/// Reads a little-endian `u16` at an absolute byte offset, or `None` on out-of-bounds.
pub(crate) fn read_u16_le_at(buf: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let bytes = buf.get(offset..end)?;
    let arr: [u8; 2] = bytes.try_into().ok()?;
    Some(u16::from_le_bytes(arr))
}

/// Reads a little-endian `f64` at an absolute byte offset, or `None` on out-of-bounds.
pub(crate) fn read_f64_le_at(buf: &[u8], offset: usize) -> Option<f64> {
    let end = offset.checked_add(8)?;
    let bytes = buf.get(offset..end)?;
    let arr: [u8; 8] = bytes.try_into().ok()?;
    Some(f64::from_le_bytes(arr))
}

/// Reads a little-endian `f32` at an absolute byte offset, or `None` on out-of-bounds.
pub(crate) fn read_f32_le_at(buf: &[u8], offset: usize) -> Option<f32> {
    let end = offset.checked_add(4)?;
    let bytes = buf.get(offset..end)?;
    let arr: [u8; 4] = bytes.try_into().ok()?;
    Some(f32::from_le_bytes(arr))
}

/// Reads a little-endian `u64` at an absolute byte offset, or `None` on out-of-bounds.
pub(crate) fn read_u64_le_at(buf: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let bytes = buf.get(offset..end)?;
    let arr: [u8; 8] = bytes.try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

/// Reads a little-endian `i16` at an absolute byte offset, or `None` on out-of-bounds.
pub(crate) fn read_i16_le_at(buf: &[u8], offset: usize) -> Option<i16> {
    let end = offset.checked_add(2)?;
    let bytes = buf.get(offset..end)?;
    let arr: [u8; 2] = bytes.try_into().ok()?;
    Some(i16::from_le_bytes(arr))
}

/// Reads a little-endian `i32` at an absolute byte offset, or `None` on out-of-bounds.
pub(crate) fn read_i32_le_at(buf: &[u8], offset: usize) -> Option<i32> {
    let end = offset.checked_add(4)?;
    let bytes = buf.get(offset..end)?;
    let arr: [u8; 4] = bytes.try_into().ok()?;
    Some(i32::from_le_bytes(arr))
}

/// Reads a little-endian `i64` at an absolute byte offset, or `None` on out-of-bounds.
pub(crate) fn read_i64_le_at(buf: &[u8], offset: usize) -> Option<i64> {
    let end = offset.checked_add(8)?;
    let bytes = buf.get(offset..end)?;
    let arr: [u8; 8] = bytes.try_into().ok()?;
    Some(i64::from_le_bytes(arr))
}
