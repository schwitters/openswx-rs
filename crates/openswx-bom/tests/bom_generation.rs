//! Integration tests for `openswx-bom` covering assembly aggregation,
//! `KG -> KT` pruning, `FT -> MS` material synthesis, weldment cutlists,
//! drawing entry resolution, and TOML configuration parsing.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;

use openswx::{Component, Configuration, CutListItem, Document, DocumentType, Sheet, SheetView};
use openswx_bom::{
    AggregationMode, BomConfig, BomError, DocumentResolver, DrawingMode, FileSystemResolver,
    InMemoryResolver, PathSubstitution, ResolveError, build_bom, build_bom_with_callback,
    format_bom_tree,
};

fn props(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn part_doc(pairs: &[(&str, &str)]) -> Document {
    Document {
        doc_type: DocumentType::Part,
        global_properties: props(pairs),
        configurations: vec![Configuration {
            name: "Default".to_owned(),
            ..Configuration::default()
        }],
        ..Document::default()
    }
}

fn comp(name: &str, path: &str, suppressed: bool) -> Component {
    Component {
        name: name.to_owned(),
        path: path.to_owned(),
        is_suppressed: suppressed,
        ..Component::default()
    }
}

fn build_sample_assembly_resolver() -> InMemoryResolver {
    let mut resolver = InMemoryResolver::default();
    resolver.insert(
        "Bolt.SLDPRT",
        part_doc(&[("Teilenummer", "900-001"), ("Art", "KT")]),
    );
    resolver.insert(
        "Plate.SLDPRT",
        part_doc(&[
            ("Teilenummer", "100-010"),
            ("Art", "FT"),
            ("MaterialNr", "770-040"),
            ("Dim1", "120"),
            ("Dim2", "40"),
        ]),
    );
    resolver.insert(
        "Motor.SLDASM",
        Document {
            doc_type: DocumentType::Assembly,
            global_properties: props(&[("Teilenummer", "500-KG"), ("Art", "KG")]),
            configurations: vec![Configuration {
                name: "Default".to_owned(),
                components: vec![comp("Bolt-Inner", r"C:\Parts\Bolt.SLDPRT", false)],
                ..Configuration::default()
            }],
            ..Document::default()
        },
    );
    resolver.insert(
        "Top.SLDASM",
        Document {
            doc_type: DocumentType::Assembly,
            global_properties: props(&[("Teilenummer", "001-TOP"), ("Art", "BG")]),
            configurations: vec![Configuration {
                name: "Default".to_owned(),
                components: vec![
                    comp("Bolt-1", r"C:\Parts\Bolt.SLDPRT", false),
                    comp("Bolt-2", r"C:\Parts\Bolt.SLDPRT", false),
                    comp("Bolt-Suppressed", r"C:\Parts\Bolt.SLDPRT", true),
                    comp("FT-1", r"C:\Parts\Plate.SLDPRT", false),
                    comp("KG-1", r"C:\Parts\Motor.SLDASM", false),
                ],
                ..Configuration::default()
            }],
            ..Document::default()
        },
    );
    resolver
}

#[test]
fn assembly_aggregates_duplicates_prunes_kg_and_synthesizes_ms() {
    let mut resolver = build_sample_assembly_resolver();
    let result = build_bom(
        Path::new("Top.SLDASM"),
        &BomConfig::default(),
        &mut resolver,
    )
    .expect("bom");

    assert_eq!(result.root.number, "001-TOP");
    assert_eq!(result.root.children.len(), 3);
    assert_eq!(result.root.children[0].number, "900-001");
    assert_eq!(result.root.children[0].quantity, 2);

    let ft_node = &result.root.children[1];
    assert_eq!(ft_node.kind, "FT");
    assert_eq!(ft_node.dim1, Some(0.0));
    assert_eq!(ft_node.children.len(), 1);
    assert_eq!(ft_node.children[0].kind, "MS");
    assert_eq!(ft_node.children[0].number, "770-040");
    assert_eq!(ft_node.children[0].dim1, Some(120.0));

    let kg_node = &result.root.children[2];
    assert_eq!(kg_node.kind, "KT");
    assert!(kg_node.children.is_empty());

    let tree = format_bom_tree(&result.root);
    assert!(tree.contains("[MS] 770-040"));
}

#[test]
fn weldment_enforces_config_and_aggregates_cutlist_by_number_and_dims() {
    let mut resolver = InMemoryResolver::default();
    let weldment = Document {
        doc_type: DocumentType::Part,
        global_properties: props(&[("Teilenummer", "004-998"), ("Art", "SC")]),
        configurations: vec![
            Configuration {
                index: 0,
                name: "Standard<Wie bearbeitet>".to_owned(),
                ..Configuration::default()
            },
            Configuration {
                index: 1,
                name: "Standard<Wie geschweißt>".to_owned(),
                cut_list: vec![
                    CutListItem {
                        name: "Tube<1>".to_owned(),
                        quantity: 2,
                        properties: props(&[
                            ("Teilenummer", "778-080"),
                            ("Art", "MT"),
                            ("Dim1", "150"),
                        ]),
                    },
                    CutListItem {
                        name: "Tube<2>".to_owned(),
                        quantity: 3,
                        properties: props(&[
                            ("Teilenummer", "778-080"),
                            ("Art", "MT"),
                            ("Dim1", "150"),
                        ]),
                    },
                    CutListItem {
                        name: "Tube<3>".to_owned(),
                        quantity: 1,
                        properties: props(&[
                            ("Teilenummer", "778-080"),
                            ("Art", "MT"),
                            ("Dim1", "200"),
                        ]),
                    },
                ],
                ..Configuration::default()
            },
        ],
        ..Document::default()
    };
    resolver.insert("Weld.SLDPRT", weldment);

    let result = build_bom(
        Path::new("Weld.SLDPRT"),
        &BomConfig::default(),
        &mut resolver,
    )
    .expect("weld");

    assert_eq!(result.root.configuration, "Standard<Wie geschweißt>");
    assert_eq!(result.root.children.len(), 2);
    assert_eq!(result.root.children[0].count, 5);
    assert_eq!(result.root.children[0].dim1, Some(150.0));
    assert_eq!(result.root.children[1].count, 1);
    assert_eq!(result.root.children[1].dim1, Some(200.0));
}

#[test]
fn drawing_rejects_ambiguous_configurations_and_loads_example_toml() {
    let example_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("bom-rules.example.toml");
    let cfg = BomConfig::from_toml_file(&example_path).expect("load example toml");
    assert!(cfg.kind_rule("KG").is_some_and(|r| r.remove_children));

    let mut resolver = InMemoryResolver::default();
    resolver.insert(
        "Drw.SLDDRW",
        Document {
            doc_type: DocumentType::Drawing,
            sheets: vec![Sheet {
                name: "Sheet1".to_owned(),
                preview_png: Vec::new(),
                views: vec![
                    SheetView {
                        name: "V1".to_owned(),
                        referenced_document: "A.SLDPRT".to_owned(),
                        referenced_configuration: "ConfigA".to_owned(),
                    },
                    SheetView {
                        name: "V2".to_owned(),
                        referenced_document: "A.SLDPRT".to_owned(),
                        referenced_configuration: "ConfigB".to_owned(),
                    },
                ],
            }],
            ..Document::default()
        },
    );

    let err = build_bom(Path::new("Drw.SLDDRW"), &cfg, &mut resolver).unwrap_err();
    assert!(matches!(err, BomError::AmbiguousDrawingConfig { .. }));
}

#[test]
fn toml_validations_catch_empty_circular_external_ms_and_forbidden_fields() {
    let toml_rules = r#"
[structure_validations]
allow_empty = false
require_root_number = true
detect_circular = true

[[known_kinds]]
name = "BG"
forbidden_fields = ["dim1"]

[[known_kinds]]
name = "MS"
disallowed_as_external = true

[[mapping]]
property = "Teilenummer"
field = "number"

[[mapping]]
property = "Art"
field = "kind"

[[mapping]]
property = "Dim1"
field = "dim1"

[[validations]]
name = "number_digits"
field = "number"
digits_only = true
severity = "warning"
message = "Only digits allowed"
"#;
    let cfg = BomConfig::from_toml_str(toml_rules).expect("parse rules");

    let mut resolver = InMemoryResolver::default();
    resolver.insert(
        "ExtMs.SLDPRT",
        part_doc(&[("Teilenummer", "ABC"), ("Art", "MS")]),
    );
    resolver.insert(
        "Loop.SLDASM",
        Document {
            doc_type: DocumentType::Assembly,
            global_properties: props(&[("Teilenummer", "100"), ("Art", "BG"), ("Dim1", "55")]),
            configurations: vec![Configuration {
                name: "Default".to_owned(),
                components: vec![
                    comp("Self", r"C:\Loop.SLDASM", false),
                    comp("ExtMs", r"C:\ExtMs.SLDPRT", false),
                ],
                ..Configuration::default()
            }],
            ..Document::default()
        },
    );

    let res = build_bom(Path::new("Loop.SLDASM"), &cfg, &mut resolver).expect("build");
    let codes: Vec<&str> = res.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(codes.contains(&"bomitem_dim1_not_allowed"), "{codes:?}");
    assert!(codes.contains(&"bom_is_circular"), "{codes:?}");
    assert!(codes.contains(&"kind_disallowed_external"), "{codes:?}");
    assert!(codes.contains(&"number_digits"), "{codes:?}");
}

#[test]
fn max_depth_limits_recursive_expansion() {
    let mut resolver = InMemoryResolver::default();
    resolver.insert(
        "Leaf.SLDPRT",
        part_doc(&[("Teilenummer", "300"), ("Art", "KT")]),
    );
    resolver.insert(
        "Sub.SLDASM",
        Document {
            doc_type: DocumentType::Assembly,
            global_properties: props(&[("Teilenummer", "200"), ("Art", "BG")]),
            configurations: vec![Configuration {
                name: "Default".to_owned(),
                components: vec![comp("Leaf-1", r"C:\Leaf.SLDPRT", false)],
                ..Configuration::default()
            }],
            ..Document::default()
        },
    );
    resolver.insert(
        "Root.SLDASM",
        Document {
            doc_type: DocumentType::Assembly,
            global_properties: props(&[("Teilenummer", "100"), ("Art", "BG")]),
            configurations: vec![Configuration {
                name: "Default".to_owned(),
                components: vec![comp("Sub-1", r"C:\Sub.SLDASM", false)],
                ..Configuration::default()
            }],
            ..Document::default()
        },
    );

    let cfg0 = BomConfig {
        max_depth: Some(0),
        ..BomConfig::default()
    };
    let r0 = build_bom(Path::new("Root.SLDASM"), &cfg0, &mut resolver).expect("depth 0");
    assert!(r0.root.children.is_empty());

    let cfg1 = BomConfig {
        max_depth: Some(1),
        ..BomConfig::default()
    };
    let r1 = build_bom(Path::new("Root.SLDASM"), &cfg1, &mut resolver).expect("depth 1");
    assert_eq!(r1.root.children.len(), 1);
    assert_eq!(r1.root.children[0].number, "200");
    assert!(r1.root.children[0].children.is_empty());

    let r_full = build_bom(
        Path::new("Root.SLDASM"),
        &BomConfig::default(),
        &mut resolver,
    )
    .expect("full");
    assert_eq!(r_full.root.children[0].children.len(), 1);
    assert_eq!(r_full.root.children[0].children[0].number, "300");
}

fn build_multi_config_resolver() -> InMemoryResolver {
    let mut resolver = InMemoryResolver::default();
    let screw = Document {
        doc_type: DocumentType::Part,
        configurations: vec![
            Configuration {
                index: 0,
                name: "M8x20".to_owned(),
                ..Configuration::default()
            },
            Configuration {
                index: 1,
                name: "M8x30".to_owned(),
                ..Configuration::default()
            },
        ],
        ..Document::default()
    };
    let mut c1 = comp("Screw-1", r"C:\Std\Screw.SLDPRT", false);
    c1.configuration_name = "M8x20".to_owned();
    let mut c2 = comp("Screw-2", r"C:\Std\Screw.SLDPRT", false);
    c2.configuration_name = "M8x20".to_owned();
    let mut c3 = comp("Screw-3", r"C:\Std\Screw.SLDPRT", false);
    c3.configuration_name = "M8x30".to_owned();
    resolver.insert("Screw.SLDPRT", screw);
    resolver.insert(
        "Top.SLDASM",
        Document {
            doc_type: DocumentType::Assembly,
            configurations: vec![Configuration {
                name: "Default".to_owned(),
                components: vec![c1, c2, c3],
                ..Configuration::default()
            }],
            ..Document::default()
        },
    );
    resolver.insert(
        "Multi.SLDDRW",
        Document {
            doc_type: DocumentType::Drawing,
            sheets: vec![Sheet {
                name: "Sheet1".to_owned(),
                preview_png: Vec::new(),
                views: vec![
                    SheetView {
                        name: "V1".to_owned(),
                        referenced_document: r"C:\Assy\Top.SLDASM".to_owned(),
                        referenced_configuration: "Default".to_owned(),
                    },
                    SheetView {
                        name: "V2".to_owned(),
                        referenced_document: r"C:\Std\Screw.SLDPRT".to_owned(),
                        referenced_configuration: "M8x30".to_owned(),
                    },
                ],
            }],
            ..Document::default()
        },
    );
    resolver
}

#[test]
fn path_and_config_aggregation_multi_model_drawing_and_callback() {
    let mut resolver = build_multi_config_resolver();
    let cfg = BomConfig {
        aggregation_mode: AggregationMode::ByPathAndConfig,
        drawing_mode: DrawingMode::MultiModel,
        ..BomConfig::default()
    };
    let mut visited_order = Vec::new();
    let res = build_bom_with_callback(
        Path::new("Multi.SLDDRW"),
        &cfg,
        &mut resolver,
        &mut |node| visited_order.push(node.name.clone()),
    )
    .expect("multi-model bom");

    assert_eq!(res.root.doc_type, DocumentType::Drawing);
    assert_eq!(res.root.children.len(), 2);
    let top = &res.root.children[0];
    assert_eq!(top.children.len(), 2);
    assert_eq!(top.children[0].configuration, "M8x20");
    assert_eq!(top.children[0].quantity, 2);
    assert_eq!(top.children[1].configuration, "M8x30");
    assert_eq!(top.children[1].quantity, 1);
    assert_eq!(visited_order.last().map(String::as_str), Some("Multi"));
}

#[test]
fn explicit_and_child_missing_configurations_are_reported_not_silently_fallback() {
    let mut resolver = build_multi_config_resolver();

    // 1. Unknown explicit root configuration must fail with ConfigNotFound.
    let bad_cfg = BomConfig {
        configuration_name: Some("UNKNOWN".to_owned()),
        ..BomConfig::default()
    };
    assert!(matches!(
        build_bom(Path::new("Top.SLDASM"), &bad_cfg, &mut resolver),
        Err(BomError::ConfigNotFound { config_name, .. }) if config_name == "UNKNOWN"
    ));

    // 2. Case-varied explicit root configuration succeeds.
    let ci_cfg = BomConfig {
        configuration_name: Some("default".to_owned()),
        ..BomConfig::default()
    };
    let ok_res = build_bom(Path::new("Top.SLDASM"), &ci_cfg, &mut resolver).expect("ci config");
    assert_eq!(ok_res.root.configuration, "Default");

    // 3. Child referencing an unknown configuration records a `missing_configuration` diagnostic
    //    and does not fall back to an unrelated configuration.
    let mut bad_comp = comp("Screw-Bad", r"C:\Std\Screw.SLDPRT", false);
    bad_comp.configuration_name = "NO_SUCH_CFG".to_owned();
    resolver.insert(
        "AssyBadChild.SLDASM",
        Document {
            doc_type: DocumentType::Assembly,
            configurations: vec![Configuration {
                name: "Default".to_owned(),
                components: vec![bad_comp],
                ..Configuration::default()
            }],
            ..Document::default()
        },
    );
    let child_res = build_bom(
        Path::new("AssyBadChild.SLDASM"),
        &BomConfig::default(),
        &mut resolver,
    )
    .expect("bom with bad child config");
    assert_eq!(child_res.root.children.len(), 1);
    let child = &child_res.root.children[0];
    assert_eq!(child.configuration, "NO_SUCH_CFG");
    assert!(
        child
            .diagnostics
            .iter()
            .any(|d| d.code == "missing_configuration")
    );

    // 4. Document with zero configurations succeeds when no explicit config is requested.
    resolver.insert("NoCfg.SLDPRT", Document::default());
    let no_cfg_res = build_bom(
        Path::new("NoCfg.SLDPRT"),
        &BomConfig::default(),
        &mut resolver,
    )
    .expect("empty config part");
    assert!(no_cfg_res.root.configuration.is_empty());
}

#[test]
fn filesystem_resolver_reports_open_errors_caches_arc_and_resolves_relative_subdirs() {
    use std::sync::Arc;

    let root = std::env::temp_dir().join(format!("openswx_bom_res_{}", std::process::id()));
    drop(std::fs::remove_dir_all(&root));
    let asm_dir = root.join("assy");
    let drive_dir = asm_dir.join("Drive");
    let ambig_a = root.join("search_a");
    let ambig_b = root.join("search_b");
    std::fs::create_dir_all(&drive_dir).expect("mkdir drive");
    std::fs::create_dir_all(&ambig_a).expect("mkdir search_a");
    std::fs::create_dir_all(&ambig_b).expect("mkdir search_b");

    // Place a corrupt file in `assy/Motor.SLDPRT` and a valid file in `assy/Drive/Motor.SLDPRT`.
    std::fs::write(asm_dir.join("Motor.SLDPRT"), b"corrupt-not-solidworks").expect("write corrupt");

    // Build a minimal valid modern SolidWorks part via SwxEditor.
    let mut tmp_editor =
        openswx::SwxEditor::from_bytes(&build_minimal_modern_part()).expect("editor");
    tmp_editor
        .set_global_property("PartNumber", "MOTOR-DRIVE")
        .expect("set prop");
    let valid_part_bytes = tmp_editor.to_bytes().expect("to_bytes");
    std::fs::write(drive_dir.join("Motor.SLDPRT"), &valid_part_bytes).expect("write drive motor");
    std::fs::write(ambig_a.join("Dup.SLDPRT"), &valid_part_bytes).expect("write dup a");
    std::fs::write(ambig_b.join("Dup.SLDPRT"), &valid_part_bytes).expect("write dup b");

    let mut resolver = FileSystemResolver::with_substitutions(
        vec![ambig_a.clone(), ambig_b.clone()],
        vec![PathSubstitution {
            windows_prefix: r"C:\Work".to_owned(),
            local_prefix: drive_dir.to_string_lossy().into_owned(),
        }],
    );

    // 1. Relative reference `Drive\Motor.SLDPRT` resolves inside `asm_dir/Drive`, not `asm_dir/Motor.SLDPRT`.
    let r1 = resolver
        .resolve(r"Drive\Motor.SLDPRT", Some(&asm_dir))
        .expect("resolve drive motor")
        .expect("found");
    assert_eq!(
        r1.document
            .global_properties
            .get("PartNumber")
            .map(String::as_str),
        Some("MOTOR-DRIVE")
    );

    // 2. Cache hit shares the exact same Arc<Document> without cloning.
    let r2 = resolver
        .resolve(r"Drive\Motor.SLDPRT", Some(&asm_dir))
        .expect("resolve cached")
        .expect("found cached");
    assert!(Arc::ptr_eq(&r1.document, &r2.document));

    // 3. Corrupt file returns Err(ResolveError::Open), not Ok(None).
    assert!(matches!(
        resolver.resolve("Motor.SLDPRT", Some(&asm_dir)),
        Err(ResolveError::Open { .. })
    ));

    // 4. Substitution prefix `C:\Work` does NOT match `C:\Work2\Motor.SLDPRT`.
    assert!(
        resolver
            .resolve(r"C:\Work2\NonExistent.SLDPRT", Some(&asm_dir))
            .expect("non-matching prefix")
            .is_none()
    );

    // 5. Ambiguous basename across search_dirs returns Err(ResolveError::Ambiguous).
    assert!(matches!(
        resolver.resolve(r"C:\Missing\Dup.SLDPRT", Some(&asm_dir)),
        Err(ResolveError::Ambiguous { matches, .. }) if matches.len() == 2
    ));

    drop(std::fs::remove_dir_all(&root));
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn build_minimal_modern_part() -> Vec<u8> {
    let xml = b"<Properties/>";
    let len_u16 = u16::try_from(xml.len()).expect("len");
    // Uncompressed (stored) final raw-deflate block: BFINAL=1, BTYPE=00, LEN, NLEN, payload.
    let mut comp = Vec::with_capacity(5usize.saturating_add(xml.len()));
    comp.push(0x01);
    comp.extend_from_slice(&len_u16.to_le_bytes());
    comp.extend_from_slice(&(!len_u16).to_le_bytes());
    comp.extend_from_slice(xml);

    let key: u8 = 2;
    let inv_shift = (8u32.saturating_sub(u32::from(key & 7))) & 7;
    let name = b"docProps/custom.xml";
    let mut out = vec![0x01, 0x02, 0x03, 0x04, 0, 0, 0, key, 0, 0, 0, 0, 0];
    out.extend_from_slice(&[0x14, 0x00, 0x06, 0x00, 0x08, 0x00]);
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&crc32_ieee(xml).to_le_bytes());
    out.extend_from_slice(&u32::try_from(comp.len()).expect("len").to_le_bytes());
    out.extend_from_slice(&u32::try_from(xml.len()).expect("len").to_le_bytes());
    out.extend_from_slice(&u32::try_from(name.len()).expect("len").to_le_bytes());
    for &b in name {
        out.push(b.rotate_left(inv_shift));
    }
    out.extend_from_slice(&comp);
    out
}

fn assembly_doc(components: Vec<Component>) -> Document {
    Document {
        doc_type: DocumentType::Assembly,
        configurations: vec![Configuration {
            name: "Default".to_owned(),
            components,
            ..Configuration::default()
        }],
        ..Document::default()
    }
}

/// Builds the BOM of `Top.SLDASM` and returns the lines below the root.
fn child_lines(resolver: &mut InMemoryResolver, config: &BomConfig) -> Vec<String> {
    let result = build_bom(Path::new("Top.SLDASM"), config, resolver).expect("BOM");
    format_bom_tree(&result.root)
        .lines()
        .skip(1)
        .map(|line| line.chars().skip(4).collect())
        .collect()
}

#[test]
fn missing_components_are_counted_and_reported() {
    let mut resolver = InMemoryResolver::default();
    resolver.insert(
        "Top.SLDASM",
        assembly_doc(vec![
            comp("Gone-1-1", r"C:\Parts\Gone-1.SLDPRT", false),
            comp("Gone-1-2", r"C:\Parts\gone-1.sldprt", false),
            comp("NoPath-4-1", "", false),
            comp("NoPath-4-2", "", false),
            comp("NoPath-5-1", "", false),
        ]),
    );
    for aggregation_mode in [AggregationMode::ByNumber, AggregationMode::ByPathAndConfig] {
        let config = BomConfig {
            aggregation_mode,
            ..BomConfig::default_erp()
        };
        assert_eq!(
            child_lines(&mut resolver, &config),
            [
                "[MISSING] <no-number> (Gone-1) qty=2 [MISSING]",
                "[MISSING] <no-number> (NoPath-4) qty=2 [MISSING]",
                "[MISSING] <no-number> (NoPath-5) qty=1 [MISSING]",
            ]
        );
        let result = build_bom(Path::new("Top.SLDASM"), &config, &mut resolver).unwrap();
        let messages: Vec<&str> = result
            .diagnostics
            .iter()
            .filter(|d| d.code == "missing_reference")
            .map(|d| d.message.as_str())
            .collect();
        assert_eq!(
            messages,
            [
                r"referenced document 'C:\Parts\Gone-1.SLDPRT' not found",
                "component 'NoPath-4-1' has no document path",
                "component 'NoPath-5-1' has no document path",
            ]
        );
        assert_eq!(result.root.children[1].windows_path, None);
    }
}

#[test]
fn suppressed_and_excluded_instances_have_their_own_rows() {
    let mut resolver = InMemoryResolver::default();
    resolver.insert("Bolt.SLDPRT", part_doc(&[("Teilenummer", "9")]));
    let excluded = Component {
        exclude_from_bom: true,
        ..comp("Bolt-3", "Bolt.SLDPRT", false)
    };
    resolver.insert(
        "Top.SLDASM",
        assembly_doc(vec![
            comp("Bolt-1", "Bolt.SLDPRT", false),
            comp("Bolt-2", "Bolt.SLDPRT", true),
            excluded,
            comp("Bolt-4", "Bolt.SLDPRT", true),
        ]),
    );
    for aggregation_mode in [AggregationMode::ByNumber, AggregationMode::ByPathAndConfig] {
        let mut config = BomConfig {
            aggregation_mode,
            ..BomConfig::default_erp()
        };
        assert_eq!(child_lines(&mut resolver, &config), ["[KT] 9 (Bolt) qty=1"]);
        config.filter.exclude_suppressed = false;
        config.filter.exclude_from_bom = false;
        assert_eq!(
            child_lines(&mut resolver, &config),
            [
                "[KT] 9 (Bolt) qty=1",
                "[KT] 9 (Bolt) qty=2 [SUPPRESSED]",
                "[KT] 9 (Bolt) qty=1 [EXCLUDED]",
            ]
        );
    }
}

#[test]
fn cutlist_items_without_number_are_merged_only_with_the_same_name() {
    let item = |name: &str, quantity, pairs: &[(&str, &str)]| CutListItem {
        name: name.to_owned(),
        quantity,
        properties: props(pairs),
    };
    let mut frame = part_doc(&[]);
    frame.configurations[0].cut_list = vec![
        item("Tube", 4, &[]),
        item("Plate", 3, &[]),
        item("Tube", 1, &[]),
        item("A", 1, &[("Teilenummer", "7")]),
        item("B", 2, &[("Teilenummer", "7")]),
    ];
    let mut resolver = InMemoryResolver::default();
    resolver.insert("Frame.SLDPRT", frame);
    let result = build_bom(
        Path::new("Frame.SLDPRT"),
        &BomConfig::default_erp(),
        &mut resolver,
    )
    .unwrap();
    let rows: Vec<(&str, u64)> = result
        .root
        .children
        .iter()
        .map(|c| (c.name.as_str(), c.count))
        .collect();
    assert_eq!(rows, [("Tube", 5), ("Plate", 3), ("A", 3)]);
}
