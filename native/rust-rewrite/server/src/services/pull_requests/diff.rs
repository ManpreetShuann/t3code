//! `POST /api/pull-requests/diff`: `PullRequestService.diff` over the GitHub provider's
//! `getPullRequestDiff`.
//!
//! GitHub answers a whole diff in one read unless it is too large, in which case the paged files
//! API supplies the patch thirty files at a time, with a cursor that is the next page number. A
//! file the pages withhold is cut out of the whole diff on request. Other hosts are refused: their
//! diff readers are not ported. The original's read cache is not kept, so every call reads.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::decode::{Payload, Reference, trim_js};
use super::errors;
use super::gh::{self, Credential, TextFailure};
use super::projects::{self, Target};
use crate::git_patch_preview::{WithheldFileError, withheld_file_diff};

const OPERATION: &str = "diff";
const DIFF_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const WITHHELD_FILE_DIFF_MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
const DIFF_FILES_PAGE_SIZE: usize = 30;
const DIFF_TIMEOUT: Duration = Duration::from_secs(60);
const DIFF_MEDIA_TYPE: &str = "application/vnd.github.diff";
const COMMIT_PAGES: usize = 3;

pub struct FilesPatch {
    pub patch: String,
    pub truncated: bool,
    pub raw_count: usize,
    pub omitted: Vec<Value>,
}

/// `quoteGitPatchPath`: Git's quoting of a name that holds a control character, a quote or a
/// backslash.
pub fn quote_git_patch_path(path: &str) -> String {
    let mut body = String::new();
    let mut quoting = false;
    for character in path.chars() {
        let escape = match character {
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            '\u{7}' => Some("\\a"),
            '\u{8}' => Some("\\b"),
            '\t' => Some("\\t"),
            '\n' => Some("\\n"),
            '\u{b}' => Some("\\v"),
            '\u{c}' => Some("\\f"),
            '\r' => Some("\\r"),
            _ => None,
        };
        if let Some(escape) = escape {
            body.push_str(escape);
            quoting = true;
        } else if (character as u32) < 0x20 || character as u32 == 0x7f {
            body.push_str(&format!("\\{:03o}", character as u32));
            quoting = true;
        } else {
            body.push(character);
        }
    }
    if quoting {
        format!("\"{body}\"")
    } else {
        path.to_owned()
    }
}

/// `Number.isInteger` on a JSON value.
fn js_integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0).then_some(number as i64)
}

struct FileEntry<'a> {
    filename: &'a str,
    status: Option<&'a str>,
    previous_filename: Option<&'a str>,
    patch: Option<&'a str>,
    additions: Option<i64>,
    deletions: Option<i64>,
}

/// `RawPullRequestFileSchema`: a row that does not decode is skipped.
fn file_entry(entry: &Value) -> Option<FileEntry<'_>> {
    let fields = entry.as_object()?;
    let text = |key: &str| match fields.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.as_str())),
        Some(_) => None,
    };
    let count = |key: &str| match fields.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(value) => js_integer(value).map(Some),
    };
    Some(FileEntry {
        filename: fields.get("filename")?.as_str()?,
        status: text("status")?,
        previous_filename: text("previous_filename")?,
        patch: text("patch")?,
        additions: count("additions")?,
        deletions: count("deletions")?,
    })
}

/// `toFilesPatch`: the files API leaves out `diff --git` headers, so they are assembled.
fn files_patch(entries: &[Value]) -> FilesPatch {
    let mut sections = String::new();
    let mut omitted = Vec::new();
    let mut truncated = false;
    for entry in entries {
        let Some(file) = file_entry(entry) else {
            continue;
        };
        let hunks = file.patch.unwrap_or("");
        let status = file.status.map(|status| trim_js(status).to_lowercase());
        let status = status.as_deref();
        let additions = file.additions.unwrap_or(0);
        let deletions = file.deletions.unwrap_or(0);
        if hunks.is_empty() && (additions + deletions > 0 || status == Some("modified")) {
            truncated = true;
            omitted.push(json!({
                "path": file.filename,
                "additions": additions,
                "deletions": deletions,
            }));
        }
        let old_path = if status == Some("renamed") {
            file.previous_filename
                .filter(|previous| !previous.is_empty())
                .unwrap_or(file.filename)
        } else {
            file.filename
        };
        let old_side = quote_git_patch_path(&format!("a/{old_path}"));
        let new_side = quote_git_patch_path(&format!("b/{}", file.filename));
        let mut header = vec![format!("diff --git {old_side} {new_side}")];
        if status == Some("added") {
            header.push("new file mode 100644".to_owned());
        }
        if status == Some("removed") {
            header.push("deleted file mode 100644".to_owned());
        }
        if status == Some("renamed") {
            let similarity = if !hunks.is_empty() || additions + deletions > 0 {
                0
            } else {
                100
            };
            header.push(format!("similarity index {similarity}%"));
            header.push(format!("rename from {}", quote_git_patch_path(old_path)));
            header.push(format!("rename to {}", quote_git_patch_path(file.filename)));
        }
        header.push(format!(
            "--- {}",
            if status == Some("added") {
                "/dev/null".to_owned()
            } else {
                old_side
            }
        ));
        header.push(format!(
            "+++ {}",
            if status == Some("removed") {
                "/dev/null".to_owned()
            } else {
                new_side
            }
        ));
        sections.push_str(&header.join("\n"));
        sections.push('\n');
        if !hunks.is_empty() {
            sections.push_str(hunks);
            if !hunks.ends_with('\n') {
                sections.push('\n');
            }
        }
    }
    FilesPatch {
        patch: sections,
        truncated,
        raw_count: entries.len(),
        omitted,
    }
}

/// `decodePullRequestFilesJson`: a JSON array of files.
pub fn decode_pull_files(raw: &str) -> Option<FilesPatch> {
    let value: Value = serde_json::from_str(trim_js(raw)).ok()?;
    Some(files_patch(value.as_array()?))
}

/// `decodeCommitFilesJson`: an object whose `files` may be absent or null.
pub fn decode_commit_files(raw: &str) -> Option<FilesPatch> {
    let value: Value = serde_json::from_str(trim_js(raw)).ok()?;
    let fields = value.as_object()?;
    match fields.get("files") {
        None | Some(Value::Null) => Some(files_patch(&[])),
        Some(Value::Array(files)) => Some(files_patch(files)),
        Some(_) => None,
    }
}

/// `isCommitSha`.
fn is_commit_sha(value: &str) -> bool {
    (7..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `diffCursorPage`: a bounded decimal, so no exponent can reach a request path.
fn cursor_page(cursor: &str) -> Option<u32> {
    let bytes = cursor.as_bytes();
    (!bytes.is_empty()
        && bytes.len() <= 7
        && bytes[0] != b'0'
        && bytes.iter().all(u8::is_ascii_digit))
    .then(|| cursor.parse().ok())
    .flatten()
}

struct Slice {
    patch: String,
    truncated: bool,
    next_cursor: Option<String>,
    omitted: Vec<Value>,
    withheld_readable: bool,
}

impl Slice {
    fn to_json(&self) -> Value {
        let mut result = json!({
            "patch": self.patch,
            "truncated": self.truncated,
            "nextCursor": self.next_cursor,
        });
        if !self.omitted.is_empty() {
            result["omittedFileStats"] = Value::Array(self.omitted.clone());
        }
        if self.withheld_readable {
            result["withheldFilesReadable"] = json!(true);
        }
        result
    }
}

fn unreadable(detail: &str) -> Value {
    errors::operation(OPERATION, detail)
}

async fn files_page(
    credential: &Credential,
    target: &Target,
    page: u32,
    commit: Option<&str>,
) -> Result<Slice, Value> {
    let (owner, name) = target.owner_and_name()?;
    let paging = format!("per_page={DIFF_FILES_PAGE_SIZE}&page={page}");
    let path = match commit {
        None => format!(
            "repos/{owner}/{name}/pulls/{}/files?{paging}",
            target.number
        ),
        Some(commit) => format!("repos/{owner}/{name}/commits/{commit}?{paging}"),
    };
    let text = gh::rest_text(
        credential,
        OPERATION,
        &path,
        None,
        DIFF_MAX_OUTPUT_BYTES,
        DIFF_TIMEOUT,
    )
    .await
    .map_err(TextFailure::into_error)?;
    // A byte-truncated page is an unparseable prefix of JSON.
    if text.truncated {
        return Err(unreadable(&format!(
            "Page {page} of the changed files was too large to read."
        )));
    }
    let decoded = if commit.is_none() {
        decode_pull_files(&text.body)
    } else {
        decode_commit_files(&text.body)
    };
    let files = decoded
        .ok_or_else(|| unreadable("GitHub returned an unreadable getPullRequestDiff response."))?;
    // Raw row counts, so a malformed file cannot end paging early.
    let more = files.raw_count >= DIFF_FILES_PAGE_SIZE;
    Ok(Slice {
        patch: files.patch,
        truncated: files.truncated,
        next_cursor: more.then(|| (page + 1).to_string()),
        omitted: files.omitted,
        withheld_readable: false,
    })
}

async fn full_diff(
    credential: &Credential,
    target: &Target,
    commit: Option<&str>,
    max_bytes: usize,
) -> Result<gh::Text, TextFailure> {
    let (owner, name) = target.owner_and_name().map_err(TextFailure::Other)?;
    let path = match commit {
        None => format!("repos/{owner}/{name}/pulls/{}", target.number),
        Some(commit) => format!("repos/{owner}/{name}/commits/{commit}"),
    };
    gh::rest_text(
        credential,
        OPERATION,
        &path,
        Some(DIFF_MEDIA_TYPE),
        max_bytes,
        DIFF_TIMEOUT,
    )
    .await
}

/// `getPullRequestDiff`.
async fn provider_diff(
    credential: &Credential,
    target: &Target,
    cursor: Option<&str>,
    commit: Option<&str>,
    path: Option<&str>,
) -> Result<Slice, Value> {
    if let Some(commit) = commit
        && !is_commit_sha(commit)
    {
        return Err(unreadable("The named commit was not a commit sha."));
    }
    // GitHub has no per-file diff, so a withheld file is cut from the whole patch.
    if let Some(path) = path {
        let text = full_diff(
            credential,
            target,
            commit,
            WITHHELD_FILE_DIFF_MAX_OUTPUT_BYTES,
        )
        .await
        .map_err(TextFailure::into_error)?;
        return match withheld_file_diff(&text.body, text.truncated, path) {
            Ok(section) => Ok(Slice {
                patch: section.patch.into_owned(),
                truncated: false,
                next_cursor: None,
                omitted: Vec::new(),
                withheld_readable: false,
            }),
            Err(WithheldFileError::TooLarge) => Err(unreadable(&format!(
                "The diff for {path} is too large to load."
            ))),
            Err(WithheldFileError::MissingFile) => Err(unreadable(&format!(
                "GitHub's diff does not include {path}."
            ))),
        };
    }
    if let Some(cursor) = cursor {
        let page = cursor_page(cursor).ok_or_else(|| {
            unreadable("The diff cursor was not one this pull request handed out.")
        })?;
        return files_page(credential, target, page, commit).await;
    }
    let readable_first_page = || async {
        let mut slice = files_page(credential, target, 1, commit).await?;
        slice.withheld_readable = true;
        Ok::<_, Value>(slice)
    };
    if commit.is_some() {
        return readable_first_page().await;
    }
    match full_diff(credential, target, None, DIFF_MAX_OUTPUT_BYTES).await {
        Ok(text) if text.truncated => readable_first_page().await,
        Ok(text) => Ok(Slice {
            patch: text.body,
            truncated: false,
            next_cursor: None,
            omitted: Vec::new(),
            withheld_readable: false,
        }),
        // Above 300 changed files (or about 20,000 lines) GitHub refuses the whole diff; the
        // paged files API serves it. That refusal also covers one file's read, so none is offered.
        Err(TextFailure::Response(refused)) => files_page(credential, target, 1, None)
            .await
            .map_err(|_| refused),
        Err(TextFailure::Other(error)) => Err(error),
    }
}

/// `withListedCommit`: a named commit is forwarded only as the one oid the change request's own
/// commit list gives for it.
async fn listed_commit(
    credential: &Credential,
    target: &Target,
    commit: &str,
) -> Result<String, Value> {
    let wanted = commit.to_lowercase();
    let not_listed =
        || errors::not_found(OPERATION, "This commit is not part of the change request.");
    if !is_commit_sha(&wanted) {
        return Err(not_listed());
    }
    let (owner, name) = target.owner_and_name()?;
    let mut listed = Vec::new();
    for page in 1..=COMMIT_PAGES {
        let commits = gh::rest(
            credential,
            OPERATION,
            "GET",
            &format!(
                "repos/{owner}/{name}/pulls/{}/commits?per_page=100&page={page}",
                target.number
            ),
            None,
        )
        .await?;
        let rows = commits.as_array().cloned().unwrap_or_default();
        let last = rows.len() < 100;
        listed.extend(
            rows.iter()
                .filter_map(|row| row.get("sha").and_then(Value::as_str))
                .filter(|oid| oid.to_lowercase().starts_with(&wanted))
                .map(str::to_owned),
        );
        if last {
            break;
        }
    }
    match listed.as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(not_listed()),
    }
}

/// `PullRequestDiffInput`.
pub struct Input {
    reference: Reference,
    cursor: Option<String>,
    commit: Option<String>,
    path: Option<String>,
}

impl Input {
    pub fn decode(payload: &Value) -> Result<Self, String> {
        let fields = Payload::new("diff", payload)?;
        Ok(Self {
            reference: Reference::decode(&fields)?,
            cursor: fields.optional_trimmed("cursor")?,
            commit: fields.optional_trimmed("commit")?,
            path: match fields.get("path") {
                None => None,
                Some(_) => Some(fields.non_empty("path")?),
            },
        })
    }
}

/// `PullRequestService.diff`.
pub async fn read(state_dir: &Path, input: &Input) -> Result<Value, Value> {
    let target = projects::require(state_dir, &input.reference)?;
    if target.project.provider != "github" {
        return Err(errors::operation(
            OPERATION,
            "This server cannot read a diff for this host yet.",
        ));
    }
    let credential = gh::credential(&target.host).await?;
    let commit = match &input.commit {
        Some(commit) => Some(listed_commit(&credential, &target, commit).await?),
        None => None,
    };
    let slice = provider_diff(
        &credential,
        &target,
        input.cursor.as_deref(),
        commit.as_deref(),
        input.path.as_deref(),
    )
    .await?;
    Ok(slice.to_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_patch_matches_the_original_on_every_captured_page() {
        let captured: Vec<Value> = serde_json::from_str(include_str!(
            "../../../fixtures/github-files-patch-capture.json"
        ))
        .unwrap();
        assert!(captured.len() > 30);
        for case in captured {
            let raw = case["input"].as_str().unwrap();
            let decoded = if case["kind"] == "pull" {
                decode_pull_files(raw)
            } else {
                decode_commit_files(raw)
            };
            let name = &case["name"];
            match (&case["output"], decoded) {
                (Value::Null, None) => {}
                (expected, Some(actual)) => {
                    assert_eq!(expected["patch"], json!(actual.patch), "{name} patch");
                    assert_eq!(expected["truncated"], json!(actual.truncated), "{name}");
                    assert_eq!(expected["rawCount"], json!(actual.raw_count), "{name}");
                    assert_eq!(
                        expected["omittedFileStats"],
                        Value::Array(actual.omitted),
                        "{name}"
                    );
                }
                (expected, None) => panic!("{name}: expected {expected}, got a decode failure"),
            }
        }
    }

    #[test]
    fn cursors_are_bounded_page_numbers() {
        assert_eq!(cursor_page("2"), Some(2));
        assert_eq!(cursor_page("9999999"), Some(9_999_999));
        for refused in ["", "0", "01", "10000000", "1e3", "-1", "2 ", "+2"] {
            assert_eq!(cursor_page(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn commit_shas_are_seven_to_sixty_four_hex_digits() {
        assert!(is_commit_sha("abc1234"));
        assert!(is_commit_sha(&"F".repeat(64)));
        assert!(!is_commit_sha("abc123"));
        assert!(!is_commit_sha(&"a".repeat(65)));
        assert!(!is_commit_sha("abc123g"));
    }
}
