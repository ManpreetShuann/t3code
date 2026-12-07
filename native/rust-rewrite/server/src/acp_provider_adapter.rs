//! Text-only ACP provider boundary over an injected stream. This module never
//! opens a socket, process, or path and is not registered by server startup.
//! The caller must supply an isolated peer. Tools, approvals and workspaces
//! are not implemented here and no ambient credentials are consulted.

mod events;
mod session;
mod worker;

pub(crate) use session::WireSession;

use std::sync::{Arc, Mutex};
pub(crate) use worker::progress::FixtureProgressReader;
use worker::progress::{Progress, fixture_channel, fixture_plan_channel};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, BufReader, split};

use crate::{
    acp_transport::{ClientInfo, ProtocolGeneration},
    services::orch_engine::{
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
    transport: Arc<TransportFactory>,
    fixture_progress: Option<Mutex<Option<Progress>>>,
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
            fixture_progress: None,
            transport: Arc::new(move || {
                factory()
                    .map(|stream| Box::new(stream) as Box<dyn AcpIo>)
                    .map_err(|_| AdapterError::new("AcpWireStartup", "ACP input is unavailable."))
            }),
        })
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
        let worker = worker::launch_with_progress(
            BufReader::new(read),
            write,
            &client,
            FIXTURE_CWD,
            self.generation,
            progress,
            allow_fixture_close,
        )
        .await?;
        let session =
            session::WireSession::new(self.instance.clone(), input, capabilities(), worker)?;
        Ok(Arc::new(session))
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
