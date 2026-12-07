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
use tokio::time::Instant;
use uuid::{Uuid, Variant, Version};

use super::{
    ActiveThreads, BrowserAuth, Failure, MAX_BODY_TIME, MAX_CHAT_BODY, MAX_TURN_REPLY,
    MAX_TURN_TIME, PendingTurn, authorize_chat, authorize_generated, no_store, project_run_owner,
};
use crate::{
    acp_transport::{PlanContent, PlanIdentity, PlanStepStatus, PlanUpdate, PromptStopReason},
    fixture_acp_peer::{
        FixtureMode, FixtureModel, FixtureProfile, run_project_fixture_permission_turn,
        run_project_fixture_plan_turn, run_project_fixture_turn,
    },
    native_project_store::{ChatPreparation, ChatRequest, ChatTurn, ProjectStore, StoreError},
    services::orch_engine::project_preview::{
        PreviewActor, PreviewActorStatus, PreviewError, PreviewFinish,
    },
};

#[path = "project_runs/permission.rs"]
mod permission;

const MAX_ACTIVE: usize = 4;
const MAX_ANSWER_BODY: usize = 128;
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

#[derive(Serialize)]
struct Plan {
    revision: u64,
    steps: Vec<PlanStep>,
}

#[derive(Serialize)]
struct PlanStep {
    text: String,
    status: &'static str,
}

impl Plan {
    fn from_fixture(profile: FixtureProfile, update: PlanUpdate) -> Option<Self> {
        let identity_matches = match update.identity {
            PlanIdentity::Legacy => profile == FixtureProfile::LegacyLoad,
            PlanIdentity::Native(id) => {
                profile != FixtureProfile::LegacyLoad && id == "fixture-project-plan"
            }
        };
        let PlanContent::Items(items) = update.content else {
            return None;
        };
        if !identity_matches || items.is_empty() || items.len() > 8 {
            return None;
        }
        let mut remaining = 1024usize;
        let mut steps = Vec::with_capacity(items.len());
        for item in items {
            let text = item.step;
            if text.is_empty()
                || text.len() > 256
                || text.trim() != text
                || text.chars().any(|ch| {
                    ch.is_control()
                        || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                })
            {
                return None;
            }
            remaining = remaining.checked_sub(text.len())?;
            let status = match item.status {
                PlanStepStatus::Pending => "pending",
                PlanStepStatus::InProgress => "running",
                PlanStepStatus::Completed => "completed",
                PlanStepStatus::Cancelled => return None,
            };
            steps.push(PlanStep { text, status });
        }
        Some(Self { revision: 1, steps })
    }
}

struct Entry {
    request: ChatRequest,
    permission_mode: bool,
    plan_mode: bool,
    plan: Option<Plan>,
    permission: Option<permission::Pending>,
    phase: Phase,
    text: String,
    turn: Option<ChatTurn>,
    cancel: Option<oneshot::Sender<()>>,
}

impl Entry {
    fn completed(request: ChatRequest, turn: ChatTurn) -> Self {
        Self {
            request,
            permission_mode: false,
            plan_mode: false,
            plan: None,
            permission: None,
            phase: Phase::Completed,
            text: turn.reply.clone(),
            turn: Some(turn),
            cancel: None,
        }
    }

    fn response(&self, include_running_plan: bool) -> Response {
        #[derive(Serialize)]
        struct Snapshot<'a> {
            phase: Phase,
            text: &'a str,
            turn: Option<&'a ChatTurn>,
            #[serde(skip_serializing_if = "Option::is_none")]
            permission: Option<permission::Snapshot<'a>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            plan: Option<&'a Plan>,
        }
        no_store(Json(Snapshot {
            phase: self.phase,
            text: &self.text,
            turn: self.turn.as_ref(),
            permission: self
                .permission
                .as_ref()
                .and_then(|pending| pending.snapshot(Instant::now())),
            plan: self
                .plan
                .as_ref()
                .filter(|_| include_running_plan && self.phase == Phase::Running),
        }))
    }

    fn exact_replay(
        &self,
        request: &ChatRequest,
        permission_mode: bool,
        plan_mode: bool,
    ) -> Result<Response, Failure> {
        if &self.request != request
            || self.permission_mode != permission_mode
            || (self.phase != Phase::Completed && self.plan_mode != plan_mode)
        {
            return Err(Failure::Store(StoreError::Conflict));
        }
        Ok(self.response(false))
    }

    fn stop(&mut self) {
        if self.phase == Phase::Running {
            self.phase = Phase::Stopping;
            self.permission = None;
            self.plan = None;
            if let Some(cancel) = self.cancel.take() {
                let _ = cancel.send(());
            }
        }
    }

    fn terminal_without_turn(&mut self, phase: Phase) {
        self.phase = phase;
        self.plan = None;
        self.text.clear();
        self.cancel = None;
    }

    fn begin_commit(&mut self, success: bool) -> bool {
        self.permission = None;
        self.plan = None;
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
        .route(
            "/api/native-projects/threads/{thread_id}/runs/{command_id}/permission",
            post(answer),
        )
}

pub(super) fn generated_routes() -> Router<BrowserAuth> {
    Router::new()
        .route(
            "/api/native-projects/threads/{thread_id}/runs",
            post(generated_start),
        )
        .route(
            "/api/native-projects/threads/{thread_id}/runs/{command_id}",
            get(generated_status),
        )
        .route(
            "/api/native-projects/threads/{thread_id}/runs/{command_id}/stop",
            post(generated_stop),
        )
}

fn generated_id(value: &str) -> Result<Uuid, Failure> {
    if !canonical_uuid(value) {
        return Err(Failure::Invalid);
    }
    Uuid::try_parse(value).map_err(|_| Failure::Invalid)
}

fn generated_lookup_error(error: PreviewError) -> Failure {
    match error {
        // All identifiers handed to actor reads are already canonical v4.
        PreviewError::Invalid => Failure::Store(StoreError::NotFound),
        PreviewError::Conflict => Failure::Store(StoreError::Conflict),
        PreviewError::State => Failure::Busy,
    }
}

async fn generated_response(
    actor: &PreviewActor,
    thread: Uuid,
    command: Uuid,
    status: PreviewActorStatus,
    provisional: Option<String>,
    plan: Option<serde_json::Value>,
) -> Result<Response, Failure> {
    #[derive(Serialize)]
    struct Snapshot<'a> {
        phase: Phase,
        text: &'a str,
        turn: Option<&'a ChatTurn>,
        #[serde(skip_serializing_if = "Option::is_none")]
        plan: Option<serde_json::Value>,
    }

    let (phase, turn) = match status {
        PreviewActorStatus::Missing => return Err(Failure::Store(StoreError::NotFound)),
        PreviewActorStatus::Running => (Phase::Running, None),
        PreviewActorStatus::Interrupted => (Phase::Stopped, None),
        PreviewActorStatus::Failed => (Phase::Failed, None),
        PreviewActorStatus::Completed { reply, .. } => {
            // Read the exact completed row and its dense ordinal from the
            // actor's durable history, even when an earlier run was stopped.
            let command_id = command.to_string();
            let turn = actor
                .history(thread, None)
                .await
                .map_err(generated_lookup_error)?
                .turns
                .into_iter()
                .find(|turn| turn.command_id == command_id && turn.reply == reply)
                .ok_or(Failure::Busy)?;
            (Phase::Completed, Some(turn))
        }
    };
    Ok(no_store(Json(Snapshot {
        phase,
        text: turn.as_ref().map_or_else(
            || {
                if matches!(phase, Phase::Running) {
                    provisional.as_deref().unwrap_or("")
                } else {
                    ""
                }
            },
            |turn| turn.reply.as_str(),
        ),
        turn: turn.as_ref(),
        plan: if matches!(phase, Phase::Running) {
            plan
        } else {
            None
        },
    })))
}

async fn generated_start(
    State(auth): State<BrowserAuth>,
    Extension(runs): Extension<Arc<Runs>>,
    Path(thread): Path<String>,
    request: Request,
) -> Response {
    respond(generated_start_inner(auth, runs, thread, request).await)
}

async fn generated_start_inner(
    auth: BrowserAuth,
    runs: Arc<Runs>,
    thread: String,
    request: Request,
) -> Result<Response, Failure> {
    let (generated, owner) = authorize_generated(&auth, request.headers())?;
    let _permit = runs
        .starts
        .clone()
        .try_acquire_owned()
        .map_err(|_| Failure::Busy)?;
    if request.uri().query().is_some() {
        return Err(Failure::Invalid);
    }
    let thread_id = generated_id(&thread)?;
    let headers = request.headers().clone();
    let input = chat_body(request).await?;
    // Keep the established desktop-safe literal domain before allocating
    // a generated turn, without consulting legacy storage.
    input.validate(&thread).map_err(Failure::Store)?;
    let thread = thread_id;
    let command = generated_id(&input.command_id)?;
    if input.profile != FixtureProfile::CurrentNew
        || input.model != FixtureModel::Alternate
        || input.mode != FixtureMode::Selected
    {
        return Err(Failure::Invalid);
    }

    let actor = &generated.actor;
    if authorize_generated(&auth, &headers)?.1 != owner {
        return Err(Failure::Unauthorized);
    }
    let response = match actor.send(thread, command, &input.text).await {
        Ok(status) => generated_response(actor, thread, command, status, None, None).await,
        Err(PreviewError::Invalid) => {
            // A read distinguishes a well-formed unknown thread from an
            // invalid prompt, without doing a second call on ordinary Send.
            match actor.first(thread).await {
                Ok(_) => Err(Failure::Invalid),
                Err(error) => Err(generated_lookup_error(error)),
            }
        }
        Err(error) => Err(generated_lookup_error(error)),
    };
    if authorize_generated(&auth, &headers)?.1 != owner {
        return Err(Failure::Unauthorized);
    }
    response
}

async fn generated_status(
    State(auth): State<BrowserAuth>,
    Extension(runs): Extension<Arc<Runs>>,
    Path((thread, command)): Path<(String, String)>,
    request: Request,
) -> Response {
    respond(generated_control(auth, runs, thread, command, request, false).await)
}

async fn generated_stop(
    State(auth): State<BrowserAuth>,
    Extension(runs): Extension<Arc<Runs>>,
    Path((thread, command)): Path<(String, String)>,
    request: Request,
) -> Response {
    respond(generated_control(auth, runs, thread, command, request, true).await)
}

async fn generated_control(
    auth: BrowserAuth,
    runs: Arc<Runs>,
    thread: String,
    command: String,
    request: Request,
    stop: bool,
) -> Result<Response, Failure> {
    let (generated, owner) = authorize_generated(&auth, request.headers())?;
    let _permit = runs
        .controls
        .clone()
        .try_acquire_owned()
        .map_err(|_| Failure::Busy)?;
    if request.uri().query().is_some() {
        return Err(Failure::Invalid);
    }
    let thread = generated_id(&thread)?;
    let command = generated_id(&command)?;
    let actor = &generated.actor;
    let headers = request.headers().clone();
    let status = if stop {
        empty_stop_body(request).await?;
        if authorize_generated(&auth, &headers)?.1 != owner {
            return Err(Failure::Unauthorized);
        }
        actor
            .settle(thread, command, PreviewFinish::Stop)
            .await
            .map(|status| (status, None, None))
    } else {
        actor.status_with_provisional(thread, command).await
    };
    let response = match status {
        Ok((status, provisional, plan)) => {
            generated_response(actor, thread, command, status, provisional, plan).await
        }
        Err(error) => Err(generated_lookup_error(error)),
    };
    if authorize_generated(&auth, &headers)?.1 != owner {
        return Err(Failure::Unauthorized);
    }
    response
}

pub(super) fn canonical_uuid(value: &str) -> bool {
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

async fn chat_body(mut request: Request) -> Result<ChatRequest, Failure> {
    DefaultBodyLimit::max(MAX_CHAT_BODY).apply(&mut request);
    match tokio::time::timeout(
        MAX_BODY_TIME,
        Json::<ChatRequest>::from_request(request, &()),
    )
    .await
    {
        Ok(Ok(Json(input))) => Ok(input),
        Ok(Err(error)) if error.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE => {
            Err(Failure::Oversize)
        }
        Ok(Err(_)) => Err(Failure::Invalid),
        Err(_) => Err(Failure::Timeout),
    }
}

async fn empty_stop_body(request: Request) -> Result<(), Failure> {
    match tokio::time::timeout(MAX_BODY_TIME, to_bytes(request.into_body(), 0)).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(_)) => Err(Failure::Invalid),
        Err(_) => Err(Failure::Timeout),
    }
}

async fn start_inner(
    auth: BrowserAuth,
    runs: Arc<Runs>,
    threads: Arc<ActiveThreads>,
    thread: String,
    request: Request,
) -> Result<Response, Failure> {
    let (store, permit) = authorize_chat(&auth, request.headers(), true, runs.starts.clone())?;
    let owner = project_run_owner(&auth, request.headers())?;
    let (permission_mode, plan_mode) = match request.uri().query() {
        None => (false, false),
        Some("permission=fixture") => (true, false),
        Some("plan=fixture") => (false, true),
        Some(_) => return Err(Failure::Invalid),
    };
    if !canonical_uuid(&thread) {
        return Err(Failure::Invalid);
    }
    let input = chat_body(request).await?;
    if permission_mode
        && (input.profile != FixtureProfile::CurrentNew || input.mode != FixtureMode::Selected)
    {
        return Err(Failure::Invalid);
    }
    let key = make_key(owner, thread, input.command_id.clone())?;
    if let Some(entry) = runs.entries()?.get(&key) {
        return entry.exact_replay(&input, permission_mode, plan_mode);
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
        return entry.exact_replay(&input, permission_mode, plan_mode);
    }
    let generation = match prepared.map_err(Failure::Store)? {
        ChatPreparation::Replay(_) if permission_mode => {
            // Approval and its one-shot identifier are never recovered from SQLite.
            return Err(Failure::Store(StoreError::Conflict));
        }
        ChatPreparation::Replay(turn) => {
            let completed = Entry::completed(input, turn);
            let response = completed.response(false);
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
        permission_mode,
        plan_mode,
        plan: None,
        permission: None,
        phase: Phase::Running,
        text: String::new(),
        turn: None,
        cancel: Some(cancel),
    };
    let response = entry.response(false);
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
    let (permission_mode, plan_mode) = {
        let Ok(entries) = runs.entries() else {
            return;
        };
        let Some(entry) = entries.get(&key) else {
            return;
        };
        (entry.permission_mode, entry.plan_mode)
    };
    let mut emit = |chunk: &str| {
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
    };
    let mut emit_plan = |update| {
        if let Some(plan) = Plan::from_fixture(input.profile, update)
            && let Ok(mut entries) = runs.entries()
            && let Some(entry) = entries.get_mut(&key)
            && entry.phase == Phase::Running
            && entry.plan_mode
            && entry.plan.is_none()
        {
            entry.plan = Some(plan);
        }
    };
    let outcome = if permission_mode {
        tokio::time::timeout(
            permission::RUN_TIMEOUT,
            run_project_fixture_permission_turn(
                input.profile,
                input.model,
                &input.text,
                cancel,
                &mut emit,
                permission::wait(&runs, &key),
            ),
        )
        .await
    } else if plan_mode {
        tokio::time::timeout(
            MAX_TURN_TIME,
            run_project_fixture_plan_turn(
                input.profile,
                input.model,
                input.mode,
                &input.text,
                cancel,
                &mut emit,
                &mut emit_plan,
            ),
        )
        .await
    } else {
        tokio::time::timeout(
            MAX_TURN_TIME,
            run_project_fixture_turn(
                input.profile,
                input.model,
                input.mode,
                &input.text,
                cancel,
                &mut emit,
            ),
        )
        .await
    };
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
        empty_stop_body(request).await?;
    }
    {
        let mut entries = runs.entries()?;
        if let Some(entry) = entries.get_mut(&key) {
            if stop {
                entry.stop();
            } else if let Some(pending) = entry.permission.as_mut() {
                pending.refresh(Instant::now());
            }
            return Ok(entry.response(!stop));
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
        mode: turn.mode,
    };
    Ok(Entry::completed(input, turn).response(false))
}

async fn answer(
    State(auth): State<BrowserAuth>,
    Extension(runs): Extension<Arc<Runs>>,
    Path((thread, command)): Path<(String, String)>,
    request: Request,
) -> Response {
    respond(answer_inner(auth, runs, thread, command, request).await)
}

async fn answer_inner(
    auth: BrowserAuth,
    runs: Arc<Runs>,
    thread: String,
    command: String,
    mut request: Request,
) -> Result<Response, Failure> {
    let (_, _permit) = authorize_chat(&auth, request.headers(), true, runs.controls.clone())?;
    if request.uri().query().is_some() || !canonical_uuid(&thread) || !canonical_uuid(&command) {
        return Err(Failure::Invalid);
    }
    let headers = request.headers().clone();
    DefaultBodyLimit::max(MAX_ANSWER_BODY).apply(&mut request);
    let answer = match tokio::time::timeout(
        MAX_BODY_TIME,
        Json::<permission::Answer>::from_request(request, &()),
    )
    .await
    {
        Ok(Ok(Json(answer))) => answer,
        Ok(Err(error)) if error.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE => {
            return Err(Failure::Oversize);
        }
        Ok(Err(_)) => return Err(Failure::Invalid),
        Err(_) => return Err(Failure::Timeout),
    };
    // Recheck the cookie after consuming the bounded body. Even a request
    // started with a valid cookie cannot use it after expiry.
    let key = make_key(project_run_owner(&auth, &headers)?, thread, command)?;
    let mut entries = runs.entries()?;
    let entry = entries
        .get_mut(&key)
        .ok_or(Failure::Store(StoreError::NotFound))?;
    if entry.phase != Phase::Running
        || !entry
            .permission
            .as_ref()
            .is_some_and(|pending| pending.accepts(&answer, Instant::now()))
    {
        return Err(Failure::Store(StoreError::Conflict));
    }
    entry
        .permission
        .take()
        .ok_or(Failure::Store(StoreError::Conflict))?
        .answer(answer)?;
    Ok(entry.response(false))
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
                permission_mode: false,
                plan_mode: false,
                plan: None,
                permission: None,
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
            mode: crate::fixture_acp_peer::FixtureMode::Selected,
        }
    }

    #[tokio::test]
    async fn generated_plan_is_only_in_running_status_not_start_replay_or_stop() {
        use crate::acp_transport::PlanEntry;
        let item = |text: &str| PlanEntry {
            step: text.into(),
            status: PlanStepStatus::InProgress,
        };
        let snapshot = |items| PlanUpdate {
            identity: PlanIdentity::Native("fixture-project-plan".into()),
            content: PlanContent::Items(items),
        };
        assert!(
            Plan::from_fixture(FixtureProfile::LegacyLoad, snapshot(vec![item("x")])).is_none()
        );
        for invalid in [
            vec![],
            vec![item(" "); 1],
            vec![item("\u{202e}bad")],
            vec![item(&"é".repeat(129))],
            vec![item(&"x".repeat(256)); 5],
            vec![item("x"); 9],
        ] {
            assert!(Plan::from_fixture(FixtureProfile::CurrentNew, snapshot(invalid)).is_none());
        }
        let fill =
            || Plan::from_fixture(FixtureProfile::CurrentNew, snapshot(vec![item("literal")]));
        let (mut entry, _) = entry();
        entry.plan_mode = true;
        entry.plan = fill();
        let get_plan = |response: Response| async {
            let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["plan"].clone()
        };
        assert_eq!(
            get_plan(entry.response(true)).await,
            serde_json::json!({
                "revision": 1,
                "steps": [{"text": "literal", "status": "running"}]
            })
        );
        assert_eq!(
            get_plan(entry.exact_replay(&entry.request, false, true).unwrap()).await,
            serde_json::Value::Null
        );
        assert!(matches!(
            entry.exact_replay(&entry.request, false, false),
            Err(Failure::Store(StoreError::Conflict))
        ));
        entry.stop();
        assert!(entry.plan.is_none());
        assert_eq!(
            get_plan(entry.response(true)).await,
            serde_json::Value::Null
        );

        let (mut committing, _) = self::entry();
        committing.plan = fill();
        assert!(committing.begin_commit(true));
        assert!(committing.plan.is_none());
        assert_eq!(
            get_plan(committing.response(true)).await,
            serde_json::Value::Null
        );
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
        assert!(entry.exact_replay(&original, false, false).is_ok());
        assert!(matches!(
            entry.exact_replay(&original, true, false),
            Err(Failure::Store(StoreError::Conflict))
        ));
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
                entry.exact_replay(&changed, false, false),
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
            mode: crate::fixture_acp_peer::FixtureMode::Selected,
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
