//! The checkpoint rows a diff reads, the ref a scope ordinal names, and the
//! nested folders a patch excludes.
//!
//! Ported from `ProjectionStore.getCheckpointContext` (the metadata-only
//! select a diff needs, not the whole payloads),
//! `CheckpointService.checkpointRefForScopeOrdinal` and
//! `CheckpointService.nestedScopePaths`.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::Connection;
use sha2::{Digest, Sha256};

use super::db::{StoreError, Stored};

/// `CHECKPOINT_REFS_PREFIX` of the original `CheckpointService`.
const CHECKPOINT_REFS_PREFIX: &str = "refs/t3/orchestration-v2/checkpoints";

/// One run of the thread, as `ProjectionCheckpointContext` selects it.
pub struct Run {
    pub id: String,
    pub status: String,
}

/// One checkpoint scope: a folder the thread snapshots.
pub struct Scope {
    pub id: String,
    pub kind: String,
    pub cwd: String,
    pub label: Option<String>,
    pub repository_path: Option<String>,
}

/// One snapshot of a scope.
pub struct Checkpoint {
    pub scope_id: String,
    pub run_id: Option<String>,
    pub ordinal_within_scope: i64,
    pub app_run_ordinal: Option<i64>,
    pub status: String,
    pub reference: String,
}

pub struct Context {
    pub runs: Vec<Run>,
    pub scopes: Vec<Scope>,
    pub checkpoints: Vec<Checkpoint>,
}

impl Context {
    /// Whether the thread records any tracked repository beside its own folder.
    pub fn has_repositories(&self) -> bool {
        self.scopes
            .iter()
            .any(|scope| scope.repository_path.is_some())
    }

    pub fn scope(&self, id: &str) -> Option<&Scope> {
        self.scopes.iter().find(|scope| scope.id == id)
    }
}

/// `getCheckpointContext`: the rows a diff needs, or `None` when the thread is
/// unknown. The original raises `ProjectionStoreThreadNotFoundError` there,
/// which `getTurnDiff` turns into its own not-found error.
pub fn context(sql: &Connection, thread_id: &str) -> Stored<Option<Context>> {
    let known: Option<i64> = sql
        .query_row(
            "SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id = ?1 LIMIT 1",
            [thread_id],
            |row| row.get(0),
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    if known.is_none() {
        return Ok(None);
    }
    let mut runs = sql.prepare(
        "SELECT run_id, status FROM orchestration_v2_projection_runs
         WHERE thread_id = ?1 ORDER BY ordinal ASC",
    )?;
    let runs = runs
        .query_map([thread_id], |row| {
            Ok(Run {
                id: row.get(0)?,
                status: row.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut scopes = sql.prepare(
        "SELECT scope_id, kind,
           json_extract(payload_json, '$.cwd') AS cwd,
           json_extract(payload_json, '$.label') AS label,
           json_extract(payload_json, '$.repositoryPath') AS repositoryPath
         FROM orchestration_v2_projection_checkpoint_scopes
         WHERE thread_id = ?1 ORDER BY ordinal_within_parent ASC, scope_id ASC",
    )?;
    let scopes = scopes
        .query_map([thread_id], |row| {
            Ok(Scope {
                id: row.get(0)?,
                kind: row.get(1)?,
                cwd: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                label: row.get(3)?,
                repository_path: row.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    // `cwd` is a non-empty string in the scope schema, so a row without one
    // fails the original's decode and the whole read with it.
    if let Some(scope) = scopes.iter().find(|scope| scope.cwd.is_empty()) {
        return Err(StoreError(format!(
            "checkpoint scope {} has no cwd",
            scope.id
        )));
    }
    let mut checkpoints = sql.prepare(
        "SELECT scope_id, run_id, ordinal_within_scope, app_run_ordinal, status,
           json_extract(payload_json, '$.ref') AS ref
         FROM orchestration_v2_projection_checkpoints
         WHERE thread_id = ?1 ORDER BY scope_id ASC, ordinal_within_scope ASC",
    )?;
    let checkpoints = checkpoints
        .query_map([thread_id], |row| {
            Ok(Checkpoint {
                scope_id: row.get(0)?,
                run_id: row.get(1)?,
                ordinal_within_scope: row.get(2)?,
                app_run_ordinal: row.get(3)?,
                status: row.get(4)?,
                reference: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(checkpoint) = checkpoints
        .iter()
        .find(|checkpoint| checkpoint.reference.is_empty())
    {
        return Err(StoreError(format!(
            "checkpoint of scope {} has no ref",
            checkpoint.scope_id
        )));
    }
    Ok(Some(Context {
        runs,
        scopes,
        checkpoints,
    }))
}

/// `checkpointRefForScopeOrdinal`: the ref a scope's ordinal would have, for a
/// baseline that has no checkpoint row of its own. The scope key is the first
/// 32 characters of the scope id's SHA-256 in hex, base64url-encoded without
/// padding, exactly as `scopeRef` builds it.
pub fn ref_for_scope_ordinal(scope_id: &str, ordinal_within_scope: i64) -> String {
    let digest = Sha256::digest(scope_id.as_bytes());
    let key = hex::encode(digest);
    let key = URL_SAFE_NO_PAD.encode(&key.as_bytes()[..32]);
    format!("{CHECKPOINT_REFS_PREFIX}/{key}/ordinal/{ordinal_within_scope}")
}

/// `nestedScopePaths`: for each scope, the folders of other scopes that sit
/// inside it and are not its submodules. An outer patch would otherwise record
/// a nested checkout as a gitlink.
pub fn nested_scope_paths(scopes: &[(&str, &str)]) -> Vec<(String, Vec<String>)> {
    let resolved: Vec<(&str, PathBuf)> = scopes
        .iter()
        .map(|(id, cwd)| {
            let path = Path::new(cwd);
            (
                *id,
                std::fs::canonicalize(path).unwrap_or_else(|_| absolute(path)),
            )
        })
        .collect();
    let mut nested = Vec::new();
    for (id, outer) in &resolved {
        let inside: Vec<String> = resolved
            .iter()
            .filter_map(|(_, inner)| relative_inside(outer, inner))
            .collect();
        if inside.is_empty() {
            continue;
        }
        let submodules: BTreeSet<String> = parse_gitmodules_paths(
            &std::fs::read_to_string(outer.join(".gitmodules")).unwrap_or_default(),
        )
        .into_iter()
        .collect();
        let mut seen = BTreeSet::new();
        let excluded: Vec<String> = inside
            .into_iter()
            .filter(|relative| seen.insert(relative.clone()))
            .filter(|relative| !submodules.contains(relative))
            .collect();
        if !excluded.is_empty() {
            nested.push(((*id).to_owned(), excluded));
        }
    }
    nested
}

/// `path.resolve(cwd)` without touching the filesystem: the components of an
/// absolute path folded, a relative one left as it stands.
fn absolute(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                folded.pop();
            }
            Component::CurDir => {}
            other => folded.push(other),
        }
    }
    folded
}

/// `path.relative(outer, inner)` where the result stays inside `outer`, with
/// `/` separators, or `None` when it does not (`""`, `..` and an absolute
/// result are all outside).
fn relative_inside(outer: &Path, inner: &Path) -> Option<String> {
    let relative = inner.strip_prefix(outer).ok()?;
    let text = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if text.is_empty() { None } else { Some(text) }
}

/// `parseGitmodulesPaths` and its helpers, copied from the wave 3 port in
/// `services/workspace/folders.rs`, which is private to that family. The
/// original is `WorkspaceFolders.parseGitmodulesPaths`.
/// `parseGitmodulesPaths`: the submodule paths a `.gitmodules` file declares, relative to its
/// folder with `/` separators. Git's own config syntax, so every key's value is read even though
/// only `path` is kept, and a later `path` for the same submodule replaces an earlier one.
pub fn parse_gitmodules_paths(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let mut paths: Vec<(String, String)> = Vec::new();
    let mut submodule: Option<String> = None;
    let mut index = 0usize;
    while index < lines.len() {
        let mut rest = lines[index].to_owned();
        // Git allows a key, or another section, on the same line after a section header.
        while let Some((header, after)) = section_header(&rest) {
            submodule = submodule_name(&header);
            rest = after;
        }
        let Some((key, raw)) = entry(&rest) else {
            index += 1;
            continue;
        };
        let mut raw: Vec<char> = raw.chars().collect();
        let mut value = String::new();
        let mut blank = String::new();
        let mut quoted = false;
        let mut cursor = 0usize;
        while cursor < raw.len() {
            let ch = raw[cursor];
            if !quoted && (ch == ' ' || ch == '\t' || ch == '\r') {
                if !value.is_empty() {
                    blank.push(ch);
                }
                cursor += 1;
                continue;
            }
            if !quoted && (ch == '#' || ch == ';') {
                break;
            }
            value.push_str(&blank);
            blank.clear();
            if ch == '"' {
                quoted = !quoted;
            } else if ch != '\\' {
                value.push(ch);
            } else if cursor == raw.len() - 1 {
                // A trailing backslash continues onto the next line.
                index += 1;
                raw.extend(lines.get(index).copied().unwrap_or_default().chars());
            } else {
                cursor += 1;
                value.push(match raw[cursor] {
                    'n' => '\n',
                    't' => '\t',
                    'b' => '\u{8}',
                    other => other,
                });
            }
            cursor += 1;
        }
        if let Some(name) = submodule.as_ref()
            && key.eq_ignore_ascii_case("path")
        {
            let trimmed = value.trim_end_matches('/').to_owned();
            match paths.iter_mut().find(|(existing, _)| existing == name) {
                Some(slot) => slot.1 = trimmed,
                None => paths.push((name.clone(), trimmed)),
            }
        }
        index += 1;
    }
    paths
        .into_iter()
        .map(|(_, path)| path)
        .filter(|path| !path.is_empty())
        .collect()
}

/// `GIT_CONFIG_SECTION`: a leading `[...]`, with `]` inside a quoted run allowed.
fn section_header(line: &str) -> Option<(String, String)> {
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0usize;
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    if index >= chars.len() || chars[index] != '[' {
        return None;
    }
    index += 1;
    let mut inner = String::new();
    let mut quoted = false;
    while index < chars.len() {
        let ch = chars[index];
        if quoted && ch == '\\' && index + 1 < chars.len() {
            inner.push(ch);
            index += 1;
            inner.push(chars[index]);
            index += 1;
            continue;
        }
        if ch == '"' {
            quoted = !quoted;
            inner.push(ch);
            index += 1;
            continue;
        }
        if ch == ']' && !quoted {
            let after: String = chars[index + 1..].iter().collect();
            return Some((inner, after));
        }
        inner.push(ch);
        index += 1;
    }
    None
}

/// `GIT_SUBMODULE_SECTION`: `submodule`, an optional dotted name, an optional quoted name.
fn submodule_name(header: &str) -> Option<String> {
    let rest = header.strip_prefix("submodule").or_else(|| {
        header
            .get(..9)
            .filter(|head| head.eq_ignore_ascii_case("submodule"))
            .map(|_| &header[9..])
    })?;
    let (dotted, quoted) = match rest.find('"') {
        None => (rest.trim(), None),
        Some(at) => {
            let (head, tail) = rest.split_at(at);
            let body = tail.strip_prefix('"')?.strip_suffix('"')?;
            (head.trim(), Some(unescape(body)))
        }
    };
    let dotted = dotted.strip_prefix('.').unwrap_or(dotted);
    let dotted = (!dotted.is_empty()).then(|| dotted.to_ascii_lowercase());
    match (dotted, quoted) {
        (Some(dotted), Some(quoted)) => Some(format!("{dotted}.{quoted}")),
        (Some(dotted), None) => Some(dotted),
        (None, Some(quoted)) => Some(quoted),
        (None, None) => Some(String::new()),
    }
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// A `key = value` line; the key is `[a-z][a-z0-9-]*`, case-insensitive.
fn entry(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim_start();
    let at = trimmed.find('=')?;
    let key = trimmed[..at].trim();
    let mut letters = key.chars();
    let first = letters.next()?;
    if !first.is_ascii_alphabetic() || !letters.all(|ch| ch.is_ascii_alphanumeric() || ch == '-') {
        return None;
    }
    Some((key.to_owned(), trimmed[at + 1..].to_owned()))
}
