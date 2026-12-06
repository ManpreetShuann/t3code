//! Behavior tests for the forge family. Nothing here touches the network or a
//! real credential: `gh` and `curl` are stub scripts on PATH that answer from
//! rules the test writes, every repository is a temp dir, and Git never reads
//! the machine's own configuration.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Once};

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, source_control};
use tempfile::TempDir;

const ALL_SCOPES: [&str; 3] = [
    "orchestration:read",
    "source-control:write",
    "settings:write",
];

/// PATH and the other variables a stub needs are process-wide, so only one
/// test at a time may hold them.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static REAL_PATH: LazyLock<String> =
    LazyLock::new(|| std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()));

fn isolate_git() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: every test sets this before it starts a process, and `Once`
        // makes the others wait until the variables are set.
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

const STUB: &str = r#"#!/bin/sh
dir=$(dirname "$0")
body=$(cat)
printf '%s\n' "$*" >> "$dir/calls.log"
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
printf 'HTTP/1.1 599 No Stub\r\n\r\n{"message":"no stub rule"}\n'
exit 0
"#;

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    stub: PathBuf,
    rules: AtomicUsize,
    ctx: ServiceContext,
}

impl Fixture {
    /// A workspace, a stub `gh` and `curl` on PATH, and no credential anywhere.
    fn new() -> Self {
        isolate_git();
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().canonicalize().expect("canonical temp dir");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let stub = root.join("bin");
        std::fs::create_dir_all(stub.join("rules")).expect("stub dir");
        for tool in ["gh", "curl"] {
            let path = stub.join(tool);
            std::fs::write(&path, STUB).expect("write stub");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                    .expect("stub is executable");
            }
        }
        // SAFETY: the caller holds GATE, so no other test of this binary reads
        // or writes the environment meanwhile.
        unsafe {
            std::env::set_var(
                "PATH",
                format!("{}:{}", stub.to_string_lossy(), REAL_PATH.as_str()),
            );
            std::env::remove_var("GH_HOST");
            std::env::remove_var("GH_TOKEN");
            std::env::remove_var("GITHUB_TOKEN");
            std::env::remove_var("T3CODE_FEATURE_FLAGS");
            std::env::remove_var("T3CODE_LINEAR_API_URL");
        }
        Self {
            ctx: ServiceContext {
                state_dir: root.join("state"),
                workspace_root: workspace,
                granted_scopes: ALL_SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            },
            root,
            stub,
            rules: AtomicUsize::new(0),
            _temp: temp,
        }
    }

    /// Answers any call whose argv and body contain `pattern` with this exact
    /// text. Rules are tried in the order they were added.
    fn answers(&self, pattern: &str, text: &str) {
        let at = self.rules.fetch_add(1, Ordering::SeqCst);
        let path = self.stub.join("rules").join(format!("{at:03}.rule"));
        std::fs::write(&path, format!("{pattern}\n{text}")).expect("write rule");
    }

    /// Answers a `gh api` or `curl` call with one HTTP response.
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

    fn calls(&self) -> String {
        std::fs::read_to_string(self.stub.join("calls.log")).unwrap_or_default()
    }

    /// The workspace as a git repository with one GitHub remote.
    fn repo(&self, remote: &str) -> PathBuf {
        let path = self.ctx.workspace_root.clone();
        git(&path, &["init", "-q", "-b", "main"]);
        std::fs::write(path.join("README.md"), "hello\n").expect("write");
        git(&path, &["add", "README.md"]);
        git(&path, &["commit", "-q", "-m", "Initial commit"]);
        git(&path, &["remote", "add", "origin", remote]);
        path
    }

    fn sign_in(&self, host: &str, token: &str) {
        let dir = self.ctx.state_dir.join("source_control");
        std::fs::create_dir_all(&dir).expect("state dir");
        std::fs::write(
            dir.join("github-sign-ins.json"),
            json!({ host: { "accessToken": token } }).to_string(),
        )
        .expect("write session");
    }

    fn feature_flags(&self, value: &str) {
        // SAFETY: the caller holds GATE.
        unsafe { std::env::set_var("T3CODE_FEATURE_FLAGS", value) };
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

fn text(path: &Path) -> &str {
    path.to_str().expect("utf-8 temp path")
}

/// A GitHub issue ref for the stubbed repository.
fn issue_ref() -> Value {
    json!({
        "projectId": "p1",
        "tracker": "github",
        "host": "github.com",
        "scope": "owner/repo",
        "key": "12",
    })
}

const REPOSITORY_JSON: &str = r#"{
  "full_name": "owner/repo",
  "html_url": "https://github.com/owner/repo",
  "ssh_url": "git@github.com:owner/repo.git"
}"#;

// ---------------------------------------------------------------- routing and permissions

#[tokio::test]
async fn other_families_tags_are_not_owned() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    for tag in [
        "pullRequests.list",
        "vcs.status",
        "settings.read",
        "server.discover",
        "issues.unknown",
    ] {
        assert!(
            source_control::dispatch(&fixture.ctx, tag, &json!({}))
                .await
                .is_none(),
            "{tag} must be left to another family"
        );
    }
}

#[tokio::test]
async fn every_owned_method_needs_its_scope() {
    let _gate = GATE.lock().await;
    let mut fixture = Fixture::new();
    fixture.ctx.granted_scopes = Vec::new();
    let expected = [
        ("server.discoverSourceControl", "orchestration:read"),
        ("sourceControl.lookupRepository", "orchestration:read"),
        ("sourceControl.cloneRepository", "source-control:write"),
        ("sourceControl.publishRepository", "source-control:write"),
        ("sourceControl.signInStart", "settings:write"),
        ("sourceControl.signInWait", "settings:write"),
        ("sourceControl.signInCancel", "settings:write"),
        ("sourceControl.appAccess", "orchestration:read"),
        ("sourceControl.starred", "orchestration:read"),
        ("sourceControl.star", "source-control:write"),
        ("issueTrackers.list", "orchestration:read"),
        ("issueTrackers.connect", "settings:write"),
        ("issueTrackers.bindProject", "settings:write"),
        ("issues.list", "orchestration:read"),
        ("issues.detail", "orchestration:read"),
        ("issues.comments", "orchestration:read"),
        ("issues.templates", "orchestration:read"),
        ("issues.candidates", "orchestration:read"),
        ("issues.linkedThreads", "orchestration:read"),
        ("issues.create", "source-control:write"),
        ("issues.comment", "source-control:write"),
        ("issues.update", "source-control:write"),
        ("issues.setState", "source-control:write"),
        ("issues.react", "source-control:write"),
    ];
    assert_eq!(expected.len(), 24);
    for (tag, scope) in expected {
        let error = fixture.fail(tag, json!({})).await;
        assert_eq!(
            error["_tag"], "EnvironmentAuthorizationError",
            "{tag} must refuse without a scope"
        );
        assert_eq!(
            error["requiredPermission"],
            json!(scope),
            "{tag} wants {scope}"
        );
    }
}

#[tokio::test]
async fn a_payload_that_does_not_decode_is_refused() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    let error = fixture
        .fail("sourceControl.lookupRepository", json!({ "provider": "" }))
        .await;
    assert_eq!(error["_tag"], "RpcInvalidPayload");
    assert_eq!(error["method"], "sourceControl.lookupRepository");
}

// ---------------------------------------------------------------- discovery

#[tokio::test]
async fn discovery_reports_the_tools_and_the_github_account() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.answers("--version", "gh version 2.62.0 (2025-01-01)\n");
    fixture.answers(
        "auth status",
        r#"{"hosts":{"github.com":[{"host":"github.com","login":"ada","state":"success","active":true}]}}"#,
    );
    fixture.http("-- user", 200, r#"{"login":"ada"}"#);
    let discovered = fixture.ok("server.discoverSourceControl", json!({})).await;

    let systems = discovered["versionControlSystems"]
        .as_array()
        .expect("array");
    let git = systems
        .iter()
        .find(|item| item["kind"] == "git")
        .expect("git");
    assert_eq!(git["status"], "available");
    assert_eq!(git["implemented"], json!(true));
    let jj = systems
        .iter()
        .find(|item| item["kind"] == "jj")
        .expect("jj");
    assert_eq!(jj["implemented"], json!(false));

    let providers = discovered["sourceControlProviders"]
        .as_array()
        .expect("array");
    assert_eq!(providers.len(), 9);
    let github = &providers[0];
    assert_eq!(github["kind"], "github");
    assert_eq!(github["status"], "available");
    assert_eq!(github["auth"]["status"], "authenticated");
    assert_eq!(
        github["auth"]["account"],
        json!({ "_tag": "Some", "value": "ada" })
    );
    // A provider whose CLI is absent is reported missing, never signed in.
    let gitlab = providers
        .iter()
        .find(|item| item["kind"] == "gitlab")
        .expect("gitlab");
    assert_eq!(gitlab["status"], "missing");
}

#[tokio::test]
async fn discovery_prefers_the_token_in_the_environment() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    // A token variable outranks the gh login, so discovery reports where the
    // credential came from. The value is never read, only its name.
    // SAFETY: the test holds GATE.
    unsafe { std::env::set_var("GH_TOKEN", "not-a-real-token") };
    fixture.answers("--version", "gh version 2.62.0\n");
    fixture.answers(
        "auth status",
        r#"{"hosts":{"github.com":[{"host":"github.com","login":"bot","state":"success","active":true,"tokenSource":"GH_TOKEN"}]}}"#,
    );
    fixture.http("-- user", 200, r#"{"login":"bot"}"#);
    let discovered = fixture.ok("server.discoverSourceControl", json!({})).await;
    let github = &discovered["sourceControlProviders"][0];
    assert_eq!(github["auth"]["status"], "authenticated");
    assert_eq!(
        github["auth"]["detail"]["value"],
        "Using GH_TOKEN from the server environment; it overrides the account chosen in Settings."
    );
}

// ---------------------------------------------------------------- repositories

#[tokio::test]
async fn a_repository_is_looked_up_by_name() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http("-- repos/owner/repo", 200, REPOSITORY_JSON);
    let found = fixture
        .ok(
            "sourceControl.lookupRepository",
            json!({ "provider": "github", "repository": "owner/repo" }),
        )
        .await;
    assert_eq!(
        found,
        json!({
            "provider": "github",
            "nameWithOwner": "owner/repo",
            "url": "https://github.com/owner/repo",
            "sshUrl": "git@github.com:owner/repo.git",
        })
    );
    assert!(fixture.calls().contains("--hostname github.com"));
}

#[tokio::test]
async fn a_repository_nobody_can_see_is_named_in_the_refusal() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http("-- repos/owner/secret", 404, r#"{"message":"Not Found"}"#);
    let error = fixture
        .fail(
            "sourceControl.lookupRepository",
            json!({ "provider": "github", "repository": "owner/secret" }),
        )
        .await;
    assert_eq!(error["_tag"], "SourceControlRepositoryError");
    assert_eq!(error["operation"], "lookupRepository");
    assert!(
        error["detail"]
            .as_str()
            .expect("detail")
            .starts_with("No repository named owner/secret"),
        "{}",
        error["detail"]
    );
}

#[tokio::test]
async fn an_unregistered_provider_is_refused_without_quoting_the_forge() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    // Driver choice by provider: GitLab has a driver of its own now, so a provider with none is
    // named here instead.
    let error = fixture
        .fail(
            "sourceControl.lookupRepository",
            json!({ "provider": "azure-devops", "repository": "owner/repo" }),
        )
        .await;
    assert_eq!(
        error["detail"],
        "The source control operation could not be completed."
    );
    let unknown = fixture
        .fail(
            "sourceControl.lookupRepository",
            json!({ "provider": "unknown", "repository": "owner/repo" }),
        )
        .await;
    assert_eq!(
        unknown["detail"],
        "Choose a source control provider before continuing."
    );
}

#[tokio::test]
async fn a_repository_is_cloned_from_a_url() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    let origin = fixture.root.join("origin.git");
    git(
        &fixture.root,
        &["init", "-q", "--bare", "-b", "main", text(&origin)],
    );
    let seed = fixture.root.join("seed");
    std::fs::create_dir_all(&seed).expect("seed dir");
    git(&seed, &["init", "-q", "-b", "main"]);
    std::fs::write(seed.join("README.md"), "hello\n").expect("write");
    git(&seed, &["add", "README.md"]);
    git(&seed, &["commit", "-q", "-m", "Initial commit"]);
    git(&seed, &["remote", "add", "origin", text(&origin)]);
    git(&seed, &["push", "-q", "origin", "main"]);

    let destination = fixture.root.join("clone");
    let cloned = fixture
        .ok(
            "sourceControl.cloneRepository",
            json!({ "remoteUrl": text(&origin), "destinationPath": text(&destination) }),
        )
        .await;
    assert_eq!(cloned["cwd"], json!(text(&destination)));
    assert_eq!(cloned["repository"], Value::Null);
    assert!(destination.join("README.md").is_file());
}

#[tokio::test]
async fn a_clone_checks_the_destination_first() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    let taken = fixture.root.join("taken");
    std::fs::create_dir_all(&taken).expect("dir");
    std::fs::write(taken.join("file"), "x").expect("write");
    let error = fixture
        .fail(
            "sourceControl.cloneRepository",
            json!({ "remoteUrl": "https://github.com/owner/repo.git", "destinationPath": text(&taken) }),
        )
        .await;
    assert_eq!(
        error["detail"],
        "Destination path already exists and is not empty."
    );
    let nothing = fixture
        .fail(
            "sourceControl.cloneRepository",
            json!({ "destinationPath": text(&fixture.root.join("empty")) }),
        )
        .await;
    assert_eq!(
        nothing["detail"],
        "Enter a repository path or clone URL before cloning."
    );
}

#[tokio::test]
async fn a_clone_that_git_refuses_quotes_no_credential() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    let destination = fixture.root.join("nope");
    let error = fixture
        .fail(
            "sourceControl.cloneRepository",
            json!({
                "remoteUrl": text(&fixture.root.join("missing.git")),
                "destinationPath": text(&destination),
            }),
        )
        .await;
    let detail = error["detail"].as_str().expect("detail");
    assert!(!detail.is_empty());
    assert!(!detail.contains("ghp_"), "{detail}");
}

#[tokio::test]
async fn a_checkout_is_published_to_a_new_repository() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    let remote = fixture.root.join("published.git");
    git(
        &fixture.root,
        &["init", "-q", "--bare", "-b", "main", text(&remote)],
    );
    let checkout = fixture.root.join("checkout");
    std::fs::create_dir_all(&checkout).expect("dir");
    git(&checkout, &["init", "-q", "-b", "main"]);
    std::fs::write(checkout.join("README.md"), "hello\n").expect("write");
    git(&checkout, &["add", "README.md"]);
    git(&checkout, &["commit", "-q", "-m", "Initial commit"]);
    // The created repository's web URL is a local bare repository, so the push
    // is real and reaches nothing outside the test.
    fixture.http(
        "-- user/repos",
        201,
        &json!({
            "full_name": "owner/published",
            "html_url": text(&remote),
            "ssh_url": "git@github.com:owner/published.git",
        })
        .to_string(),
    );
    let published = fixture
        .ok(
            "sourceControl.publishRepository",
            json!({
                "cwd": text(&checkout),
                "provider": "github",
                "repository": "published",
                "visibility": "private",
                "protocol": "https",
            }),
        )
        .await;
    assert_eq!(published["status"], "pushed");
    assert_eq!(published["remoteName"], "origin");
    assert_eq!(published["branch"], "main");
    assert_eq!(published["repository"]["nameWithOwner"], "owner/published");
    assert_eq!(git(&remote, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
}

#[tokio::test]
async fn starring_reads_only_a_no_content_answer() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http("-- user/starred/owner/repo", 204, "");
    let payload = json!({ "provider": "github", "host": "github.com", "repository": "owner/repo" });
    assert_eq!(
        fixture.ok("sourceControl.starred", payload.clone()).await,
        json!(true)
    );
    assert_eq!(fixture.ok("sourceControl.star", payload).await, json!(true));
    assert!(fixture.calls().contains("--method PUT"));

    // A repository the token cannot star, and a name that is not owner/repo,
    // both read as false rather than failing.
    let other = Fixture::new();
    other.http(
        "-- user/starred/owner/other",
        404,
        r#"{"message":"Not Found"}"#,
    );
    assert_eq!(
        other
            .ok(
                "sourceControl.starred",
                json!({ "provider": "github", "host": "github.com", "repository": "owner/other" }),
            )
            .await,
        json!(false)
    );
    assert_eq!(
        other
            .ok(
                "sourceControl.starred",
                json!({ "provider": "github", "host": "github.com", "repository": "owner" }),
            )
            .await,
        json!(false)
    );
}

#[tokio::test]
async fn app_access_reports_what_the_sign_in_reaches() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.feature_flags("github_app_client_id=Iv1.test");
    let payload = json!({ "provider": "github", "host": "github.com", "repository": "owner/repo" });
    // With no sign-in the answer is signed-out, whatever the forge would say.
    assert_eq!(
        fixture.ok("sourceControl.appAccess", payload.clone()).await,
        json!({ "status": "signed-out" })
    );

    let signed_in = Fixture::new();
    signed_in.feature_flags("github_app_client_id=Iv1.test");
    signed_in.sign_in("github.com", "not-a-real-token");
    // The narrower path is written first, so each rule answers its own call.
    signed_in.http(
        "api.github.com/user/installations/1/repositories",
        200,
        r#"{"repositories":[{"full_name":"owner/repo"}]}"#,
    );
    signed_in.http(
        "api.github.com/user/installations",
        200,
        r#"{"installations":[{"id":1,"account":{"login":"Owner"},"repository_selection":"selected"}]}"#,
    );
    assert_eq!(
        signed_in
            .ok("sourceControl.appAccess", payload.clone())
            .await,
        json!({ "status": "covered" })
    );
    assert_eq!(
        signed_in
            .ok(
                "sourceControl.appAccess",
                json!({
                    "provider": "github",
                    "host": "github.com",
                    "repository": "elsewhere/repo",
                }),
            )
            .await,
        json!({ "status": "not-covered" })
    );
}

// ---------------------------------------------------------------- sign-in

#[tokio::test]
async fn a_sign_in_is_unsupported_without_the_app_client_id() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    let error = fixture
        .fail(
            "sourceControl.signInStart",
            json!({ "provider": "github", "host": "github.com" }),
        )
        .await;
    assert_eq!(error["_tag"], "SourceControlSignInError");
    assert_eq!(error["reason"], "unsupported");
    assert_eq!(
        error["detail"],
        "This server is not set up to sign in with T3 Code for GitHub."
    );
    let other_provider = fixture
        .fail(
            "sourceControl.signInStart",
            json!({ "provider": "gitlab", "host": "gitlab.com" }),
        )
        .await;
    assert_eq!(
        other_provider["detail"],
        "This server cannot sign in to gitlab. Use a token or the host's CLI."
    );
}

#[tokio::test]
async fn a_sign_in_only_signs_in_to_the_app_host() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.feature_flags("github_app_client_id=Iv1.test");
    let error = fixture
        .fail(
            "sourceControl.signInStart",
            json!({ "provider": "github", "host": "ghe.example.com" }),
        )
        .await;
    assert_eq!(error["reason"], "unsupported");
    assert_eq!(
        error["detail"],
        "T3 Code for GitHub only signs in to github.com. Use a token or the GitHub CLI for ghe.example.com."
    );
}

#[tokio::test]
async fn a_device_flow_sign_in_runs_to_an_account() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.feature_flags("github_app_client_id=Iv1.test");
    fixture.http(
        "github.com/login/device/code",
        200,
        r#"{"device_code":"dc_1","user_code":"WXYZ-1234","verification_uri":"https://github.com/login/device","expires_in":900,"interval":1}"#,
    );
    fixture.http(
        "github.com/login/oauth/access_token",
        200,
        r#"{"access_token":"gho_new","expires_in":28800,"refresh_token":"ghr_new","refresh_token_expires_in":15897600}"#,
    );
    fixture.http("api.github.com/user", 200, r#"{"login":"ada"}"#);
    let input = json!({ "provider": "github", "host": "github.com" });
    let prompt = fixture.ok("sourceControl.signInStart", input.clone()).await;
    assert_eq!(prompt["userCode"], "WXYZ-1234");
    assert_eq!(prompt["verificationUri"], "https://github.com/login/device");
    assert!(prompt["expiresAt"].as_i64().expect("expiresAt") > 0);

    let result = fixture.ok("sourceControl.signInWait", input.clone()).await;
    assert_eq!(result, json!({ "account": "ada" }));
    // The session is this family's own, written for the app host alone.
    let stored = std::fs::read_to_string(
        fixture
            .ctx
            .state_dir
            .join("source_control")
            .join("github-sign-ins.json"),
    )
    .expect("session file");
    assert!(stored.contains("gho_new"), "{stored}");

    // Waiting again, with nothing in progress, says so rather than hanging.
    let again = fixture.fail("sourceControl.signInWait", input).await;
    assert_eq!(again["reason"], "not-started");
}

#[tokio::test]
async fn a_cancelled_sign_in_signs_nothing_in() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.feature_flags("github_app_client_id=Iv1.test");
    fixture.http(
        "github.com/login/device/code",
        200,
        r#"{"device_code":"dc_2","user_code":"ABCD-5678","verification_uri":"https://github.com/login/device","expires_in":900,"interval":5}"#,
    );
    let input = json!({ "provider": "github", "host": "github.com" });
    fixture.ok("sourceControl.signInStart", input.clone()).await;
    assert_eq!(
        fixture
            .ok("sourceControl.signInCancel", input.clone())
            .await,
        Value::Null
    );
    let error = fixture.fail("sourceControl.signInWait", input).await;
    assert_eq!(error["reason"], "not-started");
    assert!(
        !fixture
            .ctx
            .state_dir
            .join("source_control")
            .join("github-sign-ins.json")
            .exists()
    );
}

// ---------------------------------------------------------------- issue trackers

#[tokio::test]
async fn both_standalone_trackers_start_disconnected() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    let listed = fixture.ok("issueTrackers.list", json!({})).await;
    let trackers = listed["trackers"].as_array().expect("array");
    assert_eq!(trackers.len(), 2);
    assert_eq!(trackers[0]["tracker"], "linear");
    assert_eq!(trackers[0]["displayName"], "Linear");
    assert_eq!(trackers[0]["connected"], json!(false));
    assert_eq!(trackers[0]["account"], Value::Null);
    assert_eq!(trackers[0]["scopes"], json!([]));
    assert_eq!(trackers[1]["tracker"], "jira");
    assert_eq!(trackers[1]["credential"]["fields"][0]["key"], "site");
    assert_eq!(listed["bindings"], json!({}));
}

#[tokio::test]
async fn a_linear_key_is_checked_before_it_is_stored() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    // SAFETY: the test holds GATE.
    unsafe { std::env::set_var("T3CODE_LINEAR_API_URL", "https://linear.test/graphql") };
    fixture.http(
        "linear.test/graphql",
        200,
        r#"{"data":{"viewer":{"id":"u1","displayName":"ada","name":"Ada"},"organization":{"urlKey":"acme"},"teams":{"nodes":[{"id":"t1","key":"ENG","name":"Engineering"}]}}}"#,
    );
    let connected = fixture
        .ok(
            "issueTrackers.connect",
            json!({ "tracker": "linear", "token": "lin_api_test" }),
        )
        .await;
    assert_eq!(connected["connected"], json!(true));
    assert_eq!(connected["account"], "ada");
    assert_eq!(connected["workspace"], "acme");
    assert_eq!(
        connected["scopes"],
        json!([{ "key": "ENG", "name": "Engineering" }])
    );

    let listed = fixture.ok("issueTrackers.list", json!({})).await;
    assert_eq!(listed["trackers"][0]["account"], "ada");

    // A project is bound to one of the scopes the key reaches.
    assert_eq!(
        fixture
            .ok(
                "issueTrackers.bindProject",
                json!({
                    "projectId": "p1",
                    "binding": { "tracker": "linear", "scope": "ENG", "additionalScopes": ["OPS"] },
                }),
            )
            .await,
        Value::Null
    );
    let bound = fixture.ok("issueTrackers.list", json!({})).await;
    assert_eq!(bound["bindings"]["p1"]["scope"], "ENG");
    assert_eq!(bound["bindings"]["p1"]["additionalScopes"], json!(["OPS"]));

    // Disconnecting takes the credential and the binding with it.
    let disconnected = fixture
        .ok(
            "issueTrackers.connect",
            json!({ "tracker": "linear", "token": Value::Null }),
        )
        .await;
    assert_eq!(disconnected["connected"], json!(false));
    let after = fixture.ok("issueTrackers.list", json!({})).await;
    assert_eq!(after["bindings"], json!({}));
}

#[tokio::test]
async fn a_key_linear_rejects_is_a_rejected_connection() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    // SAFETY: the test holds GATE.
    unsafe { std::env::set_var("T3CODE_LINEAR_API_URL", "https://linear.test/graphql") };
    fixture.http(
        "linear.test/graphql",
        401,
        r#"{"errors":[{"message":"Authentication required","extensions":{"code":"AUTHENTICATION_ERROR"}}]}"#,
    );
    let error = fixture
        .fail(
            "issueTrackers.connect",
            json!({ "tracker": "linear", "token": "lin_api_bad" }),
        )
        .await;
    assert_eq!(error["_tag"], "IssueTrackerConnectionError");
    assert_eq!(error["reason"], "rejected");
    assert_eq!(error["detail"], "Linear rejected the API key.");
    // Nothing was stored, so the tracker is still disconnected.
    let listed = fixture.ok("issueTrackers.list", json!({})).await;
    assert_eq!(listed["trackers"][0]["connected"], json!(false));
}

#[tokio::test]
async fn a_jira_token_is_checked_against_the_site() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http(
        "acme.atlassian.net/rest/api/3/myself",
        200,
        r#"{"accountId":"a1","displayName":"Ada Lovelace","emailAddress":"ada@example.invalid"}"#,
    );
    fixture.http(
        "acme.atlassian.net/rest/api/3/project/search",
        200,
        r#"{"values":[{"key":"ENG","name":"Engineering"}]}"#,
    );
    let connected = fixture
        .ok(
            "issueTrackers.connect",
            json!({
                "tracker": "jira",
                "token": "jira_token",
                "fields": { "site": "acme", "email": "ada@example.invalid" },
            }),
        )
        .await;
    assert_eq!(connected["account"], "Ada Lovelace");
    assert_eq!(connected["workspace"], "acme.atlassian.net");
    assert_eq!(connected["fields"]["site"], "acme");
    // The site is https only, so the basic credential never rides on http.
    assert!(fixture.calls().contains("https://acme.atlassian.net"));
    let bad_site = fixture
        .fail(
            "issueTrackers.connect",
            json!({
                "tracker": "jira",
                "token": "jira_token",
                "fields": { "site": "http://acme.atlassian.net", "email": "ada@example.invalid" },
            }),
        )
        .await;
    assert_eq!(
        bad_site["detail"],
        "Enter the Jira site as yourteam.atlassian.net."
    );
}

#[tokio::test]
async fn a_binding_cannot_name_an_account_the_server_never_saved() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    let error = fixture
        .fail(
            "issueTrackers.bindProject",
            json!({
                "projectId": "p1",
                "binding": { "tracker": "linear", "accountId": "nope", "scope": "ENG" },
            }),
        )
        .await;
    assert_eq!(error["detail"], "This account is not saved on the server.");
    let unknown = fixture
        .fail(
            "issueTrackers.bindProject",
            json!({
                "projectId": "p1",
                "binding": { "tracker": "notion", "scope": "ENG" },
            }),
        )
        .await;
    assert_eq!(unknown["reason"], "unknown-tracker");
}

// ---------------------------------------------------------------- issues

const SEARCH_ANSWER: &str = r#"{"data":{"search":{
  "pageInfo":{"hasNextPage":true,"endCursor":"Y3Vyc29y"},
  "nodes":[{
    "__typename":"Issue","number":12,"title":"A bug",
    "url":"https://github.com/owner/repo/issues/12","state":"OPEN","stateReason":null,
    "createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-02T00:00:00Z","closedAt":null,
    "author":{"login":"ada","name":"Ada","avatarUrl":null},
    "assignees":{"nodes":[]},"labels":{"nodes":[{"name":"bug","color":"ff0000"}]},
    "comments":{"totalCount":2}
  }]
}}}"#;

#[tokio::test]
async fn a_listing_reads_every_github_remote_of_the_project() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.repo("https://github.com/owner/repo.git");
    fixture.http("query IssueSearch", 200, SEARCH_ANSWER);
    let listed = fixture
        .ok("issues.list", json!({ "state": "open", "projectId": "p1" }))
        .await;
    assert_eq!(listed["entries"].as_array().expect("array").len(), 1);
    let entry = &listed["entries"][0];
    assert_eq!(entry["key"], "12");
    assert_eq!(entry["displayKey"], "#12");
    assert_eq!(entry["tracker"], "github");
    assert_eq!(entry["host"], "github.com");
    assert_eq!(entry["scope"], "owner/repo");
    assert_eq!(entry["projectId"], "p1");
    assert_eq!(entry["projectTitle"], "workspace");
    assert_eq!(entry["commentCount"], json!(2));
    assert_eq!(listed["trackers"][0]["configured"], json!(true));
    assert_eq!(listed["trackers"][0]["capabilities"]["search"], json!(true));
    assert_eq!(
        listed["nextCursors"],
        json!({ "github.com owner/repo": "Y3Vyc29y" })
    );
    assert_eq!(
        listed["scopes"],
        json!([{ "projectId": "p1", "tracker": "github", "host": "github.com", "scope": "owner/repo" }])
    );
    // The search is the one the GitHub tracker would send.
    assert!(fixture.calls().contains("--hostname github.com"));
}

#[tokio::test]
async fn a_listing_reports_a_scope_it_could_not_read() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.repo("https://github.com/owner/repo.git");
    fixture.http("query IssueSearch", 401, r#"{"message":"Bad credentials"}"#);
    let listed = fixture
        .ok("issues.list", json!({ "state": "all", "projectId": "p1" }))
        .await;
    assert_eq!(listed["entries"], json!([]));
    assert_eq!(listed["errors"][0]["projectId"], "p1");
    assert_eq!(
        listed["errors"][0]["message"],
        "This tracker has no working credentials."
    );
}

#[tokio::test]
async fn a_bound_standalone_tracker_is_read_through_its_own_driver() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    // SAFETY: the test holds GATE.
    unsafe { std::env::set_var("T3CODE_LINEAR_API_URL", "https://linear.test/graphql") };
    fixture.http(
        "query T3Viewer",
        200,
        r#"{"data":{"viewer":{"id":"u1","displayName":"ada"},"organization":{"urlKey":"acme"},"teams":{"nodes":[{"id":"t1","key":"ENG","name":"Engineering"}]}}}"#,
    );
    fixture.http(
        "query T3Issues(",
        200,
        r#"{"data":{"issues":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}"#,
    );
    fixture.http(
        "query T3Issue(",
        200,
        r#"{"data":{"issue":{
          "id":"i1","identifier":"ENG-12","number":12,"title":"A bug",
          "url":"https://linear.app/acme/issue/ENG-12",
          "createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z",
          "state":{"id":"s1","name":"Todo","type":"unstarted","position":1},
          "team":{"key":"ENG","states":{"nodes":[
            {"id":"s1","name":"Todo","type":"unstarted","position":1}]}},
          "creator":{"id":"u1","name":"Ada","displayName":"ada"},
          "description":null,
          "comments":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}},
          "reactions":[],"attachments":{"nodes":[]},"history":{"nodes":[]}
        }}}"#,
    );
    fixture
        .ok(
            "issueTrackers.connect",
            json!({ "tracker": "linear", "token": "lin_api_test" }),
        )
        .await;
    fixture
        .ok(
            "issueTrackers.bindProject",
            json!({ "projectId": "p1", "binding": { "tracker": "linear", "scope": "ENG" } }),
        )
        .await;
    let listed = fixture
        .ok("issues.list", json!({ "state": "open", "projectId": "p1" }))
        .await;
    let linear = listed["trackers"]
        .as_array()
        .expect("array")
        .iter()
        .find(|tracker| tracker["tracker"] == "linear")
        .expect("linear row");
    assert_eq!(linear["configured"], json!(true));
    assert_eq!(linear["detail"], Value::Null);
    assert_eq!(linear["capabilities"]["reactions"], json!(true));
    assert_eq!(listed["errors"], json!([]));
    // Its issues are read through the tracker's own driver.
    let detail = fixture
        .ok(
            "issues.detail",
            json!({
                "projectId": "p1",
                "tracker": "linear",
                "scope": "ENG",
                "key": "ENG-12",
            }),
        )
        .await;
    assert_eq!(detail["key"], "ENG-12");
    assert_eq!(detail["tracker"], "linear");
    assert_eq!(detail["viewer"], "ada");
}

const DETAIL_ANSWER: &str = r#"{"data":{
  "viewer":{"login":"ada"},
  "repository":{"viewerPermission":"WRITE","issue":{
    "number":12,"title":"A bug","url":"https://github.com/owner/repo/issues/12",
    "state":"OPEN","stateReason":null,
    "createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-02T00:00:00Z","closedAt":null,
    "author":{"login":"ada","name":"Ada","avatarUrl":null},
    "assignees":{"nodes":[]},"labels":{"nodes":[]},
    "body":"It breaks","viewerCanUpdate":true,"viewerCanClose":true,"viewerCanReopen":false,
    "reactionGroups":[{"content":"THUMBS_UP","viewerHasReacted":true,
      "reactors":{"totalCount":1,"nodes":[{"login":"ada"}]}}],
    "comments":{"totalCount":1,"pageInfo":{"hasPreviousPage":true,"startCursor":"c1"},
      "nodes":[{"id":"IC_1","author":{"login":"bo","avatarUrl":null},"body":"Me too",
        "createdAt":"2026-01-02T00:00:00Z","url":"https://github.com/owner/repo/issues/12#c1",
        "reactionGroups":[]}]},
    "closedByPullRequestsReferences":{"nodes":[]},
    "timelineItems":{"nodes":[{"__typename":"ClosedEvent","id":"CE_1",
      "createdAt":"2026-01-02T01:00:00Z","actor":{"login":"ada","avatarUrl":null}}]}
  }}
}}"#;

#[tokio::test]
async fn an_issue_detail_carries_the_conversation_and_the_permissions() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.repo("https://github.com/owner/repo.git");
    fixture.http("query IssueDetail", 200, DETAIL_ANSWER);
    let detail = fixture.ok("issues.detail", issue_ref()).await;
    assert_eq!(detail["key"], "12");
    assert_eq!(detail["body"], "It breaks");
    assert_eq!(detail["projectTitle"], "workspace");
    assert_eq!(detail["writable"], json!(true));
    assert_eq!(detail["viewer"], "ada");
    assert_eq!(detail["capabilities"]["reactions"], json!(true));
    assert_eq!(detail["viewerPermissions"]["labels"], json!(true));
    assert_eq!(detail["states"].as_array().expect("array").len(), 4);
    assert_eq!(detail["comments"][0]["id"], "IC_1");
    assert_eq!(detail["commentsCursor"], "c1");
    assert_eq!(detail["events"][0]["kind"], "closed");
    // The viewer stays in the count but not in the actors.
    assert_eq!(detail["reactions"][0]["count"], json!(1));
    assert_eq!(detail["reactions"][0]["actors"], json!([]));
    assert_eq!(detail["reactions"][0]["viewerHasReacted"], json!(true));
}

#[tokio::test]
async fn an_issue_outside_the_project_is_read_only() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.repo("https://github.com/owner/repo.git");
    fixture.http("query IssueDetail", 200, DETAIL_ANSWER);
    let detail = fixture
        .ok(
            "issues.detail",
            json!({
                "projectId": "p1",
                "tracker": "github",
                "host": "github.com",
                "scope": "elsewhere/repo",
                "key": "12",
            }),
        )
        .await;
    assert_eq!(detail["writable"], json!(false));
}

#[tokio::test]
async fn an_issue_that_is_not_there_is_a_not_found() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http(
        "query IssueDetail",
        200,
        r#"{"data":{"viewer":{"login":"ada"},"repository":{"viewerPermission":"READ","issue":null}}}"#,
    );
    let error = fixture.fail("issues.detail", issue_ref()).await;
    assert_eq!(error["_tag"], "IssueOperationError");
    assert_eq!(error["reason"], "not-found");
    assert_eq!(
        error["detail"],
        "GitHub could not find the requested issue."
    );
}

#[tokio::test]
async fn older_comments_are_read_one_page_at_a_time() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http(
        "query IssueComments",
        200,
        r#"{"data":{"viewer":{"login":"ada"},"repository":{"issue":{"comments":{
          "pageInfo":{"hasPreviousPage":false,"startCursor":"c0"},
          "nodes":[{"id":"IC_0","author":{"login":"ada","avatarUrl":null},"body":"First",
            "createdAt":"2026-01-01T00:00:00Z","url":null,"reactionGroups":[]}]}}}}}"#,
    );
    let mut payload = issue_ref();
    payload["cursor"] = json!("c1");
    let page = fixture.ok("issues.comments", payload).await;
    assert_eq!(page["comments"][0]["id"], "IC_0");
    assert_eq!(page["comments"][0]["url"], Value::Null);
    assert_eq!(page["nextCursor"], Value::Null);
}

#[tokio::test]
async fn templates_come_with_whether_a_blank_issue_is_allowed() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http(
        "query IssueTemplates",
        200,
        r#"{"data":{"repository":{
          "templateDirectory":{"entries":[
            {"name":"config.yml","object":{"text":"blank_issues_enabled: false\ncontact_links: []\n","isTruncated":false}},
            {"name":"bug.md","object":{"text":"---\nname: Bug\n---\n","isTruncated":false}}
          ]},
          "issueTemplates":[{"filename":"bug.md","name":"Bug report","about":"Report a bug",
            "title":"[bug] ","body":"What happened?",
            "labels":{"nodes":[{"name":"bug"}]},"assignees":{"nodes":[{"login":"ada"}]}}]
        }}}"#,
    );
    let templates = fixture
        .ok(
            "issues.templates",
            json!({
                "projectId": "p1",
                "tracker": "github",
                "host": "github.com",
                "scope": "owner/repo",
            }),
        )
        .await;
    assert_eq!(templates["blankIssuesEnabled"], json!(false));
    assert_eq!(templates["templates"][0]["key"], "bug.md");
    assert_eq!(templates["templates"][0]["name"], "Bug report");
    assert_eq!(templates["templates"][0]["labels"], json!(["bug"]));
}

#[tokio::test]
async fn candidates_are_the_labels_and_assignable_people() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http(
        "query IssueCandidates",
        200,
        r#"{"data":{"repository":{
          "labels":{"pageInfo":{"hasNextPage":false},
            "nodes":[{"name":"bug","color":"ff0000","description":"Broken"}]},
          "assignableUsers":{"pageInfo":{"hasNextPage":true},
            "nodes":[{"login":"ada","name":"Ada","avatarUrl":null}]}
        }}}"#,
    );
    let candidates = fixture
        .ok(
            "issues.candidates",
            json!({
                "projectId": "p1",
                "tracker": "github",
                "host": "github.com",
                "scope": "owner/repo",
            }),
        )
        .await;
    assert_eq!(candidates["labels"][0]["name"], "bug");
    assert_eq!(candidates["assignees"][0]["id"], "ada");
    assert_eq!(candidates["truncated"], json!(true));
}

#[tokio::test]
async fn an_issue_is_filed_over_rest() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http(
        "-- repos/owner/repo/issues",
        201,
        r#"{"number":42,"html_url":"https://github.com/owner/repo/issues/42"}"#,
    );
    let created = fixture
        .ok(
            "issues.create",
            json!({
                "projectId": "p1",
                "tracker": "github",
                "host": "github.com",
                "scope": "owner/repo",
                "title": "It breaks",
                "body": "Steps to reproduce",
                "labels": ["bug"],
                "assignees": ["ada"],
            }),
        )
        .await;
    assert_eq!(
        created,
        json!({
            "key": "42",
            "displayKey": "#42",
            "url": "https://github.com/owner/repo/issues/42",
        })
    );
    assert!(fixture.calls().contains("--method POST"));
}

const NODE_ID_ANSWER: &str =
    r#"{"data":{"repository":{"issue":{"id":"I_1","state":"OPEN","stateReason":null}}}}"#;

#[tokio::test]
async fn a_comment_is_posted_after_the_issue_is_verified() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http("query IssueNodeId", 200, NODE_ID_ANSWER);
    fixture.http("-- repos/owner/repo/issues/12/comments", 201, r#"{"id":1}"#);
    let mut payload = issue_ref();
    payload["body"] = json!("Looking into it");
    assert_eq!(fixture.ok("issues.comment", payload).await, Value::Null);
    let calls = fixture.calls();
    assert!(
        calls.contains("repos/owner/repo/issues/12/comments"),
        "{calls}"
    );
}

#[tokio::test]
async fn an_update_refuses_when_github_drops_the_labels() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http("query IssueNodeId", 200, NODE_ID_ANSWER);
    fixture.http(
        "-- repos/owner/repo/issues/12",
        200,
        r#"{"number":12,"labels":[],"assignees":[]}"#,
    );
    let mut payload = issue_ref();
    payload["labels"] = json!(["bug"]);
    let error = fixture.fail("issues.update", payload).await;
    assert_eq!(error["_tag"], "IssueOperationError");
    assert_eq!(
        error["detail"],
        "GitHub did not apply the labels or assignees. Changing them needs triage access to the repository."
    );

    // The same write, applied, is a plain success.
    let applied = Fixture::new();
    applied.http("query IssueNodeId", 200, NODE_ID_ANSWER);
    applied.http(
        "-- repos/owner/repo/issues/12",
        200,
        r#"{"number":12,"labels":[{"name":"Bug"}],"assignees":[]}"#,
    );
    let mut payload = issue_ref();
    payload["labels"] = json!(["bug"]);
    assert_eq!(applied.ok("issues.update", payload).await, Value::Null);
}

#[tokio::test]
async fn a_state_change_only_uses_a_state_github_has() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http("query IssueNodeId", 200, NODE_ID_ANSWER);
    fixture.http(
        "-- repos/owner/repo/issues/12",
        200,
        r#"{"number":12,"state":"closed"}"#,
    );
    let mut payload = issue_ref();
    payload["state"] = json!("Not planned");
    assert_eq!(
        fixture.ok("issues.setState", payload.clone()).await,
        Value::Null
    );
    let calls = fixture.calls();
    assert!(calls.contains("--method PATCH"), "{calls}");

    payload["state"] = json!("Icebox");
    let error = fixture.fail("issues.setState", payload).await;
    assert_eq!(error["detail"], "A GitHub issue has no \"Icebox\" state.");
}

#[tokio::test]
async fn why_a_closed_issue_closed_cannot_be_rewritten() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http(
        "query IssueNodeId",
        200,
        r#"{"data":{"repository":{"issue":{"id":"I_1","state":"CLOSED","stateReason":"COMPLETED"}}}}"#,
    );
    let mut payload = issue_ref();
    payload["state"] = json!("Not planned");
    let error = fixture.fail("issues.setState", payload).await;
    assert_eq!(
        error["detail"],
        "GitHub cannot change why a closed issue was closed. Reopen it, then close it again."
    );
}

#[tokio::test]
async fn a_reaction_on_a_comment_proves_the_comment_belongs_to_the_issue() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http(
        "query IssueCommentScope",
        200,
        r#"{"data":{"repository":{"issue":{"id":"I_1"}},
          "node":{"__typename":"IssueComment","issue":{"id":"I_1"}}}}"#,
    );
    fixture.http(
        "mutation AddReaction",
        200,
        r#"{"data":{"addReaction":{"reaction":{"content":"THUMBS_UP"}}}}"#,
    );
    let mut payload = issue_ref();
    payload["subjectId"] = json!("IC_1");
    payload["content"] = json!("thumbs-up");
    payload["reacted"] = json!(true);
    assert_eq!(fixture.ok("issues.react", payload).await, Value::Null);

    let elsewhere = Fixture::new();
    elsewhere.http(
        "query IssueCommentScope",
        200,
        r#"{"data":{"repository":{"issue":{"id":"I_1"}},
          "node":{"__typename":"IssueComment","issue":{"id":"I_OTHER"}}}}"#,
    );
    let mut payload = issue_ref();
    payload["subjectId"] = json!("IC_9");
    payload["content"] = json!("eyes");
    payload["reacted"] = json!(true);
    let error = elsewhere.fail("issues.react", payload).await;
    assert_eq!(
        error["detail"],
        "The comment does not belong to the selected issue."
    );
}

#[tokio::test]
async fn a_reaction_on_the_issue_itself_is_removed_too() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    fixture.http("query IssueNodeId", 200, NODE_ID_ANSWER);
    fixture.http(
        "mutation RemoveReaction",
        200,
        r#"{"data":{"removeReaction":{"reaction":{"content":"EYES"}}}}"#,
    );
    let mut payload = issue_ref();
    payload["content"] = json!("eyes");
    payload["reacted"] = json!(false);
    assert_eq!(fixture.ok("issues.react", payload).await, Value::Null);
    assert!(fixture.calls().contains("graphql"));
}

#[tokio::test]
async fn linked_threads_are_not_served_by_this_family() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    let error = fixture.fail("issues.linkedThreads", issue_ref()).await;
    assert_eq!(error["_tag"], "IssueUnavailableError");
    assert_eq!(error["reason"], "tracker-unsupported");
}

#[tokio::test]
async fn a_missing_gh_is_the_tracker_being_unreadable() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    // SAFETY: the test holds GATE; the stub directory alone has no `gh`.
    unsafe {
        std::env::set_var("PATH", text(&fixture.root));
    }
    let error = fixture.fail("issues.detail", issue_ref()).await;
    assert_eq!(error["_tag"], "IssueUnavailableError");
    assert_eq!(error["reason"], "tool-missing");
    assert_eq!(error["tracker"], "github");
}

// ---------------------------------------------------------------- pinned wire fixtures

/// Where the pinned replies live. `tools/verify-source-control.mjs` decodes
/// each one with the original's own Effect schema, so a shape that drifts from
/// the TypeScript contract fails there as well as here.
fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(format!("source_control-{name}.json"))
}

/// Replaces what cannot be the same twice: the temp root, and the sign-in
/// deadline the server computes from the clock.
fn stabilize(value: &mut Value, root: &str) {
    match value {
        Value::String(text) => {
            if text.contains(root) {
                *text = text.replace(root, "/fixture/forge");
            }
        }
        Value::Array(items) => {
            for item in items {
                stabilize(item, root);
            }
        }
        Value::Object(fields) => {
            for (key, field) in fields.iter_mut() {
                if key == "expiresAt" && field.is_number() {
                    *field = json!(1_800_000_000_000_i64);
                    continue;
                }
                stabilize(field, root);
            }
        }
        _ => {}
    }
}

/// Compares a reply with the pinned fixture, or writes it when
/// `UPDATE_SOURCE_CONTROL_FIXTURES` is set.
fn pinned(name: &str, mut reply: Value, root: &str) {
    stabilize(&mut reply, root);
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

    // Discovery, with one signed-in GitHub account.
    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    fixture.answers("--version", "gh version 2.62.0 (2025-01-01)\n");
    fixture.answers(
        "auth status",
        r#"{"hosts":{"github.com":[{"host":"github.com","login":"ada","state":"success","active":true}]}}"#,
    );
    pinned(
        "discovery",
        fixture.ok("server.discoverSourceControl", json!({})).await,
        &root,
    );

    // A repository looked up by name.
    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    fixture.http("-- repos/owner/repo", 200, REPOSITORY_JSON);
    pinned(
        "repository",
        fixture
            .ok(
                "sourceControl.lookupRepository",
                json!({ "provider": "github", "repository": "owner/repo" }),
            )
            .await,
        &root,
    );

    // A clone of a local bare repository.
    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    let origin = fixture.root.join("origin.git");
    git(
        &fixture.root,
        &["init", "-q", "--bare", "-b", "main", text(&origin)],
    );
    let seed = fixture.root.join("seed");
    std::fs::create_dir_all(&seed).expect("seed dir");
    git(&seed, &["init", "-q", "-b", "main"]);
    std::fs::write(seed.join("README.md"), "hello\n").expect("write");
    git(&seed, &["add", "README.md"]);
    git(&seed, &["commit", "-q", "-m", "Initial commit"]);
    git(&seed, &["remote", "add", "origin", text(&origin)]);
    git(&seed, &["push", "-q", "origin", "main"]);
    pinned(
        "clone",
        fixture
            .ok(
                "sourceControl.cloneRepository",
                json!({
                    "remoteUrl": text(&origin),
                    "destinationPath": text(&fixture.root.join("clone")),
                }),
            )
            .await,
        &root,
    );

    // A checkout published to a new repository.
    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    let remote = fixture.root.join("published.git");
    git(
        &fixture.root,
        &["init", "-q", "--bare", "-b", "main", text(&remote)],
    );
    let checkout = fixture.root.join("checkout");
    std::fs::create_dir_all(&checkout).expect("dir");
    git(&checkout, &["init", "-q", "-b", "main"]);
    std::fs::write(checkout.join("README.md"), "hello\n").expect("write");
    git(&checkout, &["add", "README.md"]);
    git(&checkout, &["commit", "-q", "-m", "Initial commit"]);
    fixture.http(
        "-- user/repos",
        201,
        &json!({
            "full_name": "owner/published",
            "html_url": text(&remote),
            "ssh_url": "git@github.com:owner/published.git",
        })
        .to_string(),
    );
    pinned(
        "publish",
        fixture
            .ok(
                "sourceControl.publishRepository",
                json!({
                    "cwd": text(&checkout),
                    "provider": "github",
                    "repository": "published",
                    "visibility": "private",
                    "protocol": "https",
                }),
            )
            .await,
        &root,
    );

    // A device-flow sign-in, prompt and result.
    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    fixture.feature_flags("github_app_client_id=Iv1.test");
    fixture.http(
        "github.com/login/device/code",
        200,
        r#"{"device_code":"dc_1","user_code":"WXYZ-1234","verification_uri":"https://github.com/login/device","expires_in":900,"interval":1}"#,
    );
    fixture.http(
        "github.com/login/oauth/access_token",
        200,
        r#"{"access_token":"not-a-real-token","expires_in":28800}"#,
    );
    fixture.http("api.github.com/user", 200, r#"{"login":"ada"}"#);
    let sign_in = json!({ "provider": "github", "host": "github.com" });
    pinned(
        "sign-in-prompt",
        fixture
            .ok("sourceControl.signInStart", sign_in.clone())
            .await,
        &root,
    );
    pinned(
        "sign-in-result",
        fixture.ok("sourceControl.signInWait", sign_in).await,
        &root,
    );
    pinned(
        "app-access",
        fixture
            .ok(
                "sourceControl.appAccess",
                json!({
                    "provider": "github",
                    "host": "github.com",
                    "repository": "owner/repo",
                }),
            )
            .await,
        &root,
    );

    // The tracker list, before and after a Linear key is saved.
    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    // SAFETY: the test holds GATE.
    unsafe { std::env::set_var("T3CODE_LINEAR_API_URL", "https://linear.test/graphql") };
    fixture.http(
        "linear.test/graphql",
        200,
        r#"{"data":{"viewer":{"id":"u1","displayName":"ada","name":"Ada"},"organization":{"urlKey":"acme"},"teams":{"nodes":[{"id":"t1","key":"ENG","name":"Engineering"}]}}}"#,
    );
    pinned(
        "issue-trackers",
        fixture.ok("issueTrackers.list", json!({})).await,
        &root,
    );
    pinned(
        "issue-tracker-connect",
        fixture
            .ok(
                "issueTrackers.connect",
                json!({ "tracker": "linear", "token": "not-a-real-key" }),
            )
            .await,
        &root,
    );

    // The issue methods.
    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    fixture.repo("https://github.com/owner/repo.git");
    fixture.http("query IssueSearch", 200, SEARCH_ANSWER);
    pinned(
        "issue-list",
        fixture
            .ok("issues.list", json!({ "state": "open", "projectId": "p1" }))
            .await,
        &root,
    );

    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    fixture.repo("https://github.com/owner/repo.git");
    fixture.http("query IssueDetail", 200, DETAIL_ANSWER);
    pinned(
        "issue-detail",
        fixture.ok("issues.detail", issue_ref()).await,
        &root,
    );

    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    fixture.http(
        "query IssueComments",
        200,
        r#"{"data":{"viewer":{"login":"ada"},"repository":{"issue":{"comments":{
          "pageInfo":{"hasPreviousPage":true,"startCursor":"c0"},
          "nodes":[{"id":"IC_0","author":{"login":"ada","avatarUrl":null},"body":"First",
            "createdAt":"2026-01-01T00:00:00Z","url":"https://github.com/owner/repo/issues/12#c0",
            "reactionGroups":[{"content":"EYES","viewerHasReacted":false,
              "reactors":{"totalCount":1,"nodes":[{"login":"bo"}]}}]}]}}}}}"#,
    );
    let mut comments = issue_ref();
    comments["cursor"] = json!("c1");
    pinned(
        "issue-comments",
        fixture.ok("issues.comments", comments).await,
        &root,
    );

    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    fixture.http(
        "query IssueTemplates",
        200,
        r#"{"data":{"repository":{
          "templateDirectory":{"entries":[
            {"name":"config.yml","object":{"text":"blank_issues_enabled: false\n","isTruncated":false}}
          ]},
          "issueTemplates":[{"filename":"bug.md","name":"Bug report","about":"Report a bug",
            "title":"[bug] ","body":"What happened?",
            "labels":{"nodes":[{"name":"bug"}]},"assignees":{"nodes":[{"login":"ada"}]}}]
        }}}"#,
    );
    let scope = json!({
        "projectId": "p1",
        "tracker": "github",
        "host": "github.com",
        "scope": "owner/repo",
    });
    pinned(
        "issue-templates",
        fixture.ok("issues.templates", scope.clone()).await,
        &root,
    );

    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    fixture.http(
        "query IssueCandidates",
        200,
        r#"{"data":{"repository":{
          "labels":{"pageInfo":{"hasNextPage":false},
            "nodes":[{"name":"bug","color":"ff0000","description":"Broken"}]},
          "assignableUsers":{"pageInfo":{"hasNextPage":false},
            "nodes":[{"login":"ada","name":"Ada","avatarUrl":null}]}
        }}}"#,
    );
    pinned(
        "issue-candidates",
        fixture.ok("issues.candidates", scope).await,
        &root,
    );

    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    fixture.http(
        "-- repos/owner/repo/issues",
        201,
        r#"{"number":42,"html_url":"https://github.com/owner/repo/issues/42"}"#,
    );
    pinned(
        "issue-create",
        fixture
            .ok(
                "issues.create",
                json!({
                    "projectId": "p1",
                    "tracker": "github",
                    "host": "github.com",
                    "scope": "owner/repo",
                    "title": "It breaks",
                    "body": "Steps to reproduce",
                }),
            )
            .await,
        &root,
    );
}

/// Every tag this family owns with the payload a client sends, and the typed
/// refusals the methods answer with. `tools/verify-source-control.mjs` decodes
/// each payload against that tag's own `payloadSchema` and each refusal
/// against its `errorSchema`, so a tag spelled wrong or a field the contract
/// does not know fails there.
#[tokio::test]
async fn pinned_requests_and_refusals_match_the_contract() {
    let _gate = GATE.lock().await;
    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    let issue = issue_ref();
    let scope = json!({
        "projectId": "p1",
        "tracker": "github",
        "host": "github.com",
        "scope": "owner/repo",
    });
    let host = json!({ "provider": "github", "host": "github.com" });
    let repository = json!({
        "provider": "github",
        "host": "github.com",
        "repository": "owner/repo",
    });
    let mut comments = issue.clone();
    comments["cursor"] = json!("c1");
    let requests = json!([
        { "tag": "server.discoverSourceControl", "payload": {} },
        {
            "tag": "sourceControl.lookupRepository",
            "payload": { "provider": "github", "repository": "owner/repo" },
        },
        {
            "tag": "sourceControl.cloneRepository",
            "payload": {
                "remoteUrl": "https://github.com/owner/repo.git",
                "destinationPath": "/fixture/forge/clone",
                "protocol": "https",
            },
        },
        {
            "tag": "sourceControl.publishRepository",
            "payload": {
                "cwd": "/fixture/forge/checkout",
                "provider": "github",
                "repository": "published",
                "visibility": "private",
                "protocol": "https",
            },
        },
        { "tag": "sourceControl.signInStart", "payload": host },
        { "tag": "sourceControl.signInWait", "payload": host },
        { "tag": "sourceControl.signInCancel", "payload": host },
        { "tag": "sourceControl.appAccess", "payload": repository },
        { "tag": "sourceControl.starred", "payload": repository },
        { "tag": "sourceControl.star", "payload": repository },
        { "tag": "issueTrackers.list", "payload": {} },
        {
            "tag": "issueTrackers.connect",
            "payload": { "tracker": "linear", "token": "not-a-real-key" },
        },
        {
            "tag": "issueTrackers.bindProject",
            "payload": {
                "projectId": "p1",
                "binding": { "tracker": "linear", "scope": "ENG", "additionalScopes": ["OPS"] },
            },
        },
        {
            "tag": "issues.list",
            "payload": { "state": "open", "projectId": "p1", "involvement": "all" },
        },
        { "tag": "issues.detail", "payload": issue },
        { "tag": "issues.comments", "payload": comments },
        { "tag": "issues.templates", "payload": scope },
        { "tag": "issues.candidates", "payload": scope },
        {
            "tag": "issues.linkedThreads",
            "payload": {
                "tracker": "github",
                "host": "github.com",
                "scope": "owner/repo",
                "key": "12",
            },
        },
        {
            "tag": "issues.create",
            "payload": {
                "projectId": "p1",
                "tracker": "github",
                "host": "github.com",
                "scope": "owner/repo",
                "title": "It breaks",
                "body": "Steps to reproduce",
                "labels": ["bug"],
                "assignees": ["ada"],
            },
        },
        {
            "tag": "issues.comment",
            "payload": {
                "projectId": "p1",
                "tracker": "github",
                "host": "github.com",
                "scope": "owner/repo",
                "key": "12",
                "body": "Looking into it",
            },
        },
        {
            "tag": "issues.update",
            "payload": {
                "projectId": "p1",
                "tracker": "github",
                "host": "github.com",
                "scope": "owner/repo",
                "key": "12",
                "labels": ["bug"],
            },
        },
        {
            "tag": "issues.setState",
            "payload": {
                "projectId": "p1",
                "tracker": "github",
                "host": "github.com",
                "scope": "owner/repo",
                "key": "12",
                "state": "Not planned",
            },
        },
        {
            "tag": "issues.react",
            "payload": {
                "projectId": "p1",
                "tracker": "github",
                "host": "github.com",
                "scope": "owner/repo",
                "key": "12",
                "content": "thumbs-up",
                "reacted": true,
            },
        },
    ]);
    assert_eq!(requests.as_array().expect("array").len(), 24);
    // Each payload is accepted by this family, so the pinned requests are the
    // ones the methods actually decode.
    for request in requests.as_array().expect("array") {
        let tag = request["tag"].as_str().expect("tag");
        let reply = source_control::dispatch(&fixture.ctx, tag, &request["payload"])
            .await
            .unwrap_or_else(|| panic!("{tag} is owned by the forge family"));
        if let Dispatch::Failure(error) = reply {
            assert_ne!(error["_tag"], "RpcInvalidPayload", "{tag}: {error}");
        }
    }
    pinned("requests", requests, &root);

    // One refusal of each typed shape, as the methods answer it.
    let mut refusals: Vec<Value> = Vec::new();

    let fixture = Fixture::new();
    let root = fixture.root.to_string_lossy().into_owned();
    fixture.http("-- repos/owner/secret", 404, r#"{"message":"Not Found"}"#);
    refusals.push(json!({
        "tag": "sourceControl.lookupRepository",
        "error": fixture
            .fail(
                "sourceControl.lookupRepository",
                json!({ "provider": "github", "repository": "owner/secret" }),
            )
            .await,
    }));
    refusals.push(json!({
        "tag": "sourceControl.signInStart",
        "error": fixture
            .fail(
                "sourceControl.signInStart",
                json!({ "provider": "github", "host": "github.com" }),
            )
            .await,
    }));
    refusals.push(json!({
        "tag": "issues.linkedThreads",
        "error": fixture.fail("issues.linkedThreads", issue_ref()).await,
    }));

    let fixture = Fixture::new();
    fixture.http("query IssueNodeId", 200, NODE_ID_ANSWER);
    let mut set_state = issue_ref();
    set_state["state"] = json!("Icebox");
    refusals.push(json!({
        "tag": "issues.setState",
        "error": fixture.fail("issues.setState", set_state).await,
    }));

    let fixture = Fixture::new();
    // SAFETY: the test holds GATE.
    unsafe { std::env::set_var("T3CODE_LINEAR_API_URL", "https://linear.test/graphql") };
    fixture.http(
        "linear.test/graphql",
        401,
        r#"{"errors":[{"message":"Authentication required","extensions":{"code":"AUTHENTICATION_ERROR"}}]}"#,
    );
    refusals.push(json!({
        "tag": "issueTrackers.connect",
        "error": fixture
            .fail(
                "issueTrackers.connect",
                json!({ "tracker": "linear", "token": "not-a-real-key" }),
            )
            .await,
    }));

    pinned("refusals", json!(refusals), &root);
}
