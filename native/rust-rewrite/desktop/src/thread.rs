//! Connect to the opt-in synthetic thread using the real loopback transport.
use std::{
    collections::{HashMap, HashSet},
    io,
    net::{SocketAddr, TcpStream},
    thread,
    time::{Duration, Instant},
};

use crate::{
    project_chat_data::{self, ChatPage, ChatRequest, RunSnapshot},
    project_data::{self, Command, Receipt, Snapshot},
};
#[path = "event_shell_data.rs"]
mod event_shell_data;
pub(crate) use event_shell_data::{
    EventShellSnapshot, EventShellThread, EventShellThreadProjection,
};
#[path = "event_shell_stream.rs"]
mod event_shell_stream;
#[path = "event_shell_thread.rs"]
mod event_shell_thread;
pub(crate) use event_shell_stream::{EventShellUpdate, EventShellWatch};
#[path = "project_appearance_data.rs"]
mod project_appearance_data;
#[path = "project_composer_data.rs"]
mod project_composer_data;
pub use project_composer_data::ComposerPreferences;

#[path = "project_draft_data.rs"]
mod project_draft_data;
pub use project_draft_data::ComposerDraft;

#[path = "project_git_data.rs"]
mod project_git_data;
pub use project_git_data::{ProjectGitEntry, ProjectGitInventory};
#[path = "project_git_head_data.rs"]
mod project_git_head_data;

#[path = "project_provider_data.rs"]
mod project_provider_data;
pub(crate) use project_provider_data::ProjectDraftAvailability;

#[path = "project_transcript_search_data.rs"]
mod project_transcript_search_data;
pub use project_transcript_search_data::{TranscriptSearchResults, TranscriptSearchRole};
#[path = "project_pin_data.rs"]
pub(crate) mod project_pin_data;
#[path = "project_thread_pin_data.rs"]
mod project_thread_pin_data;
#[cfg(test)]
pub use project_thread_pin_data::ThreadPinRow;
pub use project_thread_pin_data::{ThreadPinCommand, ThreadPinSnapshot};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tungstenite::{
    Message, WebSocket,
    client::{IntoClientRequest, client_with_config},
    protocol::WebSocketConfig,
};

const TIMEOUT: Duration = Duration::from_secs(3);
// Includes the fixture deadline and two bounded SQLite operations.
const PROJECT_CHAT_TIMEOUT: Duration = Duration::from_secs(8);
pub(crate) const GENERATED_COMPOSER_CONFLICT: &str = "This generated turn could not be accepted. The thread may be full or the original message may differ.";
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreviewRunKind {
    Standard,
    Permission,
    Plan,
}

impl PreviewRunKind {
    fn suffix(self) -> &'static str {
        match self {
            Self::Standard => "",
            Self::Permission => "?permission=fixture",
            Self::Plan => "?plan=fixture",
        }
    }
}

pub const MAX_DRAFT_BYTES: usize = 512;
const SEND_ID: &str = "native-send";
const THREAD_ID: &str = "launch-check-thread";
const ACP_DRAFT_SCOPE: &str = "native-test:acp-drafts:write";
const ACP_DRAFT_ENDPOINT: &str = "/api/native-test/acp-drafts";
const ACP_DRAFT_REQUEST_LIMIT: usize = 1024;
const ACP_DRAFT_REPLY_LIMIT: u64 = 64 * 1024;
const ACP_DRAFT_COUNT_LIMIT: usize = 32;
const ACP_DISPLAY_NAME_LIMIT: usize = 256;
const ACP_TURN_ENDPOINT: &str = "/api/native-test/acp-turns";
const ACP_TURN_TEXT_LIMIT: usize = 16 * 1024;
const ACP_TURN_REPLY_LIMIT: u64 = 128 * 1024;
const ACP_TURN_REQUEST_LIMIT: usize = 4 * 1024;
const WORKSPACE_ENDPOINT: &str = "/api/native-test/workspace-tree";
const WORKSPACE_PREVIEW_ENDPOINT: &str = "/api/native-test/workspace-preview";
const WORKSPACE_PREVIEW_TEXT_LIMIT: usize = 8 * 1024;
const WORKSPACE_PREVIEW_DIFF_LIMIT: usize = 16 * 1024;
const WORKSPACE_REPLY_LIMIT: u64 = 64 * 1024;
const WORKSPACE_ENTRY_LIMIT: usize = 256;
const WORKSPACE_PATH_LIMIT: usize = 1_024;
const WORKSPACE_DEPTH_LIMIT: usize = 32;
const INVALID_WORKSPACE: &str = "The server returned invalid test workspace data.";
const LOCAL_WORKSPACE_ENDPOINT: &str = "/api/native-workspace/tree";
const LOCAL_WORKSPACE_PREVIEW_ENDPOINT: &str = "/api/native-workspace/preview";
const LOCAL_WORKSPACE_GIT_COMPARE_ENDPOINT: &str = "/api/native-workspace/git-compare";
const LOCAL_WORKSPACE_GIT_COMPARE_MAX_REPLY: u64 = 256;
const INVALID_APPROVED_GIT_COMPARE: &str = "The workspace server returned an invalid comparison.";
const GIT_COMPARE_DISABLED: &str = "Approved Files comparison was not enabled at launch.";
const INVALID_APPROVED_GIT_PATH: &str = "Use an approved relative source-file path.";
const LOCAL_WORKSPACE_ENTRY_LIMIT: usize = 64;
const LOCAL_WORKSPACE_PATH_LIMIT: usize = 192;
const LOCAL_WORKSPACE_DEPTH_LIMIT: usize = 8;
const INVALID_LOCAL_WORKSPACE: &str = "The server returned invalid local workspace data.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transcript {
    pub sequence: u64,
    pub history_cursor: Option<String>,
    pub title: String,
    pub messages: Vec<TranscriptMessage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptMessage {
    id: String,
    ordinal: u64,
    pub author: &'static str,
    pub text: String,
}

impl TranscriptMessage {
    pub fn id(&self) -> &str {
        &self.id
    }
}

const LIVE_ID: &str = "native-live";
const LIVE_POLL: Duration = Duration::from_millis(250);
const LIVE_IDLE: Duration = Duration::from_secs(4);

pub struct HistoryPage {
    messages: Vec<TranscriptMessage>,
    next_cursor: Option<String>,
}

const HISTORY_BATCH_MAX_PAGES: usize = 8;
const HISTORY_BATCH_MAX_ROWS: usize = 128;
const HISTORY_BATCH_MAX_BYTES: usize = 16 * 1024;
const HISTORY_BATCH_TOO_LARGE: &str =
    "Older history exceeds the amount that can be loaded for Find.";

/// Complete, bounded chain from one cursor to the earliest available history.
/// Only the collector constructs it; no partially loaded batch can escape.
pub struct HistoryBatch {
    start_cursor: String,
    messages: Vec<TranscriptMessage>,
}

pub enum LiveUpdate {
    Connected(Transcript),
    Changed(Transcript),
    Reconnecting,
    Disconnected,
}

type PreviewResult<T> = Result<T, &'static str>;

#[derive(Deserialize)]
struct Permissions {
    authenticated: bool,
    scopes: Vec<String>,
    permissions: Vec<String>,
}

impl Permissions {
    fn is_exact_event_shell_reader(&self) -> bool {
        self.authenticated
            && self.scopes.as_slice() == ["orchestration:read"]
            && self.permissions.as_slice() == ["orchestration:read"]
    }
}

#[cfg(test)]
mod event_shell_scope_tests {
    use super::*;

    #[test]
    fn event_shell_login_accepts_only_matching_read_only_grants() {
        let permits = |authenticated: bool, scopes: &[&str], permissions: &[&str]| {
            Permissions {
                authenticated,
                scopes: scopes.iter().map(|value| (*value).to_owned()).collect(),
                permissions: permissions
                    .iter()
                    .map(|value| (*value).to_owned())
                    .collect(),
            }
            .is_exact_event_shell_reader()
        };
        let read = ["orchestration:read"];
        let write = ["orchestration:read", "orchestration:operate"];
        assert!(permits(true, &read, &read));
        assert!(!permits(false, &read, &read));
        assert!(!permits(true, &write, &read));
        assert!(!permits(true, &read, &write));
        assert!(!permits(true, &write, &write));
    }
}

#[derive(Clone)]
pub struct Session {
    server: SocketAddr,
    cookie: String,
    writable: bool,
    acp_drafts_writable: bool,
    project_metadata_write: bool,
    project_synthetic_chat: bool,
    project_generated_composer: bool,
    project_acp_drafts: bool,
}

/// Read-only event-shell capability. Only the exact scoped sign-in can
/// construct this wrapper; it does not expose the generic Session.
#[derive(Clone)]
pub(crate) struct EventShellViewerSession(Session);

impl EventShellViewerSession {
    pub(crate) fn login(server: SocketAddr, nonce: &str) -> PreviewResult<Self> {
        Session::login_with_scope(server, nonce, true).map(Self)
    }

    pub(crate) fn event_shell_snapshot(&self, project: &str) -> PreviewResult<EventShellSnapshot> {
        self.0.event_shell_snapshot(project)
    }

    /// Open the exact selected dormant thread over a new ticketed socket.
    /// The verified baseline row is retained for strict projection decoding.
    pub(crate) fn event_shell_thread_projection(
        &self,
        project: &str,
        selected: &EventShellThread,
    ) -> PreviewResult<EventShellThreadProjection> {
        self.0.require_event_shell_scope(project)?;
        event_shell_thread::open(&self.0, project, selected)
    }

    pub(crate) fn watch_event_shell(
        &self,
        project: &str,
        initial: EventShellSnapshot,
    ) -> PreviewResult<EventShellWatch> {
        self.0.watch_event_shell(project, initial)
    }
}

/// Separate local read-only capability. The bearer never becomes a test
/// session credential or a browser cookie.
#[derive(Clone)]
pub struct LocalWorkspace {
    server: SocketAddr,
    credential: ureq::http::HeaderValue,
    git_compare: bool,
}

/// Literal byte comparison only, not Git status, a diff, or content.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovedGitComparison {
    Matches,
    Different,
    NotIndexed,
    Unsupported,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovedGitCompareReply {
    comparison: ApprovedGitComparison,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceEntryKind {
    Directory,
    File,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceEntry {
    pub path: String,
    pub kind: WorkspaceEntryKind,
    pub ignored: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceEntries {
    entries: Vec<WorkspaceEntry>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePreview {
    pub path: String,
    pub text: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub diff: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum AcpDraftSource {
    Registry,
    Local,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedAcpDraft {
    pub instance_id: String,
    pub display_name: Option<String>,
    pub source: AcpDraftSource,
    pub revision: String,
    enabled: bool,
}

impl SavedAcpDraft {
    pub fn is_disabled(&self) -> bool {
        !self.enabled
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SavedAcpDraftId {
    instance_id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedAcpDrafts {
    drafts: Vec<SavedAcpDraft>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum AcpTurnStatus {
    Running,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum AcpTurnStopReason {
    Refusal,
    MaxTokens,
    MaxTurnRequests,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AcpTurnSnapshot {
    id: String,
    pub text: String,
    pub status: AcpTurnStatus,
    #[serde(default, rename = "stopReason")]
    stop_reason: Option<AcpTurnStopReason>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureAcpCapability {
    enabled: bool,
}

impl AcpTurnSnapshot {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn failure_message(&self) -> Option<&'static str> {
        match self.stop_reason? {
            AcpTurnStopReason::Refusal => {
                Some("The agent refused the request. Its next turn won’t include this exchange.")
            }
            AcpTurnStopReason::MaxTokens => Some("The agent reached its output token limit."),
            AcpTurnStopReason::MaxTurnRequests => {
                Some("The agent reached its request limit for this turn.")
            }
        }
    }

    fn decode(response: &mut ureq::Body, id: &str) -> PreviewResult<Self> {
        let snapshot: Self = response
            .with_config()
            .limit(ACP_TURN_REPLY_LIMIT)
            .read_json()
            .map_err(|_| "The server returned an invalid ACP test turn.")?;
        snapshot.validate(id)
    }

    fn validate(self, id: &str) -> PreviewResult<Self> {
        if self.id != id
            || self.text.len() > ACP_TURN_TEXT_LIMIT
            || (self.stop_reason.is_some() && self.status != AcpTurnStatus::Failed)
        {
            return Err("The server returned an invalid ACP test turn.");
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AcpFixtureProfile {
    #[default]
    CurrentNew,
    LegacyLoad,
    CurrentResume,
}

impl AcpFixtureProfile {
    fn id_prefix(self) -> &'static str {
        match self {
            Self::CurrentNew => "",
            Self::LegacyLoad => "legacy-load--",
            Self::CurrentResume => "current-resume--",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AcpFixtureModel {
    #[default]
    Alternate,
    Baseline,
}

impl AcpFixtureModel {
    fn id_prefix(self) -> &'static str {
        match self {
            Self::Alternate => "",
            Self::Baseline => "baseline--",
        }
    }
}

#[derive(Clone)]
pub struct Draft {
    id: String,
    pub text: String,
    acp_profile: AcpFixtureProfile,
    acp_model: AcpFixtureModel,
}

impl Draft {
    pub fn new(text: String) -> PreviewResult<Self> {
        Self::for_acp_profile(text, AcpFixtureProfile::default())
    }

    pub fn for_acp_profile(text: String, acp_profile: AcpFixtureProfile) -> PreviewResult<Self> {
        Self::for_acp_choice(text, acp_profile, AcpFixtureModel::default())
    }

    pub fn for_acp_choice(
        text: String,
        acp_profile: AcpFixtureProfile,
        acp_model: AcpFixtureModel,
    ) -> PreviewResult<Self> {
        if text.trim().is_empty() || text.len() > MAX_DRAFT_BYTES {
            return Err("Use a nonblank message no longer than 512 bytes.");
        }
        Ok(Self {
            id: format!(
                "{}{}{}",
                acp_model.id_prefix(),
                acp_profile.id_prefix(),
                uuid::Uuid::new_v4()
            ),
            text,
            acp_profile,
            acp_model,
        })
    }

    pub fn acp_profile(&self) -> AcpFixtureProfile {
        self.acp_profile
    }

    pub fn acp_model(&self) -> AcpFixtureModel {
        self.acp_model
    }
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
}

fn http_agent() -> ureq::Agent {
    http_agent_with_timeout(TIMEOUT)
}

fn http_agent_with_timeout(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

fn encode_acp_draft(value: &Value) -> PreviewResult<Vec<u8>> {
    serde_json::to_vec(value)
        .ok()
        .filter(|body| body.len() <= ACP_DRAFT_REQUEST_LIMIT && value.is_object())
        .ok_or("Use a valid test ACP draft no larger than 1 KiB.")
}

fn decode_project_run(
    mut response: ureq::http::Response<ureq::Body>,
    command_id: &str,
    submitted: Option<&ChatRequest>,
) -> PreviewResult<RunSnapshot> {
    if response.status().as_u16() != 200 {
        return Err(project_chat_data::INVALID_RUN);
    }
    let snapshot: RunSnapshot = response
        .body_mut()
        .with_config()
        .limit(project_chat_data::MAX_RUN_BYTES)
        .read_json()
        .map_err(|_| project_chat_data::INVALID_RUN)?;
    snapshot.checked(command_id, submitted)
}

fn project_chat_http_error(error: ureq::Error) -> &'static str {
    match error {
        ureq::Error::StatusCode(400) => "The server rejected this synthetic chat request.",
        ureq::Error::StatusCode(401 | 403) => "This session cannot access synthetic chat.",
        ureq::Error::StatusCode(404) => "This native thread is not available for synthetic chat.",
        ureq::Error::StatusCode(409) => {
            "This thread is archived, the synthetic turn conflicts, or chat reached its limit."
        }
        ureq::Error::StatusCode(413) => "The synthetic chat request is too large.",
        _ => "Could not reach synthetic chat. Try again.",
    }
}

fn project_http_error(error: ureq::Error) -> &'static str {
    match error {
        ureq::Error::StatusCode(400) => "The server rejected this native metadata request.",
        ureq::Error::StatusCode(401 | 403) => "This session cannot access native project metadata.",
        ureq::Error::StatusCode(404) => "The native project or thread is not available.",
        ureq::Error::StatusCode(409) => {
            "Native metadata conflicts with existing data or reached its limit."
        }
        ureq::Error::StatusCode(413) => "The native metadata command is too large.",
        _ => "Could not reach native project metadata. Try again.",
    }
}

fn acp_draft_http_error(error: ureq::Error) -> &'static str {
    match error {
        ureq::Error::StatusCode(400) => "The server rejected this test ACP draft.",
        ureq::Error::StatusCode(401 | 403) => "The test session cannot access ACP draft storage.",
        ureq::Error::StatusCode(404) => "Test ACP draft storage is not enabled.",
        ureq::Error::StatusCode(409) => {
            "This instance ID already exists or test draft storage is full."
        }
        ureq::Error::StatusCode(413) => "The test ACP draft is too large.",
        _ => "Could not reach test ACP draft storage.",
    }
}

fn valid_acp_instance_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    id.len() <= 64
        && bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_acp_draft_revision(revision: &str) -> bool {
    revision.len() == 36
        && uuid::Uuid::parse_str(revision).is_ok_and(|value| {
            value.get_version() == Some(uuid::Version::Random)
                && value.get_variant() == uuid::Variant::RFC4122
                && revision == value.hyphenated().to_string()
        })
}

pub fn trim_acp_display_name(name: &str) -> &str {
    name.trim_matches(|ch| {
        matches!(
            ch,
            '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' |
            '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
            '\u{205f}' | '\u{3000}' | '\u{feff}'
        )
    })
}

fn valid_acp_display_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= ACP_DISPLAY_NAME_LIMIT
        && name == trim_acp_display_name(name)
        && !name.chars().any(char::is_control)
}

fn encode_acp_rename(
    instance_id: &str,
    expected_revision: &str,
    display_name: Option<&str>,
) -> PreviewResult<Vec<u8>> {
    if !valid_acp_instance_id(instance_id) {
        return Err("The ACP test draft ID is invalid.");
    }
    if !valid_acp_draft_revision(expected_revision) {
        return Err("The ACP test draft revision is invalid.");
    }
    if display_name.is_some_and(|name| !valid_acp_display_name(name)) {
        return Err("Use a trimmed display name up to 256 bytes without control characters.");
    }
    encode_acp_draft(&json!({
        "instanceId": instance_id,
        "expectedRevision": expected_revision,
        "displayName": display_name,
    }))
}

fn valid_acp_turn_id(id: &str) -> bool {
    [
        AcpFixtureProfile::CurrentNew,
        AcpFixtureProfile::LegacyLoad,
        AcpFixtureProfile::CurrentResume,
    ]
    .into_iter()
    .any(|profile| {
        [AcpFixtureModel::Alternate, AcpFixtureModel::Baseline]
            .into_iter()
            .any(|model| valid_acp_turn_id_for_choice(id, profile, model))
    })
}

fn valid_acp_turn_id_for_choice(
    id: &str,
    profile: AcpFixtureProfile,
    model: AcpFixtureModel,
) -> bool {
    let Some(id) = id
        .strip_prefix(model.id_prefix())
        .and_then(|id| id.strip_prefix(profile.id_prefix()))
    else {
        return false;
    };
    if id.len() != 36 {
        return false;
    }
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| {
        uuid.get_version() == Some(uuid::Version::Random) && id == uuid.hyphenated().to_string()
    })
}

fn acp_turn_http_error(error: ureq::Error) -> &'static str {
    match error {
        ureq::Error::StatusCode(400) => "The server rejected this ACP test turn.",
        ureq::Error::StatusCode(401 | 403) => "The test session cannot access ACP turns.",
        ureq::Error::StatusCode(404) => "This ACP test turn is unavailable.",
        ureq::Error::StatusCode(409) => "The server cannot start or cancel this ACP test turn.",
        ureq::Error::StatusCode(413) => "The ACP test message is too large.",
        ureq::Error::StatusCode(429) => "The server is handling too many ACP test turns.",
        _ => "Could not reach the ACP test turn service.",
    }
}

fn acp_turn_payload(draft: &Draft) -> PreviewResult<Vec<u8>> {
    let profile = draft.acp_profile();
    let model = draft.acp_model();
    if !valid_acp_turn_id_for_choice(&draft.id, profile, model)
        || draft.text.trim().is_empty()
        || draft.text.len() > MAX_DRAFT_BYTES
    {
        return Err("Use a valid ACP test draft no longer than 512 bytes.");
    }
    let mut value = json!({"id": &draft.id, "text": &draft.text});
    if profile != AcpFixtureProfile::CurrentNew {
        value["profile"] = json!(profile);
    }
    if model != AcpFixtureModel::Alternate {
        value["model"] = json!(model);
    }
    serde_json::to_vec(&value)
        .ok()
        .filter(|body| body.len() <= ACP_TURN_REQUEST_LIMIT)
        .ok_or("The ACP test message is too large.")
}

fn validate_saved_acp_drafts(drafts: Vec<SavedAcpDraft>) -> PreviewResult<Vec<SavedAcpDraft>> {
    let mut ids = std::collections::HashSet::new();
    if drafts.len() > ACP_DRAFT_COUNT_LIMIT
        || drafts.iter().any(|draft| {
            draft.enabled
                || !valid_acp_instance_id(&draft.instance_id)
                || !ids.insert(&draft.instance_id)
                || !valid_acp_draft_revision(&draft.revision)
                || draft
                    .display_name
                    .as_deref()
                    .is_some_and(|name| !valid_acp_display_name(name))
        })
    {
        return Err("The server returned an invalid test ACP draft list.");
    }
    Ok(drafts)
}

fn valid_workspace_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() <= WORKSPACE_PATH_LIMIT
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && !(bytes.get(1) == Some(&b':') && bytes[0].is_ascii_alphabetic())
        && path.split('/').count() <= WORKSPACE_DEPTH_LIMIT
        && path
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".." | ".git"))
}

fn validate_workspace_entries(entries: Vec<WorkspaceEntry>) -> PreviewResult<Vec<WorkspaceEntry>> {
    if entries.len() > WORKSPACE_ENTRY_LIMIT {
        return Err(INVALID_WORKSPACE);
    }
    let mut by_path = HashMap::with_capacity(entries.len());
    for entry in &entries {
        if !valid_workspace_path(&entry.path)
            || by_path.insert(entry.path.as_str(), entry.kind).is_some()
        {
            return Err(INVALID_WORKSPACE);
        }
    }
    // The fixture emits every folder explicitly. Refuse partial trees or
    // file/child conflicts instead of coercing inconsistent wire records.
    if entries.iter().any(|entry| {
        entry
            .path
            .rsplit_once('/')
            .is_some_and(|(parent, _)| by_path.get(parent) != Some(&WorkspaceEntryKind::Directory))
    }) {
        return Err(INVALID_WORKSPACE);
    }
    Ok(entries)
}

// This is an identifier for a baked-in sample, never a local path.
fn known_workspace_preview(path: &str) -> bool {
    matches!(
        path,
        "src/lib.rs"
            | "src/main.rs"
            | "tests/preview.rs"
            | "Cargo.toml"
            | "README.md"
            | "target/demo.txt"
    )
}

fn validate_workspace_preview(
    path: &str,
    preview: WorkspacePreview,
) -> PreviewResult<WorkspacePreview> {
    fn safe_text(value: &str, limit: usize) -> bool {
        value.len() <= limit
            && !value
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    }

    if !known_workspace_preview(path)
        || preview.path != path
        || !safe_text(&preview.text, WORKSPACE_PREVIEW_TEXT_LIMIT)
        || preview
            .diff
            .as_ref()
            .is_some_and(|diff| !safe_text(diff, WORKSPACE_PREVIEW_DIFF_LIMIT))
    {
        return Err(INVALID_WORKSPACE);
    }
    Ok(preview)
}

fn valid_local_workspace_path(path: &str, file: bool) -> bool {
    if path.is_empty() || path.len() > LOCAL_WORKSPACE_PATH_LIMIT {
        return false;
    }
    let mut last = "";
    for (depth, segment) in path.split('/').enumerate() {
        if depth >= LOCAL_WORKSPACE_DEPTH_LIMIT
            || segment.is_empty()
            || segment.starts_with(['.', ' '])
            || segment.ends_with(['.', ' '])
            || !segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-. ".contains(&byte))
            || segment.split(['.', '-', '_', ' ']).any(|word| {
                matches!(
                    word.to_ascii_lowercase().as_str(),
                    "secret"
                        | "secrets"
                        | "credentials"
                        | "credential"
                        | "passwd"
                        | "password"
                        | "key"
                        | "keys"
                        | "token"
                        | "tokens"
                        | "auth"
                        | "env"
                )
            })
        {
            return false;
        }
        last = segment;
    }
    !file
        || matches!(last, "Makefile" | "Dockerfile" | "LICENSE")
        || last.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext,
                "rs" | "toml"
                    | "md"
                    | "txt"
                    | "py"
                    | "go"
                    | "c"
                    | "cpp"
                    | "h"
                    | "hpp"
                    | "java"
                    | "kt"
                    | "swift"
                    | "lua"
                    | "js"
                    | "jsx"
                    | "ts"
                    | "tsx"
                    | "css"
                    | "html"
                    | "json"
                    | "yaml"
                    | "yml"
                    | "sh"
            )
        })
}

fn validate_local_workspace_entries(
    entries: Vec<WorkspaceEntry>,
) -> PreviewResult<Vec<WorkspaceEntry>> {
    if entries.len() > LOCAL_WORKSPACE_ENTRY_LIMIT
        || entries.iter().any(|entry| {
            entry.ignored
                || !valid_local_workspace_path(&entry.path, entry.kind == WorkspaceEntryKind::File)
        })
    {
        return Err(INVALID_LOCAL_WORKSPACE);
    }
    validate_workspace_entries(entries).map_err(|_| INVALID_LOCAL_WORKSPACE)
}

fn validate_local_workspace_preview(
    path: &str,
    preview: WorkspacePreview,
) -> PreviewResult<WorkspacePreview> {
    if !valid_local_workspace_path(path, true)
        || preview.path != path
        || preview.diff.is_some()
        || preview.text.len() > WORKSPACE_PREVIEW_TEXT_LIMIT
        || preview.text.chars().any(|ch| {
            (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
                || matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
    {
        return Err(INVALID_LOCAL_WORKSPACE);
    }
    Ok(preview)
}

impl LocalWorkspace {
    pub fn new(server: SocketAddr, token_value: &str) -> PreviewResult<Self> {
        if !server.ip().is_loopback() || server.port() == 0 {
            return Err("Use a numeric loopback address with a nonzero workspace port.");
        }
        if !token(token_value) || token_value.bytes().all(|byte| byte == b'0') {
            return Err("Use a valid, separate local workspace credential.");
        }
        let mut credential = ureq::http::HeaderValue::from_str(&format!("Bearer {token_value}"))
            .map_err(|_| "Use a valid, separate local workspace credential.")?;
        credential.set_sensitive(true);
        Ok(Self {
            server,
            credential,
            git_compare: false,
        })
    }

    /// Additional read-only capability: it must be supplied by the launcher,
    /// not inferred from an index, a preview, or a successful workspace login.
    pub fn with_git_compare(mut self) -> Self {
        self.git_compare = true;
        self
    }

    pub fn git_compare_enabled(&self) -> bool {
        self.git_compare
    }

    pub fn compare_approved_git_index(
        &self,
        relative_path: &str,
    ) -> PreviewResult<ApprovedGitComparison> {
        if !self.git_compare_enabled() {
            return Err(GIT_COMPARE_DISABLED);
        }
        if !valid_local_workspace_path(relative_path, true) {
            return Err(INVALID_APPROVED_GIT_PATH);
        }
        let mut response = self
            .get(LOCAL_WORKSPACE_GIT_COMPARE_ENDPOINT, Some(relative_path))
            .map_err(|error| match error {
                ureq::Error::StatusCode(401 | 403) => {
                    "This credential cannot compare the approved workspace file."
                }
                ureq::Error::StatusCode(404) => {
                    "Comparison is not available for this approved file."
                }
                ureq::Error::StatusCode(413 | 415 | 422) => {
                    "The workspace file or index could not be safely compared."
                }
                _ => "Could not compare the approved workspace file.",
            })?;
        if response.status().as_u16() != 200 {
            return Err(INVALID_APPROVED_GIT_COMPARE);
        }
        let result: ApprovedGitCompareReply = response
            .body_mut()
            .with_config()
            .limit(LOCAL_WORKSPACE_GIT_COMPARE_MAX_REPLY)
            .read_json()
            .map_err(|_| INVALID_APPROVED_GIT_COMPARE)?;
        Ok(result.comparison)
    }

    pub fn workspace_entries(&self) -> PreviewResult<Vec<WorkspaceEntry>> {
        let wire: WorkspaceEntries = self.read_json(LOCAL_WORKSPACE_ENDPOINT, None)?;
        validate_local_workspace_entries(wire.entries)
    }

    pub fn workspace_preview(&self, path: &str) -> PreviewResult<WorkspacePreview> {
        if !valid_local_workspace_path(path, true) {
            return Err(INVALID_APPROVED_GIT_PATH);
        }
        let wire = self.read_json(LOCAL_WORKSPACE_PREVIEW_ENDPOINT, Some(path))?;
        validate_local_workspace_preview(path, wire)
    }

    fn get(
        &self,
        endpoint: &'static str,
        path: Option<&str>,
    ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let origin = format!("http://{}", self.server);
        let req = http_agent()
            .get(format!("{origin}{endpoint}"))
            .header("Authorization", self.credential.clone())
            .header("Origin", &origin);
        match path {
            Some(path) => req.query("path", path).call(),
            None => req.call(),
        }
    }

    fn read_json<T: serde::de::DeserializeOwned>(
        &self,
        endpoint: &'static str,
        path: Option<&str>,
    ) -> PreviewResult<T> {
        let mut response = self.get(endpoint, path).map_err(|error| match error {
            ureq::Error::StatusCode(401 | 403) => {
                "This credential cannot read the local workspace."
            }
            ureq::Error::StatusCode(404) if path.is_some() => {
                "This approved file is not available."
            }
            ureq::Error::StatusCode(404) => "Local workspace preview is not enabled on the server.",
            ureq::Error::StatusCode(413) => "This approved file is too large to preview.",
            ureq::Error::StatusCode(415 | 422) => {
                "This approved file cannot be shown as plain text."
            }
            _ => "Could not read the local workspace preview.",
        })?;
        if response.status().as_u16() != 200 {
            return Err("The server did not return a local workspace preview.");
        }
        response
            .body_mut()
            .with_config()
            .limit(WORKSPACE_REPLY_LIMIT)
            .read_json()
            .map_err(|_| INVALID_LOCAL_WORKSPACE)
    }
}

impl Session {
    /// No ordinary server, authority, or credential exists for this host's
    /// private scratch composer. Its separately typed client owns all I/O.
    pub(crate) fn disabled_for_bound_composer() -> Self {
        Self {
            server: SocketAddr::from(([127, 0, 0, 1], 0)),
            cookie: String::new(),
            writable: false,
            acp_drafts_writable: false,
            project_metadata_write: false,
            project_synthetic_chat: false,
            project_generated_composer: false,
            project_acp_drafts: false,
        }
    }

    pub fn login(server: SocketAddr, nonce: &str) -> PreviewResult<Self> {
        Self::login_with_scope(server, nonce, false)
    }

    fn login_with_scope(
        server: SocketAddr,
        nonce: &str,
        exact_event_reader: bool,
    ) -> PreviewResult<Self> {
        if !server.ip().is_loopback() || server.port() == 0 || !token(nonce) {
            return Err("Use a loopback server and a fresh test bootstrap credential.");
        }
        let agent = http_agent();
        let origin = format!("http://{server}");
        let mut session = agent
            .post(format!("{origin}/api/auth/browser-session"))
            .header("Origin", &origin)
            .send_json(json!({"credential": nonce}))
            .map_err(|_| "Test sign-in failed. Restart with a fresh bootstrap credential.")?;
        let cookie = session
            .headers()
            .get("Set-Cookie")
            .and_then(|header| header.to_str().ok())
            .and_then(|header| header.split(';').next())
            .filter(|cookie| valid_cookie(cookie))
            .ok_or("The test server did not issue its session cookie.")?
            .to_owned();
        let permissions: Permissions = session
            .body_mut()
            .with_config()
            .limit(4096)
            .read_json()
            .map_err(|_| "The test server returned an invalid session.")?;
        if exact_event_reader && !permissions.is_exact_event_shell_reader() {
            return Err("The event-shell viewer requires the exact read-only session.");
        }
        let has = |scope: &str| {
            permissions.scopes.iter().any(|entry| entry == scope)
                && permissions.permissions.iter().any(|entry| entry == scope)
        };
        if !permissions.authenticated || !has("orchestration:read") {
            return Err("The test session cannot read transcripts.");
        }
        let generated = has("native-projects:generated-composer");
        if generated
            && (has("orchestration:operate")
                || has(ACP_DRAFT_SCOPE)
                || has(project_data::SCOPE)
                || has(project_chat_data::SCOPE)
                || has(project_provider_data::SCOPE))
        {
            return Err("The generated composer cannot share legacy write permissions.");
        }
        Ok(Self {
            server,
            cookie,
            writable: has("orchestration:operate"),
            acp_drafts_writable: has(ACP_DRAFT_SCOPE),
            project_metadata_write: has(project_data::SCOPE),
            project_synthetic_chat: has(project_chat_data::SCOPE),
            project_generated_composer: generated,
            project_acp_drafts: has(project_provider_data::SCOPE),
        })
    }

    pub fn can_send(&self) -> bool {
        self.writable
    }

    pub fn can_save_acp_drafts(&self) -> bool {
        self.acp_drafts_writable
    }

    pub fn can_edit_projects(&self) -> bool {
        self.project_metadata_write
    }

    pub fn can_read_projects(&self) -> bool {
        self.can_edit_projects() || self.is_generated_project_composer()
    }

    pub fn is_generated_project_composer(&self) -> bool {
        self.project_generated_composer
    }

    pub fn can_chat_projects(&self) -> bool {
        self.project_synthetic_chat || self.is_generated_project_composer()
    }

    fn project_chat_origin(&self) -> PreviewResult<String> {
        if !self.server.ip().is_loopback() || self.server.port() == 0 {
            return Err("Use a loopback synthetic chat server.");
        }
        if !self.can_chat_projects() {
            return Err("Synthetic chat is not enabled in this session.");
        }
        Ok(format!("http://{}", self.server))
    }

    pub fn project_chat_history(
        &self,
        thread_id: &str,
        before: Option<u64>,
    ) -> PreviewResult<ChatPage> {
        let origin = self.project_chat_origin()?;
        let path = project_chat_data::thread_turns_path(thread_id)?;
        if before.is_some_and(|ordinal| !(1..=project_chat_data::MAX_ORDINAL).contains(&ordinal)) {
            return Err("The synthetic chat history cursor is invalid.");
        }
        let request = http_agent()
            .get(format!("{origin}{path}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie);
        let request = if let Some(before) = before {
            request.query("before", before.to_string())
        } else {
            request
        };
        let mut response = request.call().map_err(project_chat_http_error)?;
        if response.status().as_u16() != 200 {
            return Err(project_chat_data::INVALID_HISTORY);
        }
        let page: ChatPage = response
            .body_mut()
            .with_config()
            .limit(project_chat_data::MAX_PAGE_BYTES)
            .read_json()
            .map_err(|_| project_chat_data::INVALID_HISTORY)?;
        page.checked(before)
    }

    pub fn project_run_start(
        &self,
        thread_id: &str,
        request: &ChatRequest,
    ) -> PreviewResult<RunSnapshot> {
        self.project_run_start_inner(thread_id, request, PreviewRunKind::Standard)
    }

    pub fn project_permission_run_start(
        &self,
        thread_id: &str,
        request: &ChatRequest,
    ) -> PreviewResult<RunSnapshot> {
        if request.profile != project_chat_data::ProjectAcpProfile::CurrentNew {
            return Err("The permission demo requires the Current New synthetic session.");
        }
        if request.mode != project_chat_data::ProjectAcpMode::Selected {
            return Err("The permission demo requires the Selected synthetic mode.");
        }
        self.project_run_start_inner(thread_id, request, PreviewRunKind::Permission)
    }

    /// Request the explicit generated Tasks scenario on this loopback session.
    /// It does not change the saved chat request, open any plan file, or
    /// combine the generated plan and permission fixtures.
    pub fn project_plan_run_start(
        &self,
        thread_id: &str,
        request: &ChatRequest,
    ) -> PreviewResult<RunSnapshot> {
        self.project_run_start_inner(thread_id, request, PreviewRunKind::Plan)
    }

    fn project_run_start_inner(
        &self,
        thread_id: &str,
        request: &ChatRequest,
        kind: PreviewRunKind,
    ) -> PreviewResult<RunSnapshot> {
        let origin = self.project_chat_origin()?;
        if self.is_generated_project_composer() && kind != PreviewRunKind::Standard {
            return Err("Generated composer supports only the normal Send action.");
        }
        let path = project_chat_data::thread_runs_path(thread_id)?;
        let url = format!("{origin}{path}{}", kind.suffix());
        let body = request.encoded()?;
        let response = http_agent_with_timeout(PROJECT_CHAT_TIMEOUT)
            .post(url)
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|error| match error {
                ureq::Error::StatusCode(409) if self.is_generated_project_composer() => {
                    GENERATED_COMPOSER_CONFLICT
                }
                _ => project_chat_http_error(error),
            })?;
        let snapshot = decode_project_run(response, &request.command_id, Some(request))?;
        if (snapshot.permission.is_some() && kind != PreviewRunKind::Permission)
            || (snapshot.plan.is_some() && kind != PreviewRunKind::Plan)
        {
            return Err(project_chat_data::INVALID_RUN);
        }
        Ok(snapshot)
    }

    pub fn project_run_permission(
        &self,
        thread_id: &str,
        command_id: &str,
        challenge: &str,
        decision: project_chat_data::PermissionDecision,
    ) -> PreviewResult<RunSnapshot> {
        let origin = self.project_chat_origin()?;
        let path = project_chat_data::run_path(thread_id, command_id, false)?;
        if self.is_generated_project_composer() {
            return Err("Generated composer has no permission prompt.");
        }
        let body = decision.encoded(challenge)?;
        let response = http_agent()
            .post(format!("{origin}{path}/permission"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|error| match error {
                ureq::Error::StatusCode(404 | 409) => {
                    "The synthetic permission prompt expired or was already answered."
                }
                _ => project_chat_http_error(error),
            })?;
        let snapshot = decode_project_run(response, command_id, None)?;
        if snapshot.permission.is_some() || snapshot.plan.is_some() {
            return Err(project_chat_data::INVALID_RUN);
        }
        Ok(snapshot)
    }

    pub fn project_run_status(
        &self,
        thread_id: &str,
        command_id: &str,
    ) -> PreviewResult<RunSnapshot> {
        let origin = self.project_chat_origin()?;
        let path = project_chat_data::run_path(thread_id, command_id, false)?;
        let response = http_agent()
            .get(format!("{origin}{path}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(project_chat_http_error)?;
        decode_project_run(response, command_id, None)
    }

    pub fn project_run_stop(
        &self,
        thread_id: &str,
        command_id: &str,
    ) -> PreviewResult<RunSnapshot> {
        let origin = self.project_chat_origin()?;
        let path = project_chat_data::run_path(thread_id, command_id, true)?;
        let response = http_agent()
            .post(format!("{origin}{path}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .send_empty()
            .map_err(project_chat_http_error)?;
        decode_project_run(response, command_id, None)
    }

    fn project_origin(&self) -> PreviewResult<String> {
        if !self.can_edit_projects() {
            return Err("Native project metadata is not enabled in this session.");
        }
        self.project_read_origin()
    }

    fn project_read_origin(&self) -> PreviewResult<String> {
        if !self.server.ip().is_loopback() || self.server.port() == 0 {
            return Err("Use a loopback native metadata server.");
        }
        if !self.can_read_projects() {
            return Err("Native project metadata is not enabled in this session.");
        }
        Ok(format!("http://{}", self.server))
    }

    fn require_event_shell_scope(&self, expected_project: &str) -> PreviewResult<()> {
        if !self.server.ip().is_loopback()
            || self.server.port() == 0
            || !valid_cookie(&self.cookie)
            || !event_shell_data::canonical_project_id(expected_project)
            || self.writable
            || self.acp_drafts_writable
            || self.project_metadata_write
            || self.project_synthetic_chat
            || self.project_generated_composer
            || self.project_acp_drafts
        {
            return Err("Use an explicit local event-shell handoff.");
        }
        Ok(())
    }

    /// Read only the explicitly handed-off dormant event catalog. A
    /// successful generic login alone supplies neither its project scope
    /// nor a fallback to the native-projects or transcript routes.
    fn event_shell_snapshot(&self, expected_project: &str) -> PreviewResult<EventShellSnapshot> {
        self.require_event_shell_scope(expected_project)?;
        let origin = format!("http://{}", self.server);
        let mut response = http_agent()
            .get(format!("{origin}{}", event_shell_data::ENDPOINT))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("X-T3-Orchestration-Protocol", "2")
            .call()
            .map_err(|_| "Could not read the local disposable event shell.")?;
        if response.status().as_u16() != 200
            || !response
                .headers()
                .get("Content-Type")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
        {
            return Err(event_shell_data::INVALID);
        }
        let wire: event_shell_data::Wire = response
            .body_mut()
            .with_config()
            .limit(event_shell_data::MAX_BODY)
            .read_json()
            .map_err(|_| event_shell_data::INVALID)?;
        wire.checked(expected_project)
    }

    /// Attach only to the verified disposable shell from a previously read
    /// exact project snapshot; this consumes no bootstrap and makes no writes.
    fn watch_event_shell(
        &self,
        expected_project: &str,
        initial: EventShellSnapshot,
    ) -> PreviewResult<EventShellWatch> {
        self.require_event_shell_scope(expected_project)?;
        if initial.project.id != expected_project {
            return Err(event_shell_data::INVALID);
        }
        event_shell_stream::watch(self.clone(), initial)
    }

    pub fn project_snapshot(&self) -> PreviewResult<Snapshot> {
        let origin = self.project_read_origin()?;
        let mut response = http_agent()
            .get(format!("{origin}{}", project_data::API_PATH))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(project_http_error)?;
        if response.status().as_u16() != 200 {
            return Err(project_data::INVALID_SNAPSHOT);
        }
        let value: Snapshot = response
            .body_mut()
            .with_config()
            .limit(project_data::MAX_SNAPSHOT_BYTES)
            .read_json()
            .map_err(|_| project_data::INVALID_SNAPSHOT)?;
        value.checked()
    }

    /// Read only an explicitly enabled native project Git index from this
    /// Session's exact numeric loopback origin. Paths remain display labels.
    pub fn project_git_inventory(&self, project_id: &str) -> PreviewResult<ProjectGitInventory> {
        let origin = self.project_origin()?;
        let path = project_git_data::endpoint(project_id)?;
        let mut response = http_agent()
            .get(format!("{origin}{path}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(|error| match error {
                ureq::Error::StatusCode(401 | 403) => {
                    "This session cannot access the Git inventory."
                }
                ureq::Error::StatusCode(404) => {
                    "Git inventory is not enabled or the project is not linked."
                }
                ureq::Error::StatusCode(503) => "The project Git index is unavailable.",
                _ => "Could not reach the project Git inventory.",
            })?;
        if response.status().as_u16() != 200
            || !response
                .headers()
                .get("Content-Type")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
        {
            return Err(project_git_data::INVALID);
        }
        let inventory: ProjectGitInventory = response
            .body_mut()
            .with_config()
            .limit(project_git_data::MAX_BODY)
            .read_json()
            .map_err(|_| project_git_data::INVALID)?;
        inventory.checked()
    }

    pub fn project_dispatch(&self, command: &Command) -> PreviewResult<Receipt> {
        let origin = self.project_origin()?;
        let body = command.encoded()?;
        let mut response = http_agent()
            .post(format!("{origin}{}", project_data::DISPATCH_PATH))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(project_http_error)?;
        if response.status().as_u16() != 200 {
            return Err(project_data::INVALID_RECEIPT);
        }
        let value: Receipt = response
            .body_mut()
            .with_config()
            .limit(project_data::MAX_RECEIPT_BYTES)
            .read_json()
            .map_err(|_| project_data::INVALID_RECEIPT)?;
        value.checked()
    }

    // Keeping the address and cookie inside Session ensures fixture calls
    // cannot submit credentials to arbitrary URLs.
    fn acp_draft_origin(&self) -> PreviewResult<String> {
        if !self.can_save_acp_drafts() {
            return Err("Test ACP draft storage is not enabled.");
        }
        Ok(format!("http://{}", self.server))
    }

    pub fn save_acp_draft(&self, wire: Value) -> PreviewResult<String> {
        let origin = self.acp_draft_origin()?;
        let body = encode_acp_draft(&wire)?;
        let agent = http_agent();
        let mut response = agent
            .post(format!("{origin}{ACP_DRAFT_ENDPOINT}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(acp_draft_http_error)?;
        if response.status().as_u16() != 201 {
            return Err("The server did not confirm the test ACP draft save.");
        }
        let reply: SavedAcpDraftId = response
            .body_mut()
            .with_config()
            .limit(4096)
            .read_json()
            .map_err(|_| "The server returned an invalid test ACP draft receipt.")?;
        if reply.enabled
            || !valid_acp_instance_id(&reply.instance_id)
            || wire
                .get("instanceIdOverride")
                .and_then(Value::as_str)
                .is_some_and(|expected| expected != reply.instance_id)
        {
            return Err("The server returned an invalid test ACP draft receipt.");
        }
        Ok(reply.instance_id)
    }

    pub fn remove_acp_draft(&self, instance_id: &str) -> PreviewResult<()> {
        let origin = self.acp_draft_origin()?;
        if !valid_acp_instance_id(instance_id) {
            return Err("The ACP test draft ID is invalid.");
        }
        let body = encode_acp_draft(&json!({"instanceId": instance_id}))?;
        let response = http_agent()
            .post(format!("{origin}{ACP_DRAFT_ENDPOINT}/remove"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|error| match error {
                ureq::Error::StatusCode(404) => "This test ACP draft is no longer available.",
                ureq::Error::StatusCode(400 | 401 | 403) => acp_draft_http_error(error),
                _ => "Could not confirm removal of the test ACP draft.",
            })?;
        if response.status().as_u16() != 204 {
            return Err("The server did not confirm test ACP draft removal.");
        }
        Ok(())
    }

    pub fn rename_acp_draft(
        &self,
        instance_id: &str,
        expected_revision: &str,
        display_name: Option<&str>,
    ) -> PreviewResult<()> {
        let origin = self.acp_draft_origin()?;
        if !self.server.ip().is_loopback() || self.server.port() == 0 {
            return Err("Use a loopback test ACP draft server.");
        }
        let body = encode_acp_rename(instance_id, expected_revision, display_name)?;
        let response = http_agent()
            .post(format!("{origin}{ACP_DRAFT_ENDPOINT}/rename"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|error| match error {
                ureq::Error::StatusCode(404) => "This test ACP draft is no longer available.",
                ureq::Error::StatusCode(409) => {
                    "This test ACP draft changed. Refresh before renaming it again."
                }
                ureq::Error::StatusCode(400 | 401 | 403 | 413) => acp_draft_http_error(error),
                _ => "Could not confirm the test ACP draft rename.",
            })?;
        if response.status().as_u16() != 204 {
            return Err("The server did not confirm the test ACP draft rename.");
        }
        Ok(())
    }

    pub fn list_acp_drafts(&self) -> PreviewResult<Vec<SavedAcpDraft>> {
        let origin = self.acp_draft_origin()?;
        let agent = http_agent();
        let mut response = agent
            .get(format!("{origin}{ACP_DRAFT_ENDPOINT}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(acp_draft_http_error)?;
        if response.status().as_u16() != 200 {
            return Err("The server did not return the test ACP drafts.");
        }
        let reply: SavedAcpDrafts = response
            .body_mut()
            .with_config()
            .limit(ACP_DRAFT_REPLY_LIMIT)
            .read_json()
            .map_err(|_| "The server returned an invalid test ACP draft list.")?;
        validate_saved_acp_drafts(reply.drafts)
    }

    fn acp_turn_origin(&self) -> PreviewResult<String> {
        if !self.can_send() {
            return Err("This test session cannot send ACP turns.");
        }
        Ok(format!("http://{}", self.server))
    }

    pub fn fixture_acp_enabled(&self) -> bool {
        let Ok(origin) = self.acp_turn_origin() else {
            return false;
        };
        let agent = http_agent();
        let Ok(mut response) = agent
            .get(format!("{origin}{ACP_TURN_ENDPOINT}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
        else {
            return false;
        };
        response.status().as_u16() == 200
            && response
                .body_mut()
                .with_config()
                .limit(1024)
                .read_json::<FixtureAcpCapability>()
                .is_ok_and(|value| value.enabled)
    }

    pub fn start_fixture_acp(&self, draft: &Draft) -> PreviewResult<AcpTurnSnapshot> {
        let origin = self.acp_turn_origin()?;
        let body = acp_turn_payload(draft)?;
        let agent = http_agent();
        let mut response = agent
            .post(format!("{origin}{ACP_TURN_ENDPOINT}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(acp_turn_http_error)?;
        if response.status().as_u16() != 202 {
            return Err("The server did not confirm the ACP test turn.");
        }
        AcpTurnSnapshot::decode(response.body_mut(), &draft.id)
    }

    pub fn read_fixture_acp(&self, draft: &Draft) -> PreviewResult<AcpTurnSnapshot> {
        self.fixture_acp_snapshot(draft, false)
    }

    pub fn cancel_fixture_acp(&self, draft: &Draft) -> PreviewResult<AcpTurnSnapshot> {
        self.fixture_acp_snapshot(draft, true)
    }

    fn fixture_acp_snapshot(&self, draft: &Draft, cancel: bool) -> PreviewResult<AcpTurnSnapshot> {
        let origin = self.acp_turn_origin()?;
        if !valid_acp_turn_id_for_choice(&draft.id, draft.acp_profile(), draft.acp_model()) {
            return Err("The ACP test turn ID is invalid.");
        }
        let url = format!("{origin}{ACP_TURN_ENDPOINT}/{}", draft.id);
        let agent = http_agent();
        let (expected, result) = if cancel {
            (
                202,
                agent
                    .post(format!("{url}/cancel"))
                    .header("Origin", &origin)
                    .header("Cookie", &self.cookie)
                    .send_empty(),
            )
        } else {
            (
                200,
                agent
                    .get(&url)
                    .header("Origin", &origin)
                    .header("Cookie", &self.cookie)
                    .call(),
            )
        };
        let mut response = result.map_err(acp_turn_http_error)?;
        if response.status().as_u16() != expected {
            return Err("The server returned an invalid ACP test turn.");
        }
        AcpTurnSnapshot::decode(response.body_mut(), &draft.id)
    }

    fn socket(&self) -> PreviewResult<WebSocket<TcpStream>> {
        self.socket_with_limits(64 * 1024, TIMEOUT)
    }

    fn socket_with_limits(
        &self,
        max_frame: usize,
        timeout: Duration,
    ) -> PreviewResult<WebSocket<TcpStream>> {
        let server = self.server;
        let origin = format!("http://{server}");
        let agent = http_agent_with_timeout(timeout);
        let ticket: Ticket = agent
            .post(format!("{origin}/api/auth/websocket-ticket/rpc"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .send_empty()
            .map_err(|_| "The test server did not grant an RPC ticket.")?
            .body_mut()
            .with_config()
            .limit(4096)
            .read_json()
            .map_err(|_| "The RPC ticket response was invalid.")?;
        if !token(&ticket.ticket) {
            return Err("The RPC ticket response was invalid.");
        }
        let mut request = format!(
            "ws://{server}/ws?orchestrationProtocol=2&wsTicket={}",
            ticket.ticket
        )
        .into_client_request()
        .map_err(|_| "The test socket address was invalid.")?;
        request.headers_mut().insert(
            "Origin",
            origin
                .parse()
                .map_err(|_| "The test server origin was invalid.")?,
        );
        let socket = TcpStream::connect_timeout(&server, timeout)
            .and_then(|socket| {
                socket.set_read_timeout(Some(timeout))?;
                socket.set_write_timeout(Some(timeout))?;
                Ok::<_, io::Error>(socket)
            })
            .map_err(|_| "The test socket was unavailable.")?;
        let config = WebSocketConfig::default()
            .max_frame_size(Some(max_frame))
            .max_message_size(Some(max_frame));
        let (ws, _) = client_with_config(request, socket, Some(config))
            .map_err(|_| "The test socket rejected the RPC ticket.")?;
        Ok(ws)
    }

    pub fn watch(&self, initial: Transcript) -> PreviewResult<async_channel::Receiver<LiveUpdate>> {
        // Each window owns one receiver; dropping it stops the worker, including
        // during an idle socket read or on the next bounded connection timeout.
        let (tx, rx) = async_channel::bounded(4);
        let session = self.clone();
        thread::Builder::new()
            .name("native-test-live".into())
            .spawn(move || session.watch_loop(initial, tx))
            .map_err(|_| "Could not start live test updates.")?;
        Ok(rx)
    }

    fn watch_loop(&self, mut current: Transcript, updates: async_channel::Sender<LiveUpdate>) {
        let mut attempts = 0;
        while !updates.is_closed() {
            let connection_started = Instant::now();
            let mut synchronized = false;
            let result = self.watch_once(&mut current, &updates, &mut synchronized);
            if updates.is_closed() || result.is_ok() {
                break;
            }
            if synchronized && connection_started.elapsed() > TIMEOUT {
                attempts = 0;
            }
            if attempts == 3 {
                let _ = updates.send_blocking(LiveUpdate::Disconnected);
                break;
            }
            if updates.send_blocking(LiveUpdate::Reconnecting).is_err() {
                break;
            }
            // 0.5s, 1s, then 2s between failures; bail early when the window drops.
            let ticks = 2usize << attempts;
            attempts += 1;
            for _ in 0..ticks {
                if updates.is_closed() {
                    return;
                }
                thread::sleep(LIVE_POLL);
            }
        }
    }

    fn watch_once(
        &self,
        current: &mut Transcript,
        updates: &async_channel::Sender<LiveUpdate>,
        synchronized: &mut bool,
    ) -> PreviewResult<()> {
        let mut ws = self.socket()?;
        ws.get_mut()
            .set_read_timeout(Some(LIVE_POLL))
            .map_err(|_| "Could not set the live read timeout.")?;
        ws.send(message(json!({
            "_tag":"Request","id":LIVE_ID,"tag":"orchestration.subscribeThread",
            "payload":{
                "threadId":THREAD_ID,
                "afterSequence":current.sequence,
                "requestCompletionMarker":true,
                "acceptBoundedSnapshot":true,
                "acceptCompactTurnItems":true,
            },
        })))
        .map_err(|_| "Could not subscribe to live test updates.")?;
        let started = Instant::now();
        let mut last_inbound = started;
        let mut ping = None;
        while !updates.is_closed() {
            if !*synchronized && started.elapsed() >= TIMEOUT {
                return Err("Live test updates did not synchronize.");
            }
            if ping.is_some_and(|time: Instant| time.elapsed() >= TIMEOUT) {
                return Err("Live test updates stopped responding.");
            }
            match ws.read() {
                Ok(Message::Text(raw)) => {
                    last_inbound = Instant::now();
                    let frame: Value = serde_json::from_str(raw.as_str())
                        .map_err(|_| "Invalid live test update.")?;
                    if frame["_tag"] == "Pong" {
                        ping = None;
                        continue;
                    }
                    if frame["_tag"] != "Chunk" || frame["requestId"] != LIVE_ID {
                        return Err("The server ended live test updates.");
                    }
                    let mut changed = false;
                    let mut ready = false;
                    for item in frame["values"]
                        .as_array()
                        .ok_or("Invalid live test update.")?
                    {
                        match item["kind"].as_str() {
                            Some("synchronized") => {
                                ready = !*synchronized;
                                *synchronized = true;
                            }
                            Some("snapshot") => {
                                // The original server may fall back to a full snapshot for a stale cursor.
                                let snapshot = decode_snapshot(item)?;
                                if snapshot.sequence < current.sequence {
                                    return Err("Live test history moved backwards.");
                                }
                                changed |= current.read_if_current(snapshot);
                            }
                            Some("event") => changed |= current.apply(item)?,
                            _ => return Err("Invalid live test update."),
                        }
                    }
                    ws.send(message(json!({"_tag":"Ack","requestId":LIVE_ID})))
                        .map_err(|_| "Could not acknowledge a live test update.")?;
                    if *synchronized && (ready || changed) {
                        let update = if ready {
                            LiveUpdate::Connected(current.clone())
                        } else {
                            LiveUpdate::Changed(current.clone())
                        };
                        if updates.send_blocking(update).is_err() {
                            break;
                        }
                    }
                }
                Ok(Message::Ping(_) | Message::Pong(_)) => {
                    ws.flush().map_err(|_| "The live test connection ended.")?;
                }
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    if ping.is_none() && last_inbound.elapsed() >= LIVE_IDLE {
                        ws.send(message(json!({"_tag":"Ping"})))
                            .map_err(|_| "The live test connection ended.")?;
                        ping = Some(Instant::now());
                    }
                }
                _ => return Err("The live test connection ended."),
            }
        }

        let _ = ws.send(message(
            json!({"_tag":"Interrupt","requestId":LIVE_ID,"interruptors":[]}),
        ));
        let _ = ws.close(None);
        Ok(())
    }

    pub fn send_and_read(&self, draft: &Draft) -> PreviewResult<Transcript> {
        if !self.can_send() {
            return Err(
                "This session is read-only. Start the server with --test-turn-submit to enable test sends.",
            );
        }
        let mut ws = self.socket()?;
        ws.send(message(json!({
            "_tag":"Request","id":SEND_ID,"tag":"orchestration.dispatchCommand",
            "payload":{
                "type":"message.dispatch","commandId":draft.id,
                "threadId":THREAD_ID,"messageId":format!("user-{}",draft.id),
                "text":draft.text,"createdBy":"user","creationSource":"web",
                "attachments":[],"dispatchMode":{"type":"start_immediately"}
            },
        })))
        .map_err(|_| "Could not send the test message. Retry to confirm.")?;
        let receipt = read_frame(&mut ws)?;
        if receipt["_tag"] != "Exit" || receipt["requestId"] != SEND_ID {
            return Err("Could not confirm the test message. Retry to confirm.");
        }
        if receipt["exit"]["_tag"] == "Failure" {
            return Err("The server rejected the test message. Edit it or try again.");
        }
        if receipt["exit"]["_tag"] != "Success"
            || receipt["exit"]["value"]["sequence"].as_u64().is_none()
        {
            return Err("Could not confirm the test message. Retry to confirm.");
        }
        let _ = ws.close(None);
        let snapshot = self.transcript().map_err(
            |_| "Message saved, but chat refresh failed. Retry to refresh without duplicating it.",
        )?;
        Ok(snapshot)
    }

    pub fn search_registry(
        &self,
        query: &str,
    ) -> PreviewResult<crate::provider_ui::RegistryResults> {
        use crate::provider_ui::{REGISTRY_LIMIT, decode_registry, query as validate_query};
        let query = validate_query(query)?;
        const ID: &str = "native-registry";
        let mut socket = self
            .socket()
            .map_err(|_| "Cannot reach the local test registry. No external network was used.")?;
        socket
            .send(message(json!({
                "_tag":"Request", "id":ID, "tag":"server.searchAcpRegistry",
                "payload":{"query":query, "limit":REGISTRY_LIMIT},
            })))
            .map_err(|_| "Could not send the local registry search.")?;
        let result = read_frame(&mut socket)?;
        let _ = socket.close(None);
        decode_registry(&result, ID)
    }

    pub fn providers(&self) -> PreviewResult<Vec<crate::provider_ui::Provider>> {
        const ID: &str = "native-providers";
        let mut socket = self.socket()?;
        socket
            .send(message(json!({
                "_tag":"Request", "id":ID, "tag":"server.getConfig", "payload":{},
            })))
            .map_err(|_| "Could not request local provider metadata.")?;
        let result = read_frame(&mut socket)?;
        let _ = socket.close(None);
        if result["_tag"] != "Exit"
            || result["requestId"] != ID
            || result["exit"]["_tag"] != "Success"
        {
            return Err("Provider metadata is not available on this Rust server.");
        }
        crate::provider_ui::decode_config(&result["exit"]["value"])
    }

    pub fn sidebar(&self) -> PreviewResult<crate::sidebar::Sidebar> {
        let origin = format!("http://{}", self.server);
        let body: Value = http_agent()
            .get(format!("{origin}/api/orchestration/shell"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("X-T3-Orchestration-Protocol", "2")
            .call()
            .map_err(|_| "Could not load the local fixture sidebar.")?
            .body_mut()
            .with_config()
            .limit(32 * 1024)
            .read_json()
            .map_err(|_| "The server returned invalid fixture sidebar data.")?;
        crate::sidebar::decode(body, THREAD_ID)
    }

    // Read only the fixed loopback metadata endpoint. No caller supplies an
    // address or path, and nothing interprets the returned names as OS paths.
    pub fn workspace_entries(&self) -> PreviewResult<Vec<WorkspaceEntry>> {
        if !self.server.ip().is_loopback() || self.server.port() == 0 {
            return Err("Use a loopback test workspace server.");
        }
        let origin = format!("http://{}", self.server);
        let mut response = http_agent()
            .get(format!("{origin}{WORKSPACE_ENDPOINT}"))
            .header("Cookie", &self.cookie)
            .header("Origin", &origin)
            .call()
            .map_err(|error| match error {
                ureq::Error::StatusCode(404) => "Test workspace files are not enabled.",
                ureq::Error::StatusCode(401 | 403) => {
                    "The test session cannot read workspace files."
                }
                _ => "Could not load the test workspace files.",
            })?;
        if response.status().as_u16() != 200 {
            return Err("The server did not return test workspace files.");
        }
        let wire: WorkspaceEntries = response
            .body_mut()
            .with_config()
            .limit(WORKSPACE_REPLY_LIMIT)
            .read_json()
            .map_err(|_| INVALID_WORKSPACE)?;
        validate_workspace_entries(wire.entries)
    }

    pub fn workspace_preview(&self, path: &str) -> PreviewResult<WorkspacePreview> {
        if !self.server.ip().is_loopback() || self.server.port() == 0 {
            return Err("Use a loopback test workspace server.");
        }
        if !known_workspace_preview(path) {
            return Err("Only the sample workspace files can be previewed.");
        }
        let origin = format!("http://{}", self.server);
        let mut response = http_agent()
            .get(format!("{origin}{WORKSPACE_PREVIEW_ENDPOINT}"))
            .header("Cookie", &self.cookie)
            .header("Origin", &origin)
            .query("path", path)
            .call()
            .map_err(|error| match error {
                ureq::Error::StatusCode(404) => "This sample file is not available.",
                ureq::Error::StatusCode(401 | 403) => {
                    "The test session cannot read workspace files."
                }
                _ => "Could not load the sample file preview.",
            })?;
        if response.status().as_u16() != 200 {
            return Err("The server did not return a sample file preview.");
        }
        let wire: WorkspacePreview = response
            .body_mut()
            .with_config()
            .limit(WORKSPACE_REPLY_LIMIT)
            .read_json()
            .map_err(|_| INVALID_WORKSPACE)?;
        validate_workspace_preview(path, wire)
    }

    pub fn transcript(&self) -> PreviewResult<Transcript> {
        decode_snapshot(&self.get_thread_route("bounded", "compactTurnItems", "1")?)
    }

    pub fn older_history(&self, cursor: &str) -> PreviewResult<HistoryPage> {
        if !valid_cursor(cursor) {
            return Err("The older-history cursor is invalid.");
        }
        let body = self.get_thread_route("history", "cursor", cursor)?;
        let invalid = "The server returned invalid older history.";
        if body["snapshotSequence"].as_u64().is_none() {
            return Err(invalid);
        }
        let messages = decode_rows(&body["items"])?;
        let next_cursor = decode_cursor(&body, "nextCursor")?;
        if next_cursor.as_deref() == Some(cursor) {
            return Err("The older-history cursor did not advance.");
        }
        Ok(HistoryPage {
            messages,
            next_cursor,
        })
    }

    pub fn load_all_older(&self, cursor: &str) -> PreviewResult<HistoryBatch> {
        collect_history_batch(cursor, |requested| self.older_history(requested))
    }

    fn get_thread_route(
        &self,
        route: &'static str,
        name: &'static str,
        value: &str,
    ) -> PreviewResult<Value> {
        let origin = format!("http://{}", self.server);
        http_agent()
            .get(format!(
                "{origin}/api/orchestration/threads/{THREAD_ID}/{route}"
            ))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("X-T3-Orchestration-Protocol", "2")
            .query(name, value)
            .call()
            .map_err(
                |_| "Could not load the test transcript. Check the local session and try again.",
            )?
            .body_mut()
            .with_config()
            .limit(64 * 1024)
            .read_json()
            .map_err(|_| "The server returned invalid test history.")
    }
}

fn read_frame(ws: &mut WebSocket<TcpStream>) -> PreviewResult<Value> {
    for _ in 0..8 {
        match ws
            .read()
            .map_err(|_| "The test connection ended before a reply arrived.")?
        {
            Message::Text(frame) => {
                return serde_json::from_str(frame.as_str())
                    .map_err(|_| "The test server returned an invalid RPC frame.");
            }
            Message::Ping(_) | Message::Pong(_) => {
                ws.flush().map_err(|_| "The test socket disconnected.")?
            }
            _ => return Err("The test connection ended before a reply arrived."),
        }
    }
    Err("The test server did not send an RPC reply.")
}

fn message(value: Value) -> Message {
    Message::Text(value.to_string().into())
}

fn token(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_cookie(value: &str) -> bool {
    value.split_once('=').is_some_and(|(name, secret)| {
        name.starts_with("t3_native_")
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && token(secret)
    })
}

fn valid_cursor(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Default)]
struct HistoryBudget {
    rows: usize,
    bytes: usize,
}

impl HistoryBudget {
    fn include(&mut self, message: &TranscriptMessage) -> bool {
        // A decoded history page is independently capped on the wire. Keep
        // retained source/identifier data within the fixture's full budget too.
        let Some(bytes) = self
            .bytes
            .checked_add(message.id.len())
            .and_then(|bytes| bytes.checked_add(message.text.len()))
        else {
            return false;
        };
        if self.rows >= HISTORY_BATCH_MAX_ROWS || bytes > HISTORY_BATCH_MAX_BYTES {
            return false;
        }
        self.rows += 1;
        self.bytes = bytes;
        true
    }
}

fn collect_history_batch(
    start_cursor: &str,
    mut read_page: impl FnMut(&str) -> PreviewResult<HistoryPage>,
) -> PreviewResult<HistoryBatch> {
    if !valid_cursor(start_cursor) {
        return Err("The older-history cursor is invalid.");
    }
    let mut cursor = start_cursor.to_owned();
    let mut visited = HashSet::with_capacity(HISTORY_BATCH_MAX_PAGES);
    let mut messages = Vec::new();
    let mut budget = HistoryBudget::default();
    for _ in 0..HISTORY_BATCH_MAX_PAGES {
        if !visited.insert(cursor.clone()) {
            return Err("The older-history cursor chain repeated.");
        }
        let page = read_page(&cursor)?;
        for message in page.messages {
            if !budget.include(&message) {
                return Err(HISTORY_BATCH_TOO_LARGE);
            }
            messages.push(message);
        }
        match page.next_cursor {
            Some(next) if valid_cursor(&next) && !visited.contains(&next) => cursor = next,
            Some(next) if visited.contains(&next) => {
                return Err("The older-history cursor chain repeated.");
            }
            Some(_) => return Err("The server returned an invalid history cursor."),
            None => {
                return Ok(HistoryBatch {
                    start_cursor: start_cursor.to_owned(),
                    messages,
                });
            }
        }
    }
    Err(HISTORY_BATCH_TOO_LARGE)
}

fn decode_cursor(body: &Value, key: &str) -> PreviewResult<Option<String>> {
    let invalid = "The server returned an invalid history cursor.";
    match (body["hasMoreHistory"].as_bool(), body.get(key)) {
        (Some(true), Some(Value::String(cursor))) if valid_cursor(cursor) => {
            Ok(Some(cursor.clone()))
        }
        (Some(false) | None, Some(Value::Null) | None) => Ok(None),
        _ => Err(invalid),
    }
}

fn decode_snapshot(item: &Value) -> PreviewResult<Transcript> {
    let invalid = "The test server did not send a valid transcript snapshot.";
    let thread = &item["projection"]["thread"];
    if item.get("kind").is_some_and(|kind| kind != "snapshot") || thread["id"] != THREAD_ID {
        return Err(invalid);
    }
    let sequence = item["snapshotSequence"].as_u64().ok_or(invalid)?;
    let title = thread["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(invalid)?
        .to_owned();
    let messages = decode_rows(&item["projection"]["visibleTurnItems"])?;
    Ok(Transcript {
        sequence,
        title,
        messages,
        history_cursor: decode_cursor(item, "historyCursor")?,
    })
}

fn decode_rows(value: &Value) -> PreviewResult<Vec<TranscriptMessage>> {
    let invalid = "The test server did not send valid transcript rows.";
    let mut messages = Vec::new();
    for row in value.as_array().ok_or(invalid)? {
        if let Some(message) = decode_message(&row["item"])? {
            if messages
                .iter()
                .any(|prior: &TranscriptMessage| prior.id == message.id)
            {
                return Err(invalid);
            }
            messages.push(message);
        }
    }
    sort_rows(&mut messages);
    Ok(messages)
}

fn sort_rows(rows: &mut [TranscriptMessage]) {
    rows.sort_unstable_by(|a, b| a.ordinal.cmp(&b.ordinal).then_with(|| a.id.cmp(&b.id)));
}

fn decode_message(item: &Value) -> PreviewResult<Option<TranscriptMessage>> {
    let invalid = "Invalid live transcript message.";
    let author = match item["type"].as_str() {
        Some("user_message") => "You",
        Some("assistant_message") => "Assistant",
        _ => return Ok(None),
    };
    let id = item["id"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(invalid)?
        .to_owned();
    let text = item["text"].as_str().ok_or(invalid)?.to_owned();
    let ordinal = item["ordinal"].as_u64().ok_or(invalid)?;
    Ok(Some(TranscriptMessage {
        id,
        ordinal,
        author,
        text,
    }))
}

impl Transcript {
    /// Find the actual durable assistant row, not a transient output or a
    /// different turn with identical text. Used to retire the temporary panel
    /// only once the committed row is already visible in the transcript.
    pub fn acp_reply_text(&self, turn_id: &str) -> Option<&str> {
        if !valid_acp_turn_id(turn_id) {
            return None;
        }
        self.messages
            .iter()
            .find(|row| {
                row.author == "Assistant"
                    && row
                        .id
                        .strip_prefix("fixture-item:fixture-reply:acp-fixture:")
                        == Some(turn_id)
            })
            .map(|row| row.text.as_str())
    }

    pub fn has_acp_reply(&self, turn_id: &str) -> bool {
        self.acp_reply_text(turn_id).is_some()
    }

    fn apply(&mut self, envelope: &Value) -> PreviewResult<bool> {
        let invalid = "Invalid live test update sequence.";
        let sequence = envelope["sequence"].as_u64().ok_or(invalid)?;
        if sequence <= self.sequence {
            return Ok(false);
        }
        if Some(sequence) != self.sequence.checked_add(1) {
            return Err(invalid);
        }
        let event = &envelope["event"];
        if event["threadId"] != THREAD_ID {
            return Err("Received a live update for an unrelated thread.");
        }
        let mut changed = false;
        if event["type"] == "turn-item.updated"
            && let Some(message) = decode_message(&event["payload"])?
        {
            if let Some(old) = self.messages.iter_mut().find(|old| old.id == message.id) {
                changed = *old != message;
                *old = message;
            } else {
                self.messages.push(message);
                sort_rows(&mut self.messages);
                changed = true;
            }
        }
        self.sequence = sequence;
        Ok(changed)
    }

    pub fn read_if_current(&mut self, other: Self) -> bool {
        if other.sequence < self.sequence {
            return false;
        }
        let mut changed = self.sequence != other.sequence || self.title != other.title;
        self.sequence = other.sequence;
        self.title = other.title;
        // A bounded snapshot only knows the most recent rows. It cannot evict
        // older pages or replace our next page cursor.
        for row in other.messages {
            if let Some(existing) = self.messages.iter_mut().find(|item| item.id == row.id) {
                if *existing != row {
                    *existing = row;
                    changed = true;
                }
            } else {
                self.messages.push(row);
                changed = true;
            }
        }
        if changed {
            sort_rows(&mut self.messages);
        }
        changed
    }

    pub fn prepend_history_batch(&mut self, batch: HistoryBatch) -> bool {
        if self.history_cursor.as_deref() != Some(batch.start_cursor.as_str()) {
            return false;
        }
        let mut budget = HistoryBudget::default();
        let mut known = HashSet::with_capacity(HISTORY_BATCH_MAX_ROWS);
        for message in &self.messages {
            if !budget.include(message) {
                return false;
            }
            known.insert(message.id.clone());
        }
        // Stage all changes before moving the cursor or touching existing rows.
        // Loaded/live rows win; for overlaps in earlier pages, prefer the
        // first (nearest) page's copy.
        let mut additions = Vec::with_capacity(batch.messages.len());
        for message in batch.messages {
            if known.insert(message.id.clone()) {
                if !budget.include(&message) {
                    return false;
                }
                additions.push(message);
            }
        }
        self.messages.extend(additions);
        sort_rows(&mut self.messages);
        self.history_cursor = None;
        true
    }

    pub fn prepend_history(&mut self, requested_cursor: &str, page: HistoryPage) -> bool {
        if self.history_cursor.as_deref() != Some(requested_cursor) {
            return false;
        }
        // A slow history request can't overwrite newer live rows or advance
        // the independent live resume sequence.
        for row in page.messages {
            if !self.messages.iter().any(|item| item.id == row.id) {
                self.messages.push(row);
            }
        }
        self.history_cursor = page.next_cursor;
        sort_rows(&mut self.messages);
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn generated_run_queries_are_mutually_exclusive_and_ordinary_send_stays_unchanged() {
        assert_eq!(super::PreviewRunKind::Standard.suffix(), "");
        assert_eq!(
            super::PreviewRunKind::Permission.suffix(),
            "?permission=fixture"
        );
        assert_eq!(super::PreviewRunKind::Plan.suffix(), "?plan=fixture");
    }

    use super::*;

    #[test]
    fn rejects_a_mismatched_snapshot_and_malformed_assistant_item() {
        let mut snapshot = json!({
            "kind":"snapshot","snapshotSequence":1,"projection":{
                "thread":{"id":THREAD_ID,"title":"Example"},
                "visibleTurnItems":[{"item":{"id":"first","ordinal":1,"type":"assistant_message","text":"Hello"}}],
            }
        });
        assert_eq!(
            decode_snapshot(&snapshot).unwrap(),
            Transcript {
                sequence: 1,
                history_cursor: None,
                title: "Example".into(),
                messages: vec![TranscriptMessage {
                    id: "first".into(),
                    ordinal: 1,
                    author: "Assistant",
                    text: "Hello".into()
                }]
            }
        );
        snapshot["projection"]["visibleTurnItems"][0]["item"]["text"] = json!(15);
        assert!(decode_snapshot(&snapshot).is_err());
        snapshot["projection"]["thread"]["id"] = json!("another-thread");
        assert!(decode_snapshot(&snapshot).is_err());
    }

    #[test]
    fn live_replay_is_ordered_and_upserts_existing_rows() {
        let mut transcript = Transcript {
            sequence: 5,
            history_cursor: None,
            title: "Test".into(),
            messages: vec![],
        };
        let event = |sequence, text| {
            json!({
                "kind":"event","sequence":sequence,"event":{
                     "type":"turn-item.updated","threadId":THREAD_ID,
                     "payload":{"id":"one","ordinal":6,"type":"assistant_message","text":text},
                },
            })
        };
        assert!(transcript.apply(&event(7, "gap")).is_err());
        assert_eq!(transcript.sequence, 5);
        assert!(transcript.apply(&event(6, "first")).unwrap());
        assert!(!transcript.apply(&event(6, "duplicate")).unwrap());
        assert_eq!(transcript.messages[0].text, "first");
        let stale = transcript.clone();
        assert!(transcript.apply(&event(7, "updated")).unwrap());
        assert!(!transcript.read_if_current(stale));
        assert_eq!(transcript.messages.len(), 1);
        assert_eq!(transcript.messages[0].text, "updated");
    }

    #[test]
    fn acp_reply_identity_is_independent_of_text_and_waits_for_the_committed_row() {
        let draft = Draft::new("ACP fixture text".into()).unwrap();
        let other = Draft::new("ACP fixture text".into()).unwrap();
        let row_id = |turn: &str| format!("fixture-item:fixture-reply:acp-fixture:{turn}");
        let original = json!({
            "kind": "snapshot",
            "snapshotSequence": 3,
            "projection": {
                "thread": {"id": THREAD_ID, "title": "Example"},
                "visibleTurnItems": [
                    {"item": {"id": row_id(&other.id), "ordinal": 2,
                              "type": "assistant_message", "text": "identical"}},
                    {"item": {"id": row_id(&draft.id), "ordinal": 3,
                              "type": "user_message", "text": "identical"}}
                ]
            }
        });
        let stale = decode_snapshot(&original).unwrap();
        let mut transcript = stale.clone();
        assert!(transcript.has_acp_reply(&other.id));
        assert!(!transcript.has_acp_reply(&draft.id));
        assert_eq!(transcript.acp_reply_text(&draft.id), None);
        assert_eq!(transcript.acp_reply_text("not-a-turn-id"), None);
        assert!(
            transcript
                .apply(&json!({
                    "kind": "event",
                    "sequence": 4,
                    "event": {
                        "type": "turn-item.updated", "threadId": THREAD_ID,
                        "payload": {"id": row_id(&draft.id), "ordinal": 4,
                                    "type": "assistant_message", "text": "identical"}
                    }
                }))
                .unwrap()
        );
        assert!(!transcript.read_if_current(stale));
        assert!(transcript.has_acp_reply(&draft.id));
        assert_eq!(transcript.acp_reply_text(&draft.id), Some("identical"));
    }

    #[test]
    fn older_pages_survive_new_snapshots_and_stale_loads_do_not_rewind() {
        let row = |ordinal, text: &str| TranscriptMessage {
            id: format!("id-{ordinal}"),
            ordinal,
            author: "You",
            text: text.into(),
        };
        let mut recent = Transcript {
            sequence: 4,
            title: "Fixture".into(),
            history_cursor: Some("old".into()),
            messages: vec![row(3, "third-live"), row(4, "fourth")],
        };
        let page = HistoryPage {
            messages: vec![row(2, "second"), row(1, "first"), row(3, "third-stale")],
            next_cursor: None,
        };
        assert!(recent.prepend_history("old", page));
        assert_eq!(recent.sequence, 4);
        assert!(!recent.prepend_history(
            "old",
            HistoryPage {
                messages: vec![],
                next_cursor: Some("stale".into())
            }
        ));
        let newer = Transcript {
            sequence: 5,
            title: "Fixture".into(),
            history_cursor: Some("newer-bounded".into()),
            messages: vec![row(4, "fourth"), row(5, "fifth")],
        };
        assert!(recent.read_if_current(newer));
        assert!(recent.history_cursor.is_none());
        assert_eq!(
            recent
                .messages
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            ["first", "second", "third-live", "fourth", "fifth"]
        );
    }

    fn history_row(ordinal: u64, text: &str) -> TranscriptMessage {
        TranscriptMessage {
            id: format!("id-{ordinal}"),
            ordinal,
            author: "You",
            text: text.into(),
        }
    }

    #[test]
    fn history_batch_merges_entire_chain_without_replacing_live_rows_or_sequence() {
        let mut cursors = Vec::new();
        let batch = collect_history_batch("previous", |cursor| {
            cursors.push(cursor.to_owned());
            match cursor {
                "previous" => Ok(HistoryPage {
                    messages: vec![
                        history_row(4, "fourth-stale"),
                        history_row(3, "third-near"),
                        history_row(2, "second"),
                    ],
                    next_cursor: Some("earliest".into()),
                }),
                "earliest" => Ok(HistoryPage {
                    messages: vec![history_row(3, "third-older"), history_row(1, "first")],
                    next_cursor: None,
                }),
                _ => panic!("unexpected cursor"),
            }
        })
        .unwrap();
        assert_eq!(cursors, ["previous", "earliest"]);

        let mut current = Transcript {
            sequence: 42,
            title: "Fixture".into(),
            history_cursor: Some("previous".into()),
            messages: vec![history_row(4, "fourth-live"), history_row(5, "fifth")],
        };
        assert!(current.prepend_history_batch(batch));
        assert_eq!(current.sequence, 42);
        assert_eq!(current.title, "Fixture");
        assert_eq!(current.history_cursor, None);
        assert_eq!(
            current
                .messages
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            ["first", "second", "third-near", "fourth-live", "fifth"],
        );
    }

    #[test]
    fn history_merge_leaves_transcript_untouched_if_stale_or_over_budget() {
        let batch = |start| {
            collect_history_batch(start, |_| {
                Ok(HistoryPage {
                    messages: vec![history_row(1, "old")],
                    next_cursor: None,
                })
            })
            .unwrap()
        };
        let mut current = Transcript {
            sequence: 12,
            title: "Fixture".into(),
            history_cursor: Some("current".into()),
            messages: vec![history_row(9, "live")],
        };
        let before = current.clone();
        assert!(!current.prepend_history_batch(batch("stale")));
        assert_eq!(current, before);

        current.messages = (2..=HISTORY_BATCH_MAX_ROWS as u64 + 1)
            .map(|ordinal| history_row(ordinal, "loaded"))
            .collect();
        let before = current.clone();
        assert!(!current.prepend_history_batch(batch("current")));
        assert_eq!(current, before);
    }

    #[test]
    fn history_collection_rejects_cycles_invalid_cursors_and_incomplete_chains() {
        let mut reads = Vec::new();
        let cycle = collect_history_batch("first", |cursor| {
            reads.push(cursor.to_owned());
            Ok(HistoryPage {
                messages: vec![],
                next_cursor: Some(if cursor == "first" { "second" } else { "first" }.into()),
            })
        });
        assert!(matches!(
            cycle,
            Err("The older-history cursor chain repeated.")
        ));
        assert_eq!(reads, ["first", "second"]);
        assert!(
            collect_history_batch("../invalid", |_| panic!("attempted a history read")).is_err()
        );
        assert!(
            collect_history_batch("first", |_| Ok(HistoryPage {
                messages: vec![],
                next_cursor: Some("../invalid".into()),
            }))
            .is_err()
        );

        let mut total = 0;
        let unending = collect_history_batch("first", |_| {
            total += 1;
            Ok(HistoryPage {
                messages: vec![],
                next_cursor: Some(format!("next-{total}")),
            })
        });
        assert!(matches!(unending, Err(HISTORY_BATCH_TOO_LARGE)));
        assert_eq!(total, HISTORY_BATCH_MAX_PAGES);

        total = 0;
        let final_page = collect_history_batch("first", |_| {
            total += 1;
            Ok(HistoryPage {
                messages: vec![],
                next_cursor: (total < HISTORY_BATCH_MAX_PAGES).then(|| format!("next-{total}")),
            })
        });
        assert!(final_page.is_ok());
        assert_eq!(total, HISTORY_BATCH_MAX_PAGES);
    }

    #[test]
    fn history_collection_bounds_rows_and_bytes_across_multiple_pages() {
        let rows = collect_history_batch("first", |cursor| {
            Ok(HistoryPage {
                messages: if cursor == "first" {
                    (1..=HISTORY_BATCH_MAX_ROWS as u64)
                        .map(|ordinal| history_row(ordinal, "row"))
                        .collect()
                } else {
                    vec![history_row(HISTORY_BATCH_MAX_ROWS as u64 + 1, "row")]
                },
                next_cursor: (cursor == "first").then(|| "extra".into()),
            })
        });
        assert!(matches!(rows, Err(HISTORY_BATCH_TOO_LARGE)));

        let bytes = collect_history_batch("first", |cursor| {
            Ok(HistoryPage {
                messages: vec![history_row(
                    if cursor == "first" { 2 } else { 1 },
                    &"x".repeat(HISTORY_BATCH_MAX_BYTES / 2),
                )],
                next_cursor: (cursor == "first").then(|| "extra".into()),
            })
        });
        assert!(matches!(bytes, Err(HISTORY_BATCH_TOO_LARGE)));
    }

    #[test]
    fn accepts_only_opaque_url_safe_history_cursors() {
        assert!(valid_cursor("abcd_123-4"));
        assert!(!valid_cursor("a&extra=param"));
        assert!(!valid_cursor(&"a".repeat(4097)));
    }

    #[test]
    fn fixture_acp_turn_ids_and_text_are_bounded_and_literal() {
        let draft = Draft::new(format!("x{}", "\u{1}".repeat(511))).unwrap();
        assert!(valid_acp_turn_id(&draft.id));
        let body = acp_turn_payload(&draft).unwrap();
        assert!(body.len() > 1024 && body.len() <= ACP_TURN_REQUEST_LIMIT);
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["id"], draft.id);
        assert_eq!(value["text"], draft.text);
        for id in [
            "/../bad",
            "%2f",
            &draft.id.to_uppercase(),
            "00000000-0000-0000-0000-000000000000",
        ] {
            assert!(!valid_acp_turn_id(id));
        }
        assert!(
            acp_turn_payload(&Draft {
                text: "x".repeat(513),
                ..draft.clone()
            })
            .is_err()
        );
        assert!(
            acp_turn_payload(&Draft {
                id: "invalid".into(),
                ..draft
            })
            .is_err()
        );
    }

    #[test]
    fn fixture_model_selection_binds_payload_and_replay_identity() {
        let baseline = Draft::for_acp_choice(
            "hello".into(),
            AcpFixtureProfile::LegacyLoad,
            AcpFixtureModel::Baseline,
        )
        .unwrap();
        assert!(baseline.id.starts_with("baseline--legacy-load--"));
        assert!(valid_acp_turn_id(&baseline.id));
        let payload: Value = serde_json::from_slice(&acp_turn_payload(&baseline).unwrap()).unwrap();
        assert_eq!(payload["profile"], "legacy-load");
        assert_eq!(payload["model"], "baseline");
        let retargeted = Draft {
            acp_model: AcpFixtureModel::Alternate,
            ..baseline
        };
        assert!(acp_turn_payload(&retargeted).is_err());
        let default: Value = serde_json::from_slice(
            &acp_turn_payload(&Draft::new("hello".into()).unwrap()).unwrap(),
        )
        .unwrap();
        assert!(default.get("model").is_none());
    }

    #[test]
    fn fixture_profiles_bind_wire_names_to_stable_durable_ids() {
        let text = "unchanged";
        for (profile, expected, prefix) in [
            (AcpFixtureProfile::CurrentNew, None, ""),
            (
                AcpFixtureProfile::LegacyLoad,
                Some("legacy-load"),
                "legacy-load--",
            ),
            (
                AcpFixtureProfile::CurrentResume,
                Some("current-resume"),
                "current-resume--",
            ),
        ] {
            let draft = Draft::for_acp_profile(text.into(), profile).unwrap();
            assert_eq!(draft.acp_profile(), profile);
            assert!(valid_acp_turn_id(&draft.id));
            let uuid = draft.id.strip_prefix(prefix).unwrap();
            assert_eq!(uuid.len(), 36);
            assert!(valid_acp_turn_id_for_choice(
                uuid,
                AcpFixtureProfile::CurrentNew,
                AcpFixtureModel::Alternate,
            ));
            let encoded: Value =
                serde_json::from_slice(&acp_turn_payload(&draft).unwrap()).unwrap();
            assert_eq!(encoded.get("profile").and_then(Value::as_str), expected);
            assert_eq!(encoded["id"], draft.id);
            assert_eq!(encoded["text"], text);

            let mismatch = Draft {
                acp_profile: if profile == AcpFixtureProfile::LegacyLoad {
                    AcpFixtureProfile::CurrentResume
                } else {
                    AcpFixtureProfile::LegacyLoad
                },
                ..draft.clone()
            };
            assert!(acp_turn_payload(&mismatch).is_err());
            let transcript = Transcript {
                sequence: 1,
                history_cursor: None,
                title: String::new(),
                messages: vec![TranscriptMessage {
                    id: format!("fixture-item:fixture-reply:acp-fixture:{}", draft.id),
                    ordinal: 1,
                    author: "Assistant",
                    text: "saved".into(),
                }],
            };
            assert_eq!(transcript.acp_reply_text(&draft.id), Some("saved"));
            assert!(!valid_acp_turn_id(&format!("other--{uuid}")));
        }
    }

    #[test]
    fn fixture_acp_turn_snapshots_validate_identity_status_and_text_size() {
        let read = |status: &str, text: String| {
            serde_json::from_value::<AcpTurnSnapshot>(
                json!({"id":"fixture","text":text,"status":status}),
            )
        };
        for (wire, typed) in [
            ("running", AcpTurnStatus::Running),
            ("completed", AcpTurnStatus::Completed),
            ("cancelled", AcpTurnStatus::Cancelled),
            ("failed", AcpTurnStatus::Failed),
        ] {
            let snapshot = read(wire, "streamed text".into()).unwrap();
            assert_eq!(snapshot.clone().validate("fixture").unwrap().status, typed);
            assert!(snapshot.validate("wrong").is_err());
        }
        assert!(read("expired", String::new()).is_err());
        assert!(
            read("running", "a".repeat(ACP_TURN_TEXT_LIMIT + 1))
                .unwrap()
                .validate("fixture")
                .is_err()
        );
        assert!(
            serde_json::from_value::<AcpTurnSnapshot>(json!({
                "id":"fixture","text":"","status":"failed","details":"must not reflect this"
            }))
            .is_err()
        );
    }

    #[test]
    fn fixture_acp_stops_decode_only_known_failure_reasons() {
        let read = |status, reason| {
            serde_json::from_value::<AcpTurnSnapshot>(
                json!({"id":"fixture", "text":"partial", "status":status, "stopReason":reason}),
            )
        };
        for (reason, label) in [
            (
                "refusal",
                "The agent refused the request. Its next turn won’t include this exchange.",
            ),
            ("max_tokens", "The agent reached its output token limit."),
            (
                "max_turn_requests",
                "The agent reached its request limit for this turn.",
            ),
        ] {
            let snapshot = read("failed", reason).unwrap().validate("fixture").unwrap();
            assert_eq!(snapshot.failure_message(), Some(label));
            for phase in ["running", "completed", "cancelled"] {
                assert!(read(phase, reason).unwrap().validate("fixture").is_err());
            }
        }
        assert!(read("failed", "untrusted peer text").is_err());
    }

    #[test]
    fn fixture_acp_turns_are_unavailable_without_the_chat_operate_scope() {
        let session = Session {
            server: "127.0.0.1:1".parse().unwrap(),
            cookie: format!("t3_native_fixture={}", "a".repeat(64)),
            writable: false,
            acp_drafts_writable: true,
            project_metadata_write: false,
            project_synthetic_chat: false,
            project_generated_composer: false,
            project_acp_drafts: false,
        };
        let draft = Draft::new("sample".into()).unwrap();
        let denied = "This test session cannot send ACP turns.";
        assert!(!session.fixture_acp_enabled());
        assert_eq!(session.start_fixture_acp(&draft), Err(denied));
        assert_eq!(session.read_fixture_acp(&draft), Err(denied));
        assert_eq!(session.cancel_fixture_acp(&draft), Err(denied));
    }

    #[test]
    fn acp_draft_scope_is_independent_from_synthetic_turns() {
        let session = Session {
            server: "127.0.0.1:1".parse().unwrap(),
            cookie: format!("t3_native_fixture={}", "a".repeat(64)),
            writable: true,
            acp_drafts_writable: false,
            project_metadata_write: false,
            project_synthetic_chat: false,
            project_generated_composer: false,
            project_acp_drafts: false,
        };
        assert!(session.can_send());
        assert!(!session.can_save_acp_drafts());
        let denied = "Test ACP draft storage is not enabled.";
        assert_eq!(session.save_acp_draft(json!({})), Err(denied));
        assert_eq!(session.list_acp_drafts(), Err(denied));
        assert_eq!(session.remove_acp_draft("test_acp"), Err(denied));
        assert_eq!(session.rename_acp_draft("test_acp", "", None), Err(denied));
    }

    #[test]
    fn acp_draft_body_boundary_uses_serialized_bytes() {
        let exact = json!({"label": "x".repeat(1012)});
        assert_eq!(
            encode_acp_draft(&exact).unwrap().len(),
            ACP_DRAFT_REQUEST_LIMIT
        );
        assert!(encode_acp_draft(&json!({"label": "x".repeat(1013)})).is_err());
        assert!(encode_acp_draft(&json!({"label": "ö".repeat(507)})).is_err());
        assert!(encode_acp_draft(&json!(["not an object"])).is_err());
        let payload = json!({
            "selection": {"source": "local", "commandPath": "fixture",
                          "commandArgs": ["", "a b", "\"literal\""] }
        });
        assert_eq!(
            serde_json::from_slice::<Value>(&encode_acp_draft(&payload).unwrap()).unwrap(),
            payload
        );
    }

    #[test]
    fn acp_draft_list_accepts_only_disabled_public_metadata() {
        let row = json!({
            "instanceId": "sample_1",
            "displayName": "Fixture",
            "source": "registry",
            "revision": "9ae53e94-8bf4-40d7-a63c-4d0038f3b187",
            "enabled": false,
        });
        let read = |row: Value| serde_json::from_value::<SavedAcpDraft>(row);
        assert_eq!(
            validate_saved_acp_drafts(vec![read(row.clone()).unwrap()]).unwrap()[0].source,
            AcpDraftSource::Registry,
        );
        assert!(
            validate_saved_acp_drafts(vec![read(row.clone()).unwrap(), read(row.clone()).unwrap()])
                .is_err()
        );
        for (key, value) in [
            ("enabled", json!(true)),
            ("instanceId", json!("../outside")),
            ("displayName", json!("Line 1\nLine 2")),
            ("displayName", json!(" Leading")),
            ("revision", json!("9AE53E94-8BF4-40D7-A63C-4D0038F3B187")),
            ("revision", json!("9ae53e94-8bf4-10d7-a63c-4d0038f3b187")),
            ("revision", json!("9ae53e94-8bf4-40d7-063c-4d0038f3b187")),
        ] {
            let mut malformed = row.clone();
            malformed[key] = value;
            assert!(validate_saved_acp_drafts(vec![read(malformed).unwrap()]).is_err());
        }
        let mut missing = row.clone();
        missing.as_object_mut().unwrap().remove("revision");
        assert!(read(missing).is_err());
        let mut extra = row;
        extra["commandPath"] = json!("private fixture path");
        assert!(read(extra).is_err());
    }

    #[test]
    fn acp_rename_validates_paths_revision_and_label_before_connecting() {
        const REV: &str = "9ae53e94-8bf4-40d7-a63c-4d0038f3b187";
        let removed = encode_acp_rename("instance", REV, None).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&removed).unwrap(),
            json!({"instanceId":"instance","expectedRevision":REV,"displayName":null})
        );
        let label = "é".repeat(128);
        assert!(encode_acp_rename("instance", REV, Some(&label)).is_ok());
        let too_long = format!("{label}x");
        let session = Session {
            server: "127.0.0.1:1".parse().unwrap(),
            cookie: format!("t3_native_fixture={}", "a".repeat(64)),
            writable: false,
            acp_drafts_writable: true,
            project_metadata_write: false,
            project_synthetic_chat: false,
            project_generated_composer: false,
            project_acp_drafts: false,
        };
        for name in ["", " name", "x\n", "a\t b", too_long.as_str()] {
            assert_eq!(
                session.rename_acp_draft("instance", REV, Some(name)),
                Err("Use a trimmed display name up to 256 bytes without control characters.")
            );
        }
        assert_eq!(
            session.rename_acp_draft("../outside", REV, None),
            Err("The ACP test draft ID is invalid.")
        );
        assert_eq!(
            session.rename_acp_draft("instance", &REV.to_ascii_uppercase(), None),
            Err("The ACP test draft revision is invalid.")
        );
        let remote = Session {
            server: "192.0.2.1:43831".parse().unwrap(),
            ..session
        };
        assert_eq!(
            remote.rename_acp_draft("instance", REV, None),
            Err("Use a loopback test ACP draft server.")
        );
    }

    fn workspace_row(path: &str, kind: WorkspaceEntryKind) -> WorkspaceEntry {
        WorkspaceEntry {
            path: path.into(),
            kind,
            ignored: false,
        }
    }

    #[test]
    fn accepts_exact_workspace_envelope_and_valid_relative_metadata() {
        let payload = r#"{"entries":[{"path":"src/é.rs","kind":"file","ignored":true},{"path":"src","kind":"directory","ignored":false}]}"#;
        let wire: WorkspaceEntries = serde_json::from_str(payload).unwrap();
        let entries = validate_workspace_entries(wire.entries).unwrap();
        assert_eq!(entries[0].path, "src/é.rs");
        assert!(entries[0].ignored);
        assert_eq!(entries[1].kind, WorkspaceEntryKind::Directory);
        for bad in [
            r#"{}"#,
            r#"{"entries":[],"privatePath":"/outside"}"#,
            r#"{"entries":[{"path":"x","kind":"file"}]}"#,
            r#"{"entries":[{"path":"x","kind":"link","ignored":false}]}"#,
            r#"{"entries":[{"path":"x","kind":"file","ignored":false,"id":1}]}"#,
            r#"{"entries":[{"path":"a","path":"b","kind":"file","ignored":false}]}"#,
        ] {
            assert!(serde_json::from_str::<WorkspaceEntries>(bad).is_err());
        }
    }

    #[test]
    fn rejects_unsafe_workspace_paths_and_inconsistent_hierarchies() {
        use WorkspaceEntryKind::{Directory, File};
        for path in [
            "",
            "/",
            "/outside",
            "./src",
            "../src",
            "src/../outside",
            "src//file",
            "src/",
            ".git/config",
            "src/.git/config",
            "C:/outside",
            "src\\outside",
            "line\nfile",
        ] {
            assert!(!valid_workspace_path(path), "{path:?}");
        }
        assert!(!valid_workspace_path(&"x".repeat(WORKSPACE_PATH_LIMIT + 1)));
        assert!(!valid_workspace_path(
            &["x"; WORKSPACE_DEPTH_LIMIT + 1].join("/")
        ));
        for entries in [
            vec![workspace_row("x", File), workspace_row("x", File)],
            vec![workspace_row("x", File), workspace_row("x", Directory)],
            vec![workspace_row("x/y", File)],
            vec![workspace_row("x", File), workspace_row("x/y", File)],
        ] {
            assert_eq!(validate_workspace_entries(entries), Err(INVALID_WORKSPACE));
        }
        let excessive = (0..=WORKSPACE_ENTRY_LIMIT)
            .map(|i| workspace_row(&format!("file-{i}"), File))
            .collect();
        assert_eq!(
            validate_workspace_entries(excessive),
            Err(INVALID_WORKSPACE)
        );
    }

    #[test]
    fn local_workspace_credential_is_separate_and_rejects_unsafe_ports_and_tokens() {
        let credential = "a1".repeat(32);
        for address in ["192.0.2.1:43831", "127.0.0.1:0", "[::]:43831"] {
            assert!(LocalWorkspace::new(address.parse().unwrap(), &credential).is_err());
        }
        for address in ["127.0.0.1:43831", "[::1]:43831"] {
            let addr = address.parse().unwrap();
            let client = LocalWorkspace::new(addr, &credential).unwrap();
            assert!(client.credential.is_sensitive());
            assert_eq!(client.credential.as_bytes().len(), 71);
            for bad in [
                "",
                &"0".repeat(64),
                &credential.to_uppercase(),
                &format!("{credential}\n"),
            ] {
                assert!(LocalWorkspace::new(addr, bad).is_err());
            }
            // Validate before connection even for an apparent loopback peer.
            for bad_path in ["../outside.rs", ".env", "secret.txt", "src/.git/file.rs"] {
                assert_eq!(
                    client.workspace_preview(bad_path),
                    Err("Use an approved relative source-file path.")
                );
            }
        }
    }

    #[test]
    fn local_workspace_validates_manifest_rows_and_file_body() {
        use WorkspaceEntryKind::{Directory, File};
        let path = "src/a file.rs";
        let long_path = format!("{}.rs", "a".repeat(189));
        assert!(valid_local_workspace_path(&long_path, true));
        assert!(!valid_local_workspace_path(&format!("a{long_path}"), true));
        assert!(!valid_local_workspace_path("a/b/c/d/e/f/g/h/file.rs", true));
        for bad in [
            "C:/outside.rs",
            "/outside.rs",
            "src\\code.rs",
            "src/./code.rs",
            "auth/code.rs",
            "src/line\nfile.rs",
            "src/a\u{202e}file.rs",
            "src/Token-rules.rs",
            "src/code.exe",
            "src/ code.rs",
            "src/code.rs ",
        ] {
            assert!(!valid_local_workspace_path(bad, true), "{bad:?}");
        }
        let rows = vec![workspace_row("src", Directory), workspace_row(path, File)];
        assert_eq!(validate_local_workspace_entries(rows.clone()), Ok(rows));
        let too_many = (0..=LOCAL_WORKSPACE_ENTRY_LIMIT)
            .map(|i| workspace_row(&format!("file-{i}.rs"), File))
            .collect();
        assert_eq!(
            validate_local_workspace_entries(too_many),
            Err(INVALID_LOCAL_WORKSPACE)
        );
        for malformed in [
            vec![workspace_row(path, File)],
            vec![workspace_row("file.bin", File)],
            vec![WorkspaceEntry {
                ignored: true,
                ..workspace_row("code.rs", File)
            }],
        ] {
            assert_eq!(
                validate_local_workspace_entries(malformed),
                Err(INVALID_LOCAL_WORKSPACE)
            );
        }

        let preview = WorkspacePreview {
            path: path.to_owned(),
            text: "pub fn hello() {}\r\n\t// Unicode Ω".to_owned(),
            diff: None,
        };
        assert_eq!(
            validate_local_workspace_preview(path, preview.clone()),
            Ok(preview.clone())
        );
        for malformed in [
            WorkspacePreview {
                path: "src/another.rs".to_owned(),
                ..preview.clone()
            },
            WorkspacePreview {
                diff: Some("".to_owned()),
                ..preview.clone()
            },
            WorkspacePreview {
                text: "x".repeat(WORKSPACE_PREVIEW_TEXT_LIMIT + 1),
                ..preview.clone()
            },
            WorkspacePreview {
                text: "null\0".to_owned(),
                ..preview.clone()
            },
            WorkspacePreview {
                text: "bidi\u{2066}".to_owned(),
                ..preview
            },
        ] {
            assert_eq!(
                validate_local_workspace_preview(path, malformed),
                Err(INVALID_LOCAL_WORKSPACE)
            );
        }
    }

    #[test]
    fn validates_workspace_preview_shape_bounds_and_controls() {
        fn parse(json: &str) -> Result<WorkspacePreview, serde_json::Error> {
            serde_json::from_str(json)
        }

        let expected = parse(r#"{"path":"README.md","text":"Title\né\tend\r\n","diff":null}"#)
            .expect("strict preview envelope");
        assert_eq!(
            validate_workspace_preview("README.md", expected.clone()),
            Ok(expected.clone())
        );
        assert_eq!(
            validate_workspace_preview("Cargo.toml", expected.clone()),
            Err(INVALID_WORKSPACE)
        );
        for invalid in [
            r#"{"path":"README.md","text":"text"}"#,
            r#"{"path":"README.md","text":"text","diff":1}"#,
            r#"{"path":"README.md","text":"text","diff":null,"extra":true}"#,
            r#"{"path":"README.md","text":"text","diff":null,"diff":null}"#,
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
        for value in [
            WorkspacePreview {
                text: "x".repeat(WORKSPACE_PREVIEW_TEXT_LIMIT + 1),
                ..expected.clone()
            },
            WorkspacePreview {
                text: "text\x1b".into(),
                ..expected.clone()
            },
            WorkspacePreview {
                diff: Some("x".repeat(WORKSPACE_PREVIEW_DIFF_LIMIT + 1)),
                ..expected.clone()
            },
            WorkspacePreview {
                diff: Some("diff\u{0085}".into()),
                ..expected
            },
        ] {
            assert_eq!(
                validate_workspace_preview("README.md", value),
                Err(INVALID_WORKSPACE)
            );
        }
    }

    #[test]
    fn approved_git_comparison_requires_explicit_opt_in_and_a_safe_path() {
        let client = LocalWorkspace::new("127.0.0.1:1".parse().unwrap(), &"a".repeat(64)).unwrap();
        assert!(!client.git_compare_enabled());
        assert_eq!(
            client.compare_approved_git_index("src/example.rs"),
            Err(GIT_COMPARE_DISABLED),
        );
        let client = client.with_git_compare();
        assert!(client.clone().git_compare_enabled());
        for path in [
            "",
            "../outside.rs",
            "/absolute.rs",
            "src/.git/index",
            "src/secret.txt",
            "src/not-code.bin",
            "src/example.rs&path=outside.rs",
            "src/example.rs?path=outside.rs",
            "src/multiline\nname.rs",
        ] {
            assert_eq!(
                client.compare_approved_git_index(path),
                Err(INVALID_APPROVED_GIT_PATH),
            );
        }
    }

    #[test]
    fn approved_git_reply_is_strictly_one_known_status_without_paths_or_oid() {
        let decode = |value: Value| {
            serde_json::from_value::<ApprovedGitCompareReply>(value).map(|reply| reply.comparison)
        };
        for (status, expected) in [
            ("matches", ApprovedGitComparison::Matches),
            ("different", ApprovedGitComparison::Different),
            ("not_indexed", ApprovedGitComparison::NotIndexed),
            ("unsupported", ApprovedGitComparison::Unsupported),
        ] {
            assert_eq!(decode(json!({"comparison": status})).unwrap(), expected);
        }
        for payload in [
            json!({}),
            json!({"comparison":"clean"}),
            json!({"comparison":true}),
            json!({"comparison":"matches","path":"src/hidden.txt"}),
            json!({"comparison":"matches","oid":"not output"}),
            json!({"comparison":"matches","contents":"not output"}),
        ] {
            assert!(decode(payload).is_err());
        }
    }

    #[test]
    fn workspace_preview_rejects_nonfixture_paths_without_connecting() {
        let session = Session {
            server: "127.0.0.1:9".parse().unwrap(),
            cookie: "test-cookie".into(),
            writable: false,
            acp_drafts_writable: false,
            project_metadata_write: false,
            project_synthetic_chat: false,
            project_generated_composer: false,
            project_acp_drafts: false,
        };
        for path in [
            "src/lib.rs",
            "src/main.rs",
            "tests/preview.rs",
            "Cargo.toml",
            "README.md",
            "target/demo.txt",
        ] {
            assert!(known_workspace_preview(path), "{path}");
        }
        for path in [
            "",
            "src",
            "../README.md",
            "README.md&path=README.md",
            "unknown.txt",
        ] {
            assert_eq!(
                session.workspace_preview(path),
                Err("Only the sample workspace files can be previewed.")
            );
        }
    }

    #[test]
    fn test_client_cannot_forward_credentials_to_a_remote_address() {
        assert!(Session::login("192.0.2.1:443".parse().unwrap(), &"a".repeat(64)).is_err());
        assert!(!valid_cookie(&format!("auth={}", "a".repeat(64))));
        assert!(valid_cookie(&format!("t3_native_123={}", "a".repeat(64))));
        assert!(!valid_cookie("t3_native_123=malformed"));
    }
}
