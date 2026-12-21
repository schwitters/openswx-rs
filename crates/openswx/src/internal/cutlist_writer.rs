//! In-place XML writer/patcher for SolidWorks weldment cut-list streams
//! (`docProps/Config-N-Cutlist-Properties.xml`).
//!
//! Matches the exact `ModifiedByAPI="TRUE"` and `AddedByAPI="TRUE"` conventions
//! written by `swdocumentmgr.dll` while preserving all untouched XML bytes
//! (`<Quantity>`, `<ExcludeFromCutlist>`, `<CutlistType>`, feature IDs, etc.).

use roxmltree::{Document as XmlDocument, Node};

use crate::error::{Error, Result};
use crate::internal::property_writer::{PropertyValue, push_xml_escaped, validate_xml_text};

/// Inserts or updates custom property `prop_name` on cut-list feature `item_name`
/// inside `docProps/Config-N-Cutlist-Properties.xml`.
pub(crate) fn upsert_cutlist_property_xml(
    xml_bytes: &[u8],
    item_name: &str,
    prop_name: &str,
    value: &PropertyValue,
) -> Result<Vec<u8>> {
    if item_name.is_empty() || prop_name.is_empty() {
        return Err(Error::InvalidArgument {
            reason: "cut-list item name and property name must not be empty".to_owned(),
        });
    }
    validate_xml_text("cut-list property name", prop_name)?;
    let (type_label, raw_value) = encode_cutlist_value(value);
    validate_xml_text("cut-list property value", &raw_value)?;
    let text = std::str::from_utf8(xml_bytes).map_err(|_| Error::InvalidFormat {
        reason: "cut-list XML is not valid UTF-8".to_owned(),
    })?;
    let doc = XmlDocument::parse(text.strip_prefix('\u{feff}').unwrap_or(text)).map_err(|e| {
        Error::InvalidFormat {
            reason: format!("failed to parse cut-list XML: {e}"),
        }
    })?;
    let bom_offset = text
        .len()
        .saturating_sub(text.strip_prefix('\u{feff}').unwrap_or(text).len());

    let feature = find_feature(&doc, item_name).ok_or_else(|| Error::NotFound {
        reason: format!("cut-list item '{item_name}' not found"),
    })?;

    if let Some(existing) = find_custom_property(feature, prop_name) {
        let range = existing.range();
        let start = bom_offset.saturating_add(range.start);
        let end = bom_offset.saturating_add(range.end);
        let replacement = render_custom_property(prop_name, &raw_value, type_label, false);
        let mut patched = text.to_owned();
        if start <= end && end <= patched.len() {
            patched.replace_range(start..end, &replacement);
        }
        return Ok(patched.into_bytes());
    }

    let feat_range = feature.range();
    let feat_end = bom_offset.saturating_add(feat_range.end);
    let close_tag = "</Feature>";
    let insert_at = feat_end
        .checked_sub(close_tag.len())
        .filter(|&pos| text.get(pos..feat_end) == Some(close_tag))
        .ok_or_else(|| Error::InvalidFormat {
            reason: format!("cut-list feature '{item_name}' is not a standard element"),
        })?;

    let added = render_custom_property(prop_name, &raw_value, type_label, true);
    let mut patched = text.to_owned();
    patched.insert_str(insert_at, &added);
    Ok(patched.into_bytes())
}

/// Removes custom property `prop_name` from cut-list feature `item_name`.
///
/// Returns `Ok(Some(updated_xml))` if the property existed and was removed,
/// `Ok(None)` if the property was absent on that feature, or `Err(Error::NotFound)`
/// if the cut-list feature itself does not exist.
pub(crate) fn remove_cutlist_property_xml(
    xml_bytes: &[u8],
    item_name: &str,
    prop_name: &str,
) -> Result<Option<Vec<u8>>> {
    if item_name.is_empty() || prop_name.is_empty() {
        return Err(Error::InvalidArgument {
            reason: "cut-list item name and property name must not be empty".to_owned(),
        });
    }
    let text = std::str::from_utf8(xml_bytes).map_err(|_| Error::InvalidFormat {
        reason: "cut-list XML is not valid UTF-8".to_owned(),
    })?;
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    let doc = XmlDocument::parse(trimmed).map_err(|e| Error::InvalidFormat {
        reason: format!("failed to parse cut-list XML: {e}"),
    })?;
    let bom_offset = text.len().saturating_sub(trimmed.len());

    let feature = find_feature(&doc, item_name).ok_or_else(|| Error::NotFound {
        reason: format!("cut-list item '{item_name}' not found"),
    })?;

    let Some(existing) = find_custom_property(feature, prop_name) else {
        return Ok(None);
    };
    let range = existing.range();
    let start = bom_offset.saturating_add(range.start);
    let end = bom_offset.saturating_add(range.end);
    let mut patched = text.to_owned();
    if start <= end && end <= patched.len() {
        patched.replace_range(start..end, "");
    }
    Ok(Some(patched.into_bytes()))
}

fn find_feature<'a, 'input>(
    doc: &'a XmlDocument<'input>,
    item_name: &str,
) -> Option<Node<'a, 'input>> {
    doc.root_element().children().find(|n| {
        n.is_element() && n.tag_name().name() == "Feature" && n.attribute("Name") == Some(item_name)
    })
}

fn find_custom_property<'a, 'input>(
    feature: Node<'a, 'input>,
    prop_name: &str,
) -> Option<Node<'a, 'input>> {
    feature.children().find(|n| {
        n.is_element()
            && n.tag_name().name() == "CustomProperty"
            && n.attribute("Name") == Some(prop_name)
    })
}

fn encode_cutlist_value(value: &PropertyValue) -> (&'static str, String) {
    match value {
        PropertyValue::Text(s) => ("Text", s.clone()),
        PropertyValue::Integer(v) => ("Number", v.to_string()),
        PropertyValue::Float(v) => ("Number", v.to_string()),
        PropertyValue::Bool(b) => ("Yes or No", if *b { "Yes" } else { "No" }.to_owned()),
        PropertyValue::Date(s) => ("Date", s.clone()),
    }
}

fn render_custom_property(name: &str, value: &str, type_label: &str, is_added: bool) -> String {
    let mut xml = String::with_capacity(128usize.saturating_add(value.len().saturating_mul(2)));
    xml.push_str("<CustomProperty Name=\"");
    push_xml_escaped(&mut xml, name);
    xml.push_str("\" Description=\"");
    push_xml_escaped(&mut xml, value);
    xml.push_str("\" Type=\"");
    xml.push_str(type_label);
    if is_added {
        xml.push_str("\" AddedByAPI=\"TRUE\" PropertyEditable=\"TRUE\">");
    } else {
        xml.push_str("\" PropertyEditable=\"TRUE\" ModifiedByAPI=\"TRUE\">");
    }
    push_xml_escaped(&mut xml, value);
    xml.push_str("</CustomProperty>");
    xml
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::xml_readers::parse_cutlist_xml;

    #[test]
    fn updates_adds_and_removes_cutlist_properties_preserving_other_elements() {
        let xml = br#"<Configuration id="0" Name="Default"><Feature Name="Tube&lt;1&gt;" Type="Cut-List-Item" id="50"><CustomProperty Name="PartNo" Description="OLD" PropertyEditable="TRUE" Type="Text">OLD</CustomProperty><Quantity id="">2</Quantity></Feature></Configuration>"#;

        let updated =
            upsert_cutlist_property_xml(xml, "Tube<1>", "PartNo", &PropertyValue::from("NEW-1"))
                .unwrap();
        let added = upsert_cutlist_property_xml(
            &updated,
            "Tube<1>",
            "Extra",
            &PropertyValue::from("Val&1"),
        )
        .unwrap();

        let text = std::str::from_utf8(&added).unwrap();
        assert!(text.contains("ModifiedByAPI=\"TRUE\""));
        assert!(text.contains("AddedByAPI=\"TRUE\""));
        assert!(text.contains("<Quantity id=\"\">2</Quantity>"));

        let items = parse_cutlist_xml(&added);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "Tube<1>");
        assert_eq!(items[0].quantity, 2);
        assert_eq!(
            items[0].properties.get("PartNo").map(String::as_str),
            Some("NEW-1")
        );
        assert_eq!(
            items[0].properties.get("Extra").map(String::as_str),
            Some("Val&1")
        );

        let removed = remove_cutlist_property_xml(&added, "Tube<1>", "Extra")
            .unwrap()
            .unwrap();
        let items2 = parse_cutlist_xml(&removed);
        assert!(!items2[0].properties.contains_key("Extra"));
        assert_eq!(
            items2[0].properties.get("PartNo").map(String::as_str),
            Some("NEW-1")
        );
    }
}
