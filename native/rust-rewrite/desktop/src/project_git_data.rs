//! Strict response shape for the explicitly enabled read-only Git index.
//! Paths are labels only; they are never joined onto a desktop directory.

use serde::Deserialize;
use uuid::{Uuid, Variant, Version};

pub(super) const MAX_BODY: u64 = 32 * 1024;
const MAX_ENTRIES: usize = 128;
const MAX_PATH_BYTES: usize = 4096;
const MAX_COMPONENT_BYTES: usize = 255;
pub(super) const INVALID: &str = "The server returned an invalid Git index inventory.";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectGitInventory {
    pub entries: Vec<ProjectGitEntry>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectGitEntry {
    pub path: String,
    pub stage: u8,
    pub mode: String,
}

pub(super) fn endpoint(project_id: &str) -> Result<String, &'static str> {
    if project_id.len() != 36
        || !Uuid::try_parse(project_id).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == project_id
        })
    {
        return Err("The native Git project ID is invalid.");
    }
    Ok(format!(
        "/api/native-projects/projects/{project_id}/git-index"
    ))
}

impl ProjectGitInventory {
    pub(super) fn checked(self) -> Result<Self, &'static str> {
        if self.entries.len() > MAX_ENTRIES {
            return Err(INVALID);
        }
        for entry in &self.entries {
            if !valid_path(&entry.path)
                || entry.stage > 3
                || !matches!(
                    entry.mode.as_str(),
                    "100644" | "100755" | "120000" | "160000"
                )
            {
                return Err(INVALID);
            }
        }
        if self.entries.windows(2).any(|window| {
            let [left, right] = window else {
                return false;
            };
            left.path.as_bytes() > right.path.as_bytes()
                || (left.path == right.path && (left.stage == 0 || left.stage >= right.stage))
        }) {
            return Err(INVALID);
        }
        Ok(self)
    }
}

fn valid_path(path: &str) -> bool {
    path.len() <= MAX_PATH_BYTES
        && !path.chars().any(|ch| {
            ch.is_control()
                || matches!(ch, '\\' | ':' | '\u{061c}' | '\u{200e}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        })
        && !path.split('/').any(|component| {
            let alias = component.trim_end_matches([' ', '.']);
            alias.is_empty()
                || alias.eq_ignore_ascii_case(".git")
                || component.len() > MAX_COMPONENT_BYTES
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry(path: &str, stage: u8, mode: &str) -> ProjectGitEntry {
        ProjectGitEntry {
            path: path.into(),
            stage,
            mode: mode.into(),
        }
    }

    fn check(entries: Vec<ProjectGitEntry>) -> Result<ProjectGitInventory, &'static str> {
        ProjectGitInventory {
            entries,
            truncated: false,
        }
        .checked()
    }

    #[test]
    fn canonical_v4_id_is_the_only_url_component_accepted() {
        let id = "542c0a1c-aaba-4a45-8739-2d5a344ff567";
        assert_eq!(
            endpoint(id),
            Ok(
                "/api/native-projects/projects/542c0a1c-aaba-4a45-8739-2d5a344ff567/git-index"
                    .into()
            )
        );
        for invalid in [
            "",
            "../",
            "http://127.0.0.1",
            "542C0A1C-AABA-4A45-8739-2D5A344FF567",
            "542c0a1c-aaba-1a45-8739-2d5a344ff567",
            "542c0a1c-aaba-4a45-4739-2d5a344ff567",
        ] {
            assert!(endpoint(invalid).is_err());
        }
    }

    #[test]
    fn validates_stage_mode_and_title_safe_relative_labels() {
        assert!(
            check(vec![
                entry("merge.txt", 1, "100644"),
                entry("merge.txt", 2, "100644"),
                entry("merge.txt", 3, "100644"),
                entry("src/Café file.rs", 0, "100644"),
                entry("src/link", 0, "120000"),
                entry("tools/build", 0, "100755"),
                entry("vendor/child", 0, "160000"),
            ])
            .is_ok()
        );
        for path in [
            "",
            "/abs",
            "../x",
            "a/./b",
            "a/.GiT/config",
            "a/.git./config",
            "a/.Git /config",
            "a/   /b",
            "line\u{2028}separator",
            "bom\u{feff}",
            "a//b",
            "a/",
            "C:path",
            "a\\b",
            "escape\u{202e}.txt",
            "bad\u{1b}",
            &"a".repeat(MAX_COMPONENT_BYTES + 1),
            &"path/".repeat(MAX_PATH_BYTES / 4),
        ] {
            assert_eq!(check(vec![entry(path, 0, "100644")]), Err(INVALID));
        }
        for entries in [
            vec![entry("z", 0, "100644"), entry("a", 0, "100644")],
            vec![entry("x", 4, "100644")],
            vec![entry("x", 0, "040000")],
            vec![entry("x", 1, "100644"), entry("x", 1, "100755")],
            vec![entry("x", 1, "100644"), entry("x", 0, "100644")],
            vec![entry("x", 0, "100644"), entry("x", 2, "100644")],
        ] {
            assert_eq!(check(entries), Err(INVALID));
        }
    }

    #[test]
    fn requires_exact_bounded_wire_shape_and_boolean_truncation() {
        for invalid in [
            json!({"entries":[]}),
            json!({"entries":[],"truncated":"true"}),
            json!({"entries":[],"truncated":false,"workspaceRoot":"/private"}),
            json!({"entries":[{"path":"x","stage":0,"mode":"100644","oid":"extra"}],"truncated":false}),
            json!({"entries":[{"path":"x","stage":0,"mode":100644}],"truncated":false}),
        ] {
            assert!(serde_json::from_value::<ProjectGitInventory>(invalid).is_err());
        }
        let entries = (0..=MAX_ENTRIES)
            .map(|i| entry(&format!("{i:03}.txt"), 0, "100644"))
            .collect();
        assert_eq!(check(entries), Err(INVALID));
        let empty: ProjectGitInventory =
            serde_json::from_value(json!({"entries":[],"truncated":false})).unwrap();
        assert!(empty.checked().is_ok());
    }
}
