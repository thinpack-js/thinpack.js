//! Binary section scanning helpers for WebAssembly modules.

use rustc_hash::FxHashMap;

pub(super) fn read_leb(bytes: &[u8], mut offset: usize) -> Option<(u32, usize)> {
    let start = offset;
    let mut result = 0_u32;
    let mut shift = 0_u32;
    while offset < bytes.len() && shift < 35 {
        let byte = bytes[offset];
        offset += 1;
        if shift == 28 && (byte & 0xf0) != 0 {
            return None;
        }
        result |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some((result, offset - start));
        }
        shift += 7;
    }
    None
}

fn wasm_section_bytes(bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut sections = Vec::new();
    if bytes.len() < 8 || &bytes[..4] != b"\0asm" {
        return sections;
    }
    let mut offset = 8;
    while offset < bytes.len() {
        let id = bytes[offset];
        offset += 1;
        let Some((size, len)) = read_leb(bytes, offset) else {
            break;
        };
        offset += len;
        let Some(end) = offset.checked_add(size as usize) else {
            break;
        };
        if end > bytes.len() {
            break;
        }
        sections.push((id, &bytes[offset..end]));
        offset = end;
    }
    sections
}

fn export_indices_by_kind(bytes: &[u8], target_kind: u8) -> FxHashMap<String, u32> {
    let mut indices = FxHashMap::default();
    for (id, section) in wasm_section_bytes(bytes) {
        if id != 7 {
            continue;
        }
        let Some((count, mut offset)) = read_leb(section, 0) else {
            continue;
        };
        for _ in 0..count {
            let Some((name_len, len)) = read_leb(section, offset) else {
                break;
            };
            offset += len;
            let Some(name_end) = offset
                .checked_add(name_len as usize)
                .filter(|end| *end <= section.len())
            else {
                break;
            };
            let name = String::from_utf8_lossy(&section[offset..name_end]).into_owned();
            offset = name_end;
            let Some(&kind) = section.get(offset) else {
                break;
            };
            offset += 1;
            let Some((index, len)) = read_leb(section, offset) else {
                break;
            };
            offset += len;
            if kind == target_kind {
                indices.insert(name, index);
            }
        }
    }
    indices
}

pub(super) fn export_function_indices(bytes: &[u8]) -> FxHashMap<String, u32> {
    export_indices_by_kind(bytes, 0)
}

pub(super) fn export_memory_indices(bytes: &[u8]) -> FxHashMap<String, u32> {
    export_indices_by_kind(bytes, 2)
}

pub(super) fn custom_sections<'a>(bytes: &'a [u8], wanted: &str) -> Vec<&'a [u8]> {
    let mut result = Vec::new();
    for (id, section) in wasm_section_bytes(bytes) {
        if id != 0 {
            continue;
        }
        let Some((name_len, name_offset)) = read_leb(section, 0) else {
            continue;
        };
        let Some(name_end) = name_offset
            .checked_add(name_len as usize)
            .filter(|end| *end <= section.len())
        else {
            continue;
        };
        if String::from_utf8_lossy(&section[name_offset..name_end]) == wanted {
            result.push(&section[name_end..]);
        }
    }
    result
}
