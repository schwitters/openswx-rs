//! TOML-configurable rules for BOM generation, filtering, mapping, and validation.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{BomError, Result};
use crate::model::DiagnosticSeverity;

/// Rule describing a known part/assembly kind (e.g. `BG`, `FT`, `KT`, `KG`, `SC`, `MT`, `MS`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KindRule {
    /// Kind tag name (e.g. `"KG"`, `"FT"`, `"SC"`).
    pub name: String,
    /// When `true`, all child occurrences of this kind are pruned from the BOM.
    #[serde(default)]
    pub remove_children: bool,
    /// Optional target kind to convert this node into (e.g. `KG` -> `KT`).
    #[serde(default)]
    pub convert_to: Option<String>,
    /// Optional synthetic child kind to attach for raw material (e.g. `FT` -> `MS`).
    #[serde(default)]
    pub synthesize_material_child: Option<String>,
    /// Canonical fields that must be non-empty/non-zero on nodes of this kind.
    #[serde(default)]
    pub required_fields: Vec<String>,
    /// Canonical fields that must be absent or zero on nodes of this kind.
    #[serde(default)]
    pub forbidden_fields: Vec<String>,
    /// Require `quantity > 0`.
    #[serde(default)]
    pub require_quantity: bool,
    /// Forbid `quantity > 0` (e.g. cut-list items that use `count` instead).
    #[serde(default)]
    pub forbid_quantity: bool,
    /// Require `count > 0`.
    #[serde(default)]
    pub require_count: bool,
    /// Forbid non-zero `count` (e.g. assemblies that use `quantity`).
    #[serde(default)]
    pub forbid_count: bool,
    /// Reject this kind when it appears as an external CAD node (only synthetic nodes allowed).
    #[serde(default)]
    pub disallowed_as_external: bool,
}

/// Structure- and drawing-level BOM validation toggles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StructureValidationConfig {
    /// Allow a root assembly/weldment BOM with zero child items (`BOM_CONTAINS_NO_ITEMS`).
    pub allow_empty: bool,
    /// Require the root node to have a non-empty part number (`BOM_HAS_NO_NUMBER`).
    pub require_root_number: bool,
    /// Emit an error diagnostic when a circular reference is encountered (`BOM_IS_CIRCULAR`).
    pub detect_circular: bool,
    /// When starting from a `.SLDDRW`, check every view references an existing model and configuration.
    pub check_drawing_views: bool,
}

impl Default for StructureValidationConfig {
    fn default() -> Self {
        Self {
            allow_empty: true,
            require_root_number: true,
            detect_circular: true,
            check_drawing_views: true,
        }
    }
}

/// Enforces a specific SolidWorks configuration when a part has a given kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigEnforcement {
    /// Kind tag (e.g. `"SC"`).
    pub kind: String,
    /// Configuration name to select (e.g. `"Standard<Wie geschweißt>"`).
    pub config_name: String,
}

/// Occurrence and kind exclusion filters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterConfig {
    /// Exclude suppressed assembly components.
    pub exclude_suppressed: bool,
    /// Exclude hidden assembly components.
    pub exclude_hidden: bool,
    /// Exclude components marked `Exclude from BOM`.
    pub exclude_from_bom: bool,
    /// Exclude embedded virtual components.
    pub exclude_virtual: bool,
    /// Exclude weldment cut-list items with `quantity == 0`.
    pub exclude_zero_count_cutlist: bool,
    /// Exclude any component whose resolved kind matches one of these tags (e.g. `NS`, `NZ`).
    pub exclude_kinds: Vec<String>,
}

impl Default for FilterConfig {
    fn default() -> Self {
        Self {
            exclude_suppressed: true,
            exclude_hidden: false,
            exclude_from_bom: true,
            exclude_virtual: true,
            exclude_zero_count_cutlist: true,
            exclude_kinds: vec!["NS".to_owned(), "NZ".to_owned()],
        }
    }
}

/// Maps a SolidWorks custom property name to a canonical BOM field name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyMapping {
    /// SolidWorks custom property name (e.g. `"Teilenummer"`).
    pub property: String,
    /// Canonical BOM field name (e.g. `"number"`, `"kind"`, `"material_number"`, `"dim1"`, `"dim2"`).
    pub field: String,
}

/// Declarative validation rule evaluated on every BOM node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationRuleConfig {
    /// Rule identifier for diagnostics.
    pub name: String,
    /// Canonical field name to validate (`"kind"`, `"number"`, etc.).
    pub field: String,
    /// Optional whitelist of kinds this rule applies to (empty means all kinds).
    #[serde(default)]
    pub for_kinds: Vec<String>,
    /// Kinds exempt from this validation rule.
    #[serde(default)]
    pub not_for_kinds: Vec<String>,
    /// Require the field value to be non-empty.
    #[serde(default)]
    pub not_empty: bool,
    /// Require the field value to appear in `known_kinds`.
    #[serde(default)]
    pub is_known_kind: bool,
    /// Require the field value to contain only ASCII digits (or hyphens when non-empty).
    #[serde(default)]
    pub digits_only: bool,
    /// Optional set of allowed literal values (case-insensitive when non-empty).
    #[serde(default)]
    pub allowed_values: Vec<String>,
    /// Optional minimum character length.
    #[serde(default)]
    pub min_len: Option<usize>,
    /// Optional maximum character length.
    #[serde(default)]
    pub max_len: Option<usize>,
    /// Diagnostic severity (`"error"` or `"warning"`, defaults to `"error"`).
    #[serde(default = "default_error_severity")]
    pub severity: DiagnosticSeverity,
    /// Optional custom error message template.
    #[serde(default)]
    pub message: Option<String>,
}

const fn default_error_severity() -> DiagnosticSeverity {
    DiagnosticSeverity::Error
}

/// Prefix replacement rule for mapping Windows SolidWorks paths to host paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSubstitution {
    /// Windows path prefix to match (case-insensitive, `\` or `/`).
    pub windows_prefix: String,
    /// Host-filesystem replacement prefix.
    pub local_prefix: String,
}

/// Strategy used to aggregate identical assembly component instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggregationMode {
    /// Group instances with identical mapped `number` (ERP mode).
    #[default]
    ByNumber,
    /// Group instances by `(resolved_path | windows_path, configuration)` (`libopenbom` mode).
    ByPathAndConfig,
}

/// Strategy used when the BOM entry point is a `.SLDDRW` drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrawingMode {
    /// Require a single unique model/configuration on the active sheet (standard single-model mode).
    #[default]
    SingleModel,
    /// Collect all unique `(model, configuration)` pairs across all sheets under a drawing root.
    MultiModel,
}

/// Top-level TOML configuration for BOM generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BomConfig {
    /// Optional maximum recursion depth (`0` = root only, `1` = direct children, `None` = unlimited).
    pub max_depth: Option<usize>,
    /// Optional explicit root configuration name override.
    pub configuration_name: Option<String>,
    /// Whether weldment cut-list items are expanded as child nodes (default: `true`).
    pub expand_cut_lists: bool,
    /// Component instance aggregation strategy.
    pub aggregation_mode: AggregationMode,
    /// Entry-point handling strategy for `.SLDDRW` drawing files.
    pub drawing_mode: DrawingMode,
    /// Ordered Windows-to-host path prefix substitution rules.
    pub path_substitutions: Vec<PathSubstitution>,
    /// Known component kinds and transformation/validation rules.
    pub known_kinds: Vec<KindRule>,
    /// Configuration enforcement rules by kind.
    pub enforce_configuration_for_kind: Vec<ConfigEnforcement>,
    /// Occurrence and kind exclusion filters.
    pub filter: FilterConfig,
    /// Structure- and drawing-level validation settings.
    pub structure_validations: StructureValidationConfig,
    /// Property-to-canonical-field mappings.
    pub mapping: Vec<PropertyMapping>,
    /// Post-build field validation rules.
    pub validations: Vec<ValidationRuleConfig>,
}

impl Default for BomConfig {
    fn default() -> Self {
        Self::default_erp()
    }
}

impl BomConfig {
    /// Loads a [`BomConfig`] from a TOML string (ignoring unknown keys for forward compatibility).
    ///
    /// # Errors
    /// Returns [`BomError::TomlParse`] if the TOML syntax or schema is invalid.
    pub fn from_toml_str(toml_str: &str) -> Result<Self> {
        Ok(toml::from_str(toml_str)?)
    }

    /// Loads a [`BomConfig`] from a TOML string, rejecting any unknown top-level keys.
    ///
    /// # Errors
    /// Returns [`BomError::TomlParse`] if the TOML syntax is invalid, or
    /// [`BomError::InvalidEntry`] if unknown top-level keys are present.
    pub fn from_toml_str_strict(toml_str: &str) -> Result<Self> {
        let unknown = Self::unknown_toml_keys(toml_str)?;
        if !unknown.is_empty() {
            return Err(BomError::InvalidEntry {
                reason: format!("unknown BOM config TOML key(s): {}", unknown.join(", ")),
            });
        }
        Self::from_toml_str(toml_str)
    }

    /// Returns any unrecognised top-level keys present in a BOM TOML string.
    ///
    /// # Errors
    /// Returns [`BomError::TomlParse`] if the TOML syntax is invalid.
    pub fn unknown_toml_keys(toml_str: &str) -> Result<Vec<String>> {
        const KNOWN_TOP_KEYS: [&str; 12] = [
            "max_depth",
            "configuration_name",
            "expand_cut_lists",
            "aggregation_mode",
            "drawing_mode",
            "path_substitutions",
            "known_kinds",
            "enforce_configuration_for_kind",
            "filter",
            "structure_validations",
            "mapping",
            "validations",
        ];
        let table: toml::Table = toml::from_str(toml_str)?;
        let mut unknown: Vec<String> = table
            .keys()
            .filter(|k| !KNOWN_TOP_KEYS.contains(&k.as_str()))
            .cloned()
            .collect();
        unknown.sort();
        Ok(unknown)
    }

    /// Loads a [`BomConfig`] from a TOML file on disk.
    ///
    /// # Errors
    /// Returns [`BomError::Io`] if reading fails or [`BomError::TomlParse`] if parsing fails.
    pub fn from_toml_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let content = std::fs::read_to_string(path).map_err(|source| BomError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&content)
    }

    /// Loads a [`BomConfig`] from a TOML file on disk, rejecting unknown top-level keys.
    ///
    /// # Errors
    /// Returns [`BomError::Io`], [`BomError::TomlParse`], or [`BomError::InvalidEntry`].
    pub fn from_toml_file_strict(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let content = std::fs::read_to_string(path).map_err(|source| BomError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str_strict(&content)
    }

    /// Returns the default ERP BOM rule set.
    #[must_use]
    pub fn default_erp() -> Self {
        Self {
            max_depth: None,
            configuration_name: None,
            expand_cut_lists: true,
            aggregation_mode: AggregationMode::ByNumber,
            drawing_mode: DrawingMode::SingleModel,
            path_substitutions: Vec::new(),
            known_kinds: default_known_kinds(),
            enforce_configuration_for_kind: vec![ConfigEnforcement {
                kind: "SC".to_owned(),
                config_name: "Standard<Wie geschweißt>".to_owned(),
            }],
            filter: FilterConfig::default(),
            structure_validations: StructureValidationConfig::default(),
            mapping: default_property_mappings(),
            validations: vec![
                ValidationRuleConfig {
                    name: "kind_valid".to_owned(),
                    field: "kind".to_owned(),
                    for_kinds: Vec::new(),
                    not_for_kinds: Vec::new(),
                    not_empty: true,
                    is_known_kind: true,
                    digits_only: false,
                    allowed_values: Vec::new(),
                    min_len: None,
                    max_len: None,
                    severity: DiagnosticSeverity::Error,
                    message: None,
                },
                ValidationRuleConfig {
                    name: "number_present".to_owned(),
                    field: "number".to_owned(),
                    for_kinds: Vec::new(),
                    not_for_kinds: vec!["NS".to_owned(), "NZ".to_owned()],
                    not_empty: true,
                    is_known_kind: false,
                    digits_only: false,
                    allowed_values: Vec::new(),
                    min_len: None,
                    max_len: None,
                    severity: DiagnosticSeverity::Error,
                    message: None,
                },
            ],
        }
    }

    /// Looks up a [`KindRule`] by kind name (case-insensitively).
    #[must_use]
    pub fn kind_rule(&self, kind: &str) -> Option<&KindRule> {
        self.known_kinds
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(kind))
    }

    /// Returns `true` iff `kind` is listed in `filter.exclude_kinds`.
    #[must_use]
    pub fn is_excluded_kind(&self, kind: &str) -> bool {
        self.filter
            .exclude_kinds
            .iter()
            .any(|k| k.eq_ignore_ascii_case(kind))
    }
}

fn default_known_kinds() -> Vec<KindRule> {
    let simple = |name: &str| KindRule {
        name: name.to_owned(),
        ..KindRule::default()
    };
    vec![
        KindRule {
            name: "BG".to_owned(),
            require_quantity: true,
            forbidden_fields: vec![
                "material_number".to_owned(),
                "dim1".to_owned(),
                "dim2".to_owned(),
            ],
            ..KindRule::default()
        },
        KindRule {
            name: "FT".to_owned(),
            synthesize_material_child: Some("MS".to_owned()),
            require_quantity: true,
            ..KindRule::default()
        },
        simple("KT"),
        KindRule {
            name: "KG".to_owned(),
            remove_children: true,
            convert_to: Some("KT".to_owned()),
            ..KindRule::default()
        },
        simple("SC"),
        KindRule {
            name: "MT".to_owned(),
            require_count: true,
            ..KindRule::default()
        },
        KindRule {
            name: "MS".to_owned(),
            disallowed_as_external: true,
            ..KindRule::default()
        },
        simple("NS"),
        simple("NZ"),
        simple("BL"),
        simple("MK"),
    ]
}

fn default_property_mappings() -> Vec<PropertyMapping> {
    const PAIRS: [(&str, &str); 12] = [
        ("Teilenummer", "number"),
        ("Zeichnungsnummer", "drawing_number"),
        ("MaterialNr", "material_number"),
        ("Dim1", "dim1"),
        ("Dim2", "dim2"),
        ("Description", "description"),
        ("Description2", "description2"),
        ("Art", "kind"),
        ("Kostenstelle", "cost_centre"),
        ("Kunde", "customer"),
        ("Revision", "revision"),
        ("Status", "status"),
    ];
    PAIRS
        .iter()
        .map(|&(property, field)| PropertyMapping {
            property: property.to_owned(),
            field: field.to_owned(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_toml_bom_config() {
        let toml_text = r#"
[[known_kinds]]
name = "KG"
remove_children = true
convert_to = "KT"

[[enforce_configuration_for_kind]]
kind = "SC"
config_name = "Default<As Welded>"

[filter]
exclude_suppressed = true
exclude_kinds = ["NS"]

[[mapping]]
property = "PartNo"
field = "number"
"#;
        let cfg = BomConfig::from_toml_str(toml_text).unwrap();
        let kg = cfg.kind_rule("kg").unwrap();
        assert!(kg.remove_children);
        assert_eq!(kg.convert_to.as_deref(), Some("KT"));
        assert!(cfg.is_excluded_kind("NS"));
        assert!(!cfg.is_excluded_kind("BG"));
        assert_eq!(cfg.mapping.len(), 1);
        assert_eq!(cfg.mapping[0].property, "PartNo");
        assert!(BomConfig::from_toml_str_strict(toml_text).is_ok());

        let with_typo = "expand_cutlist = false\nmax_depth = 2\n";
        assert_eq!(
            BomConfig::unknown_toml_keys(with_typo).unwrap(),
            vec!["expand_cutlist".to_owned()]
        );
        assert!(BomConfig::from_toml_str_strict(with_typo).is_err());
    }
}
