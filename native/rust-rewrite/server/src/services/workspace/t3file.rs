//! The two parts of `t3.json` this family reads: `ignoreRepositories` and `worktreeLayout`.
//!
//! The original decodes the whole file with `parseT3ProjectFile`, which returns `null` when any
//! field fails its schema. That is reproduced: a file this parser refuses yields `None`, so a
//! malformed `worktreeLayout` hides the layout commands instead of running an unchecked string.

use serde_json::Value;

const COMMAND_MAX: usize = 4096;
const PATH_MAX: usize = 512;
const MAX_SCRIPTS: usize = 50;

pub const T3_PROJECT_FILE_NAME: &str = "t3.json";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct T3ProjectFile {
    pub ignore_repositories: Vec<String>,
    pub worktree_layout: Option<WorktreeLayout>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct WorktreeLayout {
    pub create: String,
    pub remove: Option<String>,
}

/// `fromLenientJson`: JSON with `//` and `/* */` comments and trailing commas removed first.
/// String literals are passed through untouched, so a `//` inside a URL survives.
pub fn strip_lenient(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        match ch {
            '"' => {
                out.push('"');
                while let Some((_, inner)) = chars.next() {
                    out.push(inner);
                    if inner == '\\' {
                        if let Some((_, escaped)) = chars.next() {
                            out.push(escaped);
                        }
                    } else if inner == '"' {
                        break;
                    }
                }
            }
            '/' if matches!(chars.peek(), Some((_, '/'))) => {
                for (_, inner) in chars.by_ref() {
                    if inner == '\n' || inner == '\r' {
                        out.push(inner);
                        break;
                    }
                }
                out.push(' ');
            }
            '/' if matches!(chars.peek(), Some((_, '*'))) => {
                chars.next();
                let mut star = false;
                for (_, inner) in chars.by_ref() {
                    if star && inner == '/' {
                        break;
                    }
                    star = inner == '*';
                }
                out.push(' ');
            }
            other => out.push(other),
        }
    }
    drop_trailing_commas(&out)
}

/// Removes a comma that precedes `}` or `]`. A comma right after an opener trails nothing, so it
/// is left in place for the JSON parser to refuse, as the original leaves it.
fn drop_trailing_commas(input: &str) -> String {
    let bytes: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut index = 0usize;
    while index < bytes.len() {
        let ch = bytes[index];
        if ch == '"' {
            out.push(ch);
            index += 1;
            while index < bytes.len() {
                let inner = bytes[index];
                out.push(inner);
                index += 1;
                if inner == '\\' {
                    if index < bytes.len() {
                        out.push(bytes[index]);
                        index += 1;
                    }
                } else if inner == '"' {
                    break;
                }
            }
            continue;
        }
        if ch == ',' {
            let mut look = index + 1;
            while look < bytes.len() && bytes[look].is_whitespace() {
                look += 1;
            }
            if look < bytes.len() && (bytes[look] == '}' || bytes[look] == ']') {
                index += 1;
                continue;
            }
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// `trimmedNonEmpty`: trimmed, then refused when empty or over `max`.
fn trimmed_non_empty(value: &Value, max: usize) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty() && text.encode_utf16().count() <= max).then(|| text.to_owned())
}

/// `parseT3ProjectFile`: `None` for text that is not an object, or whose fields this family reads
/// fail their schema. Unknown keys are ignored, as Effect's default excess-property mode does.
pub fn parse(contents: &str) -> Option<T3ProjectFile> {
    let value: Value = serde_json::from_str(&strip_lenient(contents)).ok()?;
    let object = value.as_object()?;
    let mut file = T3ProjectFile::default();
    if let Some(entries) = object.get("ignoreRepositories") {
        let list = entries.as_array()?;
        for entry in list {
            file.ignore_repositories.push(entry.as_str()?.to_owned());
        }
    }
    if let Some(scripts) = object.get("scripts") {
        // Only its length matters here, but the whole file is refused when it fails.
        if scripts.as_array()?.len() > MAX_SCRIPTS {
            return None;
        }
    }
    for (key, max) in [
        ("iconPath", PATH_MAX),
        ("worktreeSparsePatternsPath", PATH_MAX),
    ] {
        if let Some(entry) = object.get(key) {
            trimmed_non_empty(entry, max)?;
        }
    }
    if let Some(layout) = object.get("worktreeLayout") {
        let fields = layout.as_object()?;
        let create = trimmed_non_empty(fields.get("create")?, COMMAND_MAX)?;
        let remove = match fields.get("remove") {
            None => None,
            Some(entry) => Some(trimmed_non_empty(entry, COMMAND_MAX)?),
        };
        file.worktree_layout = Some(WorktreeLayout { create, remove });
    }
    Some(file)
}

/// Reads and parses the project file in `root`; `None` when it is absent or refused.
pub fn read(root: &std::path::Path) -> Option<T3ProjectFile> {
    parse(&std::fs::read_to_string(root.join(T3_PROJECT_FILE_NAME)).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_trailing_commas_are_removed_but_strings_are_kept() {
        let file = parse(
            r#"{
              // the layout
              "worktreeLayout": { "create": "make tree" }, /* done */
              "iconPath": "https://example.com/a//b.svg",
            }"#,
        )
        .expect("parses");
        assert_eq!(
            file.worktree_layout,
            Some(WorktreeLayout {
                create: "make tree".to_owned(),
                remove: None
            })
        );
    }

    #[test]
    fn a_blank_create_command_refuses_the_whole_file() {
        assert_eq!(parse(r#"{"worktreeLayout": {"create": "  "}}"#), None);
        assert_eq!(parse(r#"{"worktreeLayout": {"remove": "rm"}}"#), None);
    }

    #[test]
    fn ignore_repositories_must_all_be_strings() {
        assert_eq!(parse(r#"{"ignoreRepositories": ["a", 2]}"#), None);
        assert_eq!(
            parse(r#"{"ignoreRepositories": ["vendor/big"]}"#)
                .expect("parses")
                .ignore_repositories,
            vec!["vendor/big".to_owned()]
        );
    }

    #[test]
    fn a_comma_right_after_an_opener_is_still_refused() {
        assert_eq!(parse("{,\"ignoreRepositories\": []}"), None);
    }
}
