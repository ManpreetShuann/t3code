//! `POST /api/pull-requests/diff` and the GitHub diff reader behind it. GitHub is faked by a stub
//! `gh` on PATH that answers `gh api` calls from files the test wrote and logs each call, so
//! nothing here reaches the network.

#[path = "support/harness.rs"]
mod harness;

use std::{
    path::{Path, PathBuf},
    sync::Once,
    sync::atomic::{AtomicU32, Ordering},
};

use serde_json::{Value, json};
use t3_native_server::services::pull_requests::{DiffInput, REGISTER_FILE, read_diff};

fn stub_root() -> PathBuf {
    std::env::temp_dir().join(format!("t3-pull-request-diff-gh-{}", std::process::id()))
}

const STUB: &str = r#"#!/bin/sh
root="$(dirname "$0")/replies"
if [ "$1" = "auth" ] && [ "$2" = "token" ]; then
  echo "stub-token-$4"
  exit 0
fi
host="$3"
dir="$root/$host"
shift 5
accept=""
if [ "$1" = "-H" ]; then
  accept="$2"
  shift 2
fi
path="$1"
printf '%s\t%s\n' "$path" "$accept" >> "$dir/calls.log"
key="$(printf '%s' "GET$path" | tr '/?=&' '____')"
suffix=json
if [ -n "$accept" ]; then suffix=diff; fi
if [ -f "$dir/$key.$suffix.refused" ]; then
  cat "$dir/$key.$suffix.refused" >&2
  exit 1
fi
if [ -f "$dir/$key.$suffix" ]; then
  cat "$dir/$key.$suffix"
  exit 0
fi
echo "the stub has no reply for $path" >&2
exit 1
"#;

fn install_stub() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        use std::os::unix::fs::PermissionsExt;
        let root = stub_root();
        std::fs::create_dir_all(root.join("replies")).unwrap();
        let script = root.join("gh");
        std::fs::write(&script, STUB).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: every test installs the stub before it starts a process, and `Once` makes the
        // others wait until PATH is in place.
        unsafe {
            std::env::set_var("PATH", format!("{}:{path}", root.display()));
            std::env::remove_var("GH_TOKEN");
            std::env::remove_var("GITHUB_TOKEN");
            std::env::remove_var("GH_HOST");
        }
    });
}

static HOSTS: AtomicU32 = AtomicU32::new(0);

struct Fixture {
    _temp: tempfile::TempDir,
    state: PathBuf,
    host: String,
}

impl Fixture {
    fn new() -> Self {
        install_stub();
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().canonicalize().unwrap().join("state");
        let host = format!("d{}.ghe.com", HOSTS.fetch_add(1, Ordering::Relaxed));
        std::fs::create_dir_all(stub_root().join("replies").join(&host)).unwrap();
        let family = state.join("pull_requests");
        std::fs::create_dir_all(&family).unwrap();
        std::fs::write(
            family.join(REGISTER_FILE),
            json!({"projects": [{
                "id": "p1",
                "title": "T3 Code",
                "root": temp.path().to_string_lossy(),
                "remoteUrl": format!("https://{host}/octo/code.git"),
            }]})
            .to_string(),
        )
        .unwrap();
        Self {
            _temp: temp,
            state,
            host,
        }
    }

    fn replies(&self) -> PathBuf {
        stub_root().join("replies").join(&self.host)
    }

    fn reply(&self, path: &str, accept: bool, body: &str) -> &Self {
        std::fs::write(self.replies().join(self.file(path, accept, "")), body).unwrap();
        self
    }

    fn refuse(&self, path: &str, accept: bool, stderr: &str) -> &Self {
        std::fs::write(
            self.replies().join(self.file(path, accept, ".refused")),
            stderr,
        )
        .unwrap();
        self
    }

    fn file(&self, path: &str, accept: bool, tail: &str) -> String {
        let key: String = format!("GET{path}")
            .chars()
            .map(|ch| if "/?=&".contains(ch) { '_' } else { ch })
            .collect();
        format!("{key}.{}{tail}", if accept { "diff" } else { "json" })
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.replies().join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| line.replace('\t', " | "))
            .collect()
    }

    async fn diff(&self, extra: Value) -> Result<Value, Value> {
        let mut payload = json!({
            "projectId": "p1",
            "host": self.host,
            "repository": "octo/code",
            "number": 7,
        });
        for (key, value) in extra.as_object().unwrap() {
            payload[key] = value.clone();
        }
        let input = DiffInput::decode(&payload).expect("a valid payload");
        read_diff(Path::new(&self.state), &input).await
    }
}

const WHOLE: &str =
    "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";

fn files(count: usize, first: usize) -> String {
    let rows: Vec<Value> = (first..first + count)
        .map(|index| {
            json!({
                "filename": format!("f{index}.txt"),
                "status": "modified",
                "additions": 1,
                "deletions": 0,
                "patch": "@@ -1 +1,2 @@\n x\n+y",
            })
        })
        .collect();
    Value::Array(rows).to_string()
}

#[tokio::test]
async fn a_small_diff_comes_back_whole() {
    let fixture = Fixture::new();
    fixture.reply("repos/octo/code/pulls/7", true, WHOLE);
    let result = fixture.diff(json!({})).await.unwrap();
    assert_eq!(
        result,
        json!({"patch": WHOLE, "truncated": false, "nextCursor": null})
    );
    assert_eq!(
        fixture.calls(),
        ["repos/octo/code/pulls/7 | Accept: application/vnd.github.diff"]
    );
}

#[tokio::test]
async fn a_diff_github_refuses_is_served_by_pages_of_files() {
    let fixture = Fixture::new();
    fixture
        .refuse(
            "repos/octo/code/pulls/7",
            true,
            "gh: Sorry, the diff exceeded the maximum number of files (HTTP 406)",
        )
        .reply(
            "repos/octo/code/pulls/7/files?per_page=30&page=1",
            false,
            &files(30, 0),
        )
        .reply(
            "repos/octo/code/pulls/7/files?per_page=30&page=2",
            false,
            &files(2, 30),
        );
    let first = fixture.diff(json!({})).await.unwrap();
    assert_eq!(first["nextCursor"], "2");
    assert_eq!(first["truncated"], false);
    assert!(first.get("withheldFilesReadable").is_none());
    assert!(first["patch"].as_str().unwrap().starts_with(
        "diff --git a/f0.txt b/f0.txt\n--- a/f0.txt\n+++ b/f0.txt\n@@ -1 +1,2 @@\n x\n+y\n"
    ));
    let second = fixture.diff(json!({"cursor": "2"})).await.unwrap();
    assert_eq!(second["nextCursor"], Value::Null);
    assert!(second["patch"].as_str().unwrap().contains("f31.txt"));
}

#[tokio::test]
async fn a_cursor_that_is_not_a_page_number_is_refused_before_any_read() {
    let fixture = Fixture::new();
    for cursor in ["0", "1e3", "-1", "12345678"] {
        let error = fixture.diff(json!({"cursor": cursor})).await.unwrap_err();
        assert_eq!(error["_tag"], "PullRequestOperationError", "{cursor}");
        assert_eq!(
            error["detail"],
            "The diff cursor was not one this pull request handed out."
        );
    }
    assert!(fixture.calls().is_empty());
}

#[tokio::test]
async fn a_withheld_file_is_cut_from_the_whole_diff() {
    let fixture = Fixture::new();
    fixture.reply("repos/octo/code/pulls/7", true, WHOLE);
    let found = fixture.diff(json!({"path": "a.txt"})).await.unwrap();
    assert_eq!(found["patch"], WHOLE);
    assert_eq!(found["truncated"], false);
    let missing = fixture.diff(json!({"path": "b.txt"})).await.unwrap_err();
    assert_eq!(missing["detail"], "GitHub's diff does not include b.txt.");
}

#[tokio::test]
async fn a_commit_must_be_one_the_change_request_lists() {
    let fixture = Fixture::new();
    let listed = "a".repeat(40);
    fixture
        .reply(
            "repos/octo/code/pulls/7/commits?per_page=100&page=1",
            false,
            &json!([{"sha": listed}, {"sha": "b".repeat(40)}]).to_string(),
        )
        .reply(
            &format!("repos/octo/code/commits/{listed}?per_page=30&page=1"),
            false,
            &json!({"files": [{"filename": "n.txt", "status": "added", "additions": 1, "deletions": 0, "patch": "@@ -0,0 +1 @@\n+n"}]}).to_string(),
        );
    let result = fixture.diff(json!({"commit": "AAAAAAA"})).await.unwrap();
    assert_eq!(result["withheldFilesReadable"], true);
    assert_eq!(result["nextCursor"], Value::Null);
    assert!(result["patch"].as_str().unwrap().starts_with(
        "diff --git a/n.txt b/n.txt\nnew file mode 100644\n--- /dev/null\n+++ b/n.txt\n"
    ));
    let unlisted = fixture
        .diff(json!({"commit": "cccccccc"}))
        .await
        .unwrap_err();
    assert_eq!(unlisted["reason"], "not-found");
    assert_eq!(
        unlisted["detail"],
        "This commit is not part of the change request."
    );
    let short = fixture.diff(json!({"commit": "aaa"})).await.unwrap_err();
    assert_eq!(short["reason"], "not-found");
}

#[tokio::test]
async fn a_change_request_that_does_not_exist_is_reported_as_gone() {
    let fixture = Fixture::new();
    fixture.refuse("repos/octo/code/pulls/7", true, "gh: Not Found (HTTP 404)");
    let error = fixture.diff(json!({})).await.unwrap_err();
    assert_eq!(error["reason"], "not-found");
    assert_eq!(error["_tag"], "PullRequestOperationError");
}

#[test]
fn the_http_route_authenticates_decodes_and_answers_the_tagged_error() {
    let dirs = harness::dirs();
    harness::pin_signing_key(&dirs.state);
    let server = harness::launch(&dirs);
    let host = server.address.to_string();
    let origin = format!("http://{host}");
    let post = |extra: &[(&str, &str)], body: &str| {
        harness::http(
            server.address,
            "POST",
            "/api/pull-requests/diff",
            extra,
            "application/json",
            body,
        )
    };
    let anonymous = post(&[], "{}");
    assert_eq!(anonymous.status, 401, "{}", anonymous.body);
    assert_eq!(anonymous.json()["_tag"], "EnvironmentAuthInvalidError");

    let cookie = harness::pair_cookie(&server);
    let headers = [("Cookie", cookie.as_str()), ("Origin", origin.as_str())];
    let undecodable = post(&headers, r#"{"projectId": "p1"}"#);
    assert_eq!(undecodable.status, 400, "{}", undecodable.body);
    assert_eq!(undecodable.json()["_tag"], "HttpApiDecodeError");

    let unregistered = post(
        &headers,
        r#"{"projectId":"p1","host":"github.com","repository":"octo/code","number":1}"#,
    );
    assert_eq!(unregistered.status, 503, "{}", unregistered.body);
    assert_eq!(unregistered.json()["_tag"], "PullRequestUnavailableError");
}
