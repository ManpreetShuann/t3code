//! `agentSessions.scan` and `agentSessions.import`:
//! `apps/server/src/project/AgentSessionScanner.ts` and
//! `apps/server/src/project/AgentSessionImporter.ts`.
//!
//! The scan reads the local agent transcripts (Claude, Codex and Pi) that each
//! enabled provider instance keeps, groups them by the working directory they
//! record, folds a linked worktree into its main checkout, and offers each
//! directory as a project candidate. Everything it reads is on disk, so the
//! whole method is ported.
//!
//! What this port does differently, and why:
//!
//! * The original skips the metadata read for a transcript it has already
//!   imported unchanged, taking the cwd from the import record in
//!   `ProviderSessionRuntimeRepository`. That repository is the orchestration
//!   store, which this server does not have, so every selected transcript is
//!   read. The shortcut only saves budget; the cwd it returns is the one the
//!   read finds.
//! * `readCwd` streams a transcript through a selecting JSON reader and may
//!   stop mid-record once a top-level `cwd` has been seen. This reads the same
//!   bounded prefix (8 KiB chunks, at most 1 MiB, the same per-source byte,
//!   operation and record budgets) and parses each complete record, which ends
//!   on the same record with the same cwd and the same `truncated` flag for a
//!   transcript whose prefix holds no cwd.
//! * `.jsonl.zst` rollouts are decompressed by `node:zlib`'s zstd stream in the
//!   original. There is no zstd crate in this workspace, so they are read
//!   through the `zstd` executable when the host has one and skipped when it
//!   does not. Recorded as a gap.
//! * The original's `readGitFiles` reads small git files through a `cat` child
//!   with a deadline, because a blocked `open()` pins a libuv pool thread that
//!   Effect cannot interrupt. A Rust read has no such pool, so these are read
//!   directly, with the same 1 MiB cap.
//! * `listShells()` becomes `projects_read::list`, the workspace family's
//!   project file.
//!
//! `agentSessions.import` needs the orchestration engine (it replays history
//! into threads), so only its two typed refusals are ported: a project that
//! does not exist, and one whose workspace root has changed since the scan.
//! Past those, the import answers `AgentSessionScanError` with
//! `operation: "read-projects"`, the error its project read already maps to,
//! and is recorded as a gap.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use super::{git_remote, host, paths, projects_read, settings_read, wire};
use crate::services::ServiceContext;

const SOURCES: [&str; 3] = ["claudeAgent", "codex", "pi"];

const MAX_TRANSCRIPTS_PER_SOURCE: usize = 5000;
const MAX_DISCOVERY_OPERATIONS_PER_SOURCE: usize = MAX_TRANSCRIPTS_PER_SOURCE * 4;
const MAX_METADATA_OPERATIONS_PER_SOURCE: usize = MAX_TRANSCRIPTS_PER_SOURCE * 4;
const MAX_METADATA_BYTES_PER_SOURCE: u64 = 64 * 1024 * 1024;
const MAX_METADATA_RECORDS_PER_SOURCE: usize = 100_000;
const MAX_METADATA_RECORDS_PER_TRANSCRIPT: usize = 1_000;
const MAX_TRANSCRIPT_SCAN_BYTES: u64 = 1024 * 1024;
const METADATA_READ_BYTES: u64 = 8 * 1024;
const MAX_GIT_FILE_BYTES: u64 = 1024 * 1024;
const MAX_CODEX_PROJECT_ROOT_ROWS: i64 = 100_000;
const CODEX_STATE_DATABASE: &str = "state_5.sqlite";
const COMPRESSED_TRANSCRIPT_SUFFIX: &str = ".jsonl.zst";
const ZSTD_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// `AgentSessionScanError`.
pub fn scan_error(operation: &str, message: String) -> Value {
    json!({
        "_tag": "AgentSessionScanError",
        "operation": operation,
        "cause": { "name": "Error", "message": message },
    })
}

/// `AgentSessionImportProjectNotFoundError`. Its `message` is a getter over
/// `projectId`, so the wire carries the id alone.
fn project_not_found(project_id: &str) -> Value {
    json!({
        "_tag": "AgentSessionImportProjectNotFoundError",
        "projectId": project_id,
    })
}

/// `AgentSessionImportProjectChangedError`, whose `message` is a getter too.
fn project_changed(project_id: &str) -> Value {
    json!({
        "_tag": "AgentSessionImportProjectChangedError",
        "projectId": project_id,
    })
}

pub struct ImportInput {
    project_id: String,
    expected_workspace_root: Option<String>,
}

/// `AgentSessionImportInput`.
pub fn decode_import(payload: &Value) -> Result<ImportInput, String> {
    let fields = wire::object(payload, "AgentSessionImportInput")?;
    let project_id = wire::id(fields.get("projectId"), "projectId")?;
    let expected_workspace_root = wire::optional_trimmed_non_empty(
        fields.get("expectedWorkspaceRoot"),
        "expectedWorkspaceRoot",
    )?;
    Ok(ImportInput {
        project_id,
        expected_workspace_root,
    })
}

/// The import's two typed refusals, then its recorded gap.
pub fn import(ctx: &ServiceContext, input: &ImportInput) -> Value {
    let projects = projects_read::list(&ctx.state_dir);
    let Some(project) = projects
        .iter()
        .find(|project| project.project_id == input.project_id)
    else {
        return project_not_found(&input.project_id);
    };
    if let Some(expected) = input.expected_workspace_root.as_deref()
        && paths::normalize_for_comparison(&project.workspace_root)
            != paths::normalize_for_comparison(expected)
    {
        return project_changed(&input.project_id);
    }
    scan_error(
        "read-projects",
        String::from(
            "Importing agent sessions needs the orchestration engine, which this server does not run.",
        ),
    )
}

/// The host facts the scan compares paths against.
struct Env {
    home: PathBuf,
    fold_case: bool,
    worktrees_dir: PathBuf,
    real_worktrees_dir: PathBuf,
    base_dir: PathBuf,
    real_base_dir: PathBuf,
    excluded_roots: Vec<String>,
    excluded_ancestors: Vec<PathBuf>,
}

impl Env {
    fn new(state_dir: &Path) -> Self {
        let home = host::home_dir();
        let base_dir = paths::normalize(state_dir.parent().unwrap_or(state_dir));
        let worktrees_dir = base_dir.join("worktrees");
        let real_base_dir = fs::canonicalize(&base_dir).unwrap_or_else(|_| base_dir.clone());
        let real_worktrees_dir =
            fs::canonicalize(&worktrees_dir).unwrap_or_else(|_| worktrees_dir.clone());
        // `/private/tmp` is what macOS reports for sessions started in `/tmp`.
        let excluded_roots = [
            home.clone(),
            std::env::temp_dir(),
            PathBuf::from("/tmp"),
            PathBuf::from("/private/tmp"),
        ]
        .iter()
        .map(|directory| {
            paths::normalize_for_comparison(&paths::normalize(directory).to_string_lossy())
        })
        .collect();
        Self {
            fold_case: host::platform() == "win32",
            excluded_ancestors: vec![home.join("Downloads"), home.join("Documents").join("Codex")],
            home,
            worktrees_dir,
            real_worktrees_dir,
            base_dir,
            real_base_dir,
            excluded_roots,
        }
    }

    /// `isScratchPath`.
    fn is_scratch(&self, candidate: &Path) -> bool {
        let text = candidate.to_string_lossy();
        if self
            .excluded_roots
            .contains(&paths::normalize_for_comparison(&text))
        {
            return true;
        }
        let normalized = paths::normalize_for_worktree_match(&text, self.fold_case);
        self.excluded_ancestors.iter().any(|ancestor| {
            normalized.starts_with(&paths::normalize_for_worktree_match(
                &ancestor.to_string_lossy(),
                self.fold_case,
            ))
        })
    }

    /// `isT3OwnedPath`.
    fn is_t3_owned(&self, candidate: &Path, real_dirs: bool) -> bool {
        let (base, worktrees) = if real_dirs {
            (&self.real_base_dir, &self.real_worktrees_dir)
        } else {
            (&self.base_dir, &self.worktrees_dir)
        };
        let text = candidate.to_string_lossy();
        paths::normalize_for_worktree_match(&text, self.fold_case).starts_with(
            &paths::normalize_for_worktree_match(&base.to_string_lossy(), self.fold_case),
        ) || paths::is_t3_managed_worktree(&text, &worktrees.to_string_lossy(), self.fold_case)
    }

    /// `isExcludedProjectPath`.
    fn is_excluded(&self, candidate: &Path, real_dirs: bool) -> bool {
        self.is_scratch(candidate) || self.is_t3_owned(candidate, real_dirs)
    }

    fn expand(&self, value: &str) -> PathBuf {
        PathBuf::from(settings_read::expand_home(value, &self.home))
    }
}

#[derive(Clone)]
struct TranscriptCandidate {
    file_path: PathBuf,
    mtime_ms: i64,
    provider_instance_id: String,
    size: u64,
    /// Codex only: the project roots its state database records for the rollout.
    project_roots: Option<Vec<String>>,
}

struct RawCandidate {
    cwd: String,
    source: &'static str,
    thread_count: usize,
    last_active_at_ms: Option<i64>,
}

/// `MetadataReadBudget`.
struct Budget {
    bytes: u64,
    operations: usize,
    records: usize,
    truncated: bool,
}

#[derive(Clone)]
struct GitInfo {
    remote_key: Option<String>,
    repository: Option<String>,
}

impl GitInfo {
    fn to_wire(&self) -> Value {
        json!({ "remoteKey": self.remote_key, "repository": self.repository })
    }
}

enum GitIdentity {
    Repository {
        git: Option<GitInfo>,
    },
    Worktree {
        main_checkout: Option<PathBuf>,
        git: Option<GitInfo>,
    },
    NotGit,
}

struct ProjectDirectory {
    key: String,
    path: PathBuf,
    git: Option<GitInfo>,
}

fn is_compressed(file_path: &Path) -> bool {
    file_path
        .to_string_lossy()
        .ends_with(COMPRESSED_TRANSCRIPT_SUFFIX)
}

fn mtime_ms(metadata: &fs::Metadata) -> Option<i64> {
    let modified = metadata.modified().ok()?;
    let since = modified.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// `directoryIdentity`: one key for a directory, by file id where the host has one.
fn directory_identity(target: &Path) -> String {
    let resolved = paths::normalize(target);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(metadata) = fs::metadata(&resolved)
            && metadata.ino() > 0
        {
            return format!("inode:{}:{}", metadata.dev(), metadata.ino());
        }
    }
    let real = fs::canonicalize(&resolved).unwrap_or(resolved);
    format!(
        "path:{}",
        paths::normalize_for_comparison(&real.to_string_lossy())
    )
}

/// `projectDirectoryStats`: `Some` only for a directory that may be a project.
fn project_directory_stats(env: &Env, directory: &Path) -> Option<fs::Metadata> {
    if env.is_excluded(directory, false) {
        return None;
    }
    let metadata = fs::metadata(directory).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    // Symlinks can disguise excluded worktree paths; re-check their targets.
    let real = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    (!env.is_excluded(&real, true)).then_some(metadata)
}

/// `readGitFiles` for one file: its contents, or `""` when missing or unreadable.
fn read_git_file(path: &Path) -> String {
    let Ok(metadata) = fs::metadata(path) else {
        return String::new();
    };
    if !metadata.is_file() || metadata.len() > MAX_GIT_FILE_BYTES {
        return String::new();
    }
    fs::read_to_string(path).unwrap_or_default()
}

fn git_info(config_text: &str) -> GitInfo {
    let origin_url = git_remote::parse_origin_url_from_git_config(config_text);
    GitInfo {
        remote_key: origin_url
            .as_deref()
            .map(git_remote::normalize_git_remote_url),
        repository: git_remote::repository_path_from_remote_url(origin_url.as_deref()),
    }
}

/// `readGitIdentities`.
fn read_git_identities(directories: &[PathBuf]) -> HashMap<PathBuf, GitIdentity> {
    let mut identities = HashMap::new();
    // (directory, gitDir, worktreeGitDir)
    let mut repositories: Vec<(PathBuf, PathBuf, Option<PathBuf>)> = Vec::new();
    let mut pointers: Vec<(PathBuf, PathBuf)> = Vec::new();
    for directory in directories {
        let git_path = directory.join(".git");
        match fs::metadata(&git_path) {
            Err(_) => {
                identities.insert(directory.clone(), GitIdentity::NotGit);
            }
            Ok(metadata) if metadata.is_dir() => {
                repositories.push((directory.clone(), git_path, None));
            }
            Ok(_) => pointers.push((directory.clone(), git_path)),
        }
    }

    let mut linked_worktrees: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (directory, git_path) in pointers {
        let text = read_git_file(&git_path);
        let Some(target) = git_remote::parse_gitfile_target(&text) else {
            identities.insert(directory, GitIdentity::NotGit);
            continue;
        };
        let git_dir = git_remote::resolve_against(&directory, target);
        let as_text = git_dir.to_string_lossy().replace('\\', "/");
        let trimmed = as_text.trim_end_matches('/');
        let is_worktree_dir = trimmed
            .rsplit_once('/')
            .and_then(|(head, name)| (!name.is_empty()).then_some(head))
            .is_some_and(|head| head.ends_with("/worktrees"));
        if is_worktree_dir {
            linked_worktrees.push((directory, git_dir));
        } else {
            repositories.push((directory, git_dir, None));
        }
    }

    for (directory, git_dir) in linked_worktrees {
        let common_dir = read_git_file(&git_dir.join("commondir")).trim().to_owned();
        if common_dir.is_empty() {
            identities.insert(
                directory,
                GitIdentity::Worktree {
                    main_checkout: None,
                    git: None,
                },
            );
            continue;
        }
        let resolved = git_remote::resolve_against(&git_dir, &common_dir);
        repositories.push((directory, resolved, Some(git_dir)));
    }

    for (directory, git_dir, worktree_git_dir) in repositories {
        let config_text = read_git_file(&git_dir.join("config"));
        let git = git_info(&config_text);
        // Bare repositories have no main checkout, so offer their linked worktrees independently.
        if worktree_git_dir.is_some() && !git_remote::is_bare_git_config(&config_text) {
            let main_checkout = (!config_text.is_empty()
                && git_dir.file_name().is_some_and(|name| name == ".git"))
            .then(|| git_dir.parent().map(Path::to_path_buf))
            .flatten();
            identities.insert(
                directory,
                GitIdentity::Worktree {
                    // Only a common dir named `.git` sits inside its main checkout, and
                    // an unreadable config cannot rule out a bare repository.
                    main_checkout,
                    git: Some(git),
                },
            );
            continue;
        }
        identities.insert(directory, GitIdentity::Repository { git: Some(git) });
    }
    identities
}

/// `resolveDirectoryProjects`: the project each directory counts toward.
fn resolve_directory_projects(
    env: &Env,
    resolved_directories: &[PathBuf],
) -> HashMap<PathBuf, Option<ProjectDirectory>> {
    let mut directories: Vec<(PathBuf, Option<fs::Metadata>)> = Vec::new();
    for resolved in resolved_directories {
        if directories.iter().any(|(seen, _)| seen == resolved) {
            continue;
        }
        let stats = project_directory_stats(env, resolved);
        directories.push((resolved.clone(), stats));
    }
    let statted: Vec<PathBuf> = directories
        .iter()
        .filter(|(_, stats)| stats.is_some())
        .map(|(directory, _)| directory.clone())
        .collect();
    let identities = read_git_identities(&statted);

    let mut projects = HashMap::new();
    for (resolved, stats) in directories {
        let identity = identities.get(&resolved);
        let project = match (stats.is_some(), identity) {
            (true, Some(GitIdentity::Worktree { main_checkout, git })) => {
                main_checkout.as_ref().and_then(|main| {
                    project_directory_stats(env, main).map(|_| ProjectDirectory {
                        key: directory_identity(main),
                        path: main.clone(),
                        git: git.clone(),
                    })
                })
            }
            (true, Some(GitIdentity::Repository { git })) => Some(ProjectDirectory {
                key: directory_identity(&resolved),
                path: resolved.clone(),
                git: git.clone(),
            }),
            (true, Some(GitIdentity::NotGit)) => Some(ProjectDirectory {
                key: directory_identity(&resolved),
                path: resolved.clone(),
                git: None,
            }),
            _ => None,
        };
        projects.insert(resolved, project);
    }
    projects
}

/// `splitOperationBudget`.
fn split_operation_budget(budget: usize, count: usize) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    (0..count)
        .map(|index| budget / count + usize::from(index < budget % count))
        .collect()
}

struct Discovered {
    transcripts: Vec<TranscriptCandidate>,
    truncated: bool,
    operations_used: usize,
}

/// A directory listing that spends one operation from the budget.
struct Operations {
    remaining: usize,
    truncated: bool,
}

impl Operations {
    fn read_directory(&mut self, directory: &Path) -> Vec<String> {
        if self.remaining == 0 {
            self.truncated = true;
            return Vec::new();
        }
        self.remaining -= 1;
        let Ok(entries) = fs::read_dir(directory) else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
            .collect()
    }

    fn spend(&mut self) -> bool {
        if self.remaining == 0 {
            self.truncated = true;
            return false;
        }
        self.remaining -= 1;
        true
    }
}

fn file_candidate(file_path: PathBuf, provider_instance_id: &str) -> Option<TranscriptCandidate> {
    let metadata = fs::metadata(&file_path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    Some(TranscriptCandidate {
        mtime_ms: mtime_ms(&metadata)?,
        size: metadata.len(),
        file_path,
        provider_instance_id: provider_instance_id.to_owned(),
        project_roots: None,
    })
}

/// `discoverClaudeTranscripts`.
fn discover_claude(home_path: &Path, instance_id: &str, operation_budget: usize) -> Discovered {
    let projects_dir = home_path.join("projects");
    let mut ops = Operations {
        remaining: operation_budget,
        truncated: false,
    };
    // Folder names carry no date, so read the newest folders first; dating has
    // its own allowance, apart from the reads.
    let mut dates_remaining = operation_budget;
    let mut dated: Vec<(String, i64)> = Vec::new();
    let mut undated: Vec<String> = Vec::new();
    for name in ops.read_directory(&projects_dir) {
        if dates_remaining == 0 {
            undated.push(name);
            continue;
        }
        dates_remaining -= 1;
        let Ok(metadata) = fs::metadata(projects_dir.join(&name)) else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        dated.push((name, mtime_ms(&metadata).unwrap_or(0)));
    }
    dated.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    let project_directories: Vec<String> = dated
        .into_iter()
        .map(|(name, _)| name)
        .chain(undated)
        .collect();

    let mut transcripts = Vec::new();
    for project_directory in project_directories {
        if ops.remaining == 0 {
            ops.truncated = true;
            break;
        }
        let directory = projects_dir.join(&project_directory);
        let entries: Vec<PathBuf> = ops
            .read_directory(&directory)
            .into_iter()
            .filter(|entry| entry.ends_with(".jsonl"))
            .map(|entry| directory.join(entry))
            .collect();
        for file_path in entries {
            if !ops.spend() {
                break;
            }
            if let Some(candidate) = file_candidate(file_path, instance_id) {
                transcripts.push(candidate);
            }
        }
    }
    Discovered {
        transcripts,
        truncated: ops.truncated,
        operations_used: operation_budget - ops.remaining,
    }
}

fn is_uuid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8usize, 4, 4, 4, 12])
            .all(|(group, length)| {
                group.len() == length && group.chars().all(|char| char.is_ascii_hexdigit())
            })
}

/// `CODEX_ROLLOUT_ID_PATTERN`'s first group: the rollout's own thread id, which
/// a rewound rollout follows with `_<forked id>`.
fn codex_rollout_id(file_path: &Path) -> Option<String> {
    let name = file_path.file_name()?.to_string_lossy();
    let stem = name
        .strip_suffix(COMPRESSED_TRANSCRIPT_SUFFIX)
        .or_else(|| name.strip_suffix(".jsonl"))?;
    let head = stem.split('_').next()?;
    let start = head.len().checked_sub(36)?;
    if start == 0 || head.as_bytes()[start - 1] != b'-' {
        return None;
    }
    let uuid = head.get(start..)?;
    is_uuid(uuid).then(|| uuid.to_owned())
}

/// `readCodexProjectRoots`: the project roots Codex's state database records.
fn read_codex_project_roots(home_path: &Path) -> HashMap<String, Vec<String>> {
    let database_path = home_path.join(CODEX_STATE_DATABASE);
    let mut roots: HashMap<String, Vec<String>> = HashMap::new();
    let Ok(connection) = rusqlite::Connection::open_with_flags(
        &database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return roots;
    };
    let _ = connection.busy_timeout(Duration::from_millis(100));
    let Ok(mut statement) = connection.prepare(
        "SELECT threads.id AS id, project_roots.path AS path
         FROM threads JOIN project_roots ON project_roots.project_id = threads.project_id
         ORDER BY threads.rowid DESC, project_roots.position LIMIT ?1",
    ) else {
        return roots;
    };
    let Ok(rows) = statement.query_map([MAX_CODEX_PROJECT_ROOT_ROWS], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return roots;
    };
    for row in rows.flatten() {
        if row.1.trim().is_empty() {
            continue;
        }
        roots.entry(row.0).or_default().push(row.1);
    }
    roots
}

/// `discoverCodexTranscripts`.
fn discover_codex(home_path: &Path, instance_id: &str, operation_budget: usize) -> Discovered {
    let sessions_dir = home_path.join("sessions");
    let mut ops = Operations {
        remaining: operation_budget,
        truncated: false,
    };
    let mut transcripts: Vec<TranscriptCandidate> = Vec::new();

    let newest_first = |mut names: Vec<String>| {
        names.sort();
        names.reverse();
        names
    };

    'years: for year in newest_first(ops.read_directory(&sessions_dir)) {
        if ops.remaining == 0 {
            ops.truncated = true;
            break;
        }
        for month in newest_first(ops.read_directory(&sessions_dir.join(&year))) {
            if ops.remaining == 0 {
                ops.truncated = true;
                break 'years;
            }
            for day in newest_first(ops.read_directory(&sessions_dir.join(&year).join(&month))) {
                if ops.remaining == 0 {
                    ops.truncated = true;
                    break 'years;
                }
                let directory = sessions_dir.join(&year).join(&month).join(&day);
                for entry in newest_first(ops.read_directory(&directory)) {
                    if !entry.starts_with("rollout-")
                        || !(entry.ends_with(".jsonl")
                            || entry.ends_with(COMPRESSED_TRANSCRIPT_SUFFIX))
                    {
                        continue;
                    }
                    if !ops.spend() {
                        break;
                    }
                    if let Some(candidate) = file_candidate(directory.join(entry), instance_id) {
                        transcripts.push(candidate);
                    }
                }
            }
        }
    }

    let project_roots = read_codex_project_roots(home_path);
    for transcript in &mut transcripts {
        transcript.project_roots =
            codex_rollout_id(&transcript.file_path).and_then(|id| project_roots.get(&id).cloned());
    }
    Discovered {
        transcripts,
        truncated: ops.truncated,
        operations_used: operation_budget - ops.remaining,
    }
}

/// `discoverPiTranscripts`. Pi nests sessions in one directory per cwd, but a
/// custom session directory holds them flat.
fn discover_pi(sessions_dir: &Path, instance_id: &str, operation_budget: usize) -> Discovered {
    let mut ops = Operations {
        remaining: operation_budget,
        truncated: false,
    };
    let mut transcripts = Vec::new();
    for entry in ops.read_directory(sessions_dir) {
        if ops.remaining == 0 {
            ops.truncated = true;
            break;
        }
        let entry_path = sessions_dir.join(&entry);
        let file_paths: Vec<PathBuf> = if entry.ends_with(".jsonl") {
            vec![entry_path]
        } else {
            ops.read_directory(&entry_path)
                .into_iter()
                .filter(|nested| nested.ends_with(".jsonl"))
                .map(|nested| entry_path.join(nested))
                .collect()
        };
        for file_path in file_paths {
            if !ops.spend() {
                break;
            }
            if let Some(candidate) = file_candidate(file_path, instance_id) {
                transcripts.push(candidate);
            }
        }
    }
    Discovered {
        transcripts,
        truncated: ops.truncated,
        operations_used: operation_budget - ops.remaining,
    }
}

/// `selectMetadataTranscripts`: a round over each instance's transcripts in
/// turn, so one busy instance cannot spend the whole cap.
fn select_metadata_transcripts(transcripts: Vec<TranscriptCandidate>) -> Vec<TranscriptCandidate> {
    let mut groups: Vec<Vec<TranscriptCandidate>> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for transcript in transcripts {
        match keys
            .iter()
            .position(|key| *key == transcript.provider_instance_id)
        {
            Some(index) => groups[index].push(transcript),
            None => {
                keys.push(transcript.provider_instance_id.clone());
                groups.push(vec![transcript]);
            }
        }
    }
    let mut selected = Vec::new();
    let mut cursors = vec![0usize; groups.len()];
    let mut progressed = true;
    while progressed && selected.len() < MAX_TRANSCRIPTS_PER_SOURCE {
        progressed = false;
        for (index, group) in groups.iter().enumerate() {
            if selected.len() == MAX_TRANSCRIPTS_PER_SOURCE {
                break;
            }
            if let Some(transcript) = group.get(cursors[index]) {
                cursors[index] += 1;
                selected.push(transcript.clone());
                progressed = true;
            }
        }
    }
    selected
}

/// `extractCwd`: the cwd a transcript record records. `Excluded` stops the scan
/// of a rollout that a subagent owns, even if a later record has a cwd.
enum Cwd {
    Found(String),
    Excluded,
    None,
}

fn extract_cwd(parsed: &Value, source: &str) -> Cwd {
    let Some(record) = parsed.as_object() else {
        return Cwd::None;
    };
    if source == "pi" {
        if record.get("type").and_then(Value::as_str) == Some("session")
            && let Some(cwd) = record.get("cwd").and_then(Value::as_str)
            && !cwd.trim().is_empty()
        {
            return Cwd::Found(cwd.trim().to_owned());
        }
        return Cwd::None;
    }
    if let Some(cwd) = record.get("cwd").and_then(Value::as_str)
        && !cwd.trim().is_empty()
    {
        return Cwd::Found(cwd.to_owned());
    }
    if let Some(payload) = record.get("payload").and_then(Value::as_object) {
        if source == "codex"
            && record.get("type").and_then(Value::as_str) == Some("session_meta")
            && let Some(session_source) = payload.get("source").and_then(Value::as_object)
            && (session_source.contains_key("subagent") || session_source.contains_key("subAgent"))
        {
            return Cwd::Excluded;
        }
        if let Some(nested) = payload.get("cwd").and_then(Value::as_str)
            && !nested.trim().is_empty()
        {
            return Cwd::Found(nested.to_owned());
        }
    }
    Cwd::None
}

/// The decompressed bytes of a rollout, at most `limit` of them.
///
/// Gap: the original decompresses in process with `node:zlib`; this workspace
/// has no zstd crate, so this asks the host's `zstd` and reads nothing when the
/// host has none.
async fn decompressed(file_path: &Path, limit: u64) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;

    let mut child = tokio::process::Command::new("zstd")
        .arg("-dc")
        .arg("--")
        .arg(file_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let mut buffer = Vec::new();
    let read = tokio::time::timeout(ZSTD_READ_TIMEOUT, async {
        // One byte past the limit shows that the stream had more to give.
        (&mut stdout)
            .take(limit + 1)
            .read_to_end(&mut buffer)
            .await
            .ok()
    })
    .await
    .ok()
    .flatten();
    let _ = child.start_kill();
    let _ = child.wait().await;
    read.map(|_| buffer)
}

/// Charges the per-source byte and operation budgets for the chunks a scan of
/// the first `upto` bytes needs, as the original's chunked reads do.
fn charge(charged: &mut u64, upto: u64, max_bytes: u64, budget: &mut Budget) -> bool {
    while *charged < upto {
        if budget.bytes == 0 || budget.operations == 0 {
            budget.truncated = true;
            return false;
        }
        let read_size = METADATA_READ_BYTES
            .min(max_bytes - *charged)
            .min(budget.bytes);
        if read_size == 0 {
            budget.truncated = true;
            return false;
        }
        budget.operations -= 1;
        budget.bytes -= read_size;
        *charged += read_size;
    }
    true
}

/// `readCwd`: the cwd the transcript's first records record.
async fn read_cwd(source: &str, transcript: &TranscriptCandidate, budget: &mut Budget) -> Cwd {
    if transcript.size == 0 {
        return Cwd::None;
    }
    if budget.bytes == 0 || budget.operations < 2 || budget.records == 0 {
        budget.truncated = true;
        return Cwd::None;
    }
    // The open itself costs an operation.
    budget.operations -= 1;

    let compressed = is_compressed(&transcript.file_path);
    let max_bytes = if compressed {
        MAX_TRANSCRIPT_SCAN_BYTES
    } else {
        MAX_TRANSCRIPT_SCAN_BYTES.min(transcript.size)
    };
    let Some(data) = (if compressed {
        decompressed(&transcript.file_path, max_bytes).await
    } else {
        fs::read(&transcript.file_path).ok()
    }) else {
        return Cwd::None;
    };
    // Whether the whole transcript is inside the prefix this may scan.
    let complete = data.len() as u64 <= max_bytes;

    let mut charged = 0u64;
    let mut records = 0usize;
    let mut start = 0usize;
    let mut record = |line: &[u8], budget: &mut Budget| -> Option<Cwd> {
        if records == MAX_METADATA_RECORDS_PER_TRANSCRIPT || budget.records == 0 {
            budget.truncated = true;
            return Some(Cwd::None);
        }
        records += 1;
        budget.records -= 1;
        let parsed = std::str::from_utf8(line)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())?;
        match extract_cwd(&parsed, source) {
            Cwd::None => None,
            found => Some(found),
        }
    };

    while let Some(newline) = data[start..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|offset| start + offset)
    {
        let through = newline as u64 + 1;
        if through > max_bytes {
            break;
        }
        if !charge(&mut charged, through, max_bytes, budget) {
            return Cwd::None;
        }
        if newline > start
            && let Some(found) = record(&data[start..newline], budget)
        {
            return found;
        }
        start = newline + 1;
    }

    // `readLastRecord`: a transcript whose last record has no newline still
    // counts, but only once the whole of it has been read.
    if !complete {
        budget.truncated = true;
        return Cwd::None;
    }
    if start < data.len() {
        if !charge(&mut charged, data.len() as u64, max_bytes, budget) {
            return Cwd::None;
        }
        if let Some(found) = record(&data[start..], budget) {
            return found;
        }
    }
    Cwd::None
}

/// `projectCwd`: a rollout left in a scratch folder takes its project's root.
fn project_cwd(env: &Env, cwd: &str, project_roots: Option<&Vec<String>>) -> String {
    let Some(roots) = project_roots else {
        return cwd.to_owned();
    };
    let resolved = paths::normalize(&env.expand(cwd.trim()));
    if !env.is_scratch(&resolved) || env.is_t3_owned(&resolved, false) {
        return cwd.to_owned();
    }
    let real = fs::canonicalize(&resolved).unwrap_or(resolved);
    if env.is_t3_owned(&real, true) {
        return cwd.to_owned();
    }
    roots
        .first()
        .map_or_else(|| cwd.to_owned(), String::to_owned)
}

/// `groupTranscriptsByCwd`.
async fn group_transcripts_by_cwd(
    env: &Env,
    source: &'static str,
    transcripts: Vec<TranscriptCandidate>,
    budget: &mut Budget,
) -> Vec<RawCandidate> {
    let mut keys: Vec<String> = Vec::new();
    let mut groups: Vec<RawCandidate> = Vec::new();
    for transcript in transcripts {
        let Cwd::Found(cwd) = read_cwd(source, &transcript, budget).await else {
            continue;
        };
        let cwd = project_cwd(env, &cwd, transcript.project_roots.as_ref());
        let key = format!("{}\0{cwd}", transcript.provider_instance_id);
        match keys.iter().position(|seen| *seen == key) {
            Some(index) => {
                let group = &mut groups[index];
                group.thread_count += 1;
                group.last_active_at_ms = Some(
                    group
                        .last_active_at_ms
                        .map_or(transcript.mtime_ms, |known| known.max(transcript.mtime_ms)),
                );
            }
            None => {
                keys.push(key);
                groups.push(RawCandidate {
                    cwd,
                    source,
                    thread_count: 1,
                    last_active_at_ms: Some(transcript.mtime_ms),
                });
            }
        }
    }
    groups
}

/// The home directory and instance id each enabled instance of `source` scans.
fn provider_homes(
    env: &Env,
    settings: &settings_read::Settings,
    source: &str,
) -> Vec<(PathBuf, String)> {
    let instances_map = settings.provider_instances();
    let mut instances: Vec<(String, Value)> = instances_map
        .iter()
        .filter(|(_, instance)| {
            instance.get("driver").and_then(Value::as_str) == Some(source)
                && settings_read::instance_enabled(instance)
        })
        .map(|(id, instance)| (id.clone(), instance.clone()))
        .collect();
    if !instances_map.contains_key(source) {
        let default_instance = json!({ "driver": source });
        if settings_read::instance_enabled(&default_instance) {
            instances.push((source.to_owned(), default_instance));
        }
    }
    instances.sort_by_key(|(id, _)| usize::from(id != source));

    let mut homes: Vec<(PathBuf, String)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (instance_id, instance) in instances {
        let config = instance.get("config").cloned().unwrap_or_else(|| json!({}));
        let Some(config) = config.as_object().cloned() else {
            continue;
        };
        let configured = |name: &str| -> Option<String> {
            match config.get(name) {
                None => Some(String::new()),
                Some(Value::String(value)) => Some(value.trim().to_owned()),
                // A config this schema rejects skips the instance, as the
                // original's `Option.isNone(config)` branch does.
                Some(_) => None,
            }
        };
        let environment_home = |name: &str| -> Option<String> {
            settings_read::instance_environment(&instance, name)
                .map(str::to_owned)
                .or_else(|| std::env::var(name).ok())
        };

        let home_path = match source {
            "pi" => {
                let variable = |name: &str| -> Option<String> {
                    settings_read::instance_environment(&instance, name)
                        .map(str::to_owned)
                        .or_else(|| std::env::var(name).ok())
                        .filter(|value| !value.is_empty())
                };
                let home = if host::platform() == "win32" {
                    variable("USERPROFILE")
                } else {
                    variable("HOME")
                }
                .map(PathBuf::from)
                .unwrap_or_else(|| env.home.clone());
                match variable("PI_CODING_AGENT_SESSION_DIR") {
                    Some(session_dir) => paths::normalize(&PathBuf::from(
                        settings_read::expand_home(&session_dir, &home),
                    )),
                    None => {
                        let agent_dir = match variable("PI_CODING_AGENT_DIR") {
                            Some(dir) => PathBuf::from(settings_read::expand_home(&dir, &home)),
                            None => home.join(".pi").join("agent"),
                        };
                        paths::normalize(&agent_dir.join("sessions"))
                    }
                }
            }
            "claudeAgent" => {
                // `resolveClaudeConfigDir`.
                let Some(configured_home) = configured("homePath") else {
                    continue;
                };
                if !configured_home.is_empty() {
                    paths::normalize(&env.expand(&configured_home))
                } else {
                    let from_environment = environment_home("CLAUDE_CONFIG_DIR")
                        .map(|value| value.trim().to_owned())
                        .unwrap_or_default();
                    if from_environment.is_empty() {
                        env.home.join(".claude")
                    } else {
                        paths::normalize(&env.expand(&from_environment))
                    }
                }
            }
            _ => {
                // `resolveCodexHomeLayout(...).sharedHomePath`.
                let (Some(configured_home), Some(shadow)) =
                    (configured("homePath"), configured("shadowHomePath"))
                else {
                    continue;
                };
                let codex_home = environment_home("CODEX_HOME").unwrap_or_default();
                let home_path = if configured_home.is_empty()
                    && shadow.is_empty()
                    && !codex_home.trim().is_empty()
                {
                    codex_home
                } else {
                    configured_home
                };
                if home_path.trim().is_empty() {
                    paths::normalize(&env.home.join(".codex"))
                } else {
                    paths::normalize(&env.expand(&home_path))
                }
            }
        };

        let home_key = format!("{source}\0{}", directory_identity(&home_path));
        if seen.contains(&home_key) {
            continue;
        }
        seen.push(home_key);
        homes.push((home_path, instance_id));
    }
    homes
}

/// `collectCandidates`.
async fn collect_candidates(
    ctx: &ServiceContext,
    env: &Env,
) -> Result<(Vec<RawCandidate>, bool), Value> {
    let settings = settings_read::load(&ctx.state_dir)
        .map_err(|error| scan_error("read-settings", error.message))?;
    let mut raw: Vec<RawCandidate> = Vec::new();
    let mut truncated = false;

    for source in SOURCES {
        let homes = provider_homes(env, &settings, source);
        let shares = split_operation_budget(MAX_DISCOVERY_OPERATIONS_PER_SOURCE, homes.len());
        let mut discovered: Vec<Discovered> = Vec::new();
        for (index, (home_path, instance_id)) in homes.iter().enumerate() {
            let operation_budget = shares.get(index).copied().unwrap_or(0);
            discovered.push(if operation_budget == 0 {
                Discovered {
                    transcripts: Vec::new(),
                    truncated: true,
                    operations_used: 0,
                }
            } else {
                discover(source, home_path, instance_id, operation_budget)
            });
        }
        // Budget that small homes left unused goes to the homes that ran out,
        // which rescan with it.
        let mut unused = MAX_DISCOVERY_OPERATIONS_PER_SOURCE
            .saturating_sub(discovered.iter().map(|one| one.operations_used).sum());
        let mut starved: Vec<usize> = discovered
            .iter()
            .enumerate()
            .filter(|(_, one)| one.truncated)
            .map(|(index, _)| index)
            .collect();
        while unused > 0 && !starved.is_empty() {
            for (position, index) in starved.iter().copied().enumerate() {
                if unused == 0 {
                    break;
                }
                let (home_path, instance_id) = &homes[index];
                let before = discovered[index].operations_used;
                let extra = unused.div_ceil(starved.len() - position);
                let result = discover(source, home_path, instance_id, before + extra);
                unused = unused.saturating_sub(result.operations_used - before);
                discovered[index] = result;
            }
            starved.retain(|index| discovered[*index].truncated);
        }

        let mut transcripts: Vec<TranscriptCandidate> = Vec::new();
        for result in discovered {
            truncated |= result.truncated;
            transcripts.extend(result.transcripts);
        }
        transcripts.sort_by(|left, right| {
            right
                .mtime_ms
                .cmp(&left.mtime_ms)
                .then_with(|| left.file_path.cmp(&right.file_path))
        });
        if transcripts.len() > MAX_TRANSCRIPTS_PER_SOURCE {
            truncated = true;
        }
        let selected = select_metadata_transcripts(transcripts);
        let mut budget = Budget {
            bytes: MAX_METADATA_BYTES_PER_SOURCE,
            operations: MAX_METADATA_OPERATIONS_PER_SOURCE,
            records: MAX_METADATA_RECORDS_PER_SOURCE,
            truncated: false,
        };
        raw.extend(group_transcripts_by_cwd(env, source, selected, &mut budget).await);
        truncated |= budget.truncated;
    }

    Ok((raw, truncated))
}

fn discover(
    source: &str,
    home_path: &Path,
    instance_id: &str,
    operation_budget: usize,
) -> Discovered {
    match source {
        "claudeAgent" => discover_claude(home_path, instance_id, operation_budget),
        "codex" => discover_codex(home_path, instance_id, operation_budget),
        _ => discover_pi(home_path, instance_id, operation_budget),
    }
}

struct Merged {
    path: PathBuf,
    sources: Vec<&'static str>,
    thread_count: usize,
    last_active_at_ms: Option<i64>,
    git: Option<GitInfo>,
}

/// `AgentSessionScanner.scan`.
pub async fn scan(ctx: &ServiceContext) -> Result<Value, Value> {
    let env = Env::new(&ctx.state_dir);
    let (raw, truncated) = collect_candidates(ctx, &env).await?;

    let candidate_directories: Vec<PathBuf> = raw
        .iter()
        .filter_map(|candidate| {
            let expanded = env.expand(candidate.cwd.trim());
            expanded.is_absolute().then(|| paths::normalize(&expanded))
        })
        .collect();
    let directory_projects = resolve_directory_projects(&env, &candidate_directories);

    let mut keys: Vec<String> = Vec::new();
    let mut merged: Vec<Merged> = Vec::new();
    for candidate in &raw {
        let expanded = env.expand(candidate.cwd.trim());
        if !expanded.is_absolute() {
            continue;
        }
        let Some(Some(project)) = directory_projects.get(&paths::normalize(&expanded)) else {
            continue;
        };
        match keys.iter().position(|key| *key == project.key) {
            None => {
                keys.push(project.key.clone());
                merged.push(Merged {
                    path: project.path.clone(),
                    sources: vec![candidate.source],
                    thread_count: candidate.thread_count,
                    last_active_at_ms: candidate.last_active_at_ms,
                    git: project.git.clone(),
                });
            }
            Some(index) => {
                let existing = &mut merged[index];
                if !existing.sources.contains(&candidate.source) {
                    existing.sources.push(candidate.source);
                }
                existing.thread_count += candidate.thread_count;
                existing.last_active_at_ms =
                    match (existing.last_active_at_ms, candidate.last_active_at_ms) {
                        (Some(left), Some(right)) => Some(left.max(right)),
                        (left, right) => left.or(right),
                    };
            }
        }
    }

    // Resolve persisted roots too; transcripts may use different symlinks to
    // the same directory.
    let imported = projects_read::list(&ctx.state_dir);
    let mut imported_by_root: HashMap<String, &projects_read::Project> = HashMap::new();
    for project in &imported {
        let root = paths::normalize(&env.expand(&project.workspace_root));
        imported_by_root.insert(
            paths::normalize_for_comparison(&root.to_string_lossy()),
            project,
        );
        imported_by_root.insert(directory_identity(&root), project);
    }

    let mut candidates: Vec<Value> = Vec::new();
    for (index, entry) in merged.iter().enumerate() {
        let imported_project = imported_by_root
            .get(&paths::normalize_for_comparison(
                &entry.path.to_string_lossy(),
            ))
            .or_else(|| imported_by_root.get(&keys[index]));
        let candidate_path = imported_project.map_or_else(
            || entry.path.to_string_lossy().into_owned(),
            |project| project.workspace_root.clone(),
        );
        let title = Path::new(&candidate_path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| candidate_path.clone());
        let mut candidate = Map::new();
        candidate.insert("path".into(), Value::String(candidate_path));
        candidate.insert("title".into(), Value::String(title));
        if let Some(project) = imported_project {
            candidate.insert(
                "projectId".into(),
                Value::String(project.project_id.clone()),
            );
        }
        candidate.insert("sources".into(), json!(entry.sources));
        candidate.insert("threadCount".into(), json!(entry.thread_count));
        candidate.insert(
            "lastActiveAt".into(),
            entry.last_active_at_ms.map_or(Value::Null, |millis| {
                Value::String(wire::iso_millis(millis))
            }),
        );
        candidate.insert(
            "alreadyImported".into(),
            Value::Bool(imported_project.is_some()),
        );
        candidate.insert(
            "git".into(),
            entry.git.as_ref().map_or(Value::Null, GitInfo::to_wire),
        );
        candidates.push(Value::Object(candidate));
    }

    candidates.sort_by(|left, right| {
        let path = |value: &Value| {
            value
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let active = |value: &Value| {
            value
                .get("lastActiveAt")
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        match (active(left), active(right)) {
            (one, other) if one == other => path(left).cmp(&path(right)),
            (None, _) => std::cmp::Ordering::Greater,
            (_, None) => std::cmp::Ordering::Less,
            (Some(one), Some(other)) => other.cmp(&one),
        }
    });

    let mut result = Map::new();
    result.insert("candidates".into(), Value::Array(candidates));
    result.insert(
        "scannedAt".into(),
        Value::String(wire::iso_millis(wire::now_millis())),
    );
    if truncated {
        result.insert("truncated".into(), Value::Bool(true));
    }
    Ok(Value::Object(result))
}
