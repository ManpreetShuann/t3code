//! The two checkpoint diffs of wave 4, through the family's dispatch, over a
//! real Git repository: `orchestration.getTurnDiff` and
//! `orchestration.getFullThreadDiff`, then the three orchestration reads this
//! slice adds beside them: `orchestration.searchThreads`,
//! `orchestration.searchThread` and `orchestration.getNativeChildWork`.
//! `tasks/RUST-SWARM-ORCH-READ2.md` records what each of them narrows.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

use rusqlite::Connection;
use serde_json::{Map, Value, json};
use t3_native_server::services::orchestration::checkpoints::ref_for_scope_ordinal;
use t3_native_server::services::orchestration::db::Store;
use t3_native_server::services::orchestration::{OrchestrationOptions, OrchestrationServices};
use t3_native_server::services::orchestration::{find_text, fold, matcher, snippet};
use t3_native_server::services::{Dispatch, ServiceContext};
use tempfile::TempDir;

const READ: &str = "orchestration:read";

fn isolate_git() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: every test calls this before it starts any thread or
        // process, and `Once` makes the others wait until the variables are
        // set.
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            std::env::set_var("GIT_AUTHOR_NAME", "T3 Test");
            std::env::set_var("GIT_AUTHOR_EMAIL", "t3-test@example.invalid");
            std::env::set_var("GIT_COMMITTER_NAME", "T3 Test");
            std::env::set_var("GIT_COMMITTER_EMAIL", "t3-test@example.invalid");
        }
    });
}

struct Harness {
    dir: TempDir,
    services: OrchestrationServices,
}

impl Harness {
    fn new() -> Self {
        isolate_git();
        let dir = TempDir::new().unwrap();
        let services = OrchestrationServices::new(dir.path(), OrchestrationOptions::default());
        Self { dir, services }
    }

    fn state_dir(&self) -> &Path {
        self.dir.path()
    }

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

/// A Git command that must succeed, in the repository `cwd`.
fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A repository whose ordinal-0 checkpoint is the empty baseline capture takes
/// before the first turn, then one commit per turn. A checkpoint's ref is
/// derived from its own `ordinalWithinScope`, as the original's
/// `checkpointRefForScopeOrdinal` does, so turn `n` sits at ordinal `n` and
/// `refs[n]` is that turn's ref.
fn repository(root: &Path, scope_id: &str, turns: &[(&str, &str)]) -> Vec<String> {
    std::fs::create_dir_all(root).unwrap();
    git(root, &["init", "--initial-branch=main", "--quiet"]);
    git(
        root,
        &[
            "commit",
            "--quiet",
            "--allow-empty",
            "--message",
            "baseline",
        ],
    );
    let baseline = ref_for_scope_ordinal(scope_id, 0);
    git(root, &["update-ref", &baseline, "HEAD"]);
    let mut refs = vec![baseline];
    for (turn, (name, contents)) in turns.iter().enumerate() {
        std::fs::write(root.join(name), contents).unwrap();
        git(root, &["add", "--all"]);
        git(root, &["commit", "--quiet", "--message", name]);
        let reference = ref_for_scope_ordinal(scope_id, turn as i64 + 1);
        git(root, &["update-ref", &reference, "HEAD"]);
        refs.push(reference);
    }
    refs
}

/// The rows a checkpoint diff reads: the thread, one completed run per turn,
/// a scope and one checkpoint per turn.
struct Thread<'a> {
    sql: &'a Connection,
    thread_id: &'a str,
}

impl<'a> Thread<'a> {
    fn new(sql: &'a Connection, thread_id: &'a str) -> Self {
        sql.execute(
            "INSERT INTO orchestration_v2_projection_threads
               (thread_id, project_id, title, default_provider, runtime_mode,
                interaction_mode, created_at, updated_at, payload_json)
             VALUES (?1, 'p1', 'A thread', 'claude', 'local', 'chat',
                     '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', ?2)",
            rusqlite::params![
                thread_id,
                json!({"id": thread_id, "title": "A thread", "projectId": "p1"}).to_string()
            ],
        )
        .unwrap();
        Self { sql, thread_id }
    }

    fn run(&self, run_id: &str, ordinal: i64, status: &str) -> &Self {
        self.sql
            .execute(
                "INSERT INTO orchestration_v2_projection_runs
                   (run_id, thread_id, ordinal, provider, status, requested_at, payload_json)
                 VALUES (?1, ?2, ?3, 'claude', ?4, '2026-01-01T00:00:00.000Z', '{}')",
                rusqlite::params![run_id, self.thread_id, ordinal, status],
            )
            .unwrap();
        self
    }

    fn scope(
        &self,
        scope_id: &str,
        kind: &str,
        cwd: &Path,
        repository_path: Option<&Path>,
    ) -> &Self {
        let mut payload = json!({"cwd": cwd.to_string_lossy()});
        if let Some(tracked) = repository_path {
            payload["repositoryPath"] = json!(tracked.to_string_lossy());
        }
        self.sql
            .execute(
                "INSERT INTO orchestration_v2_projection_checkpoint_scopes
                   (scope_id, thread_id, run_id, node_id, kind, ordinal_within_parent,
                    advances_app_run_count, created_at, payload_json)
                 VALUES (?1, ?2, 'r1', 'n1', ?3, 0, 1, '2026-01-01T00:00:00.000Z', ?4)",
                rusqlite::params![scope_id, self.thread_id, kind, payload.to_string()],
            )
            .unwrap();
        self
    }

    #[allow(clippy::too_many_arguments)]
    fn checkpoint(
        &self,
        scope_id: &str,
        run_id: Option<&str>,
        ordinal_within_scope: i64,
        app_run_ordinal: Option<i64>,
        status: &str,
        reference: &str,
    ) -> &Self {
        self.sql
            .execute(
                "INSERT INTO orchestration_v2_projection_checkpoints
                   (checkpoint_id, thread_id, scope_id, run_id, node_id,
                    ordinal_within_scope, app_run_ordinal, status, captured_at, payload_json)
                 VALUES (?1, ?2, ?3, ?4, 'n1', ?5, ?6, ?7, '2026-01-01T00:00:00.000Z', ?8)",
                rusqlite::params![
                    format!("{scope_id}:{ordinal_within_scope}"),
                    self.thread_id,
                    scope_id,
                    run_id,
                    ordinal_within_scope,
                    app_run_ordinal,
                    status,
                    json!({"ref": reference}).to_string()
                ],
            )
            .unwrap();
        self
    }
}

/// A thread whose folder is a Git repository with three turns captured.
fn three_turn_thread(harness: &Harness) -> PathBuf {
    let root = harness.state_dir().join("work");
    let refs = repository(
        &root,
        "scope-1",
        &[
            ("base.txt", "one\n"),
            ("base.txt", "one\ntwo\n"),
            ("base.txt", "one\ntwo\nthree\n"),
        ],
    );
    let store = harness.store();
    let sql = store.connection();
    let thread = Thread::new(sql, "t1");
    thread.scope("scope-1", "root_run", &root, None);
    for turn in 1..=3i64 {
        let run = format!("r{turn}");
        thread.run(&run, turn, "completed");
        thread.checkpoint(
            "scope-1",
            Some(&run),
            turn,
            Some(turn),
            "ready",
            &refs[turn as usize],
        );
    }
    root
}

#[test]
fn an_unchanged_range_answers_an_empty_patch_without_reading_anything() {
    let harness = Harness::new();
    // No database and no repository: the original answers before it reads.
    let diff = harness.ok(
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 2, "toTurnCount": 2}),
    );
    assert_eq!(
        diff,
        json!({"threadId": "t1", "fromTurnCount": 2, "toTurnCount": 2, "diff": ""})
    );
    let whole = harness.ok(
        "orchestration.getFullThreadDiff",
        json!({"threadId": "t1", "toTurnCount": 0}),
    );
    assert_eq!(
        whole,
        json!({"threadId": "t1", "fromTurnCount": 0, "toTurnCount": 0, "diff": ""})
    );
}

#[test]
fn a_turn_diff_is_the_patch_between_the_two_checkpoint_commits() {
    let harness = Harness::new();
    three_turn_thread(&harness);
    let diff = harness.ok(
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 1, "toTurnCount": 2}),
    );
    assert_eq!(diff["threadId"], "t1");
    assert_eq!(diff["fromTurnCount"], 1);
    assert_eq!(diff["toTurnCount"], 2);
    let patch = diff["diff"].as_str().unwrap();
    assert!(patch.contains("--- a/base.txt"), "{patch}");
    assert!(patch.contains("+++ b/base.txt"), "{patch}");
    assert!(patch.contains("+two"), "{patch}");
    assert!(!patch.contains("+three"), "{patch}");
    // The thread records no tracked repository, so the key is absent.
    assert!(diff.get("repositories").is_none(), "{diff}");
}

#[test]
fn a_full_thread_diff_runs_from_the_root_scope_baseline() {
    let harness = Harness::new();
    three_turn_thread(&harness);
    // Turn 0 has no checkpoint row: the original derives its ref from the root
    // scope's own ordinal 0, which is the baseline capture took before turn 1.
    let baseline = ref_for_scope_ordinal("scope-1", 0);
    assert!(baseline.starts_with("refs/t3/orchestration-v2/checkpoints/"));
    for (to, expected) in [(1, "+one\n"), (3, "+three\n")] {
        let diff = harness.ok(
            "orchestration.getFullThreadDiff",
            json!({"threadId": "t1", "toTurnCount": to}),
        );
        assert_eq!(diff["fromTurnCount"], 0);
        assert_eq!(diff["toTurnCount"], to);
        let patch = diff["diff"].as_str().unwrap();
        assert!(patch.contains("new file mode"), "{patch}");
        assert!(patch.contains(expected), "turn {to}: {patch}");
    }
}

#[test]
fn a_turn_past_the_captured_turns_fails_with_the_methods_own_error() {
    let harness = Harness::new();
    three_turn_thread(&harness);
    let error = harness.err(
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 1, "toTurnCount": 9}),
    );
    assert_eq!(error["_tag"], "OrchestrationGetTurnDiffError");
    assert_eq!(error["message"], "Failed to load turn diff");
    let whole = harness.err(
        "orchestration.getFullThreadDiff",
        json!({"threadId": "t1", "toTurnCount": 9}),
    );
    assert_eq!(whole["_tag"], "OrchestrationGetFullThreadDiffError");
    assert_eq!(whole["message"], "Failed to load full thread diff");
}

#[test]
fn an_unknown_thread_and_a_refused_payload_fail_the_same_way() {
    let harness = Harness::new();
    three_turn_thread(&harness);
    let unknown = harness.err(
        "orchestration.getTurnDiff",
        json!({"threadId": "nope", "fromTurnCount": 0, "toTurnCount": 1}),
    );
    assert_eq!(unknown["_tag"], "OrchestrationGetTurnDiffError");
    // `TurnCountRange` refuses a range that runs backwards.
    let backwards = harness.err(
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 2, "toTurnCount": 1}),
    );
    assert_eq!(backwards["_tag"], "OrchestrationGetTurnDiffError");
    let shapeless = harness.err("orchestration.getFullThreadDiff", json!({"threadId": "t1"}));
    assert_eq!(shapeless["_tag"], "OrchestrationGetFullThreadDiffError");
}

#[test]
fn a_run_that_did_not_complete_has_no_turns_to_diff() {
    let harness = Harness::new();
    let root = harness.state_dir().join("work");
    let refs = repository(&root, "scope-1", &[("a.txt", "one\n"), ("a.txt", "two\n")]);
    let store = harness.store();
    let sql = store.connection();
    let thread = Thread::new(sql, "t1");
    thread.scope("scope-1", "root_run", &root, None);
    thread.run("r1", 1, "completed");
    thread.run("r2", 2, "running");
    thread.checkpoint("scope-1", Some("r1"), 1, Some(1), "ready", &refs[1]);
    thread.checkpoint("scope-1", Some("r2"), 2, Some(2), "ready", &refs[2]);
    // Turn 2 belongs to a run that is still going, so it is not captured yet.
    let error = harness.err(
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 1, "toTurnCount": 2}),
    );
    assert_eq!(error["_tag"], "OrchestrationGetTurnDiffError");
}

#[test]
fn a_missing_checkpoint_answers_an_empty_patch() {
    let harness = Harness::new();
    let root = harness.state_dir().join("work");
    std::fs::create_dir_all(&root).unwrap();
    let store = harness.store();
    let sql = store.connection();
    let thread = Thread::new(sql, "t1");
    thread.scope("scope-1", "root_run", &root, None);
    thread.run("r1", 1, "completed");
    // A thread folder that is not a Git repository records a missing
    // checkpoint; its turn still exists and its patch is empty.
    thread.checkpoint(
        "scope-1",
        Some("r1"),
        1,
        Some(1),
        "missing",
        "refs/t3/x/ordinal/1",
    );
    let diff = harness.ok(
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 0, "toTurnCount": 1}),
    );
    assert_eq!(diff["diff"], "");
    assert!(diff.get("repositories").is_none(), "{diff}");
}

#[test]
fn a_tracked_repository_inside_the_thread_folder_gets_its_own_patch() {
    let harness = Harness::new();
    let root = harness.state_dir().join("work");
    let outer = repository(
        &root,
        "scope-1",
        &[("base.txt", "one\n"), ("base.txt", "one\ntwo\n")],
    );
    let inner_path = root.join("packages").join("inner");
    let inner = repository(
        &inner_path,
        "scope-2",
        &[("inner.txt", "alpha\n"), ("inner.txt", "alpha\nbeta\n")],
    );
    let store = harness.store();
    let sql = store.connection();
    let thread = Thread::new(sql, "t1");
    thread.scope("scope-1", "root_run", &root, None);
    thread.scope("scope-2", "manual", &inner_path, Some(&inner_path));
    thread.run("r1", 1, "completed");
    thread.run("r2", 2, "completed");
    thread.checkpoint("scope-1", Some("r1"), 1, Some(1), "ready", &outer[1]);
    thread.checkpoint("scope-1", Some("r2"), 2, Some(2), "ready", &outer[2]);
    // A repository records only the turns that changed it, each with the
    // baseline before it.
    thread.checkpoint("scope-2", Some("r1"), 1, None, "ready", &inner[1]);
    thread.checkpoint("scope-2", Some("r2"), 2, None, "ready", &inner[2]);
    let diff = harness.ok(
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 1, "toTurnCount": 2}),
    );
    let repositories = diff["repositories"].as_array().unwrap();
    assert_eq!(repositories.len(), 1, "{diff}");
    let tracked = &repositories[0];
    assert_eq!(tracked["name"], "inner");
    assert_eq!(
        tracked["repositoryPath"].as_str().unwrap(),
        inner_path.to_string_lossy()
    );
    assert_eq!(tracked["relativePath"], "packages/inner");
    assert!(
        tracked["diff"].as_str().unwrap().contains("+beta"),
        "{tracked}"
    );
    // The outer patch excludes the nested checkout, which it would otherwise
    // record as a gitlink.
    let patch = diff["diff"].as_str().unwrap();
    assert!(patch.contains("+two"), "{patch}");
    assert!(!patch.contains("packages/inner"), "{patch}");
}

#[test]
fn ignore_whitespace_is_on_unless_the_request_turns_it_off() {
    let harness = Harness::new();
    let root = harness.state_dir().join("work");
    let refs = repository(
        &root,
        "scope-1",
        &[("a.txt", "one\n"), ("a.txt", "one  \n")],
    );
    let store = harness.store();
    let sql = store.connection();
    let thread = Thread::new(sql, "t1");
    thread.scope("scope-1", "root_run", &root, None);
    thread.run("r1", 1, "completed");
    thread.run("r2", 2, "completed");
    thread.checkpoint("scope-1", Some("r1"), 1, Some(1), "ready", &refs[1]);
    thread.checkpoint("scope-1", Some("r2"), 2, Some(2), "ready", &refs[2]);
    let folded = harness.ok(
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 1, "toTurnCount": 2}),
    );
    assert!(
        !folded["diff"].as_str().unwrap().contains("+one"),
        "{folded}"
    );
    let exact = harness.ok(
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 1, "toTurnCount": 2, "ignoreWhitespace": false}),
    );
    assert!(
        exact["diff"].as_str().unwrap().contains("+one  "),
        "{exact}"
    );
}

#[test]
fn a_diff_needs_the_read_scope() {
    let harness = Harness::new();
    let denied = match harness.call_as(
        &[],
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 0, "toTurnCount": 1}),
    ) {
        Dispatch::Failure(error) => error,
        other => panic!(
            "expected a denial, got {}",
            match other {
                Dispatch::Success(value) => value.to_string(),
                _ => "a stream".to_owned(),
            }
        ),
    };
    assert_eq!(denied["_tag"], "EnvironmentAuthorizationError");
    assert_eq!(denied["requiredScope"], "orchestration:read");
}

/// The state directory of a sample, so a pinned reply does not carry the
/// temporary folder this test ran in. Only `repositoryPath` holds one.
const PINNED_STATE_DIR: &str = "/t3/state";

/// Every pinned sample's reply, built by dispatching the same request the
/// fixture names. `tools/verify-orchestration-read2.mjs` then decodes each one
/// with the original's own schema for that method, so a reply this family
/// writes is proven against the contract and not against a second reading of
/// it.
fn wire_samples() -> Value {
    let mut samples = Map::new();
    let mut pin = |name: &str, method: &str, kind: &str, reply: Value| {
        samples.insert(
            name.to_owned(),
            json!({ "method": method, "kind": kind, "reply": reply }),
        );
    };

    let unchanged = Harness::new();
    pin(
        "turn_diff_unchanged_range",
        "orchestration.getTurnDiff",
        "success",
        unchanged.ok(
            "orchestration.getTurnDiff",
            json!({"threadId": "t1", "fromTurnCount": 2, "toTurnCount": 2}),
        ),
    );
    pin(
        "turn_diff_failure",
        "orchestration.getTurnDiff",
        "error",
        unchanged.err(
            "orchestration.getTurnDiff",
            json!({"threadId": "missing", "fromTurnCount": 0, "toTurnCount": 1}),
        ),
    );
    pin(
        "full_thread_diff_failure",
        "orchestration.getFullThreadDiff",
        "error",
        unchanged.err(
            "orchestration.getFullThreadDiff",
            json!({"threadId": "missing", "toTurnCount": 1}),
        ),
    );

    let turns = Harness::new();
    three_turn_thread(&turns);
    pin(
        "turn_diff_between_turns",
        "orchestration.getTurnDiff",
        "success",
        turns.ok(
            "orchestration.getTurnDiff",
            json!({"threadId": "t1", "fromTurnCount": 1, "toTurnCount": 2}),
        ),
    );
    pin(
        "full_thread_diff_from_baseline",
        "orchestration.getFullThreadDiff",
        "success",
        turns.ok(
            "orchestration.getFullThreadDiff",
            json!({"threadId": "t1", "toTurnCount": 1}),
        ),
    );

    let tracked = Harness::new();
    let state_dir = tracked.state_dir().to_path_buf();
    let outer_root = state_dir.join("work");
    let outer = repository(
        &outer_root,
        "scope-1",
        &[("base.txt", "one\n"), ("base.txt", "one\ntwo\n")],
    );
    let inner_path = outer_root.join("packages").join("inner");
    let inner = repository(
        &inner_path,
        "scope-2",
        &[("inner.txt", "alpha\n"), ("inner.txt", "alpha\nbeta\n")],
    );
    {
        let store = tracked.store();
        let sql = store.connection();
        let thread = Thread::new(sql, "t1");
        thread.scope("scope-1", "root_run", &outer_root, None);
        thread.scope("scope-2", "manual", &inner_path, Some(&inner_path));
        thread.run("r1", 1, "completed");
        thread.run("r2", 2, "completed");
        thread.checkpoint("scope-1", Some("r1"), 1, Some(1), "ready", &outer[1]);
        thread.checkpoint("scope-1", Some("r2"), 2, Some(2), "ready", &outer[2]);
        thread.checkpoint("scope-2", Some("r1"), 1, None, "ready", &inner[1]);
        thread.checkpoint("scope-2", Some("r2"), 2, None, "ready", &inner[2]);
    }
    let mut repositories = tracked.ok(
        "orchestration.getTurnDiff",
        json!({"threadId": "t1", "fromTurnCount": 1, "toTurnCount": 2}),
    );
    // The only sample field that names where this test ran.
    for repository in repositories["repositories"].as_array_mut().unwrap() {
        let path = repository["repositoryPath"].as_str().unwrap();
        let pinned = path.replace(&*state_dir.to_string_lossy(), PINNED_STATE_DIR);
        repository["repositoryPath"] = json!(pinned);
    }
    pin(
        "turn_diff_tracked_repository",
        "orchestration.getTurnDiff",
        "success",
        repositories,
    );

    // The three reads this slice adds. A thread with two matching messages,
    // one settled before the cursor, covers every optional key of the two
    // searches' replies.
    let searches = Harness::new();
    {
        let store = searches.store();
        let sql = store.connection();
        project(sql, "p1");
        thread(
            sql,
            "t1",
            json!({ "settledOverride": "settled", "settledAt": "2026-01-15T00:00:00.000Z" }),
        );
        message(
            sql,
            "t1",
            "m1",
            "user",
            "Please fix the sidebar before the release lands.",
        );
        message(sql, "t1", "m2", "assistant", "The sidebar is fixed.");
        turn_item(
            sql,
            "t1",
            "i1",
            0,
            "user_message",
            None,
            json!({ "id": "i1", "type": "user_message", "messageId": "m1", "runId": null,
                    "text": "Please fix the sidebar before the release lands." }),
        );
        turn_item(
            sql,
            "t1",
            "i2",
            1,
            "assistant_message",
            None,
            json!({ "id": "i2", "type": "assistant_message", "messageId": "m2", "runId": null,
                    "text": "The sidebar is fixed.", "streaming": false }),
        );
    }
    pin(
        "search_threads_message_hits",
        "orchestration.searchThreads",
        "success",
        searches.ok("orchestration.searchThreads", json!({ "query": "sidebar" })),
    );
    // The older-settled block carries a thread shell, so this sample is also
    // the check that the shell rows decode through the method's own schema.
    let mut older = searches.ok(
        "orchestration.searchThreads",
        json!({ "query": "sidebar", "olderSettledBefore": "2026-02-01T00:00:00.000Z" }),
    );
    // A shell row names the state directory this test ran in.
    for shell in older["threads"].as_array_mut().unwrap() {
        if let Some(path) = shell.get("worktreePath").and_then(Value::as_str) {
            let pinned = path.replace(&*searches.state_dir().to_string_lossy(), PINNED_STATE_DIR);
            shell["worktreePath"] = json!(pinned);
        }
    }
    pin(
        "search_threads_older_settled",
        "orchestration.searchThreads",
        "success",
        older,
    );
    pin(
        "search_threads_failure",
        "orchestration.searchThreads",
        "error",
        searches.err("orchestration.searchThreads", json!({ "query": "a" })),
    );
    pin(
        "search_thread_find_bar",
        "orchestration.searchThread",
        "success",
        searches.ok(
            "orchestration.searchThread",
            json!({ "threadId": "t1", "query": "sidebar" }),
        ),
    );
    pin(
        "search_thread_failure",
        "orchestration.searchThread",
        "error",
        searches.err(
            "orchestration.searchThread",
            json!({ "threadId": "missing", "query": "sidebar" }),
        ),
    );
    pin(
        "native_child_work_none",
        "orchestration.getNativeChildWork",
        "success",
        searches.ok(
            "orchestration.getNativeChildWork",
            json!({ "threadId": "t1" }),
        ),
    );
    pin(
        "native_child_work_failure",
        "orchestration.getNativeChildWork",
        "error",
        searches.err(
            "orchestration.getNativeChildWork",
            json!({ "threadId": "missing" }),
        ),
    );

    Value::Object(samples)
}

#[test]
fn the_pinned_wire_samples_are_what_the_family_answers() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("orchestration-read2-wire.json");
    let samples = wire_samples();
    let text = format!("{}\n", serde_json::to_string_pretty(&samples).unwrap());
    // The patch bodies come from the Git on this machine. Rewrite the fixture
    // with `T3_WRITE_ORCH_READ2_FIXTURE=1` when a Git upgrade changes one, and
    // run `tools/verify-orchestration-read2.mjs` over the result.
    if std::env::var_os("T3_WRITE_ORCH_READ2_FIXTURE").is_some() {
        std::fs::write(&path, &text).unwrap();
        return;
    }
    let pinned = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert_eq!(
        serde_json::from_str::<Value>(&pinned).unwrap(),
        samples,
        "the pinned samples no longer match what the family answers"
    );
}

/// Every case `tools/orchestration-capture-palette.mjs` pinned from the
/// original's own `messageMatcher`, `buildSearchSnippet`, `foldSearchQuery`,
/// `pickedQuery`, `messageSearchTokens` and `countThreadSearchOccurrences`.
/// This is the check that the port grades and cuts as the original does,
/// rather than as a reading of it would.
#[test]
fn the_palette_model_answers_what_the_original_answers() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("orchestration-read2-palette.json");
    let pinned: Value = serde_json::from_str(
        &std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display())),
    )
    .unwrap();

    for case in pinned["grades"].as_array().expect("grades") {
        let query = case["query"].as_str().unwrap();
        let text = case["text"].as_str().unwrap();
        let query_units = fold::units(query);
        assert_eq!(
            fold::string(&fold::fold_search_query(&query_units)),
            case["foldedQuery"].as_str().unwrap(),
            "foldSearchQuery({query:?})"
        );
        assert_eq!(
            fold::string(&fold::picked_query(&query_units)),
            case["pickedQuery"].as_str().unwrap(),
            "pickedQuery({query:?})"
        );
        let tokens = matcher::message_search_tokens(&query_units);
        let spelled = |words: &[Vec<u16>]| -> Vec<String> {
            words.iter().map(|word| fold::string(word)).collect()
        };
        let expected = &case["tokens"];
        assert_eq!(
            json!({
                "long": spelled(&tokens.long),
                "short": spelled(&tokens.short),
                "words": spelled(&tokens.words),
                "exact": tokens.exact,
            }),
            *expected,
            "messageSearchTokens({query:?})"
        );
        // The fixture is JSON, so a quality of exactly 1 arrives as an
        // integer: compare the numbers, not their JSON spelling.
        let graded = matcher::Matcher::new(&query_units).grade(&fold::units(text));
        let pinned = &case["match"];
        match (&graded, pinned.is_null()) {
            (None, true) => {}
            (Some(graded), false) => {
                assert_eq!(
                    graded.quality,
                    pinned["quality"].as_f64().unwrap(),
                    "messageMatcher({query:?})({text:?}) quality"
                );
                assert_eq!(
                    u64::try_from(graded.offset).unwrap(),
                    pinned["offset"].as_u64().unwrap(),
                    "messageMatcher({query:?})({text:?}) offset"
                );
            }
            _ => panic!(
                "messageMatcher({query:?})({text:?}): the port answered {}, the original answered {pinned}",
                graded.is_some()
            ),
        }
    }

    for case in pinned["snippets"].as_array().expect("snippets") {
        let text = case["text"].as_str().unwrap();
        let at = usize::try_from(case["at"].as_u64().unwrap()).unwrap();
        assert_eq!(
            snippet::build(&fold::units(text), at),
            case["snippet"].as_str().unwrap(),
            "buildSearchSnippet(.., {at})"
        );
    }

    for case in pinned["counts"].as_array().expect("counts") {
        let text = case["text"].as_str().unwrap();
        let query = case["query"].as_str().unwrap();
        assert_eq!(
            u64::try_from(find_text::count_occurrences(
                &fold::units(text),
                &fold::units(query)
            ))
            .unwrap(),
            case["count"].as_u64().unwrap(),
            "countThreadSearchOccurrences({text:?}, {query:?})"
        );
    }
}

// ---------------------------------------------------------------------------
// The three reads this slice adds, through the family's dispatch.
// ---------------------------------------------------------------------------

/// A live project, which every search joins through.
fn project(sql: &Connection, project_id: &str) {
    sql.execute(
        "INSERT INTO projection_projects
           (project_id, title, workspace_root, scripts_json, created_at, updated_at)
         VALUES (?1, 'A project', '/work', '{}',
                 '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
        [project_id],
    )
    .unwrap();
}

/// A thread row with the payload the search filters read.
fn thread(sql: &Connection, thread_id: &str, payload: Value) {
    // The fields a real thread payload carries, so a shell row built from
    // this decodes through `OrchestrationV2ThreadShell`.
    let mut whole = json!({
        "id": thread_id,
        "title": "A thread",
        "projectId": "p1",
        "createdAt": "2026-01-01T00:00:00.000Z",
        "updatedAt": "2026-01-01T00:00:00.000Z",
        "createdBy": "user",
        "creationSource": "web",
        "defaultProvider": "claude",
        "runtimeMode": "approval-required",
        "interactionMode": "default",
        "providerInstanceId": "claude",
        "modelSelection": { "instanceId": "claude", "model": "sonnet", "options": [] },
        "lineage": {
            "parentThreadId": null,
            "relationshipToParent": null,
            "rootThreadId": thread_id,
        },
    });
    let Value::Object(extra) = payload else {
        panic!("a thread payload is an object")
    };
    for (key, value) in extra {
        // A caller's lineage keeps the fields it does not name.
        if key == "lineage" {
            for (field, value) in value.as_object().expect("a lineage object") {
                whole["lineage"][field] = value.clone();
            }
            continue;
        }
        whole[key] = value;
    }
    let archived = whole
        .get("archivedAt")
        .and_then(Value::as_str)
        .map(str::to_owned);
    sql.execute(
        "INSERT INTO orchestration_v2_projection_threads
           (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
            created_at, updated_at, archived_at, payload_json)
         VALUES (?1, 'p1', 'A thread', 'claude', 'local', 'chat',
                 '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', ?2, ?3)",
        rusqlite::params![thread_id, archived, whole.to_string()],
    )
    .unwrap();
}

/// A settled message the search index covers.
fn message(sql: &Connection, thread_id: &str, message_id: &str, role: &str, text: &str) {
    sql.execute(
        "INSERT INTO orchestration_v2_projection_messages
           (message_id, thread_id, run_id, role, streaming, created_at, updated_at, payload_json)
         VALUES (?1, ?2, NULL, ?3, 0, ?4, ?4, ?5)",
        rusqlite::params![
            message_id,
            thread_id,
            role,
            "2026-02-01T00:00:00.000Z",
            json!({ "id": message_id, "text": text, "role": role }).to_string(),
        ],
    )
    .unwrap();
}

/// One turn item of a thread's timeline.
fn turn_item(
    sql: &Connection,
    thread_id: &str,
    item_id: &str,
    ordinal: i64,
    item_type: &str,
    run_id: Option<&str>,
    payload: Value,
) {
    sql.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
           (turn_item_id, thread_id, run_id, node_id, ordinal, type, status, updated_at,
            payload_json)
         VALUES (?1, ?2, ?3, 'n1', ?4, ?5, 'completed', '2026-02-01T00:00:00.000Z', ?6)",
        rusqlite::params![
            item_id,
            thread_id,
            run_id,
            ordinal,
            item_type,
            payload.to_string()
        ],
    )
    .unwrap();
}

#[test]
fn the_three_new_reads_are_owned_and_need_the_read_scope() {
    let harness = Harness::new();
    for (tag, payload) in [
        ("orchestration.searchThreads", json!({ "query": "rust" })),
        (
            "orchestration.searchThread",
            json!({ "threadId": "t1", "query": "rust" }),
        ),
        (
            "orchestration.getNativeChildWork",
            json!({ "threadId": "t1" }),
        ),
    ] {
        assert!(
            t3_native_server::services::orchestration::owns(tag),
            "{tag} is not owned"
        );
        match harness.call_as(&["orchestration:write"], tag, payload) {
            Dispatch::Failure(error) => {
                assert_eq!(
                    error["_tag"], "EnvironmentAuthorizationError",
                    "{tag}: {error}"
                );
                assert_eq!(error["requiredScope"], READ, "{tag}: {error}");
            }
            other => panic!(
                "{tag} answered without the read scope: {}",
                match other {
                    Dispatch::Success(value) => value.to_string(),
                    _ => "a stream".to_owned(),
                }
            ),
        }
    }
}

#[test]
fn a_message_search_answers_the_best_hit_per_thread_with_its_snippet() {
    let harness = Harness::new();
    let store = harness.store();
    let sql = store.connection();
    project(sql, "p1");
    thread(sql, "t1", json!({}));
    thread(sql, "t2", json!({}));
    message(
        sql,
        "t1",
        "m1",
        "user",
        "Please fix the sidebar before the release lands.",
    );
    message(
        sql,
        "t1",
        "m2",
        "assistant",
        "The sidebar is fixed, and the sidebar tests pass.",
    );
    message(sql, "t2", "m3", "assistant", "Nothing about that here.");
    drop(store);

    let answer = harness.ok("orchestration.searchThreads", json!({ "query": "sidebar" }));
    let matches = answer["matches"].as_array().expect("matches");
    assert_eq!(matches.len(), 1, "{answer}");
    let found = &matches[0];
    assert_eq!(found["threadId"], "t1");
    assert_eq!(found["projectId"], "p1");
    // One message per thread: the user's, which outranks the assistant's at
    // the same quality.
    assert_eq!(found["source"], "user");
    assert_eq!(found["messageId"], "m1");
    assert_eq!(found["quality"], 1.0);
    // Both of the thread's messages match at that quality.
    assert_eq!(found["hits"], 2);
    assert_eq!(
        found["snippet"],
        "Please fix the sidebar before the release lands."
    );
    assert_eq!(found["messageCreatedAt"], "2026-02-01T00:00:00.000Z");
    // No older-settled block was asked for, so none comes back.
    assert_eq!(answer.as_object().expect("an object").len(), 1, "{answer}");
}

#[test]
fn a_search_leaves_out_threads_the_shell_hides() {
    let harness = Harness::new();
    let store = harness.store();
    let sql = store.connection();
    project(sql, "p1");
    thread(sql, "kept", json!({}));
    thread(
        sql,
        "archived",
        json!({ "archivedAt": "2026-03-01T00:00:00.000Z" }),
    );
    thread(
        sql,
        "subagent",
        json!({ "lineage": { "relationshipToParent": "subagent" } }),
    );
    thread(sql, "side", json!({ "lineage": { "sideChat": true } }));
    for thread_id in ["kept", "archived", "subagent", "side"] {
        message(
            sql,
            thread_id,
            &format!("m-{thread_id}"),
            "user",
            "the sidebar again",
        );
    }
    drop(store);

    let answer = harness.ok("orchestration.searchThreads", json!({ "query": "sidebar" }));
    let found: Vec<&str> = answer["matches"]
        .as_array()
        .expect("matches")
        .iter()
        .map(|found| found["threadId"].as_str().unwrap())
        .collect();
    assert_eq!(found, vec!["kept"], "{answer}");
}

#[test]
fn an_older_settled_request_carries_the_matching_threads_rows() {
    let harness = Harness::new();
    let store = harness.store();
    let sql = store.connection();
    project(sql, "p1");
    thread(
        sql,
        "settled",
        json!({
            "settledOverride": "settled",
            "settledAt": "2026-01-15T00:00:00.000Z",
        }),
    );
    thread(sql, "live", json!({}));
    message(sql, "settled", "m1", "user", "the sidebar, long ago");
    message(sql, "live", "m2", "user", "the sidebar, still open");
    drop(store);

    let answer = harness.ok(
        "orchestration.searchThreads",
        json!({ "query": "sidebar", "olderSettledBefore": "2026-02-01T00:00:00.000Z" }),
    );
    // Both threads match in their messages.
    assert_eq!(answer["matches"].as_array().expect("matches").len(), 2);
    // Only the settled one is older than the cursor, so only its row comes.
    let rows: Vec<&str> = answer["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .map(|thread| thread["id"].as_str().unwrap())
        .collect();
    assert_eq!(rows, vec!["settled"], "{answer}");
    assert!(answer["snapshotSequence"].is_number(), "{answer}");
}

#[test]
fn titles_only_skips_the_message_search_altogether() {
    let harness = Harness::new();
    let store = harness.store();
    let sql = store.connection();
    project(sql, "p1");
    thread(sql, "t1", json!({}));
    message(sql, "t1", "m1", "user", "the sidebar again");
    drop(store);

    let answer = harness.ok(
        "orchestration.searchThreads",
        json!({ "query": "sidebar", "titlesOnly": true }),
    );
    assert_eq!(answer, json!({ "matches": [] }));
}

#[test]
fn the_find_bar_counts_every_occurrence_and_selects_the_first() {
    let harness = Harness::new();
    let store = harness.store();
    let sql = store.connection();
    project(sql, "p1");
    thread(sql, "t1", json!({}));
    turn_item(
        sql,
        "t1",
        "i1",
        0,
        "user_message",
        None,
        json!({ "id": "i1", "type": "user_message", "messageId": "m1", "runId": null,
                "text": "The sidebar is broken. Fix the sidebar." }),
    );
    turn_item(
        sql,
        "t1",
        "i2",
        1,
        "assistant_message",
        None,
        json!({ "id": "i2", "type": "assistant_message", "messageId": "m2", "runId": null,
                "text": "Done: the **sidebar** now opens.", "streaming": false }),
    );
    drop(store);

    let answer = harness.ok(
        "orchestration.searchThread",
        json!({ "threadId": "t1", "query": "sidebar" }),
    );
    assert_eq!(answer["totalMatches"], 3, "{answer}");
    assert_eq!(answer["activeIndex"], 0);
    assert_eq!(answer["match"]["entryId"], "m1");
    assert_eq!(answer["match"]["occurrence"], 0);
    assert_eq!(
        answer["navigation"],
        json!([
            { "entryId": "m1", "runId": null, "count": 2, "startIndex": 0 },
            { "entryId": "m2", "runId": null, "count": 1, "startIndex": 2 },
        ])
    );

    // An offset walks on, and wraps at the end.
    let third = harness.ok(
        "orchestration.searchThread",
        json!({ "threadId": "t1", "query": "sidebar", "offset": 2 }),
    );
    assert_eq!(third["activeIndex"], 2);
    assert_eq!(third["match"]["entryId"], "m2");
    let wrapped = harness.ok(
        "orchestration.searchThread",
        json!({ "threadId": "t1", "query": "sidebar", "offset": 3 }),
    );
    assert_eq!(wrapped["activeIndex"], 0);

    // A start entry resumes where the caller left off.
    let resumed = harness.ok(
        "orchestration.searchThread",
        json!({ "threadId": "t1", "query": "sidebar",
                "start": { "entryId": "m1", "occurrence": 1 } }),
    );
    assert_eq!(resumed["activeIndex"], 1);
    assert_eq!(resumed["match"]["occurrence"], 1);
}

#[test]
fn find_skips_a_rolled_back_turn_and_a_folded_answer() {
    let harness = Harness::new();
    let store = harness.store();
    let sql = store.connection();
    project(sql, "p1");
    thread(sql, "t1", json!({}));
    Thread::new(sql, "t2");
    sql.execute(
        "INSERT INTO orchestration_v2_projection_runs
           (run_id, thread_id, ordinal, provider, status, requested_at, payload_json)
         VALUES ('r1', 't1', 0, 'claude', 'rolled_back', '2026-01-01T00:00:00.000Z', ?1)",
        [json!({ "id": "r1", "status": "rolled_back" }).to_string()],
    )
    .unwrap();
    turn_item(
        sql,
        "t1",
        "i1",
        0,
        "user_message",
        Some("r1"),
        json!({ "id": "i1", "type": "user_message", "messageId": "m1", "runId": "r1",
                "text": "the sidebar, in a rolled-back turn" }),
    );
    // A question card's answer is shown inside the card, so neither the card
    // nor the user message that carries the answer is its own match.
    turn_item(
        sql,
        "t1",
        "i2",
        1,
        "user_input_request",
        None,
        json!({ "id": "i2", "type": "user_input_request", "runId": null,
                "questionAnswer": { "requestId": "q1" } }),
    );
    turn_item(
        sql,
        "t1",
        "i3",
        2,
        "user_message",
        None,
        json!({ "id": "i3", "type": "user_message", "messageId": "async-answer:q1",
                "runId": null, "text": "the sidebar, inside the card" }),
    );
    turn_item(
        sql,
        "t1",
        "i4",
        3,
        "assistant_message",
        None,
        json!({ "id": "i4", "type": "assistant_message", "messageId": "m4", "runId": null,
                "text": "the sidebar, shown", "streaming": false }),
    );
    drop(store);

    let answer = harness.ok(
        "orchestration.searchThread",
        json!({ "threadId": "t1", "query": "sidebar" }),
    );
    assert_eq!(answer["totalMatches"], 1, "{answer}");
    assert_eq!(answer["match"]["entryId"], "m4");
}

#[test]
fn find_in_an_unknown_thread_fails_with_the_methods_own_error() {
    let harness = Harness::new();
    let error = harness.err(
        "orchestration.searchThread",
        json!({ "threadId": "missing", "query": "sidebar" }),
    );
    assert_eq!(error["_tag"], "OrchestrationV2SearchThreadError");
    // A refused payload answers the same tag.
    let refused = harness.err(
        "orchestration.searchThread",
        json!({ "threadId": "t1", "query": "   " }),
    );
    assert_eq!(refused["_tag"], "OrchestrationV2SearchThreadError");
    let refused_list = harness.err("orchestration.searchThreads", json!({ "query": "a" }));
    assert_eq!(refused_list["_tag"], "OrchestrationSearchThreadsError");
    assert_eq!(refused_list["message"], "Failed to search threads");
}

#[test]
fn a_thread_that_is_no_native_subagent_has_no_child_work() {
    let harness = Harness::new();
    let store = harness.store();
    let sql = store.connection();
    project(sql, "p1");
    // A plain thread, a provider-made subagent with no node fork, and a
    // user-made subagent each answer an empty list.
    thread(sql, "plain", json!({}));
    thread(
        sql,
        "no-fork",
        json!({
            "creationSource": "provider",
            "lineage": { "relationshipToParent": "subagent", "parentThreadId": "parent" },
        }),
    );
    thread(
        sql,
        "user-made",
        json!({
            "creationSource": "web",
            "lineage": { "relationshipToParent": "subagent", "parentThreadId": "parent" },
            "forkedFrom": { "type": "node", "nodeId": "s1" },
        }),
    );
    drop(store);

    for thread_id in ["plain", "no-fork", "user-made"] {
        assert_eq!(
            harness.ok(
                "orchestration.getNativeChildWork",
                json!({ "threadId": thread_id })
            ),
            json!({ "children": [] }),
            "{thread_id}"
        );
    }
    // An unknown thread answers the method's own error, as `getThreadRecords`
    // failing does in the original.
    let error = harness.err(
        "orchestration.getNativeChildWork",
        json!({ "threadId": "missing" }),
    );
    assert_eq!(error["_tag"], "OrchestrationV2GetNativeChildWorkError");
    assert_eq!(error["threadId"], "missing");
}

#[test]
fn a_subagent_whose_records_do_not_line_up_has_no_child_work() {
    let harness = Harness::new();
    let store = harness.store();
    let sql = store.connection();
    project(sql, "p1");
    thread(sql, "parent", json!({}));
    thread(
        sql,
        "child",
        json!({
            "creationSource": "provider",
            "lineage": { "relationshipToParent": "subagent", "parentThreadId": "parent" },
            "forkedFrom": { "type": "node", "nodeId": "s1" },
        }),
    );
    // A subagent row of another driver proves nothing.
    sql.execute(
        "INSERT INTO orchestration_v2_projection_subagents
           (subagent_id, thread_id, run_id, parent_node_id, provider, origin, status,
            updated_at, payload_json)
         VALUES ('s1', 'parent', 'r1', 'n1', 'antigravity', 'provider_native', 'completed',
                 '2026-01-01T00:00:00.000Z', ?1)",
        [json!({
            "id": "s1",
            "childThreadId": "child",
            "driver": "claude",
            "origin": "provider_native",
            "runId": "r1",
            "providerInstanceId": "i1",
            "nativeTaskRef": { "nativeId": "task-1" },
        })
        .to_string()],
    )
    .unwrap();
    drop(store);

    assert_eq!(
        harness.ok(
            "orchestration.getNativeChildWork",
            json!({ "threadId": "child" })
        ),
        json!({ "children": [] })
    );
}

#[test]
fn an_antigravity_subagent_whose_records_line_up_reports_the_unported_reader() {
    let harness = Harness::new();
    let store = harness.store();
    let sql = store.connection();
    project(sql, "p1");
    thread(sql, "parent", json!({}));
    thread(
        sql,
        "child",
        json!({
            "creationSource": "provider",
            "lineage": { "relationshipToParent": "subagent", "parentThreadId": "parent" },
            "forkedFrom": { "type": "node", "nodeId": "s1" },
        }),
    );
    sql.execute(
        "INSERT INTO orchestration_v2_projection_subagents
           (subagent_id, thread_id, run_id, parent_node_id, provider, origin, status,
            updated_at, payload_json)
         VALUES ('s1', 'parent', 'r1', 'n1', 'antigravity', 'provider_native', 'completed',
                 '2026-01-01T00:00:00.000Z', ?1)",
        [json!({
            "id": "s1",
            "childThreadId": "child",
            "driver": "antigravity",
            "origin": "provider_native",
            "runId": "r1",
            "providerInstanceId": "i1",
            "title": "Check the tests",
            "prompt": "Run the suite",
            "nativeTaskRef": { "nativeId": "task-1" },
        })
        .to_string()],
    )
    .unwrap();
    sql.execute(
        "INSERT INTO orchestration_v2_projection_runs
           (run_id, thread_id, ordinal, provider, status, requested_at, payload_json)
         VALUES ('r1', 'parent', 0, 'antigravity', 'completed',
                 '2026-01-01T00:00:00.000Z', ?1)",
        [json!({ "id": "r1", "providerThreadId": "pt1", "activeAttemptId": null }).to_string()],
    )
    .unwrap();
    sql.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads
           (provider_thread_id, thread_id, provider, status, updated_at, payload_json)
         VALUES ('pt1', 'parent', 'antigravity', 'active',
                 '2026-01-01T00:00:00.000Z', ?1)",
        [json!({
            "id": "pt1",
            "providerInstanceId": "i1",
            "nativeThreadRef": { "nativeId": "session-1" },
        })
        .to_string()],
    )
    .unwrap();
    drop(store);

    // Every check the original makes passes, so the answer is the provider's
    // own trajectory, which this port does not read: a typed error rather
    // than an empty list, which would mean the records proved nothing.
    let error = harness.err(
        "orchestration.getNativeChildWork",
        json!({ "threadId": "child" }),
    );
    assert_eq!(error["_tag"], "OrchestrationV2GetNativeChildWorkError");
    assert_eq!(error["threadId"], "child");
}

#[test]
fn the_scan_path_answers_what_the_trigram_index_answers() {
    // The seeded store has the original's FTS5 trigram index, so the test
    // above reads through `MATCH`. A database from before migration 69, or on
    // an SQLite without trigrams, has none and scans the newest messages
    // instead; both must answer the same.
    let indexed = Harness::new();
    let scanned = Harness::new();
    for (harness, drop_index) in [(&indexed, false), (&scanned, true)] {
        let store = harness.store();
        let sql = store.connection();
        assert!(
            store.has_table("orchestration_v2_message_search").unwrap(),
            "the seeded schema has the trigram index"
        );
        project(sql, "p1");
        thread(sql, "t1", json!({}));
        message(
            sql,
            "t1",
            "m1",
            "user",
            "Please fix the sidebar before the release lands.",
        );
        if drop_index {
            sql.execute("DROP TABLE orchestration_v2_message_search", [])
                .unwrap();
        }
        drop(store);
    }
    let query = json!({ "query": "sidebar" });
    assert_eq!(
        indexed.ok("orchestration.searchThreads", query.clone()),
        scanned.ok("orchestration.searchThreads", query)
    );
    assert_eq!(
        indexed.ok("orchestration.searchThreads", json!({ "query": "sidebar" }))["matches"]
            .as_array()
            .expect("matches")
            .len(),
        1
    );
}
