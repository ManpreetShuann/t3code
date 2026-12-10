//! The pull request sync reactor: the poller that reads each linked pull
//! request from its host and tells the engine what changed.
//!
//! Ported from `PullRequestSyncReactor.ts` (the sweep, `isDue`, the backoff,
//! the pause a rate limit asks for, the stack handling and the requested
//! refreshes) and, for the watches, the selection and the ends that need no
//! host read from `PullRequestWatchReactor.ts` ([`watch`]). It produces the
//! server-internal commands `thread.pull-request-link.sync`,
//! `thread.pull-request.link` (a stack layer) and
//! `thread.pull-request-watch.sync`, and sends them through a
//! [`sink::CommandSink`], which in the server is the engine's own write path.
//!
//! Not ported here, and why:
//! - The reactions to shell commands (`linkCreatedChangeRequests`,
//!   `reopenWatchedChecks` and the close-command refreshes of the original's
//!   `turn-item.updated` and `run.updated` handlers) need each host's
//!   create, close and push command patterns, which this server does not
//!   hold. The sweep still finds the same pull requests on its own cadence.
//! - Reading a watch's pull request in detail (checks, remarks, head) and
//!   evaluating it into wakes; see [`watch`].
//! - `thread.pull-request.sync` (a branch's pull request discovery,
//!   `ThreadPullRequestService.ts`) needs the git branch lookup.
//! - The original reads groups concurrently and batches host reads; here
//!   they are read one at a time, which changes timing only.

pub mod forge;
pub mod schedule;
pub mod sink;
pub mod snapshot;
pub mod threads;
pub mod watch;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;

use self::forge::{Forge, ForgeFailure, ForgeRef, ServerForge};
use self::schedule::{LinkEntry, State};
use self::sink::{CommandSink, EngineSink};
use self::snapshot::{Fields, key_of};
use self::threads::{SqliteThreads, ThreadSource};
use super::orch_engine::event::StoredEvent;
use super::orch_engine::sqlite_store;
use super::pull_request_keys::{self, KeySource};

/// The cadence of the full sweep: `Schedule.spaced("1 minute")`.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    All,
    Requested,
}

/// One reason a read was skipped, with how many groups gave it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Skip {
    pub reason: String,
    pub count: usize,
    pub key: String,
}

/// What a sweep did that a log would say.
#[derive(Default, Debug)]
pub struct SweepReport {
    pub skipped: Vec<Skip>,
    /// Groups read from the host.
    pub reads: usize,
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
type Uuids = Arc<dyn Fn() -> String + Send + Sync>;

pub struct PullRequestSyncReactor {
    forge: Arc<dyn Forge>,
    sink: Arc<dyn CommandSink>,
    threads: Arc<dyn ThreadSource>,
    clock: Clock,
    uuids: Uuids,
    state: Mutex<State>,
    wake: Notify,
}

/// What one sweep keeps while it walks the groups.
#[derive(Default)]
struct Locals {
    linked: HashSet<String>,
    /// Fresh stack reads by group, so a member flagged by a sibling is
    /// compared against what the host answered this sweep, not the saved
    /// layers that sibling is about to replace.
    stacks_read: HashMap<String, Option<Value>>,
}

type Group = (String, Vec<LinkEntry>);

/// `pauseKeyOf`: pauses and batching both belong to a project's host.
fn pause_key_of(entry: &LinkEntry) -> String {
    format!(
        "{}\0{}",
        entry.thread.project_id,
        snapshot::host_of(&entry.link)
    )
}

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|at| at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

fn stack_number(stack: Option<&Value>) -> Option<&Value> {
    stack
        .filter(|stack| !stack.is_null())
        .and_then(|stack| stack.get("number"))
        .filter(|number| !number.is_null())
}

impl PullRequestSyncReactor {
    pub fn new(
        forge: Arc<dyn Forge>,
        sink: Arc<dyn CommandSink>,
        threads: Arc<dyn ThreadSource>,
        clock: Clock,
        uuids: Uuids,
    ) -> Self {
        Self {
            forge,
            sink,
            threads,
            clock,
            uuids,
            state: Mutex::new(State::default()),
            wake: Notify::new(),
        }
    }

    /// The reactor over `state_dir`'s own database and host reads.
    pub fn for_state_dir(state_dir: &Path) -> Result<Self, String> {
        let store = sqlite_store::shared(state_dir).map_err(|error| error.to_string())?;
        Ok(Self::new(
            Arc::new(ServerForge {
                state_dir: state_dir.to_owned(),
            }),
            Arc::new(EngineSink {
                state_dir: state_dir.to_owned(),
            }),
            Arc::new(SqliteThreads { store }),
            Arc::new(|| jiff::Timestamp::now().as_millisecond()),
            Arc::new(|| uuid::Uuid::new_v4().to_string()),
        ))
    }

    /// Starts the poller for `state_dir` once per process; a later call for
    /// the same directory does nothing. Must run inside the tokio runtime.
    pub fn ensure_started(state_dir: &Path) -> Result<(), String> {
        static STARTED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
        let mut started = STARTED
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if started.contains(state_dir) {
            return Ok(());
        }
        let reactor = Arc::new(Self::for_state_dir(state_dir)?);
        let store = sqlite_store::shared(state_dir).map_err(|error| error.to_string())?;
        reactor.start(super::orch_engine::store::Store::subscribe_committed(
            &*store,
        ));
        started.insert(state_dir.to_owned());
        Ok(())
    }

    fn with<R>(&self, update: impl FnOnce(&mut State) -> R) -> R {
        update(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// `requestSync`: forces a reread on the next sweep, including terminal
    /// snapshots; rate-limited hosts wait until the pause ends. A burst of
    /// links shares one queued sweep, so they are read together.
    pub fn request_sync(&self, key: &Value) {
        let queue = self.with(|state| {
            state.pending_requests.insert(key_of(key));
            !std::mem::replace(&mut state.requested_sweep_queued, true)
        });
        if queue {
            self.wake.notify_one();
        }
    }

    /// Whether a requested sweep is waiting for its turn.
    pub fn requested_sweep_queued(&self) -> bool {
        self.with(|state| state.requested_sweep_queued)
    }

    /// The `scope` sweep.
    pub async fn sweep(&self, scope: Scope) -> SweepReport {
        let mut report = SweepReport::default();
        if scope == Scope::Requested {
            self.with(|state| state.requested_sweep_queued = false);
        }
        let threads = match self.threads.threads_with_pull_requests(None, false).await {
            Ok(threads) => threads,
            Err(error) => {
                eprintln!("pull request sync sweep failed: {error}");
                return report;
            }
        };
        let now_ms = (self.clock)();
        let now_iso = iso(now_ms);

        let mut groups: Vec<Group> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for thread in &threads {
            for link in snapshot::visible(&thread.pull_requests) {
                // Reads depend on the project's checkout and credentials, including their failures.
                let key = format!("{}\0{}", thread.project_id, key_of(&link));
                let at = *index.entry(key.clone()).or_insert_with(|| {
                    groups.push((key, Vec::new()));
                    groups.len() - 1
                });
                groups[at].1.push(LinkEntry {
                    thread: Arc::clone(thread),
                    link,
                });
            }
        }

        self.with(|state| {
            // A host-level refresh reaches every project, each retaining its own pending retry.
            for (key, entries) in &groups {
                if !state.pending_requests.contains(&key_of(&entries[0].link)) {
                    continue;
                }
                state.requested.insert(key.clone());
                // A new request reads at once; a failure after it backs off further, not from the start.
                if let Some(failed) = state.failed_reads.get_mut(key) {
                    failed.retry_at_ms = now_ms;
                }
            }
            state.pending_requests.clear();
            state
                .last_synced_at
                .retain(|key, _| index.contains_key(key));
            state.retry_stacks.retain(|key| index.contains_key(key));
            state.failed_reads.retain(|key, _| index.contains_key(key));
            state.missing.retain(|key| index.contains_key(key));
            state.requested.retain(|key| index.contains_key(key));
        });

        let mut locals = Locals::default();
        let mut skips: Vec<Skip> = Vec::new();
        let mut hosts: Vec<(String, Vec<usize>)> = Vec::new();
        for (at, (key, entries)) in groups.iter().enumerate() {
            if scope == Scope::Requested && !self.with(|state| state.requested.contains(key)) {
                continue;
            }
            let pause_key = pause_key_of(&entries[0]);
            match hosts.iter_mut().find(|(known, _)| *known == pause_key) {
                Some((_, members)) => members.push(at),
                None => hosts.push((pause_key, vec![at])),
            }
        }
        for (pause_key, members) in &hosts {
            // A host paused or with nothing due skips the lookup.
            let nothing_to_do = self.with(|state| {
                state.is_paused(pause_key, now_ms)
                    || !members
                        .iter()
                        .any(|&at| state.is_due(&groups[at].0, &groups[at].1, now_ms))
            });
            if nothing_to_do {
                continue;
            }
            for &at in members {
                let (key, entries) = &groups[at];
                // Judged once the read's turn comes, so a stack retry a sibling flags meanwhile
                // still counts, and pauses set during the sweep apply at once.
                if !self.with(|state| state.is_due(key, entries, now_ms)) {
                    continue;
                }
                let started_at_ms = (self.clock)();
                if self.with(|state| state.is_paused(pause_key, started_at_ms)) {
                    continue;
                }
                report.reads += 1;
                if let Err(failure) = self
                    .sync_group(key, entries, &groups, &mut locals, now_ms, &now_iso)
                    .await
                {
                    self.with(|state| match failure.retry_at_ms() {
                        Some(retry_at) => state.pause(pause_key, retry_at),
                        None => state.back_off(key, now_ms),
                    });
                    let reason = failure.message().to_owned();
                    match skips.iter_mut().find(|skip| skip.reason == reason) {
                        Some(skip) => skip.count += 1,
                        None => skips.push(Skip {
                            reason,
                            count: 1,
                            key: key.clone(),
                        }),
                    }
                }
            }
        }
        for skip in &skips {
            eprintln!(
                "pull request sync skipped: {} ({} {})",
                skip.reason, skip.count, skip.key
            );
        }
        report.skipped = skips;
        report
    }

    /// `syncGroup`.
    async fn sync_group(
        &self,
        key: &str,
        entries: &[LinkEntry],
        groups: &[Group],
        locals: &mut Locals,
        now_ms: i64,
        now_iso: &str,
    ) -> Result<(), ForgeFailure> {
        let first = &entries[0];
        let reference = ForgeRef {
            project_id: first.thread.project_id.clone(),
            host: snapshot::host_of(&first.link),
            repository: first
                .link
                .get("repository")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            number: first
                .link
                .get("number")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
        };
        let refresh_requested = self.with(|state| state.requested.contains(key));
        // A held merged summary is served without asking the host, so a snapshot still missing
        // its merge time has to drop it or the slow-cadence re-read would hand back the same gap.
        let missing_merged_at = entries.iter().any(|entry| {
            entry.snapshot().is_some_and(|snapshot| {
                snapshot.get("state").and_then(Value::as_str) == Some("merged")
                    && snapshot.get("mergedAt").is_none_or(Value::is_null)
            })
        });
        // A stack retry reads past the cache, or it could get back the layer list it is retrying.
        let invalidated =
            refresh_requested || missing_merged_at || self.with(|s| s.retry_stacks.contains(key));
        if invalidated {
            self.forge.invalidate(&reference).await;
        }
        let summary = match self.forge.summary(&reference).await {
            Ok(summary) => summary,
            Err(failure) => {
                if matches!(
                    failure,
                    ForgeFailure::NotFound(_) | ForgeFailure::Unavailable(_)
                ) {
                    // Not-found, or a host this server cannot read, won't change by asking again
                    // next sweep: it consumes the refresh and starts the backoff.
                    self.with(|state| {
                        state.missing.insert(key.to_owned());
                        state.last_synced_at.insert(key.to_owned(), now_ms);
                        state.requested.remove(key);
                    });
                }
                return Err(failure);
            }
        };
        self.with(|state| state.missing.remove(key));
        let fields = snapshot::snapshot_fields_of(&summary);
        let provider = summary
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let summary_stack = summary.get("stack");
        let retry_has = self.with(|state| state.retry_stacks.contains(key));
        let needs_stack = refresh_requested
            || retry_has
            || entries.iter().any(|entry| {
                let Some(stored) = entry.snapshot() else {
                    return true;
                };
                !snapshot::snapshot_fields_equal(
                    stored,
                    &snapshot::with_known_mergeability(Some(stored), &fields, provider),
                ) || (summary_stack.is_some()
                    && stack_number(entry.stack()) != stack_number(summary_stack))
            });
        let known_unstacked = summary_stack.is_some_and(Value::is_null)
            && entries
                .iter()
                .all(|entry| entry.link.get("stack").is_some_and(Value::is_null));
        // A sibling can flag this group while its summary read is in flight.
        if !invalidated && self.with(|s| s.retry_stacks.contains(key)) && !known_unstacked {
            self.forge.invalidate(&reference).await;
        }
        // The retry this read answers is consumed before the read, not after it: a sibling may
        // flag this group again while the read is in flight, and that flag must survive to the
        // next sweep because the answer below may predate the sibling's layers.
        if needs_stack {
            self.with(|state| state.retry_stacks.remove(key));
        }
        // `None` is a stack that was not read; `Some(None)` is a host that has none.
        let fetched_stack: Option<Option<Value>> = if !needs_stack {
            None
        } else if known_unstacked {
            Some(None)
        } else {
            match self.forge.stack(&reference).await {
                Ok(stack) => Some(stack.as_ref().map(snapshot::native_stack)),
                Err(failure) if failure.retry_at_ms().is_some() => {
                    self.with(|state| state.retry_stacks.insert(key.to_owned()));
                    return Err(failure);
                }
                Err(failure) => {
                    eprintln!(
                        "pull request stack lookup failed: {key}: {}",
                        failure.message()
                    );
                    None
                }
            }
        };
        if needs_stack {
            let Some(fetched) = &fetched_stack else {
                self.with(|state| state.retry_stacks.insert(key.to_owned()));
                return Ok(());
            };
            locals.stacks_read.insert(key.to_owned(), fetched.clone());
            // New upper layers leave older members' fields unchanged; differing layer lists
            // need a stack read. Only flag siblings in the same project: different credentials
            // can yield lists that never agree.
            if let Some(fetched) = fetched {
                let fetched_key = snapshot::native_stack_key_of(&first.link, fetched);
                for (sibling_key, sibling_entries) in groups {
                    if sibling_key == key
                        || sibling_entries[0].thread.project_id != first.thread.project_id
                    {
                        continue;
                    }
                    let read_this_sweep = locals.stacks_read.get(sibling_key);
                    let stale = sibling_entries.iter().any(|entry| {
                        let stack = match read_this_sweep {
                            None => entry.stack(),
                            Some(read) => read.as_ref(),
                        };
                        stack.is_some_and(|stack| {
                            snapshot::native_stack_key_of(&entry.link, stack) == fetched_key
                                && !snapshot::same_layer_numbers(stack, fetched)
                        })
                    });
                    if stale {
                        self.with(|state| state.retry_stacks.insert(sibling_key.clone()));
                    }
                }
            }
        }
        // The host answered, so the cadence clock ticks even if a dispatch below is rejected.
        self.with(|state| {
            state.last_synced_at.insert(key.to_owned(), now_ms);
            state.failed_reads.remove(key);
            state.requested.remove(key);
        });
        for entry in entries {
            if let Err(error) = self
                .sync_entry(
                    entry,
                    &fields,
                    fetched_stack.as_ref(),
                    &summary,
                    locals,
                    now_iso,
                )
                .await
            {
                self.with(|state| state.retry_stacks.insert(key.to_owned()));
                eprintln!(
                    "pull request sync skipped: thread {} {key}: {error}",
                    entry.thread.id
                );
            }
        }
        Ok(())
    }

    /// `syncEntry`: the commands one thread's link needs from the host's answer.
    async fn sync_entry(
        &self,
        entry: &LinkEntry,
        host_fields: &Fields,
        fetched_stack: Option<&Option<Value>>,
        summary: &Value,
        locals: &mut Locals,
        now_iso: &str,
    ) -> Result<(), String> {
        let LinkEntry { thread, link } = entry;
        let provider = summary
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let fields = snapshot::with_known_mergeability(entry.snapshot(), host_fields, provider);
        let next_stack = match fetched_stack {
            None => link.get("stack").cloned().unwrap_or(Value::Null),
            Some(stack) => stack.clone().unwrap_or(Value::Null),
        };
        let url = snapshot::host_url_for(link, summary);
        let changed = url.is_some()
            || entry
                .snapshot()
                .is_none_or(|stored| !snapshot::snapshot_fields_equal(stored, &fields))
            || !snapshot::stacks_equal(link.get("stack"), Some(&next_stack));
        // Persist siblings before terminal snapshots trigger settlement; settled threads get
        // snapshots without new links.
        let layers: Vec<Value> = match fetched_stack {
            Some(Some(stack)) if thread.is_unsettled() => stack
                .get("layers")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let repository = link
            .get("repository")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let host = snapshot::host_of(link);
        for layer in &layers {
            let Some(number) = layer.get("number").and_then(Value::as_u64) else {
                continue;
            };
            let layer_key = KeySource {
                host: &host,
                repository,
                number,
                authority: None,
                url: None,
            };
            let dedupe_key = format!(
                "{}:{}",
                thread.id,
                pull_request_keys::normalize_key(layer_key).text()
            );
            if locals.linked.contains(&dedupe_key) {
                continue;
            }
            // Tombstones count as present: a dismissed layer is never re-added.
            if thread.pull_requests.iter().any(|existing| {
                pull_request_keys::keys_equal(snapshot::link_source(existing), layer_key)
            }) {
                continue;
            }
            let named = url
                .as_deref()
                .or_else(|| link.get("url").and_then(Value::as_str))
                .unwrap_or_default();
            let Some(layer_url) = snapshot::sibling_change_request_url(named, number) else {
                continue;
            };
            let command_id = format!("server:pr-stack-link:{}:{}", thread.id, (self.uuids)());
            self.sink
                .dispatch(snapshot::stack_link_command(
                    &command_id,
                    &thread.id,
                    &host,
                    repository,
                    number,
                    &layer_url,
                ))
                .await?;
            locals.linked.insert(dedupe_key);
        }
        if changed {
            let command_id = format!("server:pr-sync:{}:{}", thread.id, (self.uuids)());
            self.sink
                .dispatch(snapshot::link_sync_command(
                    &command_id,
                    &thread.id,
                    link,
                    url.as_deref(),
                    &fields,
                    now_iso,
                    &next_stack,
                ))
                .await?;
        }
        Ok(())
    }

    /// `refreshUnmergedLinks`: reads the thread's open and closed links fresh,
    /// so settlement can land with current status.
    async fn refresh_unmerged_links(&self, thread_id: &str) {
        let threads = match self
            .threads
            .threads_with_pull_requests(Some(thread_id), false)
            .await
        {
            Ok(threads) => threads,
            Err(error) => {
                eprintln!("pull request refresh after run skipped: {thread_id}: {error}");
                return;
            }
        };
        for thread in &threads {
            for link in snapshot::visible(&thread.pull_requests) {
                let state = link
                    .get("snapshot")
                    .and_then(|snapshot| snapshot.get("state"))
                    .and_then(Value::as_str);
                if matches!(state, Some("open" | "closed")) {
                    self.request_sync(&link);
                }
            }
        }
    }

    /// `requestUnsyncedLinks`: a thread's sibling syncs and relinks must not
    /// re-read a pull request its project's host could not find; the slow
    /// cadence and explicit refreshes still do.
    async fn request_unsynced_links(&self, thread_id: &str, links: &[Value]) {
        let unsynced: Vec<&Value> = links
            .iter()
            .filter(|link| link.get("snapshot").is_some_and(Value::is_null))
            .collect();
        if unsynced.is_empty() {
            return;
        }
        let thread = if self.with(|state| state.missing.is_empty()) {
            None
        } else {
            self.threads
                .threads_with_pull_requests(Some(thread_id), false)
                .await
                .ok()
                .and_then(|threads| threads.into_iter().next())
        };
        for link in unsynced {
            let known_missing = thread.as_ref().is_some_and(|thread| {
                self.with(|state| {
                    state
                        .missing
                        .contains(&format!("{}\0{}", thread.project_id, key_of(link)))
                })
            });
            if !known_missing {
                self.request_sync(link);
            }
        }
    }

    /// The domain events the original's reactor starts a refresh for and
    /// that need no shell command parsing.
    pub async fn on_event(&self, thread_id: &str, kind: &str, payload: &Value) {
        match kind {
            "thread.pull-request-link-updated" => {
                self.request_unsynced_links(thread_id, std::slice::from_ref(payload))
                    .await;
            }
            "thread.pull-request-synced" => {
                let links = payload
                    .get("pullRequests")
                    .and_then(Value::as_array)
                    .map(|links| snapshot::visible(links))
                    .unwrap_or_default();
                self.request_unsynced_links(thread_id, &links).await;
            }
            // Settled threads are not swept, so read their links once to settle with fresh status.
            "thread.settled" => self.refresh_unmerged_links(thread_id).await,
            _ => {}
        }
    }

    /// Runs the requested sweep that is queued, if any.
    pub async fn drain_requested(&self) -> Option<SweepReport> {
        if self.requested_sweep_queued() {
            Some(self.sweep(Scope::Requested).await)
        } else {
            None
        }
    }

    /// Starts the poller: a sweep now and then every minute after the last
    /// one ended, a requested sweep whenever a request is queued, and the
    /// event reactions. The tasks end with the runtime.
    pub fn start(
        self: &Arc<Self>,
        events: broadcast::Receiver<Arc<StoredEvent>>,
    ) -> Vec<JoinHandle<()>> {
        let sweeps = {
            let reactor = Arc::clone(self);
            tokio::spawn(async move {
                let mut next = tokio::time::Instant::now();
                loop {
                    tokio::select! {
                        () = tokio::time::sleep_until(next) => {
                            reactor.sweep(Scope::All).await;
                            next = tokio::time::Instant::now() + SWEEP_INTERVAL;
                        }
                        () = reactor.wake.notified() => {
                            reactor.drain_requested().await;
                        }
                    }
                }
            })
        };
        let reactions = {
            let reactor = Arc::clone(self);
            let mut events = events;
            tokio::spawn(async move {
                loop {
                    match events.recv().await {
                        Ok(stored) => {
                            let event = &stored.event;
                            reactor
                                .on_event(
                                    event.thread_id().as_str(),
                                    event.kind.as_str(),
                                    &event.payload,
                                )
                                .await;
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            })
        };
        vec![sweeps, reactions]
    }
}
