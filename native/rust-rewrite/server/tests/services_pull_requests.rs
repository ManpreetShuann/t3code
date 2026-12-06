//! Behaviour tests for the change-request family. GitHub is faked by a stub `gh` on PATH: it
//! answers `gh auth token` with a per-host token and every `gh api` call from a file the test
//! wrote, and records each call so a write can be checked by what it sent. Nothing here touches
//! the network, and every Git command runs against a local bare repository with the machine's own
//! configuration switched off.

#![recursion_limit = "512"]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, pull_requests};
use tempfile::TempDir;

const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";
const WRITE: &str = "source-control:write";
const ALL_SCOPES: [&str; 3] = [READ, OPERATE, WRITE];

/// Where the one stub `gh` of this test binary lives. PATH is process-wide, so the stub is shared
/// and each test is told apart by its own host under `replies/<host>/`.
fn stub_root() -> PathBuf {
    std::env::temp_dir().join(format!("t3-pull-requests-gh-{}", std::process::id()))
}

fn install_stub() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let root = stub_root();
        std::fs::create_dir_all(root.join("replies")).expect("stub dir");
        let script = root.join("gh");
        std::fs::write(&script, STUB).expect("write stub");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("make the stub executable");
        }
        let path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: every test calls this before it starts a process, and `Once` makes the others
        // wait until PATH and Git's isolation are in place.
        unsafe {
            std::env::set_var("PATH", format!("{}:{path}", root.display()));
            std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            std::env::set_var("GIT_AUTHOR_NAME", "T3 Test");
            std::env::set_var("GIT_AUTHOR_EMAIL", "t3-test@example.invalid");
            std::env::set_var("GIT_COMMITTER_NAME", "T3 Test");
            std::env::set_var("GIT_COMMITTER_EMAIL", "t3-test@example.invalid");
            // A token in the real environment would be spent instead of the stub's.
            std::env::remove_var("GH_TOKEN");
            std::env::remove_var("GITHUB_TOKEN");
            std::env::remove_var("GH_HOST");
            std::env::remove_var("GH_ENTERPRISE_TOKEN");
            std::env::remove_var("GITHUB_ENTERPRISE_TOKEN");
        }
    });
}

/// The stub. It answers `gh auth token --hostname <host>` from the host's own directory, a
/// `gh api --hostname <host> graphql --input -` call from `<host>/<OperationName>.json`, and a
/// `gh api --hostname <host> -X <METHOD> [--input -] <path>` call from
/// `<host>/rest/<METHOD><path>.json`, with every call appended to `<host>/calls.log`.
const STUB: &str = r#"#!/bin/sh
root="$(dirname "$0")/replies"
all="$*"

if [ "$1" = "auth" ] && [ "$2" = "token" ]; then
  host="$4"
  if [ -f "$root/$host/no-credential" ]; then
    echo "no oauth token found for $host" >&2
    exit 1
  fi
  echo "stub-token-$host"
  exit 0
fi

# Every other call is `api --hostname <host> ...`.
host="$3"
dir="$root/$host"
mkdir -p "$dir/rest"
shift 3

if [ "$1" = "graphql" ]; then
  body="$(cat)"
  printf 'GRAPHQL\t%s\t%s\n' "$all" "$body" >> "$dir/calls.log"
  operation="$(printf '%s' "$body" | grep -o -E '(query|mutation) [A-Za-z]+' | head -1 | cut -d' ' -f2)"
  if [ -f "$dir/$operation.json" ]; then
    cat "$dir/$operation.json"
    exit 0
  fi
  printf '{"errors":[{"message":"the stub has no reply for %s"}]}\n' "$operation"
  exit 1
fi

method="GET"
if [ "$1" = "-X" ]; then
  method="$2"
  shift 2
fi
body=""
if [ "$1" = "--input" ]; then
  shift 2
  body="$(cat)"
fi
path="$1"
printf '%s\t%s\t%s\t%s\n' "$method" "$path" "$all" "$body" >> "$dir/calls.log"
key="$(printf '%s' "$method$path" | tr '/?=&' '____')"
if [ -f "$dir/rest/$key.json" ]; then
  cat "$dir/rest/$key.json"
  exit 0
fi
echo "{}"
exit 0
"#;

static HOSTS: AtomicU32 = AtomicU32::new(0);

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    host: String,
    ctx: ServiceContext,
}

impl Fixture {
    fn new() -> Self {
        Self::with_scopes(&ALL_SCOPES)
    }

    fn with_scopes(scopes: &[&str]) -> Self {
        install_stub();
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().canonicalize().expect("canonical temp dir");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        // A `.ghe.com` host reads as GitHub Enterprise, so the family treats it as a GitHub host
        // while each test still gets a host of its own.
        let host = format!("h{}.ghe.com", HOSTS.fetch_add(1, Ordering::Relaxed));
        std::fs::create_dir_all(stub_root().join("replies").join(&host).join("rest"))
            .expect("reply dir");
        Self {
            ctx: ServiceContext {
                state_dir: root.join("state"),
                workspace_root: workspace,
                granted_scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            },
            host,
            root,
            _temp: temp,
        }
    }

    fn replies(&self) -> PathBuf {
        stub_root().join("replies").join(&self.host)
    }

    /// One GraphQL answer, keyed by the document's operation name.
    fn graphql(&self, operation: &str, data: Value) -> &Self {
        std::fs::write(
            self.replies().join(format!("{operation}.json")),
            json!({ "data": data }).to_string(),
        )
        .expect("write a reply");
        self
    }

    /// One GraphQL refusal, as the host's own `errors` array.
    fn graphql_errors(&self, operation: &str, errors: Value) -> &Self {
        std::fs::write(
            self.replies().join(format!("{operation}.json")),
            json!({ "data": Value::Null, "errors": errors }).to_string(),
        )
        .expect("write a refusal");
        self
    }

    /// One REST answer for a method and path.
    fn rest(&self, method: &str, path: &str, body: Value) -> &Self {
        let key: String = format!("{method}{path}")
            .chars()
            .map(|ch| if "/?=&".contains(ch) { '_' } else { ch })
            .collect();
        std::fs::write(
            self.replies().join("rest").join(format!("{key}.json")),
            body.to_string(),
        )
        .expect("write a REST reply");
        self
    }

    /// The host has no credential at all, as an uninstalled or signed-out `gh` leaves it.
    fn without_credential(&self) -> &Self {
        std::fs::write(self.replies().join("no-credential"), "").expect("write");
        self
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.replies().join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// One project in the family's own register, pointing at `owner/name` on this host.
    fn project(&self, id: &str, repository: &str) -> &Self {
        self.register(json!([{
            "id": id,
            "title": "T3 Code",
            "root": self.ctx.workspace_root.to_string_lossy(),
            "remoteUrl": format!("https://{}/{repository}.git", self.host),
        }]))
    }

    fn register(&self, projects: Value) -> &Self {
        let dir = self.ctx.state_dir.join("pull_requests");
        std::fs::create_dir_all(&dir).expect("state dir");
        std::fs::write(
            dir.join(pull_requests::REGISTER_FILE),
            json!({ "projects": projects }).to_string(),
        )
        .expect("write the register");
        self
    }

    fn reference(&self, number: u64) -> Value {
        json!({
            "projectId": "p1",
            "host": self.host,
            "repository": "octo/code",
            "number": number,
        })
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        pull_requests::dispatch(&self.ctx, tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is owned by the pull request family"))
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

    async fn stream(
        &self,
        tag: &str,
        payload: Value,
    ) -> (Vec<Value>, tokio::sync::mpsc::Receiver<Vec<Value>>) {
        match self.call(tag, payload).await {
            Dispatch::Stream { initial, updates } => (initial, updates),
            other => panic!(
                "{tag} did not stream: {}",
                match other {
                    Dispatch::Success(value) => value.to_string(),
                    Dispatch::Failure(error) => error.to_string(),
                    Dispatch::Stream { .. } => unreachable!(),
                }
            ),
        }
    }

    /// A repository on `main` with one commit and a local bare `origin`, inside the workspace.
    fn repo(&self, name: &str) -> PathBuf {
        let path = self.ctx.workspace_root.join(name);
        std::fs::create_dir_all(&path).expect("repo dir");
        git(&path, &["init", "-q", "-b", "main"]);
        std::fs::write(path.join("README.md"), "hello\n").expect("write");
        git(&path, &["add", "README.md"]);
        git(&path, &["commit", "-q", "-m", "Initial commit"]);
        let bare = self.root.join(format!("{name}.git"));
        std::fs::create_dir_all(&bare).expect("bare dir");
        git(&bare, &["init", "-q", "--bare"]);
        git(&path, &["remote", "add", "origin", &bare.to_string_lossy()]);
        git(&path, &["push", "-q", "-u", "origin", "main"]);
        path
    }

    /// The same, with `origin` named as a URL on this test's GitHub host, so the family routes
    /// there, while `insteadOf` sends every fetch and push to the local bare repository. The
    /// configured URL is what `git remote get-url` reports, so the host still reads as GitHub.
    fn github_repo(&self, name: &str, repository: &str) -> PathBuf {
        let path = self.repo(name);
        let bare = self.root.join(format!("{name}.git"));
        let url = format!("https://{}/{repository}.git", self.host);
        git(&path, &["remote", "set-url", "origin", &url]);
        git(
            &path,
            &[
                "config",
                &format!("url.{}.insteadOf", bare.to_string_lossy()),
                &url,
            ],
        );
        path
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The core read every detail test answers with, as `PullRequestCore` shapes it.
fn core(number: u64) -> Value {
    json!({
        "viewer": { "login": "octocat" },
        "repository": {
            "viewerPermission": "WRITE",
            "mergeCommitAllowed": true,
            "squashMergeAllowed": true,
            "rebaseMergeAllowed": false,
            "autoMergeAllowed": true,
            "pullRequest": {
                "id": "PR_1",
                "number": number,
                "title": "Add a thing",
                "body": "why",
                "url": format!("https://example.invalid/pull/{number}"),
                "author": { "login": "octocat", "name": "Octo Cat", "avatarUrl": "a" },
                "state": "OPEN",
                "isDraft": false,
                "mergeable": "MERGEABLE",
                "mergeStateStatus": "CLEAN",
                "headRefName": "work",
                "baseRefName": "main",
                "headRefOid": "0123456789abcdef0123456789abcdef01234567",
                "additions": 10,
                "deletions": 2,
                "changedFiles": 1,
                "createdAt": "2026-01-01T00:00:00Z",
                "updatedAt": "2026-01-02T00:00:00Z",
                "viewerDidAuthor": true,
                "viewerCanUpdate": true,
                "labels": { "nodes": [{ "name": "bug", "color": "ff0000" }] },
                "commits": {
                    "nodes": [{
                        "commit": {
                            "statusCheckRollup": {
                                "state": "SUCCESS",
                                "contexts": {
                                    "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                                    "nodes": [{
                                        "name": "build",
                                        "status": "COMPLETED",
                                        "conclusion": "SUCCESS",
                                        "completedAt": "2026-01-02T00:00:00Z",
                                        "workflowName": "ci",
                                    }],
                                },
                            },
                        },
                    }],
                },
            },
        },
    })
}

// ---------------------------------------------------------------- routing and permissions

#[tokio::test]
async fn another_familys_tags_are_passed_on() {
    let fixture = Fixture::new();
    for tag in [
        "issues.list",
        "vcs.listRefs",
        "pullRequests.unknown",
        "git.status",
    ] {
        assert!(
            pull_requests::dispatch(&fixture.ctx, tag, &json!({}))
                .await
                .is_none(),
            "{tag}"
        );
    }
}

#[tokio::test]
async fn each_method_requires_its_own_scope() {
    let fixture = Fixture::with_scopes(&[]);
    let cases = [
        ("pullRequests.list", READ),
        ("pullRequests.listStats", READ),
        ("pullRequests.filterOptions", READ),
        ("pullRequests.summary", READ),
        ("pullRequests.routing", READ),
        ("pullRequests.routingIdentity", READ),
        ("pullRequests.stack", READ),
        ("pullRequests.linkedThreads", READ),
        ("pullRequests.detail", READ),
        ("pullRequests.preview", READ),
        ("pullRequests.checks", READ),
        ("pullRequests.activity", READ),
        ("pullRequests.reviewGuide", READ),
        ("pullRequests.threadComments", READ),
        ("pullRequests.diffFileContents", READ),
        ("pullRequests.filesViewed", READ),
        ("pullRequests.changeBreakdown", READ),
        ("pullRequests.invalidate", READ),
        ("pullRequests.reportState", READ),
        ("pullRequests.subscribeRefreshes", READ),
        ("pullRequests.subscribeLinkedThreadRefreshes", READ),
        ("pullRequests.reviewerCandidates", READ),
        ("pullRequests.labelCandidates", READ),
        ("pullRequests.generateReviewGuide", OPERATE),
        ("pullRequests.setFilesViewed", WRITE),
        ("pullRequests.runAction", WRITE),
        ("pullRequests.update", WRITE),
        ("pullRequests.comment", WRITE),
        ("pullRequests.updateComment", WRITE),
        ("pullRequests.submitReview", WRITE),
        ("pullRequests.replyToThread", WRITE),
        ("pullRequests.setThreadResolution", WRITE),
        ("pullRequests.setReaction", WRITE),
        ("pullRequests.requestReviewers", WRITE),
        ("pullRequests.setLabels", WRITE),
        ("git.resolvePullRequest", READ),
        ("git.preparePullRequestThread", WRITE),
        ("git.runStackedAction", WRITE),
    ];
    assert_eq!(cases.len(), 38);
    for (tag, scope) in cases {
        let error = fixture.fail(tag, json!({})).await;
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{tag}");
        assert_eq!(error["requiredPermission"], scope, "{tag}");
    }
    // A read scope does not grant a write, and a write scope does not grant the model's method.
    let reader = Fixture::with_scopes(&[READ]);
    let error = reader.fail("pullRequests.comment", json!({})).await;
    assert_eq!(error["requiredPermission"], WRITE);
    let writer = Fixture::with_scopes(&[READ, WRITE]);
    let error = writer
        .fail("pullRequests.generateReviewGuide", json!({}))
        .await;
    assert_eq!(error["requiredPermission"], OPERATE);
}

#[tokio::test]
async fn a_payload_that_is_not_an_object_is_refused() {
    let fixture = Fixture::new();
    let error = fixture.fail("pullRequests.summary", json!("nope")).await;
    assert_eq!(error["_tag"], "PullRequestOperationError");
    assert_eq!(error["operation"], "summary");
}

#[tokio::test]
async fn a_reference_no_project_serves_is_refused() {
    let fixture = Fixture::new();
    let error = fixture
        .fail(
            "pullRequests.summary",
            json!({ "projectId": "p1", "repository": "octo/code", "number": 1 }),
        )
        .await;
    assert_eq!(error["_tag"], "PullRequestUnavailableError");
    assert_eq!(error["reason"], "provider-unsupported");
}

#[tokio::test]
async fn another_repository_in_the_named_project_is_refused() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code");
    let error = fixture
        .fail(
            "pullRequests.summary",
            json!({ "projectId": "p1", "repository": "octo/other", "number": 1 }),
        )
        .await;
    assert_eq!(error["_tag"], "PullRequestOperationError");
    assert_eq!(error["operation"], "resolveRepository");
}

#[tokio::test]
async fn a_host_with_no_github_driver_is_reported_as_unsupported() {
    let fixture = Fixture::new();
    // Driver choice by provider: GitLab has a driver of its own now, so a provider with none is
    // named here instead.
    fixture.register(json!([{
        "id": "p1",
        "provider": "azure-devops",
        "root": fixture.ctx.workspace_root.to_string_lossy(),
        "remoteUrl": "https://dev.azure.com/org/project/_git/code",
    }]));
    let error = fixture
        .fail(
            "pullRequests.summary",
            json!({
                "projectId": "p1",
                "host": "dev.azure.com",
                "repository": "org/project/_git/code",
                "number": 1,
            }),
        )
        .await;
    assert_eq!(error["_tag"], "PullRequestUnavailableError", "{error}");
    assert_eq!(error["reason"], "provider-unsupported");
}

#[tokio::test]
async fn a_host_with_no_credential_reports_the_original_requirement() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").without_credential();
    let error = fixture
        .fail("pullRequests.summary", fixture.reference(1))
        .await;
    assert_eq!(error["_tag"], "PullRequestUnavailableError");
    assert_eq!(error["reason"], "cli-unauthenticated");
    assert_eq!(error["provider"], "github");
    assert!(
        error["requirement"]
            .as_str()
            .unwrap_or_default()
            .contains("gh auth login"),
        "{error}"
    );
}

#[tokio::test]
async fn an_account_the_client_did_not_expect_stops_the_read() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "RoutingIdentityViewer",
        json!({ "viewer": { "databaseId": 7, "login": "octocat" } }),
    );
    let mut reference = fixture.reference(1);
    reference["expectedAccountId"] = json!("8");
    let error = fixture.fail("pullRequests.summary", reference).await;
    assert_eq!(error["operation"], "routeIdentity");
    let mut same = fixture.reference(1);
    same["expectedAccountId"] = json!("7");
    fixture.graphql(
        "PullRequestSummary",
        json!({ "repository": { "pullRequest": summary_node() } }),
    );
    let answer = fixture.ok("pullRequests.summary", same).await;
    assert_eq!(answer["number"], 1);
}

fn summary_node() -> Value {
    json!({
        "number": 1,
        "title": "Add a thing",
        "url": "https://example.invalid/pull/1",
        "author": { "login": "octocat", "name": Value::Null, "avatarUrl": Value::Null },
        "state": "OPEN",
        "isDraft": false,
        "mergeable": "MERGEABLE",
        "mergeStateStatus": "CLEAN",
        "headRefName": "work",
        "baseRefName": "main",
        "headRefOid": "abc",
        "additions": 3,
        "deletions": 1,
        "createdAt": "2026-01-01T00:00:00Z",
        "updatedAt": "2026-01-02T00:00:00Z",
        "labels": { "nodes": [] },
        "commits": { "nodes": [] },
    })
}

// ---------------------------------------------------------------- reads

#[tokio::test]
async fn the_routing_identity_names_the_signed_in_account() {
    let fixture = Fixture::new();
    fixture.graphql(
        "RoutingIdentityViewer",
        json!({ "viewer": { "databaseId": 42, "login": "octocat" } }),
    );
    let answer = fixture
        .ok(
            "pullRequests.routingIdentity",
            json!({ "host": fixture.host }),
        )
        .await;
    assert_eq!(answer["accountId"], "42");
    assert_eq!(answer["viewer"], "octocat");
    assert_eq!(answer["provider"], "github");
    assert_eq!(answer["host"], fixture.host);
}

#[tokio::test]
async fn routing_names_the_project_the_reference_resolved_to() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "RoutingIdentityViewer",
        json!({ "viewer": { "databaseId": 42, "login": "octocat" } }),
    );
    let answer = fixture
        .ok("pullRequests.routing", fixture.reference(4))
        .await;
    assert_eq!(answer["projectTitle"], "T3 Code");
    assert_eq!(answer["accountId"], "42");
    assert_eq!(
        answer["workspaceRoot"],
        json!(fixture.ctx.workspace_root.to_string_lossy())
    );
}

#[tokio::test]
async fn a_listing_maps_each_search_row_and_names_its_provider() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "RoutingIdentityViewer",
            json!({ "viewer": { "databaseId": 1, "login": "octocat" } }),
        )
        .graphql(
            "PullRequestSearch",
            json!({
                "search": {
                    "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vyc29y" },
                    "nodes": [{
                        "__typename": "PullRequest",
                        "number": 7,
                        "title": "Add a thing",
                        "url": "https://example.invalid/pull/7",
                        "author": { "login": "octocat", "name": Value::Null, "avatarUrl": Value::Null },
                        "state": "OPEN",
                        "isDraft": false,
                        "mergeable": "MERGEABLE",
                        "headRefName": "work",
                        "baseRefName": "main",
                        "additions": 4,
                        "deletions": 0,
                        "createdAt": "2026-01-01T00:00:00Z",
                        "updatedAt": "2026-01-02T00:00:00Z",
                        "repository": { "nameWithOwner": "Octo/Code" },
                        "reviewRequests": { "nodes": [{ "requestedReviewer": { "__typename": "User", "login": "octocat" } }] },
                        "labels": { "nodes": [{ "name": "bug", "color": "ff0000" }] },
                        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] },
                    }],
                },
            }),
        );
    let answer = fixture
        .ok("pullRequests.list", json!({ "state": "open" }))
        .await;
    assert_eq!(answer["entries"].as_array().map(Vec::len), Some(1));
    let entry = &answer["entries"][0];
    assert_eq!(entry["number"], 7);
    assert_eq!(entry["repository"], "octo/code");
    assert_eq!(entry["projectId"], "p1");
    assert_eq!(entry["viewerReviewRequested"], true);
    assert_eq!(entry["checksState"], "passing");
    assert_eq!(answer["viewers"][&fixture.host], "octocat");
    assert_eq!(answer["providers"][0]["kind"], "github");
    assert_eq!(answer["providers"][0]["configured"], true);
    assert_eq!(answer["truncated"], true);
    let key = format!("{} octo/code", fixture.host);
    assert_eq!(answer["nextCursors"][&key], "Y3Vyc29y");
    // The search the family sent carries the state and the repository, and nothing else.
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("is:pr is:open"), "{sent}");
    assert!(sent.contains("repo:octo/code"), "{sent}");
}

#[tokio::test]
async fn a_listing_reports_a_host_it_could_not_read_without_losing_the_rest() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").without_credential();
    let answer = fixture
        .ok("pullRequests.list", json!({ "state": "all" }))
        .await;
    assert_eq!(answer["entries"].as_array().map(Vec::len), Some(0));
    assert_eq!(answer["providers"][0]["configured"], false);
    assert!(
        answer["providers"][0]["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("gh auth login"),
        "{answer}"
    );
}

#[tokio::test]
async fn a_listing_filter_the_host_answered_loosely_is_rechecked() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "RoutingIdentityViewer",
            json!({ "viewer": { "databaseId": 1, "login": "octocat" } }),
        )
        .graphql(
            "PullRequestSearch",
            json!({
                "search": {
                    "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                    "nodes": [{
                        "__typename": "PullRequest",
                        "number": 7,
                        "title": "t",
                        "url": "u",
                        "author": { "login": "someone", "name": Value::Null, "avatarUrl": Value::Null },
                        "state": "OPEN",
                        "isDraft": false,
                        "headRefName": "work",
                        "baseRefName": "main",
                        "createdAt": "2026-01-01T00:00:00Z",
                        "updatedAt": "2026-01-02T00:00:00Z",
                        "repository": { "nameWithOwner": "octo/code" },
                        "labels": { "nodes": [] },
                    }],
                },
            }),
        );
    let answer = fixture
        .ok(
            "pullRequests.list",
            json!({ "state": "all", "filters": { "author": "octocat" } }),
        )
        .await;
    assert_eq!(answer["entries"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn the_line_counts_come_back_for_each_reference_that_resolves() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "PullRequestStats",
        json!({ "repository": { "pullRequest": { "additions": 12, "deletions": 3 } } }),
    );
    let answer = fixture
        .ok(
            "pullRequests.listStats",
            json!({ "references": [fixture.reference(7)] }),
        )
        .await;
    assert_eq!(answer["stats"][0]["additions"], 12);
    assert_eq!(answer["stats"][0]["deletions"], 3);
    assert_eq!(answer["stats"][0]["number"], 7);
}

#[tokio::test]
async fn the_detail_read_maps_permissions_checks_and_labels() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "RoutingIdentityViewer",
            json!({ "viewer": { "databaseId": 1, "login": "octocat" } }),
        )
        .graphql("PullRequestCore", core(9));
    let answer = fixture
        .ok("pullRequests.detail", fixture.reference(9))
        .await;
    assert_eq!(answer["number"], 9);
    assert_eq!(answer["provider"], "github");
    assert_eq!(answer["projectTitle"], "T3 Code");
    assert_eq!(answer["state"], "open");
    assert_eq!(answer["viewerPermissions"]["comment"], true);
    assert_eq!(answer["labels"][0]["name"], "bug");
    assert_eq!(answer["checks"][0]["status"], "success");
}

#[tokio::test]
async fn a_detail_read_of_a_change_request_the_host_lacks_is_a_not_found() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "RoutingIdentityViewer",
            json!({ "viewer": { "databaseId": 1, "login": "octocat" } }),
        )
        .graphql_errors(
            "PullRequestCore",
            json!([{ "type": "NOT_FOUND", "path": ["repository", "pullRequest"],
                     "message": "Could not resolve to a PullRequest" }]),
        );
    let error = fixture
        .fail("pullRequests.detail", fixture.reference(9))
        .await;
    assert_eq!(error["_tag"], "PullRequestOperationError");
    assert_eq!(error["reason"], "not-found");
}

#[tokio::test]
async fn the_preview_and_summary_reads_answer_their_own_shapes() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestPreview",
            json!({
                "repository": { "pullRequest": {
                    "number": 1,
                    "title": "t",
                    "url": "u",
                    "author": { "login": "octocat", "name": Value::Null, "avatarUrl": Value::Null },
                    "state": "MERGED",
                    "isDraft": false,
                    "createdAt": "2026-01-01T00:00:00Z",
                    "updatedAt": "2026-01-02T00:00:00Z",
                } },
            }),
        )
        .graphql(
            "PullRequestSummary",
            json!({ "repository": { "pullRequest": summary_node() } }),
        );
    let preview = fixture
        .ok("pullRequests.preview", fixture.reference(1))
        .await;
    assert_eq!(preview["state"], "merged");
    assert_eq!(preview["projectId"], "p1");
    let summary = fixture
        .ok("pullRequests.summary", fixture.reference(1))
        .await;
    assert_eq!(summary["state"], "open");
    assert_eq!(summary["mergeability"], "mergeable");
    assert!(summary["observedAt"].as_f64().unwrap_or(0.0) > 0.0);
}

#[tokio::test]
async fn the_checks_read_rolls_the_contexts_up() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "PullRequestCheckContexts",
        json!({
            "repository": { "pullRequest": {
                "number": 1,
                "state": "OPEN",
                "headRefOid": "abc",
                "commits": { "nodes": [{ "commit": { "statusCheckRollup": {
                    "state": "FAILURE",
                    "contexts": {
                        "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                        "nodes": [
                            { "name": "build", "status": "COMPLETED", "conclusion": "FAILURE",
                              "completedAt": "2026-01-02T00:00:00Z", "workflowName": "ci" },
                            { "context": "legacy", "state": "SUCCESS",
                              "createdAt": "2026-01-02T00:00:00Z" },
                        ],
                    },
                } } }] },
            } },
        }),
    );
    let answer = fixture
        .ok("pullRequests.checks", fixture.reference(1))
        .await;
    // `PullRequestChecks.state` is the change request's own state; each context carries its own.
    assert_eq!(answer["state"], "open");
    let checks = answer["checks"].as_array().expect("checks");
    let status = |name: &str| {
        checks
            .iter()
            .find(|check| check["name"] == name)
            .unwrap_or_else(|| panic!("{name} is missing from {answer}"))["status"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(status("build"), "failure");
    assert_eq!(status("legacy"), "success");
}

#[tokio::test]
async fn the_activity_read_gathers_comments_threads_and_commits() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestActivity",
            json!({
                "repository": { "pullRequest": {
                    "author": { "login": "octocat", "name": Value::Null, "avatarUrl": Value::Null },
                    "comments": {
                        "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                        "nodes": [{ "id": "c1", "body": "hello", "createdAt": "2026-01-01T00:00:00Z",
                                    "author": { "login": "octocat", "name": Value::Null, "avatarUrl": Value::Null } }],
                    },
                    "reviews": {
                        "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                        "nodes": [{ "id": "r1", "state": "APPROVED", "body": "",
                                    "submittedAt": "2026-01-02T00:00:00Z",
                                    "author": { "login": "other", "name": Value::Null, "avatarUrl": Value::Null } }],
                    },
                    "commits": {
                        "nodes": [{ "commit": {
                            "oid": "0123456789abcdef", "messageHeadline": "fix: it",
                            "committedDate": "2026-01-01T00:00:00Z",
                            "author": { "name": "Octo", "user": { "login": "octocat" } },
                        } }],
                    },
                } },
            }),
        )
        .graphql(
            "ReviewThreads",
            json!({
                "viewer": { "login": "octocat" },
                "repository": { "pullRequest": {
                    "viewerDidAuthor": true,
                    "viewerCanUpdate": true,
                    "reactionGroups": [],
                    "reviewRequests": { "nodes": [{ "requestedReviewer": { "__typename": "User", "login": "other", "name": Value::Null, "avatarUrl": Value::Null } }] },
                    "latestReviews": { "nodes": [] },
                    "reviewThreads": {
                        "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                        "nodes": [{
                            "id": "t1",
                            "path": "src/main.rs",
                            "line": 4,
                            "diffSide": "RIGHT",
                            "isResolved": false,
                            "isOutdated": false,
                            "comments": {
                                "totalCount": 1,
                                "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                                "nodes": [{ "id": "tc1", "body": "look", "createdAt": "2026-01-01T00:00:00Z",
                                            "author": { "login": "other", "name": Value::Null, "avatarUrl": Value::Null } }],
                            },
                        }],
                    },
                } },
            }),
        );
    let answer = fixture
        .ok("pullRequests.activity", fixture.reference(1))
        .await;
    assert_eq!(answer["author"]["login"], "octocat");
    assert_eq!(answer["commentCount"], 2);
    assert_eq!(answer["reviewThreads"][0]["path"], "src/main.rs");
    assert_eq!(answer["reviewThreads"][0]["comments"][0]["body"], "look");
    assert_eq!(answer["commits"][0]["messageHeadline"], "fix: it");
    assert_eq!(answer["reviewers"][0]["login"], "other");
}

#[tokio::test]
async fn a_review_thread_from_another_change_request_is_refused() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "ReviewThreadComments",
        json!({
            "viewer": { "login": "octocat" },
            "repository": { "pullRequest": { "id": "PR_1" } },
            "node": {
                "pullRequest": { "id": "PR_OTHER" },
                "comments": { "pageInfo": { "hasNextPage": false, "endCursor": Value::Null }, "nodes": [] },
            },
        }),
    );
    let mut payload = fixture.reference(1);
    payload["threadId"] = json!("t1");
    payload["cursor"] = json!("c1");
    let error = fixture.fail("pullRequests.threadComments", payload).await;
    assert_eq!(error["operation"], "threadComments");
    assert_eq!(error["reason"], "not-found");
}

#[tokio::test]
async fn a_review_threads_own_comments_come_back_with_the_hidden_ones_counted() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "ReviewThreadComments",
        json!({
            "viewer": { "login": "octocat" },
            "repository": { "pullRequest": { "id": "PR_1" } },
            "node": {
                "pullRequest": { "id": "PR_1" },
                "comments": {
                    "pageInfo": { "hasNextPage": true, "endCursor": "next" },
                    "nodes": [
                        { "id": "a", "body": "shown", "createdAt": "2026-01-01T00:00:00Z" },
                        { "id": "b", "body": "spam", "createdAt": "2026-01-01T00:00:00Z", "isMinimized": true },
                    ],
                },
            },
        }),
    );
    let mut payload = fixture.reference(1);
    payload["threadId"] = json!("t1");
    payload["cursor"] = json!("c1");
    let answer = fixture.ok("pullRequests.threadComments", payload).await;
    assert_eq!(answer["comments"].as_array().map(Vec::len), Some(1));
    assert_eq!(answer["hiddenCount"], 1);
    assert_eq!(answer["nextCursor"], "next");
}

#[tokio::test]
async fn the_change_breakdown_sorts_each_file_into_its_kind() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "PullRequestFileStats",
        json!({
            "repository": { "pullRequest": { "files": {
                "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                "nodes": [
                    { "path": "src/main.rs", "additions": 10, "deletions": 1 },
                    { "path": "src/main.test.rs", "additions": 4, "deletions": 0 },
                    { "path": "README.md", "additions": 2, "deletions": 0 },
                ],
            } } },
        }),
    );
    let answer = fixture
        .ok("pullRequests.changeBreakdown", fixture.reference(1))
        .await;
    assert_eq!(answer["code"]["additions"], 10);
    assert_eq!(answer["tests"]["additions"], 4);
    assert_eq!(answer["docs"]["additions"], 2);
}

#[tokio::test]
async fn the_viewed_files_come_back_with_their_marks() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "PullRequestFilesViewed",
        json!({
            "repository": { "pullRequest": { "files": {
                "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                "nodes": [
                    { "path": "a.rs", "viewerViewedState": "VIEWED" },
                    { "path": "b.rs", "viewerViewedState": "UNVIEWED" },
                    { "path": "c.rs", "viewerViewedState": "DISMISSED" },
                ],
            } } },
        }),
    );
    let answer = fixture
        .ok("pullRequests.filesViewed", fixture.reference(1))
        .await;
    assert_eq!(answer["files"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        answer["files"][0],
        json!({ "path": "a.rs", "state": "viewed" })
    );
    assert_eq!(answer["truncated"], false);
}

#[tokio::test]
async fn a_host_with_no_stacks_answers_no_stack_rather_than_failing() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql_errors(
        "PullRequestStackRead",
        json!([{ "message": "Field 'stack' doesn't exist on type 'PullRequest'" }]),
    );
    let answer = fixture.ok("pullRequests.stack", fixture.reference(1)).await;
    assert_eq!(answer, Value::Null);
}

#[tokio::test]
async fn a_stack_comes_back_with_a_layer_for_each_change_request() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "PullRequestStackRead",
        json!({
            "repository": { "pullRequest": {
                "url": "https://example.invalid/pull/1",
                "stack": {
                    "id": "S_1",
                    "number": 1,
                    "baseRefName": "main",
                    "pullRequests": { "nodes": [
                        { "number": 1, "title": "first", "isDraft": false, "state": "OPEN",
                          "headRefName": "a", "headRefOid": "aa" },
                        { "number": 2, "title": "second", "isDraft": true, "state": "OPEN",
                          "headRefName": "b", "headRefOid": "bb" },
                    ] },
                },
            } },
        }),
    );
    let answer = fixture.ok("pullRequests.stack", fixture.reference(1)).await;
    assert_eq!(answer["layers"].as_array().map(Vec::len), Some(2));
    assert_eq!(answer["layers"][1]["headBranch"], "b");
    assert_eq!(answer["base"], "main");
}

#[tokio::test]
async fn the_reviewer_candidates_mark_who_is_already_asked_and_leave_out_the_author() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "ReviewerCandidates",
        json!({
            "repository": {
                "pullRequest": {
                    "author": { "login": "octocat" },
                    "reviewRequests": { "nodes": [
                        { "requestedReviewer": { "__typename": "User", "login": "asked",
                                                 "name": Value::Null, "avatarUrl": Value::Null } },
                    ] },
                },
                "assignableUsers": {
                    "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                    "nodes": [
                        { "login": "octocat", "name": Value::Null, "avatarUrl": Value::Null },
                        { "login": "asked", "name": Value::Null, "avatarUrl": Value::Null },
                        { "login": "free", "name": Value::Null, "avatarUrl": Value::Null },
                    ],
                },
            },
        }),
    );
    let answer = fixture
        .ok("pullRequests.reviewerCandidates", fixture.reference(1))
        .await;
    let ids: Vec<&str> = answer["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .map(|one| one["id"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(ids, vec!["asked", "free"]);
    assert_eq!(answer["candidates"][0]["isRequested"], true);
    assert_eq!(answer["candidates"][1]["isRequested"], false);
}

#[tokio::test]
async fn an_applied_label_the_repository_page_omits_stays_removable() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "LabelCandidates",
        json!({
            "repository": {
                "pullRequest": { "labels": { "nodes": [{ "name": "gone" }, { "name": "bug" }] } },
                "labels": {
                    "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                    "nodes": [{ "name": "bug", "color": "ff0000", "description": "a bug" }],
                },
            },
        }),
    );
    let answer = fixture
        .ok("pullRequests.labelCandidates", fixture.reference(1))
        .await;
    assert_eq!(answer["candidates"][0]["name"], "gone");
    assert_eq!(answer["candidates"][0]["isApplied"], true);
    assert_eq!(answer["candidates"][1]["name"], "bug");
    assert_eq!(answer["candidates"][1]["isApplied"], true);
}

#[tokio::test]
async fn the_filter_options_answer_each_kind_the_page_asks_for() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "RepositoryLabels",
            json!({
                "repository": { "labels": {
                    "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                    "nodes": [{ "name": "bug", "color": "ff0000" }],
                } },
            }),
        )
        .graphql(
            "RepositoryAuthors",
            json!({
                "repository": { "mentionableUsers": {
                    "pageInfo": { "hasNextPage": true, "endCursor": "more" },
                    "nodes": [{ "login": "octocat", "name": Value::Null, "avatarUrl": Value::Null }],
                } },
            }),
        );
    let labels = fixture
        .ok(
            "pullRequests.filterOptions",
            json!({ "kind": "labels", "projectIds": ["p1"] }),
        )
        .await;
    assert_eq!(labels["labels"][0]["name"], "bug");
    assert_eq!(labels["truncated"], false);
    let authors = fixture
        .ok(
            "pullRequests.filterOptions",
            json!({ "kind": "authors", "projectIds": ["p1"] }),
        )
        .await;
    assert_eq!(authors["authors"][0]["login"], "octocat");
    assert_eq!(authors["truncated"], true);
}

#[tokio::test]
async fn a_file_outside_the_change_request_is_never_read() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").rest(
        "GET",
        "repos/octo/code/pulls/1/files?per_page=100&page=1",
        json!([{ "filename": "src/main.rs" }]),
    );
    let mut payload = fixture.reference(1);
    payload["changeType"] = json!("change");
    payload["oldPath"] = json!("secrets/.env");
    payload["newPath"] = json!("secrets/.env");
    let error = fixture.fail("pullRequests.diffFileContents", payload).await;
    assert_eq!(error["operation"], "diffFileContents");
    assert_eq!(error["reason"], "not-found");
}

#[tokio::test]
async fn both_sides_of_a_changed_file_come_back_decoded() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .rest(
            "GET",
            "repos/octo/code/pulls/1/files?per_page=100&page=1",
            json!([{ "filename": "src/main.rs" }]),
        )
        .rest(
            "GET",
            "repos/octo/code/pulls/1",
            json!({ "base": { "sha": "base1" }, "head": { "sha": "head1" } }),
        )
        .rest(
            "GET",
            "repos/octo/code/contents/src/main.rs?ref=base1",
            json!({ "content": "b2xkCg==\n" }),
        )
        .rest(
            "GET",
            "repos/octo/code/contents/src/main.rs?ref=head1",
            json!({ "content": "bmV3Cg==" }),
        );
    let mut payload = fixture.reference(1);
    payload["changeType"] = json!("change");
    payload["oldPath"] = json!("src/main.rs");
    payload["newPath"] = json!("src/main.rs");
    let answer = fixture.ok("pullRequests.diffFileContents", payload).await;
    assert_eq!(answer["oldContents"], "old\n");
    assert_eq!(answer["newContents"], "new\n");
}

// ---------------------------------------------------------------- the recorded gaps

#[tokio::test]
async fn a_review_guide_is_absent_but_names_the_head_it_would_be_for() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "PullRequestHeadSha",
        json!({ "repository": { "pullRequest": { "headRefOid": "abc123" } } }),
    );
    let answer = fixture
        .ok("pullRequests.reviewGuide", fixture.reference(1))
        .await;
    assert_eq!(answer["guide"], Value::Null);
    assert_eq!(answer["run"], Value::Null);
    assert_eq!(answer["currentHeadSha"], "abc123");
}

#[tokio::test]
async fn writing_a_review_guide_is_refused_with_a_typed_error() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code");
    let error = fixture
        .fail("pullRequests.generateReviewGuide", fixture.reference(1))
        .await;
    assert_eq!(error["_tag"], "PullRequestOperationError");
    assert_eq!(error["operation"], "reviewGuide");
    assert!(
        error["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("text generation model"),
        "{error}"
    );
}

#[tokio::test]
async fn no_change_request_has_a_linked_thread_here() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code");
    let answer = fixture
        .ok("pullRequests.linkedThreads", fixture.reference(1))
        .await;
    assert_eq!(answer, json!({ "threads": [] }));
}

#[tokio::test]
async fn a_stack_wide_action_is_refused_rather_than_run_on_one_layer() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code");
    let mut payload = fixture.reference(1);
    payload["action"] = json!("merge");
    payload["stackNumber"] = json!(1);
    let error = fixture.fail("pullRequests.runAction", payload).await;
    assert!(
        error["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("Stack-wide"),
        "{error}"
    );
}

// ---------------------------------------------------------------- writes

#[tokio::test]
async fn a_comment_is_posted_on_the_change_request_itself() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestNodeId",
            json!({ "repository": { "pullRequest": { "id": "PR_1" } } }),
        )
        .graphql(
            "AddComment",
            json!({ "addComment": { "clientMutationId": "1" } }),
        );
    let mut payload = fixture.reference(1);
    payload["body"] = json!("looks good");
    assert_eq!(
        fixture.ok("pullRequests.comment", payload).await,
        Value::Null
    );
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("looks good"), "{sent}");
    assert!(sent.contains("PR_1"), "{sent}");
}

#[tokio::test]
async fn an_empty_comment_body_is_refused_before_anything_is_sent() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code");
    let mut payload = fixture.reference(1);
    payload["body"] = json!("");
    let error = fixture.fail("pullRequests.comment", payload).await;
    assert_eq!(error["operation"], "commentOnPullRequest");
    assert!(fixture.calls().is_empty(), "nothing should have been sent");
}

#[tokio::test]
async fn editing_a_comment_from_another_change_request_is_refused() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "PullRequestSubject",
        json!({
            "repository": { "pullRequest": { "id": "PR_1" } },
            "node": { "__typename": "IssueComment", "id": "IC_1",
                      "pullRequest": { "id": "PR_OTHER" } },
        }),
    );
    let mut payload = fixture.reference(1);
    payload["commentId"] = json!("IC_1");
    payload["kind"] = json!("issue-comment");
    payload["body"] = json!("edited");
    let error = fixture.fail("pullRequests.updateComment", payload).await;
    assert_eq!(error["operation"], "updateComment");
    let sent = fixture.calls().join("\n");
    assert!(!sent.contains("UpdateIssueComment"), "{sent}");
}

#[tokio::test]
async fn editing_a_comment_of_this_change_request_sends_the_matching_mutation() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestSubject",
            json!({
                "repository": { "pullRequest": { "id": "PR_1" } },
                "node": { "__typename": "PullRequestReviewComment", "id": "RC_1",
                          "reviewCommentPullRequest": { "id": "PR_1" } },
            }),
        )
        .graphql(
            "UpdateReviewComment",
            json!({ "updatePullRequestReviewComment": { "pullRequestReviewComment": { "id": "RC_1" } } }),
        );
    let mut payload = fixture.reference(1);
    payload["commentId"] = json!("RC_1");
    payload["kind"] = json!("review-comment");
    payload["body"] = json!("edited");
    fixture.ok("pullRequests.updateComment", payload).await;
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("UpdateReviewComment"), "{sent}");
}

#[tokio::test]
async fn a_reaction_with_no_subject_goes_on_the_change_request() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestNodeId",
            json!({ "repository": { "pullRequest": { "id": "PR_1" } } }),
        )
        .graphql(
            "AddReaction",
            json!({ "addReaction": { "reaction": { "content": "THUMBS_UP" } } }),
        );
    let mut payload = fixture.reference(1);
    payload["content"] = json!("thumbs-up");
    payload["reacted"] = json!(true);
    fixture.ok("pullRequests.setReaction", payload).await;
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("THUMBS_UP"), "{sent}");
    assert!(sent.contains("AddReaction"), "{sent}");
}

#[tokio::test]
async fn resolving_a_thread_of_this_change_request_sends_the_resolve_mutation() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestSubject",
            json!({
                "repository": { "pullRequest": { "id": "PR_1" } },
                "node": { "__typename": "PullRequestReviewThread", "id": "T_1",
                          "threadPullRequest": { "id": "PR_1" } },
            }),
        )
        .graphql(
            "ResolveReviewThread",
            json!({ "resolveReviewThread": { "thread": { "isResolved": true } } }),
        );
    let mut payload = fixture.reference(1);
    payload["threadId"] = json!("T_1");
    payload["resolved"] = json!(true);
    fixture
        .ok("pullRequests.setThreadResolution", payload)
        .await;
    assert!(
        fixture.calls().join("\n").contains("ResolveReviewThread"),
        "{:?}",
        fixture.calls()
    );
}

#[tokio::test]
async fn a_thread_reply_needs_the_thread_to_be_on_this_change_request() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestSubject",
            json!({
                "repository": { "pullRequest": { "id": "PR_1" } },
                "node": { "__typename": "PullRequestReviewThread", "id": "T_1",
                          "threadPullRequest": { "id": "PR_1" } },
            }),
        )
        .graphql(
            "AddReviewThreadReply",
            json!({ "addPullRequestReviewThreadReply": { "comment": { "id": "C_1" } } }),
        );
    let mut payload = fixture.reference(1);
    payload["threadId"] = json!("T_1");
    payload["body"] = json!("done");
    fixture.ok("pullRequests.replyToThread", payload).await;
    assert!(fixture.calls().join("\n").contains("AddReviewThreadReply"));
}

#[tokio::test]
async fn each_viewed_file_is_marked_in_the_order_the_payload_lists_it() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestNodeId",
            json!({ "repository": { "pullRequest": { "id": "PR_1" } } }),
        )
        .graphql(
            "SetFileViewed",
            json!({ "markFileAsViewed": { "clientMutationId": "1" } }),
        );
    let mut payload = fixture.reference(1);
    payload["files"] = json!([
        { "path": "a.rs", "viewed": true, "revision": "abc" },
        { "path": "b.rs", "viewed": false },
    ]);
    fixture.ok("pullRequests.setFilesViewed", payload).await;
    let sent: Vec<String> = fixture
        .calls()
        .into_iter()
        .filter(|line| line.contains("SetFileViewed"))
        .collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(
        sent[0].contains("\"path\":\"a.rs\"") && sent[0].contains("\"viewed\":true"),
        "{sent:?}"
    );
    assert!(
        sent[1].contains("\"path\":\"b.rs\"") && sent[1].contains("\"viewed\":false"),
        "{sent:?}"
    );
}

#[tokio::test]
async fn reviewers_are_requested_as_users_and_teams_apart() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code");
    let mut payload = fixture.reference(1);
    payload["reviewers"] = json!([
        { "id": "octocat", "kind": "user" },
        { "id": "reviewers", "kind": "team" },
    ]);
    payload["requested"] = json!(true);
    fixture.ok("pullRequests.requestReviewers", payload).await;
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("requested_reviewers"), "{sent}");
    assert!(sent.contains("-X POST"), "{sent}");
    assert!(sent.contains("\"reviewers\":[\"octocat\"]"), "{sent}");
    assert!(
        sent.contains("\"team_reviewers\":[\"reviewers\"]"),
        "{sent}"
    );
}

#[tokio::test]
async fn labels_are_added_in_one_call_and_removed_one_at_a_time() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code");
    let mut add = fixture.reference(1);
    add["labels"] = json!(["bug", "needs triage"]);
    add["applied"] = json!(true);
    fixture.ok("pullRequests.setLabels", add).await;
    let mut remove = fixture.reference(1);
    remove["labels"] = json!(["bug", "needs triage"]);
    remove["applied"] = json!(false);
    fixture.ok("pullRequests.setLabels", remove).await;
    let calls = fixture.calls();
    let posts: Vec<&String> = calls.iter().filter(|line| line.contains("POST")).collect();
    let deletes: Vec<&String> = calls
        .iter()
        .filter(|line| line.contains("DELETE"))
        .collect();
    assert_eq!(posts.len(), 1, "{calls:?}");
    assert_eq!(deletes.len(), 2, "{calls:?}");
    assert!(
        deletes.iter().any(|line| line.contains("needs%20triage")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn a_review_is_submitted_with_each_comment_on_its_own_line_and_side() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code");
    let mut payload = fixture.reference(1);
    payload["verdict"] = json!("request-changes");
    payload["body"] = json!("some notes");
    payload["expectedHeadSha"] = json!("head1");
    payload["comments"] = json!([
        { "path": "a.rs", "position": { "kind": "added", "newLine": 12 }, "body": "here" },
        {
            "path": "b.rs",
            "position": { "kind": "context", "oldLine": 3, "newLine": 9, "side": "left" },
            "startPosition": { "kind": "context", "oldLine": 1, "newLine": 7, "side": "left" },
            "body": "range",
        },
    ]);
    fixture.ok("pullRequests.submitReview", payload).await;
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("\"event\":\"REQUEST_CHANGES\""), "{sent}");
    assert!(sent.contains("\"commit_id\":\"head1\""), "{sent}");
    assert!(sent.contains("\"line\":12"), "{sent}");
    assert!(sent.contains("\"side\":\"RIGHT\""), "{sent}");
    assert!(sent.contains("\"start_line\":1"), "{sent}");
    assert!(sent.contains("\"start_side\":\"LEFT\""), "{sent}");
}

#[tokio::test]
async fn marking_a_change_request_ready_reports_its_new_summary_when_asked() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestNodeId",
            json!({ "repository": { "pullRequest": { "id": "PR_1" } } }),
        )
        .graphql(
            "MarkPullRequestReadyForReview",
            json!({
                "markPullRequestReadyForReview": { "pullRequest": {
                    "number": 1,
                    "title": "t",
                    "url": "u",
                    "headRefName": "work",
                    "baseRefName": "main",
                    "state": "OPEN",
                    "isDraft": false,
                    "updatedAt": "2026-01-02T00:00:00Z",
                    "headRefOid": "abc",
                    "author": { "login": "octocat" },
                } },
            }),
        );
    let mut payload = fixture.reference(1);
    payload["action"] = json!("ready");
    payload["replyWithSummary"] = json!(true);
    let answer = fixture.ok("pullRequests.runAction", payload).await;
    assert_eq!(answer["isDraft"], false);
    assert_eq!(answer["number"], 1);
    // Without the opt-in the original answers nothing, because an older client rejects a summary.
    let mut quiet = fixture.reference(1);
    quiet["action"] = json!("ready");
    assert_eq!(
        fixture.ok("pullRequests.runAction", quiet).await,
        Value::Null
    );
}

#[tokio::test]
async fn a_merge_arms_auto_merge_only_when_the_host_is_not_ready_to_merge() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestActionState",
            json!({
                "repository": { "pullRequest": {
                    "id": "PR_1",
                    "headRefOid": "abc",
                    "isMergeQueueEnabled": false,
                    "mergeStateStatus": "BLOCKED",
                    "baseRef": { "compare": { "behindBy": 2 } },
                } },
            }),
        )
        .graphql(
            "EnablePullRequestAutoMerge",
            json!({ "enablePullRequestAutoMerge": { "pullRequest": Value::Null } }),
        )
        .graphql(
            "MergePullRequest",
            json!({ "mergePullRequest": { "pullRequest": Value::Null } }),
        );
    let mut arming = fixture.reference(1);
    arming["action"] = json!("enable-auto-merge");
    arming["mergeMethod"] = json!("squash");
    fixture.ok("pullRequests.runAction", arming).await;
    let mut merging = fixture.reference(1);
    merging["action"] = json!("merge");
    fixture.ok("pullRequests.runAction", merging).await;
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("EnablePullRequestAutoMerge"), "{sent}");
    assert!(sent.contains("MergePullRequest"), "{sent}");
    assert!(sent.contains("SQUASH"), "{sent}");
}

#[tokio::test]
async fn updating_a_branch_that_is_already_current_sends_no_mutation() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "PullRequestActionState",
        json!({
            "repository": { "pullRequest": {
                "id": "PR_1",
                "headRefOid": "abc",
                "isMergeQueueEnabled": false,
                "mergeStateStatus": "CLEAN",
                "baseRef": { "compare": { "behindBy": 0 } },
            } },
        }),
    );
    let mut payload = fixture.reference(1);
    payload["action"] = json!("update-branch");
    assert_eq!(
        fixture.ok("pullRequests.runAction", payload).await,
        Value::Null
    );
    let sent = fixture.calls().join("\n");
    assert!(!sent.contains("UpdatePullRequestBranch"), "{sent}");
}

#[tokio::test]
async fn an_open_change_requests_branch_is_never_deleted() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql(
        "PullRequestBranchToDelete",
        json!({
            "repository": { "pullRequest": {
                "state": "OPEN",
                "headRefName": "work",
                "baseRefName": "main",
                "headRefOid": "abc",
                "headRepository": { "id": "R_1" },
            } },
        }),
    );
    let mut payload = fixture.reference(1);
    payload["action"] = json!("delete-branch");
    let error = fixture.fail("pullRequests.runAction", payload).await;
    assert_eq!(error["operation"], "deletePullRequestBranch");
    assert!(
        error["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("still open"),
        "{error}"
    );
}

#[tokio::test]
async fn a_merged_branch_that_moved_on_is_never_deleted() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestBranchToDelete",
            json!({
                "repository": { "pullRequest": {
                    "state": "MERGED",
                    "headRefName": "work",
                    "baseRefName": "main",
                    "headRefOid": "abc",
                    "headRepository": { "id": "R_1" },
                } },
            }),
        )
        .graphql(
            "PullRequestSourceBranch",
            json!({
                "node": {
                    "__typename": "Repository",
                    "defaultBranchRef": { "name": "main" },
                    "ref": { "target": { "oid": "moved" } },
                },
            }),
        );
    let mut payload = fixture.reference(1);
    payload["action"] = json!("delete-branch");
    let error = fixture.fail("pullRequests.runAction", payload).await;
    assert!(
        error["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("moved on"),
        "{error}"
    );
}

#[tokio::test]
async fn a_merged_branch_still_at_its_head_is_deleted() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestBranchToDelete",
            json!({
                "repository": { "pullRequest": {
                    "state": "MERGED",
                    "headRefName": "work",
                    "baseRefName": "main",
                    "headRefOid": "abc",
                    "headRepository": { "id": "R_1" },
                } },
            }),
        )
        .graphql(
            "PullRequestSourceBranch",
            json!({
                "node": {
                    "__typename": "Repository",
                    "defaultBranchRef": { "name": "main" },
                    "ref": { "target": { "oid": "abc" } },
                },
            }),
        )
        .graphql(
            "DeletePullRequestBranch",
            json!({ "updateRefs": { "clientMutationId": "1" } }),
        );
    let mut payload = fixture.reference(1);
    payload["action"] = json!("delete-branch");
    assert_eq!(
        fixture.ok("pullRequests.runAction", payload).await,
        Value::Null
    );
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("DeletePullRequestBranch"), "{sent}");
    assert!(
        sent.contains("0000000000000000000000000000000000000000"),
        "{sent}"
    );
}

#[tokio::test]
async fn only_the_workflow_runs_on_this_change_requests_head_are_approved() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .rest(
            "GET",
            "repos/octo/code/pulls/1",
            json!({
                "head": { "sha": "abc", "ref": "work", "repo": { "owner": { "login": "Octo" } } },
            }),
        )
        .rest(
            "GET",
            "repos/octo/code/actions/runs?status=action_required&per_page=100",
            json!({
                "workflow_runs": [
                    { "id": 11, "head_sha": "abc", "head_branch": "work",
                      "head_repository": { "owner": { "login": "octo" } } },
                    { "id": 22, "head_sha": "other", "head_branch": "work",
                      "head_repository": { "owner": { "login": "octo" } } },
                ],
            }),
        );
    let mut payload = fixture.reference(1);
    payload["action"] = json!("approve-workflows");
    fixture.ok("pullRequests.runAction", payload).await;
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("runs/11/approve"), "{sent}");
    assert!(!sent.contains("runs/22/approve"), "{sent}");
}

#[tokio::test]
async fn the_title_and_body_are_updated_in_one_mutation() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestNodeId",
            json!({ "repository": { "pullRequest": { "id": "PR_1" } } }),
        )
        .graphql(
            "UpdatePullRequest",
            json!({ "updatePullRequest": { "pullRequest": { "id": "PR_1" } } }),
        );
    let mut payload = fixture.reference(1);
    payload["title"] = json!("  A better title  ");
    payload["body"] = json!("");
    fixture.ok("pullRequests.update", payload).await;
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("A better title"), "{sent}");
    assert!(
        !sent.contains("  A better title  "),
        "the title should be trimmed: {sent}"
    );
}

// ---------------------------------------------------------------- streams and local state

#[tokio::test]
async fn a_fresh_subscription_sends_nothing_until_something_changes() {
    let fixture = Fixture::new();
    let (initial, mut updates) = fixture
        .stream("pullRequests.subscribeRefreshes", json!({}))
        .await;
    assert!(initial.is_empty());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), updates.recv())
            .await
            .is_err(),
        "a quiet family wakes nobody"
    );
    fixture.ok("pullRequests.invalidate", json!({})).await;
    let batch = tokio::time::timeout(Duration::from_secs(2), updates.recv())
        .await
        .expect("a revision arrives")
        .expect("the sender stays open");
    assert!(batch[0].as_u64().unwrap_or(0) > 0, "{batch:?}");
}

#[tokio::test]
async fn a_write_wakes_the_readers_of_every_connection() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "PullRequestNodeId",
            json!({ "repository": { "pullRequest": { "id": "PR_1" } } }),
        )
        .graphql(
            "AddComment",
            json!({ "addComment": { "clientMutationId": "1" } }),
        );
    let (_, mut updates) = fixture
        .stream("pullRequests.subscribeRefreshes", json!({}))
        .await;
    let mut payload = fixture.reference(1);
    payload["body"] = json!("hi");
    fixture.ok("pullRequests.comment", payload).await;
    let batch = tokio::time::timeout(Duration::from_secs(2), updates.recv())
        .await
        .expect("a revision arrives")
        .expect("the sender stays open");
    assert!(batch[0].as_u64().unwrap_or(0) > 0);
}

#[tokio::test]
async fn the_linked_thread_stream_is_woken_apart_from_the_reads() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code");
    let (_, mut threads) = fixture
        .stream("pullRequests.subscribeLinkedThreadRefreshes", json!({}))
        .await;
    let (_, mut reads) = fixture
        .stream("pullRequests.subscribeRefreshes", json!({}))
        .await;
    fixture
        .ok("pullRequests.linkedThreads", fixture.reference(1))
        .await;
    assert!(
        tokio::time::timeout(Duration::from_secs(2), threads.recv())
            .await
            .expect("a revision arrives")
            .is_some()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), reads.recv())
            .await
            .is_err(),
        "a thread link is no reason to read the host again"
    );
}

#[tokio::test]
async fn the_same_state_reported_twice_is_accepted_and_changes_nothing() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code");
    let payload = json!({ "reference": fixture.reference(1), "state": "merged" });
    assert_eq!(
        fixture
            .ok("pullRequests.reportState", payload.clone())
            .await,
        Value::Null
    );
    assert_eq!(
        fixture.ok("pullRequests.reportState", payload).await,
        Value::Null
    );
    let error = fixture
        .fail("pullRequests.reportState", json!({ "state": "open" }))
        .await;
    assert_eq!(error["operation"], "reportState");
}

// ---------------------------------------------------------------- the git methods

#[tokio::test]
async fn a_change_request_is_resolved_by_number_through_the_checkouts_own_remote() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("code", "octo/code");
    fixture.graphql(
        "PullRequestByNumber",
        json!({
            "repository": { "pullRequest": {
                "number": 7,
                "title": "Add a thing",
                "url": "https://example.invalid/pull/7",
                "baseRefName": "main",
                "headRefName": "work",
                "headRefOid": "abc",
                "state": "OPEN",
                "isDraft": false,
                "isCrossRepository": false,
            } },
        }),
    );
    let answer = fixture
        .ok(
            "git.resolvePullRequest",
            json!({ "cwd": repo.to_string_lossy(), "reference": "#7" }),
        )
        .await;
    assert_eq!(answer["pullRequest"]["number"], 7);
    assert_eq!(answer["pullRequest"]["headBranch"], "work");
    assert_eq!(answer["pullRequest"]["state"], "open");
}

#[tokio::test]
async fn a_change_request_is_resolved_by_branch_preferring_an_open_one() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("code", "octo/code");
    fixture.graphql(
        "PullRequestsByHead",
        json!({
            "repository": { "pullRequests": { "nodes": [{
                "number": 3,
                "title": "t",
                "url": "u",
                "baseRefName": "main",
                "headRefName": "feature/login",
                "state": "OPEN",
                "isDraft": false,
            }] } },
        }),
    );
    let answer = fixture
        .ok(
            "git.resolvePullRequest",
            json!({ "cwd": repo.to_string_lossy(), "reference": "feature/login" }),
        )
        .await;
    assert_eq!(answer["pullRequest"]["number"], 3);
    let sent = fixture.calls().join("\n");
    assert!(sent.contains("\"states\":[\"OPEN\"]"), "{sent}");
}

#[tokio::test]
async fn a_cwd_outside_the_workspace_is_refused() {
    let fixture = Fixture::new();
    let error = fixture
        .fail(
            "git.resolvePullRequest",
            json!({ "cwd": "../../etc", "reference": "1" }),
        )
        .await;
    assert!(
        error["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("workspace root"),
        "{error}"
    );
}

#[tokio::test]
async fn a_change_requests_head_is_checked_out_in_the_repository_itself() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("code", "octo/code");
    // The branch the change request points at exists on the remote but not in the checkout.
    git(&repo, &["switch", "-q", "-c", "work"]);
    std::fs::write(repo.join("file.txt"), "work\n").expect("write");
    git(&repo, &["add", "file.txt"]);
    git(&repo, &["commit", "-q", "-m", "work"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["push", "-q", "origin", "work"]);
    git(&repo, &["switch", "-q", "main"]);
    git(&repo, &["branch", "-q", "-D", "work"]);
    fixture.graphql(
        "PullRequestByNumber",
        json!({
            "repository": { "pullRequest": {
                "number": 7,
                "title": "t",
                "url": "u",
                "baseRefName": "main",
                "headRefName": "work",
                "headRefOid": head,
                "state": "OPEN",
                "isDraft": false,
                "isCrossRepository": false,
            } },
        }),
    );
    let answer = fixture
        .ok(
            "git.preparePullRequestThread",
            json!({ "cwd": repo.to_string_lossy(), "reference": "7", "mode": "local" }),
        )
        .await;
    assert_eq!(answer["branch"], "work");
    assert_eq!(answer["worktreePath"], Value::Null);
    assert_eq!(answer["isOnPullRequestHead"], true);
    assert_eq!(git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "work");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
}

#[tokio::test]
async fn a_checkout_with_uncommitted_changes_is_left_alone() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("code", "octo/code");
    std::fs::write(repo.join("README.md"), "edited\n").expect("write");
    fixture.graphql(
        "PullRequestByNumber",
        json!({
            "repository": { "pullRequest": {
                "number": 7, "title": "t", "url": "u", "baseRefName": "main",
                "headRefName": "work", "headRefOid": "abc", "state": "OPEN",
                "isDraft": false, "isCrossRepository": false,
            } },
        }),
    );
    let error = fixture
        .fail(
            "git.preparePullRequestThread",
            json!({ "cwd": repo.to_string_lossy(), "reference": "7", "mode": "local" }),
        )
        .await;
    assert!(
        error["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("uncommitted changes"),
        "{error}"
    );
    assert_eq!(git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
}

#[tokio::test]
async fn a_worktree_thread_is_refused_with_a_typed_error() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("code", "octo/code");
    let error = fixture
        .fail(
            "git.preparePullRequestThread",
            json!({ "cwd": repo.to_string_lossy(), "reference": "7", "mode": "worktree" }),
        )
        .await;
    assert_eq!(error["_tag"], "PullRequestOperationError");
    assert!(
        error["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("own worktree"),
        "{error}"
    );
}

#[tokio::test]
async fn a_fork_is_refused_rather_than_checked_out_from_the_wrong_remote() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("code", "octo/code");
    fixture.graphql(
        "PullRequestByNumber",
        json!({
            "repository": { "pullRequest": {
                "number": 7, "title": "t", "url": "u", "baseRefName": "main",
                "headRefName": "work", "headRefOid": "abc", "state": "OPEN",
                "isDraft": false, "isCrossRepository": true,
                "headRepository": { "nameWithOwner": "someone/code" },
            } },
        }),
    );
    let error = fixture
        .fail(
            "git.preparePullRequestThread",
            json!({ "cwd": repo.to_string_lossy(), "reference": "7", "mode": "local" }),
        )
        .await;
    assert!(
        error["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("fork"),
        "{error}"
    );
}

async fn drain(mut updates: tokio::sync::mpsc::Receiver<Vec<Value>>) -> Vec<Value> {
    let mut seen = Vec::new();
    while let Ok(Some(batch)) = tokio::time::timeout(Duration::from_secs(20), updates.recv()).await
    {
        let finished = batch.iter().any(|event| {
            matches!(
                event["kind"].as_str(),
                Some("action_finished") | Some("action_failed")
            )
        });
        seen.extend(batch);
        if finished {
            break;
        }
    }
    seen
}

#[tokio::test]
async fn a_commit_and_push_action_reports_each_phase_and_its_result() {
    let fixture = Fixture::new();
    let repo = fixture.repo("code");
    std::fs::write(repo.join("README.md"), "changed\n").expect("write");
    let (initial, updates) = fixture
        .stream(
            "git.runStackedAction",
            json!({
                "actionId": "a1",
                "cwd": repo.to_string_lossy(),
                "action": "commit_push",
                "commitMessage": "fix: change the readme",
                "expectedBranch": "main",
            }),
        )
        .await;
    assert!(initial.is_empty());
    let events = drain(updates).await;
    let kinds: Vec<&str> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "action_started",
            "phase_started",
            "phase_started",
            "action_finished"
        ],
        "{events:#?}"
    );
    let result = &events.last().expect("an event")["result"];
    assert_eq!(result["commit"]["status"], "created");
    assert_eq!(result["commit"]["subject"], "fix: change the readme");
    assert_eq!(result["push"]["status"], "pushed");
    assert_eq!(result["push"]["branch"], "main");
    assert_eq!(result["pr"]["status"], "skipped_not_requested");
    assert!(
        result["toast"]["title"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Pushed "),
        "{result}"
    );
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%s"]),
        "fix: change the readme"
    );
}

#[tokio::test]
async fn a_commit_with_nothing_to_commit_is_reported_as_skipped() {
    let fixture = Fixture::new();
    let repo = fixture.repo("code");
    let (_, updates) = fixture
        .stream(
            "git.runStackedAction",
            json!({
                "actionId": "a1",
                "cwd": repo.to_string_lossy(),
                "action": "commit",
                "commitMessage": "nothing to do",
            }),
        )
        .await;
    let events = drain(updates).await;
    let result = &events.last().expect("an event")["result"];
    assert_eq!(result["commit"]["status"], "skipped_no_changes");
    assert_eq!(result["toast"]["title"], "Done");
    assert_eq!(result["toast"]["cta"]["kind"], "none");
}

#[tokio::test]
async fn a_push_with_nothing_unsent_is_reported_as_up_to_date() {
    let fixture = Fixture::new();
    let repo = fixture.repo("code");
    let (_, updates) = fixture
        .stream(
            "git.runStackedAction",
            json!({
                "actionId": "a1",
                "cwd": repo.to_string_lossy(),
                "action": "push",
            }),
        )
        .await;
    let events = drain(updates).await;
    let result = &events.last().expect("an event")["result"];
    assert_eq!(result["push"]["status"], "skipped_up_to_date");
    assert_eq!(result["push"]["upstreamBranch"], "origin/main");
}

#[tokio::test]
async fn an_action_on_a_branch_that_moved_changes_nothing() {
    let fixture = Fixture::new();
    let repo = fixture.repo("code");
    std::fs::write(repo.join("README.md"), "changed\n").expect("write");
    let (_, updates) = fixture
        .stream(
            "git.runStackedAction",
            json!({
                "actionId": "a1",
                "cwd": repo.to_string_lossy(),
                "action": "commit",
                "commitMessage": "fix: something",
                "expectedBranch": "other",
            }),
        )
        .await;
    let events = drain(updates).await;
    let last = events.last().expect("an event");
    assert_eq!(last["kind"], "action_failed");
    assert!(
        last["message"]
            .as_str()
            .unwrap_or_default()
            .contains("no longer checked out"),
        "{last}"
    );
    assert_eq!(git(&repo, &["log", "-1", "--format=%s"]), "Initial commit");
}

#[tokio::test]
async fn an_action_that_needs_the_writer_model_fails_with_its_reason() {
    let fixture = Fixture::new();
    let repo = fixture.repo("code");
    for (action, extra) in [
        ("commit", json!({})),
        ("create_pr", json!({})),
        ("commit_push_pr", json!({ "commitMessage": "fix: a thing" })),
    ] {
        let mut payload = json!({
            "actionId": "a1",
            "cwd": repo.to_string_lossy(),
            "action": action,
        });
        for (key, value) in extra.as_object().expect("an object") {
            payload[key] = value.clone();
        }
        let (_, updates) = fixture.stream("git.runStackedAction", payload).await;
        let events = drain(updates).await;
        let last = events.last().expect("an event");
        assert_eq!(last["kind"], "action_failed", "{action}: {last}");
        assert!(
            last["message"]
                .as_str()
                .unwrap_or_default()
                .contains("source-control writer model"),
            "{action}: {last}"
        );
    }
}

// ---------------------------------------------------------------- pinned fixtures

/// Where a pinned reply lives, and how it is kept honest: the test rebuilds the reply and
/// compares it with the file, so a change in the port shows up here, and `T3_WRITE_FIXTURES=1`
/// rewrites the file after a deliberate change.
fn fixtures_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(format!("pull_requests-{name}.json"))
}

/// A reply with every value that moves on its own replaced, so the file stays comparable: the
/// clock the read was taken at, the temporary folder the test worked in, and any commit name the
/// test's own repository invented, wherever one sits inside a sentence.
fn stable(value: &Value) -> Value {
    const MOVING: [&str; 5] = ["observedAt", "startedAt", "finishedAt", "at", "durationMs"];
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, field)| {
                let replaced = match (key.as_str(), field) {
                    ("cwd", Value::String(_)) => json!("/workspace/code"),
                    (name, Value::String(_)) if MOVING.contains(&name) => {
                        json!("2026-01-02T00:00:00Z")
                    }
                    (name, Value::Number(_)) if MOVING.contains(&name) => {
                        json!(1_767_312_000_000.0)
                    }
                    (_, other) => stable(other),
                };
                (key.clone(), replaced)
            })
            .collect::<serde_json::Map<String, Value>>()
            .into(),
        Value::Array(items) => Value::Array(items.iter().map(stable).collect()),
        Value::String(text) => json!(without_shas(text)),
        other => other.clone(),
    }
}

/// Every run of seven or more hexadecimal characters replaced by zeros, so a commit name is
/// comparable whether it stands alone or inside a sentence a toast wrote.
fn without_shas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for ch in text.chars() {
        if ch.is_ascii_hexdigit() {
            run.push(ch);
            continue;
        }
        push_run(&mut out, &run);
        run.clear();
        out.push(ch);
    }
    push_run(&mut out, &run);
    out
}

fn push_run(out: &mut String, run: &str) {
    if run.chars().count() >= 7 {
        out.extend(std::iter::repeat_n('0', run.chars().count()));
    } else {
        out.push_str(run);
    }
}

/// One pinned file: each entry names the original schema its reply must decode with, so
/// `tools/verify-pull_requests.mjs` can check them all against the TypeScript contracts. The
/// test's own host and temporary folder are replaced by fixed names, because both change with
/// every run and neither says anything about the reply's shape.
fn pin(fixture: &Fixture, name: &str, entries: Vec<(&str, &str, Value)>) {
    let pinned = Value::Array(
        entries
            .into_iter()
            .map(
                |(entry, schema, reply)| json!({ "name": entry, "schema": schema, "reply": reply }),
            )
            .collect(),
    );
    let text = serde_json::to_string(&pinned)
        .expect("serialize")
        .replace(&fixture.host, "example.ghe.com")
        .replace(
            fixture.ctx.workspace_root.to_string_lossy().as_ref(),
            "/workspace",
        );
    let parsed: Value = serde_json::from_str(&text).expect("the replaced text is still JSON");
    let pinned = stable(&parsed);
    let path = fixtures_path(name);
    let written = format!(
        "{}\n",
        serde_json::to_string_pretty(&pinned).expect("serialize")
    );
    if std::env::var_os("T3_WRITE_FIXTURES").is_some() {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("fixtures dir");
        std::fs::write(&path, &written).expect("write the fixture");
        return;
    }
    let found = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "{} could not be read ({error}); rerun with T3_WRITE_FIXTURES=1",
            path.display()
        )
    });
    let found: Value = serde_json::from_str(&found)
        .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));
    assert_eq!(
        found,
        pinned,
        "{} is out of date; rerun with T3_WRITE_FIXTURES=1 once the change is deliberate",
        path.display()
    );
}

#[tokio::test]
async fn the_pinned_host_reads_are_what_the_family_answers() {
    let fixture = Fixture::new();
    fixture
        .project("p1", "octo/code")
        .graphql(
            "RoutingIdentityViewer",
            json!({ "viewer": { "databaseId": 42, "login": "octocat" } }),
        )
        .graphql(
            "PullRequestSearch",
            json!({
                "search": {
                    "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                    "nodes": [{
                        "__typename": "PullRequest",
                        "number": 7,
                        "title": "Add a thing",
                        "url": "https://example.invalid/pull/7",
                        "author": { "login": "octocat", "name": "Octo Cat", "avatarUrl": "https://example.invalid/a.png" },
                        "state": "OPEN",
                        "isDraft": false,
                        "mergeable": "MERGEABLE",
                        "headRefName": "work",
                        "baseRefName": "main",
                        "additions": 4,
                        "deletions": 1,
                        "createdAt": "2026-01-01T00:00:00Z",
                        "updatedAt": "2026-01-02T00:00:00Z",
                        "repository": { "nameWithOwner": "octo/code" },
                        "labels": { "nodes": [{ "name": "bug", "color": "ff0000" }] },
                        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] },
                    }],
                },
            }),
        )
        .graphql(
            "PullRequestStats",
            json!({ "repository": { "pullRequest": { "additions": 12, "deletions": 3 } } }),
        )
        .graphql(
            "RepositoryLabels",
            json!({
                "repository": { "labels": {
                    "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                    "nodes": [{ "name": "bug", "color": "ff0000" }],
                } },
            }),
        )
        .graphql(
            "PullRequestSummary",
            json!({ "repository": { "pullRequest": summary_node() } }),
        )
        .graphql(
            "PullRequestStackRead",
            json!({
                "repository": { "pullRequest": {
                    "url": "https://example.invalid/pull/1",
                    "stack": {
                        "id": "S_1",
                        "number": 1,
                        "baseRefName": "main",
                        "pullRequests": { "nodes": [
                            { "number": 1, "title": "first", "isDraft": false, "state": "OPEN",
                              "headRefName": "a", "headRefOid": "aaaaaaa" },
                        ] },
                    },
                } },
            }),
        )
        .graphql("PullRequestCore", core(9))
        .graphql(
            "PullRequestPreview",
            json!({
                "repository": { "pullRequest": {
                    "number": 1,
                    "title": "Add a thing",
                    "url": "https://example.invalid/pull/1",
                    "author": { "login": "octocat", "name": Value::Null, "avatarUrl": Value::Null },
                    "state": "MERGED",
                    "isDraft": false,
                    "createdAt": "2026-01-01T00:00:00Z",
                    "updatedAt": "2026-01-02T00:00:00Z",
                } },
            }),
        )
        .graphql(
            "PullRequestCheckContexts",
            json!({
                "repository": { "pullRequest": {
                    "number": 1,
                    "state": "OPEN",
                    "headRefOid": "0123456789abcdef0123456789abcdef01234567",
                    "commits": { "nodes": [{ "commit": { "statusCheckRollup": {
                        "state": "SUCCESS",
                        "contexts": {
                            "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                            "nodes": [{ "name": "build", "status": "COMPLETED", "conclusion": "SUCCESS",
                                        "completedAt": "2026-01-02T00:00:00Z", "workflowName": "ci",
                                        "detailsUrl": "https://example.invalid/run/1" }],
                        },
                    } } }] },
                } },
            }),
        )
        .graphql(
            "PullRequestActivity",
            json!({
                "repository": { "pullRequest": {
                    "author": { "login": "octocat", "name": Value::Null, "avatarUrl": Value::Null },
                    "comments": {
                        "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                        "nodes": [{ "id": "c1", "body": "hello", "createdAt": "2026-01-01T00:00:00Z",
                                    "author": { "login": "octocat", "name": Value::Null, "avatarUrl": Value::Null } }],
                    },
                    "reviews": {
                        "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                        "nodes": [{ "id": "r1", "state": "APPROVED", "body": "",
                                    "submittedAt": "2026-01-02T00:00:00Z",
                                    "author": { "login": "other", "name": Value::Null, "avatarUrl": Value::Null } }],
                    },
                    "commits": {
                        "nodes": [{ "commit": {
                            "oid": "0123456789abcdef0123456789abcdef01234567",
                            "messageHeadline": "fix: it",
                            "committedDate": "2026-01-01T00:00:00Z",
                            "author": { "name": "Octo", "user": { "login": "octocat" } },
                        } }],
                    },
                } },
            }),
        )
        .graphql(
            "ReviewThreads",
            json!({
                "viewer": { "login": "octocat" },
                "repository": { "pullRequest": {
                    "viewerDidAuthor": true,
                    "viewerCanUpdate": true,
                    "reactionGroups": [],
                    "reviewRequests": { "nodes": [] },
                    "latestReviews": { "nodes": [] },
                    "reviewThreads": {
                        "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                        "nodes": [{
                            "id": "t1",
                            "path": "src/main.rs",
                            "line": 4,
                            "diffSide": "RIGHT",
                            "isResolved": false,
                            "isOutdated": false,
                            "comments": {
                                "totalCount": 1,
                                "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                                "nodes": [{ "id": "tc1", "body": "look", "createdAt": "2026-01-01T00:00:00Z",
                                            "author": { "login": "other", "name": Value::Null, "avatarUrl": Value::Null } }],
                            },
                        }],
                    },
                } },
            }),
        )
        .graphql(
            "PullRequestHeadSha",
            json!({ "repository": { "pullRequest": { "headRefOid": "0123456789abcdef0123456789abcdef01234567" } } }),
        )
        .graphql(
            "ReviewThreadComments",
            json!({
                "viewer": { "login": "octocat" },
                "repository": { "pullRequest": { "id": "PR_1" } },
                "node": {
                    "pullRequest": { "id": "PR_1" },
                    "comments": {
                        "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                        "nodes": [{ "id": "tc0", "body": "earlier", "createdAt": "2026-01-01T00:00:00Z",
                                    "author": { "login": "other", "name": Value::Null, "avatarUrl": Value::Null } }],
                    },
                },
            }),
        )
        .graphql(
            "PullRequestFilesViewed",
            json!({
                "repository": { "pullRequest": { "files": {
                    "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                    "nodes": [{ "path": "src/main.rs", "viewerViewedState": "VIEWED" }],
                } } },
            }),
        )
        .graphql(
            "PullRequestFileStats",
            json!({
                "repository": { "pullRequest": { "files": {
                    "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                    "nodes": [
                        { "path": "src/main.rs", "additions": 10, "deletions": 1 },
                        { "path": "src/main.test.rs", "additions": 4, "deletions": 0 },
                        { "path": "README.md", "additions": 2, "deletions": 0 },
                    ],
                } } },
            }),
        )
        .graphql(
            "ReviewerCandidates",
            json!({
                "repository": {
                    "pullRequest": {
                        "author": { "login": "octocat" },
                        "reviewRequests": { "nodes": [] },
                    },
                    "assignableUsers": {
                        "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                        "nodes": [{ "login": "other", "name": "Other Person", "avatarUrl": "https://example.invalid/o.png" }],
                    },
                },
            }),
        )
        .graphql(
            "LabelCandidates",
            json!({
                "repository": {
                    "pullRequest": { "labels": { "nodes": [{ "name": "bug" }] } },
                    "labels": {
                        "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                        "nodes": [{ "name": "bug", "color": "ff0000", "description": "a bug" }],
                    },
                },
            }),
        )
        .rest(
            "GET",
            "repos/octo/code/pulls/1/files?per_page=100&page=1",
            json!([{ "filename": "src/main.rs" }]),
        )
        .rest(
            "GET",
            "repos/octo/code/pulls/1",
            json!({ "base": { "sha": "base1234" }, "head": { "sha": "head1234" } }),
        )
        .rest(
            "GET",
            "repos/octo/code/contents/src/main.rs?ref=base1234",
            json!({ "content": "b2xkCg==" }),
        )
        .rest(
            "GET",
            "repos/octo/code/contents/src/main.rs?ref=head1234",
            json!({ "content": "bmV3Cg==" }),
        );

    let mut thread_comments = fixture.reference(1);
    thread_comments["threadId"] = json!("t1");
    thread_comments["cursor"] = json!("c1");
    let mut diff = fixture.reference(1);
    diff["changeType"] = json!("change");
    diff["oldPath"] = json!("src/main.rs");
    diff["newPath"] = json!("src/main.rs");

    let entries = vec![
        (
            "list",
            "PullRequestListResult",
            fixture
                .ok("pullRequests.list", json!({ "state": "open" }))
                .await,
        ),
        (
            "listStats",
            "PullRequestListStatsResult",
            fixture
                .ok(
                    "pullRequests.listStats",
                    json!({ "references": [fixture.reference(7)] }),
                )
                .await,
        ),
        (
            "filterOptions",
            "PullRequestFilterOptions",
            fixture
                .ok(
                    "pullRequests.filterOptions",
                    json!({ "kind": "labels", "projectIds": ["p1"] }),
                )
                .await,
        ),
        (
            "routing",
            "PullRequestRoutingResult",
            fixture
                .ok("pullRequests.routing", fixture.reference(9))
                .await,
        ),
        (
            "routingIdentity",
            "PullRequestRoutingIdentityResult",
            fixture
                .ok(
                    "pullRequests.routingIdentity",
                    json!({ "host": fixture.host }),
                )
                .await,
        ),
        (
            "summary",
            "PullRequestSummary",
            fixture
                .ok("pullRequests.summary", fixture.reference(1))
                .await,
        ),
        (
            "stack",
            "PullRequestStack",
            fixture.ok("pullRequests.stack", fixture.reference(1)).await,
        ),
        (
            "linkedThreads",
            "PullRequestLinkedThreadsResult",
            fixture
                .ok("pullRequests.linkedThreads", fixture.reference(1))
                .await,
        ),
        (
            "detail",
            "PullRequestDetail",
            fixture
                .ok("pullRequests.detail", fixture.reference(9))
                .await,
        ),
        (
            "preview",
            "PullRequestPreview",
            fixture
                .ok("pullRequests.preview", fixture.reference(1))
                .await,
        ),
        (
            "checks",
            "PullRequestChecks",
            fixture
                .ok("pullRequests.checks", fixture.reference(1))
                .await,
        ),
        (
            "activity",
            "PullRequestActivity",
            fixture
                .ok("pullRequests.activity", fixture.reference(1))
                .await,
        ),
        (
            "reviewGuide",
            "PullRequestReviewGuideResult",
            fixture
                .ok("pullRequests.reviewGuide", fixture.reference(1))
                .await,
        ),
        (
            "threadComments",
            "PullRequestThreadCommentsResult",
            fixture
                .ok("pullRequests.threadComments", thread_comments)
                .await,
        ),
        (
            "diffFileContents",
            "PullRequestDiffFileContentsResult",
            fixture.ok("pullRequests.diffFileContents", diff).await,
        ),
        (
            "filesViewed",
            "PullRequestFilesViewedResult",
            fixture
                .ok("pullRequests.filesViewed", fixture.reference(1))
                .await,
        ),
        (
            "changeBreakdown",
            "PullRequestChangeBreakdown",
            fixture
                .ok("pullRequests.changeBreakdown", fixture.reference(1))
                .await,
        ),
        (
            "reviewerCandidates",
            "PullRequestReviewerCandidateList",
            fixture
                .ok("pullRequests.reviewerCandidates", fixture.reference(1))
                .await,
        ),
        (
            "labelCandidates",
            "PullRequestLabelCandidateList",
            fixture
                .ok("pullRequests.labelCandidates", fixture.reference(1))
                .await,
        ),
    ];
    pin(&fixture, "reads", entries);
}

#[tokio::test]
async fn the_pinned_git_replies_are_what_the_family_answers() {
    let fixture = Fixture::new();
    let repo = fixture.github_repo("code", "octo/code");
    git(&repo, &["switch", "-q", "-c", "work"]);
    std::fs::write(repo.join("file.txt"), "work\n").expect("write");
    git(&repo, &["add", "file.txt"]);
    git(&repo, &["commit", "-q", "-m", "work"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["push", "-q", "origin", "work"]);
    git(&repo, &["switch", "-q", "main"]);
    git(&repo, &["branch", "-q", "-D", "work"]);
    fixture.graphql(
        "PullRequestByNumber",
        json!({
            "repository": { "pullRequest": {
                "number": 7,
                "title": "Add a thing",
                "url": "https://example.invalid/pull/7",
                "baseRefName": "main",
                "headRefName": "work",
                "headRefOid": head,
                "state": "OPEN",
                "isDraft": false,
                "isCrossRepository": false,
            } },
        }),
    );
    let resolved = fixture
        .ok(
            "git.resolvePullRequest",
            json!({ "cwd": repo.to_string_lossy(), "reference": "#7" }),
        )
        .await;
    let prepared = fixture
        .ok(
            "git.preparePullRequestThread",
            json!({ "cwd": repo.to_string_lossy(), "reference": "7", "mode": "local" }),
        )
        .await;
    // The push goes to the local bare repository behind the GitHub URL, so no network is needed.
    std::fs::write(repo.join("file.txt"), "changed\n").expect("write");
    let (_, updates) = fixture
        .stream(
            "git.runStackedAction",
            json!({
                "actionId": "fixture-action",
                "cwd": repo.to_string_lossy(),
                "action": "commit_push",
                "commitMessage": "fix: change the file",
                "expectedBranch": "work",
            }),
        )
        .await;
    let events = Value::Array(drain(updates).await);
    pin(
        &fixture,
        "git",
        vec![
            (
                "resolvePullRequest",
                "GitResolvePullRequestResult",
                resolved,
            ),
            (
                "preparePullRequestThread",
                "GitPreparePullRequestThreadResult",
                prepared,
            ),
            ("runStackedAction", "GitActionProgressEvent[]", events),
        ],
    );
}

#[tokio::test]
async fn the_pinned_errors_are_what_the_family_answers() {
    let fixture = Fixture::new();
    fixture.project("p1", "octo/code").graphql_errors(
        "PullRequestSummary",
        json!([{ "message": "Something went wrong while executing your query." }]),
    );
    let operation = fixture
        .fail("pullRequests.summary", fixture.reference(1))
        .await;
    let without_credential = Fixture::new();
    without_credential
        .project("p1", "octo/code")
        .without_credential();
    let unavailable = without_credential
        .fail("pullRequests.summary", without_credential.reference(1))
        .await;
    let unscoped = Fixture::with_scopes(&[]);
    let authorization = unscoped.fail("pullRequests.list", json!({})).await;
    pin(
        &fixture,
        "errors",
        vec![
            ("operation", "PullRequestOperationError", operation),
            ("unavailable", "PullRequestUnavailableError", unavailable),
            (
                "authorization",
                "EnvironmentAuthorizationError",
                authorization,
            ),
        ],
    );
}
