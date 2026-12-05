//! Bounded parser for `git status --porcelain=v2 --branch -z`.
//! Paths are opaque bytes: never trim, shell-expand, split, or open them. This
//! only supplies the branch and changed paths underlying `VcsStatusLocalResult`
//! in packages/contracts/src/git.ts; line counts and remote metadata are separate.

use std::{error::Error, fmt};

pub const MAX_STATUS_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_STATUS_ENTRIES: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusError {
    Limit,
    Malformed,
}

impl fmt::Display for StatusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Limit => "Git status exceeded the parser limits.",
            Self::Malformed => "Invalid or truncated Git porcelain v2 status.",
        })
    }
}
impl Error for StatusError {}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct GitStatus<'a> {
    /// None for detached HEAD or input without branch headers.
    pub ref_name: Option<&'a [u8]>,
    pub detached: bool,
    pub unborn: bool,
    pub oid: Option<&'a [u8]>,
    pub upstream: Option<&'a [u8]>,
    pub ahead_behind: Option<(u32, u32)>,
    pub entries: Vec<StatusEntry<'a>>,
}

impl GitStatus<'_> {
    pub fn has_working_tree_changes(&self) -> bool {
        self.entries.iter().any(|e| e.kind != EntryKind::Ignored)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Ordinary,
    RenameOrCopy,
    Unmerged,
    Untracked,
    Ignored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmoduleState {
    pub commit_changed: bool,
    pub tracked_changes: bool,
    pub untracked_changes: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct StatusEntry<'a> {
    pub kind: EntryKind,
    pub path: &'a [u8],
    pub original_path: Option<&'a [u8]>,
    /// Original non-blank X/Y letters, or None for unchanged/not applicable.
    pub index: Option<char>,
    pub worktree: Option<char>,
    pub submodule: Option<SubmoduleState>,
    pub similarity: Option<(char, u8)>,
}

fn oid(bytes: &[u8]) -> bool {
    matches!(bytes.len(), 40 | 64) && bytes.iter().all(|b| b.is_ascii_hexdigit())
}

fn ascii_number(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn path(bytes: &[u8]) -> Result<&[u8], StatusError> {
    (!bytes.is_empty())
        .then_some(bytes)
        .ok_or(StatusError::Malformed)
}

fn change(byte: u8) -> Result<Option<char>, StatusError> {
    match byte {
        b'.' => Ok(None),
        b'A' | b'M' | b'T' | b'D' | b'R' | b'C' | b'U' => Ok(Some(char::from(byte))),
        _ => Err(StatusError::Malformed),
    }
}

fn submodule(field: &[u8]) -> Result<Option<SubmoduleState>, StatusError> {
    match field {
        b"N..." => Ok(None),
        [
            b'S',
            c @ (b'C' | b'.'),
            m @ (b'M' | b'.'),
            u @ (b'U' | b'.'),
        ] => Ok(Some(SubmoduleState {
            commit_changed: *c == b'C',
            tracked_changes: *m == b'M',
            untracked_changes: *u == b'U',
        })),
        _ => Err(StatusError::Malformed),
    }
}

fn record<'a>(
    row: &'a [u8],
    records: &mut impl Iterator<Item = &'a [u8]>,
) -> Result<StatusEntry<'a>, StatusError> {
    let (kind, modes, oids, rename) = match row {
        [b'?', b' ', bytes @ ..] | [b'!', b' ', bytes @ ..] => {
            return Ok(StatusEntry {
                kind: if row[0] == b'?' {
                    EntryKind::Untracked
                } else {
                    EntryKind::Ignored
                },
                path: path(bytes)?,
                original_path: None,
                index: None,
                worktree: None,
                submodule: None,
                similarity: None,
            });
        }
        [b'1', b' ', ..] => (EntryKind::Ordinary, 3, 2, false),
        [b'2', b' ', ..] => (EntryKind::RenameOrCopy, 3, 2, true),
        [b'u', b' ', ..] => (EntryKind::Unmerged, 4, 3, false),
        _ => return Err(StatusError::Malformed),
    };
    let mut fields = row[2..].splitn(3 + modes + oids + usize::from(rename), |b| *b == b' ');
    let Some([x, y]) = fields.next() else {
        return Err(StatusError::Malformed);
    };
    let index = change(*x)?;
    let worktree = change(*y)?;
    if index.is_none() && worktree.is_none() {
        return Err(StatusError::Malformed);
    }
    let submodule = submodule(fields.next().ok_or(StatusError::Malformed)?)?;
    for _ in 0..modes {
        let mode = fields.next().ok_or(StatusError::Malformed)?;
        if mode.len() != 6 || !mode.iter().all(|b| matches!(b, b'0'..=b'7')) {
            return Err(StatusError::Malformed);
        }
    }
    for _ in 0..oids {
        if !fields.next().is_some_and(oid) {
            return Err(StatusError::Malformed);
        }
    }
    let similarity = if rename {
        let score = fields.next().ok_or(StatusError::Malformed)?;
        let Some((kind @ (b'R' | b'C'), value)) = score.split_first() else {
            return Err(StatusError::Malformed);
        };
        let value = ascii_number(value)
            .filter(|v| *v <= 100)
            .ok_or(StatusError::Malformed)?;
        Some((char::from(*kind), value as u8))
    } else {
        None
    };
    let target = path(fields.next().ok_or(StatusError::Malformed)?)?;
    let original_path = if rename {
        Some(path(records.next().ok_or(StatusError::Malformed)?)?)
    } else {
        None
    };
    Ok(StatusEntry {
        kind,
        path: target,
        original_path,
        index,
        worktree,
        submodule,
        similarity,
    })
}

/// Parses complete command output. Success, repository existence and command
/// exit codes are preconditions of the caller, not deductions from empty bytes.
pub fn parse_porcelain_v2(input: &[u8]) -> Result<GitStatus<'_>, StatusError> {
    if input.len() > MAX_STATUS_BYTES {
        return Err(StatusError::Limit);
    }
    let mut status = GitStatus::default();
    if input.is_empty() {
        return Ok(status);
    }
    let body = input.strip_suffix(b"\0").ok_or(StatusError::Malformed)?;
    let mut records = body.split(|b| *b == 0);
    while let Some(row) = records.next() {
        if let Some(header) = row.strip_prefix(b"# ") {
            if !status.entries.is_empty() {
                return Err(StatusError::Malformed);
            }
            if let Some(head) = header.strip_prefix(b"branch.head ") {
                if status.ref_name.is_some() || status.detached {
                    return Err(StatusError::Malformed);
                }
                if head == b"(detached)" {
                    status.detached = true;
                } else {
                    status.ref_name = Some(path(head)?);
                }
            } else if let Some(value) = header.strip_prefix(b"branch.oid ") {
                if status.oid.is_some() || status.unborn {
                    return Err(StatusError::Malformed);
                }
                if value == b"(initial)" {
                    status.unborn = true;
                } else if oid(value) {
                    status.oid = Some(value);
                } else {
                    return Err(StatusError::Malformed);
                }
            } else if let Some(upstream) = header.strip_prefix(b"branch.upstream ") {
                if status.upstream.replace(path(upstream)?).is_some() {
                    return Err(StatusError::Malformed);
                }
            } else if let Some(ab) = header.strip_prefix(b"branch.ab ") {
                if status.ahead_behind.is_some() {
                    return Err(StatusError::Malformed);
                }
                let mut parts = ab.splitn(2, |b| *b == b' ');
                let ahead = parts
                    .next()
                    .and_then(|s| s.strip_prefix(b"+"))
                    .and_then(ascii_number);
                let behind = parts
                    .next()
                    .and_then(|s| s.strip_prefix(b"-"))
                    .and_then(ascii_number);
                status.ahead_behind = Some(ahead.zip(behind).ok_or(StatusError::Malformed)?);
            }
            // Git specifies ignoring headers not understood by clients.
        } else {
            if status.entries.len() == MAX_STATUS_ENTRIES {
                return Err(StatusError::Limit);
            }
            status.entries.push(record(row, &mut records)?);
        }
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "1234567890abcdef1234567890abcdef12345678";

    #[test]
    fn parses_branch_and_index_worktree_split() {
        let data = format!(
            "# branch.oid {A}\0# branch.head feature/demo\0# branch.upstream origin/main\0# branch.ab +2 -3\0# stash 1\0\
             1 M. N... 100644 100644 100644 {A} {A} staged.txt\0\
             1 .M SCMU 160000 160000 160000 {A} {A} submodule with spaces\0"
        );
        let status = parse_porcelain_v2(data.as_bytes()).unwrap();
        assert_eq!(status.oid, Some(A.as_bytes()));
        assert_eq!(status.ref_name, Some(b"feature/demo".as_slice()));
        assert_eq!(status.upstream, Some(b"origin/main".as_slice()));
        assert_eq!(status.ahead_behind, Some((2, 3)));
        assert_eq!(
            (status.entries[0].index, status.entries[0].worktree),
            (Some('M'), None)
        );
        assert_eq!(
            (status.entries[1].index, status.entries[1].worktree),
            (None, Some('M'))
        );
        assert_eq!(
            status.entries[1].submodule,
            Some(SubmoduleState {
                commit_changed: true,
                tracked_changes: true,
                untracked_changes: true,
            })
        );
        assert!(status.has_working_tree_changes());
    }

    #[test]
    fn preserves_nul_delimited_rename_conflict_and_raw_paths() {
        let data = format!(
            "# branch.head (detached)\0\
             2 R. N... 100644 100644 100644 {A} {A} R100  to\nfile\0? old filename\0\
             u UU N... 100644 100644 100644 100644 {A} {A} {A} conflict\0"
        );
        let mut bytes = data.into_bytes();
        bytes.extend_from_slice(b"? \xff-new\0! ignored\0");
        let status = parse_porcelain_v2(&bytes).unwrap();
        assert!(status.detached);
        assert_eq!(status.ref_name, None);
        assert_eq!(status.entries[0].path, b" to\nfile");
        assert_eq!(
            status.entries[0].original_path,
            Some(b"? old filename".as_slice())
        );
        assert_eq!(status.entries[0].similarity, Some(('R', 100)));
        assert_eq!(status.entries[1].kind, EntryKind::Unmerged);
        assert_eq!(status.entries[1].index, Some('U'));
        assert_eq!(status.entries[2].path, b"\xff-new");
        assert_eq!(status.entries[2].kind, EntryKind::Untracked);
        assert_eq!(status.entries[3].kind, EntryKind::Ignored);
    }

    #[test]
    fn handles_empty_or_unborn_status_and_ignored_files() {
        assert!(!parse_porcelain_v2(b"").unwrap().has_working_tree_changes());
        let status =
            parse_porcelain_v2(b"# branch.oid (initial)\0# branch.head main\0! ignored\0").unwrap();
        assert!(status.unborn);
        assert_eq!(status.oid, None);
        assert_eq!(status.ref_name, Some(b"main".as_slice()));
        assert!(!status.has_working_tree_changes());
    }

    #[test]
    fn rejects_truncation_malformed_fields_and_excess() {
        let rename = format!("2 R. N... 100644 100644 100644 {A} {A} R100 target\0");
        for data in [
            b"? torn".as_slice(),
            b"1 M. N... 100644\0",
            b"# branch.ab +a -1\0",
            b"? \0",
            b"\0",
            rename.as_bytes(),
        ] {
            assert_eq!(parse_porcelain_v2(data), Err(StatusError::Malformed));
        }
        assert_eq!(
            parse_porcelain_v2(&vec![b'x'; MAX_STATUS_BYTES + 1]),
            Err(StatusError::Limit)
        );
        assert_eq!(
            parse_porcelain_v2(&b"? file\0".repeat(MAX_STATUS_ENTRIES + 1)),
            Err(StatusError::Limit)
        );
    }
}
