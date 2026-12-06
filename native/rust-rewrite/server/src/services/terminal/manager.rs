//! Per-server terminal sessions, ported from the original `TerminalManager`.
//!
//! One mutex guards every session. Events are numbered and broadcast while it
//! is held, so a stream that subscribes and takes its snapshot under the same
//! lock sees each later event exactly once.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rustix::process::Signal;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    sync::{Notify, broadcast, mpsc},
    time::Instant,
};

use super::{
    history::{
        self, BoundedHistory, DEFAULT_HISTORY_BYTE_LIMIT, DEFAULT_HISTORY_LINE_LIMIT,
        DEFAULT_MAX_TERMINAL_BUFFER_BYTES, PersistCursor,
    },
    pty::{self, Pty},
    wire::{
        self, AttachInput, BRACKETED_PASTE_END, BRACKETED_PASTE_START, CloseInput,
        DEFAULT_TERMINAL_ID, Launch, ObserveInput, Phase, ResizeInput, SessionKey, WriteInput,
    },
};
use crate::services::Dispatch;

const DEFAULT_OPEN_COLS: u16 = 120;
const DEFAULT_OPEN_ROWS: u16 = 30;
const MAX_HISTORY_FILENAME_BYTES: usize = 143;
const PERSIST_DEBOUNCE: Duration = Duration::from_millis(250);
const PASTE_IDLE: Duration = Duration::from_secs(15);
const EXIT_OUTPUT_DRAIN: Duration = Duration::from_millis(250);
const READ_BUFFER_BYTES: usize = 16 * 1024;
const EVENT_CAPACITY: usize = 1024;
const METADATA_CAPACITY: usize = 256;
const STREAM_BUFFERED_BATCHES: usize = 8;
const MAX_BATCH_BYTES: usize = 64 * 1024;
const ENV_BLOCKLIST: [&str; 10] = [
    "PORT",
    "ELECTRON_RENDERER_PORT",
    "ELECTRON_RUN_AS_NODE",
    "TMUX",
    "TMUX_PANE",
    "STY",
    "WINDOW",
    "ZELLIJ",
    "ZELLIJ_SESSION_NAME",
    "ZELLIJ_PANE_ID",
];

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// What the original took from its host and options.
#[derive(Clone, Debug)]
pub struct TerminalOptions {
    /// The shell the resolver names; `$SHELL` (then `bash`) when unset.
    pub shell: Option<String>,
    /// The environment shells inherit, before the terminal's own variables.
    pub base_env: Vec<(String, String)>,
    pub history_line_limit: usize,
    pub history_byte_limit: usize,
    pub kill_grace: Duration,
    pub max_retained_inactive_sessions: usize,
    pub subprocess_poll_interval: Duration,
}

impl Default for TerminalOptions {
    fn default() -> Self {
        Self {
            shell: None,
            base_env: std::env::vars_os()
                .filter_map(|(key, value)| {
                    Some((key.into_string().ok()?, value.into_string().ok()?))
                })
                .collect(),
            history_line_limit: DEFAULT_HISTORY_LINE_LIMIT,
            history_byte_limit: DEFAULT_HISTORY_BYTE_LIMIT,
            kill_grace: Duration::from_secs(1),
            max_retained_inactive_sessions: 128,
            subprocess_poll_interval: Duration::from_secs(1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Starting,
    Running,
    Exited,
    Error,
}

impl Status {
    fn wire(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Exited => "exited",
            Self::Error => "error",
        }
    }
}

struct Paste {
    id: u64,
    owner: String,
    bracketed: bool,
    trailing: String,
    last_write: Instant,
    finished: Arc<Notify>,
}

struct Process {
    generation: u64,
    pid: u32,
    pty: Arc<Pty>,
    input: mpsc::UnboundedSender<Vec<u8>>,
    paste: Option<Paste>,
}

impl Process {
    fn release_paste(&mut self) {
        if let Some(paste) = self.paste.take() {
            paste.finished.notify_waiters();
        }
    }
}

struct Session {
    id: u64,
    key: SessionKey,
    cwd: String,
    worktree_path: Option<String>,
    status: Status,
    history: BoundedHistory,
    pending: String,
    exit_code: Option<i32>,
    exit_signal: Option<i32>,
    updated_at: String,
    sequence: u64,
    cols: u16,
    rows: u16,
    process: Option<Process>,
    shell: Option<String>,
    has_running_subprocess: bool,
    child_label: Option<String>,
    runtime_env: Option<BTreeMap<String, String>>,
    stop_on_settle: bool,
    startup_error: Option<String>,
    persist_cursor: Option<PersistCursor>,
    persist_scheduled: bool,
}

impl Session {
    fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(|process| process.pid)
    }

    fn running_process(&mut self) -> Option<&mut Process> {
        if self.status == Status::Running {
            self.process.as_mut()
        } else {
            None
        }
    }

    fn advance(&mut self) -> u64 {
        self.sequence += 1;
        self.updated_at = now_iso();
        self.sequence
    }

    fn label(&self) -> String {
        let running = self
            .child_label
            .as_deref()
            .map(str::trim)
            .filter(|label| self.has_running_subprocess && !label.is_empty());
        wire::truncate_label(&running.map_or_else(
            || wire::terminal_label(&self.key.terminal_id),
            str::to_owned,
        ))
    }

    fn snapshot(&self, supports_sequence_state: bool) -> Value {
        let (history, sequence_state) = history::snapshot_history(
            &self.history.value(),
            &self.pending,
            supports_sequence_state,
        );
        let mut snapshot = json!({
            "threadId": self.key.thread_id,
            "terminalId": self.key.terminal_id,
            "cwd": self.cwd,
            "worktreePath": self.worktree_path,
            "status": self.status.wire(),
            "pid": self.pid(),
            "supportsConditionalWrites": true,
            "history": history,
            "exitCode": self.exit_code,
            "exitSignal": self.exit_signal,
            "label": self.label(),
            "updatedAt": self.updated_at,
            "sequence": self.sequence,
            "cols": self.cols,
            "rows": self.rows,
        });
        if let Some(state) = sequence_state {
            snapshot["historySequenceState"] = json!(state);
        }
        if let Some(error) = &self.startup_error {
            snapshot["error"] = json!(error);
        }
        snapshot
    }

    fn summary(&self) -> Value {
        json!({
            "threadId": self.key.thread_id,
            "terminalId": self.key.terminal_id,
            "cwd": self.cwd,
            "worktreePath": self.worktree_path,
            "status": self.status.wire(),
            "pid": self.pid(),
            "exitCode": self.exit_code,
            "exitSignal": self.exit_signal,
            "hasRunningSubprocess": self.has_running_subprocess,
            "label": self.label(),
            "updatedAt": self.updated_at,
        })
    }
}

#[derive(Clone, Copy)]
struct Grid {
    cols: u16,
    rows: u16,
}

struct Viewer {
    streams: usize,
    grid: Option<Grid>,
    answers_queries: bool,
}

#[derive(Default)]
struct State {
    sessions: HashMap<SessionKey, Session>,
    closed: HashSet<SessionKey>,
    viewers: Viewers,
}

type Viewers = HashMap<SessionKey, HashMap<String, Viewer>>;

impl State {
    /// The smallest attached viewer bounds each axis.
    fn shared_grid(&self, key: &SessionKey) -> Option<Grid> {
        self.viewers
            .get(key)?
            .values()
            .filter_map(|viewer| viewer.grid)
            .reduce(|shared, grid| Grid {
                cols: shared.cols.min(grid.cols),
                rows: shared.rows.min(grid.rows),
            })
    }

    fn retain_viewer(&mut self, key: &SessionKey, viewer: &str, grid: Option<Grid>) {
        let viewers = self.viewers.entry(key.clone()).or_default();
        match viewers.get_mut(viewer) {
            Some(existing) => {
                existing.streams += 1;
                existing.grid = existing.grid.or(grid);
            }
            None => {
                viewers.insert(
                    viewer.to_owned(),
                    Viewer {
                        streams: 1,
                        grid,
                        answers_queries: false,
                    },
                );
            }
        }
    }

    /// Whether the viewer left, which can grow the shared grid.
    fn release_viewer(&mut self, key: &SessionKey, viewer: &str) -> bool {
        let Some(viewers) = self.viewers.get_mut(key) else {
            return false;
        };
        let Some(existing) = viewers.get_mut(viewer) else {
            return false;
        };
        existing.streams -= 1;
        if existing.streams > 0 {
            return false;
        }
        viewers.remove(viewer);
        if viewers.is_empty() {
            self.viewers.remove(key);
        }
        true
    }
}

/// The first attached viewer to answer a query keeps answering until it detaches.
fn accepts_query_reply(viewers: &mut Viewers, key: &SessionKey, viewer: Option<&str>) -> bool {
    let viewers = viewers.get_mut(key);
    let Some(viewer) = viewer else {
        return !viewers.is_some_and(|viewers| viewers.values().any(|other| other.answers_queries));
    };
    let Some(viewers) = viewers else {
        return false;
    };
    let Some(current) = viewers.get(viewer) else {
        return false;
    };
    if current.answers_queries {
        return true;
    }
    if viewers.values().any(|other| other.answers_queries) {
        return false;
    }
    if let Some(current) = viewers.get_mut(viewer) {
        current.answers_queries = true;
    }
    true
}

enum EventKind {
    Started(Value),
    Output(String),
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    Closed,
    Error(String),
    Cleared(String),
    Activity {
        has_running_subprocess: bool,
        label: String,
        grid: Option<Grid>,
    },
}

struct Event {
    key: SessionKey,
    sequence: u64,
    kind: EventKind,
}

impl Event {
    fn resets_floor(&self) -> bool {
        matches!(
            self.kind,
            EventKind::Started(_) | EventKind::Error(_) | EventKind::Closed
        )
    }

    fn changes_metadata(&self) -> bool {
        matches!(
            self.kind,
            EventKind::Started(_)
                | EventKind::Exited { .. }
                | EventKind::Error(_)
                | EventKind::Activity { .. }
        )
    }

    /// The `TerminalAttachStreamEvent` a stream delivers.
    fn attach_json(&self) -> Value {
        let mut event = json!({
            "threadId": self.key.thread_id,
            "terminalId": self.key.terminal_id,
            "sequence": self.sequence,
        });
        let fields = match &self.kind {
            EventKind::Started(snapshot) => {
                return json!({ "type": "snapshot", "snapshot": snapshot });
            }
            EventKind::Output(data) => json!({ "type": "output", "data": data }),
            EventKind::Exited { code, signal } => {
                json!({ "type": "exited", "exitCode": code, "exitSignal": signal })
            }
            EventKind::Closed => json!({ "type": "closed" }),
            EventKind::Error(message) => json!({ "type": "error", "message": message }),
            EventKind::Cleared(pending) if pending.is_empty() => json!({ "type": "cleared" }),
            EventKind::Cleared(pending) => {
                json!({ "type": "cleared", "pendingControlSequence": pending })
            }
            EventKind::Activity {
                has_running_subprocess,
                label,
                grid,
            } => {
                let mut activity = json!({
                    "type": "activity",
                    "hasRunningSubprocess": has_running_subprocess,
                    "label": label,
                });
                if let Some(grid) = grid {
                    activity["cols"] = json!(grid.cols);
                    activity["rows"] = json!(grid.rows);
                }
                activity
            }
        };
        if let (Some(event), Value::Object(fields)) = (event.as_object_mut(), fields) {
            event.extend(fields);
        }
        event
    }

    fn approximate_bytes(&self) -> usize {
        128 + match &self.kind {
            EventKind::Output(data) | EventKind::Error(data) | EventKind::Cleared(data) => {
                data.len()
            }
            EventKind::Started(snapshot) => snapshot["history"].as_str().map_or(0, str::len),
            _ => 0,
        }
    }
}

#[derive(Clone)]
struct MetadataChange {
    key: SessionKey,
    removed: bool,
}

/// How an attach stream trims snapshot history for a bounded client.
#[derive(Clone, Copy)]
struct Retention {
    max_history_bytes: Option<usize>,
    supports_sequence_state: bool,
}

impl Retention {
    fn apply(self, event: &mut Value) {
        let Some(max) = self.max_history_bytes else {
            return;
        };
        let Some(snapshot) = event.get_mut("snapshot") else {
            return;
        };
        let history = snapshot["history"].as_str().unwrap_or_default();
        let (history, state) = history::retain_snapshot_history(history, max);
        snapshot["history"] = json!(history);
        if let (true, Some(state)) = (self.supports_sequence_state, state) {
            snapshot["historySequenceState"] = json!(state);
        }
    }
}

pub struct Inner {
    options: TerminalOptions,
    logs_dir: PathBuf,
    manager_id: String,
    state: Mutex<State>,
    events: broadcast::Sender<Arc<Event>>,
    metadata: broadcast::Sender<MetadataChange>,
    escalations: Mutex<HashMap<u64, Vec<i32>>>,
}

/// The terminal service for one server state directory. Dropping the last
/// handle ends every process it started.
#[derive(Clone)]
pub struct TerminalManager(Arc<Inner>);

impl TerminalManager {
    pub fn new(state_dir: &Path, options: TerminalOptions) -> Self {
        Self(Arc::new(Inner {
            options,
            logs_dir: state_dir.join("logs").join("terminals"),
            manager_id: uuid::Uuid::new_v4().to_string(),
            state: Mutex::new(State::default()),
            events: broadcast::channel(EVENT_CAPACITY).0,
            metadata: broadcast::channel(METADATA_CAPACITY).0,
            escalations: Mutex::new(HashMap::new()),
        }))
    }

    pub(super) fn inner(&self) -> &Arc<Inner> {
        &self.0
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        for session in state.sessions.values_mut() {
            if let Some(mut process) = session.process.take() {
                process.release_paste();
                let groups = pty::session_groups(process.pid, Some(&process.pty));
                pty::signal_groups(&groups, Signal::HUP);
                pty::signal_groups(&groups, Signal::KILL);
            }
        }
        let escalations = self
            .escalations
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        for groups in escalations.values() {
            pty::signal_groups(groups, Signal::KILL);
        }
    }
}

type Outcome = Result<Value, Value>;

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, event: Event) {
        if event.changes_metadata() {
            let _ = self.metadata.send(MetadataChange {
                key: event.key.clone(),
                removed: false,
            });
        }
        let _ = self.events.send(Arc::new(event));
    }

    fn publish_removed(&self, key: &SessionKey) {
        let _ = self.metadata.send(MetadataChange {
            key: key.clone(),
            removed: true,
        });
    }

    // History files.

    fn history_path(&self, key: &SessionKey) -> PathBuf {
        let terminal_part = |encode: &dyn Fn(&str) -> String| {
            (key.terminal_id != DEFAULT_TERMINAL_ID).then(|| encode(&key.terminal_id))
        };
        let name = |thread: String, terminal: Option<String>| match terminal {
            Some(terminal) => format!("{thread}_{terminal}.log"),
            None => format!("{thread}.log"),
        };
        let base64 = |value: &str| URL_SAFE_NO_PAD.encode(value);
        let encoded = name(encoded_thread_part(&key.thread_id), terminal_part(&base64));
        if encoded.len() <= MAX_HISTORY_FILENAME_BYTES {
            return self.logs_dir.join(encoded);
        }
        self.logs_dir.join(name(
            hashed_thread_part(&key.thread_id),
            terminal_part(&hash_id),
        ))
    }

    fn read_history(&self, key: &SessionKey) -> Result<String, Value> {
        let path = self.history_path(key);
        let (raw, truncated) = match read_history_tail(&path, self.options.history_byte_limit) {
            Ok(Some(read)) => read,
            Ok(None) => return Ok(String::new()),
            Err(error) => return Err(wire::history_error("read", key, &error)),
        };
        let capped = BoundedHistory::new(
            self.options.history_line_limit,
            &raw,
            self.options.history_byte_limit,
        )
        .value();
        if truncated || capped != raw {
            // A failed compaction only costs disk space; the original logs it and goes on.
            let _ = replace_file(&self.logs_dir, &path, &capped);
        }
        Ok(capped)
    }

    fn persist_now(&self, session: &mut Session) {
        let update = session.history.persistence_update(session.persist_cursor);
        let path = self.history_path(&session.key);
        let written = std::fs::create_dir_all(&self.logs_dir).and_then(|()| {
            if update.append {
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&path)?
                    .write_all(update.data.as_bytes())
            } else {
                std::fs::write(&path, update.data.as_bytes())
            }
        });
        session.persist_cursor = written.ok().map(|()| update.cursor);
    }

    fn schedule_persist(self: &Arc<Self>, session: &mut Session) {
        if session.persist_scheduled {
            return;
        }
        session.persist_scheduled = true;
        let weak = Arc::downgrade(self);
        let (key, id) = (session.key.clone(), session.id);
        tokio::spawn(async move {
            tokio::time::sleep(PERSIST_DEBOUNCE).await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let mut state = inner.lock();
            if let Some(session) = state
                .sessions
                .get_mut(&key)
                .filter(|session| session.id == id)
            {
                session.persist_scheduled = false;
                inner.persist_now(session);
            }
        });
    }

    fn delete_history(&self, key: &SessionKey) {
        let _ = std::fs::remove_file(self.history_path(key));
    }

    fn delete_all_history(&self, thread_id: &str) {
        let parts = [
            encoded_thread_part(thread_id),
            hashed_thread_part(thread_id),
        ];
        let Ok(entries) = std::fs::read_dir(&self.logs_dir) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let owned = parts
                .iter()
                .any(|part| name == format!("{part}.log") || name.starts_with(&format!("{part}_")));
            if owned {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    // Processes.

    /// Ends the shell's session: SIGHUP and SIGTERM now, SIGKILL after the grace period.
    fn stop_process(self: &Arc<Self>, session: &mut Session) {
        let Some(mut process) = session.process.take() else {
            return;
        };
        process.release_paste();
        session.has_running_subprocess = false;
        session.child_label = None;
        session.status = Status::Exited;
        session.pending.clear();
        session.updated_at = now_iso();
        let groups = pty::session_groups(process.pid, Some(&process.pty));
        self.escalate(groups);
    }

    fn escalate(self: &Arc<Self>, groups: Vec<i32>) {
        if groups.is_empty() {
            return;
        }
        pty::signal_groups(&groups, Signal::HUP);
        pty::signal_groups(&groups, Signal::TERM);
        let id = next_id();
        self.escalations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, groups.clone());
        let weak = Arc::downgrade(self);
        let grace = self.options.kill_grace;
        tokio::spawn(async move {
            let deadline = Instant::now() + grace;
            while pty::any_group_alive(&groups) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            if pty::any_group_alive(&groups) {
                pty::signal_groups(&groups, Signal::KILL);
            }
            if let Some(inner) = weak.upgrade() {
                inner
                    .escalations
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
            }
        });
    }

    fn evict(&self, state: &mut State) {
        let mut inactive: Vec<(String, SessionKey)> = state
            .sessions
            .values()
            .filter(|session| matches!(session.status, Status::Exited | Status::Error))
            .map(|session| (session.updated_at.clone(), session.key.clone()))
            .collect();
        let max = self.options.max_retained_inactive_sessions;
        if inactive.len() <= max {
            return;
        }
        inactive.sort();
        for (_, key) in inactive.into_iter().take(inactive_excess(state, max)) {
            state.sessions.remove(&key);
            state.closed.insert(key.clone());
            self.publish_removed(&key);
        }
    }

    fn start_session(self: &Arc<Self>, state: &mut State, key: &SessionKey) {
        let Some(session) = state.sessions.get_mut(key) else {
            return;
        };
        self.stop_process(session);
        session.status = Status::Starting;
        session.startup_error = None;
        session.shell = None;
        session.exit_code = None;
        session.exit_signal = None;
        session.has_running_subprocess = false;
        session.child_label = None;
        session.updated_at = now_iso();

        let env = spawn_env(
            &self.options.base_env,
            session.runtime_env.as_ref(),
            &session.key.thread_id,
        );
        let candidates = shell_candidates(&self.options, session.runtime_env.as_ref());
        match try_spawn(&candidates, &env, &session.cwd, session.cols, session.rows) {
            Ok((spawned, shell)) => {
                let generation = next_id();
                let (input, writes) = mpsc::unbounded_channel();
                tokio::spawn(write_input(Arc::clone(&spawned.pty), writes));
                tokio::spawn(pump(
                    Arc::downgrade(self),
                    key.clone(),
                    generation,
                    Arc::clone(&spawned.pty),
                    spawned.child,
                    self.options.subprocess_poll_interval,
                ));
                session.process = Some(Process {
                    generation,
                    pid: spawned.pid,
                    pty: spawned.pty,
                    input,
                    paste: None,
                });
                session.shell = Some(shell);
                session.status = Status::Running;
                let sequence = session.advance();
                let snapshot = session.snapshot(false);
                self.publish(Event {
                    key: key.clone(),
                    sequence,
                    kind: EventKind::Started(snapshot),
                });
            }
            Err(message) => {
                session.status = Status::Error;
                session.startup_error = Some(message.clone());
                let sequence = session.advance();
                self.evict(state);
                self.publish(Event {
                    key: key.clone(),
                    sequence,
                    kind: EventKind::Error(message),
                });
            }
        }
    }

    fn resize_session(&self, session: &mut Session, grid: Grid) -> Result<(), Value> {
        let Some(process) = session.process.as_ref() else {
            return Ok(());
        };
        process.pty.resize(grid.cols, grid.rows).map_err(|error| {
            wire::resize_error(
                &session.key,
                process.pid,
                grid.cols,
                grid.rows,
                &error.to_string(),
            )
        })?;
        session.cols = grid.cols;
        session.rows = grid.rows;
        let sequence = session.advance();
        self.publish(Event {
            key: session.key.clone(),
            sequence,
            kind: EventKind::Activity {
                has_running_subprocess: session.has_running_subprocess,
                label: session.label(),
                grid: Some(grid),
            },
        });
        Ok(())
    }

    fn apply_shared_grid(&self, state: &mut State, key: &SessionKey) -> Result<(), Value> {
        let Some(shared) = state.shared_grid(key) else {
            return Ok(());
        };
        let Some(session) = state.sessions.get_mut(key) else {
            return Ok(());
        };
        if session.status != Status::Running
            || session.process.is_none()
            || (session.cols == shared.cols && session.rows == shared.rows)
        {
            return Ok(());
        }
        self.resize_session(session, shared)
    }

    // Called by the pump.

    fn on_output(self: &Arc<Self>, key: &SessionKey, generation: u64, data: String) {
        let mut state = self.lock();
        let Some(session) = state.sessions.get_mut(key) else {
            return;
        };
        if !session
            .running_process()
            .is_some_and(|process| process.generation == generation)
        {
            return;
        }
        let (visible, pending) = history::sanitize_chunk(&session.pending, &data);
        session.pending = pending;
        if !visible.is_empty() {
            session.history.append(&visible);
            self.schedule_persist(session);
        }
        let sequence = session.advance();
        self.publish(Event {
            key: key.clone(),
            sequence,
            kind: EventKind::Output(data),
        });
    }

    fn on_exit(
        &self,
        key: &SessionKey,
        generation: u64,
        status: io::Result<std::process::ExitStatus>,
    ) {
        let mut state = self.lock();
        let Some(session) = state.sessions.get_mut(key) else {
            return;
        };
        let Some(mut process) = session.process.take_if(|process| {
            process.generation == generation && session.status == Status::Running
        }) else {
            return;
        };
        process.release_paste();
        // node-pty reports 0 for the half of the exit that did not happen.
        let (code, signal) = match status {
            Ok(status) => exit_parts(status),
            Err(_) => (None, None),
        };
        session.has_running_subprocess = false;
        session.child_label = None;
        session.status = Status::Exited;
        session.pending.clear();
        session.exit_code = code;
        session.exit_signal = signal;
        let sequence = session.advance();
        self.publish(Event {
            key: key.clone(),
            sequence,
            kind: EventKind::Exited { code, signal },
        });
        self.evict(&mut state);
    }

    fn poll_activity(&self, key: &SessionKey, generation: u64, foreground: Option<i32>) {
        let mut state = self.lock();
        let Some(session) = state.sessions.get_mut(key) else {
            return;
        };
        let Some(process) = session
            .running_process()
            .filter(|process| process.generation == generation)
        else {
            return;
        };
        let shell = i32::try_from(process.pid).unwrap_or_default();
        let child = foreground.filter(|group| *group > 0 && *group != shell);
        let label = child.and_then(pty::command_name);
        if session.has_running_subprocess == child.is_some() && session.child_label == label {
            return;
        }
        session.has_running_subprocess = child.is_some();
        session.child_label = label;
        let sequence = session.advance();
        self.publish(Event {
            key: key.clone(),
            sequence,
            kind: EventKind::Activity {
                has_running_subprocess: session.has_running_subprocess,
                label: session.label(),
                grid: None,
            },
        });
    }

    // RPC methods.

    fn open_locked(
        self: &Arc<Self>,
        state: &mut State,
        key: &SessionKey,
        cwd: &str,
        launch: &Launch,
        supports_sequence_state: bool,
    ) -> Outcome {
        if let Some(id) = &launch.provider_instance_id {
            return Err(wire::provider_instance_not_found(id));
        }
        assert_valid_cwd(cwd)?;
        let shared = state.shared_grid(key);
        let cols = shared.map(|grid| grid.cols).or(launch.cols);
        let rows = shared.map(|grid| grid.rows).or(launch.rows);
        let runtime_env = launch.env.clone().filter(|env| !env.is_empty());

        if !state.sessions.contains_key(key) {
            let inherited = self.read_history(key)?;
            let options = &self.options;
            let neutralized = history::neutralize_inherited_history(
                &inherited,
                options.history_line_limit,
                options
                    .history_byte_limit
                    .min(DEFAULT_MAX_TERMINAL_BUFFER_BYTES),
            );
            let session = Session {
                id: next_id(),
                key: key.clone(),
                cwd: cwd.to_owned(),
                worktree_path: launch.worktree_path.clone().flatten(),
                status: Status::Starting,
                history: BoundedHistory::new(
                    options.history_line_limit,
                    &neutralized,
                    options.history_byte_limit,
                ),
                pending: String::new(),
                exit_code: None,
                exit_signal: None,
                updated_at: now_iso(),
                sequence: 0,
                cols: cols.unwrap_or(DEFAULT_OPEN_COLS),
                rows: rows.unwrap_or(DEFAULT_OPEN_ROWS),
                process: None,
                shell: None,
                has_running_subprocess: false,
                child_label: None,
                runtime_env,
                stop_on_settle: launch.stop_on_settle.unwrap_or(false),
                startup_error: None,
                persist_cursor: None,
                persist_scheduled: false,
            };
            state.sessions.insert(key.clone(), session);
            state.closed.remove(key);
            self.start_session(state, key);
            return Ok(state.sessions.get(key).map_or(Value::Null, |session| {
                session.snapshot(supports_sequence_state)
            }));
        }

        let Some(session) = state.sessions.get_mut(key) else {
            return Err(wire::session_lookup(key));
        };
        if let Some(stop_on_settle) = launch.stop_on_settle {
            session.stop_on_settle = stop_on_settle;
        }
        let target = Grid {
            cols: cols.unwrap_or(session.cols),
            rows: rows.unwrap_or(session.rows),
        };
        let worktree_path = match &launch.worktree_path {
            Some(path) => path.clone(),
            None => session.worktree_path.clone(),
        };
        let launch_changed = session.cwd != cwd
            || session.runtime_env != runtime_env
            || session.worktree_path != worktree_path;
        if launch_changed || matches!(session.status, Status::Exited | Status::Error) {
            if launch_changed {
                self.stop_process(session);
                session.cwd = cwd.to_owned();
            }
            session.worktree_path = worktree_path;
            session.runtime_env = runtime_env;
            session.history.clear();
            session.pending.clear();
            self.persist_now(session);
        }
        if session.process.is_none() {
            session.cols = target.cols;
            session.rows = target.rows;
            session.cwd = cwd.to_owned();
            self.start_session(state, key);
        } else if session.cols != target.cols || session.rows != target.rows {
            self.resize_session(session, target)?;
        }
        Ok(state.sessions.get(key).map_or(Value::Null, |session| {
            session.snapshot(supports_sequence_state)
        }))
    }

    pub(super) fn open(self: &Arc<Self>, input: wire::OpenInput) -> Outcome {
        let mut state = self.lock();
        self.open_locked(&mut state, &input.key, &input.cwd, &input.launch, false)
    }

    fn open_or_attach(
        self: &Arc<Self>,
        state: &mut State,
        input: &AttachInput,
    ) -> Result<Option<Value>, Value> {
        let key = &input.key;
        let shared = state.shared_grid(key);
        let cols = shared.map(|grid| grid.cols).or(input.launch.cols);
        let rows = shared.map(|grid| grid.rows).or(input.launch.rows);
        let Some(session) = state.sessions.get_mut(key) else {
            if input.resume && state.closed.contains(key) {
                return Ok(None);
            }
            let cwd = input
                .cwd
                .as_deref()
                .ok_or_else(|| wire::session_lookup(key))?;
            return self
                .open_locked(
                    state,
                    key,
                    cwd,
                    &input.launch,
                    input.supports_sequence_state,
                )
                .map(Some);
        };
        if let (false, None, true, Some(cwd)) = (
            input.resume,
            session.process.as_ref(),
            input.restart_if_not_running,
            input.cwd.as_deref(),
        ) {
            return self
                .open_locked(
                    state,
                    key,
                    cwd,
                    &input.launch,
                    input.supports_sequence_state,
                )
                .map(Some);
        }
        let target = Grid {
            cols: cols.unwrap_or(session.cols),
            rows: rows.unwrap_or(session.rows),
        };
        if session.status == Status::Running
            && session.process.is_some()
            && (session.cols != target.cols || session.rows != target.rows)
        {
            self.resize_session(session, target)?;
        }
        if let (false, Some(stop_on_settle)) = (input.resume, input.launch.stop_on_settle) {
            session.stop_on_settle = stop_on_settle;
        }
        Ok(Some(session.snapshot(input.supports_sequence_state)))
    }

    pub(super) fn attach(self: &Arc<Self>, input: AttachInput, viewer: &str) -> Dispatch {
        let mut state = self.lock();
        let grid = input
            .launch
            .cols
            .zip(input.launch.rows)
            .map(|(cols, rows)| Grid { cols, rows });
        state.retain_viewer(&input.key, viewer, grid);
        let snapshot = match self.open_or_attach(&mut state, &input) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                if state.release_viewer(&input.key, viewer) {
                    let _ = self.apply_shared_grid(&mut state, &input.key);
                }
                return Dispatch::Failure(error);
            }
        };
        // Events are published under the lock, so this receiver starts right after the snapshot.
        let events = self.events.subscribe();
        drop(state);
        let retention = Retention {
            max_history_bytes: input.max_history_bytes,
            supports_sequence_state: input.supports_sequence_state,
        };
        self.stream(
            input.key,
            events,
            snapshot,
            Some(retention),
            Some(viewer.to_owned()),
        )
    }

    pub(super) fn observe(self: &Arc<Self>, input: ObserveInput) -> Dispatch {
        let state = self.lock();
        let Some(session) = state.sessions.get(&input.key) else {
            return Dispatch::Failure(wire::session_lookup(&input.key));
        };
        let events = self.events.subscribe();
        let snapshot = session.snapshot(input.supports_sequence_state);
        drop(state);
        let retention = Retention {
            max_history_bytes: None,
            supports_sequence_state: input.supports_sequence_state,
        };
        self.stream(input.key, events, Some(snapshot), Some(retention), None)
    }

    /// The snapshot (or `closed`) a stream starts or resyncs from, with its event floor.
    fn initial_event(
        key: &SessionKey,
        snapshot: Option<Value>,
        retention: Option<Retention>,
    ) -> (Value, Option<u64>) {
        match snapshot {
            Some(snapshot) => {
                let floor = snapshot["sequence"].as_u64();
                let mut event = json!({ "type": "snapshot", "snapshot": snapshot });
                if let Some(retention) = retention {
                    retention.apply(&mut event);
                }
                (event, floor)
            }
            None => (
                json!({ "type": "closed", "threadId": key.thread_id, "terminalId": key.terminal_id }),
                None,
            ),
        }
    }

    fn resync(
        &self,
        key: &SessionKey,
        retention: Option<Retention>,
    ) -> (broadcast::Receiver<Arc<Event>>, Value, Option<u64>) {
        let state = self.lock();
        let events = self.events.subscribe();
        let supports = retention.is_some_and(|retention| retention.supports_sequence_state);
        let snapshot = state
            .sessions
            .get(key)
            .map(|session| session.snapshot(supports));
        let (event, floor) = Self::initial_event(key, snapshot, retention);
        (events, event, floor)
    }

    fn stream(
        self: &Arc<Self>,
        key: SessionKey,
        events: broadcast::Receiver<Arc<Event>>,
        snapshot: Option<Value>,
        retention: Option<Retention>,
        viewer: Option<String>,
    ) -> Dispatch {
        let (first, floor) = Self::initial_event(&key, snapshot, retention);
        let (sender, updates) = mpsc::channel(STREAM_BUFFERED_BATCHES);
        tokio::spawn(forward_events(
            Arc::downgrade(self),
            key,
            events,
            sender,
            floor,
            retention,
            viewer,
        ));
        Dispatch::Stream {
            initial: vec![first],
            updates,
        }
    }

    fn release_viewer(&self, key: &SessionKey, viewer: &str) {
        let mut state = self.lock();
        if state.release_viewer(key, viewer) {
            let _ = self.apply_shared_grid(&mut state, key);
        }
    }

    pub(super) async fn write(
        self: &Arc<Self>,
        input: WriteInput,
        viewer: Option<&str>,
    ) -> Outcome {
        let key = &input.key;
        let phase = input.bracketed_paste.or(input.plain_write);
        let bracketed = input.bracketed_paste.is_some();
        let mut waited_for: Option<u64> = None;
        loop {
            let finished = {
                let mut state = self.lock();
                let State {
                    sessions, viewers, ..
                } = &mut *state;
                let Some(session) = sessions.get_mut(key) else {
                    return Err(match input.expected_pid {
                        Some(_) => wire::process_changed(),
                        None => wire::session_lookup(key),
                    });
                };
                if input.expected_pid.is_some()
                    && (input.expected_pid != session.pid() || session.status != Status::Running)
                {
                    return Err(wire::process_changed());
                }
                let status = session.status;
                let Some(process) = session.running_process() else {
                    if status == Status::Exited {
                        return Ok(Value::Null);
                    }
                    return Err(wire::not_running(key));
                };
                if waited_for.is_some_and(|generation| generation != process.generation) {
                    return Err(wire::not_running(key));
                }
                if input.reply && !accepts_query_reply(viewers, key, viewer) {
                    return Ok(Value::Null);
                }
                match self.write_to(process, key, &input, phase, bracketed, viewer)? {
                    WriteStep::Done => return Ok(Value::Null),
                    WriteStep::Wait(finished) => {
                        waited_for = Some(process.generation);
                        finished
                    }
                }
            };
            let notified = finished.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.paste_still_active(key, &finished) {
                notified.await;
            }
        }
    }

    fn paste_still_active(&self, key: &SessionKey, finished: &Arc<Notify>) -> bool {
        let state = self.lock();
        state
            .sessions
            .get(key)
            .and_then(|session| session.process.as_ref())
            .and_then(|process| process.paste.as_ref())
            .is_some_and(|paste| Arc::ptr_eq(&paste.finished, finished))
    }

    fn write_to(
        self: &Arc<Self>,
        process: &mut Process,
        key: &SessionKey,
        input: &WriteInput,
        phase: Option<Phase>,
        bracketed: bool,
        viewer: Option<&str>,
    ) -> Result<WriteStep, Value> {
        let pid = process.pid;
        let fail = |cause: &str| wire::write_error(key, pid, cause);
        let send = |process: &Process, bytes: Vec<u8>| {
            process
                .input
                .send(bytes)
                .map_err(|_| fail("The terminal stopped reading input"))
        };
        if phase.is_some()
            && (viewer.is_none()
                || input.binary
                || input.reply
                || (bracketed && input.plain_write.is_some()))
        {
            return Err(fail("Invalid split terminal write"));
        }
        if let Some(phase @ (Phase::Continue | Phase::End | Phase::Abort)) = phase {
            let owned = process.paste.as_ref().is_some_and(|paste| {
                Some(paste.owner.as_str()) == viewer && paste.bracketed == bracketed
            });
            if !owned {
                if phase == Phase::Abort {
                    return Ok(WriteStep::Done);
                }
                return Err(fail("Split terminal write is no longer active"));
            }
            let Some(paste) = process.paste.as_mut() else {
                return Ok(WriteStep::Done);
            };
            let joined = format!("{}{}", paste.trailing, input.data);
            if bracketed && phase == Phase::End && !joined.ends_with(BRACKETED_PASTE_END) {
                return Err(fail("Missing end of bracketed paste"));
            }
            paste.last_write = Instant::now();
            if phase == Phase::Continue {
                paste.trailing = paste_tail(&joined);
                send(process, input.data.as_bytes().to_vec())?;
                return Ok(WriteStep::Done);
            }
            if phase != Phase::Abort || bracketed {
                let data = if phase == Phase::Abort {
                    BRACKETED_PASTE_END
                } else {
                    &input.data
                };
                send(process, data.as_bytes().to_vec())?;
            }
            process.release_paste();
            return Ok(WriteStep::Done);
        }
        if let Some(paste) = &process.paste {
            if phase == Some(Phase::Start) && Some(paste.owner.as_str()) == viewer {
                return Err(fail("Split terminal write already active"));
            }
            return Ok(WriteStep::Wait(Arc::clone(&paste.finished)));
        }
        let Some(owner) = viewer.filter(|_| phase == Some(Phase::Start)) else {
            let bytes = if input.binary {
                // `data` holds one byte per UTF-16 code unit.
                input.data.encode_utf16().map(|unit| unit as u8).collect()
            } else {
                input.data.as_bytes().to_vec()
            };
            send(process, bytes)?;
            return Ok(WriteStep::Done);
        };
        if bracketed && !input.data.starts_with(BRACKETED_PASTE_START) {
            return Err(fail("Missing start of bracketed paste"));
        }
        send(process, input.data.as_bytes().to_vec())?;
        let paste_id = next_id();
        process.paste = Some(Paste {
            id: paste_id,
            owner: owner.to_owned(),
            bracketed,
            trailing: paste_tail(&input.data),
            last_write: Instant::now(),
            finished: Arc::new(Notify::new()),
        });
        tokio::spawn(close_idle_paste(
            Arc::downgrade(self),
            key.clone(),
            process.generation,
            paste_id,
        ));
        Ok(WriteStep::Done)
    }

    pub(super) fn resize(&self, input: ResizeInput, viewer: Option<&str>) -> Outcome {
        let mut state = self.lock();
        let grid = Grid {
            cols: input.cols,
            rows: input.rows,
        };
        let attached = viewer
            .and_then(|viewer| state.viewers.get_mut(&input.key)?.get_mut(viewer))
            .map(|viewer| viewer.grid = Some(grid))
            .is_some();
        if attached {
            return self
                .apply_shared_grid(&mut state, &input.key)
                .map(|()| Value::Null);
        }
        // A caller that is not attached cannot override the viewers that are.
        if state.shared_grid(&input.key).is_some() {
            return Ok(Value::Null);
        }
        let Some(session) = state.sessions.get_mut(&input.key) else {
            return Ok(Value::Null);
        };
        if session.status != Status::Running
            || session.process.is_none()
            || (session.cols == grid.cols && session.rows == grid.rows)
        {
            return Ok(Value::Null);
        }
        self.resize_session(session, grid).map(|()| Value::Null)
    }

    pub(super) fn clear(&self, key: SessionKey) -> Outcome {
        let mut state = self.lock();
        let Some(session) = state.sessions.get_mut(&key) else {
            return Err(wire::session_lookup(&key));
        };
        // Controls embedded in an unfinished CSI have already run before the clear.
        if session.pending.starts_with("\u{1b}[") {
            session.pending.retain(|ch| (ch as u32) > 0x0f);
        }
        session.history.clear();
        let sequence = session.advance();
        let pending = history::unfinished_sequence_replay(&session.pending);
        self.persist_now(session);
        self.publish(Event {
            key,
            sequence,
            kind: EventKind::Cleared(pending),
        });
        Ok(Value::Null)
    }

    pub(super) fn close(self: &Arc<Self>, input: CloseInput) -> Outcome {
        let mut state = self.lock();
        if let Some(terminal_id) = input.terminal_id {
            let key = SessionKey {
                thread_id: input.thread_id,
                terminal_id,
            };
            self.close_session(&mut state, &key, input.delete_history);
            return Ok(Value::Null);
        }
        let mut keys: Vec<SessionKey> = state
            .sessions
            .keys()
            .filter(|key| key.thread_id == input.thread_id)
            .cloned()
            .collect();
        keys.sort();
        for key in keys {
            self.close_session(&mut state, &key, false);
        }
        if input.delete_history {
            self.delete_all_history(&input.thread_id);
        }
        Ok(Value::Null)
    }

    fn close_session(self: &Arc<Self>, state: &mut State, key: &SessionKey, delete_history: bool) {
        if let Some(session) = state.sessions.get_mut(key) {
            self.stop_process(session);
            self.persist_now(session);
        }
        state.closed.insert(key.clone());
        if let Some(session) = state.sessions.remove(key) {
            self.publish_removed(key);
            self.publish(Event {
                key: key.clone(),
                sequence: session.sequence + 1,
                kind: EventKind::Closed,
            });
        }
        if delete_history {
            self.delete_history(key);
        }
    }

    fn metadata_snapshot(&self, state: &State) -> Value {
        let mut sessions: Vec<&Session> = state.sessions.values().collect();
        sessions.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| left.key.cmp(&right.key))
        });
        json!({
            "type": "snapshot",
            "terminals": sessions.into_iter().map(Session::summary).collect::<Vec<_>>(),
            "managerId": self.manager_id,
        })
    }

    pub(super) fn subscribe_metadata(self: &Arc<Self>) -> Dispatch {
        let state = self.lock();
        let changes = self.metadata.subscribe();
        let first = self.metadata_snapshot(&state);
        drop(state);
        let (sender, updates) = mpsc::channel(STREAM_BUFFERED_BATCHES);
        tokio::spawn(forward_metadata(Arc::downgrade(self), changes, sender));
        Dispatch::Stream {
            initial: vec![first],
            updates,
        }
    }

    fn metadata_change(&self, change: &MetadataChange) -> Option<Value> {
        let state = self.lock();
        match (state.sessions.get(&change.key), change.removed) {
            (None, true) => Some(json!({
                "type": "remove",
                "threadId": change.key.thread_id,
                "terminalId": change.key.terminal_id,
            })),
            (Some(session), false) => {
                Some(json!({ "type": "upsert", "terminal": session.summary() }))
            }
            _ => None,
        }
    }
}

enum WriteStep {
    Done,
    Wait(Arc<Notify>),
}

fn inactive_excess(state: &State, max: usize) -> usize {
    state
        .sessions
        .values()
        .filter(|session| matches!(session.status, Status::Exited | Status::Error))
        .count()
        .saturating_sub(max)
}

/// Enough of the paste's end to spot an end marker split across writes.
fn paste_tail(text: &str) -> String {
    let overlap = BRACKETED_PASTE_END.len() - 1;
    let start = text
        .char_indices()
        .rev()
        .nth(overlap - 1)
        .map_or(0, |(index, _)| index);
    text[start..].to_owned()
}

async fn close_idle_paste(weak: Weak<Inner>, key: SessionKey, generation: u64, paste_id: u64) {
    loop {
        let remaining = {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let mut state = inner.lock();
            let Some(process) = state
                .sessions
                .get_mut(&key)
                .and_then(|session| session.process.as_mut())
                .filter(|process| process.generation == generation)
            else {
                return;
            };
            let Some(paste) = process.paste.as_ref().filter(|paste| paste.id == paste_id) else {
                return;
            };
            let idle_until = paste.last_write + PASTE_IDLE;
            if Instant::now() >= idle_until {
                // A disconnected sender cannot close its bracket, so the server does.
                if paste.bracketed {
                    let _ = process.input.send(BRACKETED_PASTE_END.as_bytes().to_vec());
                }
                process.release_paste();
                return;
            }
            idle_until
        };
        tokio::time::sleep_until(remaining).await;
    }
}

async fn write_input(pty: Arc<Pty>, mut writes: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(bytes) = writes.recv().await {
        if pty.write_all(&bytes).await.is_err() {
            return;
        }
    }
}

/// Reads output until every holder of the terminal closes it, then reports the exit.
async fn pump(
    weak: Weak<Inner>,
    key: SessionKey,
    generation: u64,
    pty: Arc<Pty>,
    mut child: tokio::process::Child,
    poll_interval: Duration,
) {
    let mut decoder = pty::Utf8Stream::default();
    let mut buffer = vec![0; READ_BUFFER_BYTES];
    let mut status = None;
    let mut drain_deadline = None;
    let mut poll = tokio::time::interval_at(Instant::now() + poll_interval, poll_interval);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            read = pty.read(&mut buffer) => {
                let Ok(count @ 1..) = read else { break };
                let text = decoder.push(&buffer[..count]);
                if text.is_empty() {
                    continue;
                }
                let Some(inner) = weak.upgrade() else { return };
                inner.on_output(&key, generation, text);
            }
            exited = child.wait(), if status.is_none() => {
                status = Some(exited);
                // A job that outlives the shell can keep the terminal open; stop reading soon.
                drain_deadline = Some(Instant::now() + EXIT_OUTPUT_DRAIN);
            }
            () = sleep_until_optional(drain_deadline) => break,
            _ = poll.tick(), if status.is_none() => {
                let foreground = pty.foreground_group();
                let Some(inner) = weak.upgrade() else { return };
                inner.poll_activity(&key, generation, foreground);
            }
        }
    }
    let status = match status {
        Some(status) => status,
        None => child.wait().await,
    };
    let Some(inner) = weak.upgrade() else {
        return;
    };
    let tail = decoder.finish();
    if !tail.is_empty() {
        inner.on_output(&key, generation, tail);
    }
    inner.on_exit(&key, generation, status);
}

async fn sleep_until_optional(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

async fn forward_events(
    weak: Weak<Inner>,
    key: SessionKey,
    mut events: broadcast::Receiver<Arc<Event>>,
    sender: mpsc::Sender<Vec<Value>>,
    mut floor: Option<u64>,
    retention: Option<Retention>,
    viewer: Option<String>,
) {
    let keep = |event: &Event, floor: &mut Option<u64>| -> Option<Value> {
        if event.key != key {
            return None;
        }
        if let Some(limit) = *floor {
            if event.resets_floor() {
                *floor = None;
            } else if event.sequence <= limit {
                return None;
            }
        }
        let mut value = event.attach_json();
        if let Some(retention) = retention {
            retention.apply(&mut value);
        }
        Some(value)
    };
    'stream: loop {
        let received = tokio::select! {
            () = sender.closed() => break,
            received = events.recv() => received,
        };
        let mut batch = Vec::new();
        let mut bytes = 0;
        let mut next = Some(received);
        while let Some(received) = next.take() {
            match received {
                Ok(event) => {
                    bytes += event.approximate_bytes();
                    batch.extend(keep(&event, &mut floor));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // The original resubscribes with a fresh snapshot when a reader falls behind.
                    let Some(inner) = weak.upgrade() else {
                        break 'stream;
                    };
                    let (fresh, event, fresh_floor) = inner.resync(&key, retention);
                    events = fresh;
                    floor = fresh_floor;
                    batch.clear();
                    batch.push(event);
                }
                Err(broadcast::error::RecvError::Closed) => {
                    if !batch.is_empty() {
                        let _ = sender.send(batch).await;
                    }
                    break 'stream;
                }
            }
            if bytes < MAX_BATCH_BYTES {
                next = match events.try_recv() {
                    Ok(event) => Some(Ok(event)),
                    Err(broadcast::error::TryRecvError::Lagged(count)) => {
                        Some(Err(broadcast::error::RecvError::Lagged(count)))
                    }
                    Err(_) => None,
                };
            }
        }
        if !batch.is_empty() && sender.send(batch).await.is_err() {
            break;
        }
    }
    if let (Some(viewer), Some(inner)) = (viewer, weak.upgrade()) {
        inner.release_viewer(&key, &viewer);
    }
}

async fn forward_metadata(
    weak: Weak<Inner>,
    mut changes: broadcast::Receiver<MetadataChange>,
    sender: mpsc::Sender<Vec<Value>>,
) {
    loop {
        let received = tokio::select! {
            () = sender.closed() => return,
            received = changes.recv() => received,
        };
        let Some(inner) = weak.upgrade() else {
            return;
        };
        let item = match received {
            Ok(change) => inner.metadata_change(&change),
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let state = inner.lock();
                changes = inner.metadata.subscribe();
                Some(inner.metadata_snapshot(&state))
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        drop(inner);
        if let Some(item) = item
            && sender.send(vec![item]).await.is_err()
        {
            return;
        }
    }
}

fn exit_parts(status: std::process::ExitStatus) -> (Option<i32>, Option<i32>) {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => (Some(code), Some(0)),
        (None, Some(signal)) => (Some(0), Some(signal)),
        (None, None) => (None, None),
    }
}

fn assert_valid_cwd(cwd: &str) -> Result<(), Value> {
    match std::fs::metadata(cwd) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(wire::cwd_not_directory(cwd)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(wire::cwd_not_found(cwd)),
        Err(error) => Err(wire::cwd_stat(cwd, &error)),
    }
}

fn encoded_thread_part(thread_id: &str) -> String {
    format!("terminal_{}", URL_SAFE_NO_PAD.encode(thread_id))
}

fn hash_id(id: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(id.as_bytes()))
}

// "." is outside the base64url alphabet, so a hashed name never collides with an encoded one.
fn hashed_thread_part(thread_id: &str) -> String {
    format!("terminal_sha256.{}", hash_id(thread_id))
}

/// The last `limit` bytes of a history file, starting outside any sequence.
fn read_history_tail(path: &Path, limit: usize) -> io::Result<Option<(String, bool)>> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let size = file.metadata()?.len();
    let offset = size.saturating_sub(limit as u64);
    let mut decoder = pty::Utf8Stream::default();
    let mut state = history::GROUND;
    let mut skipped = vec![0; 64 * 1024];
    let mut remaining = offset;
    while remaining > 0 {
        let want = skipped
            .len()
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        let read = file.read(&mut skipped[..want])?;
        if read == 0 {
            break;
        }
        remaining -= read as u64;
        state = history::state_after(state, &decoder.push(&skipped[..read]));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let start = if offset > 0 {
        bytes.iter().take_while(|byte| *byte & 0xc0 == 0x80).count()
    } else {
        0
    };
    state = history::state_after(state, &String::from_utf8_lossy(&bytes[..start]));
    let history = String::from_utf8_lossy(&bytes[start..]).into_owned();
    let end = history::sequence_end(state, &history);
    Ok(Some((history[end..].to_owned(), offset > 0)))
}

fn replace_file(directory: &Path, path: &Path, contents: &str) -> io::Result<()> {
    let mut temporary = tempfile::Builder::new()
        .prefix(".history-")
        .tempfile_in(directory)?;
    temporary.write_all(contents.as_bytes())?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn now_iso() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond()
    )
}

// Shell launch.

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShellCandidate {
    shell: String,
    args: Vec<String>,
}

impl ShellCandidate {
    fn display(&self) -> String {
        std::iter::once(self.shell.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn env_value<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn candidate(command: Option<String>) -> Option<ShellCandidate> {
    let shell = command.filter(|command| !command.is_empty())?;
    let name = shell
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or(&shell)
        .to_lowercase();
    let args: &[&str] = match name.as_str() {
        "zsh" => &["-o", "nopromptsp"],
        // Login shells load ~/.bash_profile, matching macOS terminal startup.
        "bash" if cfg!(target_os = "macos") => &["-l"],
        _ => &[],
    };
    Some(ShellCandidate {
        shell,
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
    })
}

/// The original's reading of a `$SHELL`-style value that may carry quotes or flags.
fn normalize_shell_command(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let quote = trimmed
        .chars()
        .next()
        .filter(|ch| *ch == '\'' || *ch == '"');
    if let Some(end) = quote.and_then(|quote| trimmed[1..].find(quote)) {
        let after = &trimmed[1 + end + 1..];
        if after.is_empty() || after.starts_with(char::is_whitespace) {
            let inner = &trimmed[1..1 + end];
            return (!inner.is_empty()).then(|| inner.to_owned());
        }
    }
    if trimmed.starts_with('/') && trimmed.contains(char::is_whitespace) {
        // Unquoted paths are ambiguous; prefer the longest existing file over flag syntax.
        let mut ends: Vec<usize> = trimmed
            .char_indices()
            .filter(|(index, ch)| {
                ch.is_whitespace() && !trimmed[..*index].ends_with(char::is_whitespace)
            })
            .map(|(index, _)| index)
            .collect();
        ends.push(trimmed.len());
        for end in ends.into_iter().rev() {
            if std::fs::metadata(&trimmed[..end]).is_ok_and(|metadata| metadata.is_file()) {
                return Some(trimmed[..end].to_owned());
            }
        }
    }
    let mut cut = trimmed.len();
    for (index, ch) in trimmed.char_indices() {
        if ch.is_whitespace() && trimmed[index..].trim_start().starts_with('-') {
            cut = index;
            break;
        }
    }
    let first = &trimmed[..cut];
    let first = first.strip_prefix(['\'', '"']).unwrap_or(first);
    let first = first.strip_suffix(['\'', '"']).unwrap_or(first);
    (!first.is_empty()).then(|| first.to_owned())
}

fn shell_candidates(
    options: &TerminalOptions,
    runtime_env: Option<&BTreeMap<String, String>>,
) -> Vec<ShellCandidate> {
    let base = &options.base_env;
    let configured = runtime_env
        .and_then(|env| env.get("T3CODE_TERMINAL_SHELL").map(String::as_str))
        .or_else(|| env_value(base, "T3CODE_TERMINAL_SHELL"))
        .map(str::trim)
        .map(str::to_owned);
    let requested = options
        .shell
        .clone()
        .or_else(|| env_value(base, "SHELL").map(str::to_owned))
        .unwrap_or_else(|| "bash".to_owned());
    let mut candidates: Vec<ShellCandidate> = Vec::new();
    let all = [
        candidate(configured),
        candidate(normalize_shell_command(Some(&requested))),
        candidate(normalize_shell_command(env_value(base, "SHELL"))),
    ]
    .into_iter()
    .chain(
        ["/bin/zsh", "/bin/bash", "/bin/sh", "zsh", "bash", "sh"]
            .into_iter()
            .map(|shell| candidate(Some(shell.to_owned()))),
    );
    for found in all.flatten() {
        if !candidates
            .iter()
            .any(|seen| seen.display() == found.display())
        {
            candidates.push(found);
        }
    }
    candidates
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
        && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}

/// PATH lookup uses the child's working directory, not the server's.
fn resolve_executable(shell: &str, env: &[(String, String)], cwd: &Path) -> Option<PathBuf> {
    if shell.contains('/') {
        let path = cwd.join(shell);
        return is_executable_file(&path).then_some(path);
    }
    env_value(env, "PATH")
        .unwrap_or_default()
        .split(':')
        .map(|entry| cwd.join(entry.trim_matches('"')).join(shell))
        .find(|path| is_executable_file(path))
}

fn try_spawn(
    candidates: &[ShellCandidate],
    env: &[(String, String)],
    cwd: &str,
    cols: u16,
    rows: u16,
) -> Result<(pty::Spawned, String), String> {
    let cwd = Path::new(cwd);
    for candidate in candidates {
        let Some(program) = resolve_executable(&candidate.shell, env, cwd) else {
            continue;
        };
        match pty::spawn(&program, &candidate.args, cwd, env, cols, rows) {
            Ok(spawned) => return Ok((spawned, candidate.shell.clone())),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) => {}
            Err(_) => {
                return Err(format!(
                    "Failed to spawn PTY process '{}' with native-pty.",
                    candidate.shell
                ));
            }
        }
    }
    let tried: Vec<String> = candidates.iter().map(ShellCandidate::display).collect();
    Err(format!(
        "Failed to spawn PTY process with terminal-manager. Tried shells: {}.",
        tried.join(", ")
    ))
}

fn is_excluded_env(key: &str) -> bool {
    let upper = key.to_uppercase();
    upper.starts_with("T3CODE_")
        || upper.starts_with("VITE_")
        || ENV_BLOCKLIST.contains(&upper.as_str())
}

const HOME_PATH_VARIABLES: [&str; 3] = ["CODEX_HOME", "CLAUDE_CONFIG_DIR", "GROK_HOME"];

fn expand_home(key: &str, value: &str, home: &str) -> String {
    if !HOME_PATH_VARIABLES.contains(&key) {
        return value.to_owned();
    }
    if value == "~" {
        return home.to_owned();
    }
    match value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        Some(rest) => Path::new(home).join(rest).to_string_lossy().into_owned(),
        None => value.to_owned(),
    }
}

fn spawn_env(
    base: &[(String, String)],
    runtime_env: Option<&BTreeMap<String, String>>,
    thread_id: &str,
) -> Vec<(String, String)> {
    let mut env: BTreeMap<String, String> = base
        .iter()
        .filter(|(key, _)| !is_excluded_env(key))
        .cloned()
        .collect();
    // The server inherits its launcher's identity; tools in the terminal should see T3 Code.
    env.insert("TERM_PROGRAM".into(), "t3code".into());
    env.insert(
        "TERM_PROGRAM_VERSION".into(),
        format!("{}-rust-preview", env!("CARGO_PKG_VERSION")),
    );
    let home = env_value(base, "HOME").unwrap_or("/").to_owned();
    for (key, value) in runtime_env.into_iter().flatten() {
        env.insert(key.clone(), expand_home(key, value, &home));
    }
    env.insert("T3CODE_THREAD_ID".into(), thread_id.to_owned());
    if !env.contains_key("COLORTERM") {
        env.insert("COLORTERM".into(), "truecolor".into());
    }
    // fish 4.1+ can wait 10s for a DA1 reply before a renderer can answer.
    let fish = env.get("fish_features").cloned();
    if !fish
        .as_deref()
        .is_some_and(|features| features.contains("query-term"))
    {
        let features = fish.map_or_else(
            || "no-query-term".to_owned(),
            |features| format!("{features},no-query-term"),
        );
        env.insert("fish_features".into(), features);
    }
    env.insert("TERM".into(), "xterm-256color".into());
    env.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_values_drop_quotes_and_flags() {
        assert_eq!(
            normalize_shell_command(Some("'/bin/my shell' -l")).as_deref(),
            Some("/bin/my shell")
        );
        assert_eq!(
            normalize_shell_command(Some("zsh -l")).as_deref(),
            Some("zsh")
        );
        assert_eq!(normalize_shell_command(Some("  ")), None);
    }

    #[test]
    fn spawn_env_hides_server_variables_and_names_the_thread() {
        let base = vec![
            ("PATH".to_owned(), "/bin".to_owned()),
            ("T3CODE_SECRET".to_owned(), "x".to_owned()),
            ("TMUX".to_owned(), "x".to_owned()),
            ("HOME".to_owned(), "/home/u".to_owned()),
        ];
        let runtime = BTreeMap::from([("CODEX_HOME".to_owned(), "~/codex".to_owned())]);
        let env: BTreeMap<_, _> = spawn_env(&base, Some(&runtime), "thread-1")
            .into_iter()
            .collect();
        assert!(!env.contains_key("T3CODE_SECRET") && !env.contains_key("TMUX"));
        assert_eq!(env["T3CODE_THREAD_ID"], "thread-1");
        assert_eq!(env["CODEX_HOME"], "/home/u/codex");
        assert_eq!(env["TERM"], "xterm-256color");
        assert_eq!(env["fish_features"], "no-query-term");
    }

    #[test]
    fn a_spawn_with_no_usable_shell_names_every_candidate() {
        let candidates = vec![
            candidate(Some("/nonexistent/one".into())).unwrap(),
            candidate(Some("missing-shell".into())).unwrap(),
        ];
        let env = vec![("PATH".to_owned(), "/nonexistent".to_owned())];
        let error = try_spawn(&candidates, &env, "/", 80, 24).err().unwrap();
        assert_eq!(
            error,
            "Failed to spawn PTY process with terminal-manager. Tried shells: /nonexistent/one, missing-shell."
        );
    }

    #[test]
    fn shell_candidates_prefer_the_configured_shell_then_fall_back() {
        let options = TerminalOptions {
            shell: Some("/usr/bin/zsh -l".into()),
            base_env: vec![("SHELL".into(), "/bin/bash".into())],
            ..TerminalOptions::default()
        };
        let shells: Vec<String> = shell_candidates(&options, None)
            .iter()
            .map(ShellCandidate::display)
            .collect();
        assert_eq!(shells[0], "/usr/bin/zsh -o nopromptsp");
        assert_eq!(shells[1], "/bin/bash");
        assert!(shells.contains(&"/bin/sh".to_owned()));
        let runtime =
            BTreeMap::from([("T3CODE_TERMINAL_SHELL".to_owned(), "/bin/dash".to_owned())]);
        assert_eq!(
            shell_candidates(&options, Some(&runtime))[0].shell,
            "/bin/dash"
        );
    }

    #[test]
    fn paste_tail_keeps_five_characters() {
        assert_eq!(paste_tail("abcdefgh"), "defgh");
        assert_eq!(paste_tail("ab"), "ab");
    }
}
