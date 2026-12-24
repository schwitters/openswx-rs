//! Parsers for SolidWorks XML streams (`docProps/*`, `COMPINSTANCETREE`, `KeyWords`).

use std::collections::BTreeMap;

use roxmltree::{Document as XmlDocument, Node};

use crate::types::{BoundingBox, Component, CutListItem, MassProperties, Sheet, SheetView};

const VT_VALUE_TAGS: [&str; 10] = [
    "lpstr", "lpwstr", "i4", "i2", "ui4", "ui2", "r8", "bool", "date", "filetime",
];

fn parse_xml(xml_bytes: &[u8]) -> Option<XmlDocument<'_>> {
    let text = std::str::from_utf8(xml_bytes).ok()?;
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    XmlDocument::parse(trimmed).ok()
}

fn child_by_name<'a, 'input>(node: Node<'a, 'input>, local_name: &str) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|n| n.is_element() && n.tag_name().name() == local_name)
}

fn trimmed_text(node: Node<'_, '_>) -> String {
    node.text()
        .map_or_else(String::new, |s| s.trim().to_owned())
}

fn extract_vt_value(prop: Node<'_, '_>) -> String {
    for tag in VT_VALUE_TAGS {
        if let Some(child) = child_by_name(prop, tag) {
            return trimmed_text(child);
        }
    }
    String::new()
}

fn extract_section(section: Node<'_, '_>, out: &mut BTreeMap<String, String>) {
    for prop in section
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "property")
    {
        let Some(name) = prop.attribute("name") else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let value = extract_vt_value(prop);
        out.entry(name.to_owned()).or_insert(value);
    }
}

/// Parses a comma/whitespace-separated SolidWorks mass-property cache string.
pub(crate) fn parse_mass_prop_string(raw: &str) -> Option<MassProperties> {
    let mut vals = [0.0f64; 14];
    let mut idx = 0usize;

    for token in raw.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        if token.is_empty() {
            continue;
        }
        let Some(slot) = vals.get_mut(idx) else {
            break;
        };
        *slot = token.parse::<f64>().ok()?;
        idx = idx.saturating_add(1);
    }

    if idx < 12 {
        return None;
    }

    Some(MassProperties {
        center_of_gravity: [vals[0], vals[1], vals[2]],
        volume: vals[3],
        surface_area: vals[4],
        mass: vals[5],
        moments_of_inertia: [vals[6], vals[7], vals[8]],
        products_of_inertia: [vals[9], vals[10], vals[11]],
    })
}

fn parse_bool_attr(value: Option<&str>) -> bool {
    matches!(value, Some("YES" | "TRUE" | "yes" | "true"))
}

fn parse_transform_attr(raw: &str) -> Option<[f64; 16]> {
    let mut values = [0.0f64; 16];
    let mut idx = 0usize;
    for token in raw.split(' ') {
        if token.is_empty() {
            continue;
        }
        let slot = values.get_mut(idx)?;
        *slot = token.parse::<f64>().ok()?;
        idx = idx.saturating_add(1);
    }
    if idx != 16 {
        return None;
    }
    Some(values)
}

/// Parses `docProps/custom.xml` or `docProps/Config-N-Properties.xml`.
pub(crate) fn parse_property_xml(xml_bytes: &[u8]) -> BTreeMap<String, String> {
    let Some(doc) = parse_xml(xml_bytes) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for sec in doc
        .root_element()
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "propertySection")
    {
        if sec.attribute("name") == Some("UserDefinedProperties") {
            extract_section(sec, &mut out);
        }
    }
    out
}

/// Extracts cached mass properties for `config_index` from `docProps/ISolidWorksInformation.xml`.
pub(crate) fn parse_mass_properties(xml_bytes: &[u8], config_index: i32) -> Option<MassProperties> {
    let doc = parse_xml(xml_bytes)?;
    let target = format!("SW-MassProp-Config-{config_index}");
    for sec in doc
        .root_element()
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "propertySection")
    {
        for prop in sec
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "property")
        {
            if prop.attribute("name") == Some(target.as_str()) {
                return parse_mass_prop_string(&extract_vt_value(prop));
            }
        }
    }
    None
}

/// Extracts all SW system properties from `docProps/ISolidWorksInformation.xml`.
pub(crate) fn parse_sw_information(xml_bytes: &[u8]) -> BTreeMap<String, String> {
    let Some(doc) = parse_xml(xml_bytes) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for sec in doc
        .root_element()
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "propertySection")
    {
        extract_section(sec, &mut out);
    }
    out
}

/// Parses `docProps/Config-N-Cutlist-Properties.xml`.
/// Returns whether a cut-list property is marked as deleted. Document Manager
/// keeps such elements until SolidWorks saves the file.
pub(crate) fn is_deleted_property(property: Node<'_, '_>) -> bool {
    property
        .attribute("Deleted")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub(crate) fn parse_cutlist_xml(xml_bytes: &[u8]) -> Vec<CutListItem> {
    let Some(doc) = parse_xml(xml_bytes) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for feat in doc
        .root_element()
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "Feature")
    {
        let mut item = CutListItem {
            name: feat.attribute("Name").unwrap_or_default().to_owned(),
            quantity: 0,
            properties: BTreeMap::new(),
        };
        for prop in feat
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "CustomProperty")
        {
            let Some(prop_name) = prop.attribute("Name") else {
                continue;
            };
            if prop_name.is_empty() || is_deleted_property(prop) {
                continue;
            }
            let value = trimmed_text(prop);
            if prop_name == "QUANTITY"
                && let Ok(qty) = value.parse::<i32>()
            {
                item.quantity = qty;
            }
            item.properties.entry(prop_name.to_owned()).or_insert(value);
        }
        if item.quantity == 0
            && let Some(qty_node) = child_by_name(feat, "Quantity")
            && let Ok(qty) = trimmed_text(qty_node).parse::<i32>()
        {
            item.quantity = qty;
        }
        items.push(item);
    }
    items
}

struct CompInstanceLookup {
    top_file_id: String,
    file_paths: BTreeMap<String, String>,
    model_file_refs: BTreeMap<String, String>,
    model_config_names: BTreeMap<String, String>,
}

fn build_comp_lookup(root: Node<'_, '_>) -> CompInstanceLookup {
    let mut lookup = CompInstanceLookup {
        top_file_id: String::new(),
        file_paths: BTreeMap::new(),
        model_file_refs: BTreeMap::new(),
        model_config_names: BTreeMap::new(),
    };
    if let Some(header) = child_by_name(root, "swHeader") {
        for f in header
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "swFile")
        {
            let id = f.attribute("id").unwrap_or_default();
            let path = f.attribute("swPath").unwrap_or_default();
            if !id.is_empty() {
                if lookup.top_file_id.is_empty() {
                    lookup.top_file_id = id.to_owned();
                }
                lookup
                    .file_paths
                    .entry(id.to_owned())
                    .or_insert_with(|| path.to_owned());
            }
        }
    }
    if let Some(model_list) = child_by_name(root, "swModelList") {
        for m in model_list
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "swModel")
        {
            let id = m.attribute("id").unwrap_or_default();
            let fileref = m.attribute("swFileRef").unwrap_or_default();
            let cfgname = m.attribute("swConfigurationName").unwrap_or_default();
            if !id.is_empty() {
                lookup
                    .model_file_refs
                    .entry(id.to_owned())
                    .or_insert_with(|| fileref.to_owned());
                if !cfgname.is_empty() {
                    lookup
                        .model_config_names
                        .entry(id.to_owned())
                        .or_insert_with(|| cfgname.to_owned());
                }
            }
        }
    }
    lookup
}

fn parse_sw_reference(ref_node: Node<'_, '_>, lookup: &CompInstanceLookup) -> Component {
    let base_name = ref_node.attribute("swName").unwrap_or_default();
    let ref_num = ref_node.attribute("swReferenceNumber").unwrap_or_default();
    let name = if !base_name.is_empty() && !ref_num.is_empty() {
        format!("{base_name}-{ref_num}")
    } else {
        base_name.to_owned()
    };
    let mut comp = Component {
        name,
        ..Component::default()
    };
    if ref_node.attribute("swSuppressed").is_none() {
        comp.is_suppressed = true;
        comp.is_hidden = true;
        comp.exclude_from_bom = true;
    } else {
        comp.is_suppressed = parse_bool_attr(ref_node.attribute("swSuppressed"));
        comp.is_hidden = parse_bool_attr(ref_node.attribute("swHidden"));
        comp.exclude_from_bom = parse_bool_attr(ref_node.attribute("swExcludeFromBOM"));
    }
    comp.configuration_name = ref_node
        .attribute("swConfigurationName")
        .unwrap_or_default()
        .to_owned();
    comp.component_reference = ref_node
        .attribute("swComponentReference")
        .unwrap_or_default()
        .to_owned();
    if let Some(raw_transform) = ref_node.attribute("swTransform")
        && let Some(transform) = parse_transform_attr(raw_transform)
    {
        comp.transform = transform;
    }
    let model_ref = ref_node.attribute("swModelRef").unwrap_or_default();
    if let Some(file_ref) = lookup.model_file_refs.get(model_ref)
        && let Some(path) = lookup.file_paths.get(file_ref)
    {
        comp.path.clone_from(path);
    }
    // Records without the attribute are recognised by their `Part^Assembly` name.
    comp.is_virtual = match ref_node.attribute("swIsVirtualComponent") {
        Some(value) => parse_bool_attr(Some(value)),
        None => comp.path.contains('^') || comp.name.contains('^'),
    };
    if comp.configuration_name.is_empty()
        && let Some(cfg_name) = lookup.model_config_names.get(model_ref)
    {
        comp.configuration_name.clone_from(cfg_name);
    }
    comp
}

/// Parses assembly components for `config_index` from `swXmlContents/COMPINSTANCETREE`.
pub(crate) fn parse_components(xml_bytes: &[u8], config_index: i32) -> Vec<Component> {
    let Some(doc) = parse_xml(xml_bytes) else {
        return Vec::new();
    };
    let root = doc.root_element();
    let lookup = build_comp_lookup(root);
    let cfg_id_str = config_index.to_string();

    let Some(model_list) = child_by_name(root, "swModelList") else {
        return Vec::new();
    };
    for m in model_list
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "swModel")
    {
        if m.attribute("swConfigurationId") != Some(cfg_id_str.as_str()) {
            continue;
        }
        if child_by_name(m, "swReference").is_none() {
            continue;
        }
        if !lookup.top_file_id.is_empty()
            && m.attribute("swFileRef") != Some(lookup.top_file_id.as_str())
        {
            continue;
        }
        return m
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "swReference")
            .map(|ref_node| parse_sw_reference(ref_node, &lookup))
            .collect();
    }
    Vec::new()
}

/// Parses the bounding box of the document's own model for `config_index`.
///
/// Returns `None` if the box is absent or malformed.
pub(crate) fn parse_bounding_box(xml_bytes: &[u8], config_index: i32) -> Option<BoundingBox> {
    let doc = parse_xml(xml_bytes)?;
    let root = doc.root_element();
    // The first file entry is the document itself.
    let own_file = child_by_name(child_by_name(root, "swHeader")?, "swFile")?.attribute("id")?;
    let index = config_index.to_string();
    let model = child_by_name(root, "swModelList")?.children().find(|n| {
        n.tag_name().name() == "swModel"
            && n.attribute("swConfigurationId") == Some(index.as_str())
            && n.attribute("swFileRef") == Some(own_file)
    })?;
    let values: Vec<f64> = model
        .attribute("swBoundingBox")?
        .split_ascii_whitespace()
        .map(|v| v.parse().ok().filter(|v: &f64| v.is_finite()))
        .collect::<Option<_>>()?;
    let [x0, y0, z0, x1, y1, z1] = <[f64; 6]>::try_from(values).ok()?;
    (x0 <= x1 && y0 <= y1 && z0 <= z1).then_some(BoundingBox {
        min: [x0, y0, z0],
        max: [x1, y1, z1],
    })
}

/// Extracts `(swConfigurationId -> swConfigurationName)` mappings from `COMPINSTANCETREE`.
pub(crate) fn parse_config_names(xml_bytes: &[u8]) -> BTreeMap<i32, String> {
    let Some(doc) = parse_xml(xml_bytes) else {
        return BTreeMap::new();
    };
    let mut result = BTreeMap::new();
    let Some(model_list) = child_by_name(doc.root_element(), "swModelList") else {
        return result;
    };
    for m in model_list
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "swModel")
    {
        let (Some(id_str), Some(name)) = (
            m.attribute("swConfigurationId"),
            m.attribute("swConfigurationName"),
        ) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        if let Ok(cfg_id) = id_str.parse::<i32>() {
            result.entry(cfg_id).or_insert_with(|| name.to_owned());
        }
    }
    result
}

/// Parses OOXML `docProps/core.xml` (Dublin Core metadata).
pub(crate) fn parse_core_xml(xml_bytes: &[u8]) -> BTreeMap<String, String> {
    const MAPPINGS: [(&str, &str); 8] = [
        ("creator", "Author"),
        ("lastModifiedBy", "LastSavedBy"),
        ("title", "Title"),
        ("subject", "Subject"),
        ("keywords", "Keywords"),
        ("description", "Comments"),
        ("created", "CreateDateTime"),
        ("modified", "LastSaveDateTime"),
    ];

    let Some(doc) = parse_xml(xml_bytes) else {
        return BTreeMap::new();
    };
    let root = doc.root_element();
    let mut out = BTreeMap::new();
    for (local, key) in MAPPINGS {
        if let Some(node) = child_by_name(root, local) {
            let val = trimmed_text(node);
            if !val.is_empty() {
                out.entry(key.to_owned()).or_insert(val);
            }
        }
    }
    out
}

/// Parses `swXmlContents/KeyWords` to extract drawing sheets and their model views.
pub(crate) fn parse_keywords_xml(mut xml_bytes: &[u8]) -> Vec<Sheet> {
    while let Some(&first) = xml_bytes.first() {
        if first == b'<' {
            break;
        }
        xml_bytes = xml_bytes.get(1..).unwrap_or(&[]);
    }
    let Some(doc) = parse_xml(xml_bytes) else {
        return Vec::new();
    };

    let mut sheets = Vec::new();
    for snode in doc
        .root_element()
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "Sheet")
    {
        let sheet_type = snode.attribute("Type").unwrap_or_default();
        if !matches!(sheet_type, "Sheet" | "Blatt" | "List") {
            continue;
        }
        let mut sheet = Sheet {
            name: snode.attribute("Name").unwrap_or_default().to_owned(),
            preview_png: Vec::new(),
            views: Vec::new(),
        };
        for vnode in snode
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "View")
        {
            sheet.views.push(SheetView {
                name: vnode.attribute("Name").unwrap_or_default().to_owned(),
                referenced_document: trimmed_text(vnode),
                referenced_configuration: vnode
                    .attribute("Description")
                    .unwrap_or_default()
                    .to_owned(),
            });
        }
        sheets.push(sheet);
    }
    sheets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_properties_and_mass_properties() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<properties xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <propertySection name="UserDefinedProperties">
    <property name="Material"><vt:lpstr>Steel</vt:lpstr></property>
    <property name="SW-MassProp-Config-0">
      <vt:lpstr>0.1, 0.2, 0.3, 0.001, 0.06, 7.85, 1.0, 2.0, 3.0, 0.1, 0.2, 0.3, 0, 0</vt:lpstr>
    </property>
  </propertySection>
</properties>"#;

        let props = parse_property_xml(xml);
        assert_eq!(props.get("Material").map(String::as_str), Some("Steel"));

        let mp = parse_mass_properties(xml, 0).unwrap();
        assert_eq!(mp.center_of_gravity, [0.1, 0.2, 0.3]);
        assert_eq!(mp.mass, 7.85);
        assert!(parse_mass_properties(xml, 1).is_none());
    }

    #[test]
    fn parses_keywords_with_leading_garbage() {
        let xml = b"\x01\x02<Keywords><Sheet Type=\"Blatt\" Name=\"Blatt1\"><View Name=\"Ansicht1\" Description=\"Default\"> C:\\A.SLDPRT </View></Sheet><Sheet Type=\"Sheet Format\" Name=\"Fmt\"/></Keywords>";
        let sheets = parse_keywords_xml(xml);
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0].name, "Blatt1");
        assert_eq!(sheets[0].views.len(), 1);
        assert_eq!(sheets[0].views[0].referenced_document, r"C:\A.SLDPRT");
        assert_eq!(sheets[0].views[0].referenced_configuration, "Default");
    }

    fn comp_tree(reference: &str, bounding_box: &str) -> String {
        format!(
            r#"<swSolidWorks><swHeader><swFile id="1" swPath="C:\A.SLDASM"/><swFile id="2" swPath="C:\P.SLDPRT"/></swHeader><swModelList>
<swModel id="11" swFileRef="2" swConfigurationId="3" swBoundingBox="9 9 9 9 9 9"/>
<swModel id="10" swFileRef="1" swConfigurationId="3" swBoundingBox="{bounding_box}"><swReference swSuppressed="NO" swModelRef="11" {reference}/></swModel>
</swModelList></swSolidWorks>"#
        )
    }

    #[test]
    fn reads_virtual_component_attribute() {
        for (reference, expected) in [
            (r#"swName="P" swIsVirtualComponent="YES""#, true),
            (r#"swName="P" swIsVirtualComponent="NO""#, false),
            (r#"swName="P^A" swIsVirtualComponent="NO""#, false),
            (r#"swName="P^A""#, true),
            (r#"swName="P""#, false),
        ] {
            let comps = parse_components(comp_tree(reference, "").as_bytes(), 3);
            assert_eq!(comps.len(), 1);
            assert_eq!(comps[0].is_virtual, expected, "{reference}");
        }
    }

    #[test]
    fn reads_bounding_box_of_own_model() {
        let parse =
            |value, index| parse_bounding_box(comp_tree(r#"swName="P""#, value).as_bytes(), index);
        assert_eq!(
            parse("-0.5 0 1e-3 0.5 2 3.25", 3),
            Some(BoundingBox {
                min: [-0.5, 0.0, 1e-3],
                max: [0.5, 2.0, 3.25],
            })
        );
        assert_eq!(parse("-0.5 0 1e-3 0.5 2 3.25", 0), None);
        for bad in [
            "",
            "1 2 3",
            "0 0 0 1 1 1 1",
            "0 0 0 1 x 1",
            "0 0 0 1 nan 1",
            "2 0 0 1 1 1",
        ] {
            assert_eq!(parse(bad, 3), None, "{bad}");
        }
    }
}
