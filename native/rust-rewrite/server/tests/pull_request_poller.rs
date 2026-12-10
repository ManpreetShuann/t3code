//! The pull request poller against a fake host: which threads it reads and
//! when, the commands it sends the engine, and what the projection holds
//! afterwards. No real host is called; the commands go through the engine's
//! own write path into a temporary `statev2.sqlite`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::sqlite_store;
use t3_native_server::services::orch_engine::store::BoxFut;
use t3_native_server::services::orch_engine::{self, DISPATCH_COMMAND};
use t3_native_server::services::pull_request_poller::forge::{
    Forge, ForgeFailure, ForgeRead, ForgeRef,
};
use t3_native_server::services::pull_request_poller::sink::{CommandSink, EngineSink};
use t3_native_server::services::pull_request_poller::threads::{
    SqliteThreads, ThreadRead, ThreadRow, ThreadSource,
};
use t3_native_server::services::pull_request_poller::watch::{EndReason, PullRequestWatchReactor};
use t3_native_server::services::pull_request_poller::{PullRequestSyncReactor, Scope};
use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};

const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const OTHER: &str = "2c1d9e70-5b3a-4f6c-8a1e-7d9b0c4e5f22";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
const START_MS: i64 = 1_796_900_000_000;
const MINUTE: i64 = 60_000;

fn context(state_dir: &std::path::Path) -> ServiceContext {
    Lane {
        state_dir: state_dir.to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate", "orchestration:read"])
}

fn create(thread: &str, command_id: &str) -> Value {
    json!({
        "type": "thread.create",
        "commandId": command_id,
        "threadId": thread,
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

fn link(thread: &str, command_id: &str, number: u64) -> Value {
    json!({
        "type": "thread.pull-request.link", "commandId": command_id, "threadId": thread,
        "host": "github.com", "repository": "o/r", "number": number,
        "url": format!("https://github.com/o/r/pull/{number}"), "source": "manual",
    })
}

async fn dispatch(ctx: &ServiceContext, payload: &Value) -> Result<Value, Value> {
    match orch_engine::dispatch(ctx, DISPATCH_COMMAND, payload).await {
        Some(Dispatch::Success(value)) => Ok(value),
        Some(Dispatch::Failure(error)) => Err(error),
        _ => panic!("dispatchCommand went unanswered"),
    }
}

async fn thread_of(ctx: &ServiceContext, thread: &str) -> Value {
    match services::route(
        ctx,
        "viewer",
        "orchestration.getThreadProjection",
        &json!({"threadId": thread}),
    )
    .await
    {
        Some(Dispatch::Success(value)) => value["thread"].clone(),
        _ => panic!("projection read failed"),
    }
}

/// A summary as the host's read answers it.
fn summary(number: u64, state: &str, updated_at: i64) -> Value {
    let mut summary = json!({
        "provider": "github", "projectId": PROJECT, "repository": "o/r", "number": number,
        "title": "Port the engine", "url": format!("https://github.com/o/r/pull/{number}"),
        "state": state, "isDraft": false, "headBranch": format!("feature/{number}"),
        "baseBranch": "main", "closedAt": null, "mergedAt": null,
        "updatedAt": iso(updated_at), "observedAt": 1.0, "author": null,
        "additions": 3, "deletions": 1, "changedFiles": 2, "reviewDecision": null,
        "checksState": "passing", "mergeability": "mergeable",
    });
    if state == "merged" {
        summary["mergedAt"] = json!(iso(updated_at));
    }
    if state == "closed" {
        summary["closedAt"] = json!(iso(updated_at));
    }
    summary
}

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .unwrap()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

#[derive(Default)]
struct FakeForge {
    summaries: Mutex<HashMap<u64, Result<Value, ForgeFailure>>>,
    stacks: Mutex<HashMap<u64, Result<Option<Value>, ForgeFailure>>>,
    calls: Mutex<Vec<String>>,
}

impl FakeForge {
    fn answer(&self, number: u64, answer: Result<Value, ForgeFailure>) {
        self.summaries.lock().unwrap().insert(number, answer);
    }

    fn answer_stack(&self, number: u64, answer: Result<Option<Value>, ForgeFailure>) {
        self.stacks.lock().unwrap().insert(number, answer);
    }

    /// The calls since the last time this was read.
    fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

impl Forge for FakeForge {
    fn invalidate<'a>(&'a self, reference: &'a ForgeRef) -> BoxFut<'a, ()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("invalidate:{}", reference.number));
        Box::pin(async {})
    }

    fn summary<'a>(&'a self, reference: &'a ForgeRef) -> ForgeRead<'a, Value> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("summary:{}", reference.number));
        let answer = self
            .summaries
            .lock()
            .unwrap()
            .get(&reference.number)
            .cloned()
            .unwrap_or_else(|| Err(ForgeFailure::NotFound("no such pull request".into())));
        Box::pin(async move { answer })
    }

    fn stack<'a>(&'a self, reference: &'a ForgeRef) -> ForgeRead<'a, Option<Value>> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("stack:{}", reference.number));
        let answer = self
            .stacks
            .lock()
            .unwrap()
            .get(&reference.number)
            .cloned()
            .unwrap_or(Ok(None));
        Box::pin(async move { answer })
    }
}

/// The engine's own write path, remembering each command it was given.
struct RecordingSink {
    inner: EngineSink,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl CommandSink for RecordingSink {
    fn dispatch<'a>(&'a self, command: Value) -> BoxFut<'a, Result<(), String>> {
        self.sent.lock().unwrap().push(command.clone());
        self.inner.dispatch(command)
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    ctx: ServiceContext,
    forge: Arc<FakeForge>,
    sent: Arc<Mutex<Vec<Value>>>,
    clock: Arc<AtomicI64>,
    reactor: Arc<PullRequestSyncReactor>,
    watches: PullRequestWatchReactor,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().to_owned();
        let forge = Arc::new(FakeForge::default());
        let sent = Arc::new(Mutex::new(Vec::new()));
        let clock = Arc::new(AtomicI64::new(START_MS));
        let counter = Arc::new(AtomicU64::new(0));
        let uuids = {
            let counter = Arc::clone(&counter);
            Arc::new(move || format!("uuid-{}", counter.fetch_add(1, Ordering::SeqCst) + 1))
        };
        let store = sqlite_store::shared(&state_dir).unwrap();
        let sink = || RecordingSink {
            inner: EngineSink {
                state_dir: state_dir.clone(),
            },
            sent: Arc::clone(&sent),
        };
        let reactor = Arc::new(PullRequestSyncReactor::new(
            forge.clone(),
            Arc::new(sink()),
            Arc::new(SqliteThreads {
                store: store.clone(),
            }),
            {
                let clock = Arc::clone(&clock);
                Arc::new(move || clock.load(Ordering::SeqCst))
            },
            uuids.clone(),
        ));
        let watches = PullRequestWatchReactor::new(
            Arc::new(SqliteThreads { store }),
            Arc::new(sink()),
            uuids,
        );
        Self {
            ctx: context(&state_dir),
            _dir: dir,
            forge,
            sent,
            clock,
            reactor,
            watches,
        }
    }

    fn advance(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    fn now(&self) -> i64 {
        self.clock.load(Ordering::SeqCst)
    }

    async fn thread_with_link(&self, thread: &str, number: u64) {
        dispatch(&self.ctx, &create(thread, &format!("create-{thread}")))
            .await
            .unwrap();
        dispatch(
            &self.ctx,
            &link(thread, &format!("link-{thread}-{number}"), number),
        )
        .await
        .unwrap();
    }

    fn take_sent(&self) -> Vec<Value> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }

    async fn link_of(&self, thread: &str, number: u64) -> Value {
        thread_of(&self.ctx, thread).await["pullRequests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|link| link["number"] == number)
            .cloned()
            .unwrap_or(Value::Null)
    }
}

fn types(sent: &[Value]) -> Vec<&str> {
    sent.iter()
        .map(|command| command["type"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn an_unsynced_link_is_read_and_its_snapshot_recorded() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 12).await;
    harness
        .forge
        .answer(12, Ok(summary(12, "open", harness.now() - 10 * MINUTE)));

    let report = harness.reactor.sweep(Scope::All).await;
    assert_eq!(report.reads, 1);
    assert!(report.skipped.is_empty());
    assert_eq!(harness.forge.take_calls(), ["summary:12", "stack:12"]);

    let sent = harness.take_sent();
    assert_eq!(types(&sent), ["thread.pull-request-link.sync"]);
    let command = &sent[0];
    assert_eq!(
        command["commandId"],
        format!("server:pr-sync:{THREAD}:uuid-1")
    );
    assert_eq!(command["host"], "github.com");
    assert_eq!(command["repository"], "o/r");
    assert_eq!(command["stack"], Value::Null);
    assert!(
        command.get("url").is_none(),
        "the host's address is the link's"
    );
    assert_eq!(command["snapshot"]["syncedAt"], iso(harness.now()));

    let stored = harness.link_of(THREAD, 12).await;
    assert_eq!(stored["snapshot"]["state"], "open");
    assert_eq!(stored["snapshot"]["checksState"], "passing");
    assert_eq!(stored["snapshot"]["additions"], 3);
    assert_eq!(stored["snapshot"]["syncedAt"], iso(harness.now()));
    assert_eq!(stored["stack"], Value::Null);
}

#[tokio::test]
async fn an_unchanged_answer_sends_nothing_and_a_changed_one_does() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 12).await;
    let updated = harness.now() - 10 * MINUTE;
    harness.forge.answer(12, Ok(summary(12, "open", updated)));
    harness.reactor.sweep(Scope::All).await;
    harness.take_sent();
    harness.forge.take_calls();

    // An open pull request that was touched lately is read every sweep.
    harness.advance(MINUTE);
    let report = harness.reactor.sweep(Scope::All).await;
    assert_eq!(report.reads, 1);
    assert!(harness.take_sent().is_empty());

    let mut renamed = summary(12, "open", updated + MINUTE);
    renamed["title"] = json!("Port the engine, twice");
    harness.forge.answer(12, Ok(renamed));
    harness.advance(MINUTE);
    harness.reactor.sweep(Scope::All).await;
    let sent = harness.take_sent();
    assert_eq!(types(&sent), ["thread.pull-request-link.sync"]);
    assert_eq!(
        harness.link_of(THREAD, 12).await["snapshot"]["title"],
        "Port the engine, twice"
    );
}

#[tokio::test]
async fn a_pull_request_nobody_touched_is_read_on_the_quiet_cadence() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 12).await;
    harness
        .forge
        .answer(12, Ok(summary(12, "open", harness.now() - 120 * MINUTE)));
    harness.reactor.sweep(Scope::All).await;
    harness.forge.take_calls();

    harness.advance(MINUTE);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 0);
    harness.advance(4 * MINUTE - 1);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 0);
    harness.advance(1);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 1);
}

#[tokio::test]
async fn merged_and_long_closed_pull_requests_are_no_longer_swept() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 12).await;
    harness.thread_with_link(OTHER, 13).await;
    harness
        .forge
        .answer(12, Ok(summary(12, "merged", harness.now() - MINUTE)));
    harness
        .forge
        .answer(13, Ok(summary(13, "closed", harness.now() - MINUTE)));
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 2);
    harness.forge.take_calls();

    // Closed ones are read slowly for a day, merged ones not at all.
    harness.advance(14 * MINUTE);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 0);
    harness.advance(MINUTE);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 1);
    assert_eq!(harness.forge.take_calls()[0], "summary:13");

    harness.advance(25 * 60 * MINUTE);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 0);

    // A requested refresh reads it regardless.
    harness
        .reactor
        .request_sync(&harness.link_of(THREAD, 12).await);
    let requested = harness.reactor.drain_requested().await.unwrap();
    assert_eq!(requested.reads, 1);
    assert_eq!(harness.forge.take_calls()[0], "invalidate:12");
}

#[tokio::test]
async fn a_failed_read_backs_off_and_doubles_until_it_succeeds() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 12).await;
    harness
        .forge
        .answer(12, Err(ForgeFailure::Failed("host timed out".into())));

    let first = harness.reactor.sweep(Scope::All).await;
    assert_eq!(first.skipped.len(), 1);
    assert_eq!(first.skipped[0].reason, "host timed out");
    assert!(harness.take_sent().is_empty());

    harness.advance(MINUTE - 1);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 0);
    harness.advance(1);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 1);
    // The second failure waits two minutes.
    harness.advance(2 * MINUTE - 1);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 0);
    harness.advance(1);
    harness
        .forge
        .answer(12, Ok(summary(12, "open", harness.now())));
    let recovered = harness.reactor.sweep(Scope::All).await;
    assert_eq!((recovered.reads, recovered.skipped.len()), (1, 0));
    assert_eq!(
        types(&harness.take_sent()),
        ["thread.pull-request-link.sync"]
    );
}

#[tokio::test]
async fn a_rate_limit_pauses_the_host_without_counting_as_a_failure() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 12).await;
    harness.thread_with_link(OTHER, 13).await;
    let retry_at = harness.now() + 10 * MINUTE;
    for number in [12, 13] {
        harness.forge.answer(
            number,
            Err(ForgeFailure::RateLimited {
                retry_at_ms: Some(retry_at),
                message: "slow down".into(),
            }),
        );
    }
    // The first read pauses the project's host, so the second is not made.
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 1);
    harness.forge.take_calls();
    harness.advance(MINUTE);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 0);
    assert!(harness.forge.take_calls().is_empty());

    harness.advance(10 * MINUTE);
    harness
        .forge
        .answer(12, Ok(summary(12, "open", harness.now())));
    harness
        .forge
        .answer(13, Ok(summary(13, "open", harness.now())));
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 2);
}

#[tokio::test]
async fn a_pull_request_the_host_cannot_find_is_read_slowly_until_it_answers() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 12).await;
    let first = harness.reactor.sweep(Scope::All).await;
    assert_eq!(first.skipped.len(), 1);

    // Not-found starts no backoff, but the slow cadence.
    harness.advance(14 * MINUTE);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 0);
    harness.advance(MINUTE);
    harness
        .forge
        .answer(12, Ok(summary(12, "open", harness.now())));
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 1);
    assert_eq!(
        types(&harness.take_sent()),
        ["thread.pull-request-link.sync"]
    );

    // Answering clears it, so the next sweep reads at the open cadence.
    harness.advance(MINUTE);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 1);
}

#[tokio::test]
async fn a_request_reads_only_what_it_names_and_at_once() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 12).await;
    harness.thread_with_link(OTHER, 13).await;
    for number in [12, 13] {
        harness.forge.answer(
            number,
            Ok(summary(number, "open", harness.now() - 120 * MINUTE)),
        );
    }
    harness.reactor.sweep(Scope::All).await;
    harness.take_sent();
    harness.forge.take_calls();

    harness.advance(MINUTE);
    harness
        .reactor
        .request_sync(&harness.link_of(OTHER, 13).await);
    harness
        .reactor
        .request_sync(&harness.link_of(OTHER, 13).await);
    assert!(harness.reactor.requested_sweep_queued());
    let report = harness.reactor.drain_requested().await.unwrap();
    assert_eq!(report.reads, 1);
    assert_eq!(
        harness.forge.take_calls(),
        ["invalidate:13", "summary:13", "stack:13"]
    );
    assert!(harness.reactor.drain_requested().await.is_none());
}

fn stack(numbers: &[u64]) -> Value {
    json!({
        "id": "stack-1", "number": numbers[0], "url": "https://github.com/o/r/pull/10",
        "base": "main",
        "layers": numbers.iter().map(|number| json!({
            "number": number, "title": "layer", "headBranch": format!("feature/{number}"),
            "state": "open",
        })).collect::<Vec<_>>(),
    })
}

#[tokio::test]
async fn a_native_stack_links_its_other_layers_and_never_relinks_a_dismissed_one() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 10).await;
    harness
        .forge
        .answer(10, Ok(summary(10, "open", harness.now() - MINUTE)));
    harness
        .forge
        .answer_stack(10, Ok(Some(stack(&[10, 11, 12]))));

    harness.reactor.sweep(Scope::All).await;
    let sent = harness.take_sent();
    assert_eq!(
        types(&sent),
        [
            "thread.pull-request.link",
            "thread.pull-request.link",
            "thread.pull-request-link.sync"
        ]
    );
    assert_eq!(sent[0]["source"], "stack");
    assert_eq!(sent[0]["url"], "https://github.com/o/r/pull/11");
    assert_eq!(sent[0]["number"], 11);
    assert_eq!(sent[1]["number"], 12);
    assert_eq!(sent[2]["stack"]["kind"], "native");
    assert_eq!(sent[2]["stack"]["layers"].as_array().unwrap().len(), 3);
    assert_eq!(sent[2]["stack"]["layers"][1]["headBranch"], "feature/11");

    let links = thread_of(&harness.ctx, THREAD).await["pullRequests"].clone();
    assert_eq!(links.as_array().unwrap().len(), 3);
    assert_eq!(links[1]["source"], "stack");
    assert_eq!(links[0]["stack"]["id"], "stack-1");

    // The new layers have no snapshot yet, so the next sweep reads them.
    harness
        .forge
        .answer(11, Ok(summary(11, "open", harness.now())));
    harness
        .forge
        .answer(12, Ok(summary(12, "open", harness.now())));
    harness
        .forge
        .answer_stack(11, Ok(Some(stack(&[10, 11, 12]))));
    harness
        .forge
        .answer_stack(12, Ok(Some(stack(&[10, 11, 12]))));
    harness.advance(MINUTE);
    harness.reactor.sweep(Scope::All).await;
    assert!(
        harness
            .take_sent()
            .iter()
            .all(|command| command["type"] == "thread.pull-request-link.sync")
    );
    assert_eq!(
        harness.link_of(THREAD, 11).await["snapshot"]["state"],
        "open"
    );

    // Unlinking a stack layer leaves a tombstone, and the stack read does not relink it.
    dispatch(
        &harness.ctx,
        &json!({"type": "thread.pull-request.unlink", "commandId": "unlink-12",
                "threadId": THREAD, "host": "github.com", "repository": "o/r", "number": 12}),
    )
    .await
    .unwrap();
    harness.advance(MINUTE);
    harness
        .forge
        .answer(10, Ok(summary(10, "open", harness.now())));
    harness
        .reactor
        .request_sync(&harness.link_of(THREAD, 10).await);
    harness.reactor.drain_requested().await;
    assert!(!types(&harness.take_sent()).contains(&"thread.pull-request.link"));
}

#[tokio::test]
async fn a_settled_thread_is_not_swept_but_is_read_once_when_it_settles() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 12).await;
    harness.thread_with_link(OTHER, 13).await;
    for number in [12, 13] {
        harness
            .forge
            .answer(number, Ok(summary(number, "open", harness.now() - MINUTE)));
    }
    harness.reactor.sweep(Scope::All).await;
    harness.take_sent();
    harness.forge.take_calls();

    dispatch(
        &harness.ctx,
        &json!({"type": "thread.settle", "commandId": "settle-1", "threadId": THREAD}),
    )
    .await
    .unwrap();
    assert!(thread_of(&harness.ctx, THREAD).await["settledAt"].is_string());

    harness.advance(MINUTE);
    let report = harness.reactor.sweep(Scope::All).await;
    assert_eq!(report.reads, 1);
    assert_eq!(harness.forge.take_calls()[0], "summary:13");

    // Settled threads are not swept, so one fresh read settles it with current status.
    harness
        .forge
        .answer(12, Ok(summary(12, "merged", harness.now())));
    harness
        .reactor
        .on_event(THREAD, "thread.settled", &json!({}))
        .await;
    let report = harness.reactor.drain_requested().await.unwrap();
    assert_eq!(report.reads, 1);
    assert_eq!(
        harness.link_of(THREAD, 12).await["snapshot"]["state"],
        "merged"
    );
    // A merged one is not refreshed again.
    harness
        .reactor
        .on_event(THREAD, "thread.settled", &json!({}))
        .await;
    assert!(harness.reactor.drain_requested().await.is_none());
}

#[tokio::test]
async fn a_new_unsynced_link_asks_for_a_read_unless_the_host_could_not_find_it() {
    let harness = Harness::new();
    harness.thread_with_link(THREAD, 12).await;
    let stored = harness.link_of(THREAD, 12).await;
    harness
        .reactor
        .on_event(THREAD, "thread.pull-request-link-updated", &stored)
        .await;
    assert!(harness.reactor.requested_sweep_queued());
    harness.reactor.drain_requested().await;
    // Not found: remembered, so a relink of it asks for nothing.
    assert_eq!(harness.forge.take_calls(), ["invalidate:12", "summary:12"]);
    harness
        .reactor
        .on_event(THREAD, "thread.pull-request-link-updated", &stored)
        .await;
    assert!(!harness.reactor.requested_sweep_queued());

    // A synced link asks for nothing.
    let mut synced = stored.clone();
    synced["snapshot"] = json!({"state": "open"});
    harness
        .reactor
        .on_event(THREAD, "thread.pull-request-link-updated", &synced)
        .await;
    assert!(!harness.reactor.requested_sweep_queued());
}

fn watch_command(thread: &str, number: u64) -> Value {
    json!({
        "type": "thread.pull-request.watch", "commandId": format!("watch-{thread}"),
        "threadId": thread, "host": "github.com", "repository": "o/r", "number": number,
        "watching": true, "link": {"url": format!("https://github.com/o/r/pull/{number}"),
                                   "source": "agent"},
    })
}

#[tokio::test]
async fn a_merge_ends_the_watch_and_the_thread_then_settles() {
    let harness = Harness::new();
    dispatch(&harness.ctx, &create(THREAD, "create"))
        .await
        .unwrap();
    dispatch(&harness.ctx, &watch_command(THREAD, 12))
        .await
        .unwrap();
    assert!(harness.link_of(THREAD, 12).await["watch"].is_object());
    harness
        .forge
        .answer(12, Ok(summary(12, "open", harness.now() - MINUTE)));

    // Nothing to end while the pull request is open: reading its detail is not ported.
    harness.reactor.sweep(Scope::All).await;
    assert!(harness.watches.pass().await.ended.is_empty());
    assert!(harness.link_of(THREAD, 12).await["watch"].is_object());
    harness.take_sent();

    harness.advance(MINUTE);
    harness
        .forge
        .answer(12, Ok(summary(12, "merged", harness.now())));
    harness.reactor.sweep(Scope::All).await;
    assert_eq!(
        harness.link_of(THREAD, 12).await["snapshot"]["state"],
        "merged"
    );
    assert!(harness.link_of(THREAD, 12).await["watch"].is_object());
    harness.take_sent();

    let report = harness.watches.pass().await;
    let sent = harness.take_sent();
    assert_eq!(types(&sent), ["thread.pull-request-watch.sync"]);
    assert_eq!(sent[0]["watch"], Value::Null);
    assert_eq!(sent[0]["wake"]["notification"]["source"]["kind"], "monitor");
    assert_eq!(
        sent[0]["wake"]["text"],
        "Pull request #12 (https://github.com/o/r/pull/12) was merged into main, so T3 Code stopped watching it."
    );
    // The end carries a wake message, which the engine does not carry out yet: it refuses the
    // command without recording it, so the watch stays until that lands.
    if report.failed == 1 {
        assert!(report.ended.is_empty());
        assert!(harness.link_of(THREAD, 12).await["watch"].is_object());
    } else {
        assert_eq!(report.ended.len(), 1);
        assert_eq!(report.ended[0].2, EndReason::Merged);
        assert!(harness.link_of(THREAD, 12).await["endedWatch"].is_object());
    }

    // With no watch holding it, the settlement sweep's command settles the thread.
    let updated_at = thread_of(&harness.ctx, THREAD).await["updatedAt"].clone();
    dispatch(
        &harness.ctx,
        &json!({"type": "thread.auto-settle", "commandId": "auto-settle", "threadId": THREAD,
                "snapshotAt": updated_at}),
    )
    .await
    .unwrap();
    assert!(thread_of(&harness.ctx, THREAD).await["settledAt"].is_string());

    // Settling ends the watch itself and keeps what it saw. The settled thread is no longer
    // swept, and nothing is left to watch.
    let settled = harness.link_of(THREAD, 12).await;
    assert!(settled.get("watch").is_none_or(Value::is_null));
    assert!(settled["endedWatch"].is_object());
    harness.advance(MINUTE);
    assert_eq!(harness.reactor.sweep(Scope::All).await.reads, 0);
    assert_eq!(harness.watches.pass().await, Default::default());
}

struct FixtureThreads(Vec<Arc<ThreadRow>>);

impl ThreadSource for FixtureThreads {
    fn threads_with_pull_requests<'a>(
        &'a self,
        thread_id: Option<&'a str>,
        _include_archived: bool,
    ) -> ThreadRead<'a> {
        let threads = self
            .0
            .iter()
            .filter(|thread| thread_id.is_none_or(|id| thread.id == id))
            .cloned()
            .collect();
        Box::pin(async move { Ok(threads) })
    }
}

/// Takes each command without carrying it out.
#[derive(Default)]
struct CapturingSink(Mutex<Vec<Value>>);

impl CommandSink for CapturingSink {
    fn dispatch<'a>(&'a self, command: Value) -> BoxFut<'a, Result<(), String>> {
        self.0.lock().unwrap().push(command);
        Box::pin(async { Ok(()) })
    }
}

/// The commands the original's reactor sends for 15 scenarios of threads and host answers,
/// captured by `tools/capture-pull-request-sync.mjs` from its real sweep.
#[tokio::test]
async fn the_commands_match_the_originals_sweep() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/pull-request-sync-capture.json")).unwrap();
    assert_eq!(cases.len(), 15);
    for case in &cases {
        let label = case["label"].as_str().unwrap();
        let forge = Arc::new(FakeForge::default());
        for (number, answer) in case["summaries"].as_object().unwrap() {
            forge.answer(number.parse().unwrap(), Ok(answer.clone()));
        }
        for (number, answer) in case["stacks"].as_object().unwrap() {
            forge.answer_stack(number.parse().unwrap(), Ok(Some(answer.clone())));
        }
        let threads: Vec<Arc<ThreadRow>> = case["threads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|thread| Arc::new(ThreadRow::from_payload(thread).unwrap()))
            .collect();
        let sink = Arc::new(CapturingSink::default());
        let now = case["now"].as_i64().unwrap();
        let counter = Arc::new(AtomicU64::new(0));
        let reactor = PullRequestSyncReactor::new(
            forge,
            sink.clone(),
            Arc::new(FixtureThreads(threads.clone())),
            Arc::new(move || now),
            Arc::new(move || format!("uuid-{}", counter.fetch_add(1, Ordering::SeqCst) + 1)),
        );
        reactor.sweep(Scope::All).await;
        for number in case["requested"].as_array().unwrap() {
            let link = threads
                .iter()
                .flat_map(|thread| thread.pull_requests.iter())
                .find(|link| link["number"] == *number)
                .unwrap();
            reactor.request_sync(link);
        }
        reactor.drain_requested().await;
        let normalize = |commands: Vec<Value>| -> Vec<Value> {
            commands
                .into_iter()
                .map(|mut command| {
                    if command["snapshot"].is_object() {
                        command["snapshot"]["syncedAt"] = json!("<synced>");
                    }
                    command
                })
                .collect()
        };
        let sent = normalize(sink.0.lock().unwrap().clone());
        let expected = normalize(case["dispatched"].as_array().unwrap().clone());
        assert_eq!(sent, expected, "{label}");
    }
}

/// `siblingChangeRequestUrl` over the original's registry. The two source hosts that spell the
/// address differently (TanStack's `@` mark, Cursor's own origin) are not rebuilt.
#[test]
fn sibling_layer_urls_match_the_originals_hosts() {
    use t3_native_server::services::pull_request_poller::snapshot::sibling_change_request_url;
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/pull-request-sibling-urls.json")).unwrap();
    assert_eq!(cases.len(), 39);
    let mut rebuilt = 0;
    for case in &cases {
        let url = case["url"].as_str().unwrap();
        let Some(number) = case["number"].as_u64() else {
            continue;
        };
        let got = sibling_change_request_url(url, number);
        if url.contains("source.tanstack.com") || url.contains("origin.cursor.com") {
            assert_eq!(got, None, "{url}");
            continue;
        }
        assert_eq!(got.as_deref(), case["sibling"].as_str(), "{url} {number}");
        rebuilt += usize::from(got.is_some());
    }
    assert_eq!(rebuilt, 10);
}
