//! Domain error types for `openswx-bom`.

use std::path::PathBuf;

/// Result alias for `openswx-bom` operations.
pub type Result<T> = std::result::Result<T, BomError>;

/// Errors returned during BOM configuration loading or tree generation.
#[derive(Debug, thiserror::Error)]
pub enum BomError {
    /// Failed to read a configuration or SolidWorks file from disk.
    #[error("failed to read '{path}': {source}")]
    Io {
        /// File path that could not be read.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to parse a TOML BOM rules configuration.
    #[error("failed to parse BOM TOML config: {0}")]
    TomlParse(#[from] toml::de::Error),

    /// Underlying `openswx` document parsing error.
    #[error("SolidWorks document error: {0}")]
    Openswx(#[from] openswx::Error),

    /// Failed to resolve or open a referenced SolidWorks document.
    #[error("document resolution error: {0}")]
    Resolve(#[from] crate::resolver::ResolveError),

    /// The entry document cannot be resolved to a valid root model.
    #[error("invalid BOM entry document: {reason}")]
    InvalidEntry {
        /// Description of why the entry document failed resolution.
        reason: String,
    },

    /// A required or enforced configuration was not found in the document.
    #[error("configuration '{config_name}' not found in '{document}'")]
    ConfigNotFound {
        /// Requested configuration name.
        config_name: String,
        /// Document title or path.
        document: String,
    },

    /// A drawing sheet referenced multiple distinct configurations.
    #[error("ambiguous configurations on drawing sheet '{sheet}': {configs}")]
    AmbiguousDrawingConfig {
        /// Drawing sheet name.
        sheet: String,
        /// Comma-separated conflicting configuration names.
        configs: String,
    },
}
