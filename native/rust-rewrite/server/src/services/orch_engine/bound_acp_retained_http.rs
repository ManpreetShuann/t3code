//! Separate read-only native reopen for one retired-clean ACP artifact.
//! No caller-selected path, live owner, writer, peer, or default listener.

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use serde_json::Value;
use subtle::ConstantTimeEq;
use tokio::{sync::Semaphore, time::timeout};
use uuid::{Uuid, Variant, Version};

use super::{
    bound_acp_owned_store::{BoundAcpRetainedArtifact, SelectedRetiredArtifact},
    bound_acp_retained_snapshot::read_retained_bound_acp_completed_snapshot,
    bound_acp_selected_retained_snapshot::SelectedCompletedTranscript,
    ids::{CommandId, ProjectId, ThreadId},
};
use crate::services::orchestration::db::{StoreError, Stored};

const DEADLINE: Duration = Duration::from_secs(5);
const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 96 * 1024;
const MAX_SAFE_SEQUENCE: u64 = 9_007_199_254_740_991;

/// Sensitive, one-listener access delivered only through a trusted local
/// supervisor callback, never selected or returned by an incoming request.
pub struct BoundAcpRetainedAccess {
    pub origin: String,
    pub project: ProjectId,
    pub thread: ThreadId,
    pub command: CommandId,
    authorization: HeaderValue,
}

impl BoundAcpRetainedAccess {
    pub fn authorization(&self) -> &HeaderValue {
        &self.authorization
    }
}

// Each listener has exactly one fixed artifact and no alternate backend.
enum RetiredScope {
    Original(Box<BoundAcpRetainedArtifact>),
    Selected(Box<SelectedRetiredArtifact>),
    #[cfg(unix)]
    OriginalEventShell(Vec<u8>),
}

struct RetainedReadState {
    authority: String,
    origin: String,
    path: String,
    token: String,
    artifact: RetiredScope,
    project: ProjectId,
    thread: ThreadId,
    command: CommandId,
    reads: Arc<Semaphore>,
}

/// Return one private router for an already bound dedicated IPv4 loopback
/// listener. The artifact's lifetime is the supervisor/router's custody,
/// not persistence across supervisor exit. There are no other handlers.
pub fn provision_retained_bound_acp_readonly(
    bind: SocketAddr,
    artifact: BoundAcpRetainedArtifact,
    expected: CommandId,
    deliver: impl FnOnce(BoundAcpRetainedAccess) -> Stored<()>,
) -> Stored<Router> {
    require_bind(bind, &expected)?;
    require_ids(artifact.project(), artifact.thread())?;
    let initial =
        read_retained_bound_acp_completed_snapshot(&artifact, &expected).map_err(|_| refused())?;
    minimized_body(&initial, artifact.project(), artifact.thread(), &expected)?;
    let project = artifact.project().clone();
    let thread = artifact.thread().clone();
    provision_readonly(
        bind,
        RetiredScope::Original(Box::new(artifact)),
        project,
        thread,
        expected,
        deliver,
    )
}

/// Explicit dedicated viewer for a cleanly retired selected native thread.
/// Access derives only from the exact completed saved transcript.
pub fn provision_selected_retained_readonly(
    bind: SocketAddr,
    artifact: SelectedRetiredArtifact,
    expected: CommandId,
    deliver: impl FnOnce(BoundAcpRetainedAccess) -> Stored<()>,
) -> Stored<Router> {
    require_bind(bind, &expected)?;
    let initial = artifact.read_completed(&expected).map_err(|_| refused())?;
    let project = initial.project_id.clone();
    let thread = initial.thread_id.clone();
    require_ids(&project, &thread)?;
    selected_body(initial, &project, &thread, &expected)?;
    provision_readonly(
        bind,
        RetiredScope::Selected(Box::new(artifact)),
        project,
        thread,
        expected,
        deliver,
    )
}

/// Serve only the sealed transcript from an exact generated Event Shell
/// reopen. This gets a distinct bearer and listener after writer shutdown;
/// it never accepts a database path, arbitrary DTO or provider handle.
#[cfg(unix)]
pub fn provision_reopened_event_shell_readonly(
    bind: SocketAddr,
    transcript: super::bound_acp_event_shell_reopen::EventShellReopenedTranscript,
    expected: CommandId,
    deliver: impl FnOnce(BoundAcpRetainedAccess) -> Stored<()>,
) -> Stored<Router> {
    require_bind(bind, &expected)?;
    let view = transcript.into_view();
    let project = view.project_id.clone();
    let thread = view.thread_id.clone();
    require_ids(&project, &thread)?;
    let body = selected_body(view, &project, &thread, &expected)?;
    provision_readonly(
        bind,
        RetiredScope::OriginalEventShell(body),
        project,
        thread,
        expected,
        deliver,
    )
}

fn require_bind(bind: SocketAddr, command: &CommandId) -> Stored<()> {
    if matches!(bind, SocketAddr::V4(addr) if *addr.ip() == Ipv4Addr::LOCALHOST && addr.port() != 0)
        && canonical_uuid(command.as_str())
    {
        Ok(())
    } else {
        Err(refused())
    }
}

fn require_ids(project: &ProjectId, thread: &ThreadId) -> Stored<()> {
    if [project.as_str(), thread.as_str()]
        .into_iter()
        .all(canonical_uuid)
    {
        Ok(())
    } else {
        Err(refused())
    }
}

fn provision_readonly(
    bind: SocketAddr,
    artifact: RetiredScope,
    project: ProjectId,
    thread: ThreadId,
    expected: CommandId,
    deliver: impl FnOnce(BoundAcpRetainedAccess) -> Stored<()>,
) -> Stored<Router> {
    let mut entropy = [0u8; 32];
    getrandom::fill(&mut entropy).map_err(|_| refused())?;
    let token = hex::encode(entropy);
    let mut authorization =
        HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| refused())?;
    authorization.set_sensitive(true);
    let authority = bind.to_string();
    let origin = format!("http://{authority}");
    let path = format!("/api/private-retained-acp/{}", thread.as_str());

    // The caller cannot publish this router until the handoff succeeds.
    deliver(BoundAcpRetainedAccess {
        origin: origin.clone(),
        project: project.clone(),
        thread: thread.clone(),
        command: expected.clone(),
        authorization,
    })
    .map_err(|_| refused())?;

    Ok(Router::new()
        .route(
            "/api/private-retained-acp/{thread}",
            get(read).fallback(read),
        )
        .with_state(Arc::new(RetainedReadState {
            authority,
            origin,
            path,
            token,
            artifact,
            project,
            thread,
            command: expected,
            reads: Arc::new(Semaphore::new(2)),
        })))
}

async fn read(State(state): State<Arc<RetainedReadState>>, request: Request) -> Response {
    if request.uri().query().is_some()
        || request.uri().scheme().is_some()
        || request.uri().authority().is_some()
        || !auth_headers(
            request.headers(),
            &state.authority,
            &state.origin,
            &state.token,
        )
    {
        return private(StatusCode::FORBIDDEN);
    }
    if request.method() != Method::GET {
        return private((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    if request.uri().path() != state.path {
        return private(StatusCode::NOT_FOUND);
    }
    match timeout(DEADLINE, to_bytes(request.into_body(), 0)).await {
        Ok(Ok(bytes)) if bytes.is_empty() => {}
        Ok(_) => return private(StatusCode::BAD_REQUEST),
        Err(_) => return private(StatusCode::REQUEST_TIMEOUT),
    }
    let Ok(permit) = state.reads.clone().try_acquire_owned() else {
        return private(StatusCode::SERVICE_UNAVAILABLE);
    };
    let result = timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            match &state.artifact {
                RetiredScope::Original(artifact) => {
                    let value =
                        read_retained_bound_acp_completed_snapshot(artifact, &state.command)?;
                    minimized_body(&value, &state.project, &state.thread, &state.command)
                }
                RetiredScope::Selected(artifact) => selected_body(
                    artifact.read_completed(&state.command)?,
                    &state.project,
                    &state.thread,
                    &state.command,
                ),
                #[cfg(unix)]
                RetiredScope::OriginalEventShell(body) => Ok(body.clone()),
            }
        }),
    )
    .await;
    match result {
        Ok(Ok(Ok(body))) => private(([(header::CONTENT_TYPE, "application/json")], body)),
        Ok(_) => private(StatusCode::CONFLICT),
        Err(_) => private(StatusCode::SERVICE_UNAVAILABLE),
    }
}

fn auth_headers(headers: &HeaderMap, authority: &str, origin: &str, token: &str) -> bool {
    unique_header(headers, header::HOST) == Some(authority)
        && unique_header(headers, header::ORIGIN) == Some(origin)
        && unique_header(headers, header::AUTHORIZATION)
            .and_then(|value| value.strip_prefix("Bearer "))
            .is_some_and(|value| {
                value.len() == 64 && bool::from(value.as_bytes().ct_eq(token.as_bytes()))
            })
}

fn unique_header(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let values = headers.get_all(name);
    let mut values = values.iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn private(body: impl IntoResponse) -> Response {
    let mut response = body.into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RetainedView {
    project_id: ProjectId,
    thread_id: ThreadId,
    command_id: CommandId,
    snapshot_sequence: u64,
    turns: [AuthoredTurn; 2],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuthoredTurn {
    role: &'static str,
    message_id: String,
    text: String,
}

fn minimized_body(
    value: &Value,
    project: &ProjectId,
    thread: &ThreadId,
    command: &CommandId,
) -> Stored<Vec<u8>> {
    encode_view(&minimize(value, project, thread, command)?)
}

fn selected_body(
    selected: SelectedCompletedTranscript,
    project: &ProjectId,
    thread: &ThreadId,
    command: &CommandId,
) -> Stored<Vec<u8>> {
    let user = selected.user_message_id.as_str();
    let assistant = selected.assistant_message_id.as_str();
    if &selected.project_id != project
        || &selected.thread_id != thread
        || &selected.command_id != command
        || !(1..=MAX_SAFE_SEQUENCE).contains(&selected.snapshot_sequence)
        || user == assistant
        || ![user, assistant]
            .into_iter()
            .all(|id| id.len() <= 512 && entity(id))
        || !displayable(&selected.prompt, 512)
        || !displayable(&selected.reply, MAX_TEXT_BYTES)
    {
        return Err(refused());
    }
    encode_view(&RetainedView {
        project_id: selected.project_id,
        thread_id: selected.thread_id,
        command_id: selected.command_id,
        snapshot_sequence: selected.snapshot_sequence,
        turns: [
            AuthoredTurn {
                role: "user",
                message_id: user.to_owned(),
                text: selected.prompt,
            },
            AuthoredTurn {
                role: "assistant",
                message_id: assistant.to_owned(),
                text: selected.reply,
            },
        ],
    })
}

fn encode_view(projection: &RetainedView) -> Stored<Vec<u8>> {
    let body = serde_json::to_vec(projection).map_err(|_| refused())?;
    (body.len() <= MAX_BODY_BYTES)
        .then_some(body)
        .ok_or_else(refused)
}

fn minimize(
    value: &Value,
    project: &ProjectId,
    thread: &ThreadId,
    command: &CommandId,
) -> Stored<RetainedView> {
    if !keys(
        value,
        &[
            "snapshotSequence",
            "projection",
            "historyCursor",
            "hasMoreHistory",
            "latestLocalTurnOrdinal",
        ],
    ) || value["historyCursor"] != Value::Null
        || value["hasMoreHistory"] != false
    {
        return Err(refused());
    }
    let projection = &value["projection"];
    if !keys(
        projection,
        &[
            "thread",
            "runs",
            "attempts",
            "nodes",
            "subagents",
            "providerSessions",
            "providerThreads",
            "providerTurns",
            "runtimeRequests",
            "messages",
            "plans",
            "turnItems",
            "checkpointScopes",
            "checkpoints",
            "contextHandoffs",
            "contextTransfers",
            "visibleTurnItems",
            "updatedAt",
        ],
    ) || projection["thread"]["id"].as_str() != Some(thread.as_str())
        || projection["thread"]["projectId"].as_str() != Some(project.as_str())
    {
        return Err(refused());
    }
    let sequence = value["snapshotSequence"]
        .as_u64()
        .filter(|n| (1..=MAX_SAFE_SEQUENCE).contains(n))
        .ok_or_else(refused)?;
    let [user, assistant] = pair(&projection["messages"])?;
    let [user_item, assistant_item] = pair(&projection["turnItems"])?;
    let [user_visible, assistant_visible] = pair(&projection["visibleTurnItems"])?;
    let user = authored(user, user_item, user_visible, "user", 0, thread)?;
    let assistant = authored(
        assistant,
        assistant_item,
        assistant_visible,
        "assistant",
        1,
        thread,
    )?;
    if user.message_id == assistant.message_id
        || user_item["ordinal"].as_u64() != Some(1)
        || assistant_item["ordinal"]
            .as_u64()
            .is_none_or(|n| !(2..=MAX_SAFE_SEQUENCE).contains(&n))
        || assistant_item["ordinal"] != value["latestLocalTurnOrdinal"]
        || user_item["runId"] != assistant_item["runId"]
    {
        return Err(refused());
    }
    Ok(RetainedView {
        project_id: project.clone(),
        thread_id: thread.clone(),
        command_id: command.clone(),
        snapshot_sequence: sequence,
        turns: [user, assistant],
    })
}

fn authored(
    message: &Value,
    item: &Value,
    visible: &Value,
    role: &'static str,
    position: u64,
    thread: &ThreadId,
) -> Stored<AuthoredTurn> {
    let message_id = message["id"]
        .as_str()
        .filter(|id| id.len() <= 512 && entity(id))
        .ok_or_else(refused)?;
    let limit = if role == "user" { 512 } else { MAX_TEXT_BYTES };
    let text = message["text"]
        .as_str()
        .filter(|text| displayable(text, limit))
        .ok_or_else(refused)?;
    let item_kind = if role == "user" {
        "user_message"
    } else {
        "assistant_message"
    };
    let item_id = item["id"]
        .as_str()
        .filter(|id| entity(id))
        .ok_or_else(refused)?;
    if message["role"] != role
        || message["streaming"] != false
        || item["type"] != item_kind
        || item["status"] != "completed"
        || item["messageId"].as_str() != Some(message_id)
        || item["text"].as_str() != Some(text)
        || [message, item].into_iter().any(|row| {
            row["threadId"].as_str() != Some(thread.as_str())
                || !row["attachments"].as_array().is_some_and(Vec::is_empty)
        })
        || message["runId"] != item["runId"]
        || message["nodeId"] != item["nodeId"]
        || !item["runId"].as_str().is_some_and(entity)
        || !item["nodeId"].as_str().is_some_and(entity)
        || !keys(
            visible,
            &[
                "position",
                "visibility",
                "sourceThreadId",
                "sourceItemId",
                "item",
            ],
        )
        || visible["position"].as_u64() != Some(position)
        || visible["visibility"] != "local"
        || visible["sourceThreadId"].as_str() != Some(thread.as_str())
        || visible["sourceItemId"].as_str() != Some(item_id)
        || &visible["item"] != item
    {
        return Err(refused());
    }
    Ok(AuthoredTurn {
        role,
        message_id: message_id.to_owned(),
        text: text.to_owned(),
    })
}

fn keys(value: &Value, wanted: &[&str]) -> bool {
    value.as_object().is_some_and(|fields| {
        fields.len() == wanted.len() && wanted.iter().all(|key| fields.contains_key(*key))
    })
}

fn pair(value: &Value) -> Stored<&[Value; 2]> {
    value
        .as_array()
        .and_then(|v| v.as_slice().try_into().ok())
        .ok_or_else(refused)
}

fn displayable(text: &str, limit: usize) -> bool {
    text.len() <= limit && !text.trim().is_empty() && text.chars().all(|ch| {
        (!ch.is_control() || matches!(ch, '\n' | '\t'))
            && !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn refused() -> StoreError {
    StoreError("retained native ACP read unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn exact() -> Value {
        let authored = |id, role, text| {
            json!({
                "id":id, "threadId":"thread", "runId":"run", "nodeId":"root",
                "role":role, "text":text, "attachments":[], "streaming":false,
            })
        };
        let item = |id, message, kind, ordinal, text| {
            json!({
                "id":id, "threadId":"thread", "runId":"run", "nodeId":"root",
                "type":kind, "ordinal":ordinal, "status":"completed", "messageId":message,
                "text":text, "attachments":[],
            })
        };
        let visible = |position, id, item: &Value| {
            json!({
                "position":position, "visibility":"local", "sourceThreadId":"thread",
                "sourceItemId":id, "item":item,
            })
        };
        let user = item("user-item", "user-id", "user_message", 1, "Original prompt");
        let assistant = item(
            "reply-item",
            "reply-id",
            "assistant_message",
            2,
            "Original reply",
        );
        json!({
            "snapshotSequence": 27, "historyCursor":null, "hasMoreHistory":false,
            "latestLocalTurnOrdinal":2,
            "projection": {
                "thread":{"id":"thread","projectId":"project","title":"Other transcript metadata"},
                "runs":[], "attempts":[], "nodes":[], "subagents":[],
                "providerSessions":[{"privateSession":"Not in the response"}],
                "providerThreads":[], "providerTurns":[], "runtimeRequests":[],
                "messages":[authored("user-id","user","Original prompt"),
                            authored("reply-id","assistant","Original reply")],
                "plans":[], "turnItems":[user,assistant], "checkpointScopes":[],
                "checkpoints":[], "contextHandoffs":[], "contextTransfers":[],
                "visibleTurnItems":[visible(0, "user-item", &user), visible(1, "reply-item", &assistant)],
                "updatedAt":"2026-12-07T22:53:00.000Z",
            },
        })
    }

    #[test]
    fn retained_projection_is_minimized_and_fail_closed() {
        let project = ProjectId::new("project");
        let thread = ThreadId::new("thread");
        let command = CommandId::new("command");
        let encode = |input: &Value| minimized_body(input, &project, &thread, &command);
        let snapshot = exact();
        assert_eq!(
            serde_json::from_slice::<Value>(&encode(&snapshot).unwrap()).unwrap(),
            json!({
                "projectId":"project", "threadId":"thread", "commandId":"command",
                "snapshotSequence":27,
                "turns":[
                    {"role":"user","messageId":"user-id","text":"Original prompt"},
                    {"role":"assistant","messageId":"reply-id","text":"Original reply"},
                ],
            })
        );
        let mut invalid = snapshot.clone();
        invalid["projection"]["thread"]["projectId"] = json!("sibling");
        assert!(encode(&invalid).is_err());
        let mut invalid = snapshot.clone();
        invalid["projection"]["visibleTurnItems"][1]["sourceItemId"] = json!("wrong-id");
        assert!(encode(&invalid).is_err());
        let mut invalid = snapshot.clone();
        invalid["projection"]["messages"][1]["streaming"] = json!(true);
        assert!(encode(&invalid).is_err());
        let mut invalid = snapshot;
        invalid["historyCursor"] = json!("not-a-complete-page");
        assert!(encode(&invalid).is_err());
    }

    #[test]
    fn exact_one_origin_and_bearer_required() {
        const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        const HOST: &str = "127.0.0.1:1984";
        const ORIGIN: &str = "http://127.0.0.1:1984";
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(HOST));
        headers.insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {TOKEN}")).unwrap(),
        );
        assert!(auth_headers(&headers, HOST, ORIGIN, TOKEN));
        headers.append(header::ORIGIN, HeaderValue::from_static(ORIGIN));
        assert!(!auth_headers(&headers, HOST, ORIGIN, TOKEN));
        headers.remove(header::ORIGIN);
        assert!(!auth_headers(&headers, HOST, ORIGIN, TOKEN));
        headers.insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer wrong"),
        );
        assert!(!auth_headers(&headers, HOST, ORIGIN, TOKEN));
    }
}
