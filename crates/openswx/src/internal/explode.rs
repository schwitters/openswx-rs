//! Decoder for the PKWARE Data Compression Library format ("implode").
//!
//! Old SolidWorks versions use it for streams named `__Zip`.

use crate::internal::decompressor::MAX_INFLATED_SIZE;

const MAX_CODE_LENGTH: usize = 13;
/// Copy length that marks the end of the data.
const END_LENGTH: usize = 519;

/// Code lengths of consecutive symbols: the low four bits are the length, the high four bits
/// the number of repetitions.
const LITERAL_RUNS: [u8; 98] = [
    11, 124, 8, 7, 28, 7, 188, 13, 76, 4, 10, 8, 12, 10, 12, 10, 8, 23, 8, 9, 7, 6, 7, 8, 7, 6, 55,
    8, 23, 24, 12, 11, 7, 9, 11, 12, 6, 7, 22, 5, 7, 24, 6, 11, 9, 6, 7, 22, 7, 11, 38, 7, 9, 8,
    25, 11, 8, 11, 9, 12, 8, 12, 5, 38, 5, 38, 5, 11, 7, 5, 6, 21, 6, 10, 53, 8, 7, 24, 10, 27, 44,
    253, 253, 253, 252, 252, 252, 13, 12, 45, 12, 45, 12, 61, 12, 45, 44, 173,
];
const LENGTH_RUNS: [u8; 6] = [2, 35, 36, 53, 38, 23];
const DISTANCE_RUNS: [u8; 7] = [2, 20, 53, 230, 247, 151, 248];

/// Copy length and number of extra bits for each symbol of the length code.
const LENGTHS: [(usize, u32); 16] = [
    (3, 0),
    (2, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 1),
    (12, 2),
    (16, 3),
    (24, 4),
    (40, 5),
    (72, 6),
    (136, 7),
    (264, 8),
];

/// Decompresses imploded data. Returns `None` if it is damaged or truncated.
pub(crate) fn explode(compressed: &[u8]) -> Option<Vec<u8>> {
    let (&[literal_mode, distance_bits], data) = compressed.split_first_chunk::<2>()?;
    if literal_mode > 1 || !(4..=6).contains(&distance_bits) {
        return None;
    }
    let literal_code = (literal_mode == 1).then(|| Code::new(&LITERAL_RUNS));
    let length_code = Code::new(&LENGTH_RUNS);
    let distance_code = Code::new(&DISTANCE_RUNS);
    let mut bits = BitReader { data, position: 0 };
    let mut out: Vec<u8> = Vec::new();
    loop {
        if bits.next_bit()? == 0 {
            let literal = match &literal_code {
                Some(code) => code.read(&mut bits)?,
                None => bits.next_bits(8)?,
            };
            if out.len() >= MAX_INFLATED_SIZE {
                return None;
            }
            out.push(u8::try_from(literal).ok()?);
            continue;
        }
        let &(base, extra_bits) = LENGTHS.get(length_code.read(&mut bits)?)?;
        let length = base.checked_add(bits.next_bits(extra_bits)?)?;
        if length == END_LENGTH {
            return Some(out);
        }
        let low_bits = if length == 2 {
            2
        } else {
            u32::from(distance_bits)
        };
        let distance = distance_code
            .read(&mut bits)?
            .checked_shl(low_bits)?
            .checked_add(bits.next_bits(low_bits)?)?
            .checked_add(1)?;
        if length > MAX_INFLATED_SIZE.checked_sub(out.len())? {
            return None;
        }
        for _ in 0..length {
            let byte = *out.get(out.len().checked_sub(distance)?)?;
            out.push(byte);
        }
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl BitReader<'_> {
    fn next_bit(&mut self) -> Option<usize> {
        let byte = *self.data.get(self.position.checked_div(8)?)?;
        let bit = (byte >> (self.position & 7)) & 1;
        self.position = self.position.checked_add(1)?;
        Some(usize::from(bit))
    }

    /// Reads a number, lowest bit first.
    fn next_bits(&mut self, count: u32) -> Option<usize> {
        let mut value = 0;
        for shift in 0..count {
            value |= self.next_bit()?.checked_shl(shift)?;
        }
        Some(value)
    }
}

/// Canonical Huffman code.
struct Code {
    /// Number of symbols for each code length, starting at 1.
    counts: [usize; MAX_CODE_LENGTH],
    symbols: Vec<usize>,
}

impl Code {
    fn new(runs: &[u8]) -> Self {
        let lengths: Vec<usize> = runs
            .iter()
            .flat_map(|run| {
                let repetitions = usize::from(run >> 4).saturating_add(1);
                std::iter::repeat_n(usize::from(run & 15), repetitions)
            })
            .collect();
        let mut counts = [0; MAX_CODE_LENGTH];
        let mut symbols = Vec::with_capacity(lengths.len());
        for (length, count) in (1..).zip(&mut counts) {
            let before = symbols.len();
            symbols.extend(
                lengths
                    .iter()
                    .enumerate()
                    .filter(|&(_, &other)| other == length)
                    .map(|(symbol, _)| symbol),
            );
            *count = symbols.len().saturating_sub(before);
        }
        Self { counts, symbols }
    }

    /// Reads a symbol. The bits of codes are stored inverted.
    fn read(&self, bits: &mut BitReader<'_>) -> Option<usize> {
        let mut code = 0usize;
        let mut first = 0usize; // first code of the current length
        let mut index = 0usize;
        for &count in &self.counts {
            code = code.checked_shl(1)? | (bits.next_bit()? ^ 1);
            first = first.checked_shl(1)?;
            let offset = code.checked_sub(first)?;
            if offset < count {
                return self.symbols.get(index.checked_add(offset)?).copied();
            }
            index = index.checked_add(count)?;
            first = first.checked_add(count)?;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explodes_plain_and_coded_literals() {
        let plain = [0x00, 0x04, 0x82, 0x24, 0x25, 0x8F, 0x80, 0x7F];
        assert_eq!(explode(&plain).unwrap(), b"AIAIAIAIAIAIA");
        // Coded literals and copies with lengths of 8, 2 and 300.
        let coded = [
            0x01, 0x06, 0x20, 0xA1, 0xC2, 0x23, 0xEB, 0x74, 0xDB, 0xF4, 0x40, 0x02, 0xA8, 0xC2,
            0x04, 0x2B, 0xCF, 0xEC, 0x05, 0x90, 0x0C, 0x04, 0xFC, 0x03,
        ];
        let expected = format!("<swModel ö/><swModele{}", "l".repeat(301));
        assert_eq!(explode(&coded).unwrap(), expected.as_bytes());
        for size in 0..coded.len() {
            assert!(explode(&coded[..size]).is_none(), "size {size}");
        }
    }

    #[test]
    fn rejects_invalid_data() {
        assert_eq!(explode(&[0, 4, 0x01, 0xFF]).unwrap(), b"");
        assert!(explode(&[2, 4, 0x01, 0xFF]).is_none());
        assert!(explode(&[0, 7, 0x01, 0xFF]).is_none());
        // A copy from before the beginning of the output.
        assert!(explode(&[0, 4, 0x07, 0, 0, 0, 0]).is_none());
    }
}
