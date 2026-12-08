//! Bound text-only ProviderSession facade for the injected ACP transport.

use serde_json::{Map, Value, json};
use tokio::sync::{broadcast, oneshot};

use super::worker::WorkerHandle;
use crate::services::orch_engine::{
    ReleasedRootLaunchWireIdentity,
    ids::{ProviderInstanceId, ProviderThreadId, ThreadId},
    provider::{
        Adapted, AdapterError, AdapterEvent, EnsureThreadInput, ForkInput, InterruptInput,
        ModelSelection, OpenSessionInput, ProviderCapabilities, ProviderSession,
        ProviderSessionRecord, ProviderThreadRecord, ReadSnapshotInput, ResumeThreadInput,
        RollbackInput, RuntimeRequestResponseInput, SteerInput, ThreadSnapshot, TurnInput,
    },
    store::BoxFut,
};

const MAX_SAFE_ORDINAL: i64 = 9_007_199_254_740_991;

pub(crate) struct WireSession {
    instance: ProviderInstanceId,
    thread: ThreadId,
    model_selection: ModelSelection,
    record: ProviderSessionRecord,
    provider_thread: ProviderThreadRecord,
    worker: WorkerHandle,
}

impl WireSession {
    pub(super) fn new(
        instance: ProviderInstanceId,
        input: OpenSessionInput,
        capabilities: ProviderCapabilities,
        worker: WorkerHandle,
        cwd: &str,
        bound_transport: bool,
    ) -> Adapted<Self> {
        let provider_thread_id =
            ProviderThreadId::new(format!("wire-acp:{}", input.provider_session_id));
        Self::new_with_thread(
            instance,
            input,
            capabilities,
            worker,
            (cwd, bound_transport),
            provider_thread_id,
        )
    }

    /// The alternate identity comes only from the sealed, already released
    /// private launch. This does not open a transport or register readiness.
    pub(super) fn new_for_released_root(
        instance: ProviderInstanceId,
        input: OpenSessionInput,
        capabilities: ProviderCapabilities,
        worker: WorkerHandle,
        cwd: &str,
        proof: &ReleasedRootLaunchWireIdentity<'_>,
    ) -> Adapted<Self> {
        let provider_thread_id = proof
            .matching_thread(&instance, &input, cwd)
            .ok_or_else(invalid)?
            .clone();
        Self::new_with_thread(
            instance,
            input,
            capabilities,
            worker,
            (cwd, true),
            provider_thread_id,
        )
    }

    fn new_with_thread(
        instance: ProviderInstanceId,
        input: OpenSessionInput,
        capabilities: ProviderCapabilities,
        worker: WorkerHandle,
        (cwd, bound_transport): (&str, bool),
        provider_thread_id: ProviderThreadId,
    ) -> Adapted<Self> {
        if !entity(instance.as_str())
            || !entity(input.thread_id.as_str())
            || !entity(input.provider_session_id.as_str())
            || !entity(worker.native_session_id())
            || !super::entity(cwd, 4096)
            || !std::path::Path::new(cwd).is_absolute()
            || input.model_selection.len() != 2
            || input
                .model_selection
                .get("instanceId")
                .and_then(Value::as_str)
                != Some(instance.as_str())
            || input
                .model_selection
                .get("model")
                .and_then(Value::as_str)
                .is_none_or(|v| !entity(v))
            || !input.rest.is_empty()
            || !input.runtime_policy.is_empty()
        {
            return Err(invalid());
        }
        let now = record_timestamp(jiff::Timestamp::now(), bound_transport);
        let record = json!({
            "id":input.provider_session_id,"driver":"acp",
            "providerInstanceId":instance,"status":"ready",
            "cwd":cwd,"model":null,"capabilities":capabilities,
            "extensionStatuses":[],"createdAt":now,"updatedAt":now,"lastError":null
        });
        let provider_thread = json!({
            "id":provider_thread_id,"driver":"acp",
            "providerInstanceId":instance,"providerSessionId":input.provider_session_id,
            "appThreadId":input.thread_id,"ownerNodeId":null,
            "nativeThreadRef":{"driver":"acp","nativeId":worker.native_session_id(),"strength":"strong"},
            "nativeConversationHeadRef":null,"status":"idle",
            "firstRunOrdinal":null,"lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,
            "pendingBackgroundTasks":[],"contextUsage":null,
            "createdAt":now,"updatedAt":now
        });
        Ok(Self {
            instance,
            thread: input.thread_id,
            model_selection: input.model_selection,
            record,
            provider_thread,
            worker,
        })
    }

    /// Queue close on the actual wire owner rather than recreating a
    /// transport or targeting an unrelated session. The receiver observes
    /// wire completion only; it is not a persisted turn result.
    pub(crate) fn queue_fixture_close(
        &self,
        native_session: &str,
    ) -> Adapted<oneshot::Receiver<Adapted<()>>> {
        if native_session != self.worker.native_session_id() {
            return Err(invalid());
        }
        self.worker.queue_fixture_close(native_session)
    }

    fn bound_thread(&self, value: &Value) -> bool {
        let keys = [
            "id",
            "driver",
            "providerInstanceId",
            "providerSessionId",
            "appThreadId",
            "nativeThreadRef",
            "nativeConversationHeadRef",
            "forkedFrom",
            "handoffIds",
        ];
        keys.iter()
            .all(|key| value.get(key) == self.provider_thread.get(key))
            && value.get("ownerNodeId") == Some(&Value::Null)
            && value
                .get("pendingBackgroundTasks")
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
            && ["contextUsage", "nativeMetadata", "goal"]
                .iter()
                .all(|key| value.get(key).is_none_or(Value::is_null))
    }

    fn require_start(&self, input: &TurnInput) -> Adapted<()> {
        if input.thread_id != self.thread
            || input.model_selection != self.model_selection
            || !supported_policy(&input.runtime_policy)
            || !input
                .rest
                .iter()
                .all(|(key, v)| key == "nativeThreadHasTurns" && v.is_boolean())
            || ![
                input.run_id.as_str(),
                input.attempt_id.as_str(),
                input.root_node_id.as_str(),
            ]
            .into_iter()
            .all(entity)
            || !(1..=MAX_SAFE_ORDINAL).contains(&input.run_ordinal)
            || !(1..=MAX_SAFE_ORDINAL).contains(&input.provider_turn_ordinal)
            || !self.bound_thread(&input.provider_thread)
            || input.provider_thread["status"] != "active"
            || input.provider_thread["lastRunOrdinal"].as_i64() != Some(input.run_ordinal)
            || input.provider_thread["firstRunOrdinal"]
                .as_i64()
                .is_none_or(|n| !(1..=input.run_ordinal).contains(&n))
            || input.app_thread["id"] != self.thread.as_str()
            || input.app_thread["providerInstanceId"] != self.instance.as_str()
            || input.app_thread.get("activeProviderThreadId") != self.provider_thread.get("id")
            || [
                "worktreePath",
                "cwd",
                "archivedAt",
                "deletedAt",
                "forkedFrom",
                "workflowRun",
                "delegatedFrom",
                "handoff",
                "linkOrigin",
            ]
            .iter()
            .any(|key| input.app_thread.get(key).is_some_and(|v| !v.is_null()))
            || !input.message.as_object().is_some_and(|m| m.len() == 5)
            || input.message["messageId"]
                .as_str()
                .is_none_or(|v| !entity(v))
            || input.message["text"]
                .as_str()
                .is_none_or(|v| v.trim().is_empty() || v.len() > 64 * 1024 || v.contains('\0'))
            || !input.message["attachments"]
                .as_array()
                .is_some_and(Vec::is_empty)
            || input.message["createdBy"] != "user"
            || !matches!(
                input.message["creationSource"].as_str(),
                Some("web" | "mobile")
            )
        {
            return Err(invalid());
        }
        Ok(())
    }
}

impl ProviderSession for WireSession {
    fn provider_session(&self) -> &ProviderSessionRecord {
        &self.record
    }

    fn confirmed_startup_model(&self) -> Option<&str> {
        self.worker.confirmed_startup_model()
    }

    fn subscribe(&self) -> broadcast::Receiver<AdapterEvent> {
        self.worker.subscribe()
    }

    fn can_resume_after_restart(&self) -> bool {
        false
    }

    fn ensure_thread(&self, input: EnsureThreadInput) -> BoxFut<'_, Adapted<ProviderThreadRecord>> {
        Box::pin(async move {
            if input.thread_id != self.thread
                || input.model_selection != self.model_selection
                || !input.rest.is_empty()
                || !input.runtime_policy.is_empty()
            {
                return Err(invalid());
            }
            Ok(self.provider_thread.clone())
        })
    }

    fn resume_thread(
        &self,
        _input: ResumeThreadInput,
    ) -> BoxFut<'_, Adapted<ProviderThreadRecord>> {
        denied()
    }

    fn start_turn(&self, input: TurnInput) -> BoxFut<'_, Adapted<()>> {
        Box::pin(async move {
            self.require_start(&input)?;
            self.worker.start_turn(input).await
        })
    }

    fn steer_turn(&self, _input: SteerInput) -> BoxFut<'_, Adapted<()>> {
        denied()
    }

    fn interrupt_turn(&self, input: InterruptInput) -> BoxFut<'_, Adapted<()>> {
        Box::pin(async move {
            if !input.rest.is_empty()
                || !self.bound_thread(&input.provider_thread)
                || input.provider_thread["status"] != "active"
                || !entity(input.provider_turn_id.as_str())
            {
                return Err(invalid());
            }
            self.worker.interrupt_turn(input.provider_turn_id).await
        })
    }

    fn respond_to_runtime_request(
        &self,
        _input: RuntimeRequestResponseInput,
    ) -> BoxFut<'_, Adapted<()>> {
        denied()
    }

    fn read_thread_snapshot(
        &self,
        _input: ReadSnapshotInput,
    ) -> BoxFut<'_, Adapted<ThreadSnapshot>> {
        denied()
    }

    fn rollback_thread(&self, _input: RollbackInput) -> BoxFut<'_, Adapted<ThreadSnapshot>> {
        denied()
    }

    fn fork_thread(&self, _input: ForkInput) -> BoxFut<'_, Adapted<ProviderThreadRecord>> {
        denied()
    }
}

fn record_timestamp(now: jiff::Timestamp, bound_transport: bool) -> String {
    if bound_transport {
        // The durable ready-session writer requires canonical millisecond
        // UTC. Keep the fixture's previous timestamp representation intact.
        now.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
    } else {
        now.to_string()
    }
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn supported_policy(policy: &Map<String, Value>) -> bool {
    policy.iter().all(|(key, value)| match key.as_str() {
        "runtimeMode" => value == "approval-required",
        "interactionMode" => value == "default",
        "cwd" => value.is_null(),
        _ => false,
    })
}

fn invalid() -> AdapterError {
    AdapterError::new(
        "AcpWireInvalidBinding",
        "ACP text-only session binding did not match.",
    )
}

fn denied<T>() -> BoxFut<'static, Adapted<T>> {
    Box::pin(async {
        Err(AdapterError::new(
            "AcpWireUnsupported",
            "This operation is not supported by the ACP text-only wire session.",
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::record_timestamp;

    #[test]
    fn only_bound_transport_uses_durable_session_timestamp_format() {
        let at: jiff::Timestamp = "2024-01-01T00:00:00.123456789Z".parse().unwrap();
        assert_eq!(record_timestamp(at, true), "2024-01-01T00:00:00.123Z");
        assert_eq!(
            record_timestamp(at, false),
            "2024-01-01T00:00:00.123456789Z"
        );
    }
}
