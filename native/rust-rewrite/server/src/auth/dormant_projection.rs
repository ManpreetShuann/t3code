//! Read-only projection for one explicitly admitted server-owned dormant root.
//!
//! This is a point-in-time read, not a source of events, stream cursors or
//! transcript history. Catalog records do not themselves grant admission.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use uuid::{Uuid, Variant, Version};

use crate::native_project_store::{
    OriginalCreationSource, OriginalDormantRoot, OriginalThreadActor, ProjectStore,
    ProviderInstanceKey, ProviderRuntimeMode,
};

pub(in crate::auth) struct DormantLane {
    store: ProjectStore,
    thread_id: Uuid,
}

impl DormantLane {
    // The caller must ensure the store cannot run Preview chat or accept a
    // provider execution; persisted eligibility is not an in-flight fence.
    pub(in crate::auth) fn new(store: ProjectStore, thread_id: Uuid) -> Self {
        Self { store, thread_id }
    }

    pub(in crate::auth) fn admitted(&self) -> bool {
        self.read(GetProjection {
            thread_id: self.thread_id.to_string(),
        })
        .is_ok()
    }

    pub(super) fn read(&self, input: GetProjection) -> Result<Value, Value> {
        let not_found = || {
            projection_error(
                &input.thread_id,
                "The requested thread is not in the dormant preview.",
            )
        };
        if input.thread_id != self.thread_id.to_string() {
            return Err(not_found());
        }
        let root = self
            .store
            .original_dormant_root(&input.thread_id)
            .map_err(|_| not_found())?;
        if root.facts.actor != OriginalThreadActor::System
            || root.facts.source != OriginalCreationSource::Server
        {
            return Err(not_found());
        }
        let projection = Projection::from_root(&root).map_err(|_| not_found())?;
        serde_json::to_value(projection).map_err(|_| not_found())
    }
}

/// Read the exact authored facts from the dedicated ThreadCreate scratch
/// catalog. Only trusted provisioning supplies the project/model scope.
/// The caller separately enforces the scoped ticket and raw RPC shape.
pub(super) fn read_thread_create_projection(
    store: &ProjectStore,
    thread_id: &str,
    project_id: &str,
    instance: &ProviderInstanceKey,
    model: &str,
) -> Result<Value, Value> {
    let not_found = || {
        projection_error(
            thread_id,
            "The requested thread is not in the dormant create preview.",
        )
    };
    if !canonical_created_scope_uuid(thread_id)
        || !canonical_created_scope_uuid(project_id)
        || thread_id == project_id
    {
        return Err(not_found());
    }
    // One read snapshot applies the existing fail-closed no-turn/no-session
    // checks and reads the persisted creation facts. No catalog version or
    // dispatch receipt is used as a transcript cursor or fabricated event.
    let root = store
        .original_dormant_root(thread_id)
        .map_err(|_| not_found())?;
    if root.thread.id != thread_id
        || root.thread.project_id != project_id
        || root.facts.actor != OriginalThreadActor::User
        || !matches!(
            root.facts.source,
            OriginalCreationSource::Web | OriginalCreationSource::Mobile
        )
        || &root.facts.instance != instance
        || root.facts.model() != model
        || root.facts.runtime_mode != ProviderRuntimeMode::ApprovalRequired
    {
        return Err(not_found());
    }
    let projection = Projection::from_root(&root).map_err(|_| not_found())?;
    let mut wire = serde_json::to_value(projection).map_err(|_| not_found())?;
    let thread = wire
        .get_mut("thread")
        .and_then(Value::as_object_mut)
        .ok_or_else(not_found)?;
    // The pinned client-created thread starts with these explicitly null.
    // This isolated lane has no visit or settlement writers, so no values
    // can be observed or inferred from receipt sequence or creation time.
    for name in ["settledOverride", "settledAt", "lastVisitedAt"] {
        thread.insert(name.to_owned(), Value::Null);
    }
    Ok(wire)
}

fn canonical_created_scope_uuid(id: &str) -> bool {
    id.len() == 36
        && Uuid::try_parse(id).is_ok_and(|uuid| {
            uuid.get_variant() == Variant::RFC4122
                && uuid.get_version() == Some(Version::Random)
                && uuid.hyphenated().to_string() == id
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct GetProjection {
    #[serde(deserialize_with = "nonempty_thread_id")]
    thread_id: String,
}

fn nonempty_thread_id<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<String, D::Error> {
    let value = String::deserialize(decoder)?;
    let value = value.trim();
    if value.is_empty() {
        return Err(serde::de::Error::custom("threadId must not be empty"));
    }
    Ok(value.to_owned())
}

fn projection_error(thread_id: &str, message: &str) -> Value {
    json!({"_tag":"OrchestrationV2GetThreadProjectionError","threadId":thread_id,"message":message})
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Selection<'a> {
    instance_id: &'a str,
    model: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Lineage<'a> {
    parent_thread_id: Option<&'a str>,
    relationship_to_parent: Option<&'a str>,
    root_thread_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Thread<'a> {
    created_by: &'a str,
    creation_source: &'a str,
    id: &'a str,
    project_id: &'a str,
    title: &'a str,
    provider_instance_id: &'a str,
    model_selection: Selection<'a>,
    runtime_mode: &'a str,
    interaction_mode: &'a str,
    branch: Option<&'a str>,
    worktree_path: Option<&'a str>,
    active_provider_thread_id: Option<&'a str>,
    history_origin: &'a str,
    lineage: Lineage<'a>,
    forked_from: Option<Value>,
    created_at: String,
    updated_at: String,
    archived_at: Option<String>,
    deleted_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pinned_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pin_order_key: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Projection<'a> {
    thread: Thread<'a>,
    runs: [(); 0],
    attempts: [(); 0],
    nodes: [(); 0],
    subagents: [(); 0],
    provider_sessions: [(); 0],
    provider_threads: [(); 0],
    provider_turns: [(); 0],
    runtime_requests: [(); 0],
    messages: [(); 0],
    plans: [(); 0],
    turn_items: [(); 0],
    checkpoint_scopes: [(); 0],
    checkpoints: [(); 0],
    context_handoffs: [(); 0],
    context_transfers: [(); 0],
    visible_turn_items: [(); 0],
    updated_at: String,
}

impl<'a> Projection<'a> {
    fn from_root(root: &'a OriginalDormantRoot) -> Result<Self, time::error::Format> {
        let updated_at = root.updated_at.format(&Rfc3339)?;
        Ok(Self {
            thread: Thread {
                created_by: root.facts.actor.as_str(),
                creation_source: root.facts.source.as_str(),
                id: &root.thread.id,
                project_id: &root.thread.project_id,
                title: &root.thread.title,
                provider_instance_id: root.facts.instance.as_str(),
                model_selection: Selection {
                    instance_id: root.facts.instance.as_str(),
                    model: root.facts.model(),
                },
                runtime_mode: root.facts.runtime_mode.as_str(),
                interaction_mode: root.facts.interaction_mode.as_str(),
                branch: None,
                worktree_path: None,
                active_provider_thread_id: None,
                history_origin: "native",
                lineage: Lineage {
                    parent_thread_id: None,
                    relationship_to_parent: None,
                    root_thread_id: &root.thread.id,
                },
                forked_from: None,
                created_at: root.created_at.format(&Rfc3339)?,
                updated_at: updated_at.clone(),
                archived_at: root
                    .archived_at
                    .map(|date| date.format(&Rfc3339))
                    .transpose()?,
                deleted_at: None,
                pinned_at: root
                    .pin
                    .as_ref()
                    .map(|pin| pin.observed_at.format(&Rfc3339))
                    .transpose()?,
                pin_order_key: root.pin.as_ref().and_then(|pin| pin.order_key.as_deref()),
            },
            runs: [],
            attempts: [],
            nodes: [],
            subagents: [],
            provider_sessions: [],
            provider_threads: [],
            provider_turns: [],
            runtime_requests: [],
            messages: [],
            plans: [],
            turn_items: [],
            checkpoint_scopes: [],
            checkpoints: [],
            context_handoffs: [],
            context_transfers: [],
            visible_turn_items: [],
            updated_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        path::Path,
        process::{Command as Process, Stdio},
    };

    use super::*;
    use crate::native_project_store::{
        Command, OpaqueProviderSessionKey, OriginalDormantRootFacts, ProviderInteractionMode,
        ThreadPinCommand,
    };

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    fn input(thread_id: Uuid) -> GetProjection {
        serde_json::from_value(json!({"threadId":thread_id.to_string()})).unwrap()
    }

    fn roots() -> (tempfile::TempDir, DormantLane, Uuid, Uuid, String) {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let project_id = id();
        store
            .dispatch(Command::ProjectCreate {
                command_id: id(),
                project_id: project_id.clone(),
                title: "Disposable test project".into(),
            })
            .unwrap();
        let root_id = Uuid::new_v4();
        let untrusted_id = Uuid::new_v4();
        for (thread_id, actor, source) in [
            (
                root_id,
                OriginalThreadActor::System,
                OriginalCreationSource::Server,
            ),
            (
                untrusted_id,
                OriginalThreadActor::User,
                OriginalCreationSource::Web,
            ),
        ] {
            let facts = OriginalDormantRootFacts::new(
                actor,
                source,
                ProviderInstanceKey::parse("disposable-acp").unwrap(),
                "test-model",
                ProviderRuntimeMode::ApprovalRequired,
                ProviderInteractionMode::Plan,
            )
            .unwrap();
            store
                .create_original_dormant_root(
                    id(),
                    thread_id.to_string(),
                    project_id.clone(),
                    "Dormant test root".into(),
                    &facts,
                )
                .unwrap();
        }
        (
            dir,
            DormantLane::new(store, root_id),
            root_id,
            untrusted_id,
            project_id,
        )
    }

    #[test]
    fn only_the_explicitly_admitted_server_root_projects() {
        let (_dir, mut lane, root, untrusted, project) = roots();
        let output = lane.read(input(root)).unwrap();
        let thread = &output["thread"];
        assert_eq!(thread["id"], root.to_string());
        assert_eq!(thread["projectId"], project);
        assert_eq!(
            thread["lineage"],
            json!({
                "rootThreadId": root.to_string(), "parentThreadId": null, "relationshipToParent": null,
            })
        );
        assert_eq!(thread["createdBy"], "system");
        assert_eq!(thread["creationSource"], "server");
        assert_eq!(
            thread["modelSelection"],
            json!({
                "instanceId": "disposable-acp", "model": "test-model",
            })
        );
        assert_eq!(thread["providerInstanceId"], "disposable-acp");
        assert_eq!(thread["runtimeMode"], "approval-required");
        assert_eq!(thread["interactionMode"], "plan");
        for field in [
            "branch",
            "worktreePath",
            "forkedFrom",
            "activeProviderThreadId",
            "archivedAt",
            "deletedAt",
        ] {
            assert_eq!(thread.get(field), Some(&Value::Null), "{field}");
        }
        assert_eq!(thread["createdAt"], thread["updatedAt"]);
        assert_eq!(output["updatedAt"], thread["updatedAt"]);
        for field in [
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
        ] {
            assert_eq!(output.get(field), Some(&json!([])), "{field}");
        }
        assert_eq!(output.as_object().unwrap().len(), 18);
        assert!(!thread.as_object().unwrap().contains_key("pinnedAt"));
        assert!(
            serde_json::from_value::<GetProjection>(
                json!({"threadId": root.to_string(), "cursor": 0})
            )
            .is_err()
        );
        let denied = lane.read(input(untrusted)).unwrap_err();
        lane.thread_id = untrusted;
        assert_eq!(lane.read(input(untrusted)).unwrap_err(), denied);
        assert_eq!(denied["_tag"], "OrchestrationV2GetThreadProjectionError");
        assert_eq!(denied["threadId"], untrusted.to_string());
    }

    #[test]
    fn created_projection_uses_only_exact_client_authored_dormant_facts() {
        let (_dir, lane, system, web, project) = roots();
        let instance = ProviderInstanceKey::parse("disposable-acp").unwrap();
        let read = |thread: &str| {
            read_thread_create_projection(&lane.store, thread, &project, &instance, "test-model")
        };
        let web = web.to_string();
        let first = read(&web).unwrap();
        let expected = lane.store.original_dormant_root(&web).unwrap();
        let mut expected = serde_json::to_value(Projection::from_root(&expected).unwrap()).unwrap();
        expected["thread"]["settledOverride"] = Value::Null;
        expected["thread"]["settledAt"] = Value::Null;
        expected["thread"]["lastVisitedAt"] = Value::Null;
        assert_eq!(first, expected);
        assert_eq!(first["thread"]["createdBy"], "user");
        assert_eq!(first["thread"]["creationSource"], "web");
        assert_eq!(first["thread"]["interactionMode"], "plan");
        assert_eq!(first["messages"], json!([]));
        assert_eq!(first["providerSessions"], json!([]));
        assert_eq!(first["providerTurns"], json!([]));
        assert!(first.get("cursor").is_none());

        let mobile = id();
        let facts = OriginalDormantRootFacts::new(
            OriginalThreadActor::User,
            OriginalCreationSource::Mobile,
            instance.clone(),
            "test-model",
            ProviderRuntimeMode::ApprovalRequired,
            ProviderInteractionMode::Default,
        )
        .unwrap();
        lane.store
            .create_original_dormant_root(
                id(),
                mobile.clone(),
                project.clone(),
                "Dormant mobile root".into(),
                &facts,
            )
            .unwrap();
        let mobile_projection = read(&mobile).unwrap();
        assert_eq!(mobile_projection["thread"]["creationSource"], "mobile");
        assert_eq!(mobile_projection["thread"]["interactionMode"], "default");
        assert_eq!(mobile_projection["thread"]["title"], "Dormant mobile root");

        // Scope, source and dormant eligibility are independent: exact
        // client-created facts don't grant admission under a different
        // prototype or after a provider identity exists in the catalog.
        for denied in [&project, &system.to_string(), &format!(" {mobile}"), &id()] {
            let error = read(denied).unwrap_err();
            assert_eq!(error["_tag"], "OrchestrationV2GetThreadProjectionError");
            assert_eq!(error["threadId"], denied.as_str());
        }
        for (other_project, other_instance, model) in [
            (id(), instance.clone(), "test-model"),
            (
                project.clone(),
                ProviderInstanceKey::parse("not-this-instance").unwrap(),
                "test-model",
            ),
            (project.clone(), instance.clone(), "not-this-model"),
        ] {
            assert!(
                read_thread_create_projection(
                    &lane.store,
                    &mobile,
                    &other_project,
                    &other_instance,
                    model,
                )
                .is_err()
            );
        }
        let session = lane
            .store
            .prepare_provider_session(&mobile, &instance)
            .unwrap();
        lane.store
            .record_opened_provider_session(
                &session,
                OpaqueProviderSessionKey::for_opened_session(),
            )
            .unwrap();
        assert!(read(&mobile).is_err());
    }

    #[test]
    fn archive_and_pin_are_serialized_only_from_store_facts() {
        let (_dir, lane, root, _, _) = roots();
        lane.store
            .dispatch_thread_pin(ThreadPinCommand::Pin {
                command_id: id(),
                thread_id: root.to_string(),
                order_key: Some("first".into()),
            })
            .unwrap();
        lane.store
            .dispatch(Command::ThreadArchive {
                command_id: id(),
                thread_id: root.to_string(),
            })
            .unwrap();
        let expected = lane.store.original_dormant_root(&root.to_string()).unwrap();
        let output = lane.read(input(root)).unwrap();
        assert_eq!(
            output["thread"]["pinnedAt"],
            expected.pin.unwrap().observed_at.format(&Rfc3339).unwrap()
        );
        assert_eq!(output["thread"]["pinOrderKey"], "first");
        assert_eq!(
            output["thread"]["archivedAt"],
            expected.archived_at.unwrap().format(&Rfc3339).unwrap()
        );
    }

    #[tokio::test]
    async fn dormant_auth_registers_only_bootstrap_ticket_and_ws_routes() {
        use crate::auth::{BrowserAuth, routes};
        use axum::{
            body::Body,
            http::{Request, StatusCode, header},
        };
        use tower::ServiceExt;

        let (dir, _lane, root, untrusted, _) = roots();
        let fresh_handle = || ProjectStore::open(dir.path()).unwrap();
        let address = "127.0.0.1:43831".parse().unwrap();
        let credential = "7".repeat(64);
        let auth = || BrowserAuth::new(address, Uuid::new_v4(), Some(&credential)).unwrap();
        assert!(
            BrowserAuth::new(address, Uuid::new_v4(), None)
                .unwrap()
                .with_test_dormant_projection(fresh_handle(), root)
                .is_err()
        );
        assert!(
            auth()
                .with_test_dormant_projection(fresh_handle(), untrusted)
                .is_err()
        );
        let dormant = auth()
            .with_test_dormant_projection(fresh_handle(), root)
            .unwrap();
        assert!(
            dormant
                .clone()
                .with_project_metadata(fresh_handle())
                .is_err()
        );
        assert!(
            dormant
                .clone()
                .with_test_thread_fixture(dir.path(), false)
                .is_err()
        );

        let app = routes(dormant);
        let request = |method: &str, path: &str| {
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::HOST, "127.0.0.1:43831")
        };
        async fn status(app: axum::Router, req: Request<Body>) -> StatusCode {
            app.oneshot(req).await.unwrap().status()
        }
        for path in [
            "/api/orchestration/shell",
            "/api/orchestration/threads/thread/bounded",
            "/api/orchestration/threads/thread/history",
            "/api/native/projects",
        ] {
            assert_eq!(
                status(
                    app.clone(),
                    request("GET", path).body(Body::empty()).unwrap()
                )
                .await,
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        assert_eq!(
            status(
                app.clone(),
                request("GET", "/api/auth/session")
                    .body(Body::empty())
                    .unwrap()
            )
            .await,
            StatusCode::FORBIDDEN
        );
        for path in [
            "/api/auth/websocket-ticket/rpc",
            "/ws?orchestrationProtocol=2",
        ] {
            let verb = if path.starts_with("/ws") {
                "GET"
            } else {
                "POST"
            };
            assert_eq!(
                status(
                    app.clone(),
                    request(verb, path)
                        .header(header::ORIGIN, "http://foreign.example")
                        .body(Body::empty())
                        .unwrap()
                )
                .await,
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                status(
                    app.clone(),
                    request(verb, path)
                        .header(header::ORIGIN, "http://127.0.0.1:43831")
                        .body(Body::empty())
                        .unwrap()
                )
                .await,
                StatusCode::UNAUTHORIZED
            );
        }
    }

    #[test]
    fn dormant_rpc_fences_requests_including_if_read_scope_absent() {
        use super::super::Connection;
        use std::sync::Arc;
        let (_dir, lane, root, untrusted, _) = roots();
        let lane = Arc::new(lane);
        let request = |tag: &str, payload: Value| {
            json!({"_tag":"Request","id":"p","tag": tag,"payload": payload}).to_string()
        };
        let project = |id: Uuid| {
            request(
                "orchestration.getThreadProjection",
                json!({"threadId": id.to_string()}),
            )
        };
        let mut unscoped = Connection {
            dormant_projection: Some(lane.clone()),
            ..Default::default()
        };
        assert!(unscoped.handle_message(&project(root)).is_err());
        let mut scoped = Connection {
            can_read: true,
            dormant_projection: Some(lane),
            ..Default::default()
        };
        let result = scoped.handle_message(&project(root)).unwrap().unwrap();
        assert_eq!(result["exit"]["_tag"], "Success");
        assert_eq!(result["exit"]["value"]["thread"]["id"], root.to_string());
        let error = scoped.handle_message(&project(untrusted)).unwrap().unwrap();
        assert_eq!(
            error["exit"]["cause"][0]["error"]["_tag"],
            "OrchestrationV2GetThreadProjectionError"
        );
        for tag in [
            "orchestration.dispatchCommand",
            "orchestration.subscribeThread",
            "orchestration.subscribeShell",
            "server.getConfig",
            "server.probe",
        ] {
            assert!(
                scoped.handle_message(&request(tag, json!({}))).is_err(),
                "{tag}"
            );
        }
    }

    // Explicit opt-in: cargo test -p t3-native-server dormant_projection_matches_pinned
    // -- --ignored. Node and the pinned Effect dependency must be installed.
    #[test]
    #[ignore = "requires Node and the pinned contract dependencies"]
    fn dormant_projection_matches_pinned_original_schema() {
        let (_dir, lane, root, missing, _) = roots();
        let sample = json!({
            "input": {"threadId": root.to_string()},
            "output": lane.read(input(root)).unwrap(),
            "error": lane.read(input(missing)).unwrap_err(),
        });
        let verifier = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tools/verify-thread-projection-schema.mjs");
        let mut node = Process::new("node")
            .arg(verifier)
            .stdin(Stdio::piped())
            .spawn()
            .expect("start pinned schema decoder");
        node.stdin
            .take()
            .unwrap()
            .write_all(sample.to_string().as_bytes())
            .unwrap();
        let status = node.wait().unwrap();
        assert!(
            status.success(),
            "pinned schema did not accept dormant root payload"
        );
    }
}
