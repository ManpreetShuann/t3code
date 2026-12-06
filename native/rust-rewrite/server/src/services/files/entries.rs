//! `projects.listEntries`, `projects.searchEntries`, `projects.listIgnoredFiles`
//! and `filesystem.browse`, after the original `WorkspaceEntries` and its
//! fff-backed `WorkspaceSearchIndex`.
//!
//! The original keeps a watched index per workspace; this port walks the
//! workspace per request with the same ignore rules and limits.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{MAIN_SEPARATOR_STR, Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use ignore::{WalkBuilder, overrides::OverrideBuilder};
use serde_json::{Value, json};

use super::fs_ops::blocking;
use super::git;
use super::paths::{
    Access, display, is_explicit_relative_path, is_network_path, is_windows_absolute_path,
    normalize, relative_slash, resolve_within,
};
use super::ranking::{Query, locale_compare};
use super::wire::{
    BrowseFailure, BrowseInput, Cause, EntriesFailure, EntryKind, ListEntriesInput,
    ListIgnoredFilesInput, SearchEntriesInput, browse_error, entries_error, entry_json,
};

const INDEX_MAX_ENTRIES: usize = 25_000;
/// Entries one walk collects before it reports itself incomplete.
const WALK_MAX_ENTRIES: usize = 250_000;
const SCAN_TIMEOUT: Duration = Duration::from_secs(15);
const IGNORED_FILES_LIMIT: usize = 200;
const IGNORE_CHECK_CHUNK_SIZE: usize = 1000;
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
const WORKTREE_LIST_TIMEOUT: Duration = Duration::from_secs(5);

/// fff's defaults outside git; inside git the repository's own rules decide.
const NON_GIT_IGNORED_DIRS: [&str; 15] = [
    "node_modules",
    "__pycache__",
    "venv",
    ".venv",
    "target/debug",
    "target/release",
    "target/rust-analyzer",
    "target/criterion",
    "go/pkg/mod",
    ".cargo/registry",
    ".rustup/toolchains",
    ".gradle/caches",
    ".m2/repository",
    ".npm/_cacache",
    ".pub-cache",
];

const IMAGE_EXTENSIONS: [&str; 14] = [
    ".avif", ".bmp", ".gif", ".ico", ".heic", ".heif", ".jpeg", ".jpg", ".png", ".svg", ".tif",
    ".tiff", ".webp", ".icns",
];

fn is_image_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    IMAGE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

#[derive(Clone)]
pub struct IndexEntry {
    pub path: String,
    pub kind: EntryKind,
}

pub struct Index {
    pub entries: Vec<IndexEntry>,
    pub truncated: bool,
}

/// Whether `root` sits in a git repository this server may see.
fn in_git_repository(access: &Access, root: &Path) -> bool {
    root.ancestors()
        .take_while(|dir| access.allows(dir))
        .any(|dir| fs::symlink_metadata(dir.join(".git")).is_ok())
}

/// Git looks for repositories no higher than the served folder.
fn git_ceiling(access: &Access, root: &Path) -> Option<PathBuf> {
    root.ancestors()
        .take_while(|dir| access.allows(dir))
        .last()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

/// The index fff builds: files and folders under the ignore rules, plus
/// symlinks that resolve inside the workspace, listed without following them.
pub fn walk(access: &Access, root: &Path) -> Index {
    let deadline = Instant::now() + SCAN_TIMEOUT;
    let git_repo = in_git_repository(access, root);
    let real_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut builder = WalkBuilder::new(root);
    builder
        .standard_filters(false)
        .hidden(false)
        .parents(false)
        .ignore(true)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(true)
        .require_git(false)
        .follow_links(false);
    if !git_repo {
        let mut overrides = OverrideBuilder::new(root);
        for dir in NON_GIT_IGNORED_DIRS {
            let _ = overrides.add(&format!("!**/{dir}/"));
        }
        if let Ok(overrides) = overrides.build() {
            builder.overrides(overrides);
        }
    }
    let filter_access = access.clone();
    builder.filter_entry(move |entry| {
        let name = entry.file_name().to_string_lossy();
        let is_link = entry.path_is_symlink();
        name != ".git"
            && (git_repo || !name.starts_with('.') || is_link || entry.depth() == 0)
            && filter_access.allows(entry.path())
    });
    let mut entries = Vec::new();
    let mut truncated = false;
    for entry in builder.build() {
        if entries.len() >= WALK_MAX_ENTRIES || Instant::now() >= deadline {
            truncated = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        if entry.depth() == 0 {
            continue;
        }
        let Some(path) = relative_slash(root, entry.path()) else {
            continue;
        };
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        let kind = if file_type.is_symlink() {
            match link_kind(access, &real_root, entry.path()) {
                Some(kind) => kind,
                None => continue,
            }
        } else if file_type.is_dir() {
            EntryKind::Directory
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            continue;
        };
        entries.push(IndexEntry { path, kind });
    }
    Index { entries, truncated }
}

/// A link counts when it resolves to a file or folder inside the workspace,
/// outside any `.git` folder.
fn link_kind(access: &Access, real_root: &Path, link: &Path) -> Option<EntryKind> {
    let target = fs::canonicalize(link).ok()?;
    let relative = target.strip_prefix(real_root).ok()?;
    if relative
        .components()
        .any(|component| component.as_os_str() == ".git")
        || !access.allows(&target)
    {
        return None;
    }
    let meta = fs::metadata(&target).ok()?;
    if meta.is_dir() {
        Some(EntryKind::Directory)
    } else if meta.is_file() {
        Some(EntryKind::File)
    } else {
        None
    }
}

fn parent_of(path: &str) -> Option<&str> {
    path.rfind('/').map(|index| &path[..index])
}

fn with_directory_ancestors(entries: Vec<IndexEntry>) -> Vec<IndexEntry> {
    let mut by_path: BTreeMap<String, IndexEntry> = BTreeMap::new();
    let mut ancestors = Vec::new();
    for entry in &entries {
        let mut parent = parent_of(&entry.path);
        while let Some(path) = parent.filter(|path| !path.is_empty()) {
            ancestors.push(path.to_owned());
            parent = parent_of(path);
        }
    }
    for entry in entries {
        by_path.insert(entry.path.clone(), entry);
    }
    for path in ancestors {
        by_path.entry(path.clone()).or_insert(IndexEntry {
            path,
            kind: EntryKind::Directory,
        });
    }
    by_path.into_values().collect()
}

pub fn root_or_error(
    access: &Access,
    cwd: &str,
    tag: &'static str,
    search: Option<(&str, usize)>,
) -> Result<PathBuf, Value> {
    access
        .workspace_root(cwd)
        .map_err(|failure| entries_error(tag, cwd, search, &failure))
}

pub async fn list(access: Access, input: ListEntriesInput) -> Result<Value, Value> {
    let root = root_or_error(&access, &input.cwd, "ProjectListEntriesError", None)?;
    if let Some(directory_path) = input.directory_path {
        let listed = list_directory(&access, &root, &directory_path).await;
        return listed.map_err(|failure| {
            entries_error("ProjectListEntriesError", &input.cwd, None, &failure)
        });
    }
    blocking(move || {
        let index = walk(&access, &root);
        let mut sorted = with_directory_ancestors(index.entries);
        sorted.sort_by(|left, right| locale_compare(&left.path, &right.path, false));
        let truncated = index.truncated || sorted.len() > INDEX_MAX_ENTRIES;
        sorted.truncate(INDEX_MAX_ENTRIES);
        let entries: Vec<Value> = sorted
            .iter()
            .map(|entry| entry_json(&entry.path, entry.kind, false))
            .collect();
        Ok(json!({ "entries": entries, "truncated": truncated }))
    })
    .await
}

struct DirectoryListing {
    entries: Vec<IndexEntry>,
    through_symlink: bool,
    nested_git_roots: Vec<String>,
    relative_path: String,
}

fn is_same_or_inside(parent: &Path, child: &Path) -> bool {
    child.starts_with(parent)
}

fn read_directory(
    access: &Access,
    root: &Path,
    directory_path: &str,
) -> Result<DirectoryListing, ()> {
    let (absolute, relative_path) = if directory_path.is_empty() {
        (root.to_path_buf(), String::new())
    } else {
        resolve_within(root, directory_path).ok_or(())?
    };
    let real_root = fs::canonicalize(root).map_err(drop)?;
    let has_git_segment = |path: &Path| {
        path.components()
            .any(|component| component.as_os_str() == ".git")
    };
    let is_listable = |resolved: &Path| {
        if !access.allows(resolved) {
            return false;
        }
        match resolved.strip_prefix(&real_root) {
            Ok(relative) => !has_git_segment(relative),
            Err(_) => !is_network_path(&display(resolved)) && !has_git_segment(resolved),
        }
    };
    let directory = fs::canonicalize(&absolute).map_err(drop)?;
    if !is_listable(&directory) || relative_path.split('/').any(|segment| segment == ".git") {
        return Err(());
    }
    let relative = directory
        .strip_prefix(&real_root)
        .map(|relative| relative.to_string_lossy().into_owned())
        .unwrap_or_else(|_| display(&directory));
    let segments: Vec<&str> = relative_path.split('/').filter(|s| !s.is_empty()).collect();
    let mut visited: Option<Vec<PathBuf>> = None;
    let mut load_visited = || -> Vec<PathBuf> {
        visited
            .get_or_insert_with(|| {
                let mut folders = vec![real_root.clone()];
                let mut current = root.to_path_buf();
                for segment in &segments {
                    current.push(segment);
                    if let Ok(real) = fs::canonicalize(&current) {
                        folders.push(real);
                    }
                }
                folders
            })
            .clone()
    };
    let mut entries = Vec::new();
    for child in fs::read_dir(&directory).map_err(drop)? {
        let child = child.map_err(drop)?;
        let name = child.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let Ok(file_type) = child.file_type() else {
            continue;
        };
        let kind = if file_type.is_dir() {
            Some(EntryKind::Directory)
        } else if file_type.is_file() {
            Some(EntryKind::File)
        } else if file_type.is_symlink() {
            fs::canonicalize(directory.join(&name))
                .ok()
                .filter(|resolved| is_listable(resolved))
                .and_then(|resolved| {
                    let meta = fs::metadata(&resolved).ok()?;
                    if meta.is_file() {
                        Some(EntryKind::File)
                    } else if meta.is_dir()
                        && !load_visited()
                            .iter()
                            .any(|folder| is_same_or_inside(&resolved, folder))
                    {
                        Some(EntryKind::Directory)
                    } else {
                        None
                    }
                })
        } else {
            None
        };
        if let Some(kind) = kind {
            let path = if relative_path.is_empty() {
                name
            } else {
                format!("{relative_path}/{name}")
            };
            entries.push(IndexEntry { path, kind });
        }
    }
    let mut nested_git_roots = Vec::new();
    for index in 1..=segments.len() {
        let candidate = segments[..index].join("/");
        if fs::symlink_metadata(root.join(&candidate).join(".git")).is_ok() {
            nested_git_roots.push(candidate);
        }
    }
    Ok(DirectoryListing {
        entries,
        // Git refuses to classify paths beyond a symbolic link.
        through_symlink: relative != relative_path.replace('/', MAIN_SEPARATOR_STR),
        nested_git_roots,
        relative_path,
    })
}

async fn list_directory(
    access: &Access,
    root: &Path,
    directory_path: &str,
) -> Result<Value, EntriesFailure> {
    let normalized = display(root);
    let failure = || {
        let parent = display(&normalize(&root.join(directory_path)));
        EntriesFailure::DirectoryList {
            normalized: normalized.clone(),
            cause: Cause::new(
                "WorkspaceEntriesReadDirectoryError",
                format!(
                    "Failed to read workspace directory '{parent}' while browsing '{directory_path}' from '{normalized}'."
                ),
            ),
        }
    };
    let listing = {
        let (access, root, directory_path) = (
            access.clone(),
            root.to_path_buf(),
            directory_path.to_owned(),
        );
        blocking(move || read_directory(&access, &root, &directory_path)).await
    }
    .map_err(|()| failure())?;
    let ceiling = git_ceiling(access, root);
    let mut git_root = String::new();
    let check_ignore = |git_root: String, paths: Vec<String>| {
        let ceiling = ceiling.clone();
        let cwd = root.join(&git_root);
        async move {
            let prefix = if git_root.is_empty() {
                0
            } else {
                git_root.len() + 1
            };
            let mut stdin = Vec::new();
            for path in &paths {
                stdin.extend_from_slice(b"./");
                stdin.extend_from_slice(&path.as_bytes()[prefix.min(path.len())..]);
                stdin.push(0);
            }
            git::run(git::Run {
                cwd: &cwd,
                args: &[
                    "-c",
                    "core.fsmonitor=false",
                    "check-ignore",
                    "-z",
                    "--stdin",
                ],
                stdin: Some(stdin),
                timeout: GIT_TIMEOUT,
                max_output_bytes: 16 * 1024 * 1024,
                ceiling,
            })
            .await
            .filter(|output| !output.stdout_truncated)
        }
    };
    // Git refuses paths inside a submodule (128) but still answers for nested clones.
    for nested in &listing.nested_git_roots {
        let probe = check_ignore(git_root.clone(), vec![format!("{nested}/.git")]).await;
        if probe.is_some_and(|output| output.exit_code == 128) {
            git_root = nested.clone();
        }
    }
    let prefix = if git_root.is_empty() {
        String::new()
    } else {
        format!("{git_root}/")
    };
    let directory_git_path = listing
        .relative_path
        .strip_prefix(&prefix)
        .unwrap_or(&listing.relative_path)
        .to_owned();
    let all_ignored = listing.entries.len() > IGNORE_CHECK_CHUNK_SIZE
        && !directory_git_path.is_empty()
        && !listing.through_symlink
        && !directory_git_path.contains(['*', '?', '[', '\\'])
        && check_ignore(git_root.clone(), vec![listing.relative_path.clone()])
            .await
            .is_some_and(|output| output.exit_code == 0);
    let mut ignored = HashSet::new();
    if !all_ignored {
        for chunk in listing.entries.chunks(IGNORE_CHECK_CHUNK_SIZE) {
            let paths = chunk.iter().map(|entry| entry.path.clone()).collect();
            let Some(output) = check_ignore(git_root.clone(), paths).await else {
                break;
            };
            if output.exit_code != 0 && output.exit_code != 1 {
                break;
            }
            for path in git::nul_records(&output.stdout) {
                let path = path.strip_prefix("./").unwrap_or(&path);
                ignored.insert(format!("{prefix}{path}"));
            }
        }
    }
    let entries: Vec<Value> = listing
        .entries
        .iter()
        .map(|entry| {
            entry_json(
                &entry.path,
                entry.kind,
                all_ignored || ignored.contains(&entry.path),
            )
        })
        .collect();
    Ok(json!({ "entries": entries, "truncated": false }))
}

pub async fn list_ignored_files(
    access: Access,
    input: ListIgnoredFilesInput,
) -> Result<Value, Value> {
    let root = root_or_error(&access, &input.cwd, "ProjectListEntriesError", None)?;
    let empty = json!({ "files": [], "truncated": false });
    // `--directory` reports a folder holding nothing but ignored files as one
    // `name/` entry, which is how `node_modules` and build output drop out.
    let Some(output) = git::run(git::Run {
        cwd: &root,
        args: &[
            "-c",
            "core.fsmonitor=false",
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
            "-z",
        ],
        stdin: None,
        timeout: GIT_TIMEOUT,
        max_output_bytes: 4 * 1024 * 1024,
        ceiling: git_ceiling(&access, &root),
    })
    .await
    else {
        return Ok(empty);
    };
    if output.exit_code != 0 || output.stdout_truncated {
        return Ok(empty);
    }
    let query = input.query.unwrap_or_default().to_lowercase();
    let mut paths: Vec<String> = git::nul_records(&output.stdout)
        .filter(|path| !path.ends_with('/') && path.to_lowercase().contains(&query))
        .collect();
    paths.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    let truncated = paths.len() > IGNORED_FILES_LIMIT;
    paths.truncate(IGNORED_FILES_LIMIT);
    blocking(move || {
        let files: Vec<Value> = paths
            .iter()
            .filter_map(|relative| {
                let absolute = root.join(relative);
                if !access.allows(&normalize(&absolute)) {
                    return None;
                }
                // lstat: following a link could stall on a slow or remote target.
                let meta = fs::symlink_metadata(&absolute).ok()?;
                meta.is_file()
                    .then(|| json!({ "path": relative, "byteLength": meta.len() }))
            })
            .collect();
        Ok(json!({ "files": files, "truncated": truncated }))
    })
    .await
}

/// `normalizeSearchQuery` with `PATH_QUERY_PREFIX_PATTERN`.
fn normalize_search_query(query: &str) -> String {
    let mut rest = query.trim();
    loop {
        if let Some(stripped) = rest.strip_prefix(['@', '/']) {
            rest = stripped;
        } else if let Some(stripped) = rest
            .strip_prefix("..")
            .filter(|s| s.is_empty() || s.starts_with('/'))
        {
            rest = stripped;
        } else if let Some(stripped) = rest
            .strip_prefix('.')
            .filter(|s| s.is_empty() || s.starts_with('/'))
        {
            rest = stripped;
        } else {
            break;
        }
    }
    rest.to_lowercase()
}

struct Ranked {
    entries: Vec<IndexEntry>,
    truncated: bool,
}

fn modified(root: &Path, path: &str) -> SystemTime {
    fs::symlink_metadata(root.join(path))
        .and_then(|meta| meta.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn rank(
    root: &Path,
    index: &[IndexEntry],
    query: &str,
    limit: usize,
    kind: Option<EntryKind>,
    image_only: bool,
) -> Ranked {
    let parsed = Query::parse(query);
    let kind = if image_only {
        Some(EntryKind::File)
    } else if kind.is_none() && parsed.directories_only {
        Some(EntryKind::Directory)
    } else {
        kind
    };
    let mut scored: Vec<(i32, &IndexEntry)> = index
        .iter()
        .filter(|entry| kind.is_none_or(|kind| entry.kind == kind))
        .filter(|entry| !image_only || is_image_path(&entry.path))
        .filter_map(|entry| {
            parsed
                .score(&entry.path, entry.kind == EntryKind::Directory)
                .map(|score| (score, entry))
        })
        .collect();
    let matched = scored.len();
    let by_kind = |entry: &IndexEntry| u8::from(entry.kind == EntryKind::Directory);
    if parsed.is_fuzzy() {
        scored.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| by_kind(left.1).cmp(&by_kind(right.1)))
        });
        // Ties among files go to the most recently modified, as in fff.
        let cutoff = scored
            .get(limit.min(matched.saturating_sub(1)))
            .map(|s| s.0);
        let mut mtimes: HashMap<&str, SystemTime> = HashMap::new();
        for (score, entry) in &scored {
            if cutoff.is_some_and(|cutoff| *score < cutoff) {
                break;
            }
            if entry.kind == EntryKind::File {
                mtimes.insert(&entry.path, modified(root, &entry.path));
            }
        }
        scored.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| by_kind(left.1).cmp(&by_kind(right.1)))
                .then_with(|| {
                    mtimes
                        .get(right.1.path.as_str())
                        .cmp(&mtimes.get(left.1.path.as_str()))
                })
                .then_with(|| left.1.path.cmp(&right.1.path))
        });
    } else {
        scored.sort_by(|left, right| {
            by_kind(left.1)
                .cmp(&by_kind(right.1))
                .then_with(|| left.1.path.cmp(&right.1.path))
        });
    }
    Ranked {
        entries: scored
            .into_iter()
            .take(limit)
            .map(|(_, entry)| entry.clone())
            .collect(),
        truncated: matched > limit,
    }
}

pub async fn search(access: Access, input: SearchEntriesInput) -> Result<Value, Value> {
    let search = Some((input.query.as_str(), input.limit));
    let root = root_or_error(&access, &input.cwd, "ProjectSearchEntriesError", search)?;
    let normalized = normalize_search_query(&input.query);
    let (ranked, root) = {
        let (access, root) = (access.clone(), root.clone());
        let (limit, kind, image_only) = (input.limit, input.kind, input.image_only);
        blocking(move || {
            let index = walk(&access, &root);
            // fff takes "[" and "{" for globs; dropping them still matches "[id]" paths.
            let query = normalized.replace('[', "");
            let mut ranked = rank(&root, &index.entries, &query, limit, kind, image_only);
            if ranked.entries.is_empty() && query.contains('{') {
                ranked = rank(
                    &root,
                    &index.entries,
                    &query.replace('{', ""),
                    limit,
                    kind,
                    image_only,
                );
            }
            ranked.truncated |= index.truncated;
            (ranked, root)
        })
        .await
    };
    let mut entries = ranked.entries;
    let mut truncated = ranked.truncated;
    if input.kind != Some(EntryKind::Directory) && !input.image_only {
        let found = nested_worktree_files(&access, &root, &input.query, &entries).await;
        if !found.is_empty() {
            let total = found.len() + entries.len();
            let mut merged = found;
            merged.extend(entries);
            merged.truncate(input.limit);
            truncated |= total > input.limit;
            entries = merged;
        }
    }
    let entries: Vec<Value> = entries
        .iter()
        .map(|entry| entry_json(&entry.path, entry.kind, false))
        .collect();
    Ok(json!({ "entries": entries, "truncated": truncated }))
}

/// The index skips gitignored folders, where agents often put worktrees
/// (`.worktrees/x`); a path relative to such a worktree is found only when it
/// names an existing file exactly.
async fn nested_worktree_files(
    access: &Access,
    root: &Path,
    query: &str,
    indexed: &[IndexEntry],
) -> Vec<IndexEntry> {
    let mut relative_path = query.trim().replace('\\', "/");
    while let Some(rest) = relative_path.strip_prefix("./") {
        relative_path = rest.to_owned();
    }
    if !relative_path.contains('/')
        || relative_path.ends_with('/')
        || relative_path.starts_with('/')
        || is_windows_absolute_path(&relative_path)
        || relative_path.split('/').any(|segment| segment == "..")
        || indexed.iter().any(|entry| {
            entry.kind == EntryKind::File
                && (entry.path == relative_path
                    || entry.path.ends_with(&format!("/{relative_path}")))
        })
    {
        return Vec::new();
    }
    let ceiling = git_ceiling(access, root);
    let list = |args: &'static [&'static str]| git::Run {
        cwd: root,
        args,
        stdin: None,
        timeout: WORKTREE_LIST_TIMEOUT,
        max_output_bytes: 1024 * 1024,
        ceiling: ceiling.clone(),
    };
    // Only NUL framing keeps a newline in a worktree path. Pre-2.36 Git rejects `-z`.
    let listed = match git::run(list(&["worktree", "list", "--porcelain", "-z"])).await {
        Some(output) if output.exit_code == 0 => {
            String::from_utf8_lossy(&output.stdout).into_owned()
        }
        _ => match git::run(list(&["worktree", "list", "--porcelain"])).await {
            Some(output) if output.exit_code == 0 => {
                String::from_utf8_lossy(&output.stdout).replace('\n', "\0")
            }
            _ => return Vec::new(),
        },
    };
    let real_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let access = access.clone();
    blocking(move || {
        listed
            .split("\0\0")
            .filter_map(|record| {
                let fields: Vec<&str> = record.split('\0').collect();
                if fields.iter().any(|field| field.starts_with("prunable")) {
                    return None;
                }
                let worktree = fields
                    .iter()
                    .find_map(|field| field.strip_prefix("worktree "))?;
                let relative_root = relative_slash(&real_root, Path::new(worktree))
                    .filter(|relative| !relative.is_empty())?;
                let candidate = format!("{relative_root}/{relative_path}");
                let absolute = normalize(&real_root.join(&candidate));
                let real = fs::canonicalize(&absolute).ok()?;
                (access.allows(&absolute) && access.allows(&real) && real.is_file()).then_some(
                    IndexEntry {
                        path: candidate,
                        kind: EntryKind::File,
                    },
                )
            })
            .collect()
    })
    .await
}

pub async fn browse(access: Access, input: BrowseInput) -> Result<Value, Value> {
    let fail = |failure| browse_error(&input.partial_path, input.cwd.as_deref(), failure);
    let platform = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    if is_windows_absolute_path(&input.partial_path) {
        return Err(fail(BrowseFailure::WindowsPathUnsupported { platform }));
    }
    let resolved = if !is_explicit_relative_path(&input.partial_path) {
        normalize(&access.expand_home(&input.partial_path))
    } else {
        let Some(cwd) = input.cwd.as_deref() else {
            return Err(fail(BrowseFailure::CurrentProjectRequired));
        };
        normalize(&access.expand_home(cwd).join(&input.partial_path))
    };
    // A relative host path that is not explicit resolves from the served root.
    let resolved = if resolved.is_absolute() {
        resolved
    } else {
        access.resolve(&display(&resolved))
    };
    let ends_with_separator =
        input.partial_path.ends_with(['/', '\\']) || input.partial_path == "~";
    let (parent, prefix) = if ends_with_separator {
        (resolved.clone(), String::new())
    } else {
        (
            resolved
                .parent()
                .map_or_else(|| resolved.clone(), Path::to_path_buf),
            resolved
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    };
    let parent_shown = display(&parent);
    let listing = {
        let (access, parent) = (access.clone(), parent.clone());
        blocking(move || -> Result<Vec<(String, PathBuf)>, Option<bool>> {
            // Folders outside the served root read like folders the server may not open.
            if !access.allows(&parent)
                || fs::canonicalize(&parent).is_ok_and(|real| !access.allows(&real))
            {
                return Ok(Vec::new());
            }
            let read = match fs::read_dir(&parent) {
                Ok(read) => read,
                Err(error) => {
                    return match error.kind() {
                        std::io::ErrorKind::PermissionDenied => Ok(Vec::new()),
                        std::io::ErrorKind::NotFound => Err(Some(true)),
                        _ => Err(Some(false)),
                    };
                }
            };
            let show_hidden = ends_with_separator || prefix.starts_with('.');
            let lower_prefix = prefix.to_lowercase();
            let mut entries = Vec::new();
            for child in read.flatten() {
                let name = child.file_name().to_string_lossy().into_owned();
                if !name.to_lowercase().starts_with(&lower_prefix)
                    || (!show_hidden && name.starts_with('.'))
                    || name.trim_end() != name
                {
                    continue;
                }
                let full_path = parent.join(&name);
                let Ok(file_type) = child.file_type() else {
                    continue;
                };
                let listed = if file_type.is_dir() {
                    access.allows(&full_path)
                } else if file_type.is_symlink() {
                    fs::canonicalize(&full_path)
                        .is_ok_and(|real| access.allows(&real) && real.is_dir())
                } else {
                    false
                };
                if listed {
                    entries.push((name, full_path));
                }
            }
            entries.sort_by(|left, right| locale_compare(&left.0, &right.0, true));
            Ok(entries)
        })
        .await
    };
    match listing {
        Ok(entries) => Ok(json!({
            "parentPath": parent_shown,
            "entries": entries
                .iter()
                .map(|(name, full_path)| json!({ "name": name, "fullPath": display(full_path) }))
                .collect::<Vec<_>>(),
        })),
        Err(missing) => Err(fail(BrowseFailure::ReadDirectory {
            parent: parent_shown,
            missing: missing.unwrap_or(false),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_queries_like_the_original() {
        assert_eq!(normalize_search_query("  @Src/App "), "src/app");
        assert_eq!(normalize_search_query("./src/a.ts"), "src/a.ts");
        assert_eq!(normalize_search_query("../x"), "x");
        assert_eq!(normalize_search_query(".env"), ".env");
        assert_eq!(normalize_search_query("//@a"), "a");
    }

    #[test]
    fn adds_folder_ancestors() {
        let entries = with_directory_ancestors(vec![IndexEntry {
            path: "a/b/c.txt".into(),
            kind: EntryKind::File,
        }]);
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, ["a", "a/b", "a/b/c.txt"]);
    }
}
