//! Test-only ACP chat adapter for the native composer. It cannot spawn a
//! subprocess, access provider configuration, or mutate original chat state.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header::ORIGIN},
    response::Response,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{BrowserAuth, authenticated_session, denied, no_store, unique_header};
use crate::{acp_transport::PromptStopReason, fixture_acp_peer::run_fixture_turn};

const MAX_TURNS: usize = 32;
const MAX_OUTPUT: usize = 16 * 1024;
const MAX_PROMPT: usize = 512;
const DEADLINE: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Running,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Clone, Serialize)]
struct Snapshot {
    id: String,
    text: String,
    status: Phase,
}

struct Entry {
    owner: Uuid,
    prompt: String,
    snapshot: Snapshot,
    cancel: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
pub(super) struct Turns(Mutex<HashMap<String, Entry>>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    id: String,
    text: String,
}

impl Input {
    fn valid(&self) -> bool {
        valid_id(&self.id) && self.text.len() <= MAX_PROMPT && !self.text.trim().is_empty()
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl BrowserAuth {
    pub fn with_test_acp_chat(mut self) -> std::io::Result<Self> {
        if !self
            .test_thread
            .as_ref()
            .is_some_and(|store| store.writable)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "ACP test chat requires a writable thread fixture",
            ));
        }
        self.test_acp_chat = Some(Arc::new(Turns::default()));
        Ok(self)
    }
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/native-test/acp-turns", get(enabled).post(start))
        .route("/api/native-test/acp-turns/{id}", get(read))
        .route("/api/native-test/acp-turns/{id}/cancel", post(cancel))
        // Preserve the global small default for all unrelated routes.
        .layer(DefaultBodyLimit::max(4096))
}

fn access(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    write: bool,
) -> Result<(Uuid, Arc<Turns>), StatusCode> {
    if !auth.local_request(headers)
        || (write && unique_header(headers, ORIGIN) != Some(Some(&auth.shared.origin)))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let turns = auth.test_acp_chat.clone().ok_or(StatusCode::NOT_FOUND)?;
    let guard = auth
        .shared
        .state
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let session = authenticated_session(&guard, headers, &auth.shared.cookie_name, Instant::now())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !session.fixture_operate {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok((session.id, turns))
}

fn reject(status: StatusCode) -> Response {
    if status == StatusCode::UNAUTHORIZED {
        return denied();
    }
    let code = match status {
        StatusCode::BAD_REQUEST => "invalid_acp_turn",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::CONFLICT => "turn_conflict",
        StatusCode::PAYLOAD_TOO_LARGE => "request_too_large",
        StatusCode::TOO_MANY_REQUESTS => "turn_limit",
        _ => "unavailable",
    };
    no_store((status, Json(json!({"code": code}))))
}

async fn enabled(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    match access(&auth, &headers, false) {
        Ok(_) => no_store(Json(json!({"enabled": true}))),
        Err(error) => reject(error),
    }
}

fn begin(
    turns: &Turns,
    owner: Uuid,
    input: &Input,
) -> Result<(Snapshot, Option<oneshot::Receiver<()>>), StatusCode> {
    let mut entries = turns
        .0
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if let Some(previous) = entries.get(&input.id) {
        if previous.owner != owner {
            return Err(StatusCode::NOT_FOUND);
        }
        if previous.prompt != input.text {
            return Err(StatusCode::CONFLICT);
        }
        return Ok((previous.snapshot.clone(), None));
    }
    if entries
        .values()
        .any(|entry| entry.snapshot.status == Phase::Running)
    {
        return Err(StatusCode::CONFLICT);
    }
    if entries.len() >= MAX_TURNS {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let (cancel, signal) = oneshot::channel();
    let snapshot = Snapshot {
        id: input.id.clone(),
        status: Phase::Running,
        text: String::new(),
    };
    entries.insert(
        input.id.clone(),
        Entry {
            owner,
            prompt: input.text.clone(),
            snapshot: snapshot.clone(),
            cancel: Some(cancel),
        },
    );
    Ok((snapshot, Some(signal)))
}

async fn start(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    input: Result<Json<Input>, JsonRejection>,
) -> Response {
    let (owner, turns) = match access(&auth, &headers, true) {
        Ok(access) => access,
        Err(error) => return reject(error),
    };
    let input = match input {
        Ok(Json(input)) if input.valid() => input,
        Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return reject(StatusCode::PAYLOAD_TOO_LARGE);
        }
        _ => return reject(StatusCode::BAD_REQUEST),
    };
    match begin(&turns, owner, &input) {
        Ok((snapshot, signal)) => {
            if let Some(signal) = signal {
                tokio::spawn(drive(turns, input, signal));
            }
            no_store((StatusCode::ACCEPTED, Json(snapshot)))
        }
        Err(error) => reject(error),
    }
}

async fn drive(turns: Arc<Turns>, input: Input, signal: oneshot::Receiver<()>) {
    let id = input.id;
    let mut overflow = false;
    let result = tokio::time::timeout(
        DEADLINE,
        run_fixture_turn(
            &input.text,
            async {
                if signal.await.is_err() {
                    std::future::pending::<()>().await;
                }
            },
            |chunk| {
                if let Ok(mut entries) = turns.0.lock()
                    && let Some(entry) = entries.get_mut(&id)
                    && entry.snapshot.status == Phase::Running
                {
                    if entry.snapshot.text.len() + chunk.len() <= MAX_OUTPUT {
                        entry.snapshot.text.push_str(chunk);
                    } else {
                        overflow = true;
                    }
                }
            },
        ),
    )
    .await;
    if let Ok(mut entries) = turns.0.lock()
        && let Some(entry) = entries.get_mut(&id)
    {
        entry.cancel = None;
        entry.snapshot.status = match (overflow, result) {
            (false, Ok(Ok(PromptStopReason::EndTurn))) => Phase::Completed,
            (false, Ok(Ok(PromptStopReason::Cancelled))) => Phase::Cancelled,
            _ => Phase::Failed,
        };
    }
}

fn lookup(turns: &Turns, owner: Uuid, id: &str, stop: bool) -> Result<Snapshot, StatusCode> {
    if !valid_id(id) {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut entries = turns
        .0
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let entry = entries
        .get_mut(id)
        .filter(|entry| entry.owner == owner)
        .ok_or(StatusCode::NOT_FOUND)?;
    if stop && let Some(signal) = entry.cancel.take() {
        let _ = signal.send(());
    }
    Ok(entry.snapshot.clone())
}

async fn read(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    match access(&auth, &headers, false)
        .and_then(|(owner, turns)| lookup(&turns, owner, &id, false))
    {
        Ok(snapshot) => no_store(Json(snapshot)),
        Err(error) => reject(error),
    }
}

async fn cancel(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    match access(&auth, &headers, true).and_then(|(owner, turns)| lookup(&turns, owner, &id, true))
    {
        Ok(snapshot) => no_store((StatusCode::ACCEPTED, Json(snapshot))),
        Err(error) => reject(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(id: impl Into<String>, text: &str) -> Input {
        Input {
            id: id.into(),
            text: text.into(),
        }
    }

    #[test]
    fn only_one_turn_per_fixture_and_retries_do_not_replace_its_signal() {
        let store = Turns::default();
        let owner = Uuid::new_v4();
        let first = input("same", "hello");
        let (_, signal) = begin(&store, owner, &first).unwrap();
        let mut signal = signal.unwrap();
        let (_, duplicate) = begin(&store, owner, &first).unwrap();
        assert!(duplicate.is_none());
        assert!(matches!(
            begin(&store, owner, &input("same", "other")),
            Err(StatusCode::CONFLICT)
        ));
        assert!(matches!(
            begin(&store, owner, &input("different", "hello")),
            Err(StatusCode::CONFLICT)
        ));
        assert!(matches!(
            lookup(&store, Uuid::new_v4(), "same", true),
            Err(StatusCode::NOT_FOUND)
        ));
        assert!(signal.try_recv().is_err());
        assert!(lookup(&store, owner, "same", true).is_ok());
        assert_eq!(signal.try_recv(), Ok(()));
        assert!(lookup(&store, owner, "same", true).is_ok());
    }

    #[test]
    fn fixture_never_grows_past_its_bounded_record_count() {
        let store = Turns::default();
        let owner = Uuid::new_v4();
        for index in 0..MAX_TURNS {
            let key = format!("turn-{index}");
            let (_, signal) = begin(&store, owner, &input(&key, "hello")).unwrap();
            drop(signal);
            let mut entries = store.0.lock().unwrap();
            entries.get_mut(&key).unwrap().snapshot.status = Phase::Completed;
        }
        assert!(matches!(
            begin(&store, owner, &input("over-limit", "hello")),
            Err(StatusCode::TOO_MANY_REQUESTS)
        ));
        assert!(
            begin(&store, owner, &input("turn-0", "hello"))
                .unwrap()
                .1
                .is_none()
        );
        assert!(!input("../invalid", "hello").valid());
        assert!(!input("turn", &"🙂".repeat(129)).valid());
    }
}
