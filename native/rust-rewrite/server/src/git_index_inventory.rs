//! Bounded, read-only Git index v2 inventory. See the Git project format
//! reference: <https://git-scm.com/docs/gitformat-index>.
//! Paths are labels, never resolved or opened. No Git configuration, object
//! database, symlink targets, or extension contents are consulted.

use std::fmt;

use serde::Serialize;
use sha1::{Digest as _, Sha1};

pub const MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 32_768;
const MAX_PATH_BYTES: usize = 4096;
const MAX_COMPONENT_BYTES: usize = 255;
const MAX_OPTIONAL_EXTENSION_BYTES: usize = 512 * 1024;
const MAX_EXTENSIONS: usize = 32;

const HEADER_BYTES: usize = 12;
const CHECKSUM_BYTES: usize = 20;
const FIXED_ENTRY_BYTES: usize = 62;
const NAME_LENGTH_MASK: u16 = 0x0fff;

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Inventory {
    pub entries: Vec<IndexEntry>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct IndexEntry {
    pub path: String,
    pub stage: u8,
    pub mode: IndexMode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum IndexMode {
    #[serde(rename = "100644")]
    Regular,
    #[serde(rename = "100755")]
    Executable,
    #[serde(rename = "120000")]
    Symlink,
    #[serde(rename = "160000")]
    Gitlink,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndexError {
    LimitExceeded,
    Truncated,
    Malformed,
    InvalidChecksum,
    UnsupportedVersion,
    UnsupportedExtension,
    UnsupportedMode,
    UnsafePath,
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::LimitExceeded => "The Git index exceeds the inventory limits.",
            Self::Truncated => "The Git index is truncated.",
            Self::Malformed => "The Git index is malformed.",
            Self::InvalidChecksum => "The Git index checksum is invalid or is not SHA-1.",
            Self::UnsupportedVersion => "Only Git index version 2 is supported.",
            Self::UnsupportedExtension => "The Git index requires an unsupported extension.",
            Self::UnsupportedMode => "The Git index contains an unsupported entry mode.",
            Self::UnsafePath => "The Git index contains an unsupported path.",
        })
    }
}

impl std::error::Error for IndexError {}

/// Accept a complete, checksummed SHA-1 index v2. The checksum establishes
/// format/integrity, not authenticity. Return only ordered path/stage/mode
/// metadata; neither object IDs nor raw bytes enter the public projection.
pub fn parse_index_v2(raw: &[u8]) -> Result<Inventory, IndexError> {
    if raw.len() > MAX_INDEX_BYTES {
        return Err(IndexError::LimitExceeded);
    }
    if raw.len() < HEADER_BYTES + CHECKSUM_BYTES {
        return Err(IndexError::Truncated);
    }
    let (body, checksum) = raw.split_at(raw.len() - CHECKSUM_BYTES);
    if &body[..4] != b"DIRC" {
        return Err(IndexError::Malformed);
    }
    if integer(&body[4..8]) != 2 {
        return Err(IndexError::UnsupportedVersion);
    }
    let count = integer(&body[8..12]) as usize;
    if count > MAX_ENTRIES {
        return Err(IndexError::LimitExceeded);
    }
    if Sha1::digest(body)[..] != checksum[..] {
        return Err(IndexError::InvalidChecksum);
    }
    let payload = &body[HEADER_BYTES..];
    if count > payload.len() / 64 {
        return Err(IndexError::Truncated);
    }
    let mut remaining = payload;
    let mut entries: Vec<IndexEntry> = Vec::with_capacity(count);
    for _ in 0..count {
        let (entry, length) = parse_entry(remaining)?;
        if let Some(previous) = entries.last()
            && (previous.path.as_bytes() > entry.path.as_bytes()
                || (previous.path == entry.path
                    && (previous.stage == 0 || previous.stage >= entry.stage)))
        {
            // The index is unsigned-byte sorted, with ascending merge stages
            // for an exact name. A stage-zero entry cannot coexist with them.
            return Err(IndexError::Malformed);
        }
        entries.push(entry);
        remaining = &remaining[length..];
    }
    check_extensions(remaining)?;
    Ok(Inventory { entries })
}

fn parse_entry(raw: &[u8]) -> Result<(IndexEntry, usize), IndexError> {
    let header = raw.get(..FIXED_ENTRY_BYTES).ok_or(IndexError::Truncated)?;
    let flags = u16::from_be_bytes([header[60], header[61]]);
    if flags & 0x4000 != 0 {
        // Extended entry flags exist only in v3+.
        return Err(IndexError::Malformed);
    }
    let stage = ((flags >> 12) & 3) as u8;
    let name_region = &raw[FIXED_ENTRY_BYTES..];
    let name_length = name_region
        .iter()
        .take(MAX_PATH_BYTES + 1)
        .position(|byte| *byte == 0)
        .ok_or(if name_region.len() > MAX_PATH_BYTES {
            IndexError::LimitExceeded
        } else {
            IndexError::Truncated
        })?;
    if (flags & NAME_LENGTH_MASK) as usize != name_length.min(NAME_LENGTH_MASK as usize) {
        return Err(IndexError::Malformed);
    }
    let used = FIXED_ENTRY_BYTES + name_length;
    let padded = (used + 1).next_multiple_of(8);
    if raw
        .get(used..padded)
        .ok_or(IndexError::Truncated)?
        .iter()
        .any(|byte| *byte != 0)
    {
        return Err(IndexError::Malformed);
    }
    let mode = match integer(&header[24..28]) {
        0o100_644 => IndexMode::Regular,
        0o100_755 => IndexMode::Executable,
        0o120_000 => IndexMode::Symlink,
        0o160_000 => IndexMode::Gitlink,
        _ => return Err(IndexError::UnsupportedMode),
    };
    let path = safe_path(&name_region[..name_length])?;
    Ok((
        IndexEntry {
            path: path.into(),
            stage,
            mode,
        },
        padded,
    ))
}

fn safe_path(bytes: &[u8]) -> Result<&str, IndexError> {
    let path = std::str::from_utf8(bytes).map_err(|_| IndexError::UnsafePath)?;
    if path.chars().any(|ch| {
        ch.is_control()
            || matches!(ch, '\\' | ':' | '\u{061c}' | '\u{200e}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
    }) || path.split('/').any(|component| {
        let alias = component.trim_end_matches([' ', '.']);
        alias.is_empty()
            || alias.eq_ignore_ascii_case(".git")
            || component.len() > MAX_COMPONENT_BYTES
    }) {
        return Err(IndexError::UnsafePath);
    }
    Ok(path)
}

fn check_extensions(mut raw: &[u8]) -> Result<(), IndexError> {
    if raw.len() > MAX_OPTIONAL_EXTENSION_BYTES {
        return Err(IndexError::LimitExceeded);
    }
    let mut seen = Vec::<[u8; 4]>::new();
    while !raw.is_empty() {
        if seen.len() == MAX_EXTENSIONS {
            return Err(IndexError::LimitExceeded);
        }
        let header = raw.get(..8).ok_or(IndexError::Truncated)?;
        let signature = [header[0], header[1], header[2], header[3]];
        if !signature[0].is_ascii_uppercase() {
            // Includes the mandatory split-index "link" and sparse "sdir"
            // formats. Do not interpret a filtered/synthetic inventory.
            return Err(IndexError::UnsupportedExtension);
        }
        if !signature.iter().all(u8::is_ascii_graphic) || seen.contains(&signature) {
            return Err(IndexError::Malformed);
        }
        seen.push(signature);
        let length = integer(&header[4..8]) as usize;
        let record_len = 8_usize
            .checked_add(length)
            .ok_or(IndexError::LimitExceeded)?;
        raw = raw.get(record_len..).ok_or(IndexError::Truncated)?;
    }
    Ok(())
}

fn integer(raw: &[u8]) -> u32 {
    u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(name: &[u8], stage: u16, mode: u32) -> Vec<u8> {
        let mut out = vec![0; FIXED_ENTRY_BYTES];
        out[24..28].copy_from_slice(&mode.to_be_bytes());
        out[40..60].fill(0x88);
        let flags = (stage << 12) | (NAME_LENGTH_MASK as usize).min(name.len()) as u16;
        out[60..62].copy_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(name);
        out.resize((FIXED_ENTRY_BYTES + name.len() + 1).next_multiple_of(8), 0);
        out
    }

    fn envelope(entries: &[Vec<u8>], extensions: &[u8]) -> Vec<u8> {
        let mut raw = b"DIRC".to_vec();
        raw.extend(2_u32.to_be_bytes());
        raw.extend((entries.len() as u32).to_be_bytes());
        for item in entries {
            raw.extend(item);
        }
        raw.extend(extensions);
        add_checksum(raw)
    }

    fn add_checksum(mut raw: Vec<u8>) -> Vec<u8> {
        let checksum = Sha1::digest(&raw);
        raw.extend(checksum);
        raw
    }

    fn extension(signature: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut raw = signature.to_vec();
        raw.extend((data.len() as u32).to_be_bytes());
        raw.extend(data);
        raw
    }

    #[test]
    fn accepts_a_real_format_inventory_with_conflict_stages_and_opaque_extensions() {
        let paths = [
            ("exec", 0, 0o100_755),
            ("merge file", 1, 0o100_644),
            ("merge file", 2, 0o100_755),
            ("merge file", 3, 0o120_000),
            ("vendor/module", 0, 0o160_000),
            ("α/nested", 0, 0o100_644),
        ];
        let entries = paths
            .iter()
            .map(|(path, stage, mode)| entry(path.as_bytes(), *stage, *mode))
            .collect::<Vec<_>>();
        let extras = [
            extension(b"TREE", b"nonprojected"),
            extension(b"X001", &[0, 255]),
        ]
        .concat();
        let inventory = parse_index_v2(&envelope(&entries, &extras)).unwrap();
        let as_json = serde_json::to_value(inventory).unwrap();
        assert_eq!(
            as_json,
            json!({"entries":[
                {"path":"exec","stage":0,"mode":"100755"},
                {"path":"merge file","stage":1,"mode":"100644"},
                {"path":"merge file","stage":2,"mode":"100755"},
                {"path":"merge file","stage":3,"mode":"120000"},
                {"path":"vendor/module","stage":0,"mode":"160000"},
                {"path":"α/nested","stage":0,"mode":"100644"},
            ]})
        );
        assert!(
            parse_index_v2(&envelope(&[], &[]))
                .unwrap()
                .entries
                .is_empty()
        );
    }

    #[test]
    fn rejects_duplicates_unsafe_labels_and_disordered_indexes() {
        for bytes in [
            b"".as_slice(),
            b"/absolute",
            b"sub//empty",
            b"sub/trailing/",
            b"..",
            b"foo/../bar",
            b"./relative",
            b"nested/.GIT./example",
            b"a\\windows",
            b"C:/absolute",
            b"with\ncontrol",
            b"nonutf/\xff",
            "bidi\u{202e}x".as_bytes(),
        ] {
            assert_eq!(
                parse_index_v2(&envelope(&[entry(bytes, 0, 0o100_644)], &[])),
                Err(IndexError::UnsafePath)
            );
        }
        for paths in [
            [("a", 0), ("a", 1)],
            [("a", 2), ("a", 2)],
            [("a", 3), ("a", 1)],
            [("b", 0), ("a", 0)],
        ] {
            let entries = paths.map(|(path, stage)| entry(path.as_bytes(), stage, 0o100_644));
            assert_eq!(
                parse_index_v2(&envelope(&entries, &[])),
                Err(IndexError::Malformed)
            );
        }
    }

    #[test]
    fn validates_checksum_flags_modes_padding_version_and_count() {
        let mut index = envelope(&[entry(b"p", 0, 0o100_644)], &[]);
        index[16] ^= 1;
        assert_eq!(parse_index_v2(&index), Err(IndexError::InvalidChecksum));
        assert_eq!(parse_index_v2(&index[..19]), Err(IndexError::Truncated));
        index[7] = 3;
        assert_eq!(parse_index_v2(&index), Err(IndexError::UnsupportedVersion));

        let mut padded = entry(b"long", 0, 0o100_644);
        *padded.last_mut().unwrap() = 1;
        assert_eq!(
            parse_index_v2(&envelope(&[padded], &[])),
            Err(IndexError::Malformed)
        );

        let mut wrong_length = entry(b"x", 0, 0o100_644);
        wrong_length[61] = 2;
        assert_eq!(
            parse_index_v2(&envelope(&[wrong_length], &[])),
            Err(IndexError::Malformed)
        );

        let mut extended_v2 = entry(b"x", 0, 0o100_644);
        extended_v2[60] |= 0x40;
        assert_eq!(
            parse_index_v2(&envelope(&[extended_v2], &[])),
            Err(IndexError::Malformed)
        );

        assert_eq!(
            parse_index_v2(&envelope(&[entry(b"sparse", 0, 0o040_000)], &[])),
            Err(IndexError::UnsupportedMode)
        );
        let mut oversized_count = b"DIRC\0\0\0\x02".to_vec();
        oversized_count.extend((MAX_ENTRIES as u32 + 1).to_be_bytes());
        assert_eq!(
            parse_index_v2(&add_checksum(oversized_count)),
            Err(IndexError::LimitExceeded)
        );

        let short_count = add_checksum(b"DIRC\0\0\0\x02\0\0\0\x01".to_vec());
        assert_eq!(parse_index_v2(&short_count), Err(IndexError::Truncated));
    }

    #[test]
    fn extension_headers_are_bounded_and_required_extensions_fail_closed() {
        for signature in [b"link", b"sdir", b"test"] {
            assert_eq!(
                parse_index_v2(&envelope(&[], &extension(signature, b"x"))),
                Err(IndexError::UnsupportedExtension)
            );
        }
        assert_eq!(
            parse_index_v2(&envelope(&[], b"TREE")),
            Err(IndexError::Truncated)
        );
        assert_eq!(
            parse_index_v2(&envelope(&[], b"TREE\0\0\0\x01")),
            Err(IndexError::Truncated)
        );
        let duplicate = [extension(b"TREE", b"a"), extension(b"TREE", b"b")].concat();
        assert_eq!(
            parse_index_v2(&envelope(&[], &duplicate)),
            Err(IndexError::Malformed)
        );
        let oversized = extension(b"HELP", &vec![0; MAX_OPTIONAL_EXTENSION_BYTES]);
        assert_eq!(
            parse_index_v2(&envelope(&[], &oversized)),
            Err(IndexError::LimitExceeded)
        );
        assert_eq!(
            parse_index_v2(&vec![0; MAX_INDEX_BYTES + 1]),
            Err(IndexError::LimitExceeded)
        );
    }

    #[test]
    fn verifies_length_mask_for_names_over_4094_bytes() {
        let name = vec!["a".repeat(255); 16].join("/");
        assert_eq!(name.len(), 4095);
        let parsed =
            parse_index_v2(&envelope(&[entry(name.as_bytes(), 0, 0o100_644)], &[])).unwrap();
        assert_eq!(parsed.entries[0].path, name);
        let too_long = format!("{name}/ab");
        assert_eq!(
            parse_index_v2(&envelope(&[entry(too_long.as_bytes(), 0, 0o100_644)], &[])),
            Err(IndexError::LimitExceeded)
        );
    }
}
