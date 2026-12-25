# openswx-rs

[![CI](https://github.com/schwitters/openswx-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/schwitters/openswx-rs/actions/workflows/ci.yml)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![unsafe forbidden](https://img.shields.io/badge/unsafe-forbidden-success.svg)](https://github.com/rust-secure-code/safety-dance/)

A pure-Rust, cross-platform replacement for the **SolidWorks DocumentManager** (`swdocumentmgr.dll`) with zero `unsafe` code (`#![forbid(unsafe_code)]`).

`openswx-rs` reads and modifies SolidWorks parts (`.SLDPRT`), assemblies (`.SLDASM`), and drawings (`.SLDDRW`) directly on Linux and Windows — without requiring a SolidWorks installation or license key — and includes a TOML-configurable Bill of Materials (BOM) generator and a full-featured CLI.

---

## Features

- **Modern (2015+) Read & Write:** Parses and rebuilds SolidWorks 2015+ chunk containers while preserving original outer headers, signature tokens, timestamps, and stream integrity (verified against `swdocumentmgr.dll`).
- **Legacy (Pre-2015) OLE2/CFB Read:** Supports CFB v3/v4 compound files, `__Zip`/`__ZLB` compressed streams, and binary Microsoft OLE Property Sets (OLEPS) for `SummaryInformation`, `DocumentSummaryInformation`, `ISolidWorksInformation`, and `Config-N-Properties`.
- **Custom Properties (Global & Per-Configuration):** Read, insert, update, and remove typed custom properties (`Text`, `Integer`, `Float`, `Bool`, `Date`) while preserving SolidWorks formulas (`pid + 0x01000000`) and XML dictionary entries.
- **Weldment Cut-Lists:** Read and edit cut-list item properties (`docProps/Config-N-Cutlist-Properties.xml`) using SolidWorks' `ModifiedByAPI="TRUE"` / `AddedByAPI="TRUE"` conventions.
- **External Reference Replacement:** Replace the path of a referenced part or assembly in `Header2` and `SwDocMgrTempStorage/ReplaceRef`, like the SolidWorks Document Manager, and in the XML and binary streams with copies of the path. The old path must be a reference of the document (full path, or file name if unique); the new one must be an absolute Windows path with the same extension and at most 254 characters.
- **3rd-Party Streams & Storage Stores:** Read, create, update, and remove `ThirdPty/<name>` streams and the OLE2/CFB storages in `ThirdPtyStore/ThirdPtySTGStore`, compatible with SolidWorks and the Document Manager. Stores of other add-ins are kept unchanged. Names in stores ignore case and may contain Latin-1 letters.
- **Rich Metadata & Previews:** Configurations (including derived parent indices), mass properties (volume, area, mass, CoG, inertia), linear length units, assembly bounding boxes, PNG/BMP thumbnails, assembly transforms, and virtual components.
- **Embedded Parasolid Stream Export:** Extracts raw inflated Parasolid (`PS\0\0`) streams without requiring a B-rep kernel.
- **2D Drawing Geometry & SVG Export:** Reads cached drawing sheet views, display lists, tables, dimensions, balloons, and exports sheets to SVG.
- **Configurable BOM Engine (`openswx-bom`):** Resolves `.SLDDRW`, `.SLDASM`, and `.SLDPRT` hierarchies into aggregated, validated Bills of Materials driven by TOML rules.

---

## Workspace Layout

| Crate / Directory | Description |
|---|---|
| [`crates/openswx`](crates/openswx) | Core pure-Rust library for reading/editing SolidWorks files, inspecting containers, extracting Parasolid streams, and exporting 2D drawing SVGs. |
| [`crates/openswx-bom`](crates/openswx-bom) | Configurable Bill of Materials (BOM) generator and validator with TOML rules (`bom-rules.example.toml`). |
| [`crates/openswx-cli`](crates/openswx-cli) | Command-line tool (`openswx`) built with `clap` and `serde_json`. |
| [`testdata-runner`](testdata-runner) | Standalone corpus test project (separate workspace) for running regression tests against local SolidWorks files in `./testdata`. |

---

## Building

Requires **Rust 1.88+** (Edition 2024).

```bash
# Build all workspace crates and the `openswx` CLI
cargo build --release

# Run all workspace tests
cargo test --workspace

# Cross-compile `openswx.exe` for Windows (with mingw-w64 installed)
cargo build --release -p openswx-cli --target x86_64-pc-windows-gnu
```

The compiled CLI binary is placed at `target/release/openswx` (or `target/x86_64-pc-windows-gnu/release/openswx.exe`).

---

## CLI Tutorial

All examples below assume `openswx` is in your `PATH` (or replace `openswx` with `cargo run -p openswx-cli --`).

### 1. Dump All Document Metadata as JSON

```bash
# Pretty-printed JSON dump (works on .SLDPRT, .SLDASM, and .SLDDRW)
openswx dump bracket.SLDPRT

# Compact single-line JSON (useful for piping to jq or scripts)
openswx dump assembly.SLDASM --compact
```

Raw thumbnail byte arrays are omitted from the JSON and reported as `preview_png_bytes` and `preview_bmp_bytes`.

### 2. List Configurations

```bash
openswx configs list weldment.SLDPRT
```

Example output:

```text
[0] Standard<Wie bearbeitet> (props=23, cutlist=4, components=0)
[1] Standard<Wie geschweißt> (props=23, cutlist=4, components=0, derived_from=0)
```

Add `--json` for machine-readable output:

```bash
openswx configs list weldment.SLDPRT --json
```

### 3. Read and Edit Custom Properties

```bash
# List global file properties
openswx props list bracket.SLDPRT --json

# List properties for configuration index 0
openswx props list bracket.SLDPRT --config 0

# Set a global text property, writing to a new file (-o)
openswx props set bracket.SLDPRT PartNumber "PN-10042" -o bracket_edited.SLDPRT

# Set a typed configuration-specific property in place (omit -o)
openswx props set bracket_edited.SLDPRT Weight "4.75" --config 0 --type float
openswx props set bracket_edited.SLDPRT Approved "true" --type bool

# Supported --type values: text (default), int, float, bool, date

# Remove a property
openswx props remove bracket_edited.SLDPRT Approved
openswx props remove bracket_edited.SLDPRT Weight --config 0
```

### 4. Read and Edit Weldment Cut-Lists

```bash
# List cut-list items and their properties for configuration 0
openswx cutlist list weldment.SLDPRT --config 0

# Update an existing property or add a new one on a specific cut-list item
openswx cutlist set weldment.SLDPRT "Profil-Rohr, S355J2H<1>" Teilenummer "778-080-9999" -o weldment_edited.SLDPRT
openswx cutlist set weldment_edited.SLDPRT "Profil-Rohr, S355J2H<1>" Coating "Galvanized"

# Remove a cut-list property
openswx cutlist remove weldment_edited.SLDPRT "Profil-Rohr, S355J2H<1>" Coating
```

### 5. Inspect and Replace External References

```bash
# List all referenced documents (--json also lists former paths from ReplaceRef)
openswx refs list top_assembly.SLDASM --json

# Replace the path of a referenced document (fails if there is no such reference)
openswx refs replace top_assembly.SLDASM \
  'C:\OldVault\Bolt.SLDPRT' \
  'D:\NewVault\Bolt_RevB.SLDPRT' \
  -o top_assembly_updated.SLDASM \
  --json
```

### 6. Generate & Validate a Bill of Materials (BOM)

```bash
# Generate an ASCII BOM tree using the built-in default rules
openswx bom weldment.SLDPRT

# Use a custom TOML rules file, search directories, config override, and optional depth limit
openswx bom top_assembly.SLDASM \
  --rules crates/openswx-bom/bom-rules.example.toml \
  --search-dir ./parts \
  --search-dir ./standard-components \
  --config Default \
  --max-depth 2

# Output the complete BOM tree and validation diagnostics as JSON
openswx bom drawing.SLDDRW --rules my-rules.toml --json
```

Example ASCII tree output:

```text
[SC] 004-998-2001 (004-998-2001) qty=1
|-- [MT] 778-080-0405 (Profil-Rohr, S355J2H DIN EN 10025-2<1>) count=1 dim1=150
|-- [MT] 778-080-0405 (Profil-Rohr, S355J2H DIN EN 10025-2<2>) count=1 dim1=100
|-- [MT] 770-030-0050 (Zuschnittslistenelement1) count=1 dim1=20
`-- [FT] 004-998-2000 (Test SWX 2022<1>) qty=1 dim1=1
```

---

## Rust Library Tutorial

Add `openswx` (and optionally `openswx-bom`) to your `Cargo.toml`:

```toml
[dependencies]
openswx = { path = "crates/openswx", features = ["serde"] }
openswx-bom = { path = "crates/openswx-bom" }
```

### Reading Document Metadata

```rust
use std::path::Path;
use openswx::SwxDocument;

fn main() -> openswx::Result<()> {
    let doc = SwxDocument::open(Path::new("bracket.SLDPRT"))?;

    println!("Type: {:?}, Version: {}", doc.doc_type(), doc.version());
    println!("Length unit: {:?}", doc.length_unit());

    for (key, value) in doc.global_properties() {
        println!("  {key} = {value}");
    }

    for cfg in doc.configurations() {
        println!("Config [{}] {}", cfg.index, cfg.name);
        if let Some(mp) = cfg.mass_properties {
            println!("  Mass: {:.3} kg, Volume: {:.6} m^3", mp.mass, mp.volume);
        }
        for item in &cfg.cut_list {
            println!("  Cut-list: {} (qty={})", item.name, item.quantity);
        }
    }
    Ok(())
}
```

### Editing Properties, Cut-Lists, and References

```rust
use std::path::Path;
use openswx::{PropertyValue, SwxEditor};

fn main() -> openswx::Result<()> {
    let mut editor = SwxEditor::open(Path::new("weldment.SLDPRT"))?;

    // Global & configuration custom properties
    editor.set_global_property("PartNumber", "PN-4200")?;
    editor.set_configuration_property(0, "Revision", PropertyValue::Integer(2))?;

    // Weldment cut-list properties (applies to all configurations with the item)
    editor.set_cutlist_property(0, "Tube<1>", "Coating", "Powder-Coated")?;

    // External reference replacement (assemblies & drawings)
    let report = editor.replace_external_reference(
        r"C:\Old\Part.SLDPRT",
        r"D:\Vault\Part_Rev2.SLDPRT",
    )?;
    println!("Updated {} reference(s)", report.total());

    editor.save(Path::new("weldment_edited.SLDPRT"))?;
    Ok(())
}
```

### Extracting Embedded Parasolid Streams

```rust
use std::path::Path;
use openswx::{extract_parasolid_streams, inspect_container};

fn main() -> openswx::Result<()> {
    let inspection = inspect_container(Path::new("bracket.SLDPRT"))?;
    let extraction = extract_parasolid_streams(&inspection);

    for (i, payload) in extraction.payloads.iter().enumerate() {
        println!(
            "Stream #{i}: {} (config={:?}, {} bytes)",
            payload.source_stream,
            payload.configuration_index,
            payload.payload.data.len()
        );
        // `payload.payload.data` contains the raw inflated `PS\0\0` Parasolid stream
    }
    Ok(())
}
```

### Generating & Validating a BOM Programmatically

```rust
use std::path::{Path, PathBuf};
use openswx_bom::{BomConfig, FileSystemResolver, build_bom, format_bom_tree};

fn main() -> openswx_bom::Result<()> {
    let config = BomConfig::from_toml_file(Path::new("crates/openswx-bom/bom-rules.example.toml"))?;
    let mut resolver = FileSystemResolver::new(vec![PathBuf::from("./parts")]);

    let result = build_bom(Path::new("top_assembly.SLDASM"), &config, &mut resolver)?;
    println!("{}", format_bom_tree(&result.root));

    for diag in &result.diagnostics {
        eprintln!("[{:?}] {}: {}", diag.severity, diag.code, diag.message);
    }
    Ok(())
}
```

---

## TOML BOM Rules Reference

For the complete field-by-field reference (all sections, types, defaults, reserved vs. custom field names, diagnostic codes, and profile recipes), see [`doc/bom-rules.md`](doc/bom-rules.md) and the working example [`crates/openswx-bom/bom-rules.example.toml`](crates/openswx-bom/bom-rules.example.toml).

```toml
# Structure- and drawing-level checks
[structure_validations]
allow_empty = false            # Flag BOMs with zero children (`bom_contains_no_items`)
require_root_number = true     # Flag root node without a part number (`bom_has_no_number`)
detect_circular = true         # Flag circular assembly references (`bom_is_circular`)
check_drawing_views = true     # Verify drawing views resolve to existing (model, config)

# Known component kinds, transformations, and per-kind field matrix
[[known_kinds]]
name = "BG"
require_quantity = true
forbidden_fields = ["material_number", "dim1", "dim2"]

[[known_kinds]]
name = "FT"
synthesize_material_child = "MS"   # Automatically attach synthetic `Materialsatz` child
require_quantity = true
required_fields = ["number", "material_number"]

[[known_kinds]]
name = "KG"
remove_children = true             # Prune sub-components of purchased assemblies
convert_to = "KT"                  # Convert KG -> KT

[[known_kinds]]
name = "MT"
require_count = true
required_fields = ["dim1"]

[[known_kinds]]
name = "MS"
disallowed_as_external = true      # Reject MS unless synthesized by a rule

# Enforce a specific SolidWorks configuration for parts of a given kind
[[enforce_configuration_for_kind]]
kind = "SC"
config_name = "Standard<Wie geschweißt>"

# Occurrence and kind exclusion filters
[filter]
exclude_suppressed = true
exclude_hidden = false
exclude_from_bom = true
exclude_virtual = true
exclude_zero_count_cutlist = true
exclude_kinds = ["NS", "NZ"]

# Map SolidWorks custom property names to canonical BOM fields
[[mapping]]
property = "Teilenummer"
field = "number"

[[mapping]]
property = "Art"
field = "kind"

# Field-level validation rules
[[validations]]
name = "number_present"
field = "number"
not_for_kinds = ["NS", "NZ"]
not_empty = true
# Optional: for_kinds = [...], digits_only = true, allowed_values = [...], min_len = 3, max_len = 32
severity = "error"                 # "error" or "warning"
message = "Part number is required"
```

---

## Supported Formats & Scope

| Container Format | Read | Write / Patch | Notes |
|---|---|---|---|
| **SolidWorks 2015+ (Modern Chunk Container)** | Yes | Yes | Verified with `swdocumentmgr.dll` for global/config custom properties, cut-lists, and assemblies. |
| **SolidWorks Pre-2015 (Legacy OLE2 / CFB v3 & v4)** | Yes | No | Supports `__Zip`/`__ZLB` streams and binary OLEPS property sets. |
| **ZIP/OPC (3DExperience)** | No | No | Explicitly rejected with `Error::UnsupportedFormat`. |

> **Note:** Testing and verification have primarily been performed against **SolidWorks 2025** files (alongside a selection of older SolidWorks 2015+ and legacy OLE2 files). Feedback and bug reports for other SolidWorks versions are welcome.

---

## Development & Verification

```bash
# Check formatting
cargo fmt --check

# Strict Clippy lints across all targets
cargo clippy --workspace --all-targets -- -D warnings

# Run all unit and integration tests
cargo test --workspace

# Optional: run the standalone corpus test runner against local files in ./testdata
cargo run --release --manifest-path testdata-runner/Cargo.toml -- testdata
cargo test --release --manifest-path testdata-runner/Cargo.toml
```

---

## Acknowledgments

Special thanks to the **[cadmpeg](https://github.com/cadmpeg/cadmpeg)** project and its contributors for their pioneering open-source research into SolidWorks container formats, metadata streams, and binary structures, which provided invaluable insights and inspiration for `openswx-rs`.

---

## Disclaimer

`openswx-rs` is an independent open-source interoperability project and is **not** affiliated with, sponsored by, or endorsed by Dassault Systèmes SolidWorks Corporation. SOLIDWORKS and Parasolid are registered trademarks of their respective owners.

---

## License

Dual-licensed under either of:

- **[MIT License](LICENSE-MIT)**
- **[Apache License, Version 2.0](LICENSE-APACHE)**

at your option.
