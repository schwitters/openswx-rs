//! Integration tests for `openswx-bom` covering assembly aggregation,
//! `KG -> KT` pruning, `FT -> MS` material synthesis, weldment cutlists,
//! drawing entry resolution, and TOML configuration parsing.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;

use openswx::{Component, Configuration, CutListItem, Document, DocumentType, Sheet, SheetView};
use openswx_bom::{
    AggregationMode, BomConfig, BomError, DrawingMode, InMemoryResolver, build_bom,
    build_bom_with_callback, format_bom_tree,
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
