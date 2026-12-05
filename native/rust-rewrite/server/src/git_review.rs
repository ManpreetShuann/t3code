//! Pure Git patch-header projection for review. The reference is
//! `packages/source-control-core/src/server/diffFileRevisions.ts`.
//! Paths are labels only: never join them to a filesystem path or execute Git.
//! Index IDs may be abbreviated, and a deleted file retains its original label.

use std::collections::HashMap;

const ENTRY: &str = "diff --git ";

#[derive(Debug, Eq, PartialEq)]
pub struct DiffFilePaths {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
}

struct Entry<'a> {
    paths: DiffFilePaths,
    deleted: bool,
    revision: Option<&'a str>,
    in_body: bool,
}

pub fn parse_diff_file_paths(patch: &str) -> Vec<DiffFilePaths> {
    let mut paths = Vec::new();
    visit_entries(patch, |entry, _, _| {
        if entry.paths.old_path.is_some() || entry.paths.new_path.is_some() {
            paths.push(entry.paths);
        }
        true
    });
    paths
}

/// Ordered like the original JS Map: the first occurrence fixes position,
/// and the last indexed occurrence fixes the value.
pub fn parse_diff_file_revisions(patch: &str) -> Vec<(String, &str)> {
    let mut revisions: Vec<(String, &str)> = Vec::new();
    let mut positions = HashMap::new();
    visit_entries(patch, |entry, _, _| {
        let old = entry.paths.old_path;
        let path = if entry.deleted {
            old
        } else {
            entry.paths.new_path.or(old)
        };
        if let (Some(path), Some(revision)) = (path.filter(|p| !p.is_empty()), entry.revision) {
            if let Some(&position) = positions.get(&path) {
                let pair: &mut (String, &str) = &mut revisions[position];
                pair.1 = revision;
            } else {
                positions.insert(path.clone(), revisions.len());
                revisions.push((path, revision));
            }
        }
        true
    });
    revisions
}

/// Select by destination, falling back to the old path only when there is
/// no destination. The returned slice preserves the patch bytes exactly.
pub fn diff_file_section<'a>(patch: &'a str, path: &str) -> Option<&'a str> {
    let mut result = None;
    visit_entries(patch, |entry, start, end| {
        if entry
            .paths
            .new_path
            .as_deref()
            .or(entry.paths.old_path.as_deref())
            == Some(path)
        {
            result = Some(&patch[start..end]);
            false
        } else {
            true
        }
    });
    result
}

fn visit_entries<'a>(patch: &'a str, mut visit: impl FnMut(Entry<'a>, usize, usize) -> bool) {
    let mut pending: Option<(usize, Entry<'a>)> = None;
    let mut offset = 0;
    for framed in patch.split_inclusive('\n') {
        let start = offset;
        offset += framed.len();
        let line = framed.strip_suffix('\n').unwrap_or(framed);
        if let Some(header) = line.strip_prefix(ENTRY) {
            if let Some((from, entry)) = pending.take()
                && !visit(entry, from, start)
            {
                return;
            }
            pending = Some((
                start,
                Entry {
                    paths: header_paths(header),
                    deleted: false,
                    revision: None,
                    in_body: false,
                },
            ));
        } else if let Some((_, entry)) = pending.as_mut()
            && !entry.in_body
        {
            if line.starts_with("@@") {
                entry.in_body = true;
            } else if let Some(index) = line.strip_prefix("index ") {
                entry.revision = index
                    .split_once("..")
                    .and_then(|(_, rest)| rest.split(' ').next())
                    .filter(|head| !head.is_empty());
            } else if line.starts_with("deleted file mode") {
                entry.deleted = true;
            } else if let Some(path) = line
                .strip_prefix("copy from ")
                .or_else(|| line.strip_prefix("rename from "))
            {
                entry.paths.old_path = Some(unquote(path));
            } else if let Some(path) = line
                .strip_prefix("copy to ")
                .or_else(|| line.strip_prefix("rename to "))
            {
                entry.paths.new_path = Some(unquote(path));
            } else if let Some(path) = line.strip_prefix("--- ") {
                entry.paths.old_path = side_path(path, "a/");
            } else if let Some(path) = line.strip_prefix("+++ ") {
                entry.paths.new_path = side_path(path, "b/");
                entry.deleted |= entry.paths.new_path.is_none();
            }
        }
    }
    if let Some((from, entry)) = pending {
        visit(entry, from, patch.len());
    }
}

fn side_path(rest: &str, prefix: &str) -> Option<String> {
    let token = rest.split('\t').next().unwrap_or_default();
    if token == "/dev/null" {
        return None;
    }
    let path = unquote(token);
    Some(
        path.strip_prefix(prefix)
            .map_or(path.clone(), str::to_owned),
    )
}

fn header_paths(rest: &str) -> DiffFilePaths {
    let pair = if rest.starts_with('"') {
        let mut escaped = false;
        let quote = rest.bytes().enumerate().skip(1).find_map(|(at, b)| {
            if escaped {
                escaped = false;
                None
            } else if b == b'\\' {
                escaped = true;
                None
            } else {
                (b == b'"').then_some(at)
            }
        });
        quote.and_then(|end| {
            rest[end + 1..]
                .strip_prefix(' ')
                .map(|b| (&rest[..=end], b))
        })
    } else if rest.ends_with('"') {
        rest.find('"')
            .and_then(|at| rest[..at].strip_suffix(' ').map(|a| (a, &rest[at..])))
    } else {
        None
    };
    if let Some((a, b)) = pair {
        return DiffFilePaths {
            old_path: unquote(a).strip_prefix("a/").map(str::to_owned),
            new_path: unquote(b).strip_prefix("b/").map(str::to_owned),
        };
    }
    let no_paths = DiffFilePaths {
        old_path: None,
        new_path: None,
    };
    if !rest.starts_with("a/") || rest.ends_with('"') {
        return no_paths;
    }
    // Equal sides have only one possible split (at the midpoint). For a
    // rename/copy with ambiguity, wait for the explicit metadata lines.
    let equal = rest
        .len()
        .checked_sub(5)
        .filter(|n| n % 2 == 0)
        .and_then(|n| {
            let split = n / 2 + 2;
            (rest.as_bytes().get(split..split + 3) == Some(b" b/")
                && rest.as_bytes()[2..split] == rest.as_bytes()[split + 3..])
                .then_some(split)
        });
    let split = equal.or_else(|| {
        let mut splits = rest.match_indices(" b/");
        let (first, _) = splits.next()?;
        splits.next().is_none().then_some(first)
    });
    match split {
        Some(split) => DiffFilePaths {
            old_path: Some(rest[2..split].to_owned()),
            new_path: Some(rest[split + 3..].to_owned()),
        },
        None => no_paths,
    }
}

fn unquote(token: &str) -> String {
    let body = token
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(token);
    if !body.contains('\\') {
        return body.to_owned();
    }
    let mut decoded = Vec::with_capacity(body.len());
    let mut at = 0;
    let bytes = body.as_bytes();
    while at < bytes.len() {
        if bytes[at] != b'\\' || at + 1 == bytes.len() {
            decoded.push(bytes[at]);
            at += 1;
            continue;
        }
        let escaped = bytes[at + 1];
        if let Some([a, b, c]) = bytes.get(at + 1..at + 4)
            && [a, b, c].iter().all(|b| (b'0'..=b'7').contains(b))
        {
            // The reference converts octal escapes through Uint8Array.
            decoded.push(
                (((a - b'0') as u16) * 64 + ((b - b'0') as u16) * 8 + (c - b'0') as u16) as u8,
            );
            at += 4;
            continue;
        }
        decoded.push(match escaped {
            b'a' => 7,
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            literal => literal,
        });
        at += 2;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_in_a_hunk_do_not_replace_paths_and_deletions_use_the_old_name() {
        let patch = "diff --git a/old.md b/old.md\ndeleted file mode 100644\nindex aaaaaaa..0000000\n--- a/old.md\n+++ /dev/null\n@@ -1 +0,0 @@\n+++ b/decoy\n";
        assert_eq!(
            parse_diff_file_revisions(patch),
            [("old.md".into(), "0000000")]
        );
        assert_eq!(
            parse_diff_file_paths(patch),
            [DiffFilePaths {
                old_path: Some("old.md".into()),
                new_path: None,
            }]
        );
        assert_eq!(diff_file_section(patch, "old.md"), Some(patch));
        assert_eq!(diff_file_section(patch, "decoy"), None);
    }

    #[test]
    fn quoted_paths_preserve_octal_utf8_bom_and_control_characters() {
        let patch = concat!(
            "diff --git a/old.ts \"b/\\357\\273\\277caf\\303\\251\\t🚀.ts\"\n",
            "index 1111111..2222222 100644\n",
        );
        assert_eq!(
            parse_diff_file_revisions(patch),
            [("\u{feff}café\t🚀.ts".into(), "2222222")]
        );
        assert_eq!(diff_file_section(patch, "\u{feff}café\t🚀.ts"), Some(patch));
    }

    #[test]
    fn ambiguous_header_uses_equal_sides_or_explicit_copy_metadata() {
        let patch = concat!(
            "diff --git a/one b/two.ts b/one b/two.ts\nindex eeeeeee..fffffff\n",
            "diff --git a/source.txt b/folder b/copy.txt\ncopy from source.txt\ncopy to folder b/copy.txt\n",
        );
        assert_eq!(
            parse_diff_file_revisions(patch),
            [("one b/two.ts".into(), "fffffff")]
        );
        assert_eq!(
            parse_diff_file_paths(patch)[1],
            DiffFilePaths {
                old_path: Some("source.txt".into()),
                new_path: Some("folder b/copy.txt".into())
            }
        );
    }

    #[test]
    fn sections_are_ordered_and_select_only_destination_or_void_fallback() {
        let a_to_b = "diff --git a/a.ts b/b.ts\nrename from a.ts\nrename to b.ts\n";
        let b_to_a = "diff --git a/b.ts b/a.ts\nrename from b.ts\nrename to a.ts\n";
        let added =
            "diff --git a/with space b/with space\n--- /dev/null\n+++ b/with space\t2024-01-01";
        let patch = format!("preamble\n{a_to_b}{b_to_a}{added}");
        assert_eq!(diff_file_section(&patch, "a.ts"), Some(b_to_a));
        assert_eq!(diff_file_section(&patch, "b.ts"), Some(a_to_b));
        assert_eq!(diff_file_section(&patch, "with space"), Some(added));
        assert_eq!(parse_diff_file_paths(&patch)[2].old_path, None);
    }

    #[test]
    fn repeated_revision_retains_order_and_invalid_header_does_not_crash() {
        let patch = concat!(
            "diff --git a/a b/a\nindex 111..222\n",
            "diff --git a/b b/b\nindex 333..444\n",
            "diff --git a/a b/a\nindex 111..555\n",
            "diff --git \"a/unterminated\nindex 111..666\n",
        );
        assert_eq!(
            parse_diff_file_revisions(patch),
            [("a".into(), "555"), ("b".into(), "444")]
        );
    }
}
