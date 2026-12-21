//! Reader for `uoTempFaceTessData_c` face tessellation meshes in `Contents/VBLists`.

use crate::drawing::{FaceTessellation, Vec3};
use crate::error::{Error, Result};
use crate::internal::byte_reader::{read_u16_le_at, read_u32_le_at};

const FACE_TESS_CLASS: &[u8] = b"uoTempFaceTessData_c";
const MAX_ITEMS: u32 = 20_000_000;

fn read_f32_le_at(data: &[u8], offset: usize) -> Option<f32> {
    let bits = read_u32_le_at(data, offset)?;
    Some(f32::from_bits(bits))
}

#[derive(Clone, Copy, Default)]
struct Descriptor {
    item_size: u32,
    kind: u32,
    flags: u32,
    count: u32,
    payload_offset: usize,
}

struct ParsedTable {
    mesh: FaceTessellation,
    end: usize,
}

struct ModelReference {
    offset: usize,
    stem: String,
}

fn find_model_references(data: &[u8]) -> Vec<ModelReference> {
    let mut references = Vec::new();
    let mut offset = 0usize;
    while offset.saturating_add(4) <= data.len() {
        if data.get(offset..offset.saturating_add(3)) == Some([0xFF, 0xFE, 0xFF].as_slice())
            && let Some(&units_u8) = data.get(offset.saturating_add(3))
        {
            let units = usize::from(units_u8);
            let start = offset.saturating_add(4);
            if units > 0 && units <= data.len().saturating_sub(start) / 2 {
                let mut value = String::with_capacity(units);
                let mut valid = true;
                for i in 0..units {
                    let Some(cp) = read_u16_le_at(data, start.saturating_add(i.saturating_mul(2)))
                    else {
                        valid = false;
                        break;
                    };
                    if cp == 0 || (0xD800..=0xDFFF).contains(&cp) {
                        valid = false;
                        break;
                    }
                    if let Some(ch) = char::from_u32(u32::from(cp)) {
                        value.push(ch);
                    }
                }
                let lower = value.to_ascii_lowercase();
                if valid && (lower.ends_with(".sldprt") || lower.ends_with(".sldasm")) {
                    let filename = value.rsplit(['/', '\\']).next().unwrap_or(&value);
                    let stem = filename
                        .rsplit_once('.')
                        .map_or(filename, |(prefix, _)| prefix);
                    if !stem.is_empty() {
                        references.push(ModelReference {
                            offset,
                            stem: stem.to_owned(),
                        });
                    }
                }
            }
        }
        offset = offset.saturating_add(1);
    }
    references
}

fn model_reference_at(references: &[ModelReference], offset: usize) -> Option<&ModelReference> {
    let pos = references.partition_point(|r| r.offset <= offset);
    pos.checked_sub(1).and_then(|idx| references.get(idx))
}

fn read_descriptors(
    data: &[u8],
    table_offset: usize,
    limit: usize,
) -> Option<([Descriptor; 6], usize)> {
    if limit > data.len() || table_offset >= limit {
        return None;
    }
    let mut descriptors = [Descriptor::default(); 6];
    let mut cursor = table_offset;
    for desc in &mut descriptors {
        if limit.saturating_sub(cursor) < 16 {
            return None;
        }
        desc.item_size = read_u32_le_at(data, cursor)?;
        desc.kind = read_u32_le_at(data, cursor.checked_add(4)?)?;
        desc.flags = read_u32_le_at(data, cursor.checked_add(8)?)?;
        desc.count = read_u32_le_at(data, cursor.checked_add(12)?)?;
        desc.payload_offset = cursor.checked_add(16)?;
        if desc.item_size == 0 || desc.count > MAX_ITEMS {
            return None;
        }
        let payload_bytes = u64::from(desc.item_size).checked_mul(u64::from(desc.count))?;
        let payload_len = usize::try_from(payload_bytes).ok()?;
        if payload_len > limit.saturating_sub(desc.payload_offset) {
            return None;
        }
        cursor = desc.payload_offset.checked_add(payload_len)?;
    }

    let sig =
        |d: Descriptor, sz: u32, kind: u32| d.item_size == sz && d.kind == kind && d.flags == 2;
    if !sig(descriptors[0], 4, 8)
        || !sig(descriptors[1], 12, 100)
        || !sig(descriptors[2], 12, 100)
        || !sig(descriptors[3], 4, 8)
        || !sig(descriptors[4], 4, 8)
        || !sig(descriptors[5], 1, 8)
    {
        return None;
    }
    Some((descriptors, cursor))
}

fn read_vec3_array(data: &[u8], offset: usize, count: u32) -> Option<Vec<Vec3>> {
    let count_usize = usize::try_from(count).ok()?;
    let mut out = Vec::with_capacity(count_usize);
    for i in 0..count_usize {
        let base = offset.checked_add(i.checked_mul(12)?)?;
        let x = f64::from(read_f32_le_at(data, base)?);
        let y = f64::from(read_f32_le_at(data, base.checked_add(4)?)?);
        let z = f64::from(read_f32_le_at(data, base.checked_add(8)?)?);
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return None;
        }
        out.push(Vec3 { x, y, z });
    }
    Some(out)
}

fn expand_strips(strip_lengths: &[u32]) -> Option<Vec<[u32; 3]>> {
    let mut triangles = Vec::new();
    let mut base = 0u32;
    for &len in strip_lengths {
        for idx in 0..len.saturating_sub(2) {
            let i0 = base.checked_add(idx)?;
            let i1 = i0.checked_add(1)?;
            let i2 = i0.checked_add(2)?;
            if idx & 1 == 0 {
                triangles.push([i0, i1, i2]);
            } else {
                triangles.push([i0, i2, i1]);
            }
        }
        base = base.checked_add(len)?;
    }
    Some(triangles)
}

fn parse_table(data: &[u8], table_offset: usize, limit: usize) -> Option<ParsedTable> {
    let (d, end) = read_descriptors(data, table_offset, limit)?;

    let strip_count = usize::try_from(d[0].count).ok()?;
    let mut strip_lengths = Vec::with_capacity(strip_count);
    let mut vertex_total = 0u64;
    let mut endpoint_total = 0u64;
    for i in 0..strip_count {
        let len = read_u32_le_at(data, d[0].payload_offset.checked_add(i.checked_mul(4)?)?)?;
        if len < 3 {
            return None;
        }
        strip_lengths.push(len);
        vertex_total = vertex_total.checked_add(u64::from(len))?;
        endpoint_total =
            endpoint_total.checked_add(u64::from(len).checked_mul(2)?.checked_sub(2)?)?;
    }
    if vertex_total != u64::from(d[1].count)
        || (d[2].count != 0 && d[2].count != d[1].count)
        || u32::try_from(endpoint_total).is_err()
        || d[4].count != d[0].count
    {
        return None;
    }
    for (i, &len) in strip_lengths.iter().enumerate() {
        let expected = len.checked_mul(2)?.checked_sub(2)?;
        if read_u32_le_at(data, d[4].payload_offset.checked_add(i.checked_mul(4)?)?)? != expected {
            return None;
        }
    }
    let no_ep = d[3].count == 0 && d[5].count == 0;
    let full_ep =
        u64::from(d[3].count) == endpoint_total && u64::from(d[5].count) == endpoint_total;
    if !no_ep && !full_ep {
        return None;
    }
    for i in 0..usize::try_from(d[3].count).ok()? {
        if !read_f32_le_at(data, d[3].payload_offset.checked_add(i.checked_mul(4)?)?)?.is_finite() {
            return None;
        }
    }

    let vertices = read_vec3_array(data, d[1].payload_offset, d[1].count)?;
    let normals = read_vec3_array(data, d[2].payload_offset, d[2].count)?;
    let triangles = expand_strips(&strip_lengths)?;
    Some(ParsedTable {
        mesh: FaceTessellation {
            source_offset: 0,
            source_table_offset: u64::try_from(table_offset).unwrap_or(0),
            source_group_offset: 0,
            referenced_document: String::new(),
            vertices,
            normals,
            strip_lengths,
            triangles,
        },
        end,
    })
}

fn find_class_offsets(data: &[u8]) -> Vec<usize> {
    let mut offsets = Vec::new();
    let mut cursor = 0usize;
    while let Some(tail) = data.get(cursor..) {
        let Some(rel) = tail
            .windows(FACE_TESS_CLASS.len())
            .position(|w| w == FACE_TESS_CLASS)
        else {
            break;
        };
        let pos = cursor.saturating_add(rel);
        offsets.push(pos);
        cursor = pos.saturating_add(FACE_TESS_CLASS.len());
    }
    offsets
}

fn attach_provenance(
    mesh: &mut FaceTessellation,
    class_offset: usize,
    table_offset: usize,
    model_refs: &[ModelReference],
) {
    mesh.source_offset = u64::try_from(class_offset).unwrap_or(0);
    if let Some(reference) = model_reference_at(model_refs, table_offset) {
        mesh.referenced_document.clone_from(&reference.stem);
        mesh.source_group_offset = u64::try_from(reference.offset).unwrap_or(0);
    }
}

fn detect_first_table_offset(data: &[u8], header: usize, limit: usize) -> usize {
    if limit.saturating_sub(header) >= 40
        && read_u32_le_at(data, header.saturating_add(8)) == Some(1)
        && read_u32_le_at(data, header.saturating_add(12)) == Some(0)
        && read_u32_le_at(data, header.saturating_add(16)) == Some(0)
        && read_u32_le_at(data, header.saturating_add(20)).is_some_and(|v| v != 0)
        && data
            .get(header.saturating_add(24)..header.saturating_add(40))
            .is_some_and(|s| s.iter().all(|&b| b == 0))
    {
        header.saturating_add(40)
    } else {
        header.saturating_add(8)
    }
}

/// Reads `uoTempFaceTessData_c` descriptor tables from `Contents/VBLists`.
///
/// # Errors
/// Returns [`Error::InvalidFormat`] if `uoTempFaceTessData_c` markers exist but
/// no valid descriptor table could be decoded.
pub fn read_face_tessellations(data: &[u8]) -> Result<Vec<FaceTessellation>> {
    let class_offsets = find_class_offsets(data);
    if class_offsets.is_empty() {
        return Ok(Vec::new());
    }
    let model_refs = find_model_references(data);
    let mut meshes = Vec::new();

    for (class_idx, &class_offset) in class_offsets.iter().enumerate() {
        let header = class_offset.saturating_add(FACE_TESS_CLASS.len());
        let limit = class_offsets
            .get(class_idx.saturating_add(1))
            .copied()
            .unwrap_or(data.len());
        if limit.saturating_sub(header) < 8 {
            continue;
        }
        let tri_count = read_u32_le_at(data, header).unwrap_or(0);
        let strip_count = read_u32_le_at(data, header.saturating_add(4)).unwrap_or(0);
        let table_offset = detect_first_table_offset(data, header, limit);

        let Some(mut first) = parse_table(data, table_offset, limit) else {
            continue;
        };
        if u32::try_from(first.mesh.strip_lengths.len()).ok() != Some(strip_count)
            || u32::try_from(first.mesh.triangles.len()).ok() != Some(tri_count)
        {
            continue;
        }
        attach_provenance(&mut first.mesh, class_offset, table_offset, &model_refs);
        let mut cursor = first.end;
        meshes.push(first.mesh);

        while cursor.saturating_add(4) <= limit {
            if read_u32_le_at(data, cursor) != Some(4) {
                cursor = cursor.saturating_add(1);
                continue;
            }
            if let Some(mut table) = parse_table(data, cursor, limit) {
                attach_provenance(&mut table.mesh, class_offset, cursor, &model_refs);
                cursor = table.end;
                meshes.push(table.mesh);
            } else {
                cursor = cursor.saturating_add(4);
            }
        }
    }

    if meshes.is_empty() {
        return Err(Error::InvalidFormat {
            reason: "uoTempFaceTessData_c was found but no valid descriptor table decoded"
                .to_owned(),
        });
    }
    Ok(meshes)
}
