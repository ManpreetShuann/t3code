use serde_json::json;
use t3_native_server::services::{
    orch_engine::{
        event::{DomainEvent, EventBase, EventKind},
        ids::{
            CheckpointScopeId, CommandId, EffectId, EventId, RunAttemptId, RunId, ThreadId,
            Timestamp,
        },
        run_completion::{CheckpointCaptureIntent, CompletedRootRunPlan},
        run_completion_sqlite::{CompletionTarget, write_ordinary_root_completion},
    },
    orchestration::db::{Store, StoreError},
};

const NOW: &str = "2026-12-06T19:00:00Z";

struct Fixture {
    thread: ThreadId,
    run: RunId,
    attempt: RunAttemptId,
    scope: CheckpointScopeId,
    plan: CompletedRootRunPlan,
}

impl Fixture {
    fn new() -> Self {
        let thread = ThreadId::new("thread-1");
        let run = RunId::new("run-1");
        let attempt = RunAttemptId::new("attempt-1");
        let scope = CheckpointScopeId::new("scope-1");
        let make_event = |index, kind, payload| {
            let base = EventBase::server(
                EventId::new(format!("event-{index}")),
                thread.clone(),
                Timestamp::new(NOW),
            );
            let base = if index < 4 {
                base.with_run(run.clone())
            } else {
                base
            };
            DomainEvent::new(base, EventKind::parse(kind).unwrap(), payload)
        };
        let plan = CompletedRootRunPlan {
            events: [
                make_event(
                    1,
                    "run-attempt.updated",
                    json!({"id":attempt,"status":"completed"}),
                ),
                make_event(
                    2,
                    "run.updated",
                    json!({"id":run,"status":"completed","activeAttemptId":attempt}),
                ),
                make_event(
                    3,
                    "node.updated",
                    json!({"id":"node-1","status":"completed","checkpointScopeId":scope}),
                ),
                make_event(
                    4,
                    "provider-thread.updated",
                    json!({"id":"provider-thread-1","status":"idle"}),
                ),
            ],
            checkpoint: CheckpointCaptureIntent {
                id: EffectId::new("effect:checkpoint.capture:run-1"),
                command_id: CommandId::new("command:effect:checkpoint.capture:run-1"),
                thread_id: thread.clone(),
                request: json!({"type":"checkpoint.capture","runId":run,"scopeId":scope}),
            },
        };
        Self {
            thread,
            run,
            attempt,
            scope,
            plan,
        }
    }

    fn target(&self) -> CompletionTarget<'_> {
        CompletionTarget {
            thread: &self.thread,
            run: &self.run,
            attempt: &self.attempt,
            checkpoint_scope: &self.scope,
        }
    }

    fn seed(&self, store: &Store, attempt: &str) {
        let data = json!({"id":self.run,"threadId":self.thread,"status":"running","activeAttemptId":attempt});
        store
            .connection()
            .execute(
                "INSERT INTO orchestration_v2_projection_runs
             (run_id, thread_id, ordinal, provider, status, requested_at, payload_json)
             VALUES (?1, ?2, 1, 'fixture', 'running', ?3, ?4)",
                (
                    self.run.as_str(),
                    self.thread.as_str(),
                    NOW,
                    data.to_string(),
                ),
            )
            .unwrap();
    }
}

fn apply_fixture_run_projection(tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE orchestration_v2_projection_runs
         SET status='completed', payload_json=json_set(payload_json, '$.status','completed')
         WHERE run_id='run-1' AND thread_id='thread-1'",
        [],
    )?;
    Ok(())
}

fn count(store: &Store, table: &str) -> i64 {
    store
        .connection()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn accepts_only_current_run_and_also_persists_the_inert_checkpoint_without_receipt() {
    let fixture = Fixture::new();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    fixture.seed(&store, fixture.attempt.as_str());
    let result =
        write_ordinary_root_completion(&store, fixture.target(), &fixture.plan, |tx, facts| {
            assert_eq!(facts.len(), 4);
            apply_fixture_run_projection(tx)
        })
        .unwrap();
    assert!(result.iter().all(|event| event.command_id.is_none()));
    assert_eq!(result[3].event, fixture.plan.events[3]);
    drop(store);

    let store = Store::open(dir.path()).unwrap();
    assert_eq!(count(&store, "orchestration_events"), 4);
    assert_eq!(count(&store, "orchestration_command_receipts"), 0);
    let effect: (String, String, String) = store
        .connection()
        .query_row(
            "SELECT effect_id, command_id, status FROM orchestration_v2_effect_outbox",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        effect,
        (
            fixture.plan.checkpoint.id.as_str().into(),
            fixture.plan.checkpoint.command_id.as_str().into(),
            "pending".into()
        )
    );
    assert!(
        write_ordinary_root_completion(&store, fixture.target(), &fixture.plan, |_, _| panic!(
            "completed attempt must not project twice"
        ))
        .is_err()
    );
    assert_eq!(count(&store, "orchestration_events"), 4);
    assert_eq!(count(&store, "orchestration_v2_effect_outbox"), 1);
}

#[test]
fn stale_or_unsettled_projection_never_commits_events_or_checkpoint() {
    let fixture = Fixture::new();
    let store = Store::open_memory().unwrap();
    fixture.seed(&store, "replacement-attempt");
    assert!(
        write_ordinary_root_completion(&store, fixture.target(), &fixture.plan, |_, _| panic!(
            "stale attempt must not project"
        ))
        .is_err()
    );
    assert_eq!(count(&store, "orchestration_events"), 0);
    store
        .connection()
        .execute(
            "UPDATE orchestration_v2_projection_runs
        SET payload_json=json_set(payload_json,'$.activeAttemptId','attempt-1')",
            [],
        )
        .unwrap();
    assert!(
        write_ordinary_root_completion(&store, fixture.target(), &fixture.plan, |_, _| Ok(()))
            .is_err()
    );
    assert!(
        write_ordinary_root_completion(&store, fixture.target(), &fixture.plan, |tx, _| {
            apply_fixture_run_projection(tx)?;
            Err(StoreError("fixture projection failed".into()))
        })
        .is_err()
    );
    let status: String = store
        .connection()
        .query_row(
            "SELECT status FROM orchestration_v2_projection_runs",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, "running");
    assert_eq!(count(&store, "orchestration_events"), 0);
    assert_eq!(count(&store, "orchestration_v2_effect_outbox"), 0);
}
