# TOML BOM Rules Reference (`openswx-bom`)

This document describes every configuration key supported by [`BomConfig`](../crates/openswx-bom/src/config.rs) when running `openswx bom --rules <file.toml>` or loading a configuration with `BomConfig::from_toml_file`.

All keys are **optional**. Any omitted key falls back to its documented default (matching the built-in standard ERP profile).

---

## 1. Top-Level Options

| Key | Type | Default | Description |
|---|---|---|---|
| `max_depth` | `integer` (optional) | omitted (unlimited) | Maximum recursion depth when expanding assemblies. `0` = root node only, `1` = root + direct children, `2` = two levels, etc. Can be overridden on the CLI via `--max-depth`. |
| `configuration_name` | `string` (optional) | omitted | Explicit root configuration name to activate on parts and assemblies. Overrides `enforce_configuration_for_kind` when set. Can be overridden on the CLI via `--config`. |
| `expand_cut_lists` | `bool` | `true` | Expand weldment cut-list items (`docProps/Config-N-Cutlist-Properties.xml`) as child nodes of parts. Can be disabled on the CLI via `--no-cutlists`. |
| `aggregation_mode` | `string` | `"by_number"` | How identical assembly component instances under the same parent are merged into one BOM row (`quantity += 1`). See below. |
| `drawing_mode` | `string` | `"single_model"` | How `.SLDDRW` entry files are resolved. See below. |

### `aggregation_mode` Values

- `"by_number"` *(default)*: Groups assembly children that share the same non-empty mapped `number` field. Components without a `number` are not merged, except instances of the same missing document.
- `"by_path_and_config"`: Groups assembly children by `(resolved_path | windows_path, configuration)` (case-insensitive). Works even when parts have no part numbers and keeps different configurations of the same `.SLDPRT` separate (e.g. `Screw.SLDPRT` in `M8x20` vs `M8x30`).

In both modes, suppressed instances and instances marked "exclude from BOM" get their own rows (`is_suppressed`, `exclude_from_bom`) if the filters keep them.

### `drawing_mode` Values

- `"single_model"` *(default)*: Inspects the first sheet of the `.SLDDRW`, normalizes derived configuration names (stripping `<...>`), and requires a single unique model/configuration. Returns `BomError::AmbiguousDrawingConfig` if conflicting configurations appear on the sheet. The resolved part or assembly becomes the BOM root.
- `"multi_model"`: Creates a `DRW` root node and attaches every unique `(referenced_document, referenced_configuration)` pair across all sheets as a child node (or a `[MISSING]` placeholder with a diagnostic if unresolved).

---

## 2. `[[path_substitutions]]`

Ordered prefix-replacement rules mapping Windows paths stored inside SolidWorks files to host-filesystem paths (e.g. on Linux/NAS).

| Key | Type | Required | Description |
|---|---|---|---|
| `windows_prefix` | `string` | yes | Windows path prefix to match (case-insensitive; `\` and `/` are normalized; trailing separator optional). |
| `local_prefix` | `string` | yes | Host-filesystem replacement prefix. |

**Resolution order in `FileSystemResolver`:**
1. Exact path on host filesystem (if it exists).
2. `[[path_substitutions]]` evaluated in order (exact match first, then component-wise case-insensitive directory walk).
3. Same directory as the referencing parent document (filename match, case-insensitive).
4. `--search-dir` directories (recursive filename search up to depth 6, case-insensitive).

```toml
[[path_substitutions]]
windows_prefix = 'C:\Engineering\Parts\'
local_prefix = "/mnt/nas/engineering/parts/"

[[path_substitutions]]
windows_prefix = '\\fileserver\cad\standard\'
local_prefix = "/mnt/cad/standard/"
```

---

## 3. `[structure_validations]`

Structure- and drawing-level validation checks applied across the BOM tree.

| Key | Type | Default | Diagnostic Code | Description |
|---|---|---|---|---|
| `allow_empty` | `bool` | `true` (`false` in example TOML) | `bom_contains_no_items` | When `false`, emits an error if the root node has zero children. |
| `require_root_number` | `bool` | `true` | `bom_has_no_number` | When `true`, emits an error if the root node's `number` is empty. |
| `detect_circular` | `bool` | `true` | `bom_is_circular` | When `true`, emits an error whenever a circular assembly reference is detected and broken. |
| `check_drawing_views` | `bool` | `true` | `broken_view_reference`, `broken_view_configuration` | When starting from a `.SLDDRW`, verifies that every view across all sheets references an existing model file and configuration. |

---

## 4. `[[known_kinds]]`

Defines known component kinds (e.g. `BG`, `FT`, `KT`, `KG`, `SC`, `MT`, `MS`, `NS`, `NZ`), their tree transformations, and per-kind required/forbidden field rules. Matching on `name` is case-insensitive.

| Key | Type | Default | Description |
|---|---|---|---|
| `name` | `string` | *(required)* | Kind identifier (e.g. `"BG"`, `"FT"`, `"KG"`, `"MT"`, `"MS"`). |
| `remove_children` | `bool` | `false` | Prunes all child components/cut-lists of nodes with this kind (e.g. purchased assemblies `KG`). |
| `convert_to` | `string` (optional) | omitted | Rewrites `node.kind` to this value (e.g. `KG` -> `KT`). Applied before recursion and validation. |
| `synthesize_material_child` | `string` (optional) | omitted | Attaches a synthetic child node named `"Materialsatz"` with this kind (e.g. `FT` -> `MS`), copying `material_number`, `dim1`, and `dim2` to the child and setting `dim1 = 0.0, dim2 = 0.0` on the parent. |
| `required_fields` | `string[]` | `[]` | Canonical field names that must be non-empty (or non-zero for `dim1`/`dim2`). Emits `bomitem_<field>_not_set`. |
| `forbidden_fields` | `string[]` | `[]` | Canonical field names that must be empty/absent (or `0.0` for `dim1`/`dim2`). Emits `bomitem_<field>_not_allowed`. |
| `require_quantity` | `bool` | `false` | Require `quantity > 0`. Emits `bomitem_amount_not_set`. |
| `forbid_quantity` | `bool` | `false` | Forbid `quantity > 0`. Emits `bomitem_amount_not_allowed`. |
| `require_count` | `bool` | `false` | Require `count > 0`. Emits `bomitem_count_not_set`. |
| `forbid_count` | `bool` | `false` | Forbid `count > 0`. Emits `bomitem_count_not_allowed`. |
| `disallowed_as_external` | `bool` | `false` | Rejects this kind on non-synthesized nodes (allows synthetic nodes created by `synthesize_material_child`). Emits `kind_disallowed_external`. |

---

## 5. `[[enforce_configuration_for_kind]]`

Forces a specific SolidWorks configuration when a `.SLDPRT` root has a matching `kind` (unless `configuration_name` is explicitly set). If the enforced configuration does not exist in the part, `build_bom` returns `BomError::ConfigNotFound`.

| Key | Type | Required | Description |
|---|---|---|---|
| `kind` | `string` | yes | Kind tag to match (case-insensitive), e.g. `"SC"`. |
| `config_name` | `string` | yes | Configuration name to select, e.g. `"Standard<Wie geschweißt>"`. |

---

## 6. `[filter]`

Controls which assembly components, cut-list items, and kinds are excluded during BOM construction.

| Key | Type | Default | Description |
|---|---|---|---|
| `exclude_suppressed` | `bool` | `true` | Skip suppressed assembly components (`is_suppressed == true`). |
| `exclude_hidden` | `bool` | `false` | Skip hidden assembly components (`is_hidden == true`). |
| `exclude_from_bom` | `bool` | `true` | Skip components marked "Exclude from BOM" (`exclude_from_bom == true`). |
| `exclude_virtual` | `bool` | `true` | Skip embedded virtual components (`is_virtual == true`). |
| `exclude_zero_count_cutlist` | `bool` | `true` | Skip weldment cut-list items whose `quantity <= 0`. |
| `exclude_kinds` | `string[]` | `["NS", "NZ"]` | Skip any child node whose resolved `kind` matches one of these tags (case-insensitive). |

---

## 7. `[[mapping]]` (SolidWorks Properties -> Canonical Fields)

Maps SolidWorks custom property names (from global properties, configuration overrides, and cut-list items) into canonical BOM fields. Configuration properties override global file properties of the same name.

| Key | Type | Required | Description |
|---|---|---|---|
| `property` | `string` | yes | Exact SolidWorks custom property name (e.g. `"Teilenummer"`, `"PartNo"`, `"Art"`). Completely customizable. |
| `field` | `string` | yes | Target canonical field name in `BomNode`. |

### Reserved vs. Custom `field` Names

You can freely rename `property` to whatever custom property names your SolidWorks templates use. On the `field` side, **five names are reserved** because they drive typed fields and built-in BOM logic:

| Reserved `field` | Bound `BomNode` Field | Built-in Role |
|---|---|---|
| `"number"` | `BomNode.number` (`String`) | Aggregation key in `by_number` mode, cut-list grouping, `require_root_number` check. |
| `"kind"` | `BomNode.kind` (`String`) | Selects `[[known_kinds]]`, `[[enforce_configuration_for_kind]]`, `exclude_kinds`, and validation scopes. Defaults to `"BG"` (assembly), `"KT"` (part), `"MT"` (cut-list item) when unmapped/empty. |
| `"material_number"` | `BomNode.material_number` (`Option<String>`) | Used as `number` of the synthesized material child (`synthesize_material_child`). |
| `"dim1"` | `BomNode.dim1` (`Option<f64>`) | Parsed numerically (`,` or `.` decimal separator); cut-list grouping key `(number, dim1, dim2)`, plus the item name if `number` is empty, and copied to synthesized material child. |
| `"dim2"` | `BomNode.dim2` (`Option<f64>`) | Second numeric dimension; same role as `dim1`. |

**Every other `field` name is completely free-form** (e.g. `"description"`, `"revision"`, `"customer"`, `"coating"`, `"erp_code"`). All mapped fields are stored in `BomNode.fields` (serialized in JSON) and can be referenced by `required_fields`, `forbidden_fields`, and `[[validations]]`.

---

## 8. `[[validations]]`

Field-level validation rules evaluated on every non-missing node in the BOM tree.

| Key | Type | Default | Description |
|---|---|---|---|
| `name` | `string` | *(required)* | Rule name; reported as `BomDiagnostic.code`. |
| `field` | `string` | *(required)* | Canonical field name (`"kind"`, `"number"`, `"material_number"`, or any custom mapped field in `BomNode.fields`). |
| `for_kinds` | `string[]` | `[]` | Whitelist of kinds this rule applies to. Empty = applies to all kinds. |
| `not_for_kinds` | `string[]` | `[]` | Blacklist of kinds exempt from this rule. |
| `not_empty` | `bool` | `false` | Fails if the trimmed field value is empty. |
| `is_known_kind` | `bool` | `false` | Fails if a non-empty value does not match any `[[known_kinds]]` entry. |
| `digits_only` | `bool` | `false` | Fails if a non-empty value contains characters other than ASCII digits (`0-9`) or hyphens (`-`). |
| `allowed_values` | `string[]` | `[]` | When non-empty, fails if a non-empty value does not match one of these values (case-insensitive). |
| `min_len` | `integer` (optional) | omitted | Fails if a non-empty value has fewer than `min_len` Unicode scalar characters. |
| `max_len` | `integer` (optional) | omitted | Fails if the value has more than `max_len` Unicode scalar characters. |
| `severity` | `string` | `"error"` | Diagnostic severity: `"error"` or `"warning"`. |
| `message` | `string` (optional) | omitted | Custom diagnostic message overriding the built-in default text. |

---

## 9. Built-in Diagnostic Codes

| Code | Severity | Trigger |
|---|---|---|
| `missing_reference` | `Error` | Referenced assembly component or drawing model file could not be found by the resolver, or a component has no document path. |
| `bom_has_no_number` | `Error` | `structure_validations.require_root_number = true` and root `number` is empty. |
| `bom_contains_no_items` | `Error` | `structure_validations.allow_empty = false` and root has no children. |
| `bom_is_circular` | `Error` | `structure_validations.detect_circular = true` and a reference cycle was detected. |
| `broken_view_reference` | `Error` | `structure_validations.check_drawing_views = true` and a drawing view's model file was not found. |
| `broken_view_configuration` | `Error` | `structure_validations.check_drawing_views = true` and a drawing view's configuration does not exist in the referenced model. |
| `kind_disallowed_external` | `Error` | A non-synthesized node has a kind with `disallowed_as_external = true`. |
| `bomitem_amount_not_set` / `_not_allowed` | `Error` | `require_quantity` / `forbid_quantity` violated on a kind rule. |
| `bomitem_count_not_set` / `_not_allowed` | `Error` | `require_count` / `forbid_count` violated on a kind rule. |
| `bomitem_<field>_not_set` / `_not_allowed` | `Error` | `required_fields` / `forbidden_fields` violated on a kind rule. |
| `<validation.name>` | `rule.severity` | Custom `[[validations]]` rule failed. |

---

## 10. Ready-to-Use Profiles

### Profile A: Standard ERP Profile (German Properties)
See [`crates/openswx-bom/bom-rules.example.toml`](../crates/openswx-bom/bom-rules.example.toml) — uses `aggregation_mode = "by_number"`, `drawing_mode = "single_model"`, `KG -> KT` pruning, `FT -> MS` material synthesis, `SC` configuration enforcement, and strict field/kind validations.

### Profile B: Generic CAD Profile (No Part Numbers Required, `libopenbom`-style)

```toml
aggregation_mode = "by_path_and_config"
drawing_mode = "multi_model"
expand_cut_lists = true

[structure_validations]
allow_empty = true
require_root_number = false
detect_circular = true
check_drawing_views = true

[filter]
exclude_suppressed = true
exclude_hidden = true
exclude_from_bom = true
exclude_virtual = false
exclude_zero_count_cutlist = true
exclude_kinds = []

[[path_substitutions]]
windows_prefix = 'C:\Projects\'
local_prefix = "/srv/cad/projects/"

[[mapping]]
property = "PartNo"
field = "number"

[[mapping]]
property = "Description"
field = "description"

[[mapping]]
property = "Material"
field = "material"
```
