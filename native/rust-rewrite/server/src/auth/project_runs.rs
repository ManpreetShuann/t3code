//! Disposable run coordination for the in-memory native chat fixture.
//! Only a completed response crosses the SQLite commit boundary.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    response::Response,
    routing::{get, post},
};
use serde::Serialize;
use tokio::sync::{Semaphore, oneshot};
use uuid::{Uuid, Variant, Version};

use super::{
    ActiveThreads, BrowserAuth, Failure, MAX_BODY_TIME, MAX_CHAT_BODY, MAX_TURN_REPLY,
    MAX_TURN_TIME, PendingTurn, authorize_chat, no_store, project_run_owner,
};
use crate::{
    acp_transport::PromptStopReason,
    fixture_acp_peer::run_project_fixture_turn,
    native_project_store::{ChatPreparation, ChatRequest, ChatTurn, ProjectStore, StoreError},
};

const MAX_ACTIVE: usize = 4;
const MAX_RECORDS: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Running,
    Stopping,
    Committing,
    Completed,
    Stopped,
    Failed,
}

impl Phase {
    fn active(self) -> bool {
        matches!(self, Self::Running | Self::Stopping | Self::Committing)
    }
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Key {
    owner: Uuid,
    thread: String,
    command: String,
}

struct Entry {
    request: ChatRequest,
    phase: Phase,
    text: String,
    turn: Option<ChatTurn>,
    cancel: Option<oneshot::Sender<()>>,
}

impl Entry {
    fn completed(request: ChatRequest, turn: ChatTurn) -> Self {
        Self {
            request,
            phase: Phase::Completed,
            text: turn.reply.clone(),
            turn: Some(turn),
            cancel: None,
        }
    }

    fn response(&self) -> Response {
        #[derive(Serialize)]
        struct Snapshot<'a> {
            phase: Phase,
            text: &'a str,
            turn: Option<&'a ChatTurn>,
        }
        no_store(Json(Snapshot {
            phase: self.phase,
            text: &self.text,
            turn: self.turn.as_ref(),
        }))
    }

    fn exact_replay(&self, request: &ChatRequest) -> Result<Response, Failure> {
        if &self.request != request {
            return Err(Failure::Store(StoreError::Conflict));
        }
        Ok(self.response())
    }

    fn stop(&mut self) {
        if self.phase == Phase::Running {
            self.phase = Phase::Stopping;
            if let Some(cancel) = self.cancel.take() {
                let _ = cancel.send(());
            }
        }
    }

    fn terminal_without_turn(&mut self, phase: Phase) {
        self.phase = phase;
        self.text.clear();
        self.cancel = None;
    }

    fn begin_commit(&mut self, success: bool) -> bool {
        self.cancel = None;
        match self.phase {
            Phase::Stopping => self.terminal_without_turn(Phase::Stopped),
            Phase::Running if success => {
                self.phase = Phase::Committing;
                return true;
            }
            Phase::Running => self.terminal_without_turn(Phase::Failed),
            _ => {}
        }
        false
    }

    fn end_commit(&mut self, turn: Option<ChatTurn>) {
        if self.phase != Phase::Committing {
            return;
        }
        if let Some(turn) = turn {
            self.text.clone_from(&turn.reply);
            self.turn = Some(turn);
            self.phase = Phase::Completed;
        } else {
            self.terminal_without_turn(Phase::Failed);
        }
    }
}

pub(super) struct Runs {
    entries: Mutex<HashMap<Key, Entry>>,
    starts: Arc<Semaphore>,
    controls: Arc<Semaphore>,
}

impl Runs {
    pub(super) fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            starts: Arc::new(Semaphore::new(MAX_ACTIVE)),
            controls: Arc::new(Semaphore::new(MAX_ACTIVE)),
        }
    }

    pub(super) fn reserved(&self, thread_id: &str, command_id: &str) -> Result<bool, Failure> {
        Ok(self.entries()?.iter().any(|(key, entry)| {
            key.thread == thread_id && key.command == command_id && entry.phase != Phase::Completed
        }))
    }

    fn entries(&self) -> Result<std::sync::MutexGuard<'_, HashMap<Key, Entry>>, Failure> {
        self.entries.lock().map_err(|_| Failure::Busy)
    }
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/native-projects/threads/{thread_id}/runs", post(start))
        .route(
            "/api/native-projects/threads/{thread_id}/runs/{command_id}",
            get(status),
        )
        .route(
            "/api/native-projects/threads/{thread_id}/runs/{command_id}/stop",
            post(stop),
        )
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn make_key(owner: Uuid, thread: String, command: String) -> Result<Key, Failure> {
    if !canonical_uuid(&thread) || !canonical_uuid(&command) {
        return Err(Failure::Invalid);
    }
    Ok(Key {
        owner,
        thread,
        command,
    })
}

fn respond(result: Result<Response, Failure>) -> Response {
    result.unwrap_or_else(Failure::response)
}

async fn start(
    State(auth): State<BrowserAuth>,
    Extension(runs): Extension<Arc<Runs>>,
    Extension(threads): Extension<Arc<ActiveThreads>>,
    Path(thread): Path<String>,
    request: Request,
) -> Response {
    respond(start_inner(auth, runs, threads, thread, request).await)
}

async fn start_inner(
    auth: BrowserAuth,
    runs: Arc<Runs>,
    threads: Arc<ActiveThreads>,
    thread: String,
    mut request: Request,
) -> Result<Response, Failure> {
    let (store, permit) = authorize_chat(&auth, request.headers(), true, runs.starts.clone())?;
    let owner = project_run_owner(&auth, request.headers())?;
    if request.uri().query().is_some() || !canonical_uuid(&thread) {
        return Err(Failure::Invalid);
    }
    DefaultBodyLimit::max(MAX_CHAT_BODY).apply(&mut request);
    let input = match tokio::time::timeout(
        MAX_BODY_TIME,
        Json::<ChatRequest>::from_request(request, &()),
    )
    .await
    {
        Ok(Ok(Json(input))) => input,
        Ok(Err(error)) if error.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE => {
            return Err(Failure::Oversize);
        }
        Ok(Err(_)) => return Err(Failure::Invalid),
        Err(_) => return Err(Failure::Timeout),
    };
    let key = make_key(owner, thread, input.command_id.clone())?;
    if let Some(entry) = runs.entries()?.get(&key) {
        return entry.exact_replay(&input);
    }

    let probe_store = store.clone();
    let probe_thread = key.thread.clone();
    let (prepared, input) = tokio::task::spawn_blocking(move || {
        // A disconnected client cannot release a slot while SQLite still works.
        let _permit = permit;
        (probe_store.prepare_chat(&probe_thread, &input), input)
    })
    .await
    .map_err(|_| Failure::Busy)?;
    let mut entries = runs.entries()?;
    // A concurrent identical start may have inserted while this request
    // prepared. Its original result and exact input take precedence.
    if let Some(entry) = entries.get(&key) {
        return entry.exact_replay(&input);
    }
    let generation = match prepared.map_err(Failure::Store)? {
        ChatPreparation::Replay(turn) => {
            let completed = Entry::completed(input, turn);
            let response = completed.response();
            if entries.len() < MAX_RECORDS {
                entries.insert(key, completed);
            }
            return Ok(response);
        }
        ChatPreparation::Pending(generation) => generation,
    };
    if entries.len() >= MAX_RECORDS {
        // No eviction: a stopped command cannot be replayed as a new turn
        // merely by churning this bounded map.
        return Err(Failure::Store(StoreError::Limit));
    }
    if entries
        .values()
        .filter(|entry| entry.phase.active())
        .count()
        >= MAX_ACTIVE
    {
        return Err(Failure::Busy);
    }
    let pending = threads.start(key.thread.clone())?;
    let (cancel, signal) = oneshot::channel();
    let entry = Entry {
        request: input.clone(),
        phase: Phase::Running,
        text: String::new(),
        turn: None,
        cancel: Some(cancel),
    };
    let response = entry.response();
    entries.insert(key.clone(), entry);
    drop(entries);
    // Start is synchronous after registration, so a dropped HTTP request
    // cannot leave a reserved job without a task.
    tokio::spawn(run(runs, key, input, generation, store, pending, signal));
    Ok(response)
}

async fn run(
    runs: Arc<Runs>,
    key: Key,
    input: ChatRequest,
    generation: u64,
    store: Arc<ProjectStore>,
    pending: PendingTurn,
    signal: oneshot::Receiver<()>,
) {
    let mut reply = String::new();
    let mut overflow = false;
    let cancel = async {
        let _ = signal.await;
    };
    let outcome = tokio::time::timeout(
        MAX_TURN_TIME,
        run_project_fixture_turn(input.profile, input.model, &input.text, cancel, |chunk| {
            if overflow || reply.len().saturating_add(chunk.len()) > MAX_TURN_REPLY {
                overflow = true;
                return;
            }
            reply.push_str(chunk);
            if let Ok(mut entries) = runs.entries()
                && let Some(entry) = entries.get_mut(&key)
                && entry.phase == Phase::Running
            {
                entry.text.push_str(chunk);
            }
        }),
    )
    .await;
    let success = !overflow && matches!(outcome, Ok(Ok(PromptStopReason::EndTurn)));
    {
        let Ok(mut entries) = runs.entries() else {
            return;
        };
        let Some(entry) = entries.get_mut(&key) else {
            return;
        };
        if !entry.begin_commit(success) {
            // Release the per-thread lane before publishing terminal state.
            drop(pending);
            return;
        }
    }
    let thread = key.thread.clone();
    let result = tokio::task::spawn_blocking(move || {
        // Carry the per-thread lane all the way through any detached SQLite
        // commit. New prompts must not race a commit from a stopped server.
        let result = store.commit_chat(&thread, &input, &reply, generation);
        (pending, result)
    })
    .await;
    if let Ok(mut entries) = runs.entries()
        && let Some(entry) = entries.get_mut(&key)
    {
        let turn = result.ok().and_then(|(pending, result)| {
            drop(pending);
            result.ok()
        });
        entry.end_commit(turn);
    }
}

async fn status(
    State(auth): State<BrowserAuth>,
    Extension(runs): Extension<Arc<Runs>>,
    Path((thread, command)): Path<(String, String)>,
    request: Request,
) -> Response {
    respond(control(auth, runs, thread, command, request, false).await)
}

async fn stop(
    State(auth): State<BrowserAuth>,
    Extension(runs): Extension<Arc<Runs>>,
    Path((thread, command)): Path<(String, String)>,
    request: Request,
) -> Response {
    respond(control(auth, runs, thread, command, request, true).await)
}

async fn control(
    auth: BrowserAuth,
    runs: Arc<Runs>,
    thread: String,
    command: String,
    request: Request,
    stop: bool,
) -> Result<Response, Failure> {
    let (store, permit) = authorize_chat(&auth, request.headers(), stop, runs.controls.clone())?;
    let owner = project_run_owner(&auth, request.headers())?;
    if request.uri().query().is_some() {
        return Err(Failure::Invalid);
    }
    let key = make_key(owner, thread, command)?;
    if stop {
        match tokio::time::timeout(MAX_BODY_TIME, to_bytes(request.into_body(), 0)).await {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => return Err(Failure::Invalid),
            Err(_) => return Err(Failure::Timeout),
        }
    }
    {
        let mut entries = runs.entries()?;
        if let Some(entry) = entries.get_mut(&key) {
            if stop {
                entry.stop();
            }
            return Ok(entry.response());
        }
    }
    if stop {
        return Err(Failure::Store(StoreError::NotFound));
    }
    // Completed turns alone survive restart. The same scoped, authenticated
    // route can recover their durable receipt without recreating a job.
    let turn = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        store.chat_receipt(&key.thread, &key.command)
    })
    .await
    .map_err(|_| Failure::Busy)?
    .map_err(Failure::Store)?;
    let input = ChatRequest {
        command_id: turn.command_id.clone(),
        text: turn.text.clone(),
        profile: turn.profile,
        model: turn.model,
    };
    Ok(Entry::completed(input, turn).response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture_acp_peer::{FixtureModel, FixtureProfile};

    fn entry() -> (Entry, oneshot::Receiver<()>) {
        let (cancel, signal) = oneshot::channel();
        (
            Entry {
                request: request("Exact prompt"),
                phase: Phase::Running,
                text: "Transient fixture text".into(),
                turn: None,
                cancel: Some(cancel),
            },
            signal,
        )
    }

    fn request(text: &str) -> ChatRequest {
        ChatRequest {
            command_id: Uuid::new_v4().to_string(),
            text: text.into(),
            profile: FixtureProfile::default(),
            model: FixtureModel::default(),
        }
    }

    #[test]
    fn accepted_stop_suppresses_even_success_before_the_commit_boundary() {
        let (mut entry, mut signal) = entry();
        entry.stop();
        assert_eq!(entry.phase, Phase::Stopping);
        assert_eq!(signal.try_recv(), Ok(()));
        entry.stop();
        assert!(!entry.begin_commit(true));
        assert_eq!(entry.phase, Phase::Stopped);
        assert!(entry.text.is_empty());
        assert!(entry.turn.is_none());
        let original = entry.request.clone();
        assert!(entry.exact_replay(&original).is_ok());
        for changed in [
            ChatRequest {
                text: "Exact prompt ".into(),
                ..original.clone()
            },
            ChatRequest {
                profile: FixtureProfile::CurrentResume,
                ..original.clone()
            },
            ChatRequest {
                model: FixtureModel::Baseline,
                ..original
            },
        ] {
            assert!(matches!(
                entry.exact_replay(&changed),
                Err(Failure::Store(StoreError::Conflict))
            ));
        }
    }

    #[test]
    fn accepted_commit_cannot_report_stopped_on_fast_or_repeated_stop() {
        let (mut entry, _) = entry();
        assert!(entry.begin_commit(true));
        assert_eq!(entry.phase, Phase::Committing);
        entry.stop();
        assert_eq!(entry.phase, Phase::Committing);
        entry.end_commit(Some(ChatTurn {
            ordinal: 1,
            command_id: Uuid::new_v4().to_string(),
            text: "Exact prompt".into(),
            reply: "Complete reply".into(),
            profile: FixtureProfile::default(),
            model: FixtureModel::default(),
        }));
        entry.stop();
        assert_eq!(entry.phase, Phase::Completed);
        assert_eq!(entry.text, "Complete reply");
        assert_eq!(entry.turn.unwrap().ordinal, 1);
    }

    #[test]
    fn outcome_and_commit_failure_have_no_result_or_partial_output() {
        let (mut run_fail, _) = entry();
        assert!(!run_fail.begin_commit(false));
        assert_eq!(run_fail.phase, Phase::Failed);
        assert!(run_fail.text.is_empty());
        assert!(run_fail.turn.is_none());
        let (mut commit_fail, _) = entry();
        assert!(commit_fail.begin_commit(true));
        commit_fail.end_commit(None);
        assert_eq!(commit_fail.phase, Phase::Failed);
        assert!(commit_fail.text.is_empty());
        assert!(commit_fail.turn.is_none());
    }
}
