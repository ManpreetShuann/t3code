//! Text-only ACP provider boundary over an injected stream. This module never
//! opens a socket or process and is not registered by server startup. The
//! caller must supervise and isolate the peer. Tools, approvals and workspace
//! access are not implemented here and no ambient credentials are consulted.

mod events;
mod session;
mod worker;

pub(crate) use session::WireSession;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
pub(crate) use worker::LiteralRevision;
use worker::LiteralRevisionReader;
pub(crate) use worker::progress::FixtureProgressReader;
use worker::progress::{Progress, fixture_channel, fixture_plan_channel};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, BufReader, split};

use crate::{
    acp_transport::{ClientInfo, ProtocolGeneration},
    services::orch_engine::{
        ReleasedRootLaunchWireIdentity,
        ids::ProviderInstanceId,
        provider::{
            Adapted, AdapterError, ModelSelection, OpenSessionInput, ProviderAdapter,
            ProviderCapabilities, ProviderSession, SelectionTransitionInput,
            SelectionTransitionPlan,
        },
        store::BoxFut,
    },
};

const FIXTURE_CWD: &str = "/fixture-not-executed";

trait AcpIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AcpIo for T {}

type TransportFactory = dyn Fn() -> Adapted<Box<dyn AcpIo>> + Send + Sync;

pub struct AcpProviderAdapter {
    instance: ProviderInstanceId,
    model: String,
    generation: ProtocolGeneration,
    bound_cwd: Option<PathBuf>,
    #[cfg(all(test, unix))]
    simulated_peer_cwd: Option<&'static str>,
    transport: Arc<TransportFactory>,
    fixture_progress: Option<Mutex<Option<Progress>>>,
    literal_revisions: Option<Arc<Mutex<LiteralRevisionHandoff>>>,
}

impl AcpProviderAdapter {
    /// Set up a text-only adapter using caller-injected streams. Construction
    /// does not invoke the factory; invalid scopes are also rejected before
    /// any open. A new app session needs a fresh injected wire stream.
    pub fn new<F, T>(
        instance: ProviderInstanceId,
        model: &str,
        generation: ProtocolGeneration,
        factory: F,
    ) -> Adapted<Self>
    where
        F: Fn() -> Adapted<T> + Send + Sync + 'static,
        T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        if !instance_slug(instance.as_str()) || !entity(model, 256) {
            return Err(invalid());
        }
        Ok(Self {
            instance,
            model: model.to_owned(),
            generation,
            bound_cwd: None,
            #[cfg(all(test, unix))]
            simulated_peer_cwd: None,
            fixture_progress: None,
            literal_revisions: None,
            transport: Arc::new(move || {
                factory()
                    .map(|stream| Box::new(stream) as Box<dyn AcpIo>)
                    .map_err(|_| AdapterError::new("AcpWireStartup", "ACP input is unavailable."))
            }),
        })
    }

    /// Bind an injected text-only transport to a caller-chosen, existing
    /// private directory. The canonical path is both the local session
    /// record cwd and the cwd sent to the peer at ACP session/new. This
    /// is not a sandbox and does not configure or launch the peer. The
    /// supervising caller must isolate the process independently. No request
    /// field can change the directory, and construction never opens a stream.
    pub fn with_bound_transport<F, T>(
        instance: ProviderInstanceId,
        model: &str,
        generation: ProtocolGeneration,
        cwd: &Path,
        factory: F,
    ) -> Adapted<Self>
    where
        F: Fn() -> Adapted<T> + Send + Sync + 'static,
        T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut adapter = Self::new(instance, model, generation, factory)?;
        adapter.bound_cwd = Some(private_directory(cwd).ok_or_else(invalid)?);
        Ok(adapter)
    }

    /// Prove the split namespace contract with a single in-memory stream.
    /// Production cannot call this or supply a peer cwd override.
    #[cfg(all(test, unix))]
    pub(crate) fn with_simulated_prepared_namespace(
        instance: ProviderInstanceId,
        model: &str,
        directories: crate::services::orch_engine::bound_acp_app_handoff::PreparedAcpDirectories<
            '_,
        >,
        open: impl FnOnce() -> tokio::io::DuplexStream + Send + 'static,
    ) -> Adapted<Self> {
        let peer_cwd = directories.peer_session_cwd();
        if peer_cwd != crate::acp_launch_contract::GENERATED_ACP_WORKDIR
            || directories.host_record_cwd() == Path::new(peer_cwd)
            || private_directory(directories.host_record_cwd()).as_deref()
                != Some(directories.host_record_cwd())
        {
            return Err(invalid());
        }
        let stream = Mutex::new(Some(open));
        let mut adapter = Self::with_bound_transport(
            instance,
            model,
            ProtocolGeneration::V2,
            directories.host_record_cwd(),
            move || {
                let open = stream
                    .lock()
                    .map_err(|_| invalid())?
                    .take()
                    .ok_or_else(invalid)?;
                Ok(open())
            },
        )?;
        adapter.simulated_peer_cwd = Some(peer_cwd);
        Ok(adapter)
    }

    /// Opt in only from the staged in-memory ACP peer.
    pub(crate) fn with_fixture_progress(mut self) -> (Self, FixtureProgressReader) {
        let (progress, reader) = fixture_channel();
        self.fixture_progress = Some(Mutex::new(Some(progress)));
        (self, reader)
    }

    /// Opt in only for the staged in-memory fixture with typed plans.
    pub(crate) fn with_fixture_plan(mut self) -> (Self, FixtureProgressReader) {
        let (progress, reader) = fixture_plan_channel();
        self.fixture_progress = Some(Mutex::new(Some(progress)));
        (self, reader)
    }

    /// Explicit, single-use observation source for a generated bound owner.
    /// It cannot open a provider or select a run; only the handshaken
    /// worker publishes revisions and only an exact turn can read them.
    pub(crate) fn with_generated_literal_revisions(
        mut self,
    ) -> Adapted<(Self, BoundLiteralSource)> {
        if self.bound_cwd.is_none()
            || self.fixture_progress.is_some()
            || self.literal_revisions.is_some()
            || self.generation != ProtocolGeneration::V2
        {
            return Err(invalid());
        }
        let source = Arc::new(Mutex::new(LiteralRevisionHandoff::Unopened));
        self.literal_revisions = Some(source.clone());
        Ok((self, BoundLiteralSource(source)))
    }

    fn matches_model(&self, model: &ModelSelection) -> bool {
        model.len() == 2
            && model.get("instanceId").and_then(Value::as_str) == Some(self.instance.as_str())
            && model.get("model").and_then(Value::as_str) == Some(self.model.as_str())
    }
}

impl ProviderAdapter for AcpProviderAdapter {
    fn instance_id(&self) -> &ProviderInstanceId {
        &self.instance
    }

    fn driver(&self) -> &str {
        "acp"
    }

    fn checks_version_at_handshake(&self) -> bool {
        true
    }

    fn capabilities(&self) -> BoxFut<'_, Adapted<ProviderCapabilities>> {
        Box::pin(async { Ok(capabilities()) })
    }

    fn plan_selection_transition(
        &self,
        input: SelectionTransitionInput,
    ) -> BoxFut<'_, Adapted<SelectionTransitionPlan>> {
        Box::pin(async move {
            if let Some(thread) = input.provider_thread.as_ref()
                && (thread["providerInstanceId"] != self.instance.as_str()
                    || thread["driver"] != "acp")
            {
                return Err(invalid());
            }
            if !input.rest.is_empty() {
                return Err(invalid());
            }
            let body = if self.matches_model(&input.previous) && self.matches_model(&input.next) {
                Map::from_iter([("type".into(), json!("apply_on_next_turn"))])
            } else {
                Map::from_iter([
                    ("type".into(), json!("reject")),
                    (
                        "reason".into(),
                        json!("This text-only ACP session has a fixed model."),
                    ),
                ])
            };
            Ok(SelectionTransitionPlan { body })
        })
    }

    fn open_session(
        &self,
        input: OpenSessionInput,
    ) -> BoxFut<'_, Adapted<Arc<dyn ProviderSession>>> {
        Box::pin(async move {
            Ok(self.open_bound_session(input, false).await? as Arc<dyn ProviderSession>)
        })
    }
}

impl AcpProviderAdapter {
    /// Only explicitly selected, process-free orchestration previews call
    /// this entry point. Generic ProviderAdapter callers cannot close a session.
    pub(crate) async fn open_fixture_session(
        &self,
        input: OpenSessionInput,
    ) -> Adapted<Arc<WireSession>> {
        self.open_bound_session(input, true).await
    }

    async fn open_bound_session(
        &self,
        input: OpenSessionInput,
        allow_fixture_close: bool,
    ) -> Adapted<Arc<WireSession>> {
        if !entity(input.thread_id.as_str(), 256)
            || !entity(input.provider_session_id.as_str(), 256)
            || !self.matches_model(&input.model_selection)
            || !input.rest.is_empty()
            || !input.runtime_policy.is_empty()
        {
            return Err(invalid());
        }

        let (local_record_cwd, budget) = match &self.bound_cwd {
            Some(path) => {
                if allow_fixture_close
                    || self.fixture_progress.is_some()
                    || private_directory(path).as_ref() != Some(path)
                {
                    return Err(invalid());
                }
                (
                    path.to_str().ok_or_else(invalid)?,
                    worker::RuntimeBudget::BOUND_TRANSPORT,
                )
            }
            None => (FIXTURE_CWD, worker::RuntimeBudget::FIXTURE),
        };
        // An injected stream has no independently attested peer filesystem.
        // There is no override: both roles use this same canonical scope.
        #[cfg(not(all(test, unix)))]
        let peer_session_cwd = local_record_cwd;
        #[cfg(all(test, unix))]
        let peer_session_cwd = self.simulated_peer_cwd.unwrap_or(local_record_cwd);
        if let Some(literal) = &self.literal_revisions {
            if allow_fixture_close || self.fixture_progress.is_some() || self.bound_cwd.is_none() {
                return Err(invalid());
            }
            let mut handoff = literal.lock().map_err(|_| invalid())?;
            if !matches!(*handoff, LiteralRevisionHandoff::Unopened) {
                return Err(invalid());
            }
            *handoff = LiteralRevisionHandoff::Opening;
        }
        let (read, write) = split((self.transport)()?);
        let progress = match &self.fixture_progress {
            Some(progress) => Some(
                progress
                    .lock()
                    .map_err(|_| invalid())?
                    .take()
                    .ok_or_else(invalid)?,
            ),
            None => None,
        };
        let client = ClientInfo {
            name: "t3-rust-acp".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: None,
        };
        let (worker, revisions) = if self.literal_revisions.is_some() {
            let (worker, observer) = worker::launch_with_literal_revisions(
                BufReader::new(read),
                write,
                &client,
                peer_session_cwd,
                self.generation,
            )
            .await?;
            (worker, Some(observer))
        } else {
            let worker = worker::launch_configured(
                BufReader::new(read),
                write,
                &client,
                peer_session_cwd,
                self.generation,
                worker::LaunchOptions {
                    progress,
                    allow_fixture_close,
                    budget,
                },
            )
            .await?;
            (worker, None)
        };
        let session = session::WireSession::new(
            self.instance.clone(),
            input,
            capabilities(),
            worker,
            local_record_cwd,
            self.bound_cwd.is_some(),
        )?;
        if let (Some(handoff), Some(revisions)) = (&self.literal_revisions, revisions) {
            *handoff.lock().map_err(|_| invalid())? = LiteralRevisionHandoff::Open(revisions);
        }
        Ok(Arc::new(session))
    }
}

/// Prepare only one injected in-memory handshake for an already released
/// root launch. No generic adapter or transport factory is installed.
#[allow(dead_code)] // Private launch consumer is not mounted yet.
pub(crate) async fn open_released_root_fixture_peer(
    instance: &ProviderInstanceId,
    input: OpenSessionInput,
    cwd: &Path,
    proof: &ReleasedRootLaunchWireIdentity<'_>,
    peer: tokio::io::DuplexStream,
) -> Adapted<Arc<WireSession>> {
    let spelling = cwd.to_str().ok_or_else(invalid)?;
    if !instance_slug(instance.as_str())
        || proof.matching_thread(instance, &input, spelling).is_none()
        || private_directory(cwd).as_deref() != Some(cwd)
    {
        return Err(invalid());
    }
    let (read, write) = split(peer);
    let client = ClientInfo {
        name: "t3-rust-acp".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        title: None,
    };
    let worker = worker::launch_configured(
        BufReader::new(read),
        write,
        &client,
        spelling,
        ProtocolGeneration::V2,
        worker::LaunchOptions {
            progress: None,
            allow_fixture_close: false,
            budget: worker::RuntimeBudget::BOUND_TRANSPORT,
        },
    )
    .await?;
    if private_directory(cwd).as_deref() != Some(cwd) {
        return Err(invalid());
    }
    Ok(Arc::new(WireSession::new_for_released_root(
        instance.clone(),
        input,
        capabilities(),
        worker,
        spelling,
        proof,
    )?))
}

enum LiteralRevisionHandoff {
    Unopened,
    Opening,
    Open(LiteralRevisionReader),
}

pub(crate) struct BoundLiteralSource(Arc<Mutex<LiteralRevisionHandoff>>);

impl BoundLiteralSource {
    pub(crate) fn snapshot(
        &self,
        turn: &crate::services::orch_engine::ids::ProviderTurnId,
        ordinal: i64,
    ) -> Option<LiteralRevision> {
        match &*self.0.lock().ok()? {
            LiteralRevisionHandoff::Open(source) => source.snapshot(turn, ordinal),
            _ => None,
        }
    }
}

fn private_directory(path: &Path) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        if !path.is_absolute() {
            return None;
        }
        let canonical = path.canonicalize().ok()?;
        let metadata = canonical.metadata().ok()?;
        (metadata.is_dir()
            && metadata.permissions().mode() & 0o077 == 0
            && entity(canonical.to_str()?, 4096))
        .then_some(canonical)
    }
    #[cfg(not(unix))]
    {
        // Unix permission bits do not verify privacy on other platforms.
        let _ = path;
        None
    }
}

pub(crate) fn capabilities() -> ProviderCapabilities {
    let flags = |keys: &[&str]| {
        keys.iter()
            .map(|&key| (key.to_owned(), Value::Bool(false)))
            .collect::<Map<_, _>>()
    };
    let mut thread = flags(&[
        "canReadThreadSnapshot",
        "canRollbackThread",
        "canForkThread",
        "canForkFromTurn",
        "canForkFromSubagentThread",
    ]);
    thread.insert("canCreateEmptyThread".into(), json!(true));
    thread.insert("exposesNativeThreadId".into(), json!(true));
    let mut turns = flags(&[
        "exposesNativeTurnId",
        "emitsTurnStarted",
        "supportsActiveSteering",
        "supportsSteeringByInterruptRestart",
        "supportsQueuedMessages",
    ]);
    turns.insert("emitsTurnCompleted".into(), json!(true));
    turns.insert("supportsInterrupt".into(), json!(true));
    turns.insert("terminalStatusQuality".into(), json!("strong"));
    let mut streaming = flags(&[
        "streamsAssistantText",
        "streamsReasoning",
        "streamsToolOutput",
        "streamsPlanText",
    ]);
    streaming.insert("emitsMessageCompleted".into(), json!(true));
    let mut context = flags(&[
        "acceptsSystemContext",
        "acceptsDeveloperContext",
        "acceptsSyntheticUserContext",
        "canGenerateSummaries",
        "canConsumeHandoffSummaries",
        "supportsDeltaHandoff",
        "supportsFullThreadHandoff",
    ]);
    context.insert("maxRecommendedHandoffChars".into(), Value::Null);
    Map::from_iter([
        (
            "sessions".into(),
            json!(flags(&[
                "supportsMultipleProviderThreadsPerSession",
                "supportsModelSwitchInSession",
                "supportsProviderSwitchingViaHandoff",
                "supportsRuntimeModeSwitchInSession",
                "pendingRequestsSurviveRestart"
            ])),
        ),
        ("threads".into(), Value::Object(thread)),
        ("turns".into(), Value::Object(turns)),
        ("streaming".into(), Value::Object(streaming)),
        (
            "tools".into(),
            json!(flags(&[
                "exposesToolItemIds",
                "emitsToolStarted",
                "emitsToolCompleted",
                "emitsToolOutput",
                "supportsMcpTools",
                "supportsDynamicToolCallbacks"
            ])),
        ),
        (
            "approvals".into(),
            json!(flags(&[
                "supportsCommandApproval",
                "supportsFileReadApproval",
                "supportsFileChangeApproval",
                "supportsApplyPatchApproval",
                "approvalsHaveNativeRequestIds",
                "approvalCallbacksAreLiveOnly",
                "approvalsCanOriginateFromSubagents"
            ])),
        ),
        (
            "planning".into(),
            json!(flags(&[
                "emitsPlanUpdated",
                "emitsTodoList",
                "emitsProposedPlan",
                "supportsStructuredQuestions",
                "planDeltasHaveItemIds"
            ])),
        ),
        (
            "subagents".into(),
            json!(flags(&[
                "supportsSubagents",
                "exposesSubagentThreadIds",
                "emitsSubagentLifecycle",
                "canWaitForSubagents",
                "canCloseSubagents",
                "canForkSubagentThread"
            ])),
        ),
        ("context".into(), Value::Object(context)),
        (
            "checkpointing".into(),
            json!(flags(&[
                "appCanCheckpointFilesystem",
                "supportsNestedCheckpointScopes",
                "providerCanRollbackConversation",
                "providerRollbackReturnsSnapshot",
                "providerCanReadConversationSnapshot"
            ])),
        ),
        (
            "identity".into(),
            json!({"nativeThreadIds":"strong","nativeTurnIds":"none","nativeItemIds":"none","nativeRequestIds":"none"}),
        ),
        (
            "runtimePolicy".into(),
            json!({"enforcement":"client-boundary"}),
        ),
    ])
}

fn instance_slug(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
}

fn entity(value: &str, limit: usize) -> bool {
    !value.is_empty()
        && value.len() <= limit
        && value.trim() == value
        && !value.chars().any(|ch| {
            ch.is_control()
                || matches!(ch,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' | '\u{feff}')
        })
}

fn invalid() -> AdapterError {
    AdapterError::new(
        "AcpWireScope",
        "ACP input is outside the isolated text scope.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::ids::{ProviderSessionId, ThreadId};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::DuplexStream;

    #[cfg(unix)]
    #[tokio::test]
    async fn bound_transport_sends_only_canonical_scope_on_session_new() {
        use crate::acp_transport::{AcpTransport, Frame};
        use std::os::unix::fs::PermissionsExt;
        use tokio::time::{Duration, timeout};

        timeout(Duration::from_secs(3), async {
            let scratch = tempfile::tempdir().unwrap();
            let scope = scratch.path().join("private");
            std::fs::create_dir(&scope).unwrap();
            std::fs::set_permissions(&scope, std::fs::Permissions::from_mode(0o700)).unwrap();
            let expected = scope.canonicalize().unwrap();
            let (stream, peer) = tokio::io::duplex(4096);
            let stream = Mutex::new(Some(stream));
            let adapter = AcpProviderAdapter::with_bound_transport(
                ProviderInstanceId::new("isolated-acp"),
                "text",
                ProtocolGeneration::V1,
                &scope.join("..").join("private"),
                move || stream.lock().unwrap().take().ok_or_else(invalid),
            )
            .unwrap();
            let expected_peer_cwd = expected.clone();
            let peer = async move {
                let (reader, writer) = split(peer);
                let mut peer = AcpTransport::new(BufReader::new(reader), writer);
                let Some(Frame::Request { id, method, .. }) = peer.read_frame().await.unwrap()
                else {
                    panic!("expected ACP initialization");
                };
                assert_eq!(method, "initialize");
                peer.write_frame(&Frame::Success {
                    id,
                    result: json!({"protocolVersion": 1}),
                })
                .await
                .unwrap();
                let Some(Frame::Request {
                    id,
                    method,
                    params: Some(params),
                }) = peer.read_frame().await.unwrap()
                else {
                    panic!("expected ACP session creation");
                };
                assert_eq!(method, "session/new");
                assert_eq!(
                    params,
                    json!({"cwd": expected_peer_cwd.to_str().unwrap(), "mcpServers": []})
                );
                peer.write_frame(&Frame::Success {
                    id,
                    result: json!({"sessionId": "fixture-bound-session"}),
                })
                .await
                .unwrap();
            };
            let opened = adapter.open_session(OpenSessionInput {
                thread_id: ThreadId::new("known-thread"),
                provider_session_id: ProviderSessionId::new("known-session"),
                model_selection: json!({"instanceId":"isolated-acp","model":"text"})
                    .as_object()
                    .unwrap()
                    .clone(),
                runtime_policy: Map::new(),
                rest: Map::new(),
            });
            let (session, ()) = tokio::join!(opened, peer);
            assert_eq!(
                session.unwrap().provider_session()["cwd"].as_str(),
                expected.to_str()
            );
        })
        .await
        .expect("bound ACP handshake must be bounded");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bound_transport_refuses_nonprivate_or_stale_directories_before_factory() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = tempfile::tempdir().unwrap();
        let scope = scratch.path().join("private");
        std::fs::create_dir(&scope).unwrap();
        std::fs::set_permissions(&scope, std::fs::Permissions::from_mode(0o700)).unwrap();
        let invocations = Arc::new(AtomicUsize::new(0));
        let observed = invocations.clone();
        let adapter = AcpProviderAdapter::with_bound_transport(
            ProviderInstanceId::new("isolated-acp"),
            "text",
            ProtocolGeneration::V2,
            &scope.join("..").join("private"),
            move || {
                observed.fetch_add(1, Ordering::Relaxed);
                Err::<DuplexStream, _>(AdapterError::new("Forbidden", "unexpected factory"))
            },
        )
        .unwrap();
        assert_eq!(
            adapter.bound_cwd.as_ref(),
            Some(&scope.canonicalize().unwrap())
        );

        // A bound driver cannot claim the internal fixture close path.
        let input = || OpenSessionInput {
            thread_id: ThreadId::new("known-thread"),
            provider_session_id: ProviderSessionId::new("known-session"),
            model_selection: json!({"instanceId":"isolated-acp","model":"text"})
                .as_object()
                .unwrap()
                .clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        };
        assert!(adapter.open_fixture_session(input()).await.is_err());
        std::fs::set_permissions(&scope, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_directory(&scope).is_none());
        assert!(private_directory(Path::new("relative")).is_none());
        let error = adapter.open_session(input()).await.err().unwrap();
        assert_eq!(error.tag, "AcpWireScope");
        assert_eq!(invocations.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn rejects_out_of_scope_before_invoking_transport_factory() {
        let invocations = Arc::new(AtomicUsize::new(0));
        let observed = invocations.clone();
        let adapter = AcpProviderAdapter::new(
            ProviderInstanceId::new("isolated-acp"),
            "text",
            ProtocolGeneration::V1,
            move || {
                observed.fetch_add(1, Ordering::Relaxed);
                Err::<DuplexStream, _>(AdapterError::new("Forbidden", "unexpected factory"))
            },
        )
        .unwrap();
        for (model, policy, rest) in [
            (
                json!({"instanceId":"other","model":"text"}),
                json!({}),
                json!({}),
            ),
            (
                json!({"instanceId":"isolated-acp","model":"text"}),
                json!({"mode":"full-access"}),
                json!({}),
            ),
            (
                json!({"instanceId":"isolated-acp","model":"text"}),
                json!({}),
                json!({"cwd":"/not-accepted"}),
            ),
        ] {
            let error = adapter
                .open_session(OpenSessionInput {
                    thread_id: ThreadId::new("known-thread"),
                    provider_session_id: ProviderSessionId::new("known-session"),
                    model_selection: model.as_object().unwrap().clone(),
                    runtime_policy: policy.as_object().unwrap().clone(),
                    rest: rest.as_object().unwrap().clone(),
                })
                .await
                .err()
                .unwrap();
            assert_eq!(error.tag, "AcpWireScope");
        }
        assert_eq!(invocations.load(Ordering::Relaxed), 0);
    }
}
