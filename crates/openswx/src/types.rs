//! Public data types for the `openswx` library.
//!
//! All physical quantities use SI base units unless stated otherwise:
//! - Length: metres (m)
//! - Area: m²
//! - Volume: m³
//! - Mass: kg
//! - Inertia: kg·m²

use std::collections::BTreeMap;

/// Identity 4x4 homogeneous transform matrix in column-major order.
pub const IDENTITY_TRANSFORM: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

/// Linear length unit configured in the SolidWorks document (`swLengthUnit_e`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum LengthUnit {
    /// Millimetres (`mm`, code 0).
    Millimetres,
    /// Centimetres (`cm`, code 1).
    Centimetres,
    /// Metres (`m`, code 2).
    Metres,
    /// Inches (`in`, code 3).
    Inches,
    /// Feet (`ft`, code 4).
    Feet,
    /// Feet and inches (`ft-in`, code 5).
    FeetAndInches,
    /// Angstroms (code 6).
    Angstroms,
    /// Nanometres (`nm`, code 7).
    Nanometres,
    /// Micrometres (`um`, code 8).
    Micrometres,
    /// Mils (thousandths of an inch, code 9).
    Mils,
    /// Microinches (code 10).
    Microinches,
    /// Unrecognised raw SolidWorks unit code.
    Unknown(i32),
}

/// Cached model bounding sphere / envelope extracted from `moBBoxCenterData_c` (in metres).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct BoundingEnvelope {
    /// Centre point `[x, y, z]` in metres.
    pub center: [f64; 3],
    /// Enclosing radius in metres.
    pub radius: f64,
}

/// An embedded virtual component stored inside an assembly document.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct VirtualComponent {
    /// Virtual component name.
    pub name: String,
    /// Stream path prefix or virtual path reference inside the assembly container.
    pub stream_prefix: String,
    /// Inferred document type of the virtual component.
    pub doc_type: DocumentType,
}

/// Type of a SolidWorks document, inferred from the file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum DocumentType {
    /// Part file (`.SLDPRT`).
    #[default]
    Part,
    /// Assembly file (`.SLDASM`).
    Assembly,
    /// Drawing file (`.SLDDRW`).
    Drawing,
}

/// Precomputed mass properties cached by SolidWorks at save time.
///
/// All values are expressed in SI base units (metres, kilograms) and refer to
/// the model's output coordinate system.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct MassProperties {
    /// Centre of gravity `[x, y, z]` in metres.
    pub center_of_gravity: [f64; 3],
    /// Total volume in m³.
    pub volume: f64,
    /// Total surface area in m².
    pub surface_area: f64,
    /// Total mass in kg.
    pub mass: f64,
    /// Principal moments of inertia `[Ixx, Iyy, Izz]` about axes through the
    /// centre of gravity, in kg·m².
    pub moments_of_inertia: [f64; 3],
    /// Products of inertia `[Ixy, Ixz, Iyz]` at the centre of gravity, in kg·m².
    pub products_of_inertia: [f64; 3],
}

/// One item in a weldment cut list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct CutListItem {
    /// Feature name as stored in the file.
    pub name: String,
    /// Number of identical bodies in the weldment.
    pub quantity: i32,
    /// All custom properties attached to this cut-list item, keyed by property name.
    pub properties: BTreeMap<String, String>,
}

/// A component instance within an assembly configuration.
///
/// The [`Component::path`] field stores the original Windows path as written by
/// SolidWorks and is not normalised to the host filesystem.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Component {
    /// Instance name within the assembly (e.g. `"Schraube-1"`).
    pub name: String,
    /// Absolute Windows path of the referenced document as stored in the file.
    pub path: String,
    /// Name of the referenced configuration inside the child document.
    pub configuration_name: String,
    /// User-defined component reference annotation (may be empty).
    pub component_reference: String,
    /// Whether the component is suppressed.
    pub is_suppressed: bool,
    /// Whether the component is hidden in the viewport.
    pub is_hidden: bool,
    /// Whether the component is excluded from the bill of materials.
    pub exclude_from_bom: bool,
    /// Whether this component is an embedded virtual component.
    pub is_virtual: bool,
    /// Column-major 4x4 homogeneous transform placing this instance within the
    /// parent assembly's coordinate system (translation in metres).
    pub transform: [f64; 16],
}

impl Default for Component {
    fn default() -> Self {
        Self {
            name: String::new(),
            path: String::new(),
            configuration_name: String::new(),
            component_reference: String::new(),
            is_suppressed: false,
            is_hidden: false,
            exclude_from_bom: false,
            is_virtual: false,
            transform: IDENTITY_TRANSFORM,
        }
    }
}

/// A single SolidWorks configuration (part or assembly).
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Configuration {
    /// Human-readable configuration name; empty when not determinable.
    pub name: String,
    /// Zero-based configuration index N from the `Config-N-*` stream names.
    pub index: i32,
    /// Index of the parent configuration if derived or a flat-pattern configuration.
    pub derived_from_index: Option<i32>,
    /// User-defined custom properties for this configuration.
    pub properties: BTreeMap<String, String>,
    /// Precomputed mass properties, when stored by SolidWorks.
    pub mass_properties: Option<MassProperties>,
    /// Raw PNG bytes of the configuration preview thumbnail.
    #[cfg_attr(feature = "serde", serde(skip_serializing))]
    pub preview_png: Vec<u8>,
    /// Cut-list items (weldment part files only).
    pub cut_list: Vec<CutListItem>,
    /// Component instances (assembly files only).
    pub components: Vec<Component>,
}

/// A model view placed on a drawing sheet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct SheetView {
    /// View name as shown in the SolidWorks feature tree.
    pub name: String,
    /// Absolute Windows path of the source document for this view.
    pub referenced_document: String,
    /// Name of the source configuration shown in this view.
    pub referenced_configuration: String,
}

/// A single sheet within a drawing document.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Sheet {
    /// Sheet name as shown in the SolidWorks tab bar.
    pub name: String,
    /// Raw PNG bytes of the sheet thumbnail.
    #[cfg_attr(feature = "serde", serde(skip_serializing))]
    pub preview_png: Vec<u8>,
    /// All model views placed on this sheet.
    pub views: Vec<SheetView>,
}

/// Top-level representation of a parsed SolidWorks document.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Document {
    /// Type of the document, derived from the file extension.
    pub doc_type: DocumentType,
    /// Internal model version number extracted from `_MO_VERSION_NNNNN` (0 if absent).
    pub version: i32,
    /// File-level custom properties shared across all configurations.
    pub global_properties: BTreeMap<String, String>,
    /// Raw PNG bytes of the document-level preview thumbnail.
    #[cfg_attr(feature = "serde", serde(skip_serializing))]
    pub preview_png: Vec<u8>,
    /// Raw BMP/DIB bytes of the document-level preview thumbnail (if stored).
    #[cfg_attr(feature = "serde", serde(skip_serializing))]
    pub preview_bmp: Vec<u8>,
    /// Linear length unit configured in the document, when determinable.
    pub length_unit: Option<LengthUnit>,
    /// Cached model bounding envelope in metres, when present.
    pub bounding_envelope: Option<BoundingEnvelope>,
    /// Configurations ordered by ascending `Config-N` index.
    pub configurations: Vec<Configuration>,
    /// Embedded virtual components discovered in an assembly document.
    pub virtual_components: Vec<VirtualComponent>,
    /// Drawing sheets in order of appearance.
    pub sheets: Vec<Sheet>,
    /// Historical and current document paths from `SwDocMgrTempStorage/ReplaceRef`.
    pub replacement_references: Vec<String>,
    /// Document paths cached in `Header2`.
    pub header_references: Vec<String>,
}
