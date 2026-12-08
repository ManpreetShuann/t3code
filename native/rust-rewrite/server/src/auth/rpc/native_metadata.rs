//! Narrow bridge for the original RPC framing, not full orchestration.

use std::{collections::BTreeMap, sync::Arc, time::Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::{Uuid, Variant, Version};

use super::dormant_projection::read_thread_create_projection;
use super::{failure, rpc_id, success};
use crate::native_project_store::{
    CompatThreadArchive, CompatThreadRename, MAX_SELECTED_THREAD_LABELS, OriginalCreationSource,
    OriginalDormantRootFacts, OriginalThreadActor, ProjectStore, ProviderInstanceKey,
    ProviderInteractionMode, ProviderRuntimeMode, Receipt, SelectedThreadLabel, StoreError,
    ThreadPinCommand,
};

const METHOD: &str = "orchestration.dispatchCommand";
const READ_TITLES: &str = "orchestration.getThreadTitles";
const READ_LINKS: &str = "orchestration.getThreadLinkMetadata";
const READ_CREATED_PROJECTION: &str = "orchestration.getThreadProjection";
const CREATE: &str = "thread.create";
const TITLE: &str = "thread.metadata.update";
const ARCHIVE: &str = "thread.archive";
const UNARCHIVE: &str = "thread.unarchive";
const PIN: &str = "thread.pin";
const UNPIN: &str = "thread.unpin";
const WRITE_LIMIT: usize = 4;
const READ_LIMIT: usize = 4;
const MAX_LABEL_REQUEST_BYTES: usize = 24 * 1024;
const MAX_CREATE_REQUEST_BYTES: usize = 8 * 1024;
const MAX_PROJECTION_REQUEST_BYTES: usize = 4 * 1024;

pub(crate) struct Lane {
    store: Arc<ProjectStore>,
    writes: Arc<Semaphore>,
    reads: Arc<Semaphore>,
    thread_create: Option<ThreadCreateScope>,
}

#[derive(Deserialize)]
enum RequestKind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "orchestration.dispatchCommand")]
    Dispatch,
}

#[derive(Clone, Copy, Deserialize)]
enum LabelMethod {
    #[serde(rename = "orchestration.getThreadTitles")]
    Titles,
    #[serde(rename = "orchestration.getThreadLinkMetadata")]
    Links,
}

#[derive(Deserialize)]
enum CreatedProjectionMethod {
    #[serde(rename = "orchestration.getThreadProjection")]
    Get,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreatedProjectionInput {
    thread_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LabelSelection {
    thread_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictFrame<T, M = Method> {
    #[serde(rename = "_tag")]
    _kind: RequestKind,
    #[serde(rename = "id")]
    _id: Value,
    #[serde(rename = "tag")]
    method: M,
    payload: T,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    // The original Effect RPC client may send tracing attributes. None
    // provides authority, is recorded, or will be copied into a receipt.
    #[serde(rename = "traceId")]
    _trace_id: Option<String>,
    #[serde(rename = "spanId")]
    _span_id: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

struct ThreadCreateScope {
    project: String,
    instance: ProviderInstanceKey,
    model: String,
}

#[derive(Deserialize)]
enum CreateKind {
    #[serde(rename = "thread.create")]
    Create,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum UserActor {
    User,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ClientSource {
    Web,
    Mobile,
}

#[derive(Deserialize)]
enum InertRuntime {
    #[serde(rename = "approval-required")]
    ApprovalRequired,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ClientInteraction {
    Default,
    Plan,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateModel {
    instance_id: String,
    model: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadCreate {
    #[serde(rename = "type")]
    _kind: CreateKind,
    command_id: String,
    project_id: String,
    thread_id: String,
    title: String,
    #[serde(rename = "createdBy")]
    _actor: UserActor,
    creation_source: ClientSource,
    model_selection: CreateModel,
    #[serde(rename = "runtimeMode")]
    _runtime_mode: InertRuntime,
    interaction_mode: ClientInteraction,
    // A unit value decodes only the explicit JSON null used by the original
    // for the branchless/worktree-free path. Neither field may be omitted.
    #[serde(rename = "branch")]
    _branch: (),
    #[serde(rename = "worktreePath")]
    _worktree_path: (),
}

struct ScopedThreadCreate {
    command: ThreadCreate,
    facts: OriginalDormantRootFacts,
}

impl ThreadCreateScope {
    fn decode(&self, raw: &str) -> Result<ScopedThreadCreate, ()> {
        if raw.len() > MAX_CREATE_REQUEST_BYTES {
            return Err(());
        }
        let frame: StrictFrame<ThreadCreate> = serde_json::from_str(raw).map_err(|_| ())?;
        let command = frame.payload;
        if !canonical_uuid(&command.command_id)
            || !canonical_uuid(&command.thread_id)
            || command.project_id != self.project
            || command.thread_id == self.project
            || command.command_id == command.thread_id
            || command.command_id == self.project
            || command.title.is_empty()
            || command.title.trim() != command.title
            || command.model_selection.instance_id != self.instance.as_str()
            || command.model_selection.model != self.model
        {
            return Err(());
        }
        let facts = OriginalDormantRootFacts::new(
            OriginalThreadActor::User,
            match command.creation_source {
                ClientSource::Web => OriginalCreationSource::Web,
                ClientSource::Mobile => OriginalCreationSource::Mobile,
            },
            self.instance.clone(),
            &self.model,
            ProviderRuntimeMode::ApprovalRequired,
            match command.interaction_mode {
                ClientInteraction::Default => ProviderInteractionMode::Default,
                ClientInteraction::Plan => ProviderInteractionMode::Plan,
            },
        )
        .map_err(|_| ())?;
        Ok(ScopedThreadCreate { command, facts })
    }
}

impl Lane {
    pub(crate) fn new(store: Arc<ProjectStore>) -> Self {
        Self {
            store,
            writes: Arc::new(Semaphore::new(WRITE_LIMIT)),
            reads: Arc::new(Semaphore::new(READ_LIMIT)),
            thread_create: None,
        }
    }

    /// Only dedicated disposable provisioning may call this constructor.
    /// The exact project must already exist; no request can change this
    /// project or the allowed inert ACP model.
    pub(crate) fn new_thread_create(
        store: Arc<ProjectStore>,
        project: Uuid,
        instance: ProviderInstanceKey,
        model: &str,
    ) -> Result<Self, StoreError> {
        let project = project.to_string();
        if !canonical_uuid(&project)
            || !store
                .snapshot()?
                .projects
                .iter()
                .any(|row| row.id == project)
        {
            return Err(StoreError::Invalid);
        }
        let facts = OriginalDormantRootFacts::new(
            OriginalThreadActor::User,
            OriginalCreationSource::Web,
            instance.clone(),
            model,
            ProviderRuntimeMode::ApprovalRequired,
            ProviderInteractionMode::Default,
        )?;
        let mut lane = Self::new(store);
        lane.thread_create = Some(ThreadCreateScope {
            project,
            instance,
            model: facts.model().to_owned(),
        });
        Ok(lane)
    }
}

pub(super) struct ConnectionLane {
    lane: Arc<Lane>,
    expiry: Instant,
    title: bool,
    archive: bool,
    pin: bool,
}

enum Mutation {
    Rename(CompatThreadRename),
    Archive(CompatThreadArchive),
    Pin(ThreadPinCommand),
    Create(ScopedThreadCreate),
}

impl Mutation {
    fn dispatch(self, store: &ProjectStore) -> Result<Receipt, StoreError> {
        match self {
            Self::Rename(command) => command.dispatch(store),
            Self::Archive(command) => command.dispatch(store),
            Self::Pin(command) => store.dispatch_thread_pin(command),
            Self::Create(ScopedThreadCreate { command, facts }) => store
                .create_original_dormant_root(
                    command.command_id,
                    command.thread_id,
                    command.project_id,
                    command.title,
                    &facts,
                ),
        }
    }
}

impl ConnectionLane {
    pub(super) fn new(
        lane: Arc<Lane>,
        expiry: Instant,
        title: bool,
        archive: bool,
        pin: bool,
    ) -> Self {
        Self {
            lane,
            expiry,
            title,
            archive,
            pin,
        }
    }

    pub(super) async fn handle(&self, raw: &str, can_read: bool) -> Option<Result<Value, ()>> {
        // Use this untyped view only to route/correlate the response. The
        // mutation is decoded from original bytes via the strict typed frame.
        let frame: Value = serde_json::from_str(raw).ok()?;
        if frame["_tag"] != "Request" {
            return None;
        }
        match frame["tag"].as_str() {
            Some(READ_CREATED_PROJECTION) if self.lane.thread_create.is_some() => {
                Some(self.read_created_projection(raw, &frame, can_read).await)
            }
            Some(READ_TITLES) if self.lane.thread_create.is_some() => {
                Some(self.read_labels(raw, &frame, can_read).await)
            }
            Some(READ_TITLES | READ_LINKS) if self.title && self.lane.thread_create.is_none() => {
                Some(self.read_labels(raw, &frame, can_read).await)
            }
            Some(METHOD) => Some(self.dispatch(raw, &frame).await),
            _ => None,
        }
    }

    async fn read_created_projection(
        &self,
        raw: &str,
        frame: &Value,
        can_read: bool,
    ) -> Result<Value, ()> {
        let id = bounded_rpc_id(frame)?;
        // Decode the raw request before touching the store. The loose routing
        // view alone cannot attest to the absence of duplicate fields.
        let input = decode_created_projection(raw)?;
        let thread = input.thread_id;
        if !can_read || Instant::now() >= self.expiry {
            return Ok(created_projection_error(id, &thread));
        }
        let Ok(permit) = self.lane.reads.clone().try_acquire_owned() else {
            return Ok(created_projection_error(id, &thread));
        };
        let lane = self.lane.clone();
        let requested = thread.clone();
        let expiry = self.expiry;
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let scope = lane.thread_create.as_ref()?;
            if Instant::now() >= expiry {
                return None;
            }
            read_thread_create_projection(
                &lane.store,
                &requested,
                &scope.project,
                &scope.instance,
                &scope.model,
            )
            .ok()
        })
        .await;
        // Use one pinned typed error for missing, foreign, busy and expired
        // reads; the thread ID was parsed as canonical, never raw evidence.
        Ok(match result {
            Ok(Some(value)) if Instant::now() < expiry => success(id, value),
            _ => created_projection_error(id, &thread),
        })
    }

    async fn read_labels(&self, raw: &str, frame: &Value, can_read: bool) -> Result<Value, ()> {
        let id = bounded_rpc_id(frame)?;
        if !can_read || Instant::now() >= self.expiry {
            return Ok(failure(
                id,
                json!({
                    "_tag": "EnvironmentAuthorizationError",
                    "requiredScope": "orchestration:read",
                    "requiredPermission": "orchestration:read",
                    "message": "This session cannot read native thread labels.",
                }),
            ));
        }
        let frame = decode_labels(raw)?;
        let method = frame.method;
        let Ok(permit) = self.lane.reads.clone().try_acquire_owned() else {
            return Ok(label_error(id, method));
        };
        let lane = self.lane.clone();
        let expiry = self.expiry;
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if Instant::now() >= expiry {
                return Err(StoreError::Storage);
            }
            let mut labels = lane
                .store
                .selected_thread_labels(&frame.payload.thread_ids)?;
            if let Some(scope) = &lane.thread_create {
                labels.retain(|_, label| label.project_id == scope.project);
            }
            Ok::<_, StoreError>(labels)
        })
        .await;
        // A result waiting for this socket after expiry must not disclose
        // metadata merely because its read started within the deadline.
        Ok(match result {
            Ok(Ok(labels)) if Instant::now() < expiry => success(id, label_value(method, labels)?),
            _ => label_error(id, method),
        })
    }

    async fn dispatch(&self, raw: &str, frame: &Value) -> Result<Value, ()> {
        let command_type = match (
            self.lane.thread_create.as_ref(),
            frame["payload"]["type"].as_str(),
        ) {
            (Some(_), Some(CREATE)) => CREATE,
            (None, Some(TITLE)) if self.title => TITLE,
            (None, Some(ARCHIVE)) if self.archive => ARCHIVE,
            (None, Some(UNARCHIVE)) if self.archive => UNARCHIVE,
            (None, Some(PIN)) if self.pin => PIN,
            (None, Some(UNPIN)) if self.pin => UNPIN,
            _ => return Err(()),
        };
        let id = bounded_rpc_id(frame)?;
        let command = frame["payload"]["commandId"].as_str().ok_or(())?;
        if !canonical_uuid(command) {
            return Err(());
        }
        let (payload, invalid_shape) = match command_type {
            CREATE => (
                self.lane
                    .thread_create
                    .as_ref()
                    .ok_or(())?
                    .decode(raw)
                    .map(Mutation::Create),
                "This disposable listener accepts only a scoped dormant thread creation.",
            ),
            TITLE => (
                serde_json::from_str::<StrictFrame<CompatThreadRename>>(raw)
                    .map(|frame| Mutation::Rename(frame.payload))
                    .map_err(|_| ()),
                "This native preview accepts only a thread title update.",
            ),
            ARCHIVE | UNARCHIVE => (
                serde_json::from_str::<StrictFrame<CompatThreadArchive>>(raw)
                    .map(|frame| Mutation::Archive(frame.payload))
                    .map_err(|_| ()),
                "This native preview accepts only thread archive or unarchive metadata.",
            ),
            PIN | UNPIN => (
                serde_json::from_str::<StrictFrame<ThreadPinCommand>>(raw)
                    .map(|frame| Mutation::Pin(frame.payload))
                    .map_err(|_| ()),
                "This native preview accepts only thread pin or unpin metadata.",
            ),
            _ => return Err(()),
        };
        let Ok(payload) = payload else {
            return Ok(command_error(id, command, command_type, invalid_shape));
        };
        let Ok(permit) = self.lane.writes.clone().try_acquire_owned() else {
            return Ok(command_error(
                id,
                command,
                command_type,
                "The native metadata store is busy.",
            ));
        };
        let store = self.lane.store.clone();
        let expiry = self.expiry;
        let result = tokio::task::spawn_blocking(move || {
            // Even if the socket goes away, keep the slot until the atomic
            // mutation finishes. An expired queued task cannot begin writing.
            let _permit = permit;
            if Instant::now() >= expiry {
                return Err(StoreError::Storage);
            }
            payload.dispatch(&store)
        })
        .await;
        Ok(match result {
            Ok(Ok(receipt)) => success(id, json!({"sequence":receipt.sequence})),
            Ok(Err(error)) => command_error(
                id,
                command,
                command_type,
                match error {
                    StoreError::Invalid if command_type == TITLE => {
                        "The thread or title is not valid for native metadata."
                    }
                    StoreError::Invalid => "The thread is not valid for native metadata.",
                    StoreError::NotFound => "The native project thread was not found.",
                    StoreError::Conflict => {
                        "The native metadata update conflicts with an existing command or thread state."
                    }
                    StoreError::Limit => "The native metadata command limit was reached.",
                    StoreError::Storage => "The native metadata store is unavailable.",
                },
            ),
            Err(_) => command_error(
                id,
                command,
                command_type,
                "The native metadata store is unavailable.",
            ),
        })
    }
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn bounded_rpc_id(frame: &Value) -> Result<&Value, ()> {
    let id = rpc_id(frame, "id")?;
    if id.as_str().is_some_and(|value| {
        value.is_empty() || value.len() > 128 || value.chars().any(char::is_control)
    }) {
        return Err(());
    }
    Ok(id)
}

fn decode_created_projection(raw: &str) -> Result<CreatedProjectionInput, ()> {
    if raw.len() > MAX_PROJECTION_REQUEST_BYTES {
        return Err(());
    }
    let frame: StrictFrame<CreatedProjectionInput, CreatedProjectionMethod> =
        serde_json::from_str(raw).map_err(|_| ())?;
    if !canonical_uuid(&frame.payload.thread_id) {
        return Err(());
    }
    Ok(frame.payload)
}

fn created_projection_error(id: &Value, thread_id: &str) -> Value {
    failure(
        id,
        json!({
            "_tag": "OrchestrationV2GetThreadProjectionError",
            "threadId": thread_id,
            "message": "The requested dormant thread projection is unavailable.",
        }),
    )
}

fn decode_labels(raw: &str) -> Result<StrictFrame<LabelSelection, LabelMethod>, ()> {
    if raw.len() > MAX_LABEL_REQUEST_BYTES {
        return Err(());
    }
    let frame: StrictFrame<LabelSelection, LabelMethod> =
        serde_json::from_str(raw).map_err(|_| ())?;
    if frame.payload.thread_ids.len() > MAX_SELECTED_THREAD_LABELS {
        return Err(());
    }
    Ok(frame)
}

fn label_value(
    method: LabelMethod,
    labels: BTreeMap<String, SelectedThreadLabel>,
) -> Result<Value, ()> {
    match method {
        LabelMethod::Titles => serde_json::to_value(
            labels
                .into_iter()
                .map(|(id, label)| (id, label.title))
                .collect::<BTreeMap<_, _>>(),
        ),
        LabelMethod::Links => serde_json::to_value(labels),
    }
    .map_err(|_| ())
}

fn label_error(id: &Value, method: LabelMethod) -> Value {
    let message = match method {
        LabelMethod::Titles => "Failed to load thread titles",
        LabelMethod::Links => "Failed to load thread link metadata",
    };
    failure(
        id,
        json!({"_tag": "OrchestrationV2GetShellSnapshotError", "message": message}),
    )
}

fn command_error(
    id: &Value,
    command: &str,
    command_type: &'static str,
    message: &'static str,
) -> Value {
    // The pinned error requires commandId. Only echo the verified canonical
    // identifier and trusted constant command type/message, never raw input.
    failure(
        id,
        json!({
            "_tag": "OrchestrationV2DispatchCommandError",
            "commandId": command,
            "commandType": command_type,
            "message": message,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const CREATE_FRAME: &str = r#"{"_tag":"Request","id":"create","tag":"orchestration.dispatchCommand","headers":[],"payload":{"type":"thread.create","commandId":"089b3477-88fc-4a46-bb6d-d7b662ab2a3e","projectId":"11fb2271-8b6c-405c-8f5c-878fd62b3ec7","threadId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e","title":"Dormant scratch title","createdBy":"user","creationSource":"web","modelSelection":{"instanceId":"fixture-create","model":"inert-model"},"runtimeMode":"approval-required","interactionMode":"default","branch":null,"worktreePath":null}}"#;

    #[test]
    fn create_decodes_only_the_scoped_inert_original_request() {
        let scope = ThreadCreateScope {
            project: "11fb2271-8b6c-405c-8f5c-878fd62b3ec7".into(),
            instance: ProviderInstanceKey::parse("fixture-create").unwrap(),
            model: "inert-model".into(),
        };
        let create = scope.decode(CREATE_FRAME).unwrap();
        assert_eq!(create.command.title, "Dormant scratch title");
        assert_eq!(create.facts.actor.as_str(), "user");
        assert_eq!(create.facts.source.as_str(), "web");
        let mobile = scope
            .decode(
                &CREATE_FRAME
                    .replace(r#""web""#, r#""mobile""#)
                    .replace(r#""default""#, r#""plan""#),
            )
            .unwrap();
        assert_eq!(mobile.facts.source.as_str(), "mobile");
        assert_eq!(mobile.facts.interaction_mode.as_str(), "plan");
        for invalid in [
            CREATE_FRAME.replace(&scope.project, "d4c85405-4d93-4c16-b865-0ee3865babc3"),
            CREATE_FRAME.replace("8af174af", "8AF174AF"),
            CREATE_FRAME.replace("inert-model", "other-model"),
            CREATE_FRAME.replace("fixture-create", "other-instance"),
            CREATE_FRAME.replace(r#""user""#, r#""system""#),
            CREATE_FRAME.replace(r#""web""#, r#""server""#),
            CREATE_FRAME.replace("approval-required", "full-access"),
            CREATE_FRAME.replace(r#","branch":null"#, ""),
            CREATE_FRAME.replace(r#","worktreePath":null"#, ""),
            CREATE_FRAME.replace(r#""branch":null"#, r#""branch":"main""#),
            CREATE_FRAME.replace(
                r#""worktreePath":null"#,
                r#""worktreePath":"/tmp/worktree""#,
            ),
            CREATE_FRAME.replace(r#""branch":null"#, r#""branch":null,"branch":null"#),
            CREATE_FRAME.replace(
                r#""model":"inert-model""#,
                r#""model":"inert-model","options":null"#,
            ),
            CREATE_FRAME.replace(
                r#""model":"inert-model""#,
                r#""model":"inert-model","model":"inert-model""#,
            ),
            CREATE_FRAME.replace(r#""id":"create""#, r#""id":"different","id":"create""#),
            CREATE_FRAME.replace("Dormant scratch title", " Dormant scratch title"),
            format!("{}{CREATE_FRAME}", " ".repeat(MAX_CREATE_REQUEST_BYTES)),
        ] {
            assert!(scope.decode(&invalid).is_err());
        }
        for unsupported in [
            "initialMessage",
            "toolOverrides",
            "importedNativeThread",
            "linkOrigin",
            "delegatedFrom",
            "workflowRun",
            "titleRenamed",
        ] {
            let invalid = CREATE_FRAME.replace(
                r#""branch":null"#,
                &format!(r#""{unsupported}":null,"branch":null"#),
            );
            assert!(scope.decode(&invalid).is_err());
        }
    }

    #[test]
    fn created_projection_accepts_only_one_exact_canonical_thread_request() {
        let request = r#"{"_tag":"Request","id":42,"tag":"orchestration.getThreadProjection","headers":[],"payload":{"threadId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e"}}"#;
        assert_eq!(
            decode_created_projection(request).unwrap().thread_id,
            "8af174af-8f7f-42fa-9fe7-fd369a565b1e"
        );
        for invalid in [
            request.replace("8af174af", "8AF174AF"),
            request.replace("8af174af", " 8af174af"),
            request.replace("42fa", "12fa"),
            request.replace(r#""id":42"#, r#""id":21,"id":42"#),
            request.replace(r#""threadId":"#, r#""threadId":null,"threadId":"#),
            request.replace(r#""threadId":"#, r#""cursor":null,"threadId":"#),
            request.replace(r#""threadId":"#, r#""projectId":"forged","threadId":"#),
            request.replace(READ_CREATED_PROJECTION, READ_TITLES),
            format!("{}{request}", " ".repeat(MAX_PROJECTION_REQUEST_BYTES)),
        ] {
            assert!(decode_created_projection(&invalid).is_err());
        }
    }

    #[test]
    fn checks_exact_original_rpc_shape_before_mutation() {
        let raw = r#"{"_tag":"Request","id":42,"tag":"orchestration.dispatchCommand","traceId":"00000000000000000000000000000000","spanId":"0000000000000000","sampled":true,"headers":[],"payload":{"type":"thread.metadata.update","commandId":"089b3477-88fc-4a46-bb6d-d7b662ab2a3e","threadId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e","title":"Updated"}}"#;
        assert!(serde_json::from_str::<StrictFrame<CompatThreadRename>>(raw).is_ok());
        for altered in [
            raw.replace(
                "\"title\":\"Updated\"",
                "\"title\":\"Updated\",\"title\":\"other\"",
            ),
            raw.replace(
                "\"title\":\"Updated\"",
                "\"title\":\"Updated\",\"branch\":null",
            ),
            raw.replace("\"title\":\"Updated\"", "\"worktreePath\":\"Updated\""),
            raw.replace("\"id\":42", "\"id\":42,\"id\":43"),
            raw.replace("\"sampled\":true", "\"sampled\":\"yes\""),
            raw.replace("thread.metadata.update", "thread.archive"),
        ] {
            assert!(serde_json::from_str::<StrictFrame<CompatThreadRename>>(&altered).is_err());
        }
    }
    #[test]
    fn checks_raw_archive_or_unarchive_without_title_or_extra_fields() {
        for command in [ARCHIVE, UNARCHIVE] {
            let raw = format!(
                r#"{{"_tag":"Request","id":"archive","tag":"orchestration.dispatchCommand","headers":[],"payload":{{"type":"{command}","commandId":"089b3477-88fc-4a46-bb6d-d7b662ab2a3e","threadId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e"}}}}"#
            );
            assert!(serde_json::from_str::<StrictFrame<CompatThreadArchive>>(&raw).is_ok());
            assert!(serde_json::from_str::<StrictFrame<CompatThreadRename>>(&raw).is_err());
            for invalid in [
                raw.replace(r#""type":"#, r#""title":null,"type":"#),
                raw.replace(r#""type":"#, r#""branch":null,"type":"#),
                raw.replace(r#""type":"#, r#""threadId":"duplicate","type":"#),
                raw.replace(r#""id":"archive""#, r#""id":"dup","id":"archive""#),
            ] {
                assert!(
                    serde_json::from_str::<StrictFrame<CompatThreadArchive>>(&invalid).is_err()
                );
            }
        }
    }

    #[test]
    fn pin_rpc_frames_accept_only_the_explicit_pin_or_unpin_shape() {
        let raw = r#"{"_tag":"Request","id":"pin","tag":"orchestration.dispatchCommand","headers":[],"payload":{"type":"thread.pin","commandId":"089b3477-88fc-4a46-bb6d-d7b662ab2a3e","threadId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e","orderKey":"010"}}"#;
        assert!(serde_json::from_str::<StrictFrame<ThreadPinCommand>>(raw).is_ok());
        let minimal = raw.replace(r#","orderKey":"010""#, "");
        let unpin = minimal.replace(PIN, UNPIN);
        for valid in [&minimal, &unpin] {
            assert!(serde_json::from_str::<StrictFrame<ThreadPinCommand>>(valid).is_ok());
        }
        for invalid in [
            raw.replace(PIN, UNPIN),
            raw.replace(PIN, "thread.pin.reorder"),
            raw.replace(r#""010""#, "null"),
            raw.replace(r#""010""#, r#""010","orderKey":"020""#),
            raw.replace(r#""id":"pin""#, r#""id":"pin","id":"duplicate""#),
            unpin.replace(r#""type":"#, r#""branch":null,"type":"#),
        ] {
            assert!(serde_json::from_str::<StrictFrame<ThreadPinCommand>>(&invalid).is_err());
        }
    }

    #[test]
    fn original_label_frame_is_bounded_and_does_not_admit_a_mutation_shape() {
        let base = r#"{"_tag":"Request","id":"labels","tag":"orchestration.getThreadTitles","headers":[],"payload":{"threadIds":[]}}"#;
        assert!(decode_labels(base).is_ok());
        assert!(decode_labels(&base.replace(READ_TITLES, READ_LINKS)).is_ok());
        for invalid in [
            base.replace(r#""threadIds":[]"#, r#""threadIds":null"#),
            base.replace(r#""threadIds":[]"#, r#""threadIds":[],"threadIds":[]"#),
            base.replace(
                r#""threadIds":[]"#,
                r#""threadIds":[],"projectId":"another""#,
            ),
            base.replace(r#""id":"labels""#, r#""id":"labels","id":"duplicate""#),
            base.replace(READ_TITLES, METHOD),
            format!("{}{base}", " ".repeat(MAX_LABEL_REQUEST_BYTES)),
            base.replace(
                "[]}",
                &format!("{} }}", json!(vec!["id"; MAX_SELECTED_THREAD_LABELS + 1])),
            ),
        ] {
            assert!(decode_labels(&invalid).is_err());
        }
    }

    #[tokio::test]
    async fn original_label_reads_require_the_title_lane_and_scope_and_emit_exact_maps() {
        use crate::native_project_store::Command;

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ProjectStore::open(dir.path()).unwrap());
        let id = || Uuid::new_v4().to_string();
        let project = id();
        let thread = id();
        let missing = id();
        store
            .dispatch(Command::ProjectCreate {
                command_id: id(),
                project_id: project.clone(),
                title: "Project".into(),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadCreate {
                command_id: id(),
                project_id: project.clone(),
                thread_id: thread.clone(),
                title: "Archived title".into(),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadArchive {
                command_id: id(),
                thread_id: thread.clone(),
            })
            .unwrap();
        let lane = Arc::new(Lane::new(store));
        let expiry = Instant::now() + std::time::Duration::from_secs(3);
        let active = ConnectionLane::new(lane.clone(), expiry, true, false, false);
        let pin_only = ConnectionLane::new(lane.clone(), expiry, false, false, true);
        let expired = ConnectionLane::new(lane, Instant::now(), true, false, false);
        let title_request = json!({
            "_tag":"Request","id":192,"tag":READ_TITLES,"headers":[],
            "payload":{"threadIds":[thread, missing, thread]},
        })
        .to_string();
        assert!(pin_only.handle(&title_request, true).await.is_none());
        for result in [
            expired.handle(&title_request, true).await,
            active.handle(&title_request, false).await,
        ] {
            let denied = result.unwrap().unwrap();
            assert_eq!(
                denied["exit"]["cause"][0]["error"]["_tag"],
                "EnvironmentAuthorizationError"
            );
        }
        let titles = active.handle(&title_request, true).await.unwrap().unwrap();
        assert_eq!(titles["requestId"], 192);
        assert_eq!(titles["exit"]["value"], json!({(&thread):"Archived title"}));
        let links = active
            .handle(&title_request.replace(READ_TITLES, READ_LINKS), true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            links["exit"]["value"],
            json!({(&thread):{"title":"Archived title","projectId":project}})
        );
    }
}
