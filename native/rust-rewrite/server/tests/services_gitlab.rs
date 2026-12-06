//! Behaviour tests for the GitLab drivers of the change-request and forge families. GitLab is
//! faked by a stub `glab` on PATH: it answers `glab api <path>` from a file the test wrote,
//! `glab api graphql` from the first rule whose pattern the document matches, and records every
//! call so a write can be checked by what it sent. Nothing here touches the network or a real
//! credential, and the stub tells the tests apart by the `GITLAB_HOST` each call carries.

#![recursion_limit = "512"]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, pull_requests, source_control};
use tempfile::TempDir;

const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";
const WRITE: &str = "source-control:write";
const SETTINGS: &str = "settings:write";
const ALL_SCOPES: [&str; 4] = [READ, OPERATE, WRITE, SETTINGS];

/// Where the one stub `glab` of this test binary lives. PATH is process-wide, so the stub is
/// shared and each test is told apart by its own host under `replies/<host>/`.
fn stub_root() -> PathBuf {
    std::env::temp_dir().join(format!("t3-gitlab-glab-{}", std::process::id()))
}

fn install_stub() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let root = stub_root();
        std::fs::create_dir_all(root.join("replies")).expect("stub dir");
        let script = root.join("glab");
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
            // A real login in the environment would be spent instead of the stub's.
            std::env::remove_var("GITLAB_HOST");
            std::env::remove_var("GITLAB_TOKEN");
            std::env::remove_var("GITLAB_ACCESS_TOKEN");
            std::env::remove_var("OAUTH_TOKEN");
            std::env::remove_var("GH_TOKEN");
            std::env::remove_var("GITHUB_TOKEN");
        }
    });
}

/// The stub. Every call carries `GITLAB_HOST`, which names the directory it answers from:
/// `<host>/rest/<METHOD PATH>.json` for a REST call, with non-alphanumerics mapped to `_` and the
/// query string left off, and `<host>/graphql/*.rule` for a GraphQL document, each rule holding
/// its pattern on the first line and its answer below. Every call is appended to `<host>/calls`.
const STUB: &str = r#"#!/bin/sh
root="$(dirname "$0")/replies"
dir="$root/${GITLAB_HOST:-none}"
mkdir -p "$dir/rest" "$dir/graphql"
all="$*"

if [ "$1" = "--version" ] || [ "$1" = "version" ]; then
  echo "glab version 1.42.0 (2026-01-01)"
  exit 0
fi

if [ -f "$dir/unauthenticated" ]; then
  echo "run glab auth login to authenticate" >&2
  exit 1
fi

case "$1" in
  auth)
    printf 'AUTH\t%s\n' "$all" >> "$dir/calls"
    if [ -f "$dir/auth-status" ]; then
      # glab prints its host lines on stderr, as gh does.
      cat "$dir/auth-status" >&2
      exit 0
    fi
    echo "No hosts configured. Run glab auth login to authenticate." >&2
    exit 1
    ;;
  mr)
    printf 'MR\t%s\n' "$all" >> "$dir/calls"
    echo "merge request updated"
    exit 0
    ;;
esac

shift
path="$1"
shift
method="GET"
body=""
include=0
while [ $# -gt 0 ]; do
  case "$1" in
    --method) method="$2"; shift 2 ;;
    --input) body="$(cat)"; shift 2 ;;
    --header) shift 2 ;;
    --include) include=1; shift ;;
    *) shift ;;
  esac
done

if [ "$path" = "graphql" ]; then
  printf 'GRAPHQL\t%s\n' "$body" >> "$dir/calls"
  for rule in "$dir"/graphql/*.rule; do
    [ -f "$rule" ] || continue
    pattern="$(head -n 1 "$rule")"
    case "$body" in
      *"$pattern"*) sed '1d' "$rule"; exit 0 ;;
    esac
  done
  printf '{"errors":[{"message":"the stub has no reply for this query"}]}\n'
  exit 1
fi

printf '%s\t%s\t%s\n' "$method" "$path" "$body" >> "$dir/calls"
key="$(printf '%s %s' "$method" "${path%%\?*}" | tr -c 'A-Za-z0-9' '_')"
file="$dir/rest/$key"
if [ -f "$file.missing" ]; then
  echo "404 Not Found" >&2
  exit 1
fi
if [ -f "$file.json" ]; then
  if [ "$include" = "1" ]; then
    next=""
    [ -f "$file.next" ] && next="$(cat "$file.next")"
    printf 'HTTP/1.1 200 OK\r\nX-Next-Page: %s\r\n\r\n' "$next"
  fi
  cat "$file.json"
  exit 0
fi
if [ "$include" = "1" ]; then
  printf 'HTTP/1.1 200 OK\r\nX-Next-Page: \r\n\r\n'
fi
echo "{}"
exit 0
"#;

static HOSTS: AtomicU32 = AtomicU32::new(0);
static RULES: AtomicU32 = AtomicU32::new(0);
/// `GITLAB_HOST` is process-wide, so the tests that need `glab`'s own default host take turns.
static DEFAULT_HOST: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Makes one fixture's host the one `GITLAB_HOST` names, for the reads that carry no host of
/// their own, and puts it back when the test is done with it.
struct DefaultHost(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl Drop for DefaultHost {
    fn drop(&mut self) {
        // SAFETY: the lock this guard holds keeps the other tests out of the variable.
        unsafe { std::env::remove_var("GITLAB_HOST") };
    }
}

struct Fixture {
    _temp: TempDir,
    host: String,
    ctx: ServiceContext,
}

impl Fixture {
    fn new() -> Self {
        install_stub();
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().canonicalize().expect("canonical temp dir");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let host = format!("g{}.gitlab.test", HOSTS.fetch_add(1, Ordering::Relaxed));
        std::fs::create_dir_all(stub_root().join("replies").join(&host).join("rest"))
            .expect("reply dir");
        std::fs::create_dir_all(stub_root().join("replies").join(&host).join("graphql"))
            .expect("rule dir");
        Self {
            ctx: ServiceContext {
                state_dir: root.join("state"),
                workspace_root: workspace,
                granted_scopes: ALL_SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            },
            host,
            _temp: temp,
        }
    }

    fn replies(&self) -> PathBuf {
        stub_root().join("replies").join(&self.host)
    }

    fn rest_key(method: &str, path: &str) -> String {
        let bare = path.split('?').next().unwrap_or(path);
        format!("{method} {bare}")
            .chars()
            .map(|one| {
                if one.is_ascii_alphanumeric() {
                    one
                } else {
                    '_'
                }
            })
            .collect()
    }

    /// One REST answer for a method and a path, whatever query string the call carries.
    fn rest(&self, method: &str, path: &str, body: Value) -> &Self {
        let key = Self::rest_key(method, path);
        std::fs::write(
            self.replies().join("rest").join(format!("{key}.json")),
            body.to_string(),
        )
        .expect("write a REST reply");
        self
    }

    /// A path GitLab answers 404 for.
    fn missing(&self, method: &str, path: &str) -> &Self {
        let key = Self::rest_key(method, path);
        std::fs::write(
            self.replies().join("rest").join(format!("{key}.missing")),
            "",
        )
        .expect("write a refusal");
        self
    }

    /// One GraphQL answer, for the first document that holds `pattern`.
    fn graphql(&self, pattern: &str, data: Value) -> &Self {
        self.rule(pattern, &json!({ "data": data }).to_string())
    }

    fn rule(&self, pattern: &str, text: &str) -> &Self {
        let at = RULES.fetch_add(1, Ordering::SeqCst);
        std::fs::write(
            self.replies().join("graphql").join(format!("{at:04}.rule")),
            format!("{pattern}\n{text}"),
        )
        .expect("write a rule");
        self
    }

    /// Holds `GITLAB_HOST` at this fixture's host while the returned guard lives.
    fn as_default_host(&self) -> DefaultHost {
        let guard = DEFAULT_HOST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: the lock keeps the other tests out of the variable until the guard drops.
        unsafe { std::env::set_var("GITLAB_HOST", &self.host) };
        DefaultHost(guard)
    }

    /// `glab` is installed but signed in to nothing.
    fn unauthenticated(&self) -> &Self {
        std::fs::write(self.replies().join("unauthenticated"), "").expect("write");
        self
    }

    /// What `glab auth status` prints, which it prints to stderr.
    fn auth_status(&self, text: &str) -> &Self {
        std::fs::write(self.replies().join("auth-status"), text).expect("write");
        self
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.replies().join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn sent(&self, needle: &str) -> String {
        let calls = self.calls();
        calls
            .iter()
            .find(|call| call.contains(needle))
            .unwrap_or_else(|| panic!("no call holding {needle}; calls were {calls:#?}"))
            .clone()
    }

    /// The signed-in account, which every read asks for first.
    fn viewer(&self, login: &str) -> &Self {
        self.rest("GET", "user", json!({ "id": 11, "username": login }))
    }

    /// One GitLab project in the change-request family's own register.
    fn project(&self, id: &str, repository: &str) -> &Self {
        let dir = self.ctx.state_dir.join("pull_requests");
        std::fs::create_dir_all(&dir).expect("state dir");
        std::fs::write(
            dir.join(pull_requests::REGISTER_FILE),
            json!({ "projects": [{
                "id": id,
                "title": "T3 Code",
                "provider": "gitlab",
                "root": self.ctx.workspace_root.to_string_lossy(),
                "remoteUrl": format!("https://{}/{repository}.git", self.host),
            }] })
            .to_string(),
        )
        .expect("write the register");
        self
    }

    fn reference(&self, number: u64) -> Value {
        json!({
            "projectId": "p1",
            "host": self.host,
            "repository": "group/app",
            "number": number,
        })
    }

    /// The workspace as a checkout whose only remote is on this GitLab host.
    fn repo(&self) -> PathBuf {
        let path = self.ctx.workspace_root.clone();
        git(&path, &["init", "-q", "-b", "main"]);
        std::fs::write(path.join("README.md"), "hello\n").expect("write");
        git(&path, &["add", "README.md"]);
        git(&path, &["commit", "-q", "-m", "Initial commit"]);
        git(
            &path,
            &[
                "remote",
                "add",
                "origin",
                &format!("https://{}/group/app.git", self.host),
            ],
        );
        path
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        let family = if tag.starts_with("pullRequests.") || tag.starts_with("git.") {
            pull_requests::dispatch(&self.ctx, tag, &payload).await
        } else {
            source_control::dispatch(&self.ctx, tag, &payload).await
        };
        family.unwrap_or_else(|| panic!("{tag} is owned by one of the two families"))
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

/// One merge request as GitLab's REST answers it.
fn merge_request(number: u64) -> Value {
    json!({
        "iid": number,
        "title": "Add the widget",
        "description": "It widgets.",
        "web_url": "https://gitlab.test/group/app/-/merge_requests/7",
        "state": "opened",
        "draft": false,
        "work_in_progress": false,
        "source_branch": "widget",
        "target_branch": "main",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "sha": "a".repeat(40),
        "author": { "username": "ada", "name": "Ada", "avatar_url": "https://avatars/ada" },
        "reviewers": [
            { "id": 42, "username": "bob", "name": "Bob", "avatar_url": null },
        ],
        "labels": [{ "name": "bug", "color": "#d9534f", "description": "A defect" }],
        "changes_count": "3",
        "head_pipeline": { "id": 5, "project_id": 9, "status": "success", "web_url": "https://gitlab.test/p/5" },
        "diff_refs": { "base_sha": "b".repeat(40), "head_sha": "a".repeat(40), "start_sha": "b".repeat(40) },
        "diverged_commits_count": 2,
        "merge_when_pipeline_succeeds": false,
        "squash_on_merge": false,
        "user": { "can_merge": true },
        "source_project_id": 9,
        "target_project_id": 9,
    })
}

#[tokio::test]
async fn a_listing_reads_a_gitlab_project_through_glab() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests",
        json!([merge_request(7)]),
    );
    fixture.graphql(
        "approvedBy",
        json!({
            "metadata": { "enterprise": false },
            "project": { "mergeRequests": { "nodes": [{
                "iid": "7",
                "approved": true,
                "approvedBy": { "nodes": [{ "username": "bob" }] },
                "reviewers": { "nodes": [] },
                "headPipeline": { "status": "SUCCESS" },
            }] } },
        }),
    );
    let reply = fixture
        .ok("pullRequests.list", json!({ "state": "open", "limit": 20 }))
        .await;
    let entries = reply["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["provider"], json!("gitlab"));
    assert_eq!(entries[0]["number"], json!(7));
    assert_eq!(entries[0]["repository"], json!("group/app"));
    assert_eq!(entries[0]["reviewDecision"], json!("approved"));
    assert_eq!(entries[0]["checksState"], json!("passing"));
    assert_eq!(reply["viewers"][&fixture.host], json!("ada"));
    let provider = &reply["providers"][0];
    assert_eq!(provider["kind"], json!("gitlab"));
    assert_eq!(provider["configured"], json!(true));
    assert_eq!(provider["searchesOnHost"], json!(false));
    // The listing asks GitLab for the state, the order and the label details.
    let sent = fixture.sent("merge_requests?");
    assert!(sent.contains("state=opened"), "{sent}");
    assert!(sent.contains("order_by=updated_at"), "{sent}");
    assert!(sent.contains("with_labels_details=true"), "{sent}");
}

#[tokio::test]
async fn a_full_page_hands_out_the_next_page_as_the_cursor() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    let rows: Vec<Value> = (1..=3).map(merge_request).collect();
    fixture.rest("GET", "projects/group%2Fapp/merge_requests", json!(rows));
    let reply = fixture
        .ok("pullRequests.list", json!({ "state": "open", "limit": 2 }))
        .await;
    assert_eq!(reply["entries"].as_array().expect("entries").len(), 2);
    let key = format!("{} group/app", fixture.host);
    assert_eq!(reply["nextCursors"][&key], json!("2"));
    assert_eq!(reply["truncated"], json!(true));
}

#[tokio::test]
async fn a_listing_filter_goes_to_gitlabs_own_parameters() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest("GET", "projects/group%2Fapp/merge_requests", json!([]));
    fixture
        .ok(
            "pullRequests.list",
            json!({
                "state": "open",
                "involvement": "reviewing",
                "limit": 10,
                "filters": {
                    "draft": "only",
                    "review": "approved",
                    "labels": [["bug"]],
                    "excludedLabels": ["wip"],
                    "author": "@me",
                },
            }),
        )
        .await;
    let sent = fixture.sent("merge_requests?");
    assert!(sent.contains("reviewer_username=ada"), "{sent}");
    assert!(sent.contains("labels=bug"), "{sent}");
    assert!(sent.contains("not%5Blabels%5D=wip"), "{sent}");
    assert!(sent.contains("wip=yes"), "{sent}");
    assert!(sent.contains("approved_by_usernames%5B%5D=Any"), "{sent}");
    assert!(sent.contains("author_username=ada"), "{sent}");
}

#[tokio::test]
async fn a_summary_carries_the_counts_rest_leaves_out() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    fixture.graphql(
        "diffStatsSummary { additions",
        json!({ "project": { "mergeRequests": { "nodes": [
            { "iid": "7", "diffStatsSummary": { "additions": 12, "deletions": 3 } },
        ] } } }),
    );
    fixture.graphql(
        "approvedBy",
        json!({ "metadata": { "enterprise": true }, "project": { "mergeRequests": { "nodes": [{
            "iid": "7",
            "approved": false,
            "approvedBy": { "nodes": [] },
            "reviewers": { "nodes": [] },
            "headPipeline": { "status": "RUNNING" },
        }] } } }),
    );
    let reply = fixture
        .ok("pullRequests.summary", fixture.reference(7))
        .await;
    assert_eq!(reply["provider"], json!("gitlab"));
    assert_eq!(reply["additions"], json!(12));
    assert_eq!(reply["deletions"], json!(3));
    assert_eq!(reply["reviewDecision"], json!("review-required"));
    assert_eq!(reply["checksState"], json!("pending"));
    assert_eq!(reply["headSha"], json!("a".repeat(40)));
}

#[tokio::test]
async fn a_detail_reports_the_capabilities_the_permissions_and_the_divergence() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp",
        json!({ "merge_method": "merge", "squash_option": "default_off" }),
    );
    fixture.graphql(
        "userPermissions { adminMergeRequest",
        json!({ "project": { "mergeRequest": { "userPermissions": { "adminMergeRequest": true } } } }),
    );
    let reply = fixture
        .ok("pullRequests.detail", fixture.reference(7))
        .await;
    assert_eq!(reply["provider"], json!("gitlab"));
    assert_eq!(reply["capabilities"]["viewedFiles"], json!("environment"));
    assert_eq!(reply["capabilities"]["updateMethods"], json!(["rebase"]));
    assert_eq!(reply["capabilities"]["referenceSigils"], json!(["#", "!"]));
    assert_eq!(reply["baseComparison"], json!("behind"));
    assert_eq!(reply["behindBy"], json!(2));
    assert_eq!(
        reply["mergeCapabilities"],
        json!({ "merge": true, "squash": true, "rebase": false })
    );
    assert_eq!(reply["viewerPermissions"]["labels"], json!(true));
    // `delete-branch` is left out while the merge request is open.
    let actions = reply["viewerPermissions"]["actions"]
        .as_array()
        .expect("actions");
    assert!(actions.contains(&json!("merge")), "{actions:?}");
    assert!(!actions.contains(&json!("delete-branch")), "{actions:?}");
    assert_eq!(reply["labels"][0]["color"], json!("#d9534f"));
    assert_eq!(reply["checks"][0]["name"], json!("Pipeline"));
    assert_eq!(reply["checks"][0]["status"], json!("success"));
}

#[tokio::test]
async fn a_detail_takes_the_pipeline_stages_when_the_host_reports_them_all() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    fixture.graphql(
        "stages",
        json!({ "project": { "mergeRequest": { "headPipeline": {
            "path": "/group/app/-/pipelines/5",
            "project": { "id": "gid://gitlab/Project/9" },
            "stages": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [{ "name": "build", "detailedStatus": { "label": "passed", "text": "passed", "group": "success" } }],
            },
        } } } }),
    );
    let reply = fixture
        .ok("pullRequests.checks", fixture.reference(7))
        .await;
    assert_eq!(reply["state"], json!("open"));
    let checks = reply["checks"].as_array().expect("checks");
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["name"], json!("build"));
}

#[tokio::test]
async fn the_activity_joins_the_notes_the_discussions_and_the_awards() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7/notes",
        json!([{
            "id": 101,
            "body": "Looks good.",
            "system": false,
            "created_at": "2026-01-03T00:00:00Z",
            "updated_at": "2026-01-03T00:00:00Z",
            "author": { "username": "bob", "name": "Bob", "avatar_url": null },
        }]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7/discussions",
        json!([{
            "id": "d1",
            "notes": [{
                "id": 202,
                "body": "Rename this.",
                "system": false,
                "resolvable": true,
                "resolved": false,
                "created_at": "2026-01-03T01:00:00Z",
                "updated_at": "2026-01-03T01:00:00Z",
                "author": { "username": "bob", "name": "Bob", "avatar_url": null },
                "position": {
                    "position_type": "text",
                    "new_path": "src/app.rs",
                    "old_path": "src/app.rs",
                    "new_line": 12,
                },
            }],
        }]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7/commits",
        json!([{
            "id": "c".repeat(40),
            "title": "Add the widget",
            "committed_date": "2026-01-01T00:00:00Z",
            "author_name": "Ada",
            "author_email": "ada@example.invalid",
        }]),
    );
    fixture.graphql(
        "awardEmoji",
        json!({
            "currentUser": { "username": "ada" },
            "project": { "mergeRequest": {
                "awardEmoji": { "nodes": [{ "name": "thumbsup", "user": { "username": "bob" } }] },
                "notes": {
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [{
                        "id": "gid://gitlab/Note/101",
                        "awardEmoji": { "nodes": [{ "name": "rocket", "user": { "username": "ada" } }] },
                    }],
                },
            } },
        }),
    );
    let reply = fixture
        .ok("pullRequests.activity", fixture.reference(7))
        .await;
    assert_eq!(reply["author"]["login"], json!("ada"));
    assert_eq!(reply["reviewers"][0]["login"], json!("bob"));
    assert_eq!(reply["commentCount"], json!(1));
    assert_eq!(reply["comments"][0]["body"], json!("Looks good."));
    assert_eq!(
        reply["comments"][0]["url"],
        json!("https://gitlab.test/group/app/-/merge_requests/7#note_101")
    );
    assert_eq!(
        reply["comments"][0]["reactions"][0]["content"],
        json!("rocket")
    );
    assert_eq!(reply["reactions"][0]["content"], json!("thumbs-up"));
    assert_eq!(reply["reviewThreads"][0]["path"], json!("src/app.rs"));
    assert_eq!(reply["reviewThreads"][0]["line"], json!(12));
    assert_eq!(reply["reviewThreads"][0]["side"], json!("right"));
    assert_eq!(reply["reviewThreads"][0]["isResolved"], json!(false));
    assert_eq!(
        reply["commits"][0]["messageHeadline"],
        json!("Add the widget")
    );
}

#[tokio::test]
async fn a_change_breakdown_sorts_the_per_file_counts() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.graphql(
        "diffStats { path",
        json!({ "project": { "mergeRequest": {
            "diffStatsSummary": { "fileCount": 2 },
            "diffStats": [
                { "path": "src/app.rs", "additions": 10, "deletions": 2 },
                { "path": "src/app.test.rs", "additions": 5, "deletions": 0 },
            ],
        } } }),
    );
    let reply = fixture
        .ok("pullRequests.changeBreakdown", fixture.reference(7))
        .await;
    assert_eq!(reply["code"], json!({ "additions": 10, "deletions": 2 }));
    assert_eq!(reply["tests"], json!({ "additions": 5, "deletions": 0 }));
}

#[tokio::test]
async fn a_diff_files_two_sides_come_from_the_merge_requests_own_refs() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/repository/files/src%2Fapp.rs/raw",
        json!("fn main() {}"),
    );
    let reply = fixture
        .ok(
            "pullRequests.diffFileContents",
            json!({
                "projectId": "p1",
                "host": fixture.host,
                "repository": "group/app",
                "number": 7,
                "changeType": "change",
                "oldPath": "src/app.rs",
                "newPath": "src/app.rs",
            }),
        )
        .await;
    assert_eq!(reply["oldContents"], json!("\"fn main() {}\""));
    assert_eq!(reply["newContents"], json!("\"fn main() {}\""));
    let sent = fixture.sent("files/src%2Fapp.rs/raw");
    assert!(
        sent.contains(&"b".repeat(40)) || sent.contains(&"a".repeat(40)),
        "{sent}"
    );
}

#[tokio::test]
async fn the_reviewer_candidates_lead_with_the_reviewers_and_drop_the_author() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/users",
        json!([
            { "id": 11, "username": "ada", "name": "Ada", "avatar_url": null },
            { "id": 42, "username": "bob", "name": "Bob", "avatar_url": null },
            { "id": 43, "username": "cleo", "name": "Cleo", "avatar_url": null },
        ]),
    );
    let reply = fixture
        .ok("pullRequests.reviewerCandidates", fixture.reference(7))
        .await;
    let candidates = reply["candidates"].as_array().expect("candidates");
    assert_eq!(candidates[0]["login"], json!("bob"));
    assert_eq!(candidates[0]["id"], json!("42"));
    assert_eq!(candidates[0]["isRequested"], json!(true));
    assert_eq!(candidates[0]["kind"], json!("user"));
    let logins: Vec<&str> = candidates
        .iter()
        .filter_map(|one| one["login"].as_str())
        .collect();
    assert_eq!(logins, vec!["bob", "cleo"]);
    assert_eq!(reply["truncated"], json!(false));
}

#[tokio::test]
async fn the_label_candidates_keep_an_applied_label_the_project_no_longer_lists() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/labels",
        json!([
            { "name": "chore", "color": "#cccccc", "description": null },
            { "name": "retired", "color": "#000000", "description": null, "archived": true },
        ]),
    );
    let reply = fixture
        .ok("pullRequests.labelCandidates", fixture.reference(7))
        .await;
    let candidates = reply["candidates"].as_array().expect("candidates");
    assert_eq!(candidates[0]["name"], json!("bug"));
    assert_eq!(candidates[0]["isApplied"], json!(true));
    assert_eq!(candidates[0]["color"], Value::Null);
    assert_eq!(candidates[1]["name"], json!("chore"));
    assert_eq!(candidates[1]["isApplied"], json!(false));
    assert_eq!(candidates.len(), 2);
}

#[tokio::test]
async fn the_filter_options_read_the_projects_labels_and_references() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/labels",
        json!([{ "name": "bug", "color": "#d9534f", "description": "A defect" }]),
    );
    let labels = fixture
        .ok(
            "pullRequests.filterOptions",
            json!({ "kind": "labels", "projectIds": ["p1"] }),
        )
        .await;
    assert_eq!(labels["labels"][0]["name"], json!("bug"));
    assert_eq!(labels["labels"][0]["description"], json!("A defect"));
    fixture.rest(
        "GET",
        "projects/group%2Fapp/issues",
        json!([{ "iid": 3, "title": "A bug", "state": "opened", "web_url": "https://x/3" }]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests",
        json!([merge_request(7)]),
    );
    let references = fixture
        .ok(
            "pullRequests.filterOptions",
            json!({ "kind": "references", "projectIds": ["p1"], "query": "bug" }),
        )
        .await;
    let found = references["references"].as_array().expect("references");
    assert_eq!(found[0]["reference"], json!("#3"));
    assert_eq!(found[0]["kind"], json!("issue"));
    assert_eq!(found[0]["state"], json!("open"));
    assert_eq!(found[1]["reference"], json!("!7"));
    assert_eq!(found[1]["kind"], json!("change-request"));
}

#[tokio::test]
async fn the_stats_of_a_listed_row_are_read_through_graphql() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.graphql(
        "diffStatsSummary { additions",
        json!({ "project": { "mergeRequests": { "nodes": [
            { "iid": "7", "diffStatsSummary": { "additions": 4, "deletions": 1 } },
        ] } } }),
    );
    let reply = fixture
        .ok(
            "pullRequests.listStats",
            json!({ "references": [fixture.reference(7)] }),
        )
        .await;
    assert_eq!(reply["stats"][0]["additions"], json!(4));
    assert_eq!(reply["stats"][0]["deletions"], json!(1));
    assert_eq!(reply["stats"][0]["number"], json!(7));
}

#[tokio::test]
async fn the_three_methods_gitlab_cannot_answer_report_nothing_rather_than_fail() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    assert_eq!(
        fixture.ok("pullRequests.stack", fixture.reference(7)).await,
        Value::Null
    );
    assert_eq!(
        fixture
            .ok("pullRequests.filesViewed", fixture.reference(7))
            .await,
        json!({ "files": [], "truncated": false })
    );
    assert_eq!(
        fixture
            .ok("pullRequests.linkedThreads", fixture.reference(7))
            .await,
        json!({ "threads": [] })
    );
    let mut payload = fixture.reference(7);
    payload["files"] = json!([{ "path": "src/app.rs", "viewed": true }]);
    assert_eq!(
        fixture.ok("pullRequests.setFilesViewed", payload).await,
        Value::Null
    );
}

#[tokio::test]
async fn a_route_identity_names_the_account_glab_is_signed_in_as() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    let reply = fixture
        .ok(
            "pullRequests.routingIdentity",
            json!({ "host": fixture.host }),
        )
        .await;
    assert_eq!(reply["provider"], json!("gitlab"));
    assert_eq!(reply["viewer"], json!("ada"));
    assert_eq!(reply["accountId"], json!("11"));
    let routing = fixture
        .ok("pullRequests.routing", fixture.reference(7))
        .await;
    assert_eq!(routing["projectTitle"], json!("T3 Code"));
    assert_eq!(routing["viewer"], json!("ada"));
}

#[tokio::test]
async fn a_reference_for_another_account_is_refused_before_anything_is_read() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    let mut payload = fixture.reference(7);
    payload["expectedAccountId"] = json!("99");
    let error = fixture.fail("pullRequests.summary", payload).await;
    assert_eq!(error["_tag"], json!("PullRequestOperationError"));
    assert_eq!(error["operation"], json!("routeIdentity"));
}

#[tokio::test]
async fn an_unauthenticated_glab_reports_the_drivers_own_requirement() {
    let fixture = Fixture::new();
    fixture.project("p1", "group/app").unauthenticated();
    let error = fixture
        .fail("pullRequests.detail", fixture.reference(7))
        .await;
    assert_eq!(error["_tag"], json!("PullRequestUnavailableError"));
    assert_eq!(error["reason"], json!("cli-unauthenticated"));
    assert_eq!(error["provider"], json!("gitlab"));
    assert!(
        error["requirement"]
            .as_str()
            .expect("requirement")
            .contains("glab auth login"),
        "{error}"
    );
}

#[tokio::test]
async fn a_merge_request_gitlab_does_not_have_reads_as_gone() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.missing("GET", "projects/group%2Fapp/merge_requests/7");
    let error = fixture
        .fail("pullRequests.summary", fixture.reference(7))
        .await;
    assert_eq!(error["_tag"], json!("PullRequestOperationError"));
    assert_eq!(error["reason"], json!("not-found"));
}

#[tokio::test]
async fn a_project_on_a_host_with_no_driver_is_still_unsupported() {
    let fixture = Fixture::new();
    let dir = fixture.ctx.state_dir.join("pull_requests");
    std::fs::create_dir_all(&dir).expect("state dir");
    std::fs::write(
        dir.join(pull_requests::REGISTER_FILE),
        json!({ "projects": [{
            "id": "p1",
            "provider": "azure-devops",
            "root": fixture.ctx.workspace_root.to_string_lossy(),
            "remoteUrl": "https://dev.azure.com/org/project/_git/app",
        }] })
        .to_string(),
    )
    .expect("write");
    let error = fixture
        .fail(
            "pullRequests.summary",
            json!({
                "projectId": "p1",
                "host": "dev.azure.com",
                "repository": "org/project/_git/app",
                "number": 7,
            }),
        )
        .await;
    assert_eq!(error["reason"], json!("provider-unsupported"));
}

#[tokio::test]
async fn a_merge_runs_glab_with_its_auto_merge_off_and_the_reviewed_head() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    let mut payload = fixture.reference(7);
    payload["action"] = json!("merge");
    payload["mergeMethod"] = json!("squash");
    payload["expectedHeadSha"] = json!("a".repeat(40));
    assert_eq!(
        fixture.ok("pullRequests.runAction", payload).await,
        Value::Null
    );
    let sent = fixture.sent("MR\t");
    assert!(sent.contains("mr merge 7 --repo group/app"), "{sent}");
    assert!(sent.contains("--auto-merge=false"), "{sent}");
    assert!(sent.contains("--yes"), "{sent}");
    assert!(sent.contains("--squash"), "{sent}");
    assert!(
        sent.contains(&format!("--sha {}", "a".repeat(40))),
        "{sent}"
    );
}

#[tokio::test]
async fn disarming_auto_merge_asks_gitlab_itself_and_reads_the_summary_back() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "POST",
        "projects/group%2Fapp/merge_requests/7/cancel_merge_when_pipeline_succeeds",
        merge_request(7),
    );
    let mut payload = fixture.reference(7);
    payload["action"] = json!("disable-auto-merge");
    let reply = fixture.ok("pullRequests.runAction", payload).await;
    assert_eq!(reply["number"], json!(7));
    assert_eq!(reply["provider"], json!("gitlab"));
    // The summary an action reads back carries no guessed line counts.
    assert!(reply.get("additions").is_none(), "{reply}");
    assert!(
        fixture
            .sent("cancel_merge_when_pipeline_succeeds")
            .starts_with("POST"),
        "{:#?}",
        fixture.calls()
    );
}

#[tokio::test]
async fn an_update_sends_only_the_fields_it_was_given() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    let mut payload = fixture.reference(7);
    payload["title"] = json!("A better title");
    assert_eq!(
        fixture.ok("pullRequests.update", payload).await,
        Value::Null
    );
    let sent = fixture.sent("{\"title\"");
    assert!(sent.starts_with("PUT"), "{sent}");
    assert!(sent.contains("\"title\":\"A better title\""), "{sent}");
    assert!(!sent.contains("description"), "{sent}");
}

#[tokio::test]
async fn a_comment_and_a_reply_go_to_the_notes_and_the_discussion() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    let mut comment = fixture.reference(7);
    comment["body"] = json!("Thanks!");
    fixture.ok("pullRequests.comment", comment).await;
    let sent = fixture.sent("merge_requests/7/notes");
    assert!(sent.starts_with("POST"), "{sent}");
    assert!(sent.contains("\"body\":\"Thanks!\""), "{sent}");

    let mut reply = fixture.reference(7);
    reply["threadId"] = json!("d1");
    reply["body"] = json!("Done.");
    fixture.ok("pullRequests.replyToThread", reply).await;
    let sent = fixture.sent("discussions/d1/notes");
    assert!(sent.starts_with("POST"), "{sent}");

    let mut resolve = fixture.reference(7);
    resolve["threadId"] = json!("d1");
    resolve["resolved"] = json!(true);
    fixture
        .ok("pullRequests.setThreadResolution", resolve)
        .await;
    let sent = fixture.sent("\"resolved\":true");
    assert!(sent.starts_with("PUT"), "{sent}");
}

#[tokio::test]
async fn a_review_posts_its_line_comments_then_its_body_then_its_approval() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    let mut payload = fixture.reference(7);
    payload["verdict"] = json!("approve");
    payload["body"] = json!("Looks right.");
    payload["expectedHeadSha"] = json!("a".repeat(40));
    payload["comments"] = json!([{
        "path": "src/app.rs",
        "body": "Rename this.",
        "position": { "kind": "added", "newLine": 12 },
    }]);
    assert_eq!(
        fixture.ok("pullRequests.submitReview", payload).await,
        Value::Null
    );
    let discussion = fixture.sent("merge_requests/7/discussions");
    assert!(
        discussion.contains("\"position_type\":\"text\""),
        "{discussion}"
    );
    assert!(discussion.contains("\"new_line\":12"), "{discussion}");
    assert!(
        discussion.contains("\"new_path\":\"src/app.rs\""),
        "{discussion}"
    );
    assert!(
        discussion.contains("\"old_path\":\"src/app.rs\""),
        "{discussion}"
    );
    assert!(
        fixture
            .sent("\"body\":\"Looks right.\"")
            .starts_with("POST")
    );
    let approve = fixture.sent("merge_requests/7/approve");
    assert!(approve.contains(&"a".repeat(40)), "{approve}");
}

#[tokio::test]
async fn a_review_that_asks_for_changes_joins_the_reviewers_first() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.graphql(
        "mergeRequestSetReviewers",
        json!({ "mergeRequestSetReviewers": { "errors": [] } }),
    );
    fixture.graphql(
        "mergeRequestRequestChanges",
        json!({ "mergeRequestRequestChanges": { "errors": [] } }),
    );
    let mut payload = fixture.reference(7);
    payload["verdict"] = json!("request-changes");
    payload["body"] = json!("Not yet.");
    payload["comments"] = json!([]);
    fixture.ok("pullRequests.submitReview", payload).await;
    let calls = fixture.calls();
    let reviewer = calls
        .iter()
        .position(|call| call.contains("mergeRequestSetReviewers"))
        .expect("the reviewer mutation ran");
    let changes = calls
        .iter()
        .position(|call| call.contains("mergeRequestRequestChanges"))
        .expect("the verdict mutation ran");
    assert!(reviewer < changes, "{calls:#?}");
    assert!(
        calls
            .iter()
            .any(|call| call.contains("\"body\":\"Not yet.\""))
    );
}

#[tokio::test]
async fn a_reaction_is_added_by_name_and_removed_by_the_readers_own_award() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    let mut add = fixture.reference(7);
    add["content"] = json!("rocket");
    add["reacted"] = json!(true);
    fixture.ok("pullRequests.setReaction", add).await;
    let sent = fixture.sent("award_emoji?name=rocket");
    assert!(sent.starts_with("POST"), "{sent}");

    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7/award_emoji",
        json!([
            { "id": 9, "name": "rocket", "user": { "username": "bob" } },
            { "id": 10, "name": "rocket", "user": { "username": "ada" } },
        ]),
    );
    let mut remove = fixture.reference(7);
    remove["content"] = json!("rocket");
    remove["reacted"] = json!(false);
    fixture.ok("pullRequests.setReaction", remove).await;
    let sent = fixture.sent("award_emoji/10");
    assert!(sent.starts_with("DELETE"), "{sent}");
}

#[tokio::test]
async fn a_reviewer_request_sends_the_whole_list_gitlab_replaces() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    let mut payload = fixture.reference(7);
    payload["requested"] = json!(true);
    payload["reviewers"] = json!([{ "id": "43", "kind": "user" }]);
    fixture.ok("pullRequests.requestReviewers", payload).await;
    let sent = fixture.sent("reviewer_ids");
    assert!(sent.starts_with("PUT"), "{sent}");
    assert!(sent.contains("\"reviewer_ids\":[42,43]"), "{sent}");
}

#[tokio::test]
async fn a_label_the_project_does_not_have_is_refused_rather_than_created() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.missing("GET", "projects/group%2Fapp/labels/new-one");
    let mut payload = fixture.reference(7);
    payload["applied"] = json!(true);
    payload["labels"] = json!(["new-one"]);
    let error = fixture.fail("pullRequests.setLabels", payload).await;
    assert_eq!(error["_tag"], json!("PullRequestOperationError"));
    assert!(
        error["detail"]
            .as_str()
            .expect("detail")
            .contains("new-one"),
        "{error}"
    );
    assert!(
        !fixture
            .calls()
            .iter()
            .any(|call| call.contains("add_labels")),
        "{:#?}",
        fixture.calls()
    );
}

#[tokio::test]
async fn removing_a_label_needs_no_lookup_and_sends_one_request() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    let mut payload = fixture.reference(7);
    payload["applied"] = json!(false);
    payload["labels"] = json!(["bug", "chore"]);
    fixture.ok("pullRequests.setLabels", payload).await;
    let sent = fixture.sent("remove_labels");
    assert!(sent.starts_with("PUT"), "{sent}");
    assert!(sent.contains("\"remove_labels\":\"bug,chore\""), "{sent}");
}

#[tokio::test]
async fn a_repository_lookup_answers_gitlabs_own_clone_urls() {
    let fixture = Fixture::new();
    fixture.rest(
        "GET",
        "projects/group%2Fapp",
        json!({
            "path_with_namespace": "group/app",
            "web_url": format!("https://{}/group/app", fixture.host),
            "ssh_url_to_repo": format!("git@{}:group/app.git", fixture.host),
        }),
    );
    // A selector that names the host is read on that host, whatever the checkout's own remote is.
    let reply = fixture
        .ok(
            "sourceControl.lookupRepository",
            json!({
                "provider": "gitlab",
                "repository": format!("https://{}/group/app.git", fixture.host),
            }),
        )
        .await;
    assert_eq!(reply["nameWithOwner"], json!("group/app"));
    assert_eq!(
        reply["url"],
        json!(format!("https://{}/group/app", fixture.host))
    );
    assert_eq!(
        reply["sshUrl"],
        json!(format!("git@{}:group/app.git", fixture.host))
    );
}

#[tokio::test]
async fn a_repository_gitlab_cannot_see_says_so_in_its_own_words() {
    let fixture = Fixture::new();
    fixture.missing("GET", "projects/group%2Fmissing");
    // With no host in the selector, the read goes to the host `glab` itself would use.
    let _default = fixture.as_default_host();
    let error = fixture
        .fail(
            "sourceControl.lookupRepository",
            json!({ "provider": "gitlab", "repository": "group/missing" }),
        )
        .await;
    assert_eq!(error["_tag"], json!("SourceControlRepositoryError"));
    assert_eq!(error["provider"], json!("gitlab"));
    assert!(
        error["detail"]
            .as_str()
            .expect("detail")
            .contains("group/missing"),
        "{error}"
    );
}

#[tokio::test]
async fn an_issue_detail_joins_its_notes_its_events_and_its_awards() {
    let fixture = Fixture::new();
    fixture.repo();
    fixture.viewer("ada");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/issues",
        json!([{
            "iid": 3,
            "title": "A bug",
            "description": "It breaks.",
            "state": "opened",
            "web_url": "https://gitlab.test/group/app/-/issues/3",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-02T00:00:00Z",
            "author": { "username": "ada", "name": "Ada", "avatar_url": null },
            "labels": [{ "name": "bug", "color": "#d9534f", "description": null }],
            "assignees": [{ "username": "bob", "name": "Bob", "avatar_url": null }],
        }]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/issues/3/notes",
        json!([{
            "id": 55,
            "body": "Reproduced.",
            "system": false,
            "created_at": "2026-01-03T00:00:00Z",
            "updated_at": "2026-01-03T00:00:00Z",
            "author": { "username": "bob", "name": "Bob", "avatar_url": null },
        }]),
    );
    let reply = fixture
        .ok(
            "issues.detail",
            json!({
                "tracker": "gitlab",
                "projectId": "p1",
                "host": fixture.host,
                "scope": "group/app",
                "key": "3",
            }),
        )
        .await;
    assert_eq!(reply["title"], json!("A bug"));
    assert_eq!(reply["key"], json!("3"));
    assert_eq!(reply["tracker"], json!("gitlab"));
    assert_eq!(reply["host"], json!(fixture.host));
    assert_eq!(reply["body"], json!("It breaks."));
    assert_eq!(reply["labels"][0]["name"], json!("bug"));
    assert_eq!(reply["viewer"], json!("ada"));
    assert_eq!(reply["comments"][0]["body"], json!("Reproduced."));
    assert_eq!(reply["comments"][0]["author"]["login"], json!("bob"));
}

#[tokio::test]
async fn an_issue_write_goes_to_gitlab_and_a_state_change_names_its_event() {
    let fixture = Fixture::new();
    fixture.repo();
    fixture.viewer("ada");
    let target = json!({
        "tracker": "gitlab",
        "projectId": "p1",
        "host": fixture.host,
        "scope": "group/app",
        "key": "3",
    });
    let mut comment = target.clone();
    comment["body"] = json!("On it.");
    fixture.ok("issues.comment", comment).await;
    let sent = fixture.sent("issues/3/notes");
    assert!(sent.starts_with("POST"), "{sent}");
    assert!(sent.contains("\"body\":\"On it.\""), "{sent}");

    let mut close = target.clone();
    close["state"] = json!("Closed");
    fixture.ok("issues.setState", close).await;
    let sent = fixture.sent("state_event");
    assert!(sent.contains("\"state_event\":\"close\""), "{sent}");
}

#[tokio::test]
async fn an_issue_tracker_that_is_not_gitlabs_is_left_to_its_own_driver() {
    let fixture = Fixture::new();
    fixture.repo();
    let error = fixture
        .fail(
            "issues.linkedThreads",
            json!({
                "tracker": "gitlab",
                "projectId": "p1",
                "host": fixture.host,
                "scope": "group/app",
                "key": "3",
            }),
        )
        .await;
    assert_eq!(error["_tag"], json!("IssueUnavailableError"));
    assert_eq!(error["reason"], json!("tracker-unsupported"));
    assert_eq!(error["tracker"], json!("gitlab"));
}

#[tokio::test]
async fn the_sign_in_state_reads_glabs_own_auth_status() {
    let fixture = Fixture::new();
    fixture.auth_status(&format!(
        "{}\n  ✓ Logged in to {} as ada (/root/.config/glab-cli/config.yml)\n  ✓ Token: **************\n",
        fixture.host, fixture.host
    ));
    let _default = fixture.as_default_host();
    let reply = fixture.ok("server.discoverSourceControl", json!({})).await;
    let providers = reply["sourceControlProviders"]
        .as_array()
        .expect("providers");
    let gitlab = providers
        .iter()
        .find(|provider| provider["kind"] == json!("gitlab"))
        .unwrap_or_else(|| panic!("no gitlab provider in {reply}"));
    assert_eq!(gitlab["status"], json!("available"));
    assert_eq!(gitlab["auth"]["status"], json!("authenticated"));
    // The family encodes an optional field as the original's `Option`.
    assert_eq!(gitlab["auth"]["account"]["value"], json!("ada"));
    assert_eq!(gitlab["auth"]["host"]["value"], json!(fixture.host));
}

#[tokio::test]
async fn a_glab_that_is_signed_in_to_nothing_reports_what_to_run() {
    let fixture = Fixture::new();
    fixture.unauthenticated();
    let _default = fixture.as_default_host();
    let reply = fixture.ok("server.discoverSourceControl", json!({})).await;
    let providers = reply["sourceControlProviders"]
        .as_array()
        .expect("providers");
    let gitlab = providers
        .iter()
        .find(|provider| provider["kind"] == json!("gitlab"))
        .unwrap_or_else(|| panic!("no gitlab provider in {reply}"));
    assert_eq!(gitlab["auth"]["status"], json!("unauthenticated"));
    assert!(
        gitlab["auth"]["detail"]["value"]
            .as_str()
            .expect("detail")
            .contains("glab auth login"),
        "{gitlab}"
    );
}

#[tokio::test]
async fn publishing_a_repository_creates_it_in_the_namespace_the_name_gives() {
    let fixture = Fixture::new();
    fixture.rest(
        "GET",
        "namespaces/group",
        json!({ "id": 77, "full_path": "group" }),
    );
    fixture.rest(
        "POST",
        "projects",
        json!({
            "path_with_namespace": "group/app",
            "web_url": format!("https://{}/group/app", fixture.host),
            "ssh_url_to_repo": format!("git@{}:group/app.git", fixture.host),
        }),
    );
    // A checkout with no commit cannot be pushed, so the publish stops once the remote is added
    // and nothing here reaches for the network.
    let repo = fixture.ctx.workspace_root.join("fresh");
    std::fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init", "-q", "-b", "main"]);
    let _default = fixture.as_default_host();
    let reply = fixture
        .ok(
            "sourceControl.publishRepository",
            json!({
                "provider": "gitlab",
                "repository": "group/app",
                "visibility": "private",
                "cwd": repo.to_string_lossy(),
                "protocol": "https",
            }),
        )
        .await;
    assert_eq!(reply["status"], json!("remote_added"));
    assert_eq!(reply["remoteName"], json!("origin"));
    assert_eq!(reply["repository"]["nameWithOwner"], json!("group/app"));
    assert_eq!(
        reply["repository"]["sshUrl"],
        json!(format!("git@{}:group/app.git", fixture.host))
    );
    let sent = fixture.sent("\"path\":\"app\"");
    assert!(sent.starts_with("POST"), "{sent}");
    assert!(sent.contains("\"visibility\":\"private\""), "{sent}");
    assert!(sent.contains("\"namespace_id\":77"), "{sent}");
}

#[tokio::test]
async fn a_preview_carries_the_row_a_hover_card_shows() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    let reply = fixture
        .ok("pullRequests.preview", fixture.reference(7))
        .await;
    assert_eq!(reply["projectId"], json!("p1"));
    assert_eq!(reply["repository"], json!("group/app"));
    assert_eq!(reply["number"], json!(7));
    assert_eq!(reply["title"], json!("Add the widget"));
    assert_eq!(reply["state"], json!("open"));
    assert_eq!(reply["author"]["login"], json!("ada"));
}

#[tokio::test]
async fn one_thread_is_read_back_as_its_own_discussion() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7/discussions/d1",
        json!({
            "id": "d1",
            "notes": [
                {
                    "id": 202,
                    "body": "Rename this.",
                    "system": false,
                    "created_at": "2026-01-03T01:00:00Z",
                    "updated_at": "2026-01-03T01:00:00Z",
                    "author": { "username": "bob", "name": "Bob", "avatar_url": null },
                },
                {
                    "id": 203,
                    "body": "bob marked this as resolved",
                    "system": true,
                    "created_at": "2026-01-03T02:00:00Z",
                    "updated_at": "2026-01-03T02:00:00Z",
                    "author": { "username": "bob", "name": "Bob", "avatar_url": null },
                },
            ],
        }),
    );
    let mut payload = fixture.reference(7);
    payload["threadId"] = json!("d1");
    // The contract always carries a cursor; GitLab answers one whole discussion, so it names no
    // page and the driver reads past it.
    payload["cursor"] = json!("1");
    let reply = fixture.ok("pullRequests.threadComments", payload).await;
    let comments = reply["comments"].as_array().expect("comments");
    // GitLab's own notes about the thread are not comments in it.
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0]["body"], json!("Rename this."));
    assert_eq!(comments[0]["author"]["login"], json!("bob"));
    // Only the reader's own note can be edited, and this one is Bob's.
    assert_eq!(comments[0]["canEdit"], json!(false));
    assert_eq!(reply["nextCursor"], Value::Null);
    assert_eq!(reply["hiddenCount"], json!(0));
}

#[tokio::test]
async fn the_review_guide_reports_the_head_it_would_be_written_for() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    let reply = fixture
        .ok("pullRequests.reviewGuide", fixture.reference(7))
        .await;
    assert_eq!(reply["guide"], Value::Null);
    assert_eq!(reply["run"], Value::Null);
    assert_eq!(reply["currentHeadSha"], json!("a".repeat(40)));
    let mut payload = fixture.reference(7);
    payload["headSha"] = json!("a".repeat(40));
    let error = fixture
        .fail("pullRequests.generateReviewGuide", payload)
        .await;
    assert_eq!(error["_tag"], json!("PullRequestOperationError"));
    assert_eq!(error["operation"], json!("reviewGuide"));
}

#[tokio::test]
async fn editing_a_comment_puts_the_new_body_on_that_note() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    let mut payload = fixture.reference(7);
    payload["commentId"] = json!("101");
    payload["body"] = json!("Edited.");
    fixture.ok("pullRequests.updateComment", payload).await;
    let sent = fixture.sent("notes/101");
    assert!(sent.starts_with("PUT"), "{sent}");
    assert!(sent.contains("\"body\":\"Edited.\""), "{sent}");
}

#[tokio::test]
async fn an_issue_is_created_with_its_labels_and_assignee_ids() {
    let fixture = Fixture::new();
    fixture.repo();
    fixture.viewer("ada");
    fixture.rest(
        "GET",
        "users",
        json!([{ "id": 42, "username": "bob", "name": "Bob" }]),
    );
    fixture.rest(
        "POST",
        "projects/group%2Fapp/issues",
        json!({ "iid": 12, "web_url": "https://gitlab.test/group/app/-/issues/12" }),
    );
    let reply = fixture
        .ok(
            "issues.create",
            json!({
                "tracker": "gitlab",
                "projectId": "p1",
                "host": fixture.host,
                "scope": "group/app",
                "title": "Widget is crooked",
                "body": "It leans.",
                "labels": ["bug", "chore"],
                "assignees": ["bob"],
            }),
        )
        .await;
    assert_eq!(reply["key"], json!("12"));
    assert_eq!(reply["displayKey"], json!("#12"));
    let sent = fixture.sent("projects/group%2Fapp/issues\t{");
    assert!(sent.contains("\"title\":\"Widget is crooked\""), "{sent}");
    assert!(sent.contains("\"labels\":\"bug,chore\""), "{sent}");
    assert!(sent.contains("\"assignee_ids\":[42]"), "{sent}");
}

#[tokio::test]
async fn the_issue_templates_and_candidates_come_from_the_project() {
    let fixture = Fixture::new();
    fixture.repo();
    fixture.viewer("ada");
    let target = json!({
        "tracker": "gitlab",
        "projectId": "p1",
        "host": fixture.host,
        "scope": "group/app",
    });
    fixture.rest(
        "GET",
        "projects/group%2Fapp/templates/issues",
        json!([{ "key": "Bug", "name": "Bug" }]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/templates/issues/Bug",
        json!({ "name": "Bug", "content": "## Steps\n" }),
    );
    let templates = fixture.ok("issues.templates", target.clone()).await;
    assert_eq!(templates["blankIssuesEnabled"], json!(true));
    assert_eq!(templates["templates"][0]["name"], json!("Bug"));
    assert_eq!(templates["templates"][0]["body"], json!("## Steps\n"));

    fixture.rest(
        "GET",
        "projects/group%2Fapp/labels",
        json!([{ "name": "bug", "color": "#d9534f", "description": null }]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/members/all",
        json!([{ "id": 42, "username": "bob", "name": "Bob", "avatar_url": null }]),
    );
    let candidates = fixture.ok("issues.candidates", target).await;
    assert_eq!(candidates["labels"][0]["name"], json!("bug"));
    assert_eq!(candidates["assignees"][0]["login"], json!("bob"));
    assert_eq!(candidates["truncated"], json!(false));
}

#[tokio::test]
async fn an_issue_reaction_is_removed_by_the_readers_own_award() {
    let fixture = Fixture::new();
    fixture.repo();
    fixture.viewer("ada");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/issues/3/award_emoji",
        json!([{ "id": 8, "name": "thumbsup", "user": { "username": "ada" } }]),
    );
    fixture
        .ok(
            "issues.react",
            json!({
                "tracker": "gitlab",
                "projectId": "p1",
                "host": fixture.host,
                "scope": "group/app",
                "key": "3",
                "content": "thumbs-up",
                "reacted": false,
            }),
        )
        .await;
    let sent = fixture.sent("award_emoji/8");
    assert!(sent.starts_with("DELETE"), "{sent}");
}

// ---------------------------------------------------------------- pinned wire fixtures

/// Where a pinned reply lives. `tools/verify-gitlab.mjs` round-trips each one through the success
/// or error schema the original's `WsRpcGroup` names for that tag, so a shape that drifts from
/// the TypeScript contract fails there as well as here.
fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(format!("gitlab-{name}.json"))
}

/// Replaces what moves on its own: the clock each read was taken at, and this test's own host and
/// temporary folder, neither of which says anything about the reply's shape.
fn stable(value: &Value, host: &str, root: &str) -> Value {
    const MOVING: [&str; 2] = ["observedAt", "at"];
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, field)| {
                let replaced = match (key.as_str(), field) {
                    (name, Value::Number(_)) if MOVING.contains(&name) => {
                        json!(1_767_312_000_000.0)
                    }
                    (_, other) => stable(other, host, root),
                };
                (key.clone(), replaced)
            })
            .collect::<serde_json::Map<String, Value>>()
            .into(),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| stable(item, host, root)).collect())
        }
        Value::String(text) => json!(text.replace(host, PINNED_HOST).replace(root, "/workspace")),
        other => other.clone(),
    }
}

const PINNED_HOST: &str = "gitlab.example.com";

/// One pinned file, compared with what the port answers now. `T3_WRITE_FIXTURES=1` rewrites it
/// once a change is deliberate.
fn pin(fixture: &Fixture, name: &str, reply: Value) {
    let root = fixture.ctx.workspace_root.to_string_lossy().into_owned();
    // A host also keys an object, which the walk over strings cannot reach.
    let text = serde_json::to_string(&reply)
        .expect("serialize")
        .replace(&fixture.host, PINNED_HOST);
    let parsed: Value = serde_json::from_str(&text).expect("the replaced text is still JSON");
    let pinned = stable(&parsed, &fixture.host, &root);
    let path = fixture_path(name);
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

/// Every reply and refusal the drivers pin, rebuilt from the stub in one go.
#[tokio::test]
async fn the_replies_match_their_pinned_wire_fixtures() {
    let fixture = Fixture::new();
    fixture.viewer("ada").project("p1", "group/app");
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests",
        json!([merge_request(7)]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7",
        merge_request(7),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp",
        json!({ "merge_method": "merge", "squash_option": "default_off" }),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/labels",
        json!([{ "name": "chore", "color": "#cccccc", "description": "Upkeep" }]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/users",
        json!([{ "id": 43, "username": "cleo", "name": "Cleo", "avatar_url": null }]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7/notes",
        json!([{
            "id": 101,
            "body": "Looks good.",
            "system": false,
            "created_at": "2026-01-03T00:00:00Z",
            "updated_at": "2026-01-03T00:00:00Z",
            "author": { "username": "bob", "name": "Bob", "avatar_url": null },
        }]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7/discussions",
        json!([{
            "id": "d1",
            "notes": [{
                "id": 202,
                "body": "Rename this.",
                "system": false,
                "resolvable": true,
                "resolved": false,
                "created_at": "2026-01-03T01:00:00Z",
                "updated_at": "2026-01-03T01:00:00Z",
                "author": { "username": "bob", "name": "Bob", "avatar_url": null },
                "position": {
                    "position_type": "text",
                    "new_path": "src/app.rs",
                    "old_path": "src/app.rs",
                    "new_line": 12,
                },
            }],
        }]),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7/discussions/d1",
        json!({
            "id": "d1",
            "notes": [{
                "id": 202,
                "body": "Rename this.",
                "system": false,
                "created_at": "2026-01-03T01:00:00Z",
                "updated_at": "2026-01-03T01:00:00Z",
                "author": { "username": "bob", "name": "Bob", "avatar_url": null },
            }],
        }),
    );
    fixture.rest(
        "GET",
        "projects/group%2Fapp/merge_requests/7/commits",
        json!([{
            "id": "c".repeat(40),
            "title": "Add the widget",
            "committed_date": "2026-01-01T00:00:00Z",
            "author_name": "Ada",
            "author_email": "ada@example.invalid",
        }]),
    );
    fixture.graphql(
        "approvedBy",
        json!({
            "metadata": { "enterprise": false },
            "project": { "mergeRequests": { "nodes": [{
                "iid": "7",
                "approved": true,
                "approvedBy": { "nodes": [{ "username": "bob" }] },
                "reviewers": { "nodes": [] },
                "headPipeline": { "status": "SUCCESS" },
            }] } },
        }),
    );
    fixture.graphql(
        "diffStatsSummary { additions",
        json!({ "project": { "mergeRequests": { "nodes": [
            { "iid": "7", "diffStatsSummary": { "additions": 12, "deletions": 3 } },
        ] } } }),
    );
    fixture.graphql(
        "diffStats { path",
        json!({ "project": { "mergeRequest": {
            "diffStatsSummary": { "fileCount": 2 },
            "diffStats": [
                { "path": "src/app.rs", "additions": 10, "deletions": 2 },
                { "path": "src/app.test.rs", "additions": 5, "deletions": 0 },
            ],
        } } }),
    );
    fixture.graphql(
        "userPermissions { adminMergeRequest",
        json!({ "project": { "mergeRequest": { "userPermissions": { "adminMergeRequest": true } } } }),
    );
    fixture.graphql(
        "awardEmoji",
        json!({
            "currentUser": { "username": "ada" },
            "project": { "mergeRequest": {
                "awardEmoji": { "nodes": [{ "name": "thumbsup", "user": { "username": "bob" } }] },
                "notes": {
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [{
                        "id": "gid://gitlab/Note/101",
                        "awardEmoji": { "nodes": [{ "name": "rocket", "user": { "username": "ada" } }] },
                    }],
                },
            } },
        }),
    );

    pin(
        &fixture,
        "list",
        fixture
            .ok("pullRequests.list", json!({ "state": "open", "limit": 20 }))
            .await,
    );
    pin(
        &fixture,
        "summary",
        fixture
            .ok("pullRequests.summary", fixture.reference(7))
            .await,
    );
    pin(
        &fixture,
        "detail",
        fixture
            .ok("pullRequests.detail", fixture.reference(7))
            .await,
    );
    pin(
        &fixture,
        "checks",
        fixture
            .ok("pullRequests.checks", fixture.reference(7))
            .await,
    );
    pin(
        &fixture,
        "activity",
        fixture
            .ok("pullRequests.activity", fixture.reference(7))
            .await,
    );
    pin(
        &fixture,
        "change-breakdown",
        fixture
            .ok("pullRequests.changeBreakdown", fixture.reference(7))
            .await,
    );
    let mut thread = fixture.reference(7);
    thread["threadId"] = json!("d1");
    thread["cursor"] = json!("1");
    pin(
        &fixture,
        "thread-comments",
        fixture.ok("pullRequests.threadComments", thread).await,
    );
    pin(
        &fixture,
        "reviewer-candidates",
        fixture
            .ok("pullRequests.reviewerCandidates", fixture.reference(7))
            .await,
    );
    pin(
        &fixture,
        "label-candidates",
        fixture
            .ok("pullRequests.labelCandidates", fixture.reference(7))
            .await,
    );
    pin(
        &fixture,
        "filter-options",
        fixture
            .ok(
                "pullRequests.filterOptions",
                json!({ "kind": "labels", "projectIds": ["p1"] }),
            )
            .await,
    );
    pin(
        &fixture,
        "review-guide",
        fixture
            .ok("pullRequests.reviewGuide", fixture.reference(7))
            .await,
    );
    pin(
        &fixture,
        "routing-identity",
        fixture
            .ok(
                "pullRequests.routingIdentity",
                json!({ "host": fixture.host }),
            )
            .await,
    );
    pin(
        &fixture,
        "list-stats",
        fixture
            .ok(
                "pullRequests.listStats",
                json!({ "references": [fixture.reference(7)] }),
            )
            .await,
    );

    // The forge side: a repository read and one issue, with their own fixture.
    let forge = Fixture::new();
    forge.repo();
    forge.viewer("ada");
    forge.rest(
        "GET",
        "projects/group%2Fapp",
        json!({
            "path_with_namespace": "group/app",
            "web_url": format!("https://{}/group/app", forge.host),
            "ssh_url_to_repo": format!("git@{}:group/app.git", forge.host),
        }),
    );
    pin(
        &forge,
        "repository",
        forge
            .ok(
                "sourceControl.lookupRepository",
                json!({
                    "provider": "gitlab",
                    "repository": format!("https://{}/group/app.git", forge.host),
                }),
            )
            .await,
    );
    forge.rest(
        "GET",
        "projects/group%2Fapp/issues",
        json!([{
            "iid": 3,
            "title": "A bug",
            "description": "It breaks.",
            "state": "opened",
            "web_url": format!("https://{}/group/app/-/issues/3", forge.host),
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-02T00:00:00Z",
            "author": { "username": "ada", "name": "Ada", "avatar_url": null },
            "labels": [{ "name": "bug", "color": "#d9534f", "description": null }],
            "assignees": [{ "username": "bob", "name": "Bob", "avatar_url": null }],
        }]),
    );
    forge.rest(
        "GET",
        "projects/group%2Fapp/issues/3/notes",
        json!([{
            "id": 55,
            "body": "Reproduced.",
            "system": false,
            "created_at": "2026-01-03T00:00:00Z",
            "updated_at": "2026-01-03T00:00:00Z",
            "author": { "username": "bob", "name": "Bob", "avatar_url": null },
        }]),
    );
    let issue = json!({
        "tracker": "gitlab",
        "projectId": "p1",
        "host": forge.host,
        "scope": "group/app",
        "key": "3",
    });
    pin(
        &forge,
        "issue-detail",
        forge.ok("issues.detail", issue.clone()).await,
    );
    let mut page = issue.clone();
    page["cursor"] = json!("1");
    pin(
        &forge,
        "issue-comments",
        forge.ok("issues.comments", page).await,
    );

    // The typed refusals, each under the tag that answers it.
    let mut unsupported = fixture.reference(7);
    unsupported["headSha"] = json!("a".repeat(40));
    let refusals = json!([
        {
            "tag": "pullRequests.generateReviewGuide",
            "error": fixture
                .fail("pullRequests.generateReviewGuide", unsupported)
                .await,
        },
        {
            "tag": "issues.linkedThreads",
            "error": forge.fail("issues.linkedThreads", issue).await,
        },
    ]);
    pin(&fixture, "refusals", refusals);

    // A host whose CLI is signed in to nothing, which every read of it reports the same way.
    let closed = Fixture::new();
    closed.project("p1", "group/app").unauthenticated();
    pin(
        &closed,
        "unavailable",
        json!([{
            "tag": "pullRequests.detail",
            "error": closed.fail("pullRequests.detail", closed.reference(7)).await,
        }]),
    );
}
