//! `message.dispatch` with uploaded attachments on the services lane: the send
//! claims each pending upload into the thread's folder under a fresh id
//! (`AttachmentClaims.claimPendingAttachments`) and removes the copies when the
//! command is refused or replays an earlier one.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use t3_native_server::services::server_misc::attachments::{attachments_dir, create_pending_id};
use t3_native_server::services::{Dispatch, ServiceContext, route};

const SCOPES: [&str; 3] = [
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
];
const PROJECT: &str = "5f8e2f0c-3d0e-4e56-8d31-0b6a5c2f7a10";
const THREAD: &str = "thread:with-files";
const BODY: &[u8] = b"remember the milk";

struct Fixture {
    _temp: tempfile::TempDir,
    ctx: ServiceContext,
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        std::fs::create_dir_all(workspace.join("app")).unwrap();
        let fixture = Self {
            ctx: ServiceContext {
                state_dir: root.join("state"),
                workspace_root: workspace,
                granted_scopes: SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            },
            _temp: temp,
        };
        let app = fixture.ctx.workspace_root.join("app");
        fixture
            .ok(
                "projects.mutate",
                json!({
                    "type": "project.create", "commandId": "create-project", "projectId": PROJECT,
                    "title": "App", "workspaceRoot": app,
                }),
            )
            .await;
        fixture
            .ok(
                "orchestration.dispatchCommand",
                json!({
                    "type": "thread.create", "commandId": "create-thread", "threadId": THREAD,
                    "projectId": PROJECT, "title": "Files",
                    "modelSelection": {"instanceId": "codex", "model": "gpt-5.1-codex"},
                    "runtimeMode": "full-access", "interactionMode": "default",
                    "branch": null, "worktreePath": null,
                    "createdBy": "user", "creationSource": "web",
                }),
            )
            .await;
        fixture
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

    /// An upload waiting in the pending folder, as `assets.createUrl` and the upload route leave it.
    fn upload(&self, name: &str, bytes: &[u8]) -> Value {
        let id = create_pending_id(Some(".txt"));
        let directory = attachments_dir(&self.ctx.state_dir);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(format!("{id}.txt")), bytes).unwrap();
        json!({
            "type": "file", "id": id, "name": name,
            "mimeType": "Text/Plain", "sizeBytes": bytes.len(),
        })
    }

    fn files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(attachments_dir(&self.ctx.state_dir))
            .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
            .unwrap_or_default();
        files.sort();
        files
    }

    fn claimed(&self) -> Vec<PathBuf> {
        self.files()
            .into_iter()
            .filter(|path| !file_name(path).starts_with("pending-"))
            .collect()
    }

    /// The attachments of the stored `message.updated` events of the thread.
    fn stored_attachments(&self) -> Vec<Value> {
        let database =
            t3_native_server::services::orchestration::db::Store::open(&self.ctx.state_dir)
                .unwrap();
        let mut statement = database
            .connection()
            .prepare(
                "SELECT payload_json FROM orchestration_events
                 WHERE stream_id = ?1 AND event_type = 'message.updated' ORDER BY sequence",
            )
            .unwrap();
        statement
            .query_map([THREAD], |row| row.get::<_, String>(0))
            .unwrap()
            .flat_map(|payload| {
                let payload: Value = serde_json::from_str(&payload.unwrap()).unwrap();
                payload["attachments"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .collect()
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

fn send(command_id: &str, attachments: &[Value]) -> Value {
    json!({
        "type": "message.dispatch", "commandId": command_id, "threadId": THREAD,
        "messageId": format!("message:{command_id}"), "text": "see attached",
        "attachments": attachments,
        "dispatchMode": {"type": "queue_after_active"},
        "createdBy": "user", "creationSource": "web",
    })
}

fn detail(error: &Value) -> String {
    error.to_string()
}

#[tokio::test]
async fn a_send_claims_its_uploads_into_the_threads_folder() {
    let fixture = Fixture::new().await;
    let upload = fixture.upload("notes.txt", BODY);
    let pending = upload["id"].as_str().unwrap().to_owned();

    let reply = fixture
        .ok(
            "orchestration.dispatchCommand",
            send("send-1", std::slice::from_ref(&upload)),
        )
        .await;
    assert!(reply["sequence"].as_u64().unwrap() > 0);

    let stored = fixture.stored_attachments();
    assert_eq!(stored.len(), 1, "{stored:?}");
    let id = stored[0]["id"].as_str().unwrap();
    assert!(id.starts_with("thread-with-files-"), "{id}");
    assert_ne!(id, pending);
    assert_eq!(stored[0]["name"], "notes.txt");
    assert_eq!(
        stored[0]["mimeType"], "text/plain",
        "lowercased by the claim"
    );
    assert_eq!(stored[0]["sizeBytes"], BODY.len());

    let claimed = fixture.claimed();
    assert_eq!(claimed.len(), 1, "{claimed:?}");
    assert_eq!(file_name(&claimed[0]), format!("{id}.txt"));
    assert_eq!(std::fs::read(&claimed[0]).unwrap(), BODY);
    assert!(
        attachments_dir(&fixture.ctx.state_dir)
            .join(format!("{pending}.txt"))
            .exists(),
        "the pending upload stays for a retry"
    );
}

#[tokio::test]
async fn an_upload_that_is_gone_or_the_wrong_size_refuses_the_send() {
    let fixture = Fixture::new().await;
    let mut wrong_size = fixture.upload("notes.txt", BODY);
    wrong_size["sizeBytes"] = json!(BODY.len() + 1);
    let error = fixture
        .fail(
            "orchestration.dispatchCommand",
            send("wrong-size", &[wrong_size]),
        )
        .await;
    assert!(
        detail(&error)
            .contains("Attachment 'notes.txt' cannot be sent: stored size does not match."),
        "{error}"
    );

    let mut gone = fixture.upload("later.txt", BODY);
    let missing = create_pending_id(Some(".txt"));
    gone["id"] = json!(missing);
    let error = fixture
        .fail("orchestration.dispatchCommand", send("gone", &[gone]))
        .await;
    assert!(
        detail(&error).contains(
            "Attachment 'later.txt' cannot be sent: attachment not found (removed or expired)."
        ),
        "{error}"
    );
    assert!(
        fixture.claimed().is_empty(),
        "a refused claim leaves no copy"
    );
    assert!(fixture.stored_attachments().is_empty());
}

#[tokio::test]
async fn a_retry_of_an_accepted_send_keeps_only_the_first_copy() {
    let fixture = Fixture::new().await;
    let upload = fixture.upload("notes.txt", BODY);
    let command = send("send-twice", std::slice::from_ref(&upload));
    fixture
        .ok("orchestration.dispatchCommand", command.clone())
        .await;
    let first = fixture.claimed();
    assert_eq!(first.len(), 1);

    fixture.ok("orchestration.dispatchCommand", command).await;
    assert_eq!(fixture.claimed(), first, "the replay's copy is removed");
    assert_eq!(fixture.stored_attachments().len(), 1);
}

#[tokio::test]
async fn a_send_the_orchestrator_refuses_removes_its_copies() {
    let fixture = Fixture::new().await;
    let upload = fixture.upload("notes.txt", BODY);
    let mut command = send("send-nowhere", std::slice::from_ref(&upload));
    command["threadId"] = json!("thread:missing");
    fixture.fail("orchestration.dispatchCommand", command).await;
    assert!(fixture.claimed().is_empty(), "{:?}", fixture.claimed());
}

#[tokio::test]
async fn a_send_without_uploads_claims_nothing() {
    let fixture = Fixture::new().await;
    fixture
        .ok("orchestration.dispatchCommand", send("plain", &[]))
        .await;
    assert!(fixture.files().is_empty());
}
