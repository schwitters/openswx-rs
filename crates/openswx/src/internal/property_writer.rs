//! Writer/patcher for SolidWorks OOXML custom-property streams
//! (`docProps/custom.xml` and `docProps/Config-N-Properties.xml`).

use std::collections::BTreeMap;

use roxmltree::{Document as XmlDocument, Node};

use crate::error::{Error, Result};

const USER_DEFINED_FMTID: &str = "{D5CDD505-2E9C-101B-9397-08002B2CF9AE}";
const VT_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes";
const CUSTOM_PROPS_NS: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/custom-properties";
const CONFIG_PROPS_NS: &str = "http://www.solidworks.com/config-properties";

/// Typed value for a SolidWorks custom property.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    /// Text string (`vt:lpwstr`).
    Text(String),
    /// Signed 64-bit integer (`vt:i4` if in `i32` range, otherwise `vt:lpwstr`).
    Integer(i64),
    /// 64-bit floating-point number (`vt:r8`).
    Float(f64),
    /// Boolean flag (`vt:bool`).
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
    let mut props = existing_xml.map(read_stored_properties).unwrap_or_default();
    let (vt_tag, raw_value) = encode_property_value(value);

    if let Some(existing) = props.iter_mut().find(|p| p.name == name) {
        existing.vt_tag = vt_tag;
        existing.raw_value = raw_value;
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
        });
    }

    Ok(render_property_xml(&props, is_config_stream))
}

/// Removes `name` from a SolidWorks custom/configuration property XML stream.
///
/// Returns `Some(updated_xml)` if the property existed and was removed, or `None`
/// if the property was not present.
pub(crate) fn remove_property_xml(
    existing_xml: &[u8],
    is_config_stream: bool,
    name: &str,
) -> Option<Vec<u8>> {
    let mut props = read_stored_properties(existing_xml);
    let before = props.len();
    props.retain(|p| p.name != name);
    if props.len() == before {
        return None;
    }
    Some(render_property_xml(&props, is_config_stream))
}

fn encode_property_value(value: &PropertyValue) -> (String, String) {
    match value {
        PropertyValue::Text(s) => ("lpwstr".to_owned(), s.clone()),
        PropertyValue::Integer(v) => {
            if i32::try_from(*v).is_ok() {
                ("i4".to_owned(), v.to_string())
            } else {
                ("lpwstr".to_owned(), v.to_string())
            }
        }
        PropertyValue::Float(v) => ("r8".to_owned(), v.to_string()),
        PropertyValue::Bool(b) => (
            "bool".to_owned(),
            if *b { "true" } else { "false" }.to_owned(),
        ),
        PropertyValue::Date(s) => ("filetime".to_owned(), s.clone()),
    }
}

fn read_stored_properties(xml_bytes: &[u8]) -> Vec<StoredProperty> {
    let Ok(text) = std::str::from_utf8(xml_bytes) else {
        return Vec::new();
    };
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Ok(doc) = XmlDocument::parse(trimmed) else {
        return Vec::new();
    };
    let mut out = Vec::new();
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
            if let Some(sp) = parse_one_property(prop, &mut fallback_pid)
                && seen_names.insert(sp.name.clone(), ()).is_none()
            {
                out.push(sp);
            }
        }
    }
    out
}

fn parse_one_property(prop: Node<'_, '_>, fallback_pid: &mut u32) -> Option<StoredProperty> {
    let name = prop.attribute("name")?;
    if name.is_empty() {
        return None;
    }
    let pid = prop
        .attribute("pid")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or_else(|| {
            let cur = *fallback_pid;
            *fallback_pid = cur.saturating_add(1);
            cur
        });
    if pid >= *fallback_pid {
        *fallback_pid = pid.saturating_add(1);
    }
    let child = prop.children().find(Node::is_element);
    let (vt_tag, raw_value) = match child {
        Some(c) => (
            c.tag_name().name().to_owned(),
            c.text().map_or_else(String::new, str::to_owned),
        ),
        None => ("lpwstr".to_owned(), String::new()),
    };
    Some(StoredProperty {
        pid,
        name: name.to_owned(),
        vt_tag,
        raw_value,
    })
}

fn render_property_xml(props: &[StoredProperty], is_config_stream: bool) -> Vec<u8> {
    let root_ns = if is_config_stream {
        CONFIG_PROPS_NS
    } else {
        CUSTOM_PROPS_NS
    };
    let mut xml = String::with_capacity(256usize.saturating_add(props.len().saturating_mul(96)));
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n");
    xml.push_str("<properties xmlns=\"");
    xml.push_str(root_ns);
    xml.push_str("\" xmlns:vt=\"");
    xml.push_str(VT_NS);
    xml.push_str("\">\n");
    xml.push_str("  <propertySection name=\"UserDefinedProperties\">\n");
    for prop in props {
        xml.push_str("    <property fmtid=\"");
        xml.push_str(USER_DEFINED_FMTID);
        xml.push_str("\" pid=\"");
        xml.push_str(&prop.pid.to_string());
        xml.push_str("\" name=\"");
        push_xml_escaped(&mut xml, &prop.name);
        xml.push_str("\"><vt:");
        xml.push_str(&prop.vt_tag);
        xml.push('>');
        push_xml_escaped(&mut xml, &prop.raw_value);
        xml.push_str("</vt:");
        xml.push_str(&prop.vt_tag);
        xml.push_str("></property>\n");
    }
    xml.push_str("  </propertySection>\n");
    xml.push_str("</properties>\n");
    xml.into_bytes()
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

        let xml4 = remove_property_xml(&xml3, false, "Weight").unwrap();
        let parsed2 = parse_property_xml(&xml4);
        assert_eq!(parsed2.get("PartNo").map(String::as_str), Some("REV-2"));
        assert!(!parsed2.contains_key("Weight"));
        assert!(remove_property_xml(&xml4, false, "Missing").is_none());
    }
}
