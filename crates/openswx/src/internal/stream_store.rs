//! Decoded stream map abstraction shared by container parsers and document readers.

use std::collections::HashMap;

/// Flat mapping from stream name (with `'/'` path separator) to decoded bytes.
pub(crate) type StreamMap = HashMap<String, Vec<u8>>;

/// Returns a slice of the named stream, or an empty slice if absent.
pub(crate) fn get_stream<'a>(store: &'a StreamMap, name: &str) -> &'a [u8] {
    store.get(name).map_or(&[], Vec::as_slice)
}
