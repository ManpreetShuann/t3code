//! Pure projection of a withheld file from a supplied GitHub/GitLab patch.
//! Matches the per-file `PullRequestDiffResult` branch of the pinned source;
//! this module does not fetch a patch, contact a forge, or read a repository.

use std::{borrow::Cow, fmt::Write};

use serde::Serialize;

use crate::git_review::diff_file_section;

pub const MAX_WITHHELD_DIFF_BYTES: usize = 32 * 1024 * 1024;
const MAX_HUNK_CONTENT_UNITS: usize = 1_000;
const HUNK_PREFIX_UNITS: usize = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WithheldFileError {
    TooLarge,
    MissingFile,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WithheldFileDiff<'a> {
    pub patch: Cow<'a, str>,
    pub truncated: bool,
    pub next_cursor: Option<&'static str>,
}

/// A cut line gets the original note, not the slice-level truncation flag.
/// A truncated upstream patch cannot satisfy this lookup, even when the
/// requested file appears completely present in the supplied prefix.
pub fn withheld_file_diff<'a>(
    patch: &'a str,
    upstream_truncated: bool,
    path: &str,
) -> Result<WithheldFileDiff<'a>, WithheldFileError> {
    if upstream_truncated || patch.len() > MAX_WITHHELD_DIFF_BYTES {
        return Err(WithheldFileError::TooLarge);
    }
    if path.is_empty() || path.len() > patch.len() {
        return Err(WithheldFileError::MissingFile);
    }
    let section = diff_file_section(patch, path).ok_or(WithheldFileError::MissingFile)?;
    Ok(WithheldFileDiff {
        patch: truncate_hunk_lines(section),
        truncated: false,
        next_cursor: None,
    })
}

fn truncate_hunk_lines(patch: &str) -> Cow<'_, str> {
    let mut in_body = false;
    let mut edited = None::<String>;
    let mut offset = 0;
    for line in patch.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            in_body = false;
        } else if line.starts_with("@@") {
            in_body = true;
        }
        let framed = line.strip_suffix('\n').unwrap_or(line);
        let content = framed.strip_suffix('\r').unwrap_or(framed);
        if in_body && let Some((cut, omitted_units)) = cut_hunk_line(content) {
            let output = edited.get_or_insert_with(|| patch[..offset].to_owned());
            output.push_str(&content[..cut]);
            let _ = write!(
                output,
                " …[{} more characters]",
                comma_grouped(omitted_units)
            );
            output.push_str(&line[content.len()..]);
        } else if let Some(output) = &mut edited {
            output.push_str(line);
        }
        offset += line.len();
    }
    edited.map_or(Cow::Borrowed(patch), Cow::Owned)
}

/// JavaScript counts UTF-16 units, including the +/-/space prefix, and backs
/// up when the boundary would split a surrogate pair.
fn cut_hunk_line(content: &str) -> Option<(usize, usize)> {
    let budget = MAX_HUNK_CONTENT_UNITS + HUNK_PREFIX_UNITS;
    if content.len() <= budget {
        return None;
    }

    let mut units = 0;
    let mut cut = None;
    for (idx, ch) in content.char_indices() {
        let next = units + ch.len_utf16();
        if cut.is_none() && next > budget {
            cut = Some((idx, units));
        }
        units = next;
    }
    cut.map(|(idx, keep)| (idx, units - keep))
}

fn comma_grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    grouped
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn returns_original_slice_result_and_does_not_trim_the_path() {
        let first = "diff --git a/report b/report\nindex 1..2 100644\n";
        let second = "diff --git \"a/report \" \"b/report \"\nindex 2..3 100644\n";
        let patch = format!("preamble\n{first}{second}");
        let result = withheld_file_diff(&patch, false, "report ").unwrap();
        assert!(matches!(result.patch, Cow::Borrowed(_)));
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({"patch": second, "truncated": false, "nextCursor": null})
        );
        assert_eq!(
            withheld_file_diff(&patch, false, "report").unwrap().patch,
            first
        );
    }

    #[test]
    fn destination_only_for_rename_and_old_path_for_deleted_file() {
        let renamed = "diff --git a/before b/after\nsimilarity index 100%\nrename from before\nrename to after\n";
        let deleted = "diff --git a/gone b/gone\ndeleted file mode 100644\n--- a/gone\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone";
        let patch = format!("{renamed}{deleted}");
        assert_eq!(
            withheld_file_diff(&patch, false, "after").unwrap().patch,
            renamed
        );
        assert_eq!(
            withheld_file_diff(&patch, false, "gone").unwrap().patch,
            deleted
        );
        assert_eq!(
            withheld_file_diff(&patch, false, "before"),
            Err(WithheldFileError::MissingFile)
        );
    }

    #[test]
    fn utf16_boundary_notes_preserve_complete_emoji_and_crlf() {
        let header = "diff --git a/a.txt b/a.txt\n@@ -1,3 +1,3 @@\n";
        for ending in ["\n", "\r\n"] {
            let mut patch = header.to_owned();
            let mut expected = header.to_owned();
            for prefix in ['+', '-', ' '] {
                patch.push_str(&format!("{prefix}{}😀z{ending}", "a".repeat(999)));
                expected.push_str(&format!(
                    "{prefix}{} …[3 more characters]{ending}",
                    "a".repeat(999)
                ));
            }
            let result = withheld_file_diff(&patch, false, "a.txt").unwrap();
            assert_eq!(result.patch, expected);
            assert!(!result.truncated);
        }
    }

    #[test]
    fn preserves_headers_full_lines_and_no_newline_and_groups_cut_count() {
        let header = format!(
            "diff --git a/file b/file\nheader {}\n@@ -0 +1,3 @@\n",
            "h".repeat(2_000)
        );
        let full = format!("+{}😀\r\n+{}\n", "a".repeat(998), "b".repeat(1_000));
        let patch = format!("{header}{full}+{}", "c".repeat(2_235));
        let trimmed = format!(
            "{header}{full}+{} …[1,235 more characters]",
            "c".repeat(1_000)
        );
        assert_eq!(
            withheld_file_diff(&patch, false, "file").unwrap().patch,
            trimmed
        );
        let complete = format!("{header}{full}");
        assert!(matches!(
            withheld_file_diff(&complete, false, "file").unwrap().patch,
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn refuses_partial_and_oversized_upstream_before_looking_up_the_path() {
        let patch = "diff --git a/file b/file\n";
        assert_eq!(
            withheld_file_diff(patch, true, "file"),
            Err(WithheldFileError::TooLarge)
        );
        assert_eq!(
            withheld_file_diff(&"X".repeat(MAX_WITHHELD_DIFF_BYTES + 1), false, "file"),
            Err(WithheldFileError::TooLarge)
        );
        assert_eq!(
            withheld_file_diff(patch, false, ""),
            Err(WithheldFileError::MissingFile)
        );
    }
}
