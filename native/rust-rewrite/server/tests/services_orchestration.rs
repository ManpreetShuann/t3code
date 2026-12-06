//! The `orchestration.*` read methods through the family's dispatch, on a
//! database the Rust store creates, and a schema check against the database
//! the original's own migrations built.

use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::Connection;
use serde_json::{Value, json};
use t3_native_server::services::orchestration::db::{DATABASE_FILE, Store, build_migration_head};
use t3_native_server::services::orchestration::{OrchestrationOptions, OrchestrationServices};
use t3_native_server::services::{Dispatch, ServiceContext};
use tempfile::TempDir;

const READ: &str = "orchestration:read";

/// The schema of a database the original's migrations built, captured by
/// `tools/orchestration-capture-schema.mjs`.
const CAPTURED: &str = include_str!("../fixtures/orchestration-schema.json");

struct Harness {
    dir: TempDir,
    services: OrchestrationServices,
}

impl Harness {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        Self::with_options(dir, OrchestrationOptions::default())
    }

    fn with_options(dir: TempDir, options: OrchestrationOptions) -> Self {
        let services = OrchestrationServices::new(dir.path(), options);
        Self { dir, services }
    }

    fn state_dir(&self) -> &Path {
        self.dir.path()
    }

    /// The store, which creates the database on its first open.
    fn store(&self) -> Store {
        Store::open(self.state_dir()).unwrap()
    }

    fn ctx(&self, scopes: &[&str]) -> ServiceContext {
        ServiceContext {
            state_dir: self.state_dir().to_path_buf(),
            workspace_root: self.state_dir().to_path_buf(),
            granted_scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        }
    }

    fn call_as(&self, scopes: &[&str], tag: &str, payload: Value) -> Dispatch {
        self.services
            .dispatch(&self.ctx(scopes), tag, &payload)
            .unwrap_or_else(|| panic!("{tag} is not owned"))
    }

    fn ok(&self, tag: &str, payload: Value) -> Value {
        match self.call_as(&[READ], tag, payload) {
            Dispatch::Success(value) => value,
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
            Dispatch::Stream { .. } => panic!("{tag} answered a stream"),
        }
    }

    fn err(&self, tag: &str, payload: Value) -> Value {
        match self.call_as(&[READ], tag, payload) {
            Dispatch::Failure(error) => error,
            Dispatch::Success(value) => panic!("{tag} succeeded: {value}"),
            Dispatch::Stream { .. } => panic!("{tag} answered a stream"),
        }
    }
}

/// The objects of a database, as the capture tool records them.
fn objects(sql: &Connection) -> BTreeSet<String> {
    let mut statement = sql
        .prepare("SELECT type, name, COALESCE(sql, '') FROM sqlite_master")
        .unwrap();
    statement
        .query_map([], |row| {
            Ok(format!(
                "{} {} {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                normalize(&row.get::<_, String>(2)?),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// SQLite stores a statement as written, so whitespace differs between a
/// migration and a replay of the same text.
fn normalize(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn fresh_database_matches_the_schema_the_original_migrations_build() {
    let harness = Harness::new();
    let store = harness.store();
    let captured: Value = serde_json::from_str(CAPTURED).unwrap();

    let expected: BTreeSet<String> = captured["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|object| {
            format!(
                "{} {} {}",
                object["type"].as_str().unwrap(),
                object["name"].as_str().unwrap(),
                normalize(object["sql"].as_str().unwrap_or_default()),
            )
        })
        .collect();
    let built = objects(store.connection());
    let missing: Vec<&String> = expected.difference(&built).collect();
    let extra: Vec<&String> = built.difference(&expected).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "missing {missing:#?}\nextra {extra:#?}"
    );
}

#[test]
fn fresh_database_records_every_migration_the_original_applied() {
    let harness = Harness::new();
    let store = harness.store();
    let captured: Value = serde_json::from_str(CAPTURED).unwrap();

    let expected: Vec<(i64, String)> = captured["migrations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|migration| {
            (
                migration["id"].as_i64().unwrap(),
                migration["name"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(store.recorded_migrations().unwrap(), expected);
    assert_eq!(store.migration_head().unwrap(), build_migration_head());
    assert_eq!(build_migration_head(), expected.last().unwrap().0);
    // Every V2 migration is applied, so none is skipped.
    assert_eq!(store.skipped_v2_migrations().unwrap(), Vec::<String>::new());
}

#[test]
fn the_store_opens_the_database_the_original_names() {
    let harness = Harness::new();
    drop(harness.store());
    assert!(harness.state_dir().join(DATABASE_FILE).exists());
    // A second open finds the schema and leaves it alone.
    let store = harness.store();
    assert_eq!(store.migration_head().unwrap(), build_migration_head());
    assert!(store.has_table("orchestration_events").unwrap());
}

/// Rows for one thread, enough for every read under test.
fn seed(sql: &Connection) {
    sql.execute_batch(
        r#"
        INSERT INTO projection_projects
          (project_id, title, workspace_root, scripts_json, created_at, updated_at,
           has_custom_title, tracked_folders_json)
        VALUES ('p1', 'Demo', '/work/demo', '[]', '2026-01-01T00:00:00.000Z',
                '2026-01-02T00:00:00.000Z', 1, '[]');

        INSERT INTO orchestration_v2_projection_threads
          (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
           created_at, updated_at, archived_at, payload_json)
        VALUES ('t1', 'p1', 'Live thread', 'claude', 'local', 'chat',
                '2026-01-01T00:00:00.000Z', '2026-01-03T00:00:00.000Z', NULL,
                json('{
                  "id": "t1", "projectId": "p1", "title": "Live thread",
                  "createdBy": "user", "creationSource": "web",
                  "providerInstanceId": "i1", "modelSelection": {"instanceId": "i1", "model": "sonnet"},
                  "runtimeMode": "approval-required", "interactionMode": "default",
                  "branch": null, "worktreePath": "/work/demo",
                  "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": "t1"}, "forkedFrom": null,
                  "activeProviderThreadId": null, "pullRequests": [],
                  "createdAt": "2026-01-01T00:00:00.000Z",
                  "updatedAt": "2026-01-03T00:00:00.000Z",
                  "archivedAt": null, "settledOverride": null,
                  "settledAt": null, "deletedAt": null, "lastVisitedAt": null
                }'));

        INSERT INTO orchestration_v2_projection_threads
          (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
           created_at, updated_at, archived_at, payload_json)
        VALUES ('t2', 'p1', 'Old thread', 'claude', 'local', 'chat',
                '2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z',
                '2026-01-04T00:00:00.000Z',
                json('{
                  "id": "t2", "projectId": "p1", "title": "Old thread",
                  "createdBy": "user", "creationSource": "web",
                  "providerInstanceId": "i1", "modelSelection": {"instanceId": "i1", "model": "sonnet"},
                  "runtimeMode": "approval-required", "interactionMode": "default",
                  "branch": null, "worktreePath": "/work/demo",
                  "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": "t2"}, "forkedFrom": null,
                  "activeProviderThreadId": null, "pullRequests": [],
                  "createdAt": "2026-01-01T00:00:00.000Z",
                  "updatedAt": "2026-01-02T00:00:00.000Z",
                  "archivedAt": "2026-01-04T00:00:00.000Z",
                  "settledOverride": null, "settledAt": null,
                  "deletedAt": null, "lastVisitedAt": null
                }'));

        INSERT INTO orchestration_v2_projection_threads
          (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
           created_at, updated_at, deleted_at, payload_json)
        VALUES ('t3', 'p1', 'Gone thread', 'claude', 'local', 'chat',
                '2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z',
                '2026-01-05T00:00:00.000Z', json('{"id": "t3", "deletedAt": "x"}'));

        INSERT INTO orchestration_v2_projection_runs
          (run_id, thread_id, ordinal, provider, status, requested_at, completed_at, payload_json)
        VALUES ('r1', 't1', 1, 'claude', 'completed', '2026-01-02T00:00:00.000Z',
                '2026-01-02T00:01:00.000Z',
                json('{
                  "id": "r1", "threadId": "t1", "ordinal": 1, "status": "completed",
                  "providerInstanceId": "i1",
                  "modelSelection": {"instanceId": "i1", "model": "sonnet"},
                  "providerThreadId": null, "userMessageId": "m1",
                  "rootNodeId": null, "activeAttemptId": null,
                  "requestedAt": "2026-01-02T00:00:00.000Z",
                  "startedAt": "2026-01-02T00:00:30.000Z",
                  "completedAt": "2026-01-02T00:01:00.000Z",
                  "checkpointId": null, "contextHandoffId": null
                }'));

        INSERT INTO orchestration_v2_projection_messages
          (message_id, thread_id, run_id, role, streaming, created_at, updated_at, payload_json)
        VALUES ('m1', 't1', 'r1', 'user', 0, '2026-01-02T00:00:00.000Z',
                '2026-01-02T00:00:00.000Z',
                json('{
                  "id": "m1", "threadId": "t1", "runId": "r1", "nodeId": null,
                  "role": "user", "text": "ship it", "attachments": [],
                  "streaming": false, "createdBy": "user", "creationSource": "web",
                  "createdAt": "2026-01-02T00:00:00.000Z",
                  "updatedAt": "2026-01-02T00:00:00.000Z"
                }'));

        INSERT INTO orchestration_v2_projection_turn_items
          (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json)
        VALUES ('i1', 't1', 'r1', 1, 'user_message', 'completed', '2026-01-02T00:00:00.000Z',
                json('{
                  "id": "i1", "type": "user_message", "threadId": "t1",
                  "runId": "r1", "nodeId": null, "providerThreadId": null,
                  "providerTurnId": null, "nativeItemRef": null,
                  "parentItemId": null, "ordinal": 1, "status": "completed",
                  "title": null, "startedAt": "2026-01-02T00:00:00.000Z",
                  "completedAt": "2026-01-02T00:00:00.000Z",
                  "updatedAt": "2026-01-02T00:00:00.000Z",
                  "createdBy": "user", "creationSource": "web",
                  "messageId": "m1", "inputIntent": "turn_start",
                  "text": "ship it", "attachments": []
                }'));
        "#,
    )
    .unwrap();
}

#[test]
fn thread_titles_and_link_metadata_leave_out_deleted_and_unknown_threads() {
    let harness = Harness::new();
    seed(harness.store().connection());

    let titles = harness.ok(
        "orchestration.getThreadTitles",
        json!({"threadIds": ["t1", "t2", "t3", "nope"]}),
    );
    assert_eq!(
        titles,
        json!({"t1": "Live thread", "t2": "Old thread"}),
        "archived stays, deleted and unknown go"
    );

    let metadata = harness.ok(
        "orchestration.getThreadLinkMetadata",
        json!({"threadIds": ["t1", "t3"]}),
    );
    assert_eq!(
        metadata,
        json!({"t1": {"title": "Live thread", "projectId": "p1"}})
    );

    // An empty request reads nothing.
    assert_eq!(
        harness.ok("orchestration.getThreadTitles", json!({"threadIds": []})),
        json!({})
    );
}

#[test]
fn the_thread_family_and_worktree_reads_cover_active_threads_only() {
    let harness = Harness::new();
    seed(harness.store().connection());

    let family = harness.ok("orchestration.getThreadFamily", json!({"threadId": "t1"}));
    let threads = family["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["id"], "t1");
    assert_eq!(threads[0]["status"], "completed");
    assert_eq!(threads[0]["latestRunId"], "r1");
    assert_eq!(threads[0]["itemCount"], 1);
    assert_eq!(threads[0]["visibleItemCount"], 1);
    assert_eq!(threads[0]["pendingRuntimeRequest"], Value::Null);
    assert_eq!(threads[0]["pendingBackgroundTasks"], json!([]));
    assert_eq!(family["snapshotSequence"], 0);

    // An unknown thread has an empty family.
    let none = harness.ok("orchestration.getThreadFamily", json!({"threadId": "zz"}));
    assert_eq!(none["threads"], json!([]));

    let ids = harness.ok(
        "orchestration.getWorktreeThreadIds",
        // The comparison folds case and a trailing separator.
        json!({"worktreePath": "/WORK/demo/"}),
    );
    assert_eq!(ids, json!({"threadIds": ["t1"]}), "the archived one is out");
}

#[test]
fn the_archived_snapshot_carries_the_archived_threads_and_the_projects() {
    let harness = Harness::new();
    seed(harness.store().connection());

    let snapshot = harness.ok("orchestration.getArchivedShellSnapshot", json!({}));
    assert_eq!(snapshot["schemaVersion"], 1);
    assert_eq!(snapshot["snapshotSequence"], 0);
    let threads = snapshot["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["id"], "t2");
    assert_eq!(threads[0]["archivedAt"], "2026-01-04T00:00:00.000Z");
    let projects = snapshot["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(
        projects[0],
        json!({
            "id": "p1", "title": "Demo", "hasCustomTitle": true,
            "workspaceRoot": "/work/demo", "repositoryIdentity": Value::Null,
            "defaultModelSelection": Value::Null, "defaultThreadEnvMode": Value::Null,
            "autoPull": false, "faviconPath": Value::Null, "projectIcon": Value::Null,
            "scripts": [], "trackedFolders": [],
            "pinnedAt": Value::Null, "archivedAt": Value::Null,
            "createdAt": "2026-01-01T00:00:00.000Z",
            "updatedAt": "2026-01-02T00:00:00.000Z",
        })
    );
}

#[test]
fn older_settled_threads_page_below_the_cursor_and_count_at_limit_zero() {
    let harness = Harness::new();
    let store = harness.store();
    seed(store.connection());
    store
        .connection()
        .execute_batch(
            r#"
            INSERT INTO orchestration_v2_projection_threads
              (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
               created_at, updated_at, payload_json)
            VALUES ('s1', 'p1', 'Settled one', 'claude', 'local', 'chat',
                    '2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z',
                    json('{
                      "id": "s1", "projectId": "p1", "title": "Settled one",
                      "createdBy": "user", "creationSource": "web",
                      "providerInstanceId": "i1", "modelSelection": {"instanceId": "i1", "model": "sonnet"},
                      "runtimeMode": "approval-required", "interactionMode": "default",
                      "branch": null, "worktreePath": "/work/demo",
                      "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": "s1"}, "forkedFrom": null,
                      "activeProviderThreadId": null, "pullRequests": [],
                      "createdAt": "2026-01-01T00:00:00.000Z",
                      "updatedAt": "2026-01-02T00:00:00.000Z",
                      "archivedAt": null, "settledOverride": "settled",
                      "settledAt": "2026-01-02T00:00:00.000Z", "deletedAt": null,
                      "lastVisitedAt": null
                    }'));
            "#,
        )
        .unwrap();

    let page = harness.ok(
        "orchestration.getOlderSettledThreads",
        json!({"before": {"settledAt": "2026-02-01T00:00:00.000Z"}, "limit": 10}),
    );
    let threads = page["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["id"], "s1");
    assert_eq!(page["counts"], json!([]));

    // A cursor at the settle time itself is strict without an id.
    let empty = harness.ok(
        "orchestration.getOlderSettledThreads",
        json!({"before": {"settledAt": "2026-01-02T00:00:00.000Z"}, "limit": 10}),
    );
    assert_eq!(empty["threads"], json!([]));

    let counted = harness.ok(
        "orchestration.getOlderSettledThreads",
        json!({"before": {"settledAt": "2026-02-01T00:00:00.000Z"}, "limit": 0}),
    );
    assert_eq!(counted["threads"], json!([]));
    assert_eq!(counted["counts"], json!([{"projectId": "p1", "count": 1}]));

    // Another project's page sees none of it.
    let elsewhere = harness.ok(
        "orchestration.getOlderSettledThreads",
        json!({
            "before": {"settledAt": "2026-02-01T00:00:00.000Z"},
            "projectIds": ["other"], "limit": 10,
        }),
    );
    assert_eq!(elsewhere["threads"], json!([]));
}

#[test]
fn a_turn_item_reads_by_its_own_id_and_answers_null_when_absent() {
    let harness = Harness::new();
    seed(harness.store().connection());

    let found = harness.ok(
        "orchestration.getTurnItem",
        json!({"threadId": "t1", "itemId": "i1"}),
    );
    assert_eq!(found["item"]["id"], "i1");
    assert_eq!(found["item"]["type"], "user_message");

    let missing = harness.ok(
        "orchestration.getTurnItem",
        json!({"threadId": "t1", "itemId": "nope"}),
    );
    assert_eq!(missing, json!({"item": Value::Null}));

    // Another thread's id does not reach the item.
    let other = harness.ok(
        "orchestration.getTurnItem",
        json!({"threadId": "t2", "itemId": "i1"}),
    );
    assert_eq!(other, json!({"item": Value::Null}));
}

#[test]
fn the_thread_projection_carries_the_stored_rows_of_one_thread() {
    let harness = Harness::new();
    seed(harness.store().connection());

    let projection = harness.ok(
        "orchestration.getThreadProjection",
        json!({"threadId": "t1"}),
    );
    assert_eq!(projection["thread"]["id"], "t1");
    assert_eq!(projection["updatedAt"], "2026-01-03T00:00:00.000Z");
    assert_eq!(projection["runs"].as_array().unwrap().len(), 1);
    assert_eq!(projection["runs"][0]["id"], "r1");
    assert_eq!(projection["messages"].as_array().unwrap().len(), 1);
    assert_eq!(projection["turnItems"].as_array().unwrap().len(), 1);
    assert_eq!(projection["turnItems"][0]["id"], "i1");
    for empty in [
        "attempts",
        "nodes",
        "subagents",
        "providerSessions",
        "providerThreads",
        "providerTurns",
        "runtimeRequests",
        "plans",
        "checkpointScopes",
        "checkpoints",
        "contextHandoffs",
        "contextTransfers",
        "visibleTurnItems",
    ] {
        assert_eq!(projection[empty], json!([]), "{empty}");
    }

    // A deleted thread is not found, and names itself in the error.
    let error = harness.err(
        "orchestration.getThreadProjection",
        json!({"threadId": "t3"}),
    );
    assert_eq!(error["_tag"], "OrchestrationV2GetThreadProjectionError");
    assert_eq!(error["threadId"], "t3");
    assert_eq!(
        error["message"],
        "Failed to load orchestration V2 thread t3"
    );
}

#[test]
fn a_workflow_script_reads_from_the_projects_root_and_nowhere_else() {
    let dir = TempDir::new().unwrap();
    let config = TempDir::new().unwrap();
    let root = config.path().join("projects").join("demo");
    std::fs::create_dir_all(&root).unwrap();
    let script = root.join("step.js");
    std::fs::write(&script, "export const run = () => 1;\n").unwrap();
    let outside = config.path().join("escape.js");
    std::fs::write(&outside, "nope\n").unwrap();
    let harness = Harness::with_options(
        dir,
        OrchestrationOptions {
            home: config.path().to_path_buf(),
            config_dir: Some(config.path().to_string_lossy().into_owned()),
        },
    );

    let read = harness.ok(
        "orchestration.getWorkflowScript",
        json!({"threadId": "t1", "scriptPath": script.to_string_lossy()}),
    );
    assert_eq!(read["contents"], "export const run = () => 1;\n");
    assert_eq!(read["truncated"], false);
    assert_eq!(
        read["scriptPath"],
        script.canonicalize().unwrap().to_string_lossy().as_ref()
    );

    let escaped = harness.err(
        "orchestration.getWorkflowScript",
        json!({"threadId": "t1", "scriptPath": outside.to_string_lossy()}),
    );
    assert_eq!(escaped["_tag"], "OrchestrationGetWorkflowScriptError");
    assert_eq!(escaped["reason"], "outside-root");
    // The tag derives its message from the reason, so none is sent.
    assert_eq!(escaped.get("message"), None);

    let relative = harness.err(
        "orchestration.getWorkflowScript",
        json!({"threadId": "t1", "scriptPath": "step.js"}),
    );
    assert_eq!(relative["reason"], "invalid-path");

    let wrong_kind = harness.err(
        "orchestration.getWorkflowScript",
        json!({"threadId": "t1", "scriptPath": root.join("step.ts").to_string_lossy()}),
    );
    assert_eq!(wrong_kind["reason"], "invalid-path");

    let absent = harness.err(
        "orchestration.getWorkflowScript",
        json!({"threadId": "t1", "scriptPath": root.join("other.js").to_string_lossy()}),
    );
    assert_eq!(absent["reason"], "not-found");
}

#[test]
fn a_read_without_the_scope_answers_the_original_authorization_error() {
    let harness = Harness::new();
    let denied = match harness.call_as(
        &[],
        "orchestration.getThreadTitles",
        json!({"threadIds": []}),
    ) {
        Dispatch::Failure(error) => error,
        _ => panic!("an unscoped read must fail"),
    };
    assert_eq!(denied["_tag"], "EnvironmentAuthorizationError");
    assert_eq!(denied["requiredScope"], READ);
    assert_eq!(denied["requiredPermission"], READ);
    // No database was opened for a denied read.
    assert!(!harness.state_dir().join(DATABASE_FILE).exists());
}

#[test]
fn a_malformed_payload_answers_the_method_s_own_error() {
    let harness = Harness::new();

    let titles = harness.err("orchestration.getThreadTitles", json!({}));
    assert_eq!(titles["_tag"], "OrchestrationV2GetShellSnapshotError");
    assert!(
        titles["message"].as_str().unwrap().contains("threadIds"),
        "{titles}"
    );

    let projection = harness.err("orchestration.getThreadProjection", json!({"threadId": 7}));
    assert_eq!(
        projection["_tag"],
        "OrchestrationV2GetThreadProjectionError"
    );
    assert_eq!(projection["threadId"], "");

    let script = harness.err("orchestration.getWorkflowScript", json!({"threadId": "t1"}));
    assert_eq!(script["_tag"], "OrchestrationGetWorkflowScriptError");
    assert_eq!(script["reason"], "invalid-path");

    let page = harness.err(
        "orchestration.getOlderSettledThreads",
        json!({"before": {"settledAt": "2026-02-01T00:00:00.000Z"}, "limit": 51}),
    );
    assert_eq!(page["_tag"], "OrchestrationV2GetShellSnapshotError");

    // A blank id is not an id.
    let blank = harness.err("orchestration.getThreadFamily", json!({"threadId": "   "}));
    assert_eq!(blank["_tag"], "OrchestrationV2GetShellSnapshotError");
}

#[test]
fn the_family_does_not_answer_tags_a_later_wave_owns() {
    let harness = Harness::new();
    for tag in [
        "orchestration.dispatchCommand",
        "orchestration.launchThread",
        "orchestration.searchThread",
        "orchestration.searchThreads",
        "orchestration.getTurnDiff",
        "orchestration.getFullThreadDiff",
        "orchestration.getNativeChildWork",
        "orchestration.subscribeShell",
        "orchestration.subscribeThread",
        "scheduledTasks.subscribe",
    ] {
        assert!(
            harness
                .services
                .dispatch(&harness.ctx(&[READ]), tag, &json!({}))
                .is_none(),
            "{tag}"
        );
    }
}

/// The whole point of the schema fixture: a database the original's own
/// migrations wrote opens here and reads as it stands. Explicit opt-in,
/// because it runs the original TypeScript:
/// `cargo test -p t3-native-server --test services_orchestration
/// reads_a_database_the_original_built -- --ignored`.
#[test]
#[ignore]
fn reads_a_database_the_original_built() {
    let dir = TempDir::new().unwrap();
    let database = dir.path().join(DATABASE_FILE);
    let tool = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("tools")
        .join("orchestration-capture-schema.mjs");
    let built = std::process::Command::new("node")
        .args(["--experimental-strip-types", "--no-warnings"])
        .arg(&tool)
        .arg("-")
        .arg(&database)
        .output()
        .expect("node runs the capture tool");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );

    let store = Store::open(dir.path()).unwrap();
    // The store did not create this one, so its history is the original's.
    assert_eq!(store.migration_head().unwrap(), build_migration_head());
    assert_eq!(
        store.recorded_migrations().unwrap().len(),
        serde_json::from_str::<Value>(CAPTURED).unwrap()["migrations"]
            .as_array()
            .unwrap()
            .len()
    );
    // And the reads run against it.
    seed(store.connection());
    let harness = Harness::with_options(dir, OrchestrationOptions::default());
    let titles = harness.ok(
        "orchestration.getThreadTitles",
        json!({"threadIds": ["t1", "t2"]}),
    );
    assert_eq!(titles, json!({"t1": "Live thread", "t2": "Old thread"}));
    let family = harness.ok("orchestration.getThreadFamily", json!({"threadId": "t1"}));
    assert_eq!(family["threads"][0]["id"], "t1");
}

/// Every owned method's reply, pinned so the original's own schemas can
/// decode it: `tools/verify-orchestration.mjs`.
#[test]
fn pinned_wire_samples_match_the_replies() {
    let harness = Harness::new();
    let store = harness.store();
    seed(store.connection());
    store
        .connection()
        .execute_batch(
            r#"
            INSERT INTO orchestration_v2_projection_threads
              (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
               created_at, updated_at, payload_json)
            VALUES ('s1', 'p1', 'Settled one', 'claude', 'local', 'chat',
                    '2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z',
                    json('{
                      "id": "s1", "projectId": "p1", "title": "Settled one",
                      "createdBy": "user", "creationSource": "web",
                      "providerInstanceId": "i1", "modelSelection": {"instanceId": "i1", "model": "sonnet"},
                      "runtimeMode": "approval-required", "interactionMode": "default",
                      "branch": null, "worktreePath": "/work/demo",
                      "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": "s1"}, "forkedFrom": null,
                      "activeProviderThreadId": null, "pullRequests": [],
                      "createdAt": "2026-01-01T00:00:00.000Z",
                      "updatedAt": "2026-01-02T00:00:00.000Z",
                      "archivedAt": null, "settledOverride": "settled",
                      "settledAt": "2026-01-02T00:00:00.000Z", "deletedAt": null,
                      "lastVisitedAt": null
                    }'));
            "#,
        )
        .unwrap();

    let mut samples = serde_json::Map::new();
    let mut pin = |name: &str, method: &str, kind: &str, reply: Value| {
        samples.insert(
            name.to_owned(),
            json!({"kind": kind, "method": method, "reply": reply}),
        );
    };
    for (name, method, payload) in [
        (
            "threadTitles",
            "orchestration.getThreadTitles",
            json!({"threadIds": ["t1", "t2"]}),
        ),
        (
            "threadLinkMetadata",
            "orchestration.getThreadLinkMetadata",
            json!({"threadIds": ["t1"]}),
        ),
        (
            "threadFamily",
            "orchestration.getThreadFamily",
            json!({"threadId": "t1"}),
        ),
        (
            "worktreeThreadIds",
            "orchestration.getWorktreeThreadIds",
            json!({"worktreePath": "/work/demo"}),
        ),
        (
            "archivedShellSnapshot",
            "orchestration.getArchivedShellSnapshot",
            json!({}),
        ),
        (
            "olderSettledThreads",
            "orchestration.getOlderSettledThreads",
            json!({"before": {"settledAt": "2026-02-01T00:00:00.000Z"}, "limit": 10}),
        ),
        (
            "olderSettledCounts",
            "orchestration.getOlderSettledThreads",
            json!({"before": {"settledAt": "2026-02-01T00:00:00.000Z"}, "limit": 0}),
        ),
        (
            "turnItem",
            "orchestration.getTurnItem",
            json!({"threadId": "t1", "itemId": "i1"}),
        ),
        (
            "turnItemAbsent",
            "orchestration.getTurnItem",
            json!({"threadId": "t1", "itemId": "nope"}),
        ),
        (
            "threadProjection",
            "orchestration.getThreadProjection",
            json!({"threadId": "t1"}),
        ),
    ] {
        pin(name, method, "success", harness.ok(method, payload));
    }
    for (name, method, payload) in [
        (
            "threadProjectionError",
            "orchestration.getThreadProjection",
            json!({"threadId": "t3"}),
        ),
        (
            "shellSnapshotError",
            "orchestration.getThreadTitles",
            json!({"threadIds": [7]}),
        ),
        (
            "workflowScriptError",
            "orchestration.getWorkflowScript",
            json!({"threadId": "t1", "scriptPath": "step.js"}),
        ),
    ] {
        pin(name, method, "error", harness.err(method, payload));
    }

    // A script read answers a real path, which no fixture can pin, so the
    // sample carries a stable one.
    let config = TempDir::new().unwrap();
    let root = config.path().join("projects").join("demo");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("step.js"), "export const run = () => 1;\n").unwrap();
    let scripted = Harness::with_options(
        TempDir::new().unwrap(),
        OrchestrationOptions {
            home: config.path().to_path_buf(),
            config_dir: Some(config.path().to_string_lossy().into_owned()),
        },
    );
    let mut script = scripted.ok(
        "orchestration.getWorkflowScript",
        json!({
            "threadId": "t1",
            "scriptPath": root.join("step.js").to_string_lossy(),
        }),
    );
    script["scriptPath"] = json!("/home/example/.claude/projects/demo/step.js");
    pin(
        "workflowScript",
        "orchestration.getWorkflowScript",
        "success",
        script,
    );

    let pinned = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("orchestration-wire.json");
    let written = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(samples)).unwrap()
    );
    if std::env::var_os("T3_WRITE_FIXTURES").is_some() {
        std::fs::write(&pinned, &written).unwrap();
        return;
    }
    assert_eq!(
        serde_json::from_str::<Value>(&std::fs::read_to_string(&pinned).unwrap()).unwrap(),
        serde_json::from_str::<Value>(&written).unwrap(),
        "run with T3_WRITE_FIXTURES=1 to repin"
    );
}
