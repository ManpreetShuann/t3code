//! Behaviour tests for the two standalone issue trackers, Linear and Jira.
//!
//! Nothing here touches the network or a real credential: `curl` is a stub
//! script on PATH that answers from rules the test writes, the credential store
//! is written into a temp state directory, and the one Linear API URL the
//! drivers read is pointed at a test host.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, source_control};
use tempfile::TempDir;

const ALL_SCOPES: [&str; 3] = [
    "orchestration:read",
    "source-control:write",
    "settings:write",
];

const LINEAR_API_URL: &str = "https://linear.test/graphql";
const JIRA_SITE: &str = "acme.atlassian.net";

/// PATH and the Linear API URL are process-wide, so only one test at a time may
/// hold them.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static REAL_PATH: LazyLock<String> =
    LazyLock::new(|| std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()));

/// Answers the first rule whose text appears in the call's argv and body, and
/// records both so a test can assert the query that was sent.
const STUB: &str = r#"#!/bin/sh
dir=$(dirname "$0")
body=$(cat)
printf '%s %s\n' "$*" "$body" >> "$dir/calls.log"
for rule in "$dir"/rules/*; do
  [ -f "$rule" ] || continue
  pattern=$(head -n 1 "$rule")
  case "$* $body" in
    *"$pattern"*)
      sed '1d' "$rule"
      exit 0
      ;;
  esac
done
printf 'HTTP/1.1 599 No Stub\r\n\r\n{"errorMessages":["no stub rule"]}\n'
exit 0
"#;

struct Fixture {
    _temp: TempDir,
    stub: PathBuf,
    rules: AtomicUsize,
    ctx: ServiceContext,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().canonicalize().expect("canonical temp dir");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let stub = root.join("bin");
        std::fs::create_dir_all(stub.join("rules")).expect("stub dir");
        let path = stub.join("curl");
        std::fs::write(&path, STUB).expect("write stub");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("stub is executable");
        }
        // SAFETY: the caller holds GATE, so no other test of this binary reads
        // or writes the environment meanwhile.
        unsafe {
            std::env::set_var(
                "PATH",
                format!("{}:{}", stub.to_string_lossy(), REAL_PATH.as_str()),
            );
            std::env::set_var("T3CODE_LINEAR_API_URL", LINEAR_API_URL);
            std::env::remove_var("GH_TOKEN");
            std::env::remove_var("GITHUB_TOKEN");
        }
        Self {
            ctx: ServiceContext {
                state_dir: root.join("state"),
                workspace_root: workspace,
                granted_scopes: ALL_SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            },
            stub,
            rules: AtomicUsize::new(0),
            _temp: temp,
        }
    }

    fn answers(&self, pattern: &str, text: &str) {
        let at = self.rules.fetch_add(1, Ordering::SeqCst);
        let path = self.stub.join("rules").join(format!("{at:03}.rule"));
        std::fs::write(&path, format!("{pattern}\n{text}")).expect("write rule");
    }

    /// Answers a `curl` call with one HTTP response.
    fn http(&self, pattern: &str, status: u16, body: &str) {
        let reason = match status {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            _ => "Status",
        };
        self.answers(
            pattern,
            &format!("HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\n\r\n{body}"),
        );
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.stub.join("calls.log")).unwrap_or_default()
    }

    /// Writes the credential store the trackers read, with one account and one
    /// project binding.
    fn bind(&self, tracker: &str, fields: Value, scopes: &[&str]) {
        let dir = self.ctx.state_dir.join("source_control");
        std::fs::create_dir_all(&dir).expect("state dir");
        let (scope, rest) = scopes.split_first().expect("one scope at least");
        std::fs::write(
            dir.join("issue-trackers.json"),
            json!({
                "accounts": [{
                    "tracker": tracker,
                    "token": "tracker_token_test",
                    "fields": fields,
                }],
                "bindings": {
                    "p1": {
                        "tracker": tracker,
                        "scope": scope,
                        "additionalScopes": rest,
                    },
                },
            })
            .to_string(),
        )
        .expect("write credential store");
    }

    fn linear(&self) {
        self.bind("linear", json!({}), &["ENG"]);
    }

    fn jira(&self) {
        self.bind(
            "jira",
            json!({ "site": JIRA_SITE, "email": "you@example.com" }),
            &["ENG"],
        );
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        source_control::dispatch(&self.ctx, tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is owned by the forge family"))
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
            Dispatch::Success(value) => panic!("{tag} succeeded: {value}"),
            Dispatch::Stream { .. } => panic!("{tag} streamed"),
        }
    }
}

fn linear_ref(key: &str) -> Value {
    json!({
        "projectId": "p1",
        "tracker": "linear",
        "host": "linear.app",
        "scope": "ENG",
        "key": key,
    })
}

fn jira_ref(key: &str) -> Value {
    json!({
        "projectId": "p1",
        "tracker": "jira",
        "host": "atlassian.net",
        "scope": "ENG",
        "key": key,
    })
}

// ------------------------------------------------------------------- Linear

const LINEAR_VIEWER: &str = r#"{"data":{
  "viewer":{"id":"u1","name":"Ada","displayName":"ada","email":"ada@example.com","avatarUrl":null},
  "organization":{"urlKey":"acme"},
  "teams":{"nodes":[{"id":"t1","key":"ENG","name":"Engineering"}]}
}}"#;

const LINEAR_ISSUE: &str = r##"{"data":{"issue":{
  "id":"i1","identifier":"ENG-12","number":12,"title":"A bug",
  "url":"https://linear.app/acme/issue/ENG-12",
  "createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-02T00:00:00.000Z",
  "completedAt":null,"canceledAt":null,
  "state":{"id":"s2","name":"In Progress","type":"started","position":2},
  "team":{"key":"ENG","states":{"nodes":[
    {"id":"s3","name":"Done","type":"completed","position":3},
    {"id":"s1","name":"Todo","type":"unstarted","position":1},
    {"id":"s2","name":"In Progress","type":"started","position":2}
  ]}},
  "creator":{"id":"u1","name":"Ada","displayName":"ada","email":null,"avatarUrl":null},
  "botActor":null,
  "assignee":{"id":"u2","name":"Bo","displayName":"bo","email":null,"avatarUrl":null},
  "labels":{"nodes":[{"id":"l1","name":"bug","color":"#ff0000"}]},
  "description":"It crashes on save.",
  "comments":{
    "nodes":[{
      "id":"c1","body":"Looking into it.","createdAt":"2026-01-03T00:00:00.000Z",
      "url":"https://linear.app/acme/issue/ENG-12#comment-c1",
      "user":{"id":"u2","name":"Bo","displayName":"bo","email":null,"avatarUrl":null},
      "botActor":null,
      "reactions":[{"id":"r1","emoji":"👍","user":{"id":"u1","displayName":"ada"}}]
    }],
    "pageInfo":{"hasNextPage":true,"endCursor":"cursor-1"}
  },
  "reactions":[{"id":"r2","emoji":"🎉","user":{"id":"u2","displayName":"bo"}}],
  "attachments":{"nodes":[
    {"url":"https://github.com/owner/repo/pull/7","title":"Fix the crash",
     "sourceType":"github","metadata":{"status":"merged"}},
    {"url":"https://linear.app/acme/issue/ENG-9","title":"Related","sourceType":"linear",
     "metadata":{}}
  ]},
  "history":{"nodes":[{
    "id":"h1","createdAt":"2026-01-02T00:00:00.000Z",
    "actor":{"id":"u1","name":"Ada","displayName":"ada","email":null,"avatarUrl":null},
    "botActor":null,
    "fromState":{"id":"s1","name":"Todo","type":"unstarted","position":1},
    "toState":{"id":"s2","name":"In Progress","type":"started","position":2},
    "fromAssignee":null,
    "toAssignee":{"id":"u2","name":"Bo","displayName":"bo","email":null,"avatarUrl":null},
    "addedLabels":[{"id":"l1","name":"bug","color":"#ff0000"}],
    "removedLabels":[],
    "fromTitle":null,"toTitle":null
  }]}
}}}"##;

const LINEAR_TEAM: &str = r###"{"data":{
  "teams":{"nodes":[{
    "id":"t1","key":"ENG","name":"Engineering",
    "states":{"nodes":[
      {"id":"s1","name":"Todo","type":"unstarted","position":1},
      {"id":"s2","name":"In Progress","type":"started","position":2},
      {"id":"s3","name":"Done","type":"completed","position":3}
    ],"pageInfo":{"hasNextPage":false,"endCursor":null}},
    "labels":{"nodes":[
      {"id":"l1","name":"bug","color":"#ff0000","description":"Something broke"}
    ],"pageInfo":{"hasNextPage":false,"endCursor":null}},
    "members":{"nodes":[
      {"id":"u1","name":"Ada","displayName":"ada","email":"ada@example.com","avatarUrl":null},
      {"id":"u2","name":"Bo","displayName":"bo","email":"bo@example.com","avatarUrl":null}
    ],"pageInfo":{"hasNextPage":false,"endCursor":null}},
    "templates":{"nodes":[
      {"id":"tpl1","name":"Chore","description":"Routine work","content":"## Steps",
       "type":"issue","hasFormFields":false,
       "templateData":"{\"title\":\"A chore\",\"labelIds\":[\"l1\"],\"assigneeId\":\"u2\"}"},
      {"id":"tpl2","name":"Bug report","description":"A form","content":null,
       "type":"issue","hasFormFields":true,"templateData":"{}"},
      {"id":"tpl3","name":"Not an issue","description":null,"content":"x",
       "type":"project","hasFormFields":false,"templateData":"{}"}
    ]}
  }]},
  "issueLabels":{"nodes":[
    {"id":"l9","name":"workspace","color":"#00ff00","description":null}
  ],"pageInfo":{"hasNextPage":true,"endCursor":"more"}}
}}"###;

const LINEAR_SEARCH: &str = r##"{"data":{"issues":{
  "nodes":[{
    "id":"i1","identifier":"ENG-12","number":12,"title":"A bug",
    "url":"https://linear.app/acme/issue/ENG-12",
    "createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-02T00:00:00.000Z",
    "completedAt":null,"canceledAt":null,
    "state":{"id":"s2","name":"In Progress","type":"started","position":2},
    "team":{"key":"ENG"},
    "creator":{"id":"u1","name":"Ada","displayName":"ada","email":null,"avatarUrl":null},
    "botActor":null,"assignee":null,
    "labels":{"nodes":[{"id":"l1","name":"bug","color":"#ff0000"}]}
  }],
  "pageInfo":{"hasNextPage":true,"endCursor":"page-2"}
}}}"##;

#[tokio::test]
async fn a_linear_detail_carries_the_team_workflow_and_the_viewer() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Issue(", 200, LINEAR_ISSUE);
    fixture.http("query T3Viewer", 200, LINEAR_VIEWER);
    let detail = fixture.ok("issues.detail", linear_ref("eng-12")).await;
    assert_eq!(detail["key"], "ENG-12");
    assert_eq!(detail["tracker"], "linear");
    assert_eq!(detail["host"], "linear.app");
    assert_eq!(detail["scope"], "ENG");
    assert_eq!(detail["writable"], json!(true));
    assert_eq!(detail["body"], "It crashes on save.");
    assert_eq!(detail["viewer"], "ada");
    assert_eq!(
        detail["state"],
        json!({ "category": "open", "name": "In Progress" })
    );
    // The workflow is offered in board order, whatever order Linear listed it.
    assert_eq!(
        detail["states"],
        json!([
            { "category": "open", "name": "Todo" },
            { "category": "open", "name": "In Progress" },
            { "category": "closed", "name": "Done", "closeReason": "completed" },
        ])
    );
    // The viewer is counted but never named among the actors.
    assert_eq!(
        detail["comments"][0]["reactions"],
        json!([{
            "content": "thumbs-up",
            "count": 1,
            "actors": [],
            "viewerHasReacted": true,
        }])
    );
    assert_eq!(detail["reactions"][0]["actors"], json!(["bo"]));
    assert_eq!(detail["commentsCursor"], "cursor-1");
    assert_eq!(detail["commentCount"], json!(1));
    assert_eq!(detail["events"][0]["kind"], "state-changed");
    assert_eq!(detail["events"][1]["kind"], "labeled");
    assert_eq!(detail["events"][2]["kind"], "assigned");
    // Only a change request is a linked one; another Linear issue is not.
    assert_eq!(
        detail["linkedPullRequests"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(detail["linkedPullRequests"][0]["repository"], "owner/repo");
    assert_eq!(detail["linkedPullRequests"][0]["state"], "merged");
    assert_eq!(detail["capabilities"]["reactions"], json!(true));
    assert_eq!(detail["capabilities"].get("internalComments"), None);
}

#[tokio::test]
async fn a_linear_key_outside_the_bound_team_is_refused() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Issue(", 200, LINEAR_ISSUE);
    // The identifier has to look like one before Linear is asked at all.
    let error = fixture.fail("issues.detail", linear_ref("12")).await;
    assert_eq!(error["_tag"], "IssueOperationError");
    assert_eq!(error["reason"], "not-found");
    assert_eq!(error["operation"], "detail");
    assert!(fixture.calls().is_empty(), "Linear was never asked");
    // A write names the team it belongs to.
    let error = fixture
        .fail(
            "issues.comment",
            json!({
                "projectId": "p1",
                "tracker": "linear",
                "scope": "OPS",
                "key": "OPS-12",
                "body": "hi",
            }),
        )
        .await;
    assert_eq!(error["_tag"], "IssueOperationError");
    assert_eq!(error["reason"], "read-only");
    assert_eq!(error["operation"], "comment");
}

#[tokio::test]
async fn linear_writes_go_through_its_own_mutations() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Issue(", 200, LINEAR_ISSUE);
    fixture.http("query T3Team(", 200, LINEAR_TEAM);
    fixture.http("query T3Viewer", 200, LINEAR_VIEWER);
    fixture.http(
        "mutation T3IssueCreate",
        200,
        r#"{"data":{"issueCreate":{"success":true,"issue":{"identifier":"ENG-20","url":"https://linear.app/acme/issue/ENG-20"}}}}"#,
    );
    fixture.http(
        "mutation T3IssueUpdate",
        200,
        r#"{"data":{"issueUpdate":{"success":true}}}"#,
    );
    fixture.http(
        "mutation T3CommentCreate",
        200,
        r#"{"data":{"commentCreate":{"success":true}}}"#,
    );
    fixture.http(
        "mutation T3ReactionCreate",
        200,
        r#"{"data":{"reactionCreate":{"success":true}}}"#,
    );
    fixture.http(
        "mutation T3ReactionDelete",
        200,
        r#"{"data":{"reactionDelete":{"success":true}}}"#,
    );
    fixture.http(
        "query T3IssueReactions",
        200,
        r#"{"data":{"issue":{"reactions":[{"id":"r3","emoji":"👍","user":{"id":"u1","displayName":"ada"}}]}}}"#,
    );

    let created = fixture
        .ok(
            "issues.create",
            json!({
                "projectId": "p1",
                "tracker": "linear",
                "scope": "ENG",
                "title": "A new bug",
                "body": "It crashes.",
                "labels": ["BUG"],
                "assignees": ["bo@example.com"],
            }),
        )
        .await;
    assert_eq!(created["key"], "ENG-20");
    assert_eq!(created["displayKey"], "ENG-20");
    let calls = fixture.calls();
    assert!(calls.contains(r#""teamId":"t1""#), "the team was named");
    assert!(
        calls.contains(r#""labelIds":["l1"]"#),
        "the label was mapped"
    );
    assert!(
        calls.contains(r#""assigneeId":"u2""#),
        "the assignee was matched by email"
    );

    let mut comment = linear_ref("ENG-12");
    comment["body"] = json!("On it.");
    assert_eq!(fixture.ok("issues.comment", comment).await, Value::Null);

    let mut update = linear_ref("ENG-12");
    update["title"] = json!("A worse bug");
    update["labels"] = json!(["workspace"]);
    assert_eq!(fixture.ok("issues.update", update).await, Value::Null);
    assert!(
        fixture.calls().contains(r#""labelIds":["l9"]"#),
        "a workspace label counts as the team's"
    );

    let mut state = linear_ref("ENG-12");
    state["state"] = json!("Done");
    assert_eq!(fixture.ok("issues.setState", state).await, Value::Null);
    assert!(fixture.calls().contains(r#""stateId":"s3""#));

    // Adding a reaction to the issue needs no read of its reactions.
    let mut react = linear_ref("ENG-12");
    react["content"] = json!("thumbs-up");
    react["reacted"] = json!(true);
    assert_eq!(fixture.ok("issues.react", react).await, Value::Null);
    assert!(fixture.calls().contains("T3ReactionCreate"));

    // Taking it away finds the viewer's own reaction and deletes that one.
    let mut unreact = linear_ref("ENG-12");
    unreact["content"] = json!("thumbs-up");
    unreact["reacted"] = json!(false);
    assert_eq!(fixture.ok("issues.react", unreact).await, Value::Null);
    assert!(
        fixture
            .calls()
            .contains(r#"T3ReactionDelete($id: String!)"#)
    );
    assert!(fixture.calls().contains(r#""id":"r3""#));
}

#[tokio::test]
async fn a_linear_write_outside_the_team_is_told_which_team_owns_it() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.bind("linear", json!({}), &["OPS"]);
    fixture.http("query T3Issue(", 200, LINEAR_ISSUE);
    let mut payload = linear_ref("ENG-12");
    payload["scope"] = json!("OPS");
    payload["body"] = json!("hi");
    let error = fixture.fail("issues.comment", payload).await;
    // A plain failure carries words and no reason: the contract has none for it.
    assert_eq!(error["_tag"], "IssueOperationError");
    assert_eq!(error.get("reason"), None);
    assert_eq!(
        error["detail"],
        "ENG-12 belongs to Linear team ENG, not OPS."
    );
}

#[tokio::test]
async fn linear_templates_and_candidates_come_from_the_team() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Team(", 200, LINEAR_TEAM);
    let templates = fixture
        .ok(
            "issues.templates",
            json!({ "projectId": "p1", "tracker": "linear", "scope": "ENG" }),
        )
        .await;
    assert_eq!(templates["blankIssuesEnabled"], json!(true));
    assert_eq!(templates["templates"].as_array().map(Vec::len), Some(1));
    assert_eq!(templates["templates"][0]["key"], "tpl1");
    assert_eq!(templates["templates"][0]["title"], "A chore");
    assert_eq!(templates["templates"][0]["labels"], json!(["bug"]));
    // A template with form fields is a link into Linear instead.
    assert_eq!(
        templates["externalTemplates"],
        json!([{
            "name": "Bug report",
            "about": "A form",
            "url": "https://linear.app/team/ENG/new?template=tpl2",
        }])
    );

    let candidates = fixture
        .ok(
            "issues.candidates",
            json!({ "projectId": "p1", "tracker": "linear", "scope": "ENG" }),
        )
        .await;
    assert_eq!(
        candidates["labels"],
        json!([
            { "name": "bug", "color": "#ff0000", "description": "Something broke" },
            { "name": "workspace", "color": "#00ff00", "description": null },
        ])
    );
    assert_eq!(candidates["assignees"][1]["id"], "u2");
    assert_eq!(candidates["assignees"][1]["login"], "bo");
    // A page Linear says has more is reported truncated.
    assert_eq!(candidates["truncated"], json!(true));
}

#[tokio::test]
async fn a_linear_refusal_becomes_the_error_its_reason_names() {
    let _gate = GATE.lock().await;
    for (status, body, expected) in [
        (
            401,
            r#"{"errors":[{"message":"nope","extensions":{"code":"AUTHENTICATION_ERROR"}}]}"#,
            // A credential Linear turned down is the host's trouble, not this
            // request's, so the client is told the tracker is unavailable.
            json!({
                "_tag": "IssueUnavailableError",
                "reason": "unauthenticated",
                "tracker": "linear",
            }),
        ),
        (
            429,
            r#"{"errors":[{"message":"slow down"}]}"#,
            json!({
                "_tag": "IssueOperationError",
                "operation": "detail",
                "reason": "rate-limited",
                "detail": "Linear's rate limit was reached.",
            }),
        ),
        (
            200,
            r#"{"errors":[{"message":"  Argument Validation Error  "}]}"#,
            json!({
                "_tag": "IssueOperationError",
                "operation": "detail",
                "detail": "Argument Validation Error",
            }),
        ),
        (
            200,
            r#"{"data":{"issue":null}}"#,
            json!({
                "_tag": "IssueOperationError",
                "operation": "detail",
                "reason": "not-found",
                "detail": "Linear has no issue by that identifier, or this account cannot see it.",
            }),
        ),
    ] {
        let fixture = Fixture::new();
        fixture.linear();
        fixture.http("query T3Issue(", status, body);
        assert_eq!(
            fixture.fail("issues.detail", linear_ref("ENG-12")).await,
            expected,
            "{body}"
        );
    }
}

#[tokio::test]
async fn a_linear_listing_is_merged_into_the_one_the_forge_answers() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Issues(", 200, LINEAR_SEARCH);
    fixture.http("query T3Viewer", 200, LINEAR_VIEWER);
    let listed = fixture
        .ok(
            "issues.list",
            json!({
                "state": "open",
                "projectId": "p1",
                "involvement": "assigned",
                "query": "crash",
                "labels": ["bug"],
            }),
        )
        .await;
    assert_eq!(
        listed["trackers"],
        json!([{
            "tracker": "linear",
            "host": "linear.app",
            "projectCount": 1,
            "capabilities": {
                "create": true, "edit": true, "comment": true, "labels": true,
                "assignees": true, "reactions": true, "templates": true,
                "linkedPullRequests": true, "events": true, "search": true,
            },
            "configured": true,
            "detail": null,
        }])
    );
    assert_eq!(listed["viewers"], json!({ "linear.app": "ada" }));
    assert_eq!(
        listed["scopes"],
        json!([{
            "projectId": "p1",
            "tracker": "linear",
            "host": "linear.app",
            "scope": "ENG",
        }])
    );
    assert_eq!(listed["entries"].as_array().map(Vec::len), Some(1));
    assert_eq!(listed["entries"][0]["key"], "ENG-12");
    assert_eq!(listed["entries"][0]["projectTitle"], "workspace");
    assert_eq!(listed["entries"][0]["commentCount"], json!(0));
    assert_eq!(listed["nextCursors"], json!({ "linear.app eng": "page-2" }));
    assert_eq!(listed["errors"], json!([]));
    // The filter asks Linear for the viewer's own issues, by handle.
    let calls = fixture.calls();
    assert!(calls.contains(r#""assignee":{"displayName":{"eq":"ada"}}"#));
    assert!(calls.contains(r#""team":{"key":{"eq":"ENG"}}"#));
    assert!(calls.contains(r#""containsIgnoreCase":"crash""#));
}

#[tokio::test]
async fn a_listing_whose_tracker_has_no_credential_says_so_once() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    // A binding with no account saved for its tracker.
    let dir = fixture.ctx.state_dir.join("source_control");
    std::fs::create_dir_all(&dir).expect("state dir");
    std::fs::write(
        dir.join("issue-trackers.json"),
        json!({
            "accounts": [],
            "bindings": { "p1": { "tracker": "linear", "scope": "ENG" } },
        })
        .to_string(),
    )
    .expect("write store");
    let listed = fixture
        .ok("issues.list", json!({ "state": "open", "projectId": "p1" }))
        .await;
    assert_eq!(listed["trackers"][0]["configured"], json!(false));
    assert_eq!(
        listed["trackers"][0]["detail"],
        "This tracker has no working credentials."
    );
    assert_eq!(
        listed["errors"],
        json!([{
            "projectId": "p1",
            "projectTitle": "workspace",
            "message": "This tracker has no working credentials.",
        }])
    );
    assert!(fixture.calls().is_empty(), "no request was made");
}

#[tokio::test]
async fn a_forked_binding_reads_every_team_and_names_the_one_that_failed() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.bind("linear", json!({}), &["ENG", "OPS"]);
    // The second team is read with the same account and fails on its own.
    fixture.answers(
        "OPS",
        "HTTP/1.1 500 Status\r\n\r\n{\"errors\":[{\"message\":\"boom\"}]}",
    );
    fixture.http("query T3Issues(", 200, LINEAR_SEARCH);
    let listed = fixture
        .ok("issues.list", json!({ "state": "open", "projectId": "p1" }))
        .await;
    assert_eq!(listed["scopes"].as_array().map(Vec::len), Some(2));
    assert_eq!(listed["entries"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        listed["errors"],
        json!([{
            "projectId": "p1",
            "projectTitle": "workspace (OPS)",
            "message": "boom",
        }])
    );
    // One scope answering keeps the host usable.
    assert_eq!(listed["trackers"][0]["configured"], json!(true));
}

// --------------------------------------------------------------------- Jira

const JIRA_ISSUE: &str = r#"{
  "id":"10001","key":"ENG-1",
  "fields":{
    "summary":"Crash on save",
    "status":{"name":"In Progress","statusCategory":{"key":"indeterminate"}},
    "project":{"key":"ENG","projectTypeKey":"service_desk"},
    "reporter":{"accountId":"a1","displayName":"Ada","emailAddress":"ada@example.com",
      "avatarUrls":{"48x48":"https://acme.atlassian.net/a.png"}},
    "assignee":{"accountId":"a2","displayName":"Bo"},
    "labels":["bug"],
    "created":"2026-01-01T00:00:00.000+0000","updated":"2026-01-02T03:00:00.000+0300",
    "resolutiondate":null,
    "description":{"type":"doc","version":1,"content":[
      {"type":"heading","attrs":{"level":2},"content":[{"type":"text","text":"What happens"}]},
      {"type":"paragraph","content":[
        {"type":"text","text":"It "},
        {"type":"text","text":"crashes","marks":[{"type":"strong"}]},
        {"type":"text","text":" on save."}
      ]}
    ]},
    "issuetype":{"name":"Bug"},
    "priority":{"name":"High"},
    "parent":{"key":"ENG-9","fields":{"summary":"The epic",
      "status":{"name":"To Do","statusCategory":{"key":"new"}}}},
    "subtasks":[{"key":"ENG-2","fields":{"summary":"A subtask",
      "status":{"name":"Done","statusCategory":{"key":"done"}}}}],
    "issuelinks":[{"type":{"name":"Blocks","inward":"is blocked by","outward":"blocks"},
      "outwardIssue":{"key":"ENG-3","fields":{"summary":"Other",
        "status":{"name":"To Do","statusCategory":{"key":"new"}}}}}],
    "attachment":[{"id":"att1","filename":"log.txt",
      "content":"https://acme.atlassian.net/secure/attachment/att1/log.txt",
      "mimeType":"text/plain","size":120}]
  },
  "transitions":[
    {"id":"21","name":"Start","to":{"name":"In Progress",
      "statusCategory":{"key":"indeterminate"}}},
    {"id":"31","name":"Resolve","to":{"name":"Done","statusCategory":{"key":"done"}}},
    {"id":"41","name":"Cancel","to":{"name":"Done","statusCategory":{"key":"done"}}}
  ],
  "changelog":{"histories":[{
    "id":"100","created":"2026-01-02T00:00:00.000+0000",
    "author":{"accountId":"a1","displayName":"Ada"},
    "items":[
      {"field":"status","fromString":"To Do","toString":"In Progress"},
      {"field":"labels","fromString":"","toString":"bug"}
    ]
  }]}
}"#;

const JIRA_COMMENTS: &str = r#"{
  "total":3,
  "comments":[{
    "id":"c1",
    "author":{"accountId":"a2","displayName":"Bo"},
    "created":"2026-01-03T00:00:00.000+0000",
    "jsdPublic":false,
    "body":{"type":"doc","version":1,"content":[
      {"type":"paragraph","content":[{"type":"text","text":"Looking into it."}]}
    ]}
  }]
}"#;

const JIRA_PERMISSIONS: &str = r#"{"permissions":{
  "TRANSITION_ISSUES":{"havePermission":true},
  "ADD_COMMENTS":{"havePermission":true},
  "EDIT_ISSUES":{"havePermission":false},
  "ASSIGN_ISSUES":{"havePermission":true}
}}"#;

const JIRA_MYSELF: &str =
    r#"{"accountId":"a1","displayName":"Ada","emailAddress":"ada@example.com"}"#;

fn jira_detail_rules(fixture: &Fixture) {
    fixture.http("issue/ENG-1/comment", 200, JIRA_COMMENTS);
    fixture.http("issue/ENG-1?fields=summary", 200, JIRA_ISSUE);
    fixture.http("mypermissions", 200, JIRA_PERMISSIONS);
    fixture.http("myself", 200, JIRA_MYSELF);
    fixture.http(
        "dev-status/latest/issue/summary",
        200,
        r#"{"summary":{"pullrequest":{"byInstanceType":{"GitHub":{"count":1}}}}}"#,
    );
    fixture.http(
        "dev-status/latest/issue/detail",
        200,
        r#"{"detail":[{"pullRequests":[
          {"name":"Fix the crash","url":"https://github.com/owner/repo/pull/7","status":"MERGED"}
        ]}]}"#,
    );
}

#[tokio::test]
async fn a_jira_detail_carries_its_panels_and_its_permissions() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.jira();
    jira_detail_rules(&fixture);
    let detail = fixture.ok("issues.detail", jira_ref("eng-1")).await;
    assert_eq!(detail["key"], "ENG-1");
    assert_eq!(detail["url"], "https://acme.atlassian.net/browse/ENG-1");
    assert_eq!(detail["issueType"], "Bug");
    assert_eq!(detail["priority"], "High");
    // Jira's own offset is read, not the zone its site is in.
    assert_eq!(detail["updatedAt"], "2026-01-02T00:00:00.000Z");
    assert_eq!(detail["body"], "## What happens\n\nIt **crashes** on save.");
    assert_eq!(detail["viewer"], "Ada");
    assert_eq!(
        detail["viewerPermissions"],
        json!({
            "setState": true,
            "comment": true,
            "edit": false,
            "labels": false,
            "assignees": true,
        })
    );
    // Where it stands and everywhere its workflow can take it.
    assert_eq!(
        detail["states"],
        json!([
            { "category": "open", "name": "In Progress" },
            { "category": "closed", "name": "Done" },
        ])
    );
    assert_eq!(detail["commentCount"], json!(3));
    assert_eq!(detail["commentsCursor"], "1");
    assert_eq!(detail["comments"][0]["internal"], json!(true));
    assert_eq!(detail["comments"][0]["body"], "Looking into it.");
    assert_eq!(
        detail["comments"][0]["url"],
        "https://acme.atlassian.net/browse/ENG-1?focusedCommentId=c1"
    );
    assert_eq!(detail["commentAudiences"], json!(true));
    assert_eq!(detail["parent"]["key"], "ENG-9");
    assert_eq!(detail["subtasks"][0]["key"], "ENG-2");
    assert_eq!(detail["linkedIssues"][0]["relation"], "blocks");
    assert_eq!(detail["attachments"][0]["filename"], "log.txt");
    assert_eq!(detail["linkedPullRequests"][0]["number"], json!(7));
    assert_eq!(detail["events"][0]["kind"], "state-changed");
    assert_eq!(detail["events"][1]["kind"], "labeled");
    assert_eq!(detail["capabilities"]["reactions"], json!(false));
    assert_eq!(detail["capabilities"]["internalComments"], json!(true));
}

#[tokio::test]
async fn a_jira_comment_page_counts_from_the_newest() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.jira();
    fixture.http("issue/ENG-1/comment", 200, JIRA_COMMENTS);
    let mut payload = jira_ref("ENG-1");
    payload["cursor"] = json!("1");
    let page = fixture.ok("issues.comments", payload).await;
    assert_eq!(page["comments"].as_array().map(Vec::len), Some(1));
    assert_eq!(page["nextCursor"], "2");
    assert!(fixture.calls().contains("startAt=1"));
    assert!(fixture.calls().contains("orderBy=-created"));
}

#[tokio::test]
async fn a_jira_listing_builds_the_jql_the_filters_name() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.jira();
    fixture.http(
        "search/jql",
        200,
        r#"{"issues":[{"id":"10001","key":"ENG-1","fields":{
          "summary":"Crash on save",
          "status":{"name":"Done","statusCategory":{"key":"done"}},
          "created":"2026-01-01T00:00:00.000+0000","updated":"2026-01-02T00:00:00.000+0000",
          "resolutiondate":"2026-01-03T00:00:00.000+0000",
          "labels":[],"issuetype":{"name":"Bug"}
        }}],"nextPageToken":"page-2"}"#,
    );
    let listed = fixture
        .ok(
            "issues.list",
            json!({
                "state": "closed",
                "projectId": "p1",
                "involvement": "assigned-or-authored",
                "issueTypes": ["Bug"],
                "states": ["Done"],
                "labels": ["needs triage"],
                "sort": "created",
            }),
        )
        .await;
    assert_eq!(listed["entries"][0]["key"], "ENG-1");
    assert_eq!(listed["entries"][0]["closedAt"], "2026-01-03T00:00:00.000Z");
    assert_eq!(
        listed["nextCursors"],
        json!({ "atlassian.net eng": "page-2" })
    );
    let calls = fixture.calls();
    assert!(calls.contains(r#"project = \"ENG\""#), "{calls}");
    assert!(calls.contains("statusCategory = Done"));
    assert!(calls.contains("(assignee = currentUser() OR reporter = currentUser())"));
    assert!(calls.contains(r#"labels = \"needs triage\""#));
    assert!(calls.contains(r#"issuetype in (\"Bug\")"#));
    assert!(calls.contains(r#"status in (\"Done\")"#));
    assert!(calls.contains("ORDER BY created DESC"));
}

#[tokio::test]
async fn a_raw_jql_search_is_handed_to_jira_as_written() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.jira();
    fixture.http("search/jql", 200, r#"{"issues":[],"nextPageToken":null}"#);
    fixture
        .ok(
            "issues.list",
            json!({
                "state": "all",
                "projectId": "p1",
                "query": "jql: labels = x ORDER BY summary ASC",
            }),
        )
        .await;
    let calls = fixture.calls();
    assert!(calls.contains("(labels = x)"), "{calls}");
    assert!(calls.contains("ORDER BY summary ASC"));
    assert!(!calls.contains("text ~"));
}

#[tokio::test]
async fn jira_writes_file_edit_and_transition_an_issue() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.jira();
    fixture.http("issue/ENG-1?fields=project", 200, JIRA_ISSUE);
    fixture.http("issue/ENG-1/comment", 201, r#"{"id":"c9"}"#);
    fixture.http("issue/ENG-1/transitions", 204, "");
    fixture.http("issue/ENG-1?fields=summary", 200, JIRA_ISSUE);
    fixture.http("issue/ENG-1", 204, "");
    fixture.http(
        "createmeta/ENG/issuetypes",
        200,
        r#"{"issueTypes":[
          {"id":"1","name":"Task","description":"A task","subtask":false},
          {"id":"2","name":"Sub-task","description":null,"subtask":true}
        ]}"#,
    );
    fixture.http(
        "user/assignable/search",
        200,
        r#"[{"accountId":"a2","displayName":"Bo","emailAddress":"bo@example.com"}]"#,
    );
    fixture.http("issue", 201, r#"{"id":"10002","key":"ENG-7"}"#);

    let created = fixture
        .ok(
            "issues.create",
            json!({
                "projectId": "p1",
                "tracker": "jira",
                "scope": "ENG",
                "title": "A new bug",
                "body": "It **crashes**.",
                "labels": ["bug"],
                "assignees": ["Bo"],
            }),
        )
        .await;
    assert_eq!(created["key"], "ENG-7");
    assert_eq!(created["url"], "https://acme.atlassian.net/browse/ENG-7");
    let calls = fixture.calls();
    assert!(
        calls.contains(r#""issuetype":{"id":"1"}"#),
        "a Task by default"
    );
    assert!(calls.contains(r#""accountId":"a2""#));
    assert!(
        calls.contains(r#""type":"paragraph""#),
        "the body went as rich text"
    );

    // A service desk comment is internal unless it is marked public.
    let mut comment = jira_ref("ENG-1");
    comment["body"] = json!("On it.");
    comment["audience"] = json!("internal");
    assert_eq!(fixture.ok("issues.comment", comment).await, Value::Null);
    assert!(
        fixture
            .calls()
            .contains(r#""key":"sd.public.comment","value":{"internal":true}"#)
    );

    let mut state = jira_ref("ENG-1");
    state["state"] = json!("Resolve");
    assert_eq!(fixture.ok("issues.setState", state).await, Value::Null);
    assert!(fixture.calls().contains(r#""transition":{"id":"31"}"#));

    // Two moves reach Done, so the state has to name the move.
    let mut ambiguous = jira_ref("ENG-1");
    ambiguous["state"] = json!("Done");
    let error = fixture.fail("issues.setState", ambiguous).await;
    assert_eq!(
        error["detail"],
        "Several moves reach \"Done\": \"Resolve\", \"Cancel\". Name the move to make."
    );

    // A description markdown can keep is edited in place.
    let mut update = jira_ref("ENG-1");
    update["title"] = json!("A worse bug");
    update["labels"] = json!(["bug"]);
    assert_eq!(fixture.ok("issues.update", update).await, Value::Null);
    assert!(fixture.calls().contains(r#""summary":"A worse bug""#));
}

#[tokio::test]
async fn a_jira_description_markdown_cannot_keep_is_left_to_jira() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.jira();
    fixture.http(
        "issue/ENG-1?fields=summary",
        200,
        r#"{"id":"1","key":"ENG-1","fields":{
          "summary":"Crash","status":{"name":"To Do","statusCategory":{"key":"new"}},
          "created":"2026-01-01T00:00:00.000+0000","updated":"2026-01-01T00:00:00.000+0000",
          "description":{"type":"doc","version":1,"content":[
            {"type":"panel","attrs":{"panelType":"info"},"content":[
              {"type":"paragraph","content":[{"type":"text","text":"Careful"}]}
            ]}
          ]}
        }}"#,
    );
    let mut update = jira_ref("ENG-1");
    update["body"] = json!("Careful");
    let error = fixture.fail("issues.update", update).await;
    assert_eq!(error["_tag"], "IssueOperationError");
    assert_eq!(
        error["detail"],
        "This description holds formatting Markdown cannot keep, such as attachments, mentions, \
panels or colored text. Edit it in Jira."
    );
}

#[tokio::test]
async fn jira_candidates_answer_the_kind_that_was_asked_for() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.jira();
    fixture.http(
        "project/ENG/statuses",
        200,
        r#"[{"id":"1","name":"Bug","statuses":[
            {"name":"To Do","statusCategory":{"key":"new"}},
            {"name":"Done","statusCategory":{"key":"done"}}]},
          {"id":"2","name":"Task","statuses":[
            {"name":"Done","statusCategory":{"key":"done"}}]}]"#,
    );
    fixture.http(
        "project/ENG",
        200,
        r#"{"key":"ENG","issueTypes":[{"id":"1","name":"Bug"},{"id":"2","name":"Task"},
          {"id":"3","name":"Bug"}]}"#,
    );
    fixture.http(
        "jql/autocompletedata/suggestions",
        200,
        r#"{"results":[{"value":"bug"},{"value":"bugfix"}]}"#,
    );
    fixture.http(
        "user/assignable/search",
        200,
        r#"[{"accountId":"a2","displayName":"Bo","emailAddress":"bo@example.com",
          "avatarUrls":{"48x48":"https://acme.atlassian.net/b.png"}}]"#,
    );
    fixture.http("label", 200, r#"{"values":["bug","chore"],"isLast":false}"#);

    let types = fixture
        .ok(
            "issues.candidates",
            json!({ "projectId": "p1", "tracker": "jira", "scope": "ENG",
                "kind": "issue-types" }),
        )
        .await;
    assert_eq!(types["issueTypes"], json!(["Bug", "Task"]));
    assert_eq!(types["labels"], json!([]));

    let states = fixture
        .ok(
            "issues.candidates",
            json!({ "projectId": "p1", "tracker": "jira", "scope": "ENG", "kind": "states" }),
        )
        .await;
    assert_eq!(states["states"], json!(["Done", "To Do"]));

    let labels = fixture
        .ok(
            "issues.candidates",
            json!({ "projectId": "p1", "tracker": "jira", "scope": "ENG",
                "kind": "labels", "query": "bug" }),
        )
        .await;
    assert_eq!(
        labels["labels"],
        json!([
            { "name": "bug", "color": null, "description": null },
            { "name": "bugfix", "color": null, "description": null },
        ])
    );
    assert_eq!(labels["hasMore"], json!(false));

    let people = fixture
        .ok(
            "issues.candidates",
            json!({ "projectId": "p1", "tracker": "jira", "scope": "ENG",
                "kind": "assignees", "offset": 100 }),
        )
        .await;
    assert_eq!(people["assignees"][0]["id"], "a2");
    assert_eq!(people["assignees"][0]["tracker"], "jira");
    assert!(fixture.calls().contains("startAt=100"));

    let both = fixture
        .ok(
            "issues.candidates",
            json!({ "projectId": "p1", "tracker": "jira", "scope": "ENG" }),
        )
        .await;
    assert_eq!(both["assigneeSearch"], json!(true));
    assert_eq!(both["labels"].as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn a_jira_refusal_keeps_the_words_jira_wrote() {
    let _gate = GATE.lock().await;
    for (status, body, expected) in [
        (
            401,
            r#"{"message":"Client must be authenticated"}"#,
            json!({
                "_tag": "IssueUnavailableError",
                "reason": "unauthenticated",
                "tracker": "jira",
            }),
        ),
        (
            404,
            r#"{"errorMessages":["Issue does not exist or you do not have permission to see it."]}"#,
            json!({
                "_tag": "IssueOperationError",
                "operation": "detail",
                "reason": "not-found",
                "detail": "Issue does not exist or you do not have permission to see it.",
            }),
        ),
        (
            403,
            r#"{"errorMessages":[]}"#,
            json!({
                "_tag": "IssueOperationError",
                "operation": "detail",
                "detail": "This Jira account is not allowed to do that.",
            }),
        ),
        (
            429,
            r#"{}"#,
            json!({
                "_tag": "IssueOperationError",
                "operation": "detail",
                "reason": "rate-limited",
                "detail": "Jira's rate limit was reached.",
            }),
        ),
        (
            400,
            r#"{"errors":{"summary":"Summary is required."}}"#,
            json!({
                "_tag": "IssueOperationError",
                "operation": "detail",
                "detail": "Summary is required.",
            }),
        ),
    ] {
        let fixture = Fixture::new();
        fixture.jira();
        fixture.http("issue/ENG-1?fields=summary", status, body);
        assert_eq!(
            fixture.fail("issues.detail", jira_ref("ENG-1")).await,
            expected,
            "{body}"
        );
    }
}

#[tokio::test]
async fn what_a_tracker_cannot_do_is_refused_before_it_is_asked() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.jira();
    // Jira Cloud's API has no reactions.
    let mut react = jira_ref("ENG-1");
    react["content"] = json!("thumbs-up");
    react["reacted"] = json!(true);
    let error = fixture.fail("issues.react", react).await;
    assert_eq!(error["_tag"], "IssueOperationError");
    assert_eq!(error["operation"], "react");
    assert_eq!(error["detail"], "This tracker does not support reactions.");

    let fixture = Fixture::new();
    fixture.linear();
    // Linear has no internal notes.
    let mut comment = linear_ref("ENG-12");
    comment["body"] = json!("hi");
    comment["audience"] = json!("internal");
    let error = fixture.fail("issues.comment", comment).await;
    assert_eq!(
        error["detail"],
        "This tracker does not support internal notes."
    );
    assert!(fixture.calls().is_empty(), "nothing was asked of Linear");
}

#[tokio::test]
async fn a_tracker_this_server_does_not_have_and_linked_threads_stay_refused() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.linear();
    let error = fixture
        .fail(
            "issues.detail",
            json!({
                "projectId": "p1",
                "tracker": "azure-devops",
                "scope": "ENG",
                "key": "ENG-12",
            }),
        )
        .await;
    assert_eq!(error["_tag"], "IssueUnavailableError");
    assert_eq!(error["reason"], "tracker-unsupported");
    let error = fixture
        .fail(
            "issues.linkedThreads",
            json!({
                "tracker": "linear",
                "host": "linear.app",
                "scope": "ENG",
                "key": "ENG-12",
            }),
        )
        .await;
    assert_eq!(error["_tag"], "IssueUnavailableError");
    assert_eq!(error["reason"], "tracker-unsupported");
}

#[tokio::test]
async fn an_issue_of_another_host_is_not_this_tracker_to_read() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.linear();
    let mut payload = linear_ref("ENG-12");
    payload["host"] = json!("github.com");
    let error = fixture.fail("issues.detail", payload).await;
    assert_eq!(error["_tag"], "IssueUnavailableError");
    assert_eq!(error["reason"], "tracker-unsupported");
    assert!(error.get("tracker").is_none());
}

// ---------------------------------------------------------------- pinned wire

/// Where the pinned replies live. `tools/verify-source-control-trackers.mjs`
/// decodes each one with the original's own Effect schema, so a shape that
/// drifts from the TypeScript contract fails there as well as here.
fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(format!("source_control-trackers-{name}.json"))
}

/// Compares a reply with the pinned fixture, or writes it when
/// `UPDATE_SOURCE_CONTROL_FIXTURES` is set.
fn pinned(name: &str, reply: Value) {
    let path = fixture_path(name);
    let text = format!("{}\n", serde_json::to_string_pretty(&reply).expect("json"));
    if std::env::var_os("UPDATE_SOURCE_CONTROL_FIXTURES").is_some() {
        std::fs::create_dir_all(path.parent().expect("fixtures dir")).expect("fixtures dir");
        std::fs::write(&path, &text).expect("write fixture");
        return;
    }
    let pinned: Value = serde_json::from_str(
        &std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("fixture {name} is missing")),
    )
    .unwrap_or_else(|_| panic!("fixture {name} is not JSON"));
    assert_eq!(reply, pinned, "{name} drifted from its pinned fixture");
}

#[tokio::test]
async fn replies_match_the_pinned_wire_fixtures() {
    let _gate = GATE.lock().await;

    // A Linear issue's own page.
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Issue(", 200, LINEAR_ISSUE);
    fixture.http("query T3Viewer", 200, LINEAR_VIEWER);
    pinned(
        "linear-detail",
        fixture.ok("issues.detail", linear_ref("ENG-12")).await,
    );

    // A Jira issue's own page, with every panel it can carry.
    let fixture = Fixture::new();
    fixture.jira();
    jira_detail_rules(&fixture);
    pinned(
        "jira-detail",
        fixture.ok("issues.detail", jira_ref("ENG-1")).await,
    );

    // One more page of a Jira issue's comments.
    let fixture = Fixture::new();
    fixture.jira();
    fixture.http("issue/ENG-1/comment", 200, JIRA_COMMENTS);
    pinned("comments", {
        let mut payload = jira_ref("ENG-1");
        payload["cursor"] = json!("1");
        fixture.ok("issues.comments", payload).await
    });

    // A listing of the bound Linear team.
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Issues(", 200, LINEAR_SEARCH);
    fixture.http("query T3Viewer", 200, LINEAR_VIEWER);
    pinned(
        "list",
        fixture
            .ok(
                "issues.list",
                json!({ "state": "open", "projectId": "p1", "involvement": "assigned" }),
            )
            .await,
    );

    // The team's templates, one of them a link into Linear.
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Team(", 200, LINEAR_TEAM);
    pinned(
        "templates",
        fixture
            .ok(
                "issues.templates",
                json!({ "projectId": "p1", "tracker": "linear", "scope": "ENG" }),
            )
            .await,
    );

    // The people and labels a composer offers.
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Team(", 200, LINEAR_TEAM);
    pinned(
        "candidates",
        fixture
            .ok(
                "issues.candidates",
                json!({ "projectId": "p1", "tracker": "linear", "scope": "ENG" }),
            )
            .await,
    );

    // A filed issue.
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Team(", 200, LINEAR_TEAM);
    fixture.http(
        "mutation T3IssueCreate",
        200,
        r#"{"data":{"issueCreate":{"success":true,"issue":{"identifier":"ENG-20","url":"https://linear.app/acme/issue/ENG-20"}}}}"#,
    );
    pinned(
        "created",
        fixture
            .ok(
                "issues.create",
                json!({
                    "projectId": "p1",
                    "tracker": "linear",
                    "scope": "ENG",
                    "title": "A new bug",
                    "body": "It crashes.",
                }),
            )
            .await,
    );

    // The typed refusals: both error shapes, and a reason of each style.
    let mut refusals = Vec::new();

    // An issue the tracker has no record of.
    let fixture = Fixture::new();
    fixture.jira();
    fixture.http(
        "issue/ENG-1?fields=summary",
        404,
        r#"{"errorMessages":["Issue does not exist or you do not have permission to see it."]}"#,
    );
    refusals.push(json!({
        "tag": "issues.detail",
        "error": fixture.fail("issues.detail", jira_ref("ENG-1")).await,
    }));

    // A credential the tracker turned down, which is the host's trouble.
    let fixture = Fixture::new();
    fixture.linear();
    fixture.http("query T3Issue(", 401, r#"{"errors":[{"message":"nope"}]}"#);
    refusals.push(json!({
        "tag": "issues.detail",
        "error": fixture.fail("issues.detail", linear_ref("ENG-12")).await,
    }));

    // Something the tracker's API cannot do at all.
    let fixture = Fixture::new();
    fixture.jira();
    let mut react = jira_ref("ENG-1");
    react["content"] = json!("thumbs-up");
    react["reacted"] = json!(true);
    refusals.push(json!({
        "tag": "issues.react",
        "error": fixture.fail("issues.react", react).await,
    }));
    pinned("refusals", Value::Array(refusals));
}
