//! Domain error types for `openswx`.

use std::path::PathBuf;

/// Result alias using the crate's [`Error`] type.
pub type Result<T> = std::result::Result<T, Error>;

/// Domain error returned by fallible `openswx` operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Failed to read a file from disk.
    #[error("failed to read file '{path}': {source}")]
    Io {
        /// Path that failed to open or read.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },

    /// The input file uses an unsupported container format (e.g. pre-2015 OLE2/CFB or ZIP/OPC).
    #[error("unsupported container format: {reason}")]
    UnsupportedFormat {
        /// Human-readable description of the rejected format.
        reason: String,
    },

    /// The container or stream payload is malformed, truncated, or corrupt.
    #[error("corrupt or invalid format: {reason}")]
    InvalidFormat {
        /// Human-readable description of the format violation.
        reason: String,
    },

    /// Decompression of a stream or embedded payload failed.
    #[error("decompression failed: {reason}")]
    Decompression {
        /// Human-readable description of the decompression failure.
        reason: String,
    },

    /// Invalid caller-supplied options or arguments.
    #[error("invalid argument: {reason}")]
    InvalidArgument {
        /// Description of the violated precondition.
        reason: String,
    },

    /// A configured resource cap (streams, bytes, XML nodes, payloads, etc.) was exceeded.
    #[error("resource limit exceeded: {reason}")]
    ResourceLimit {
        /// Description of the limit that was hit.
        reason: String,
    },

    /// Requested document item (e.g. drawing sheet) was not found.
    #[error("not found: {reason}")]
    NotFound {
        /// Description of what could not be found.
        reason: String,
    },
}
