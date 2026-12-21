//! Configurable Bill of Materials (BOM) generator for SolidWorks documents.
//!
//! Resolves `.SLDDRW`, `.SLDASM`, and `.SLDPRT` hierarchies purely in Rust
//! using `openswx` and applies TOML-configured property mappings, occurrence
//! filters, kind transformations (`KG -> KT`, `FT -> MS`), assembly/cut-list
//! aggregation, and validation rules.

#![forbid(unsafe_code)]

pub mod builder;
pub mod config;
pub mod error;
pub mod model;
pub mod resolver;
pub(crate) mod validator;

pub use builder::{build_bom, build_bom_with_callback};
pub use config::{
    AggregationMode, BomConfig, ConfigEnforcement, DrawingMode, FilterConfig, KindRule,
    PathSubstitution, PropertyMapping, StructureValidationConfig, ValidationRuleConfig,
};
pub use error::{BomError, Result};
pub use model::{BomDiagnostic, BomNode, BomResult, DiagnosticSeverity, format_bom_tree};
pub use resolver::{
    DocumentResolver, FileSystemResolver, InMemoryResolver, ResolveError, ResolvedDocument,
};
