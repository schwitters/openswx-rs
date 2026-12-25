//! In-place XML writer/patcher for SolidWorks weldment cut-list streams
//! (`docProps/Config-N-Cutlist-Properties.xml`).
//!
//! The stream is a copy of data in the model. SolidWorks only applies edits that
//! are marked like those of `swdocumentmgr.dll`: `AddedByAPI="TRUE"`,
//! `ModifiedByAPI="TRUE"` or, with the element still present, `Deleted="1"`.
//! All untouched XML bytes are preserved (`<Quantity>`, `<ExcludeFromCutlist>`,
//! `<CutlistType>`, feature IDs, etc.).

use roxmltree::{Document as XmlDocument, Node};

use crate::error::{Error, Result};
use crate::internal::property_writer::{
    PropertyValue, find_name, push_xml_escaped, validate_xml_text,
};
use crate::internal::xml_readers::is_deleted_property;

/// Returns whether the cut-list stream contains feature `item_name`.
pub(crate) fn has_cutlist_item(xml_bytes: &[u8], item_name: &str) -> Result<bool> {
    let text = std::str::from_utf8(xml_bytes).map_err(|_| Error::InvalidFormat {
        reason: "cut-list XML is not valid UTF-8".to_owned(),
    })?;
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    let doc = XmlDocument::parse(trimmed).map_err(|e| Error::InvalidFormat {
        reason: format!("failed to parse cut-list XML: {e}"),
    })?;
    Ok(find_feature(&doc, item_name).is_some())
}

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

    let existing = find_custom_property(feature, prop_name, false)
        .or_else(|| find_custom_property(feature, prop_name, true));
    if let Some(existing) = existing {
        let range = existing.range();
        let start = bom_offset.saturating_add(range.start);
        let end = bom_offset.saturating_add(range.end);
        let replacement = render_custom_property(
            existing.attribute("Name").unwrap_or(prop_name),
            &raw_value,
            type_label,
            is_added_by_api(existing),
            true,
        );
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

    let added = render_custom_property(prop_name, &raw_value, type_label, true, false);
    let mut patched = text.to_owned();
    patched.insert_str(insert_at, &added);
    Ok(patched.into_bytes())
}

/// Removes custom property `prop_name` from cut-list feature `item_name`.
///
/// Only properties added since the last save by SolidWorks are removed from the
/// XML. Others are marked as deleted, because SolidWorks would keep them otherwise.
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

    let Some(existing) = find_custom_property(feature, prop_name, false) else {
        return Ok(None);
    };
    let range = existing.range();
    let start = bom_offset.saturating_add(range.start);
    let end = bom_offset.saturating_add(range.end);
    let mut patched = text.to_owned();
    if start <= end && end <= patched.len() {
        let replacement = if is_added_by_api(existing) {
            String::new()
        } else {
            mark_deleted(&patched[start..end])
        };
        patched.replace_range(start..end, &replacement);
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

/// Finds a property that is either active or marked as deleted. Case is ignored as in
/// [`find_name`].
fn find_custom_property<'a, 'input>(
    feature: Node<'a, 'input>,
    prop_name: &str,
    deleted: bool,
) -> Option<Node<'a, 'input>> {
    let mut properties = feature.children().filter(|n| {
        n.is_element()
            && n.tag_name().name() == "CustomProperty"
            && is_deleted_property(*n) == deleted
    });
    let names = properties
        .clone()
        .map(|n| n.attribute("Name").unwrap_or_default());
    properties.nth(find_name(names, prop_name)?)
}

fn is_added_by_api(property: Node<'_, '_>) -> bool {
    property
        .attribute("AddedByAPI")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// Returns the element with the marks that `swdocumentmgr.dll` sets on removal.
fn mark_deleted(element: &str) -> String {
    // Quoted values may contain '>'.
    let mut quote = None;
    let tag_end = element
        .find(|c: char| {
            match quote {
                Some(q) if c == q => quote = None,
                None if c == '"' || c == '\'' => quote = Some(c),
                None if c == '>' => return true,
                _ => {}
            }
            false
        })
        .unwrap_or(element.len());
    let (tag, rest) = element.split_at(tag_end);
    let (tag, rest) = match tag.strip_suffix('/') {
        Some(tag) => (tag, format!("/{rest}")),
        None => (tag, rest.to_owned()),
    };
    let mut tag = tag.to_owned();
    for mark in ["Deleted", "ModifiedByAPI", "AddedByAPI"] {
        for value in ["TRUE", "FALSE", "0"] {
            tag = tag.replace(&format!(" {mark}=\"{value}\""), "");
        }
    }
    format!("{tag} Deleted=\"1\" ModifiedByAPI=\"FALSE\" AddedByAPI=\"FALSE\"{rest}")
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

fn render_custom_property(
    name: &str,
    value: &str,
    type_label: &str,
    is_added: bool,
    is_modified: bool,
) -> String {
    // SolidWorks reads the value from the attribute, where an XML parser would
    // turn plain line breaks and tabs into spaces. It stores breaks as `&#xA;`.
    let value = value.replace("\r\n", "\n");
    let mut description = String::with_capacity(value.len());
    push_xml_escaped(&mut description, &value);
    let description = description
        .replace('\t', "&#x9;")
        .replace('\n', "&#xA;")
        .replace('\r', "&#xD;");
    let mut xml = String::with_capacity(160usize.saturating_add(value.len().saturating_mul(2)));
    xml.push_str("<CustomProperty Name=\"");
    push_xml_escaped(&mut xml, name);
    xml.push_str("\" Description=\"");
    xml.push_str(&description);
    xml.push_str("\" Type=\"");
    xml.push_str(type_label);
    xml.push('"');
    if is_added {
        xml.push_str(" AddedByAPI=\"TRUE\"");
    }
    xml.push_str(" PropertyEditable=\"TRUE\"");
    if is_modified {
        xml.push_str(" ModifiedByAPI=\"TRUE\"");
    }
    xml.push('>');
    push_xml_escaped(&mut xml, &value);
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

    const LINKED: &str = r#"<CustomProperty Name="Length" Description="&quot;LENGTH&quot; >" PropertyEditable="TRUE" Type="Text">150</CustomProperty>"#;

    fn cut_list(properties: &str) -> String {
        format!(
            r#"<Configuration id="0" Name="A"><Feature Name="Tube">{properties}<Quantity id="">2</Quantity></Feature></Configuration>"#
        )
    }

    fn edit(xml: &[u8], name: &str, value: &str) -> Vec<u8> {
        upsert_cutlist_property_xml(xml, "Tube", name, &PropertyValue::from(value)).unwrap()
    }

    #[test]
    fn property_names_ignore_case() {
        let xml = cut_list(LINKED);
        let edited = edit(xml.as_bytes(), "LENGTH", "7");
        let properties = &parse_cutlist_xml(&edited)[0].properties;
        assert_eq!(properties.len(), 1);
        assert_eq!(properties.get("Length").map(String::as_str), Some("7"));
        let removed = remove_cutlist_property_xml(&edited, "Tube", "length")
            .unwrap()
            .unwrap();
        assert!(parse_cutlist_xml(&removed)[0].properties.is_empty());
    }

    #[test]
    fn removing_a_model_property_marks_it_as_deleted() {
        let xml = cut_list(LINKED);
        let removed = remove_cutlist_property_xml(xml.as_bytes(), "Tube", "Length")
            .unwrap()
            .unwrap();
        let marked = LINKED.replace(
            ">150",
            r#" Deleted="1" ModifiedByAPI="FALSE" AddedByAPI="FALSE">150"#,
        );
        assert_eq!(String::from_utf8_lossy(&removed), cut_list(&marked));
        assert!(parse_cutlist_xml(&removed)[0].properties.is_empty());
        assert!(
            remove_cutlist_property_xml(&removed, "Tube", "Length")
                .unwrap()
                .is_none()
        );

        // Setting it again replaces the marked element.
        let restored = edit(&removed, "Length", "7");
        let text = std::str::from_utf8(&restored).unwrap();
        assert!(!text.contains("Deleted"));
        assert_eq!(text.matches("Name=\"Length\"").count(), 1);
        assert_eq!(parse_cutlist_xml(&restored)[0].properties["Length"], "7");

        // A modified property is still known to the model.
        let removed = remove_cutlist_property_xml(&restored, "Tube", "Length")
            .unwrap()
            .unwrap();
        let text = std::str::from_utf8(&removed).unwrap();
        assert!(text.contains(r#"Deleted="1" ModifiedByAPI="FALSE""#));
        assert!(!text.contains(r#"ModifiedByAPI="TRUE""#));
    }

    #[test]
    fn changing_an_added_property_keeps_its_mark() {
        let xml = cut_list(LINKED);
        let added = edit(xml.as_bytes(), "Extra", "1");
        let changed = edit(&added, "Extra", "a\r\n\tb");
        let text = std::str::from_utf8(&changed).unwrap();
        assert!(text.contains(
            r#"Description="a&#xA;&#x9;b" Type="Text" AddedByAPI="TRUE" PropertyEditable="TRUE" ModifiedByAPI="TRUE">"#
        ));
        let removed = remove_cutlist_property_xml(&changed, "Tube", "Extra")
            .unwrap()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&removed), xml);
    }
}
