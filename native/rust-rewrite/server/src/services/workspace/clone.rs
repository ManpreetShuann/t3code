//! `projectClone.start`, `projectClone.cancel`, `projectClone.retry` and
//! `subscribeProjectClones`, ported from `ProjectCloneTracker.ts` and the clone half of
//! `SourceControlRepositoryService.ts`.
//!
//! A clone runs as its own task with no deadline; cancelling drops that task, which kills Git,
//! and then removes the partial checkout. Progress comes from Git's own `--progress` redraws.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex as SyncMutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc, watch};

use super::git;
use super::paths::{base_name, clamp_text, display, now_iso, real_path, resolve};

const DETAIL_MAX: usize = 200;
const ERROR_MAX: usize = 1_000;
/// `DONE_RETENTION`: a finished clone stays listed this long so clients can show the result.
const DONE_RETENTION: Duration = Duration::from_secs(30);
/// `STALL_AFTER`: Git prints nothing while a transfer waits on the network, so after this the
/// last transfer speed in `detail` is no longer true.
const STALL_AFTER: Duration = Duration::from_secs(20);
/// `LFS_DOWNLOAD_POLL_INTERVAL`.
const LFS_POLL: Duration = Duration::from_secs(2);

// --------------------------------------------------------------- progress parsing

/// `parseGitCloneProgressLine`'s stage prefixes, in the original's order.
const STAGE_PREFIXES: [(&str, &str); 8] = [
    ("remote: Enumerating objects", "counting"),
    ("remote: Counting objects", "counting"),
    ("remote: Compressing objects", "counting"),
    ("Receiving objects", "receiving"),
    ("Resolving deltas", "resolving"),
    ("Updating files", "checkout"),
    ("Checking out files", "checkout"),
    ("Filtering content", "checkout"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub stage: &'static str,
    pub percent: Option<u8>,
    pub detail: Option<String>,
}

static PERCENT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?s):\s+(\d+)%\s+\((\d+)/(\d+)\)(.*)$").expect("static pattern")
});

/// One bare-CR progress redraw. `None` for a line that is not progress.
pub fn parse_progress_line(line: &str) -> Option<Progress> {
    let trimmed = line.trim();
    let stage = STAGE_PREFIXES
        .iter()
        .find(|(prefix, _)| trimmed.starts_with(prefix))
        .map(|(_, stage)| *stage)?;
    let bare = Progress {
        stage,
        percent: None,
        detail: None,
    };
    let Some(matched) = PERCENT.captures(trimmed) else {
        return Some(bare);
    };
    let mut tail = matched
        .get(4)
        .map(|group| group.as_str())
        .unwrap_or_default()
        .trim_end();
    if let Some(head) = tail.strip_suffix(", done.") {
        tail = head.trim_end();
    }
    if !tail.is_empty() && !tail.starts_with(',') {
        return Some(bare);
    }
    let percent = matched[1].parse::<u64>().unwrap_or(100).min(100) as u8;
    let raw_detail = tail.get(1..).unwrap_or_default().trim();
    Some(Progress {
        stage,
        percent: Some(percent),
        detail: (!raw_detail.is_empty() && raw_detail != "done.").then(|| raw_detail.to_owned()),
    })
}

/// `isGitFilterProgressLine`: Git counts filtered files only as each one lands, so this prefix
/// marks the Git LFS phase.
pub fn is_filter_progress_line(line: &str) -> bool {
    line.trim_start().starts_with("Filtering content")
}

/// `gitLfsDownloadProgressLine`: Git prints nothing while a Git LFS object downloads, so the
/// bytes of the unfinished ones are reported instead.
pub fn lfs_progress_line(partial_bytes: u64, percent: Option<u8>) -> Progress {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let bytes = partial_bytes as f64;
    let size = if bytes >= GIB {
        format!("{:.2} GiB", bytes / GIB)
    } else {
        format!("{:.1} MiB", bytes / MIB)
    };
    Progress {
        stage: "checkout",
        percent,
        detail: Some(format!("Downloading Git LFS objects: {size} in progress")),
    }
}

// --------------------------------------------------------------- URL redaction

/// `redactRemoteUrl`: credentials are kept out of client snapshots; Git still gets them.
/// A clone URL has no legitimate query, so one that is present is a token.
pub fn redact_remote_url(remote_url: &str) -> String {
    let Some((scheme, rest)) = split_scheme(remote_url) else {
        return remote_url.to_owned();
    };
    let (authority, path) = match rest.find(['/', '?', '#']) {
        None => (rest, ""),
        Some(at) => rest.split_at(at),
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let query_at = path.find('?');
    if host == authority && query_at.is_none() {
        return remote_url.to_owned();
    }
    let path = query_at.map_or(path, |at| &path[..at]);
    // `URL.toString()` always keeps a path, so a bare host gains the trailing slash it had.
    let path = if path.is_empty() { "/" } else { path };
    format!("{scheme}{host}{path}")
}

/// `scheme://` with the rest, for a URL with an authority; `None` for anything else.
fn split_scheme(url: &str) -> Option<(&str, &str)> {
    let at = url.find("://")?;
    let scheme = &url[..at];
    let mut letters = scheme.chars();
    let first = letters.next()?;
    if !first.is_ascii_alphabetic()
        || !letters.all(|ch| ch.is_ascii_alphanumeric() || "+.-".contains(ch))
    {
        return None;
    }
    Some((&url[..at + 3], &url[at + 3..]))
}

/// `redactUrlCredentials`: used on the stderr tail, which becomes user-facing text. Git writes
/// the URL inside quotes, so the scheme is found wherever it stands in a word, not only at its
/// start. Userinfo runs to the last `@` before the host boundary, and a query is a token.
pub fn redact_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_inclusive(char::is_whitespace) {
        let Some(url_at) = scheme_start(word) else {
            out.push_str(word);
            continue;
        };
        let (lead, url) = word.split_at(url_at);
        out.push_str(lead);
        let (scheme, rest) = split_scheme(url).expect("the scheme was just found");
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let host = rest[..authority_end]
            .rsplit_once('@')
            .map_or(&rest[..authority_end], |(_, host)| host);
        let tail = &rest[authority_end..];
        out.push_str(scheme);
        out.push_str(host);
        match tail.find('?') {
            None => out.push_str(tail),
            Some(query_at) => {
                out.push_str(&tail[..query_at]);
                let rest = &tail[query_at..];
                // A quoted URL keeps its closing quote and what follows it; an unquoted one
                // loses the query to the end of the word, as `URL_QUERY` does.
                let quote = lead
                    .chars()
                    .next_back()
                    .filter(|ch| *ch == '\'' || *ch == '"');
                match quote.and_then(|quote| rest.rfind(quote)) {
                    Some(close) => out.push_str(&rest[close..]),
                    None => out.push_str(&rest[rest.trim_end().len()..]),
                }
            }
        }
    }
    out
}

/// Where a `scheme://` begins in `word`, with a word boundary before it.
fn scheme_start(word: &str) -> Option<usize> {
    let marker = word.find("://")?;
    let bytes = word.as_bytes();
    let mut start = marker;
    while start > 0 {
        let byte = bytes[start - 1];
        if byte.is_ascii_alphanumeric() || b"+.-".contains(&byte) {
            start -= 1;
        } else {
            break;
        }
    }
    let begins = bytes.get(start).is_some_and(u8::is_ascii_alphabetic);
    let boundary =
        start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
    (begins && boundary && start < marker).then_some(start)
}

// --------------------------------------------------------------- the tracker

#[derive(Clone, Debug)]
pub struct CloneInput {
    /// What Git is given; may carry credentials and never leaves the server.
    pub clone_url: String,
    pub destination_path: String,
    pub remote_url: String,
}

#[derive(Clone, Debug)]
struct Snapshot {
    project_id: String,
    remote_url: String,
    destination_path: String,
    phase: &'static str,
    stage: &'static str,
    percent: Option<u8>,
    detail: Option<String>,
    stalled: bool,
    error: Option<String>,
    started_at: String,
    ended_at: Option<String>,
    sequence: u64,
}

impl Snapshot {
    fn to_json(&self) -> Value {
        json!({
            "projectId": self.project_id,
            "remoteUrl": self.remote_url,
            "destinationPath": self.destination_path,
            // No forge is reachable here, so a clone is never tied to a known repository.
            "repository": Value::Null,
            "phase": self.phase,
            "stage": self.stage,
            "percent": self.percent.map_or(Value::Null, |percent| json!(percent)),
            "detail": self.detail.clone().map_or(Value::Null, Value::String),
            "stalled": self.stalled,
            "error": self.error.clone().map_or(Value::Null, Value::String),
            "startedAt": self.started_at,
            "endedAt": self.ended_at.clone().map_or(Value::Null, Value::String),
            "sequence": self.sequence,
        })
    }
}

struct Tracked {
    snapshot: Snapshot,
    running: Option<tokio::task::JoinHandle<()>>,
    retention: Option<tokio::task::JoinHandle<()>>,
    input: CloneInput,
}

struct Registry {
    /// Insertion order, as the original's `Map` keeps it.
    clones: Vec<(String, Tracked)>,
    sequence: u64,
}

impl Registry {
    fn find(&mut self, project_id: &str) -> Option<&mut Tracked> {
        self.clones
            .iter_mut()
            .find(|(id, _)| id == project_id)
            .map(|(_, tracked)| tracked)
    }

    fn list(&self) -> Vec<Value> {
        self.clones
            .iter()
            .map(|(_, tracked)| tracked.snapshot.to_json())
            .collect()
    }
}

pub struct Lane {
    state: Mutex<Registry>,
    changes: watch::Sender<Vec<Value>>,
}

static LANES: LazyLock<SyncMutex<BTreeMap<PathBuf, Arc<Lane>>>> =
    LazyLock::new(|| SyncMutex::new(BTreeMap::new()));

/// One tracker per state directory, so each server's clones are its own.
pub fn lane(state_dir: &Path) -> Arc<Lane> {
    let mut lanes = LANES.lock().expect("clone lanes");
    lanes
        .entry(state_dir.to_path_buf())
        .or_insert_with(|| {
            Arc::new(Lane {
                state: Mutex::new(Registry {
                    clones: Vec::new(),
                    sequence: 0,
                }),
                changes: watch::channel(Vec::new()).0,
            })
        })
        .clone()
}

impl Lane {
    async fn publish(&self) {
        let list = self.state.lock().await.list();
        let _ = self.changes.send(list);
    }

    /// `modify`: changes one snapshot, bumps the shared sequence and publishes the whole list.
    async fn modify(&self, project_id: &str, mutate: impl FnOnce(&mut Snapshot)) {
        {
            let mut state = self.state.lock().await;
            state.sequence += 1;
            let sequence = state.sequence;
            let Some(tracked) = state.find(project_id) else {
                return;
            };
            mutate(&mut tracked.snapshot);
            tracked.snapshot.sequence = sequence;
        }
        self.publish().await;
    }

    /// `subscribeProjectClones`: the list now, then the list after each change. One event is the
    /// whole array, as `ProjectCloneListEvent` has it.
    pub async fn stream(self: &Arc<Self>) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
        let initial = self.state.lock().await.list();
        let mut changes = self.changes.subscribe();
        changes.mark_unchanged();
        let (tx, rx) = mpsc::channel(8);
        tokio::spawn(async move {
            while changes.changed().await.is_ok() {
                let list = changes.borrow_and_update().clone();
                if tx.send(vec![Value::Array(list)]).await.is_err() {
                    return;
                }
            }
        });
        (vec![Value::Array(initial)], rx)
    }

    /// `ProjectCloneTracker.start`, with `prepareClone` folded in.
    pub async fn start(
        self: &Arc<Self>,
        project_id: &str,
        input: CloneInput,
        started_at: String,
    ) -> Result<Value, String> {
        let snapshot = Snapshot {
            project_id: project_id.to_owned(),
            remote_url: input.remote_url.clone(),
            destination_path: input.destination_path.clone(),
            phase: "running",
            stage: "connecting",
            percent: None,
            detail: None,
            stalled: false,
            error: None,
            started_at,
            ended_at: None,
            sequence: 0,
        };
        {
            let mut state = self.state.lock().await;
            // Only a running clone owns its destination; a failed or cancelled one left nothing
            // behind, so a fresh start supersedes it.
            let overlapping: Vec<String> = state
                .clones
                .iter()
                .filter(|(id, tracked)| {
                    id == project_id || tracked.input.destination_path == input.destination_path
                })
                .map(|(id, _)| id.clone())
                .collect();
            if state.clones.iter().any(|(id, tracked)| {
                overlapping.contains(id) && tracked.snapshot.phase == "running"
            }) {
                return Err("A clone into this destination is already in progress.".to_owned());
            }
            // A superseded done entry's pending removal would otherwise delete the new claim.
            for stale in &overlapping {
                if let Some(tracked) = state.find(stale)
                    && let Some(retention) = tracked.retention.take()
                {
                    retention.abort();
                }
            }
            state.clones.retain(|(id, _)| !overlapping.contains(id));
            state.sequence += 1;
            let mut snapshot = snapshot;
            snapshot.sequence = state.sequence;
            state.clones.push((
                project_id.to_owned(),
                Tracked {
                    snapshot,
                    running: None,
                    retention: None,
                    input: input.clone(),
                },
            ));
        }
        self.publish().await;
        self.launch(project_id).await;
        Ok(json!({
            "projectId": project_id,
            "cwd": input.destination_path,
            "remoteUrl": input.remote_url,
            "repository": Value::Null,
        }))
    }

    async fn launch(self: &Arc<Self>, project_id: &str) {
        let input = {
            let mut state = self.state.lock().await;
            match state.find(project_id) {
                None => return,
                Some(tracked) => tracked.input.clone(),
            }
        };
        let lane = Arc::clone(self);
        let id = project_id.to_owned();
        let handle = tokio::spawn(async move { lane.run_clone(&id, input).await });
        if let Some(tracked) = self.state.lock().await.find(project_id) {
            tracked.running = Some(handle);
        }
    }

    /// The clone itself, watching for a stall and for Git LFS progress as the original does.
    async fn run_clone(self: Arc<Self>, project_id: &str, input: CloneInput) {
        let destination = PathBuf::from(&input.destination_path);
        let Some(parent) = destination.parent().map(Path::to_path_buf) else {
            self.finish(
                project_id,
                "failed",
                Some("Choose a destination path before cloning."),
            )
            .await;
            return;
        };
        let name = base_name(&destination);
        let (lines, mut received) = mpsc::unbounded_channel();
        let cloning = git::clone(&parent, &input.clone_url, &name, lines);
        let mut cloning = Box::pin(cloning);
        let mut stderr_tail: Vec<String> = Vec::new();
        let mut filter_percent: Option<u8> = None;
        let mut lfs_previous = 0u64;
        let result = loop {
            tokio::select! {
                finished = &mut cloning => break finished,
                line = received.recv() => {
                    let Some(git::CloneLine(line)) = line else {
                        // Git closed stderr; wait for the process itself.
                        break (&mut cloning).await;
                    };
                    match parse_progress_line(&line) {
                        Some(progress) => {
                            if is_filter_progress_line(&line) {
                                filter_percent = progress.percent;
                            }
                            self.progress(project_id, &progress).await;
                        }
                        None => {
                            let trimmed = line.trim();
                            // Git echoes the remote in some failures; the tail becomes user-facing text.
                            if !trimmed.is_empty() && !trimmed.starts_with("Cloning into") {
                                stderr_tail.push(redact_url_credentials(trimmed));
                                if stderr_tail.len() > 4 {
                                    stderr_tail.remove(0);
                                }
                            }
                        }
                    }
                }
                () = tokio::time::sleep(STALL_AFTER) => {
                    // Marks the clone stalled once, then waits for Git to speak again.
                    self.mark_stalled(project_id).await;
                    // A plain clone gives no other sign of life than its partial LFS files.
                    loop {
                        tokio::select! {
                            finished = &mut cloning => return self.settle(project_id, finished, &stderr_tail).await,
                            line = received.recv() => {
                                if let Some(git::CloneLine(line)) = line
                                    && let Some(progress) = parse_progress_line(&line)
                                {
                                    self.progress(project_id, &progress).await;
                                    break;
                                }
                            }
                            () = tokio::time::sleep(LFS_POLL) => {
                                let current = lfs_partial_bytes(&destination);
                                if current > 0 && current != lfs_previous {
                                    let progress = lfs_progress_line(current, filter_percent);
                                    self.progress(project_id, &progress).await;
                                    lfs_previous = current;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        };
        self.settle(project_id, result, &stderr_tail).await;
    }

    async fn settle(
        self: &Arc<Self>,
        project_id: &str,
        result: Result<git::Output, String>,
        stderr_tail: &[String],
    ) {
        let detail = match &result {
            Ok(output) if output.ok() => None,
            Ok(_) | Err(_) => Some(if stderr_tail.is_empty() {
                "The repository could not be cloned.".to_owned()
            } else {
                stderr_tail.join(" ")
            }),
        };
        match detail {
            None => self.finish(project_id, "done", None).await,
            Some(detail) => self.finish(project_id, "failed", Some(&detail)).await,
        }
    }

    async fn progress(self: &Arc<Self>, project_id: &str, update: &Progress) {
        let update = update.clone();
        self.modify(project_id, move |snapshot| {
            snapshot.stage = update.stage;
            snapshot.percent = update.percent;
            snapshot.detail = update.detail.map(|detail| clamp_text(&detail, DETAIL_MAX));
            snapshot.stalled = false;
        })
        .await;
    }

    async fn mark_stalled(self: &Arc<Self>, project_id: &str) {
        self.modify(project_id, |snapshot| snapshot.stalled = true)
            .await;
    }

    /// `finish`: records the outcome, then schedules a done clone's removal.
    async fn finish(self: &Arc<Self>, project_id: &str, phase: &'static str, error: Option<&str>) {
        let ended_at = now_iso();
        let error = error.map(|text| clamp_text(text, ERROR_MAX));
        self.modify(project_id, move |snapshot| {
            snapshot.phase = phase;
            snapshot.ended_at = Some(ended_at);
            if phase == "done" {
                snapshot.percent = Some(100);
            }
            snapshot.stalled = false;
            snapshot.error = error;
        })
        .await;
        if let Some(tracked) = self.state.lock().await.find(project_id) {
            tracked.running = None;
        }
        if phase == "done" {
            self.schedule_removal(project_id).await;
        }
    }

    async fn schedule_removal(self: &Arc<Self>, project_id: &str) {
        let lane = Arc::clone(self);
        let id = project_id.to_owned();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(DONE_RETENTION).await;
            lane.remove(&id).await;
        });
        if let Some(tracked) = self.state.lock().await.find(project_id) {
            if let Some(previous) = tracked.retention.replace(handle) {
                previous.abort();
            }
        } else {
            handle.abort();
        }
    }

    async fn remove(self: &Arc<Self>, project_id: &str) {
        {
            let mut state = self.state.lock().await;
            state.clones.retain(|(id, _)| id != project_id);
        }
        self.publish().await;
    }

    /// `ProjectCloneTracker.cancel`: interrupts a running clone and removes the partial checkout.
    pub async fn cancel(self: &Arc<Self>, project_id: &str) -> bool {
        let (running, destination) = {
            let mut state = self.state.lock().await;
            match state.find(project_id) {
                Some(tracked)
                    if tracked.snapshot.phase == "running" && tracked.running.is_some() =>
                {
                    (
                        tracked.running.take(),
                        tracked.input.destination_path.clone(),
                    )
                }
                _ => return false,
            }
        };
        if let Some(handle) = running {
            handle.abort();
            let _ = handle.await;
        }
        let phase = self
            .state
            .lock()
            .await
            .find(project_id)
            .map(|tracked| tracked.snapshot.phase);
        // Git may have finished while the interrupt was landing; a complete checkout is the user's.
        if phase == Some("done") {
            return true;
        }
        if phase == Some("running") {
            self.finish(project_id, "cancelled", None).await;
        }
        let _ = discard_clone(Path::new(&destination));
        true
    }

    /// `ProjectCloneTracker.retry`: only a failed or cancelled clone may be started again.
    pub async fn retry(self: &Arc<Self>, project_id: &str) -> Result<bool, String> {
        let destination = {
            let mut state = self.state.lock().await;
            match state.find(project_id) {
                Some(tracked)
                    if tracked.snapshot.phase == "failed"
                        || tracked.snapshot.phase == "cancelled" =>
                {
                    tracked.input.destination_path.clone()
                }
                _ => return Ok(false),
            }
        };
        discard_clone(Path::new(&destination))?;
        let started_at = now_iso();
        self.modify(project_id, move |snapshot| {
            snapshot.phase = "running";
            snapshot.stage = "connecting";
            snapshot.percent = None;
            snapshot.detail = None;
            snapshot.stalled = false;
            snapshot.error = None;
            snapshot.started_at = started_at;
            snapshot.ended_at = None;
        })
        .await;
        self.launch(project_id).await;
        Ok(true)
    }

    /// `ProjectCloneTracker.discard`: a deleted project's clone record goes away with it.
    pub async fn discard(self: &Arc<Self>, project_id: &str) {
        let (running, destination) = {
            let mut state = self.state.lock().await;
            match state.find(project_id) {
                None => return,
                Some(tracked) => (
                    tracked.running.take(),
                    tracked.input.destination_path.clone(),
                ),
            }
        };
        if let Some(handle) = running {
            handle.abort();
            let _ = handle.await;
        }
        let phase = self
            .state
            .lock()
            .await
            .find(project_id)
            .map(|tracked| tracked.snapshot.phase);
        if phase != Some("done") {
            let _ = discard_clone(Path::new(&destination));
        }
        if let Some(tracked) = self.state.lock().await.find(project_id)
            && let Some(retention) = tracked.retention.take()
        {
            retention.abort();
        }
        self.remove(project_id).await;
    }
}

/// The bytes of the Git LFS objects still downloading, which is the only sign of life a stalled
/// clone of an LFS repository gives. A missing directory means no LFS download.
fn lfs_partial_bytes(destination: &Path) -> u64 {
    let incomplete = destination.join(".git").join("lfs").join("incomplete");
    let Ok(entries) = std::fs::read_dir(incomplete) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.metadata().ok())
        .map(|info| info.len())
        .sum()
}

/// `prepareDestination`: the folder must be absent, or present and empty. Its parent is created.
pub fn prepare_destination(base: &Path, destination_path: &str) -> Result<String, String> {
    if destination_path.trim().is_empty() {
        return Err("Choose a destination path before cloning.".to_owned());
    }
    let normalized = resolve(base, destination_path);
    match std::fs::read_dir(&normalized) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Err("Destination path already exists and is not empty.".to_owned());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Skip existing parents, as the original does for a drive root.
            if let Some(parent) = normalized.parent()
                && !parent.exists()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("Destination path could not be prepared: {error}"))?;
            }
        }
        Err(_) if normalized.exists() => {
            return Err("Destination path already exists and is not a directory.".to_owned());
        }
        Err(error) => {
            return Err(format!("Destination path could not be prepared: {error}"));
        }
    }
    Ok(display(&normalized))
}

/// `discardClone`: only a `.git`-bearing partial clone may be deleted; other files arrived after
/// the empty-directory check. The folder itself is kept.
pub fn discard_clone(destination: &Path) -> Result<(), String> {
    let normalized = real_path(destination);
    let entries: Vec<String> = match std::fs::read_dir(&normalized) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return Err("The clone destination could not be inspected.".to_owned()),
    };
    if !entries.is_empty() && !entries.iter().any(|name| name == ".git") {
        return Err("Destination path contains files that are not from the clone.".to_owned());
    }
    // Retry while an interrupted Git closes its files.
    for attempt in 0..6u32 {
        let removed = std::fs::remove_dir_all(&normalized)
            .or_else(|error| match error.kind() {
                std::io::ErrorKind::NotFound => Ok(()),
                _ => Err(error),
            })
            .and_then(|()| std::fs::create_dir_all(&normalized));
        if removed.is_ok() {
            return Ok(());
        }
        if attempt < 5 {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    Err("The partial clone could not be removed.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_lines_carry_stage_percent_and_detail() {
        assert_eq!(
            parse_progress_line("Receiving objects:  42% (42/100), 1.20 MiB | 3.00 MiB/s"),
            Some(Progress {
                stage: "receiving",
                percent: Some(42),
                detail: Some("1.20 MiB | 3.00 MiB/s".to_owned()),
            })
        );
        assert_eq!(
            parse_progress_line("Resolving deltas: 100% (10/10), done."),
            Some(Progress {
                stage: "resolving",
                percent: Some(100),
                detail: None,
            })
        );
        assert_eq!(
            parse_progress_line("remote: Counting objects"),
            Some(Progress {
                stage: "counting",
                percent: None,
                detail: None,
            })
        );
        assert_eq!(parse_progress_line("fatal: repository not found"), None);
    }

    #[test]
    fn a_tail_that_is_not_a_detail_drops_the_percent() {
        assert_eq!(
            parse_progress_line("Updating files:  50% (1/2) oddly"),
            Some(Progress {
                stage: "checkout",
                percent: None,
                detail: None,
            })
        );
    }

    #[test]
    fn redaction_keeps_a_plain_url_byte_for_byte() {
        assert_eq!(
            redact_remote_url("https://example.com/owner/repo.git"),
            "https://example.com/owner/repo.git"
        );
        assert_eq!(
            redact_remote_url("https://user:token@example.com/owner/repo.git"),
            "https://example.com/owner/repo.git"
        );
        assert_eq!(
            redact_remote_url("https://example.com/owner/repo.git?token=abc"),
            "https://example.com/owner/repo.git"
        );
        assert_eq!(
            redact_remote_url("git@example.com:owner/repo.git"),
            "git@example.com:owner/repo.git"
        );
    }

    #[test]
    fn stderr_tails_lose_credentials_and_query_tokens() {
        assert_eq!(
            redact_url_credentials("fatal: could not read https://user:pw@example.com/r?t=1 now"),
            "fatal: could not read https://example.com/r now"
        );
        // Git writes the URL in quotes, and the closing quote survives a dropped query.
        assert_eq!(
            redact_url_credentials(
                "fatal: unable to access 'https://u:p@example.com/r.git/': denied"
            ),
            "fatal: unable to access 'https://example.com/r.git/': denied"
        );
        assert_eq!(
            redact_url_credentials("fatal: at 'https://example.com/r?token=abc': denied"),
            "fatal: at 'https://example.com/r': denied"
        );
        // A word that only looks like a scheme is left alone.
        assert_eq!(
            redact_url_credentials("see _weird://host/x and ://bare"),
            "see _weird://host/x and ://bare"
        );
    }

    #[test]
    fn lfs_sizes_switch_unit_at_a_gibibyte() {
        assert_eq!(
            lfs_progress_line(3 * 1024 * 1024, None).detail,
            Some("Downloading Git LFS objects: 3.0 MiB in progress".to_owned())
        );
        assert_eq!(
            lfs_progress_line(2 * 1024 * 1024 * 1024, Some(10)).detail,
            Some("Downloading Git LFS objects: 2.00 GiB in progress".to_owned())
        );
    }

    #[test]
    fn a_folder_with_files_that_are_not_a_clone_is_never_removed() {
        let root = tempfile::tempdir().expect("temp dir");
        let destination = root.path().join("checkout");
        std::fs::create_dir_all(&destination).expect("create");
        std::fs::write(destination.join("notes.txt"), "mine").expect("write");
        assert!(discard_clone(&destination).is_err());
        assert!(destination.join("notes.txt").exists());
    }
}
