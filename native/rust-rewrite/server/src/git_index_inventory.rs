//! Bounded, read-only Git index v2 inventory. See the Git project format
//! reference: <https://git-scm.com/docs/gitformat-index>.
//! Paths are labels, never resolved or opened. No Git configuration, object
//! database, symlink targets, or extension contents are consulted.

use std::fmt;

use serde::Serialize;
use sha1::{Digest as _, Sha1};

pub const MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_COMPARE_FILE_BYTES: usize = 512 * 1024;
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

/// Equivalence of supplied literal bytes to a single regular index entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileByteComparison {
    Match,
    Modified,
    NotIndexed,
    Unmerged,
    Symlink,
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
    let (payload, count) = checked_payload(raw)?;
    let mut entries = Vec::with_capacity(count);
    visit_entries(payload, count, |entry| {
        entries.push(IndexEntry {
            path: entry.path.to_owned(),
            stage: entry.stage,
            mode: entry.mode,
        });
    })?;
    Ok(Inventory { entries })
}

/// Compare exact supplied bytes with a single regular index entry. The full
/// index is still validated, including checksum, ordering, and extensions.
/// No path is resolved; no filters, EOL conversion, file mode comparison, or
/// Git/configuration/object store access takes place. This is not Git status.
pub fn compare_regular_bytes(
    index_bytes: &[u8],
    exact_relative: &str,
    file_bytes: &[u8],
) -> Result<FileByteComparison, IndexError> {
    if file_bytes.len() > MAX_COMPARE_FILE_BYTES || exact_relative.len() > MAX_PATH_BYTES {
        return Err(IndexError::LimitExceeded);
    }
    safe_path(exact_relative.as_bytes())?;
    let (payload, count) = checked_payload(index_bytes)?;
    let mut selected = None;
    visit_entries(payload, count, |entry| {
        if entry.path == exact_relative {
            selected = Some(entry);
        }
    })?;
    let Some(selected) = selected else {
        return Ok(FileByteComparison::NotIndexed);
    };
    if selected.stage != 0 {
        return Ok(FileByteComparison::Unmerged);
    }
    match selected.mode {
        IndexMode::Symlink => return Ok(FileByteComparison::Symlink),
        IndexMode::Gitlink => return Ok(FileByteComparison::Gitlink),
        IndexMode::Regular | IndexMode::Executable => {}
    }

    let mut digest = Sha1::new();
    digest.update(b"blob ");
    digest.update(file_bytes.len().to_string().as_bytes());
    digest.update(b"\0");
    digest.update(file_bytes);
    Ok(if digest.finalize()[..] == selected.object_id[..] {
        FileByteComparison::Match
    } else {
        FileByteComparison::Modified
    })
}

fn checked_payload(raw: &[u8]) -> Result<(&[u8], usize), IndexError> {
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
    Ok((payload, count))
}

fn visit_entries<'index>(
    mut remaining: &'index [u8],
    count: usize,
    mut visit: impl FnMut(ParsedEntry<'index>),
) -> Result<(), IndexError> {
    let mut previous: Option<(&str, u8)> = None;
    for _ in 0..count {
        let (entry, length) = parse_entry(remaining)?;
        if let Some((previous_path, previous_stage)) = previous
            && (previous_path.as_bytes() > entry.path.as_bytes()
                || (previous_path == entry.path
                    && (previous_stage == 0 || previous_stage >= entry.stage)))
        {
            // The index is unsigned-byte sorted, with ascending merge stages
            // for an exact name. A stage-zero entry cannot coexist with them.
            return Err(IndexError::Malformed);
        }
        previous = Some((entry.path, entry.stage));
        visit(entry);
        remaining = &remaining[length..];
    }
    check_extensions(remaining)
}

/// Private parser state. The index OID is never part of a public result.
struct ParsedEntry<'index> {
    path: &'index str,
    stage: u8,
    mode: IndexMode,
    object_id: &'index [u8],
}

fn parse_entry(raw: &[u8]) -> Result<(ParsedEntry<'_>, usize), IndexError> {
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
        ParsedEntry {
            path,
            stage,
            mode,
            object_id: &header[40..60],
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
    fn compares_exact_git_blob_bytes_without_newline_or_filter_conversion() {
        let mut tracked = entry(b"Readme", 0, 0o100_644);
        let known = hex::decode("3b18e512dba79e4c8300dd08aeb37f8e728b8dad").unwrap();
        tracked[40..60].copy_from_slice(&known);
        let index = envelope(&[tracked], &[]);
        assert_eq!(
            compare_regular_bytes(&index, "Readme", b"hello world\n"),
            Ok(FileByteComparison::Match),
        );
        for different in [
            b"hello world\r\n".as_slice(),
            b"hello world",
            b"hello world\n\0",
        ] {
            assert_eq!(
                compare_regular_bytes(&index, "Readme", different),
                Ok(FileByteComparison::Modified),
            );
        }
        assert_eq!(
            compare_regular_bytes(&index, "readme", b"hello world\n"),
            Ok(FileByteComparison::NotIndexed),
        );
        assert_eq!(
            compare_regular_bytes(&index, "./Readme", b"hello world\n"),
            Err(IndexError::UnsafePath),
        );
        assert_eq!(
            compare_regular_bytes(&index, "Readme", &vec![0; MAX_COMPARE_FILE_BYTES + 1]),
            Err(IndexError::LimitExceeded),
        );
        let inventory = serde_json::to_value(parse_index_v2(&index).unwrap()).unwrap();
        assert_eq!(
            inventory,
            json!({"entries":[{"path":"Readme","stage":0,"mode":"100644"}]})
        );
    }

    #[test]
    fn classifies_nonregular_paths_without_comparing_candidate_bytes() {
        let index = envelope(
            &[
                entry(b"conflict", 1, 0o100_644),
                entry(b"conflict", 2, 0o120_000),
                entry(b"link", 0, 0o120_000),
                entry(b"module", 0, 0o160_000),
            ],
            &[],
        );
        for (path, expected) in [
            ("conflict", FileByteComparison::Unmerged),
            ("link", FileByteComparison::Symlink),
            ("module", FileByteComparison::Gitlink),
            ("unknown", FileByteComparison::NotIndexed),
        ] {
            assert_eq!(
                compare_regular_bytes(&index, path, b"literal"),
                Ok(expected)
            );
        }
    }

    #[test]
    fn exact_comparison_validates_the_whole_index_including_entries_after_a_match() {
        let first = entry(b"a", 0, 0o100_644);
        let bad = envelope(&[first.clone(), entry(b"b/../c", 0, 0o100_644)], &[]);
        assert_eq!(
            compare_regular_bytes(&bad, "a", b"file"),
            Err(IndexError::UnsafePath)
        );
        let split = envelope(std::slice::from_ref(&first), &extension(b"link", &[]));
        assert_eq!(
            compare_regular_bytes(&split, "a", b"file"),
            Err(IndexError::UnsupportedExtension)
        );
        let mut corrupt = envelope(&[first], &[]);
        corrupt[20] ^= 1;
        assert_eq!(
            compare_regular_bytes(&corrupt, "a", b"file"),
            Err(IndexError::InvalidChecksum)
        );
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
