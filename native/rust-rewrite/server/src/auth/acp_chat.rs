//! Test-only ACP chat adapter for the native composer. It cannot spawn a
//! subprocess, access provider configuration, or mutate original chat state.
//! Completed synthetic turns live in the existing separate fixture database.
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

use super::{
    BrowserAuth, authenticated_session, denied, no_store, thread_fixture::FixtureStore,
    unique_header,
};
use crate::{
    acp_transport::PromptStopReason,
    fixture_acp_peer::{FixtureModel, FixtureProfile, run_fixture_model},
};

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

#[derive(Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum IncompleteReason {
    Refusal,
    MaxTokens,
    MaxTurnRequests,
}

#[derive(Clone, Serialize)]
struct Snapshot {
    id: String,
    text: String,
    status: Phase,
    #[serde(rename = "stopReason", skip_serializing_if = "Option::is_none")]
    stop_reason: Option<IncompleteReason>,
}

struct Entry {
    owner: Uuid,
    prompt: String,
    snapshot: Snapshot,
    cancel: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
pub(super) struct Turns(Mutex<HashMap<String, Entry>>);

type Access = (Uuid, Arc<Turns>, Arc<FixtureStore>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    id: String,
    text: String,
    #[serde(default)]
    profile: FixtureProfile,
    #[serde(default)]
    model: FixtureModel,
}

impl Input {
    fn valid(&self) -> bool {
        valid_id(&self.id)
            && choice_matches_id(self.profile, self.model, &self.id)
            && self.text.len() <= MAX_PROMPT
            && !self.text.trim().is_empty()
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

// Make the test profile and explicit model part of the stable turn ID. This prevents a retry
// from switching protocol paths when the persisted receipt survives a restart,
// without modifying the pinned transcript or the old default ID format.
fn choice_matches_id(profile: FixtureProfile, model: FixtureModel, id: &str) -> bool {
    // An older Alternate ID remains valid unless its prefix belongs to the
    // explicit Baseline namespace. Deliberately reserve that namespace now.
    if model == FixtureModel::Alternate && id.starts_with(FixtureModel::Baseline.id_prefix()) {
        return false;
    }
    let Some(id) = id.strip_prefix(model.id_prefix()) else {
        return false;
    };
    match profile {
        FixtureProfile::CurrentNew if model == FixtureModel::Alternate => {
            !id.starts_with("legacy-load--") && !id.starts_with("current-resume--")
        }
        _ => id.strip_prefix(profile.id_prefix()).is_some_and(|suffix| {
            Uuid::parse_str(suffix).is_ok_and(|uuid| {
                uuid.get_version_num() == 4 && uuid.hyphenated().to_string() == suffix
            })
        }),
    }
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

fn access(auth: &BrowserAuth, headers: &HeaderMap, write: bool) -> Result<Access, StatusCode> {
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
    Ok((
        session.id,
        turns,
        auth.test_thread.clone().ok_or(StatusCode::NOT_FOUND)?,
    ))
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
        stop_reason: None,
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
    let (owner, turns, store) = match access(&auth, &headers, true) {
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
    match read_saved(store.clone(), &input.id).await {
        Ok(Some((prompt, _))) if prompt != input.text => return reject(StatusCode::CONFLICT),
        Ok(Some((_, snapshot))) => return no_store((StatusCode::ACCEPTED, Json(snapshot))),
        Ok(None) => {}
        Err(error) => return reject(error),
    }
    match begin(&turns, owner, &input) {
        Ok((snapshot, signal)) => {
            if let Some(signal) = signal {
                tokio::spawn(drive(turns, store, input, signal));
            }
            no_store((StatusCode::ACCEPTED, Json(snapshot)))
        }
        Err(error) => reject(error),
    }
}

async fn drive(
    turns: Arc<Turns>,
    store: Arc<FixtureStore>,
    input: Input,
    signal: oneshot::Receiver<()>,
) {
    let id = &input.id;
    let mut overflow = false;
    let result = tokio::time::timeout(
        DEADLINE,
        run_fixture_model(
            input.profile,
            input.model,
            &input.text,
            async {
                if signal.await.is_err() {
                    std::future::pending::<()>().await;
                }
            },
            |chunk| {
                if let Ok(mut entries) = turns.0.lock()
                    && let Some(entry) = entries.get_mut(id)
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
    // Deadline/transport failures and too much output are generic failures.
    let stop = if overflow {
        None
    } else {
        result.ok().and_then(Result::ok)
    };
    settle(&turns, store, input, stop).await;
}

async fn settle(
    turns: &Turns,
    store: Arc<FixtureStore>,
    input: Input,
    stop: Option<PromptStopReason>,
) {
    let id = input.id;
    let (status, stop_reason) = match stop {
        Some(PromptStopReason::EndTurn) => {
            let reply = turns
                .0
                .lock()
                .ok()
                .and_then(|entries| entries.get(&id).map(|entry| entry.snapshot.text.clone()));
            let status = match reply {
                Some(reply) => {
                    if commit(store, id.clone(), input.text, reply).await {
                        Phase::Completed
                    } else {
                        Phase::Failed
                    }
                }
                None => Phase::Failed,
            };
            (status, None)
        }
        Some(PromptStopReason::Cancelled) => (Phase::Cancelled, None),
        Some(PromptStopReason::Refusal) => (Phase::Failed, Some(IncompleteReason::Refusal)),
        Some(PromptStopReason::MaxTokens) => (Phase::Failed, Some(IncompleteReason::MaxTokens)),
        Some(PromptStopReason::MaxTurnRequests) => {
            (Phase::Failed, Some(IncompleteReason::MaxTurnRequests))
        }
        Some(PromptStopReason::Other) | None => (Phase::Failed, None),
    };
    if let Ok(mut entries) = turns.0.lock()
        && let Some(entry) = entries.get_mut(&id)
    {
        entry.cancel = None;
        entry.snapshot.status = status;
        entry.snapshot.stop_reason = stop_reason;
    }
}

async fn commit(store: Arc<FixtureStore>, id: String, prompt: String, reply: String) -> bool {
    tokio::task::spawn_blocking(move || store.append_acp_completed(&id, &prompt, &reply).is_ok())
        .await
        .unwrap_or(false)
}

async fn read_saved(
    store: Arc<FixtureStore>,
    id: &str,
) -> Result<Option<(String, Snapshot)>, StatusCode> {
    if !valid_id(id) {
        return Ok(None);
    }
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        store
            .read_acp_completed(&id)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
            .map(|value| {
                value.map(|(prompt, text)| {
                    (
                        prompt,
                        Snapshot {
                            id,
                            text,
                            status: Phase::Completed,
                            stop_reason: None,
                        },
                    )
                })
            })
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

async fn lookup_or_saved(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    id: &str,
    stop: bool,
) -> Result<Snapshot, StatusCode> {
    let (owner, turns, store) = access(auth, headers, stop)?;
    match lookup(&turns, owner, id, stop) {
        // A restart removes transient state but preserves successful turns
        // within this same authenticated disposable thread environment.
        Err(StatusCode::NOT_FOUND) => read_saved(store, id)
            .await?
            .map(|(_, snapshot)| snapshot)
            .ok_or(StatusCode::NOT_FOUND),
        result => result,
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
    match lookup_or_saved(&auth, &headers, &id, false).await {
        Ok(snapshot) => no_store(Json(snapshot)),
        Err(error) => reject(error),
    }
}

async fn cancel(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    match lookup_or_saved(&auth, &headers, &id, true).await {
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
            profile: FixtureProfile::CurrentNew,
            model: FixtureModel::Alternate,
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
    fn baseline_turn_id_binds_model_and_profile_before_receipt_lookup() {
        let uuid = "b1e7398b-5c6f-4662-ac13-2beb4d8858d2";
        for profile in [
            FixtureProfile::CurrentNew,
            FixtureProfile::LegacyLoad,
            FixtureProfile::CurrentResume,
        ] {
            let id = format!("baseline--{}{uuid}", profile.id_prefix());
            let mut chosen = input(&id, "hello");
            chosen.profile = profile;
            chosen.model = FixtureModel::Baseline;
            assert!(chosen.valid());
            chosen.model = FixtureModel::Alternate;
            assert!(!chosen.valid());
            assert!(!choice_matches_id(
                profile,
                FixtureModel::Baseline,
                &format!("baseline--{}invalid", profile.id_prefix())
            ));
        }
        assert!(
            serde_json::from_str::<Input>(
                r#"{"id":"legacy","text":"hello","model":"external-model"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_mismatched_fixture_profiles_without_changing_default_ids() {
        let id = "legacy-load--b1e7398b-5c6f-4662-ac13-2beb4d8858d2";
        assert!(choice_matches_id(
            FixtureProfile::LegacyLoad,
            FixtureModel::Alternate,
            id
        ));
        assert!(!choice_matches_id(
            FixtureProfile::CurrentNew,
            FixtureModel::Alternate,
            id
        ));
        assert!(!choice_matches_id(
            FixtureProfile::CurrentResume,
            FixtureModel::Alternate,
            id
        ));
        assert!(!choice_matches_id(
            FixtureProfile::LegacyLoad,
            FixtureModel::Alternate,
            "legacy-load--invalid"
        ));
        assert!(choice_matches_id(
            FixtureProfile::CurrentNew,
            FixtureModel::Alternate,
            "fixture-stream"
        ));
        let input: Input = serde_json::from_str(r#"{"id":"legacy","text":"hello"}"#).unwrap();
        assert!(input.valid());
        assert!(
            serde_json::from_str::<Input>(
                r#"{"id":"legacy","text":"hello","profile":"external-agent"}"#
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn typed_incomplete_reasons_remain_transient_and_do_not_commit_partial_turns() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(FixtureStore::open(directory.path(), true).unwrap());
        let turns = Turns::default();
        let owner = Uuid::new_v4();
        for (id, reason, expected) in [
            ("refusal", Some(PromptStopReason::Refusal), Some("refusal")),
            (
                "tokens",
                Some(PromptStopReason::MaxTokens),
                Some("max_tokens"),
            ),
            (
                "requests",
                Some(PromptStopReason::MaxTurnRequests),
                Some("max_turn_requests"),
            ),
            ("unknown", Some(PromptStopReason::Other), None),
            ("transport_failure", None, None),
        ] {
            let input = input(id, "fixture");
            let (starting, signal) = begin(&turns, owner, &input).unwrap();
            assert!(signal.is_some());
            assert!(
                serde_json::to_value(starting)
                    .unwrap()
                    .get("stopReason")
                    .is_none()
            );
            {
                let mut entries = turns.0.lock().unwrap();
                entries.get_mut(id).unwrap().snapshot.text = "partial fixture text".into();
            }
            // No public input can select these outcomes. Inject them at the
            // same turn settlement used after the in-memory transport returns.
            settle(&turns, store.clone(), input, reason).await;
            let snapshot = lookup(&turns, owner, id, false).unwrap();
            let wire = serde_json::to_value(snapshot).unwrap();
            assert_eq!(wire["status"], "failed");
            assert_eq!(wire["text"], "partial fixture text");
            assert_eq!(
                wire.get("stopReason").and_then(|reason| reason.as_str()),
                expected
            );
            assert_eq!(wire.get("stopReason").is_some(), expected.is_some());
            assert!(store.read_acp_completed(id).unwrap().is_none());
        }

        assert!(
            serde_json::from_str::<Input>(
                r#"{"id":"forged","text":"fixture","stopReason":"refusal"}"#
            )
            .is_err()
        );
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
