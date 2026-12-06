//! Behavior tests for the two Bitbucket drivers. PATH exposes only fixture executables;
//! `curl` answers from test-written rules, `git` returns a fixed version, and `gh` reports a
//! fixed version and no sign-in. Credentials and project directories used here are synthetic.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, pull_requests, source_control};
use tempfile::TempDir;

const ALL_SCOPES: [&str; 3] = [
    "orchestration:read",
    "source-control:write",
    "settings:write",
];

/// PATH and the `T3CODE_BITBUCKET_*` variables belong to the whole process, so only one test at
/// a time may hold them.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const CURL_STUB: &str = r#"#!/bin/sh
PATH=/usr/bin:/bin
dir=${0%/*}
body=$(cat)
printf '%s\n' "$* $body" >> "$dir/calls.log"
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
printf 'HTTP/1.1 599 No Stub\r\n\r\n{"error":{"message":"no stub rule"}}\n'
exit 0
"#;

const GIT_STUB: &str = r#"#!/bin/sh
case "$*" in
  --version) printf '%s\n' 'git version 2.43.0' ;;
  *) exit 2 ;;
esac
"#;

const GH_STUB: &str = r#"#!/bin/sh
case "$*" in
  --version) printf '%s\n' 'gh version 2.89.0 (2026-03-26)' ;;
  'auth status --json hosts') printf '%s\n' '{"hosts":{}}' ;;
  *) exit 2 ;;
esac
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
        for (name, script) in [("curl", CURL_STUB), ("git", GIT_STUB), ("gh", GH_STUB)] {
            let path = stub.join(name);
            std::fs::write(&path, script).expect("write stub");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                    .expect("stub is executable");
            }
        }
        // SAFETY: the caller holds GATE, so no other test of this binary reads or writes the
        // environment meanwhile.
        unsafe {
            // Discovery must not fall through to any other host forge executable.
            std::env::set_var("PATH", &stub);
            for name in [
                "T3CODE_BITBUCKET_ACCESS_TOKEN",
                "T3CODE_BITBUCKET_EMAIL",
                "T3CODE_BITBUCKET_API_TOKEN",
                "T3CODE_BITBUCKET_API_BASE_URL",
                "T3CODE_BITBUCKET_SERVER_URL",
                "T3CODE_BITBUCKET_SERVER_TOKEN",
                "T3CODE_FEATURE_FLAGS",
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "GH_ENTERPRISE_TOKEN",
                "GITHUB_ENTERPRISE_TOKEN",
                "GH_HOST",
                "GH_CONFIG_DIR",
                "GLAB_TOKEN",
                "GITLAB_TOKEN",
                "GITLAB_ACCESS_TOKEN",
                "OAUTH_TOKEN",
                "GITLAB_HOST",
                "CAFE_TOKEN",
                "SRC_TOKEN",
                "GIT_CONFIG",
                "GIT_CONFIG_SYSTEM",
                "GIT_CONFIG_GLOBAL",
                "GIT_CONFIG_COUNT",
                "GIT_CONFIG_PARAMETERS",
                "GIT_ASKPASS",
                "SSH_ASKPASS",
                "CURL_HOME",
            ] {
                std::env::remove_var(name);
            }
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

    /// Answers any call whose argv and body contain `pattern` with this exact text.
    fn answers(&self, pattern: &str, text: &str) {
        let at = self.rules.fetch_add(1, Ordering::SeqCst);
        let path = self.stub.join("rules").join(format!("{at:03}.rule"));
        std::fs::write(&path, format!("{pattern}\n{text}")).expect("write rule");
    }

    fn http(&self, pattern: &str, status: u16, body: &str) {
        let reason = match status {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            401 => "Unauthorized",
            404 => "Not Found",
            _ => "Status",
        };
        self.answers(
            pattern,
            &format!("HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\n\r\n{body}"),
        );
    }

    /// An answer with the `X-AUsername` header Data Center names the account in.
    fn signed_in(&self, pattern: &str, account: &str, body: &str) {
        self.answers(
            pattern,
            &format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nX-AUsername: {account}\r\n\r\n{body}"
            ),
        );
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.stub.join("calls.log")).unwrap_or_default()
    }

    /// One project in the change-request family's own register.
    fn project(&self, provider: &str, remote: &str) {
        let dir = self.ctx.state_dir.join("pull_requests");
        std::fs::create_dir_all(&dir).expect("state dir");
        std::fs::write(
            dir.join("projects.json"),
            json!({
                "projects": [{
                    "id": "p1",
                    "title": "T3 Code",
                    "root": self.ctx.workspace_root.to_string_lossy(),
                    "remoteUrl": remote,
                    "provider": provider,
                }],
            })
            .to_string(),
        )
        .expect("write register");
    }

    fn settings(&self, saved: Value) {
        std::fs::create_dir_all(&self.ctx.state_dir).expect("state dir");
        std::fs::write(self.ctx.state_dir.join("settings.json"), saved.to_string())
            .expect("write settings");
    }

    fn cloud_credential(&self) {
        // SAFETY: the caller holds GATE.
        unsafe { std::env::set_var("T3CODE_BITBUCKET_ACCESS_TOKEN", "cloud-token") };
    }

    fn server_credential(&self) {
        // SAFETY: the caller holds GATE.
        unsafe {
            std::env::set_var("T3CODE_BITBUCKET_SERVER_URL", "https://bb.example.invalid");
            std::env::set_var("T3CODE_BITBUCKET_SERVER_TOKEN", "server-token");
        }
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        pull_requests::dispatch(&self.ctx, tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is owned by the change-request family"))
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

    async fn forge(&self, tag: &str, payload: Value) -> Dispatch {
        source_control::dispatch(&self.ctx, tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is owned by the forge family"))
    }

    async fn forge_ok(&self, tag: &str, payload: Value) -> Value {
        match self.forge(tag, payload).await {
            Dispatch::Success(value) => value,
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
            Dispatch::Stream { .. } => panic!("{tag} streamed"),
        }
    }

    async fn forge_fail(&self, tag: &str, payload: Value) -> Value {
        match self.forge(tag, payload).await {
            Dispatch::Failure(error) => error,
            Dispatch::Success(value) => panic!("{tag} succeeded: {value}"),
            Dispatch::Stream { .. } => panic!("{tag} streamed"),
        }
    }
}

fn cloud_reference() -> Value {
    json!({
        "projectId": "p1",
        "host": "bitbucket.org",
        "repository": "ws/repo",
        "number": 7,
    })
}

fn server_reference() -> Value {
    json!({
        "projectId": "p1",
        "host": "bb.example.invalid",
        "repository": "proj/app",
        "number": 3,
    })
}

const CLOUD_PULL_REQUEST: &str = r#"{
  "id": 7,
  "title": "Add the thing",
  "description": "why it is needed",
  "state": "OPEN",
  "draft": false,
  "created_on": "2024-01-01T00:00:00+00:00",
  "updated_on": "2024-01-02T00:00:00+00:00",
  "closed_on": null,
  "links": { "html": { "href": "https://bitbucket.org/ws/repo/pull-requests/7" } },
  "author": { "nickname": "ada", "display_name": "Ada Lovelace" },
  "source": { "branch": { "name": "feature" }, "commit": { "hash": "abcdef1" } },
  "destination": { "branch": { "name": "main" } },
  "reviewers": [{ "nickname": "bob", "display_name": "Bob" }],
  "participants": [
    {
      "user": { "nickname": "bob", "display_name": "Bob" },
      "state": "approved",
      "participated_on": "2024-01-06T00:00:00+00:00"
    }
  ]
}"#;

const SERVER_PULL_REQUEST: &str = r#"{
  "id": 3,
  "version": 4,
  "title": "Fix the thing",
  "description": "a description",
  "state": "OPEN",
  "draft": false,
  "createdDate": 1700000000000,
  "updatedDate": 1700000100000,
  "fromRef": { "displayId": "feature", "latestCommit": "deadbeefcafe" },
  "toRef": { "displayId": "main", "latestCommit": "0123456789ab" },
  "author": { "user": { "name": "ada", "displayName": "Ada" } },
  "reviewers": [{ "user": { "name": "bob", "displayName": "Bob" }, "status": "APPROVED" }],
  "links": { "self": [{ "href": "https://bb.example.invalid/projects/PROJ/repos/app/pull-requests/3" }] }
}"#;

/// Every read `pullRequests.detail` makes for Bitbucket Cloud.
fn cloud_detail_rules(fixture: &Fixture) {
    fixture.http(
        "-- https://api.bitbucket.org/2.0/user ",
        200,
        r#"{"nickname":"ada","account_id":"acc-1","display_name":"Ada Lovelace"}"#,
    );
    fixture.http(
        "/repositories/ws/repo/pullrequests/7?fields=",
        200,
        CLOUD_PULL_REQUEST,
    );
    fixture.http(
        "/repositories/ws/repo/pullrequests/7/diffstat",
        200,
        r#"{"values":[{"new":{"path":"src/lib.rs"},"lines_added":10,"lines_removed":2},
                     {"new":{"path":"src/lib.test.ts"},"lines_added":5,"lines_removed":0}]}"#,
    );
    fixture.http(
        "/repositories/ws/repo/pullrequests/7/statuses",
        200,
        r#"{"values":[{"key":"pipeline","name":"pipeline","state":"SUCCESSFUL","url":"https://bitbucket.org/ws/repo/pipelines/1"}]}"#,
    );
    fixture.http(
        "/repositories/ws/repo/pullrequests/7/conflicts",
        200,
        r#"{"values":[]}"#,
    );
    fixture.http(
        "/user/permissions/repositories",
        200,
        r#"{"values":[{"permission":"write"}]}"#,
    );
}

/// Every read `pullRequests.activity` makes for Bitbucket Cloud.
fn cloud_activity_rules(fixture: &Fixture) {
    fixture.http(
        "-- https://api.bitbucket.org/2.0/user ",
        200,
        r#"{"nickname":"ada"}"#,
    );
    fixture.http(
        "/repositories/ws/repo/pullrequests/7/comments",
        200,
        r#"{"values":[
            {"id":1,"user":{"nickname":"ada"},"content":{"raw":"needs a test"},
             "created_on":"2024-01-02T00:00:00Z","inline":{"path":"src/lib.rs","to":12}},
            {"id":2,"user":{"nickname":"bob"},"content":{"raw":"done"},
             "created_on":"2024-01-03T00:00:00Z","parent":{"id":1}},
            {"id":3,"user":{"nickname":"bob"},"content":{"raw":"ship it"},
             "created_on":"2024-01-04T00:00:00Z"},
            {"id":4,"user":{"nickname":"bob"},"content":{"raw":"oops"},
             "created_on":"2024-01-05T00:00:00Z","deleted":true}
        ]}"#,
    );
    fixture.http(
        "/repositories/ws/repo/pullrequests/7/commits",
        200,
        r#"{"values":[
            {"hash":"bbb","message":"second\n\nbody","date":"2024-01-02T00:00:00Z",
             "author":{"user":{"nickname":"ada"}}},
            {"hash":"aaa","message":"first","date":"2024-01-01T00:00:00Z",
             "author":{"user":{"nickname":"ada"}}}
        ]}"#,
    );
    fixture.http(
        "/repositories/ws/repo/pullrequests/7?fields=",
        200,
        CLOUD_PULL_REQUEST,
    );
    fixture.http(
        "/repositories/ws/repo/pullrequests/7",
        200,
        CLOUD_PULL_REQUEST,
    );
}

/// Every read `pullRequests.detail` makes for Bitbucket Data Center.
fn server_detail_rules(fixture: &Fixture) {
    fixture.signed_in(
        "/rest/api/1.0/projects?limit=1",
        "ada",
        r#"{"values":[],"isLastPage":true}"#,
    );
    fixture.http(
        "/projects/proj/repos/app/pull-requests/3/merge",
        200,
        r#"{"canMerge":false,"conflicted":false,"vetoes":[
            {"summaryMessage":"You need 2 more approvals.",
             "detailedMessage":"Requires 2 approvals before merging."}]}"#,
    );
    fixture.http(
        "/rest/build-status/1.0/commits/deadbeefcafe",
        200,
        r#"{"values":[{"key":"build","name":"build","state":"FAILED","dateAdded":2,
                      "url":"https://ci.example.invalid/1"}],"isLastPage":true}"#,
    );
    fixture.http(
        "/pull-requests/3/diff-stats-summary",
        200,
        r#"{"totalInsertions":12,"totalDeletions":3}"#,
    );
    fixture.http(
        "/pull-requests/3/changes",
        200,
        r#"{"values":[{"path":{"toString":"src/lib.rs"},"type":"MODIFY"}],"isLastPage":true}"#,
    );
    fixture.http(
        "/rest/api/1.0/repos?name=app",
        200,
        r#"{"values":[{"slug":"app","project":{"key":"proj"}}],"isLastPage":true}"#,
    );
    fixture.http(
        "/projects/proj/repos/app/settings/auto-merge",
        200,
        r#"{"enabled":true}"#,
    );
    fixture.http("/pull-requests/3/auto-merge", 404, r#"{"errors":[]}"#);
    fixture.http("/pull-requests/3", 200, SERVER_PULL_REQUEST);
}

/// Every read `pullRequests.activity` makes for Bitbucket Data Center.
fn server_activity_rules(fixture: &Fixture) {
    fixture.signed_in(
        "/rest/api/1.0/projects?limit=1",
        "ada",
        r#"{"values":[],"isLastPage":true}"#,
    );
    fixture.http(
        "/pull-requests/3/activities",
        200,
        r#"{"values":[
            {"id":10,"action":"COMMENTED","commentAction":"ADDED",
             "commentAnchor":{"path":"src/lib.rs","line":4,"fileType":"TO"},
             "comment":{"id":100,"author":{"name":"ada"},"text":"here","createdDate":1700000000000,
                        "anchor":{"path":"src/lib.rs","line":4,"fileType":"TO"},
                        "properties":{"threadResolved":true},
                        "comments":[{"id":101,"author":{"name":"bob"},"text":"fixed",
                                     "createdDate":1700000001000}]}},
            {"id":11,"action":"COMMENTED","commentAction":"ADDED",
             "comment":{"id":102,"author":{"name":"ada"},"text":"overall","createdDate":1700000002000}},
            {"id":12,"action":"APPROVED","user":{"name":"bob"},"createdDate":1700000003000},
            {"id":13,"action":"RESCOPED","user":{"name":"bob"},"createdDate":1700000004000}
        ],"isLastPage":true}"#,
    );
    fixture.http(
        "/pull-requests/3/commits",
        200,
        r#"{"values":[{"id":"bbb","message":"second","authorTimestamp":1700000002000,
                      "author":{"name":"ada"}},
                     {"id":"aaa","message":"first","authorTimestamp":1700000001000,
                      "author":{"name":"ada"}}],"isLastPage":true}"#,
    );
    fixture.http("/pull-requests/3", 200, SERVER_PULL_REQUEST);
}

/// Every read `pullRequests.list` makes for one Bitbucket Cloud host.
fn cloud_list_rules(fixture: &Fixture) {
    fixture.http(
        "-- https://api.bitbucket.org/2.0/user ",
        200,
        r#"{"nickname":"bob"}"#,
    );
    fixture.http(
        "/repositories/ws/repo/pullrequests?pagelen=",
        200,
        &format!(r#"{{"values":[{CLOUD_PULL_REQUEST}]}}"#),
    );
    fixture.http("/pullrequests/7/diffstat", 200, r#"{"values":[]}"#);
}

/// What the forge family reads of a Bitbucket Cloud repository.
fn cloud_repository_rules(fixture: &Fixture) {
    fixture.http(
        "-- https://api.bitbucket.org/2.0/repositories/ws/repo",
        200,
        r#"{"full_name":"ws/repo","links":{"clone":[
            {"name":"https","href":"https://bitbucket.org/ws/repo.git"},
            {"name":"ssh","href":"git@bitbucket.org:ws/repo.git"}]}}"#,
    );
}

#[tokio::test]
async fn a_cloud_change_request_reads_its_detail_through_the_rest_api() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.cloud_credential();
    cloud_detail_rules(&fixture);
    let detail = fixture.ok("pullRequests.detail", cloud_reference()).await;
    assert_eq!(detail["provider"], json!("bitbucket"));
    assert_eq!(detail["number"], json!(7));
    assert_eq!(detail["title"], json!("Add the thing"));
    assert_eq!(detail["body"], json!("why it is needed"));
    assert_eq!(detail["state"], json!("open"));
    assert_eq!(detail["author"]["login"], json!("ada"));
    assert_eq!(detail["headBranch"], json!("feature"));
    assert_eq!(detail["headSha"], json!("abcdef1"));
    assert_eq!(detail["mergeability"], json!("mergeable"));
    assert_eq!(detail["additions"], json!(15));
    assert_eq!(detail["deletions"], json!(2));
    assert_eq!(detail["changedFiles"], json!(2));
    assert_eq!(detail["checks"][0]["name"], json!("pipeline"));
    assert_eq!(detail["checks"][0]["status"], json!("success"));
    assert_eq!(detail["capabilities"]["actions"], json!(["merge", "close"]));
    assert_eq!(detail["capabilities"]["reactions"], json!(false));
    assert_eq!(detail["capabilities"]["viewedFiles"], json!("environment"));
    assert_eq!(
        detail["viewerPermissions"]["actions"],
        json!(["merge", "close"])
    );
    assert_eq!(detail["viewer"], json!("ada"));
    assert_eq!(detail["labels"], json!([]));
    // The token is sent as a bearer token and never as a query parameter.
    assert!(
        fixture
            .calls()
            .contains("authorization: Bearer cloud-token")
    );
    assert!(!fixture.calls().contains("cloud-token&"));
}

#[tokio::test]
async fn a_cloud_host_with_no_credential_names_what_it_needs() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    let error = fixture.fail("pullRequests.detail", cloud_reference()).await;
    assert_eq!(error["_tag"], json!("PullRequestUnavailableError"));
    assert_eq!(error["reason"], json!("cli-missing"));
    assert_eq!(error["provider"], json!("bitbucket"));
    assert_eq!(
        error["requirement"],
        json!(
            "Bitbucket needs API credentials on the server. Add them in Settings → Source control & issues."
        )
    );
    // Nothing was asked of the host.
    assert!(fixture.calls().is_empty());
}

#[tokio::test]
async fn a_credential_the_host_refuses_is_reported_as_unauthenticated() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.cloud_credential();
    fixture.http(
        "-- https://api.bitbucket.org/2.0/user ",
        401,
        r#"{"error":{"message":"Unauthorized"}}"#,
    );
    let error = fixture
        .fail("pullRequests.summary", cloud_reference())
        .await;
    assert_eq!(error["reason"], json!("cli-unauthenticated"));
    assert_eq!(
        error["requirement"],
        json!(
            "Bitbucket rejected the configured credentials. Check them in Settings → Source control & issues."
        )
    );
}

#[tokio::test]
async fn an_email_and_api_token_sign_in_with_basic_auth_from_settings() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.settings(json!({
        "sourceControlHosts": {
            "bitbucket": { "email": "ada@example.invalid", "apiToken": "api-token" },
        },
    }));
    fixture.http(
        "-- https://api.bitbucket.org/2.0/user ",
        200,
        r#"{"nickname":"ada","account_id":"acc-1"}"#,
    );
    let routing = fixture.ok("pullRequests.routing", cloud_reference()).await;
    assert_eq!(routing["viewer"], json!("ada"));
    assert_eq!(routing["accountId"], json!("acc-1"));
    assert_eq!(routing["provider"], json!("bitbucket"));
    assert_eq!(routing["host"], json!("bitbucket.org"));
    // `ada@example.invalid:api-token` base64-encoded, as the original sends it.
    assert!(
        fixture
            .calls()
            .contains("authorization: Basic YWRhQGV4YW1wbGUuaW52YWxpZDphcGktdG9rZW4=")
    );
}

#[tokio::test]
async fn a_cloud_merge_sends_the_strategy_and_reads_the_summary_back() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.cloud_credential();
    fixture.http("/pullrequests/7/merge", 200, r#"{"id":7}"#);
    fixture.http(
        "/repositories/ws/repo/pullrequests/7?fields=",
        200,
        &CLOUD_PULL_REQUEST.replace(r#""state": "OPEN""#, r#""state": "MERGED""#),
    );
    let mut payload = cloud_reference();
    payload["action"] = json!("merge");
    payload["mergeMethod"] = json!("rebase");
    payload["replyWithSummary"] = json!(true);
    let summary = fixture.ok("pullRequests.runAction", payload).await;
    assert_eq!(summary["state"], json!("merged"));
    assert_eq!(summary["provider"], json!("bitbucket"));
    assert_eq!(summary["number"], json!(7));
    let calls = fixture.calls();
    assert!(calls.contains("--request POST"));
    assert!(calls.contains("rebase_fast_forward"));
}

#[tokio::test]
async fn cloud_refuses_what_bitbucket_does_not_have() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.cloud_credential();
    let mut reaction = cloud_reference();
    reaction["content"] = json!("rocket");
    reaction["reacted"] = json!(true);
    let error = fixture.fail("pullRequests.setReaction", reaction).await;
    assert_eq!(error["_tag"], json!("PullRequestOperationError"));
    assert_eq!(
        error["detail"],
        json!("Bitbucket does not support reactions.")
    );
    let mut labels = cloud_reference();
    labels["labels"] = json!(["bug"]);
    labels["applied"] = json!(true);
    let refused = fixture.fail("pullRequests.setLabels", labels).await;
    assert_eq!(
        refused["detail"],
        json!("Bitbucket does not support labels.")
    );
    // What the host does hold, but empty: the page keeps viewed files itself.
    let viewed = fixture
        .ok("pullRequests.filesViewed", cloud_reference())
        .await;
    assert_eq!(viewed, json!({ "files": [], "truncated": false }));
    let candidates = fixture
        .ok("pullRequests.labelCandidates", cloud_reference())
        .await;
    assert_eq!(candidates, json!({ "candidates": [], "truncated": false }));
    let stack = fixture.ok("pullRequests.stack", cloud_reference()).await;
    assert_eq!(stack, Value::Null);
    assert!(fixture.calls().is_empty());
}

#[tokio::test]
async fn a_cloud_comment_and_a_thread_resolution_go_out_as_the_original_sends_them() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.cloud_credential();
    fixture.http("/pullrequests/7/comments/12/resolve", 200, "{}");
    fixture.http("/pullrequests/7/comments", 201, r#"{"id":99}"#);
    let mut comment = cloud_reference();
    comment["body"] = json!("looks good");
    assert_eq!(
        fixture.ok("pullRequests.comment", comment).await,
        Value::Null
    );
    let mut resolve = cloud_reference();
    resolve["threadId"] = json!("12");
    resolve["resolved"] = json!(true);
    assert_eq!(
        fixture
            .ok("pullRequests.setThreadResolution", resolve)
            .await,
        Value::Null
    );
    let calls = fixture.calls();
    assert!(calls.contains("/pullrequests/7/comments"));
    assert!(calls.contains("/pullrequests/7/comments/12/resolve"));
    // A thread id that is not a comment id never reaches the host.
    let mut bad = cloud_reference();
    bad["threadId"] = json!("12/../../x");
    bad["resolved"] = json!(false);
    let error = fixture.fail("pullRequests.setThreadResolution", bad).await;
    assert_eq!(error["_tag"], json!("PullRequestOperationError"));
}

#[tokio::test]
async fn a_cloud_activity_builds_one_thread_per_inline_remark() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.cloud_credential();
    cloud_activity_rules(&fixture);
    let activity = fixture.ok("pullRequests.activity", cloud_reference()).await;
    assert_eq!(activity["author"]["login"], json!("ada"));
    let threads = activity["reviewThreads"].as_array().expect("threads");
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["path"], json!("src/lib.rs"));
    assert_eq!(threads[0]["line"], json!(12));
    assert_eq!(threads[0]["side"], json!("right"));
    // The remark on the file and the reply under it.
    assert_eq!(threads[0]["comments"].as_array().expect("replies").len(), 2);
    let comments = activity["comments"].as_array().expect("comments");
    // The remark on the file, its reply, the conversation comment, and the approval the
    // participants report as a review. The deleted one is left out.
    assert_eq!(comments.len(), 4);
    assert_eq!(comments[0]["kind"], json!("review-comment"));
    assert_eq!(comments[0]["path"], json!("src/lib.rs"));
    assert_eq!(comments[1]["id"], json!("2"));
    assert_eq!(comments[2]["id"], json!("3"));
    assert_eq!(comments[2]["kind"], json!("issue-comment"));
    assert_eq!(comments[3]["kind"], json!("review"));
    assert_eq!(comments[3]["id"], json!("7:bob"));
    assert_eq!(comments[3]["reviewState"], json!("approved"));
    assert_eq!(activity["commentCount"], json!(4));
    let commits = activity["commits"].as_array().expect("commits");
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[0]["oid"], json!("aaa"));
    assert_eq!(commits[1]["messageHeadline"], json!("second"));
}

#[tokio::test]
async fn a_data_center_change_request_reads_its_detail_with_vetoes_and_builds() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project(
        "bitbucket-server",
        "https://bb.example.invalid/scm/proj/app.git",
    );
    fixture.server_credential();
    server_detail_rules(&fixture);
    let detail = fixture.ok("pullRequests.detail", server_reference()).await;
    assert_eq!(detail["provider"], json!("bitbucket-server"));
    assert_eq!(detail["number"], json!(3));
    assert_eq!(detail["mergeability"], json!("unknown"));
    assert_eq!(detail["additions"], json!(12));
    assert_eq!(detail["deletions"], json!(3));
    assert_eq!(detail["changedFiles"], json!(1));
    assert_eq!(detail["createdAt"], json!("2023-11-14T22:13:20.000Z"));
    let checks = detail["checks"].as_array().expect("checks");
    assert_eq!(checks.len(), 2);
    // A failing check comes first, and each veto is a required check that has not passed.
    assert_eq!(checks[0]["name"], json!("build"));
    assert_eq!(checks[0]["status"], json!("failure"));
    assert_eq!(checks[1]["name"], json!("You need 2 more approvals."));
    assert_eq!(checks[1]["required"], json!(true));
    assert_eq!(detail["reviewers"][0]["login"], json!("bob"));
    assert_eq!(detail["autoMergeEnabled"], json!(false));
    let actions = detail["viewerPermissions"]["actions"]
        .as_array()
        .expect("actions");
    assert!(actions.contains(&json!("merge")));
    assert!(actions.contains(&json!("enable-auto-merge")));
    assert_eq!(detail["capabilities"]["updateMethods"], json!(["rebase"]));
    assert_eq!(detail["capabilities"]["withheldFileDiff"], json!(true));
    assert!(
        fixture
            .calls()
            .contains("authorization: Bearer server-token")
    );
}

#[tokio::test]
async fn a_data_center_merge_carries_the_version_the_host_reported() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project(
        "bitbucket-server",
        "https://bb.example.invalid/scm/proj/app.git",
    );
    fixture.settings(json!({
        "sourceControlHosts": {
            "bitbucket-server": {
                "url": "https://bb.example.invalid",
                "token": "saved-token",
            },
        },
    }));
    fixture.http("/pull-requests/3/merge?version=4", 200, r#"{"id":3}"#);
    fixture.http("/pull-requests/3", 200, SERVER_PULL_REQUEST);
    let mut payload = server_reference();
    payload["action"] = json!("merge");
    payload["mergeMethod"] = json!("squash");
    assert_eq!(
        fixture.ok("pullRequests.runAction", payload).await,
        Value::Null
    );
    let calls = fixture.calls();
    assert!(calls.contains("/pull-requests/3/merge?version=4"));
    assert!(calls.contains("\"strategyId\":\"squash\""));
    assert!(calls.contains("authorization: Bearer saved-token"));
}

#[tokio::test]
async fn a_data_center_action_the_host_does_not_offer_is_refused() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project(
        "bitbucket-server",
        "https://bb.example.invalid/scm/proj/app.git",
    );
    fixture.server_credential();
    fixture.http("/pull-requests/3", 200, SERVER_PULL_REQUEST);
    let mut payload = server_reference();
    payload["action"] = json!("revert");
    let error = fixture.fail("pullRequests.runAction", payload).await;
    assert_eq!(
        error["detail"],
        json!("Bitbucket Data Center does not support the revert action.")
    );
}

#[tokio::test]
async fn a_data_center_reaction_goes_through_the_comment_likes_plugin() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project(
        "bitbucket-server",
        "https://bb.example.invalid/scm/proj/app.git",
    );
    fixture.server_credential();
    fixture.http("/reactions/tada", 200, "{}");
    let mut payload = server_reference();
    payload["subjectId"] = json!("100");
    payload["content"] = json!("hooray");
    payload["reacted"] = json!(true);
    assert_eq!(
        fixture.ok("pullRequests.setReaction", payload).await,
        Value::Null
    );
    assert!(fixture.calls().contains(
        "/rest/comment-likes/1.0/projects/proj/repos/app/pull-requests/3/comments/100/reactions/tada"
    ));
    // A reaction on the change request itself has nowhere to go on this host.
    let mut on_the_change_request = server_reference();
    on_the_change_request["content"] = json!("heart");
    on_the_change_request["reacted"] = json!(true);
    let error = fixture
        .fail("pullRequests.setReaction", on_the_change_request)
        .await;
    assert_eq!(
        error["detail"],
        json!("Bitbucket Data Center only takes a reaction on a comment.")
    );
}

#[tokio::test]
async fn a_data_center_activity_splits_the_file_threads_from_the_overview() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project(
        "bitbucket-server",
        "https://bb.example.invalid/scm/proj/app.git",
    );
    fixture.server_credential();
    server_activity_rules(&fixture);
    let activity = fixture
        .ok("pullRequests.activity", server_reference())
        .await;
    let threads = activity["reviewThreads"].as_array().expect("threads");
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["path"], json!("src/lib.rs"));
    assert_eq!(threads[0]["line"], json!(4));
    assert_eq!(threads[0]["isResolved"], json!(true));
    assert_eq!(threads[0]["comments"].as_array().expect("replies").len(), 2);
    // A thread on the change request as a whole is kept apart, because a review thread names a
    // file and the contract refuses one that does not.
    let overview = activity["overviewThreads"].as_array().expect("overview");
    assert_eq!(overview.len(), 1);
    assert_eq!(overview[0]["path"], Value::Null);
    assert_eq!(overview[0]["line"], Value::Null);
    let comments = activity["comments"].as_array().expect("comments");
    // The anchored remark and its reply, the overview comment, and the approval.
    assert_eq!(comments.len(), 4);
    assert_eq!(comments[0]["kind"], json!("review-comment"));
    assert_eq!(comments[0]["path"], json!("src/lib.rs"));
    assert_eq!(
        comments[0]["url"],
        json!(
            "https://bb.example.invalid/projects/PROJ/repos/app/pull-requests/3/overview?commentId=100"
        )
    );
    assert_eq!(comments[2]["body"], json!("overall"));
    assert_eq!(comments[2]["kind"], json!("issue-comment"));
    assert_eq!(comments[3]["id"], json!("activity:12"));
    assert_eq!(comments[3]["reviewState"], json!("approved"));
    assert_eq!(activity["commits"][0]["oid"], json!("aaa"));
}

#[tokio::test]
async fn a_data_center_review_posts_its_remarks_and_then_its_verdict() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project(
        "bitbucket-server",
        "https://bb.example.invalid/scm/proj/app.git",
    );
    fixture.server_credential();
    fixture.signed_in(
        "/rest/api/1.0/projects?limit=1",
        "ada",
        r#"{"values":[],"isLastPage":true}"#,
    );
    fixture.http(
        "/rest/api/1.0/users/ada",
        200,
        r#"{"name":"ada","slug":"ada"}"#,
    );
    fixture.http("/participants/ada", 200, r#"{"status":"NEEDS_WORK"}"#);
    fixture.http("/pull-requests/3/comments", 201, r#"{"id":200}"#);
    let mut payload = server_reference();
    payload["verdict"] = json!("request-changes");
    payload["body"] = json!("please change this");
    payload["comments"] = json!([{
        "path": "src/lib.rs",
        "body": "this line",
        "position": { "kind": "added", "newLine": 4 },
    }]);
    assert_eq!(
        fixture.ok("pullRequests.submitReview", payload).await,
        Value::Null
    );
    let calls = fixture.calls();
    assert!(calls.contains("\"lineType\":\"ADDED\""));
    assert!(calls.contains("\"diffType\":\"EFFECTIVE\""));
    assert!(calls.contains("/participants/ada"));
    assert!(calls.contains("\"status\":\"NEEDS_WORK\""));
}

#[tokio::test]
async fn the_listing_browses_a_bitbucket_host_through_its_own_driver() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.cloud_credential();
    cloud_list_rules(&fixture);
    let listed = fixture
        .ok("pullRequests.list", json!({ "state": "open" }))
        .await;
    let providers = listed["providers"].as_array().expect("providers");
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["kind"], json!("bitbucket"));
    assert_eq!(providers[0]["configured"], json!(true));
    assert_eq!(providers[0]["actions"], json!(["merge", "close"]));
    assert_eq!(providers[0]["projectIds"], json!(["p1"]));
    assert_eq!(listed["viewers"]["bitbucket.org"], json!("bob"));
    let entries = listed["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["number"], json!(7));
    assert_eq!(entries[0]["provider"], json!("bitbucket"));
    assert_eq!(entries[0]["host"], json!("bitbucket.org"));
    // The viewer is one of the reviewers, so the row says a review was asked of them.
    assert_eq!(entries[0]["viewerReviewRequested"], json!(true));
    assert_eq!(listed["errors"], json!([]));
    let stats = fixture
        .ok(
            "pullRequests.listStats",
            json!({ "references": [cloud_reference()] }),
        )
        .await;
    assert_eq!(stats["stats"][0]["projectId"], json!("p1"));
    assert_eq!(stats["stats"][0]["additions"], json!(0));
}

#[tokio::test]
async fn a_host_with_no_bitbucket_driver_still_answers_the_original_refusal() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.project("azure-devops", "https://dev.azure.com/ws/repo/_git/repo");
    let error = fixture
        .fail(
            "pullRequests.detail",
            json!({
                "projectId": "p1",
                "host": "dev.azure.com",
                "repository": "ws/repo",
                "number": 7,
            }),
        )
        .await;
    assert_eq!(error["_tag"], json!("PullRequestUnavailableError"));
    assert_eq!(error["reason"], json!("provider-unsupported"));
    let listed = fixture
        .ok("pullRequests.list", json!({ "state": "open" }))
        .await;
    assert_eq!(listed["providers"][0]["configured"], json!(false));
    assert_eq!(
        listed["providers"][0]["detail"],
        json!("This host cannot be browsed here yet.")
    );
}

#[tokio::test]
async fn the_forge_family_looks_up_a_bitbucket_repository() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.cloud_credential();
    cloud_repository_rules(&fixture);
    let found = fixture
        .forge_ok(
            "sourceControl.lookupRepository",
            json!({ "provider": "bitbucket", "repository": "ws/repo" }),
        )
        .await;
    assert_eq!(found["provider"], json!("bitbucket"));
    assert_eq!(found["nameWithOwner"], json!("ws/repo"));
    assert_eq!(found["url"], json!("https://bitbucket.org/ws/repo.git"));
    assert_eq!(found["sshUrl"], json!("git@bitbucket.org:ws/repo.git"));
}

#[tokio::test]
async fn a_bitbucket_repository_that_is_not_there_says_so_without_quoting_the_host() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.cloud_credential();
    fixture.http(
        "-- https://api.bitbucket.org/2.0/repositories/ws/secret",
        404,
        r#"{"error":{"message":"Repository ws/secret not found"}}"#,
    );
    let error = fixture
        .forge_fail(
            "sourceControl.lookupRepository",
            json!({ "provider": "bitbucket", "repository": "ws/secret" }),
        )
        .await;
    assert_eq!(error["_tag"], json!("SourceControlRepositoryError"));
    assert_eq!(error["provider"], json!("bitbucket"));
    assert_eq!(
        error["detail"],
        json!("No repository named ws/secret that this account can see.")
    );
}

#[tokio::test]
async fn the_forge_family_creates_a_data_center_repository_in_its_project() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.server_credential();
    fixture.http(
        "--request POST -- https://bb.example.invalid/rest/api/1.0/projects/PROJ/repos",
        201,
        r#"{"slug":"app","project":{"key":"PROJ"},"links":{"clone":[
            {"name":"http","href":"https://bb.example.invalid/scm/PROJ/app.git"},
            {"name":"ssh","href":"ssh://git@bb.example.invalid:7999/PROJ/app.git"}]}}"#,
    );
    let published = fixture
        .forge(
            "sourceControl.publishRepository",
            json!({
                "provider": "bitbucket-server",
                "cwd": fixture.ctx.workspace_root.to_string_lossy(),
                "repository": "PROJ/app",
                "visibility": "private",
            }),
        )
        .await;
    // The checkout has no commits here, so the remote is added and nothing is pushed.
    match published {
        Dispatch::Success(value) => {
            assert_eq!(value["repository"]["nameWithOwner"], json!("PROJ/app"));
            assert_eq!(
                value["repository"]["sshUrl"],
                json!("ssh://git@bb.example.invalid:7999/PROJ/app.git")
            );
        }
        Dispatch::Failure(error) => {
            // A workspace with no git checkout cannot take a remote; the create still happened.
            assert_eq!(error["_tag"], json!("SourceControlRepositoryError"));
            assert!(fixture.calls().contains("/projects/PROJ/repos"));
        }
        Dispatch::Stream { .. } => panic!("publishRepository streamed"),
    }
}

#[tokio::test]
async fn discovery_reports_the_bitbucket_sign_in_it_probed() {
    let _guard = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.cloud_credential();
    fixture.http(
        "-- https://api.bitbucket.org/2.0/user ",
        200,
        r#"{"username":"ada","display_name":"Ada Lovelace","account_id":"acc-1"}"#,
    );
    let discovered = fixture
        .forge_ok("server.discoverSourceControl", json!({}))
        .await;
    let providers = discovered["sourceControlProviders"]
        .as_array()
        .expect("the providers");
    let cloud = providers
        .iter()
        .find(|provider| provider["kind"] == json!("bitbucket"))
        .expect("the Bitbucket provider");
    assert_eq!(cloud["auth"]["status"], json!("authenticated"));
    assert_eq!(
        cloud["auth"]["account"],
        json!({ "_tag": "Some", "value": "ada" })
    );
    assert_eq!(
        cloud["auth"]["host"],
        json!({ "_tag": "Some", "value": "bitbucket.org" })
    );
    // A host that confirmed the credential leaves nothing to explain.
    assert_eq!(cloud["auth"]["detail"], json!({ "_tag": "None" }));
    let data_center = providers
        .iter()
        .find(|provider| provider["kind"] == json!("bitbucket-server"))
        .expect("the Data Center provider");
    assert_eq!(data_center["auth"]["status"], json!("unauthenticated"));
    assert_eq!(
        data_center["auth"]["detail"],
        json!({
            "_tag": "Some",
            "value": "Add a Bitbucket Data Center host and token in Settings → Source Control, or set T3CODE_BITBUCKET_SERVER_URL and T3CODE_BITBUCKET_SERVER_TOKEN on the server.",
        })
    );
}

/// A temp path and a reading's own clock differ every run, so the pinned sample carries a fixed
/// one in their place.
fn steady(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields.iter_mut() {
                match name.as_str() {
                    // A reading's own clock, in epoch milliseconds.
                    "observedAt" => *field = json!(1_704_067_200_000_u64),
                    "workspaceRoot" => *field = json!("/workspace"),
                    _ => steady(field),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(steady),
        _ => {}
    }
}

fn pin(entries: &mut Vec<Value>, name: &str, tag: &str, kind: &str, mut value: Value) {
    steady(&mut value);
    entries.push(json!({ "name": name, "tag": tag, "kind": kind, "value": value }));
}

fn pinned(entries: Vec<Value>, name: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name);
    let mut text = serde_json::to_string_pretty(&Value::Array(entries)).expect("the samples");
    text.push('\n');
    // `T3_PIN_BITBUCKET=1` writes the samples again, for a change the driver meant to make.
    if std::env::var_os("T3_PIN_BITBUCKET").is_some() {
        std::fs::write(&path, &text).expect("write the samples");
        return;
    }
    let held = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!("{name} is not pinned; run the tests once with T3_PIN_BITBUCKET=1")
    });
    assert_eq!(
        held, text,
        "{name} no longer matches what the driver answers; \
         run the tests once with T3_PIN_BITBUCKET=1 to pin it again"
    );
}

/// Pins one reply of every shape the two drivers put on the wire, plus the payloads they are
/// asked with and the refusals they answer. `tools/verify-bitbucket.mjs` decodes each of these
/// with the original's own Effect schema, so the port is checked against the contract the real
/// client reads with rather than against a copy of it.
#[tokio::test]
async fn the_pinned_samples_are_what_the_drivers_answer() {
    let _guard = GATE.lock().await;
    let mut entries: Vec<Value> = Vec::new();

    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.cloud_credential();
    cloud_detail_rules(&fixture);
    pin(
        &mut entries,
        "cloud-reference",
        "pullRequests.detail",
        "payload",
        cloud_reference(),
    );
    pin(
        &mut entries,
        "cloud-detail",
        "pullRequests.detail",
        "reply",
        fixture.ok("pullRequests.detail", cloud_reference()).await,
    );
    pin(
        &mut entries,
        "cloud-summary",
        "pullRequests.summary",
        "reply",
        fixture.ok("pullRequests.summary", cloud_reference()).await,
    );
    pin(
        &mut entries,
        "cloud-checks",
        "pullRequests.checks",
        "reply",
        fixture.ok("pullRequests.checks", cloud_reference()).await,
    );
    pin(
        &mut entries,
        "cloud-routing",
        "pullRequests.routing",
        "reply",
        fixture.ok("pullRequests.routing", cloud_reference()).await,
    );
    drop(fixture);

    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.cloud_credential();
    cloud_activity_rules(&fixture);
    pin(
        &mut entries,
        "cloud-activity",
        "pullRequests.activity",
        "reply",
        fixture.ok("pullRequests.activity", cloud_reference()).await,
    );
    drop(fixture);

    let fixture = Fixture::new();
    fixture.project("bitbucket", "https://bitbucket.org/ws/repo.git");
    fixture.cloud_credential();
    cloud_list_rules(&fixture);
    pin(
        &mut entries,
        "cloud-list",
        "pullRequests.list",
        "reply",
        fixture
            .ok("pullRequests.list", json!({ "state": "open" }))
            .await,
    );
    pin(
        &mut entries,
        "cloud-missing-credential",
        "pullRequests.detail",
        "error",
        {
            let bare = Fixture::new();
            bare.project("bitbucket", "https://bitbucket.org/ws/repo.git");
            bare.fail("pullRequests.detail", cloud_reference()).await
        },
    );
    drop(fixture);

    let fixture = Fixture::new();
    fixture.project(
        "bitbucket-server",
        "https://bb.example.invalid/scm/proj/app.git",
    );
    fixture.server_credential();
    server_detail_rules(&fixture);
    pin(
        &mut entries,
        "server-reference",
        "pullRequests.detail",
        "payload",
        server_reference(),
    );
    pin(
        &mut entries,
        "server-detail",
        "pullRequests.detail",
        "reply",
        fixture.ok("pullRequests.detail", server_reference()).await,
    );
    pin(
        &mut entries,
        "server-checks",
        "pullRequests.checks",
        "reply",
        fixture.ok("pullRequests.checks", server_reference()).await,
    );
    pin(
        &mut entries,
        "server-preview",
        "pullRequests.preview",
        "reply",
        fixture.ok("pullRequests.preview", server_reference()).await,
    );
    drop(fixture);

    let fixture = Fixture::new();
    fixture.project(
        "bitbucket-server",
        "https://bb.example.invalid/scm/proj/app.git",
    );
    fixture.server_credential();
    server_activity_rules(&fixture);
    pin(
        &mut entries,
        "server-activity",
        "pullRequests.activity",
        "reply",
        fixture
            .ok("pullRequests.activity", server_reference())
            .await,
    );
    let mut refused = server_reference();
    refused["labels"] = json!(["bug"]);
    refused["applied"] = json!(true);
    pin(
        &mut entries,
        "server-labels-refused",
        "pullRequests.setLabels",
        "error",
        fixture.fail("pullRequests.setLabels", refused).await,
    );
    drop(fixture);
    pinned(std::mem::take(&mut entries), "bitbucket-pull_requests.json");

    let fixture = Fixture::new();
    fixture.cloud_credential();
    cloud_repository_rules(&fixture);
    pin(
        &mut entries,
        "cloud-repository",
        "sourceControl.lookupRepository",
        "reply",
        fixture
            .forge_ok(
                "sourceControl.lookupRepository",
                json!({ "provider": "bitbucket", "repository": "ws/repo" }),
            )
            .await,
    );
    pin(
        &mut entries,
        "cloud-repository-missing",
        "sourceControl.lookupRepository",
        "error",
        fixture
            .forge_fail(
                "sourceControl.lookupRepository",
                json!({ "provider": "bitbucket", "repository": "ws/secret" }),
            )
            .await,
    );
    pin(
        &mut entries,
        "discovery",
        "server.discoverSourceControl",
        "reply",
        fixture
            .forge_ok("server.discoverSourceControl", json!({}))
            .await,
    );
    drop(fixture);
    pinned(entries, "bitbucket-source_control.json");
}
