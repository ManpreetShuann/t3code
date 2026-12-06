//! `workspace.scanFolders` and `workspace.listFolders`, plus the folder discovery that the
//! project store and `workspace.listFolders` share, ported from `WorkspaceFolders.ts`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::git;
use super::paths::{
    base_name, bounded_name, display, expand_home, is_within_root, lexical, real_path,
};
use super::t3file;

/// `PROJECT_TRACKED_FOLDERS_MAX`.
pub const TRACKED_FOLDERS_MAX: usize = 128;
const CODE_WORKSPACE_EXTENSION: &str = ".code-workspace";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedFolder {
    pub path: String,
    pub name: String,
    pub discovered: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderState {
    Git,
    Plain,
    Missing,
}

impl FolderState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Plain => "plain",
            Self::Missing => "missing",
        }
    }
}

/// A repository is a folder with its own `.git`; a folder deeper inside one is plain files.
pub fn classify(folder: &str) -> FolderState {
    let path = Path::new(folder);
    if path.join(".git").exists() {
        FolderState::Git
    } else if path.exists() {
        FolderState::Plain
    } else {
        FolderState::Missing
    }
}

/// A linked worktree and a submodule keep `.git` as a file; both follow another repository.
fn owns_history(folder: &Path) -> bool {
    std::fs::metadata(folder.join(".git")).is_ok_and(|info| info.is_dir())
}

/// Entries one level down, dotfiles and `node_modules` left out, sorted as the original sorts.
fn child_folders(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.') && name != "node_modules")
        .collect();
    names.sort();
    names.into_iter().map(|name| folder.join(name)).collect()
}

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

/// One folder a scan found, before it is classified.
#[derive(Clone, Debug)]
struct Candidate {
    path: PathBuf,
    name: String,
    source: &'static str,
}

/// The folders a `.code-workspace` file lists, resolved against the scanned folder.
fn code_workspace_folders(root: &Path, file_name: &str) -> Option<Vec<Candidate>> {
    let text = std::fs::read_to_string(root.join(file_name)).ok()?;
    let document: Value = serde_json::from_str(&t3file::strip_lenient(&text)).ok()?;
    let object = document.as_object()?;
    let listed = match object.get("folders") {
        None => return Some(Vec::new()),
        Some(entries) => entries.as_array()?,
    };
    let mut out = Vec::new();
    for entry in listed {
        let fields = entry.as_object()?;
        let folder_path = match fields.get("path") {
            None => continue,
            Some(Value::String(text)) if text.is_empty() => continue,
            Some(Value::String(text)) => text.clone(),
            Some(_) => return None,
        };
        let name = match fields.get("name") {
            None => None,
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => return None,
        };
        let resolved = lexical(&root.join(&folder_path));
        let shown = display(&resolved);
        // A path whose spelling has edge whitespace is not a folder the server will name.
        if shown != shown.trim() {
            continue;
        }
        let bounded = bounded_name(name.as_deref().unwrap_or("").trim());
        let name = if bounded.is_empty() {
            bounded_name(&base_name(&resolved))
        } else {
            bounded
        };
        out.push(Candidate {
            path: resolved,
            name,
            source: "code-workspace",
        });
    }
    Some(out)
}

pub struct Scan {
    pub workspace_root: PathBuf,
    pub is_git_repository: bool,
    pub code_workspace_file: Option<PathBuf>,
    /// path, name, isGitRepository, source
    pub folders: Vec<(PathBuf, String, bool, &'static str)>,
}

/// `scanFolders`: the repositories under `workspaceRoot` and the folders its `.code-workspace`
/// file lists. `Err` carries the original's `Could not read <root>.` detail.
pub fn scan(workspace_root: &str, limit: usize) -> Result<Scan, String> {
    let root = lexical(Path::new(&expand_home(workspace_root.trim())));
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Err(format!("Could not read {}.", display(&root)));
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let code_workspace_file = names
        .iter()
        .find(|name| name.ends_with(CODE_WORKSPACE_EXTENSION))
        .cloned();
    let listed = code_workspace_file
        .as_deref()
        .map(|name| code_workspace_folders(&root, name));
    // A worktree of another repository is that repository's, so only folders with their own
    // history are offered. A plain child is looked into once: wrappers keep repositories under
    // folders such as `src` or `packages`.
    let mut children: Vec<Candidate> = Vec::new();
    for name in names
        .iter()
        .filter(|name| !name.starts_with('.') && *name != "node_modules")
    {
        let folder = root.join(name);
        if owns_history(&folder) {
            children.push(Candidate {
                path: folder,
                name: bounded_name(name),
                source: "child",
            });
            continue;
        }
        if folder.join(".git").exists() {
            continue;
        }
        for nested in child_folders(&folder) {
            if owns_history(&nested) {
                children.push(Candidate {
                    name: bounded_name(&base_name(&nested)),
                    path: nested,
                    source: "child",
                });
            }
        }
    }
    let submodules: BTreeSet<String> = parse_gitmodules_paths(
        &std::fs::read_to_string(root.join(".gitmodules")).unwrap_or_default(),
    )
    .into_iter()
    .collect();
    let real_root = real_path(&root);
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let listed_folders = listed.as_ref().and_then(|found| found.as_ref());
    for folder in listed_folders
        .map(|found| found.iter())
        .unwrap_or_default()
        .chain(children.iter())
    {
        let real = real_path(&folder.path);
        // The scanned folder and its parents are never tracked, however a symlink names them.
        if seen.contains(&real) || is_within_root(&real_root, &real) {
            continue;
        }
        seen.insert(real);
        // Submodules follow their parent repository.
        let relative = folder.path.strip_prefix(&root).ok().map(|rest| {
            rest.components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        });
        if relative.is_some_and(|rest| submodules.contains(&rest)) {
            continue;
        }
        candidates.push(folder.clone());
    }
    // Capped after the missing ones are dropped: dead entries must not hide the folders that exist.
    let mut folders = Vec::new();
    for folder in candidates {
        match classify(&display(&folder.path)) {
            FolderState::Missing => {}
            state => folders.push((
                folder.path,
                folder.name,
                state == FolderState::Git,
                folder.source,
            )),
        }
        if folders.len() == limit {
            break;
        }
    }
    Ok(Scan {
        is_git_repository: root.join(".git").exists(),
        code_workspace_file: match (listed_folders, code_workspace_file) {
            (Some(_), Some(name)) => Some(root.join(name)),
            _ => None,
        },
        workspace_root: root,
        folders,
    })
}

/// `discoverFolders`: the repositories inside a project folder, read from disk, less those its
/// `t3.json` leaves out. A folder outside it is never found this way.
pub fn discover(workspace_root: &str) -> Vec<TrackedFolder> {
    let root = lexical(Path::new(&expand_home(workspace_root.trim())));
    let ignored: Vec<PathBuf> = t3file::read(&root)
        .map(|file| file.ignore_repositories)
        .unwrap_or_default()
        .iter()
        .map(|entry| lexical(&root.join(entry)))
        .collect();
    // Everything the scan could find would be dropped, so skip the walk.
    if ignored.iter().any(|entry| is_within_root(&root, entry)) {
        return Vec::new();
    }
    // Uncapped: the folders outside the project are dropped below, and must not use up the room.
    let Ok(scan) = scan(workspace_root, usize::MAX) else {
        return Vec::new();
    };
    let real_root = real_path(&root);
    scan.folders
        .into_iter()
        .filter(|(path, _, is_git, _)| {
            *is_git
                && !ignored
                    .iter()
                    .any(|entry| path == entry || is_within_root(path, entry))
        })
        // A link to a repository elsewhere is not inside the project, whatever its name says, and
        // a worktree a workspace file lists follows another repository.
        .filter(|(path, _, _, _)| {
            let real = real_path(path);
            owns_history(path) && real != real_root && is_within_root(&real, &real_root)
        })
        .map(|(path, name, _, _)| TrackedFolder {
            path: display(&path),
            name,
            discovered: true,
        })
        .collect()
}

/// `mergeProjectFolders`: the found repositories, then the folders someone added. Someone chose
/// the added ones, so the found ones give way when both do not fit.
pub fn merge(discovered: &[TrackedFolder], tracked: &[TrackedFolder]) -> Vec<TrackedFolder> {
    let found: BTreeSet<&String> = discovered.iter().map(|folder| &folder.path).collect();
    let added: Vec<TrackedFolder> = tracked
        .iter()
        .filter(|folder| !folder.discovered && !found.contains(&folder.path))
        .take(TRACKED_FOLDERS_MAX)
        .cloned()
        .collect();
    discovered
        .iter()
        .take(TRACKED_FOLDERS_MAX - added.len())
        .cloned()
        .chain(added)
        .collect()
}

/// `projectFolders`: every folder a project works in besides its own. Read from disk each time,
/// so a clone or a removal shows at once.
pub fn project_folders(workspace_root: &str, tracked: &[TrackedFolder]) -> Vec<TrackedFolder> {
    merge(&discover(workspace_root), tracked)
}

/// `WorkspaceFolders.list`: each folder classified, plus `hasCommits: false` for a repository
/// whose HEAD resolves to nothing, which a worktree has nothing to check out of.
pub async fn list(workspace_root: &str, tracked: &[TrackedFolder]) -> Vec<Value> {
    let mut out = Vec::new();
    for folder in project_folders(workspace_root, tracked) {
        let state = classify(&folder.path);
        let mut entry = json!({
            "name": folder.name,
            "path": folder.path,
            "state": state.label(),
        });
        if folder.discovered {
            entry["discovered"] = json!(true);
        }
        if state == FolderState::Git {
            // With `--quiet` an unresolved HEAD exits 1; a broken repository exits 128.
            // Unknown: leave it to the worktree plan, which checks again.
            let probe = git::execute(
                Path::new(&folder.path),
                &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
                Duration::from_secs(30),
            )
            .await;
            if probe.is_ok_and(|result| result.code == Some(1)) {
                entry["hasCommits"] = json!(false);
            }
        }
        out.push(entry);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gitmodules_paths_read_gits_own_value_syntax() {
        let text = concat!(
            "[submodule \"vendor/one\"]\n",
            "  path = vendor/one/\n",
            "  url = https://example.com/one\n",
            "[submodule \"two\"] path = \"vendor/ two\" # a comment\n",
            "[submodule \"three\"]\n",
            "  path = vendor/\\\n",
            "three\n",
        );
        assert_eq!(
            parse_gitmodules_paths(text),
            vec![
                "vendor/one".to_owned(),
                "vendor/ two".to_owned(),
                "vendor/three".to_owned()
            ]
        );
    }

    #[test]
    fn a_submodule_with_no_path_is_left_out() {
        assert!(parse_gitmodules_paths("[submodule \"a\"]\n url = x\n").is_empty());
        assert!(parse_gitmodules_paths("[submodule \"a\"]\n path = \n").is_empty());
    }

    #[test]
    fn merging_lets_added_folders_push_out_found_ones() {
        let discovered: Vec<TrackedFolder> = (0..TRACKED_FOLDERS_MAX)
            .map(|index| TrackedFolder {
                path: format!("/found/{index}"),
                name: format!("found-{index}"),
                discovered: true,
            })
            .collect();
        let added = vec![TrackedFolder {
            path: "/added".to_owned(),
            name: "added".to_owned(),
            discovered: false,
        }];
        let merged = merge(&discovered, &added);
        assert_eq!(merged.len(), TRACKED_FOLDERS_MAX);
        assert_eq!(merged.last().expect("one").path, "/added");
    }
}
