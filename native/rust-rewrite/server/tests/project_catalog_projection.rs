//! A project created through `projects.mutate` reaches the orchestration store: its event, its
//! `projection_projects` row and its command receipt, so the shell snapshot and stream, thread
//! creation and message dispatch all see it, and a delete honours the project's threads.

use std::time::Duration;

use serde_json::{Value, json};
use t3_native_server::services::orchestration::db::Store;
use t3_native_server::services::{Dispatch, ServiceContext, route};
use tokio::sync::mpsc;

const SCOPES: [&str; 3] = [
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
];
const PROJECT: &str = "5f8e2f0c-3d0e-4e56-8d31-0b6a5c2f7a10";
const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const WAIT: Duration = Duration::from_secs(5);

struct Fixture {
    _temp: tempfile::TempDir,
    ctx: ServiceContext,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        std::fs::create_dir_all(workspace.join("app")).unwrap();
        Self {
            ctx: ServiceContext {
                state_dir: root.join("state"),
                workspace_root: workspace,
                granted_scopes: SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            },
            _temp: temp,
        }
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        route(&self.ctx, "viewer", tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} went unanswered"))
    }

    async fn ok(&self, tag: &str, payload: Value) -> Value {
        match self.call(tag, payload).await {
            Dispatch::Success(value) => value,
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
            Dispatch::Stream { .. } => panic!("{tag} streamed"),
        }
    }

    async fn fail(&self, tag: &str, payload: Value) -> Value {
        match self.call(tag, payload).await {
            Dispatch::Failure(error) => error,
            _ => panic!("{tag} was expected to fail"),
        }
    }

    async fn shell(&self) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
        match self.call("orchestration.subscribeShell", json!({})).await {
            Dispatch::Stream { initial, updates } => (initial, updates),
            _ => panic!("subscribeShell did not stream"),
        }
    }

    fn app(&self) -> String {
        self.ctx
            .workspace_root
            .join("app")
            .to_string_lossy()
            .into_owned()
    }

    fn create(&self, command_id: &str) -> Value {
        json!({
            "type": "project.create",
            "commandId": command_id,
            "projectId": PROJECT,
            "title": "App",
            "workspaceRoot": self.app(),
        })
    }

    async fn dispatch(&self, payload: Value) -> Value {
        self.ok("orchestration.dispatchCommand", payload).await
    }

    fn database(&self) -> Store {
        Store::open(&self.ctx.state_dir).unwrap()
    }
}

fn count(store: &Store, sql: &str, parameter: &str) -> i64 {
    store
        .connection()
        .query_row(sql, [parameter], |row| row.get(0))
        .unwrap()
}

async fn next_until(
    updates: &mut mpsc::Receiver<Vec<Value>>,
    done: impl Fn(&Value) -> bool,
) -> Value {
    loop {
        let batch = tokio::time::timeout(WAIT, updates.recv())
            .await
            .expect("the stream delivers within the wait")
            .expect("the stream stays open");
        if let Some(item) = batch.into_iter().find(|item| done(item)) {
            return item;
        }
    }
}

fn thread(command_id: &str) -> Value {
    json!({
        "type": "thread.create",
        "commandId": command_id,
        "threadId": THREAD,
        "projectId": PROJECT,
        "title": "Port the engine",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "createdBy": "user",
        "creationSource": "web",
    })
}

#[tokio::test]
async fn a_created_project_is_in_the_shell_snapshot() {
    let fixture = Fixture::new();
    let (initial, _) = fixture.shell().await;
    assert_eq!(initial[0]["snapshot"]["projects"], json!([]));

    let project = fixture
        .ok("projects.mutate", fixture.create("create-1"))
        .await;
    assert_eq!(project["id"], PROJECT);

    let (initial, _) = fixture.shell().await;
    let projects = initial[0]["snapshot"]["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0]["id"], PROJECT);
    assert_eq!(projects[0]["title"], "App");
    assert_eq!(projects[0]["workspaceRoot"], fixture.app());
    assert_eq!(projects[0]["hasCustomTitle"], false);
    assert!(initial[0]["snapshot"]["snapshotSequence"].as_u64().unwrap() > 0);

    let store = fixture.database();
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM orchestration_events
             WHERE aggregate_kind = 'project' AND stream_id = ?1 AND event_type = 'project.created'",
            PROJECT
        ),
        1
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM orchestration_command_receipts
             WHERE command_id = ?1 AND aggregate_kind = 'project' AND status = 'accepted'",
            "create-1"
        ),
        1
    );
}

#[tokio::test]
async fn a_replayed_create_writes_nothing_more() {
    let fixture = Fixture::new();
    let first = fixture
        .ok("projects.mutate", fixture.create("create-1"))
        .await;
    let replay = fixture
        .ok("projects.mutate", fixture.create("create-1"))
        .await;
    assert_eq!(first, replay);
    let events = count(
        &fixture.database(),
        "SELECT COUNT(*) FROM orchestration_events WHERE aggregate_kind = 'project' AND stream_id = ?1",
        PROJECT,
    );
    assert_eq!(events, 1);

    let duplicate = fixture
        .fail("projects.mutate", fixture.create("create-2"))
        .await;
    assert_eq!(duplicate["_tag"], "ProjectMutationError");
    assert_eq!(
        count(
            &fixture.database(),
            "SELECT COUNT(*) FROM orchestration_events WHERE aggregate_kind = 'project' AND stream_id = ?1",
            PROJECT,
        ),
        1
    );
}

#[tokio::test]
async fn project_changes_reach_a_live_shell_stream() {
    let fixture = Fixture::new();
    let (_, mut updates) = fixture.shell().await;

    fixture
        .ok("projects.mutate", fixture.create("create-1"))
        .await;
    let created = next_until(&mut updates, |item| item["kind"] == "project.updated").await;
    assert_eq!(created["project"]["id"], PROJECT);
    assert_eq!(created["project"]["title"], "App");

    fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "update-1",
                "projectId": PROJECT,
                "title": "Renamed",
                "pinned": true,
            }),
        )
        .await;
    let updated = next_until(&mut updates, |item| {
        item["kind"] == "project.updated" && item["project"]["title"] == "Renamed"
    })
    .await;
    assert_eq!(updated["project"]["hasCustomTitle"], true);
    assert!(!updated["project"]["pinnedAt"].is_null());

    fixture
        .ok(
            "projects.mutate",
            json!({"type": "project.delete", "commandId": "delete-1", "projectId": PROJECT}),
        )
        .await;
    let removed = next_until(&mut updates, |item| item["kind"] == "project.removed").await;
    assert_eq!(removed["projectId"], PROJECT);
    let (initial, _) = fixture.shell().await;
    assert_eq!(initial[0]["snapshot"]["projects"], json!([]));
}

#[tokio::test]
async fn a_project_with_threads_is_not_deleted_without_force() {
    let fixture = Fixture::new();
    fixture
        .ok("projects.mutate", fixture.create("create-1"))
        .await;
    fixture.dispatch(thread("create-thread")).await;

    let refused = fixture
        .fail(
            "projects.mutate",
            json!({"type": "project.delete", "commandId": "delete-1", "projectId": PROJECT}),
        )
        .await;
    assert_eq!(refused["_tag"], "ProjectMutationError");
    assert_eq!(
        refused["message"],
        format!("Project {PROJECT} is not empty.")
    );
    let (initial, _) = fixture.shell().await;
    assert_eq!(
        initial[0]["snapshot"]["projects"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        initial[0]["snapshot"]["threads"].as_array().unwrap().len(),
        1
    );

    let deleted = fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.delete",
                "commandId": "delete-2",
                "projectId": PROJECT,
                "force": true,
            }),
        )
        .await;
    assert!(!deleted["deletedAt"].is_null());
    let (initial, _) = fixture.shell().await;
    assert_eq!(initial[0]["snapshot"]["projects"], json!([]));
    assert_eq!(initial[0]["snapshot"]["threads"], json!([]));
}

#[tokio::test]
async fn a_thread_for_a_created_project_reads_back_with_it() {
    let fixture = Fixture::new();
    fixture
        .ok("projects.mutate", fixture.create("create-1"))
        .await;
    fixture.dispatch(thread("create-thread")).await;
    let (initial, _) = fixture.shell().await;
    let snapshot = &initial[0]["snapshot"];
    assert_eq!(snapshot["projects"][0]["id"], PROJECT);
    assert_eq!(snapshot["threads"][0]["projectId"], PROJECT);
}

/// `buildProjectCreateCommand` in `packages/client-runtime/src/operations/projects.ts`: what the
/// web client's add-project dialog sends.
#[tokio::test]
async fn the_web_clients_add_project_command_reaches_the_shell() {
    let fixture = Fixture::new();
    let missing = fixture.ctx.workspace_root.join("brand-new");
    fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "web-add",
                "projectId": PROJECT,
                "title": "brand-new",
                "workspaceRoot": missing.to_string_lossy(),
                "createWorkspaceRootIfMissing": true,
                "defaultModelSelection": null,
            }),
        )
        .await;
    assert!(missing.is_dir());
    let (initial, _) = fixture.shell().await;
    let project = &initial[0]["snapshot"]["projects"][0];
    assert_eq!(project["id"], PROJECT);
    assert_eq!(project["workspaceRoot"], missing.to_string_lossy().as_ref());
    assert_eq!(project["defaultModelSelection"], Value::Null);
}

#[tokio::test]
async fn a_new_named_project_reaches_the_shell() {
    let fixture = Fixture::new();
    let created = fixture
        .ok("projects.createNew", json!({"name": "Shell Notes"}))
        .await;
    let (initial, _) = fixture.shell().await;
    let projects = initial[0]["snapshot"]["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0]["id"], created["projectId"]);
    assert_eq!(projects[0]["title"], "Shell Notes");
    assert_eq!(projects[0]["workspaceRoot"], created["workspaceRoot"]);
}
