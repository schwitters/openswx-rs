//! Pure-Rust reader and editor for SolidWorks document metadata, container streams,
//! Parasolid stream extraction, and 2D drawing geometry.
//!
//! # Module layout
//! - Crate root: common document, editor, property, error, and SVG export types.
//! - [`container`]: low-level container stream inspection and Parasolid extraction.
//! - [`drawing`]: low-level 2D drawing stream readers, clipping, and tessellation helpers.
//! - [`drawing_probe`]: experimental binary stream probe for reverse engineering.

#![forbid(unsafe_code)]

pub mod container;
pub mod document;
pub mod drawing;
pub mod drawing_probe;
pub mod editor;
pub mod error;
pub(crate) mod internal;
pub mod svg_writer;
pub mod types;

pub use document::SwxDocument;
pub use editor::{
    PropertyScope, PropertyValue, ReferenceReplacementReport, SwxEditor, TypedProperty,
};
pub use error::{Error, Result};
pub use svg_writer::{SvgOptions, write_sheet_svg};
pub use types::{
    BoundingEnvelope, Component, Configuration, CutListItem, Document, DocumentType,
    IDENTITY_TRANSFORM, LengthUnit, MassProperties, Sheet, SheetView, VirtualComponent,
};
