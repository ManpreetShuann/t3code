//! `orchestration.dispatchCommand` end to end on the services lane: decode,
//! decide, commit to `statev2.sqlite`, and read back through the original
//! read methods.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{self, DISPATCH_COMMAND};
use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};

const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";

fn context(state_dir: &std::path::Path) -> ServiceContext {
    Lane {
        state_dir: state_dir.to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate", "orchestration:read"])
}

fn create(command_id: &str) -> Value {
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
        "group": "ignored-while-groups-are-off",
    })
}

async fn dispatch(ctx: &ServiceContext, payload: &Value) -> Result<Value, Value> {
    match orch_engine::dispatch(ctx, DISPATCH_COMMAND, payload).await {
        Some(Dispatch::Success(value)) => Ok(value),
        Some(Dispatch::Failure(error)) => Err(error),
        Some(Dispatch::Stream { .. }) => panic!("dispatchCommand does not stream"),
        None => panic!("dispatchCommand went unanswered"),
    }
}

async fn projection(ctx: &ServiceContext) -> Value {
    match services::route(
        ctx,
        "viewer",
        "orchestration.getThreadProjection",
        &json!({"threadId": THREAD}),
    )
    .await
    {
        Some(Dispatch::Success(value)) => value,
        Some(Dispatch::Failure(error)) => panic!("projection read failed: {error}"),
        _ => panic!("projection read went unanswered"),
    }
}

#[tokio::test]
async fn a_created_thread_is_committed_replayed_and_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());

    let first = dispatch(&ctx, &create("cmd-create")).await.unwrap();
    let sequence = first["sequence"].as_u64().unwrap();
    assert!(sequence > 0);

    // A retried command id answers the same sequence and appends nothing.
    assert_eq!(dispatch(&ctx, &create("cmd-create")).await.unwrap(), first);

    // A second create for the same thread is refused, and stays refused.
    let duplicate = dispatch(&ctx, &create("cmd-again")).await.unwrap_err();
    assert_eq!(duplicate["_tag"], "OrchestrationV2DispatchCommandError");
    assert!(
        duplicate["message"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );
    let again = dispatch(&ctx, &create("cmd-again")).await.unwrap_err();
    assert!(
        again["message"]
            .as_str()
            .unwrap()
            .contains("previously rejected")
    );

    let read = projection(&ctx).await;
    let thread = &read["thread"];
    assert_eq!(thread["id"], THREAD);
    assert_eq!(thread["projectId"], PROJECT);
    assert_eq!(thread["title"], "Port the engine");
    assert_eq!(thread["providerInstanceId"], "codex");
    assert_eq!(thread["lineage"]["rootThreadId"], THREAD);
    assert!(thread.get("group").is_none(), "groups are off by default");

    // A follow-up command decides against the committed aggregate.
    let pinned = dispatch(
        &ctx,
        &json!({"type": "thread.pin", "commandId": "cmd-pin", "threadId": THREAD}),
    )
    .await
    .unwrap();
    assert!(pinned["sequence"].as_u64().unwrap() > sequence);
    assert!(!projection(&ctx).await["thread"]["pinnedAt"].is_null());
}

#[tokio::test]
async fn the_committed_thread_survives_a_fresh_connection() {
    let dir = tempfile::tempdir().unwrap();
    dispatch(&context(dir.path()), &create("cmd-create"))
        .await
        .unwrap();
    let store = t3_native_server::services::orchestration::db::Store::open(dir.path()).unwrap();
    let (title, events): (String, i64) = store
        .connection()
        .query_row(
            "SELECT t.title, (SELECT COUNT(*) FROM orchestration_events
                              WHERE stream_id = t.thread_id AND aggregate_kind = 'thread')
             FROM orchestration_v2_projection_threads AS t WHERE t.thread_id = ?1",
            [THREAD],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(title, "Port the engine");
    assert_eq!(events, 1);
}

#[tokio::test]
async fn an_unported_command_is_refused_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let mut imported = create("cmd-first-send");
    imported["importedNativeThread"] = json!({
        "ref": {"driver": "codex", "nativeId": "native-1", "strength": "strong"},
    });
    let refused = dispatch(&ctx, &imported).await.unwrap_err();
    assert_eq!(refused["commandType"], "thread.create");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("not available")
    );
    // Nothing was recorded, so the client can retry once the slice lands.
    dispatch(&ctx, &create("cmd-first-send")).await.unwrap();
}

#[tokio::test]
async fn dispatch_requires_the_operate_scope() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Lane {
        state_dir: dir.path().to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:read"]);
    let error = dispatch(&ctx, &create("cmd")).await.unwrap_err();
    assert_eq!(error["_tag"], "EnvironmentAuthorizationError");
}

#[tokio::test]
async fn a_metadata_update_renames_and_queues_its_effects() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();

    let stale_branch = json!({
        "type": "thread.metadata.update", "commandId": "cmd-stale", "threadId": THREAD,
        "title": "Renamed", "expectedBranch": "main",
    });
    dispatch(&ctx, &stale_branch).await.unwrap_err();

    let rename = json!({
        "type": "thread.metadata.update", "commandId": "cmd-rename", "threadId": THREAD,
        "title": "Renamed", "regenerateTitle": true, "expectedBranch": null,
        "branch": "feature/engine", "worktreePath": "/tmp/engine",
    });
    dispatch(&ctx, &rename).await.unwrap();
    let thread = projection(&ctx).await["thread"].clone();
    assert_eq!(thread["title"], "Renamed");
    assert_eq!(thread["titleRenamed"], true);
    assert_eq!(thread["branch"], "feature/engine");
    assert_eq!(thread["worktreePath"], "/tmp/engine");
    assert_eq!(thread["titleRegeneration"]["requestId"], "cmd-rename");

    let store = t3_native_server::services::orchestration::db::Store::open(dir.path()).unwrap();
    let mut statement = store
        .connection()
        .prepare("SELECT effect_id FROM orchestration_v2_effect_outbox ORDER BY rowid")
        .unwrap();
    let effects: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        effects,
        [
            "effect:cmd-rename:provider-session.apply-thread-title",
            "effect:cmd-rename:thread-title.generate",
        ]
    );

    // Pull request linking needs a seam this server does not have yet.
    let link = json!({
        "type": "thread.metadata.update", "commandId": "cmd-link", "threadId": THREAD,
        "linkedPullRequest": null,
    });
    let refused = dispatch(&ctx, &link).await.unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("not available")
    );
}

#[tokio::test]
async fn unarchive_and_group_commands_follow_the_original_guards() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();

    let unarchive =
        json!({"type": "thread.unarchive", "commandId": "cmd-unarchive", "threadId": THREAD});
    dispatch(&ctx, &unarchive).await.unwrap_err();

    let group = json!({
        "type": "thread.group.set", "commandId": "cmd-group", "threadId": THREAD,
        "group": {"id": "group-1", "name": "Engine"},
    });
    dispatch(&ctx, &group).await.unwrap_err();
    assert!(projection(&ctx).await["thread"].get("group").is_none());
}

#[tokio::test]
async fn an_idle_thread_archives_restores_settles_and_snoozes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();
    let command = |kind: &str, id: &str| json!({"type": kind, "commandId": id, "threadId": THREAD});

    dispatch(&ctx, &command("thread.archive", "cmd-archive"))
        .await
        .unwrap();
    assert!(!projection(&ctx).await["thread"]["archivedAt"].is_null());
    dispatch(&ctx, &command("thread.archive", "cmd-archive-again"))
        .await
        .unwrap_err();
    // An archived thread refuses settlement until it is restored.
    dispatch(&ctx, &command("thread.settle", "cmd-settle-archived"))
        .await
        .unwrap_err();
    dispatch(&ctx, &command("thread.unarchive", "cmd-unarchive"))
        .await
        .unwrap();
    assert!(projection(&ctx).await["thread"]["archivedAt"].is_null());

    dispatch(&ctx, &command("thread.settle", "cmd-settle"))
        .await
        .unwrap();
    assert_eq!(
        projection(&ctx).await["thread"]["settledOverride"],
        "settled"
    );

    let mut past = command("thread.snooze", "cmd-snooze-past");
    past["snoozedUntil"] = json!("2020-01-01T00:00:00Z");
    dispatch(&ctx, &past).await.unwrap_err();
    dispatch(&ctx, &command("thread.unsettle", "cmd-unsettle"))
        .await
        .unwrap_err(); // unsettle needs a reason
    let mut unsettle = command("thread.unsettle", "cmd-unsettle-user");
    unsettle["reason"] = json!("user");
    dispatch(&ctx, &unsettle).await.unwrap();
    let mut snooze = command("thread.snooze", "cmd-snooze");
    snooze["snoozedUntil"] = json!("2099-01-01T00:00:00Z");
    dispatch(&ctx, &snooze).await.unwrap();
    assert_eq!(
        projection(&ctx).await["thread"]["snoozedUntil"],
        "2099-01-01T00:00:00.000Z"
    );

    let store = t3_native_server::services::orchestration::db::Store::open(dir.path()).unwrap();
    let cleanup: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_effect_outbox
             WHERE effect_id = 'effect:cmd-archive:terminal.cleanup'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cleanup, 1);
}

#[tokio::test]
async fn a_visit_records_read_state_and_delete_purges_the_thread() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();

    let visit = json!({
        "type": "thread.visit", "commandId": "cmd-visit", "threadId": THREAD,
        "visitedAt": "2026-06-01T00:00:00Z", "opened": true,
    });
    dispatch(&ctx, &visit).await.unwrap();
    let thread = projection(&ctx).await["thread"].clone();
    assert_eq!(thread["lastVisitedAt"], "2026-06-01T00:00:00.000Z");
    assert_eq!(thread["opens"]["score"], 1);

    // With no runs or messages the thread counts as unused, so this deletes it.
    let delete = json!({
        "type": "thread.delete", "commandId": "cmd-delete", "threadId": THREAD,
        "onlyIfUnused": true,
    });
    dispatch(&ctx, &delete).await.unwrap();

    let store = t3_native_server::services::orchestration::db::Store::open(dir.path()).unwrap();
    let (deleted, purges): (Option<String>, i64) = store
        .connection()
        .query_row(
            "SELECT deleted_at, (SELECT COUNT(*) FROM orchestration_v2_effect_outbox
                                 WHERE effect_id = 'effect:cmd-delete:thread-content.purge')
             FROM orchestration_v2_projection_threads WHERE thread_id = ?1",
            [THREAD],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(deleted.is_some());
    assert_eq!(purges, 1);
    // A deleted thread refuses further mutations.
    let unpin = json!({"type": "thread.unpin", "commandId": "cmd-unpin", "threadId": THREAD});
    dispatch(&ctx, &unpin).await.unwrap_err();
}

#[tokio::test]
async fn mark_unread_rewinds_the_visit_to_the_presented_run() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();
    let mark =
        |id: &str| json!({"type": "thread.mark-unread", "commandId": id, "threadId": THREAD});
    // Nothing has run yet, so there is nothing to be unread.
    dispatch(&ctx, &mark("cmd-too-early")).await.unwrap_err();

    let store = t3_native_server::services::orchestration::db::Store::open(dir.path()).unwrap();
    // A held queued run is not presented, so the completed one decides.
    for (run, ordinal, status, completed, extra) in [
        (
            "run-1",
            1,
            "completed",
            Some("2026-06-01T10:00:00.000Z"),
            json!({}),
        ),
        ("run-2", 2, "queued", None, json!({"queueHeld": true})),
    ] {
        let mut payload = json!({"id": run, "threadId": THREAD, "status": status});
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        store
            .connection()
            .execute(
                "INSERT INTO orchestration_v2_projection_runs
                 (run_id, thread_id, ordinal, provider, status, requested_at, completed_at, payload_json)
                 VALUES (?1, ?2, ?3, 'codex', ?4, '2026-06-01T09:00:00.000Z', ?5, ?6)",
                rusqlite::params![run, THREAD, ordinal, status, completed, payload.to_string()],
            )
            .unwrap();
    }
    drop(store);

    dispatch(&ctx, &mark("cmd-mark")).await.unwrap();
    let thread = projection(&ctx).await["thread"].clone();
    assert_eq!(thread["lastVisitedAt"], "2026-06-01T09:59:59.999Z");
}

#[tokio::test]
async fn pull_requests_link_and_unlink_by_their_key() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();
    let link = json!({
        "type": "thread.pull-request.link", "commandId": "cmd-link", "threadId": THREAD,
        "host": "github.com", "repository": "T3Tools/T3Code", "number": 42,
        "url": "https://github.com/T3Tools/T3Code/pull/42", "source": "manual",
    });
    dispatch(&ctx, &link).await.unwrap();
    let links = projection(&ctx).await["thread"]["pullRequests"].clone();
    assert_eq!(links.as_array().unwrap().len(), 1);
    assert_eq!(links[0]["repository"], "t3tools/t3code");

    // Another spelling of the same key finds the link.
    let unlink = json!({
        "type": "thread.pull-request.unlink", "commandId": "cmd-unlink", "threadId": THREAD,
        "host": " GitHub.com ", "repository": "t3tools/T3CODE", "number": 42,
    });
    dispatch(&ctx, &unlink).await.unwrap();
    assert_eq!(projection(&ctx).await["thread"]["pullRequests"], json!([]));

    let mut bad = link.clone();
    bad["commandId"] = json!("cmd-bad");
    bad["number"] = json!(0);
    dispatch(&ctx, &bad).await.unwrap_err();
}

#[tokio::test]
async fn model_selection_and_provider_switch_follow_the_settings_registry() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();
    let select = |kind: &str, id: &str, instance: &str, model: &str| {
        json!({"type": kind, "commandId": id, "threadId": THREAD,
               "modelSelection": {"instanceId": instance, "model": model}})
    };

    // The built-in default `codex` instance takes a new model with no session to reach.
    dispatch(
        &ctx,
        &select("thread.model-selection.set", "cmd-model", "codex", "gpt-5"),
    )
    .await
    .unwrap();
    let thread = projection(&ctx).await["thread"].clone();
    assert_eq!(
        thread["modelSelection"],
        json!({"instanceId": "codex", "model": "gpt-5"})
    );

    // An instance the settings do not configure has no adapter, and stays refused.
    let unknown = select("thread.model-selection.set", "cmd-unknown", "nowhere", "m");
    let refused = dispatch(&ctx, &unknown).await.unwrap_err();
    assert_eq!(
        refused["detail"],
        "No orchestration provider adapter is registered for nowhere."
    );
    let again = dispatch(&ctx, &unknown).await.unwrap_err();
    assert!(
        again["message"]
            .as_str()
            .unwrap()
            .contains("previously rejected")
    );

    std::fs::write(
        dir.path().join("settings.json"),
        r#"{"providerInstances": {"work": {"driver": "claudeAgent", "displayName": "Work"}}}"#,
    )
    .unwrap();
    // Cursor's default instance is off until enabled.
    let off = dispatch(&ctx, &select("provider.switch", "cmd-off", "cursor", "m"))
        .await
        .unwrap_err();
    assert_eq!(
        off["detail"],
        "The target provider instance is unavailable."
    );
    dispatch(
        &ctx,
        &select("provider.switch", "cmd-switch", "work", "sonnet"),
    )
    .await
    .unwrap();
    let thread = projection(&ctx).await["thread"].clone();
    assert_eq!(thread["providerInstanceId"], "work");
    assert_eq!(thread["modelSelection"]["model"], "sonnet");

    let store = t3_native_server::services::orchestration::db::Store::open(dir.path()).unwrap();
    let kinds: Vec<String> = store
        .connection()
        .prepare(
            "SELECT event_type FROM orchestration_events
             WHERE event_type IN ('thread.model-selection-updated', 'thread.provider-switched')
             ORDER BY sequence",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        kinds,
        ["thread.model-selection-updated", "thread.provider-switched"]
    );
}
