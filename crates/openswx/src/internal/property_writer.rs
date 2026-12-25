//! Writer/patcher for SolidWorks OOXML custom-property streams
//! (`docProps/custom.xml` and `docProps/Config-N-Properties.xml`).
//!
//! Emits the exact SolidWorks `<Properties>` / `<ConfigProperties>` schema
//! expected by `swdocumentmgr.dll`, including the `DocumentSummaryInformation`
//! section, `pid="1"` UTF-8 codepage (`65001`), and `<propertyNameDictionaryElement>`
//! entries for every user-defined property.

use std::collections::BTreeMap;

use roxmltree::{Document as XmlDocument, Node};

use crate::error::{Error, Result};

const DOC_SUMMARY_FMTID: &str = "{D5CDD502-2E9C-101B-9397-08002B2CF9AE}";
const USER_DEFINED_FMTID: &str = "{D5CDD505-2E9C-101B-9397-08002B2CF9AE}";
const VT_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes";
const CUSTOM_PROPS_NS: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/custom-properties";
const CONFIG_PROPS_NS: &str = "http://www.solidworks.com/config-properties";
const EXPRESSION_PID_FLAG: u32 = 0x0100_0000;

/// Typed custom property read from a SolidWorks OOXML property stream,
/// preserving both the parsed value and any linked formula expression.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct TypedProperty {
    /// Property name.
    pub name: String,
    /// Typed value decoded from the OOXML `vt:*` element.
    pub value: PropertyValue,
    /// Raw string value as stored in the XML element.
    pub raw_value: String,
    /// Optional SolidWorks formula expression (`pid + 0x01000000`), e.g. `"SW-Mass@@..."`.
    pub expression: Option<String>,
}

/// Typed value for a SolidWorks custom property.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum PropertyValue {
    /// Text string (`vt:lpstr`).
    Text(String),
    /// Signed 64-bit integer (`vt:i4` if in `i32` range, otherwise `vt:lpstr`).
    Integer(i64),
    /// 64-bit floating-point number (`vt:r8`).
    Float(f64),
    /// Boolean flag (`vt:bool` with `"Yes"` / `"No"`).
    Bool(bool),
    /// ISO-8601 date/time string (`vt:filetime`).
    Date(String),
}

impl From<String> for PropertyValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<&str> for PropertyValue {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<i32> for PropertyValue {
    fn from(value: i32) -> Self {
        Self::Integer(i64::from(value))
    }
}

impl From<i64> for PropertyValue {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

impl From<f64> for PropertyValue {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<bool> for PropertyValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

#[derive(Debug, Clone)]
struct StoredProperty {
    pid: u32,
    name: String,
    vt_tag: String,
    raw_value: String,
    expression: Option<String>,
}

/// Validates that `text` contains only characters permitted by XML 1.0
/// (`#x9 | #xA | #xD | [#x20-#xD7FF] | [#xE000-#xFFFD] | [#x10000-#x10FFFF]`).
pub(crate) fn validate_xml_text(label: &str, text: &str) -> Result<()> {
    for ch in text.chars() {
        let valid = matches!(
            ch,
            '\u{0009}'
                | '\u{000A}'
                | '\u{000D}'
                | '\u{0020}'..='\u{D7FF}'
                | '\u{E000}'..='\u{FFFD}'
                | '\u{10000}'..='\u{10FFFF}'
        );
        if !valid {
            return Err(Error::InvalidArgument {
                reason: format!(
                    "{label} contains invalid XML 1.0 character U+{:04X}",
                    u32::from(ch)
                ),
            });
        }
    }
    Ok(())
}

/// Compares without regard to the case of ASCII and Latin-1 letters.
pub(crate) fn same_text(a: &str, b: &str) -> bool {
    a.chars().map(fold_char).eq(b.chars().map(fold_char))
}

fn fold_char(c: char) -> char {
    match c {
        'A'..='Z' | 'À'..='Ö' | 'Ø'..='Þ' => c.to_lowercase().next().unwrap_or(c),
        _ => c,
    }
}

/// Returns the position of `name`. Like SolidWorks, this ignores case, but it prefers the
/// exact spelling.
pub(crate) fn find_name<'a>(
    mut names: impl Iterator<Item = &'a str> + Clone,
    name: &str,
) -> Option<usize> {
    names
        .clone()
        .position(|other| other == name)
        .or_else(|| names.position(|other| same_text(other, name)))
}

/// Inserts or updates `name` in a SolidWorks custom/configuration property XML stream.
pub(crate) fn upsert_property_xml(
    existing_xml: Option<&[u8]>,
    is_config_stream: bool,
    name: &str,
    value: &PropertyValue,
) -> Result<Vec<u8>> {
    if name.is_empty() {
        return Err(Error::InvalidArgument {
            reason: "property name must not be empty".to_owned(),
        });
    }
    validate_xml_text("property name", name)?;
    let (vt_tag, raw_value) = encode_property_value(value);
    validate_xml_text("property value", &raw_value)?;

    let mut props = match existing_xml {
        None | Some([]) => Vec::new(),
        Some(bytes) => read_stored_properties(bytes)?,
    };

    let position = find_name(props.iter().map(|p| p.name.as_str()), name);
    if let Some(existing) = position.and_then(|i| props.get_mut(i)) {
        existing.vt_tag = vt_tag;
        existing.raw_value = raw_value;
        existing.expression = None;
    } else {
        let next_pid = props
            .iter()
            .map(|p| p.pid)
            .max()
            .map_or(2, |m| m.saturating_add(1).max(2));
        props.push(StoredProperty {
            pid: next_pid,
            name: name.to_owned(),
            vt_tag,
            raw_value,
            expression: None,
        });
    }

    Ok(render_property_xml(&props, is_config_stream))
}

/// Removes `name` from a SolidWorks custom/configuration property XML stream.
///
/// Returns `Ok(Some(updated_xml))` if the property existed and was removed,
/// `Ok(None)` if the property was not present, or `Err(Error::InvalidFormat)`
/// if the existing stream cannot be parsed.
pub(crate) fn remove_property_xml(
    existing_xml: &[u8],
    is_config_stream: bool,
    name: &str,
) -> Result<Option<Vec<u8>>> {
    if existing_xml.is_empty() {
        return Ok(None);
    }
    let mut props = read_stored_properties(existing_xml)?;
    let Some(position) = find_name(props.iter().map(|p| p.name.as_str()), name) else {
        return Ok(None);
    };
    props.remove(position);
    Ok(Some(render_property_xml(&props, is_config_stream)))
}

/// Parses a SolidWorks OOXML property stream into typed properties including expressions.
pub(crate) fn parse_typed_properties_xml(xml_bytes: &[u8]) -> Result<Vec<TypedProperty>> {
    if xml_bytes.is_empty() {
        return Ok(Vec::new());
    }
    let stored = read_stored_properties(xml_bytes)?;
    Ok(stored
        .into_iter()
        .map(|s| {
            let value = decode_property_value(&s.vt_tag, &s.raw_value);
            TypedProperty {
                name: s.name,
                value,
                raw_value: s.raw_value,
                expression: s.expression,
            }
        })
        .collect())
}

fn decode_property_value(vt_tag: &str, raw: &str) -> PropertyValue {
    match vt_tag {
        "i2" | "i4" | "i8" | "int" => raw.trim().parse::<i64>().map_or_else(
            |_| PropertyValue::Text(raw.to_owned()),
            PropertyValue::Integer,
        ),
        "r4" | "r8" => raw.trim().parse::<f64>().map_or_else(
            |_| PropertyValue::Text(raw.to_owned()),
            PropertyValue::Float,
        ),
        "bool" => match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => PropertyValue::Bool(true),
            "false" | "0" | "no" => PropertyValue::Bool(false),
            _ => PropertyValue::Text(raw.to_owned()),
        },
        "filetime" => PropertyValue::Date(raw.to_owned()),
        _ => PropertyValue::Text(raw.to_owned()),
    }
}

fn encode_property_value(value: &PropertyValue) -> (String, String) {
    match value {
        PropertyValue::Text(s) => ("lpstr".to_owned(), s.clone()),
        PropertyValue::Integer(v) => {
            if i32::try_from(*v).is_ok() {
                ("i4".to_owned(), v.to_string())
            } else {
                ("lpstr".to_owned(), v.to_string())
            }
        }
        PropertyValue::Float(v) => ("r8".to_owned(), v.to_string()),
        PropertyValue::Bool(b) => ("bool".to_owned(), if *b { "Yes" } else { "No" }.to_owned()),
        PropertyValue::Date(s) => ("filetime".to_owned(), s.clone()),
    }
}

fn read_stored_properties(xml_bytes: &[u8]) -> Result<Vec<StoredProperty>> {
    let text = std::str::from_utf8(xml_bytes).map_err(|_| Error::InvalidFormat {
        reason: "property XML stream is not valid UTF-8".to_owned(),
    })?;
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    let doc = XmlDocument::parse(trimmed).map_err(|e| Error::InvalidFormat {
        reason: format!("failed to parse property XML stream: {e}"),
    })?;
    let root_name = doc.root_element().tag_name().name();
    if !matches!(root_name, "Properties" | "ConfigProperties" | "properties") {
        return Err(Error::InvalidFormat {
            reason: format!("unexpected property XML root element '<{root_name}>'"),
        });
    }
    let mut out = Vec::new();
    let mut expressions: BTreeMap<u32, String> = BTreeMap::new();
    let mut seen_names = BTreeMap::new();
    let mut fallback_pid = 2u32;

    for sec in doc
        .root_element()
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "propertySection")
    {
        if sec.attribute("name") != Some("UserDefinedProperties") {
            continue;
        }
        for prop in sec
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "property")
        {
            collect_property_node(
                prop,
                &mut fallback_pid,
                &mut seen_names,
                &mut expressions,
                &mut out,
            );
        }
    }
    for prop in &mut out {
        if let Some(expr) = expressions.remove(&prop.pid) {
            prop.expression = Some(expr);
        }
    }
    Ok(out)
}

fn collect_property_node(
    prop: Node<'_, '_>,
    fallback_pid: &mut u32,
    seen_names: &mut BTreeMap<String, ()>,
    expressions: &mut BTreeMap<u32, String>,
    out: &mut Vec<StoredProperty>,
) {
    let name = prop.attribute("name").unwrap_or_default();
    let raw_pid = prop.attribute("pid").and_then(|s| s.parse::<u32>().ok());
    if name.is_empty() {
        if let Some(pid) = raw_pid
            && pid >= EXPRESSION_PID_FLAG
            && let Some(val) = first_child_text(prop)
        {
            expressions.insert(pid.saturating_sub(EXPRESSION_PID_FLAG), val);
        }
        return;
    }
    let pid = raw_pid.unwrap_or_else(|| {
        let cur = *fallback_pid;
        *fallback_pid = cur.saturating_add(1);
        cur
    });
    if pid < EXPRESSION_PID_FLAG && pid >= *fallback_pid {
        *fallback_pid = pid.saturating_add(1);
    }
    let child = prop.children().find(Node::is_element);
    let (vt_tag, raw_value) = match child {
        Some(c) => (
            c.tag_name().name().to_owned(),
            c.text().map_or_else(String::new, str::to_owned),
        ),
        None => ("lpstr".to_owned(), String::new()),
    };
    if seen_names.insert(name.to_owned(), ()).is_none() {
        out.push(StoredProperty {
            pid,
            name: name.to_owned(),
            vt_tag,
            raw_value,
            expression: None,
        });
    }
}

fn first_child_text(node: Node<'_, '_>) -> Option<String> {
    node.children()
        .find(Node::is_element)
        .and_then(|c| c.text())
        .map(str::to_owned)
}

fn render_property_xml(props: &[StoredProperty], is_config_stream: bool) -> Vec<u8> {
    let (root_tag, root_ns) = if is_config_stream {
        ("ConfigProperties", CONFIG_PROPS_NS)
    } else {
        ("Properties", CUSTOM_PROPS_NS)
    };
    let mut xml = String::with_capacity(512usize.saturating_add(props.len().saturating_mul(160)));
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\r\n");
    xml.push('<');
    xml.push_str(root_tag);
    xml.push_str(" xmlns=\"");
    xml.push_str(root_ns);
    xml.push_str("\" xmlns:vt=\"");
    xml.push_str(VT_NS);
    xml.push_str("\">");
    xml.push_str("<propertySection xmlns=\"\" name=\"DocumentSummaryInformation\" fmtid=\"");
    xml.push_str(DOC_SUMMARY_FMTID);
    xml.push_str("\"><property name=\"\" pid=\"1\"><vt:i2>65001</vt:i2></property>");
    xml.push_str(
        "<propertyNameDictionaryElement name=\"\" pid=\"0\"></propertyNameDictionaryElement>",
    );
    xml.push_str("</propertySection>");
    xml.push_str("<propertySection xmlns=\"\" name=\"UserDefinedProperties\" fmtid=\"");
    xml.push_str(USER_DEFINED_FMTID);
    xml.push_str("\"><property name=\"\" pid=\"1\"><vt:i2>65001</vt:i2></property>");
    for prop in props {
        render_one_property(&mut xml, prop);
    }
    xml.push_str(
        "<propertyNameDictionaryElement name=\"\" pid=\"0\"></propertyNameDictionaryElement>",
    );
    for prop in props {
        xml.push_str("<propertyNameDictionaryElement name=\"");
        push_xml_escaped(&mut xml, &prop.name);
        xml.push_str("\" pid=\"");
        xml.push_str(&prop.pid.to_string());
        xml.push_str("\"></propertyNameDictionaryElement>");
    }
    xml.push_str("</propertySection></");
    xml.push_str(root_tag);
    xml.push_str(">\r\n");
    xml.into_bytes()
}

fn render_one_property(xml: &mut String, prop: &StoredProperty) {
    xml.push_str("<property name=\"");
    push_xml_escaped(xml, &prop.name);
    xml.push_str("\" pid=\"");
    xml.push_str(&prop.pid.to_string());
    xml.push_str("\"><vt:");
    xml.push_str(&prop.vt_tag);
    xml.push('>');
    push_xml_escaped(xml, &prop.raw_value);
    xml.push_str("</vt:");
    xml.push_str(&prop.vt_tag);
    xml.push_str("></property>");
    if let Some(expr) = &prop.expression {
        let expr_pid = prop.pid.saturating_add(EXPRESSION_PID_FLAG);
        xml.push_str("<property name=\"\" pid=\"");
        xml.push_str(&expr_pid.to_string());
        xml.push_str("\"><vt:lpstr>");
        push_xml_escaped(xml, expr);
        xml.push_str("</vt:lpstr></property>");
    }
}

pub(crate) fn push_xml_escaped(out: &mut String, input: &str) {
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::xml_readers::parse_property_xml;

    #[test]
    fn names_ignore_case_but_prefer_the_exact_spelling() {
        let set = |xml: Option<&[u8]>, name: &str, value: &str| {
            upsert_property_xml(xml, false, name, &PropertyValue::from(value)).unwrap()
        };
        let names = |xml: &[u8]| -> Vec<(String, String)> {
            parse_typed_properties_xml(xml)
                .unwrap()
                .into_iter()
                .map(|p| (p.name, p.raw_value))
                .collect()
        };
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let xml = set(Some(&set(None, "Größe", "1")), "Maße", "2");
        let xml = set(Some(&set(Some(&xml), "GRÖßE", "3")), "maSSe", "4");
        assert_eq!(
            names(&xml),
            [pair("Größe", "3"), pair("Maße", "2"), pair("maSSe", "4")]
        );

        // Files can contain both spellings.
        let both = String::from_utf8(xml).unwrap().replace("maSSe", "MAßE");
        let edited = set(Some(both.as_bytes()), "MAßE", "5");
        assert_eq!(names(&edited)[1..], [pair("Maße", "2"), pair("MAßE", "5")]);
        let removed = remove_property_xml(&edited, false, "MAßE")
            .unwrap()
            .unwrap();
        assert_eq!(names(&removed), [pair("Größe", "3"), pair("Maße", "2")]);
        let removed = remove_property_xml(&removed, false, "gRÖßE")
            .unwrap()
            .unwrap();
        assert_eq!(names(&removed), [pair("Maße", "2")]);
        assert!(
            remove_property_xml(&removed, false, "Größe")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn upsert_and_remove_custom_properties_roundtrip() {
        let xml1 =
            upsert_property_xml(None, false, "PartNo", &PropertyValue::from("A&B <1>")).unwrap();
        let xml2 =
            upsert_property_xml(Some(&xml1), false, "Weight", &PropertyValue::Float(12.5)).unwrap();
        let xml3 = upsert_property_xml(Some(&xml2), false, "PartNo", &PropertyValue::from("REV-2"))
            .unwrap();

        let parsed = parse_property_xml(&xml3);
        assert_eq!(parsed.get("PartNo").map(String::as_str), Some("REV-2"));
        assert_eq!(parsed.get("Weight").map(String::as_str), Some("12.5"));

        let xml4 = remove_property_xml(&xml3, false, "Weight")
            .unwrap()
            .unwrap();
        let parsed2 = parse_property_xml(&xml4);
        assert_eq!(parsed2.get("PartNo").map(String::as_str), Some("REV-2"));
        assert!(!parsed2.contains_key("Weight"));
        assert!(
            remove_property_xml(&xml4, false, "Missing")
                .unwrap()
                .is_none()
        );
    }
}
