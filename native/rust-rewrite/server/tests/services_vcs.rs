//! Behavior tests for the source-control family. Every repository lives in a temp dir, `origin`
//! is a local bare repository, and Git never reads the machine's own configuration.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::time::Duration;

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, vcs};
use tempfile::TempDir;

const ALL_SCOPES: [&str; 3] = [
    "source-control:write",
    "orchestration:read",
    "filesystem:read",
];

fn isolate_git() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: every test calls this before it starts any thread or process, and `Once`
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

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    ctx: ServiceContext,
}

impl Fixture {
    fn new() -> Self {
        Self::with_scopes(&ALL_SCOPES)
    }

    fn with_scopes(scopes: &[&str]) -> Self {
        isolate_git();
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().canonicalize().expect("canonical temp dir");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        Self {
            ctx: ServiceContext {
                state_dir: root.join("state"),
                workspace_root: workspace,
                granted_scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            },
            root,
            _temp: temp,
        }
    }

    fn workspace(&self, name: &str) -> PathBuf {
        self.ctx.workspace_root.join(name)
    }

    /// A repository on `main` with one commit, inside the workspace.
    fn repo(&self, name: &str) -> PathBuf {
        let path = self.workspace(name);
        std::fs::create_dir_all(&path).expect("repo dir");
        git(&path, &["init", "-q", "-b", "main"]);
        std::fs::write(path.join("README.md"), "hello\n").expect("write");
        git(&path, &["add", "README.md"]);
        git(&path, &["commit", "-q", "-m", "Initial commit"]);
        path
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        vcs::dispatch(&self.ctx, tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is owned by the vcs family"))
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

fn commit_file(repo: &Path, file: &str, contents: &str, message: &str) {
    std::fs::write(repo.join(file), contents).expect("write");
    git(repo, &["add", file]);
    git(repo, &["commit", "-q", "-m", message]);
}

fn text(path: &Path) -> &str {
    path.to_str().expect("utf-8 temp path")
}

// ---------------------------------------------------------------- routing and permissions

#[tokio::test]
async fn other_families_tags_are_not_owned() {
    let fixture = Fixture::new();
    for tag in [
        "files.read",
        "git.runStackedAction",
        "vcs.unknown",
        "subscribeWorktreeSetup",
    ] {
        assert!(
            vcs::dispatch(&fixture.ctx, tag, &json!({})).await.is_none(),
            "{tag}"
        );
    }
}

#[tokio::test]
async fn each_method_requires_its_scope() {
    let fixture = Fixture::with_scopes(&[]);
    let cases = [
        ("vcs.init", "source-control:write"),
        ("vcs.createRef", "source-control:write"),
        ("vcs.switchRef", "source-control:write"),
        ("vcs.createWorktree", "source-control:write"),
        ("vcs.removeWorktree", "source-control:write"),
        ("vcs.pull", "source-control:write"),
        ("vcs.listRefs", "orchestration:read"),
        ("vcs.refreshStatus", "orchestration:read"),
        ("vcs.refreshBranch", "orchestration:read"),
        ("subscribeVcsStatus", "orchestration:read"),
        ("subscribeVcsBranch", "orchestration:read"),
        ("review.getBranchCommits", "filesystem:read"),
        ("review.getDiffPreview", "filesystem:read"),
        ("review.getDiffFileContents", "filesystem:read"),
    ];
    for (tag, scope) in cases {
        let error = fixture.fail(tag, json!({"cwd": "."})).await;
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{tag}");
        assert_eq!(error["requiredPermission"], scope, "{tag}");
    }
    // A read scope does not grant writes.
    let reader = Fixture::with_scopes(&["orchestration:read", "filesystem:read"]);
    let error = reader.fail("vcs.pull", json!({"cwd": "."})).await;
    assert_eq!(error["requiredPermission"], "source-control:write");
}

#[tokio::test]
async fn malformed_payloads_fail_with_the_methods_own_error_tags() {
    let fixture = Fixture::new();
    let repo = fixture.repo("repo");
    let cwd = text(&repo);
    let cases = [
        ("vcs.listRefs", json!("not an object"), "GitCommandError"),
        ("vcs.listRefs", json!({}), "GitCommandError"),
        ("vcs.listRefs", json!({"cwd": "   "}), "GitCommandError"),
        (
            "vcs.listRefs",
            json!({"cwd": cwd, "limit": 0}),
            "GitCommandError",
        ),
        (
            "vcs.listRefs",
            json!({"cwd": cwd, "limit": 201}),
            "GitCommandError",
        ),
        (
            "vcs.listRefs",
            json!({"cwd": cwd, "limit": 1.5}),
            "GitCommandError",
        ),
        (
            "vcs.listRefs",
            json!({"cwd": cwd, "cursor": -1}),
            "GitCommandError",
        ),
        (
            "vcs.listRefs",
            json!({"cwd": cwd, "refKind": "tags"}),
            "GitCommandError",
        ),
        (
            "vcs.listRefs",
            json!({"cwd": cwd, "query": "x".repeat(4_097)}),
            "GitCommandError",
        ),
        (
            "vcs.listRefs",
            json!({"cwd": cwd, "refresh": null}),
            "GitCommandError",
        ),
        (
            "vcs.createRef",
            json!({"cwd": cwd, "refName": " \t "}),
            "GitCommandError",
        ),
        (
            "vcs.createRef",
            json!({"cwd": cwd, "refName": "x", "switchRef": "yes"}),
            "GitCommandError",
        ),
        ("vcs.switchRef", json!({"cwd": cwd}), "GitCommandError"),
        (
            "vcs.createWorktree",
            json!({"cwd": cwd, "refName": "main"}),
            "GitCommandError",
        ),
        (
            "vcs.createWorktree",
            json!({"cwd": cwd, "refName": "main", "path": "/tmp/x"}),
            "GitCommandError",
        ),
        (
            "vcs.removeWorktree",
            json!({"cwd": cwd, "path": ""}),
            "GitCommandError",
        ),
        ("vcs.pull", json!({"cwd": 7}), "GitCommandError"),
        (
            "vcs.init",
            json!({"cwd": cwd, "kind": "svn"}),
            "VcsRepositoryDetectionError",
        ),
        (
            "vcs.refreshStatus",
            json!({"cwd": cwd, "localOnly": 1}),
            "GitManagerError",
        ),
        ("vcs.refreshBranch", json!([]), "GitManagerError"),
        (
            "subscribeVcsStatus",
            json!({"cwd": cwd, "includeRemote": "no"}),
            "GitManagerError",
        ),
        ("subscribeVcsBranch", json!({"cwd": ""}), "GitManagerError"),
        (
            "review.getBranchCommits",
            json!({"cwd": cwd, "baseRef": ""}),
            "VcsRepositoryDetectionError",
        ),
        (
            "review.getDiffPreview",
            json!({"cwd": cwd, "mergeBase": "--output=x"}),
            "VcsRepositoryDetectionError",
        ),
        (
            "review.getDiffPreview",
            json!({"cwd": cwd, "sourceKind": "commit"}),
            "VcsRepositoryDetectionError",
        ),
        (
            "review.getDiffPreview",
            json!({"cwd": cwd, "file": {"path": "a", "sourceKind": "commit"}}),
            "VcsRepositoryDetectionError",
        ),
        (
            "review.getDiffFileContents",
            json!({"cwd": cwd, "sourceKind": "commit"}),
            "VcsRepositoryDetectionError",
        ),
        (
            "review.getDiffFileContents",
            json!({"cwd": cwd, "sourceKind": "working-tree", "changeType": "change", "baseRef": null, "oldPath": "a", "newPath": "a"}),
            "VcsRepositoryDetectionError",
        ),
    ];
    for (tag, payload, expected) in cases {
        let error = fixture.fail(tag, payload.clone()).await;
        assert_eq!(error["_tag"], expected, "{tag} {payload}");
        assert!(
            error["detail"]
                .as_str()
                .is_some_and(|d| d.starts_with("Invalid ")),
            "{tag} {payload}: {error}"
        );
        assert!(
            error["operation"].is_string() && error["cwd"].is_string(),
            "{error}"
        );
    }
}

#[tokio::test]
async fn cwd_outside_the_workspace_is_refused() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside");
    std::fs::create_dir_all(&outside).expect("outside dir");
    git(&outside, &["init", "-q", "-b", "main"]);
    let error = fixture
        .fail("review.getDiffPreview", json!({"cwd": text(&outside)}))
        .await;
    assert_eq!(
        error,
        json!({
            "_tag": "VcsRepositoryDetectionError",
            "operation": "ReviewService.getDiffPreview",
            "cwd": text(&outside),
            "detail": "Review diff preview cwd must stay within the configured workspace root.",
        })
    );
    let error = fixture
        .fail("review.getBranchCommits", json!({"cwd": "../outside"}))
        .await;
    assert_eq!(
        error["detail"],
        "Review commit list cwd must stay within the configured workspace root."
    );
    let error = fixture.fail("vcs.pull", json!({"cwd": "../outside"})).await;
    assert_eq!(error["_tag"], "GitCommandError");
    // A symlink inside the workspace does not lead out of it.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, fixture.workspace("link")).expect("symlink");
        let error = fixture.fail("vcs.listRefs", json!({"cwd": "link"})).await;
        assert_eq!(
            error["detail"],
            "Repository cwd must stay within the configured workspace root."
        );
    }
    // Relative paths resolve against the workspace root.
    fixture.repo("inside");
    let refs = fixture.ok("vcs.listRefs", json!({"cwd": "inside"})).await;
    assert_eq!(refs["isRepo"], true);
}

// ---------------------------------------------------------------- vcs.init

#[tokio::test]
async fn init_creates_a_git_repository_and_refuses_other_kinds() {
    let fixture = Fixture::new();
    let folder = fixture.workspace("fresh");
    std::fs::create_dir_all(&folder).expect("folder");
    let result = fixture
        .ok("vcs.init", json!({"cwd": text(&folder), "kind": "git"}))
        .await;
    assert_eq!(result, Value::Null);
    assert!(folder.join(".git").is_dir());
    let error = fixture
        .fail("vcs.init", json!({"cwd": text(&folder), "kind": "jj"}))
        .await;
    assert_eq!(
        error,
        json!({
            "_tag": "VcsUnsupportedOperationError",
            "operation": "VcsDriverRegistry.get",
            "kind": "jj",
            "detail": "No jj VCS driver is registered.",
        })
    );
    let error = fixture
        .fail("vcs.init", json!({"cwd": text(&folder), "kind": "unknown"}))
        .await;
    assert_eq!(error["_tag"], "VcsUnsupportedOperationError");
    assert_eq!(
        error["operation"],
        "VcsProvisioningService.resolveRequestedKind"
    );
    // Git refuses `-C` into a folder that does not exist.
    let error = fixture
        .fail(
            "vcs.init",
            json!({"cwd": text(&fixture.workspace("missing"))}),
        )
        .await;
    assert_eq!(error["_tag"], "VcsProcessExitError");
    assert_eq!(error["failureKind"], "command-failed");
    assert_eq!(error["argumentCount"], 3);
}

// ---------------------------------------------------------------- refs

#[tokio::test]
async fn list_refs_pages_local_and_remote_refs() {
    let fixture = Fixture::new();
    let repo = fixture.repo("repo");
    let origin = fixture.workspace("origin.git");
    git(
        &fixture.ctx.workspace_root,
        &["init", "-q", "--bare", "-b", "main", text(&origin)],
    );
    git(&repo, &["remote", "add", "origin", text(&origin)]);
    git(&repo, &["push", "-q", "-u", "origin", "main"]);
    git(&repo, &["branch", "feature/one"]);
    git(&repo, &["branch", "feature/two"]);
    let cwd = text(&repo);

    let page = fixture.ok("vcs.listRefs", json!({"cwd": cwd})).await;
    assert_eq!(page["isRepo"], true);
    assert_eq!(page["hasPrimaryRemote"], true);
    assert_eq!(page["nextCursor"], Value::Null);
    let names: Vec<&str> = page["refs"]
        .as_array()
        .expect("refs")
        .iter()
        .map(|r| r["name"].as_str().expect("name"))
        .collect();
    assert!(
        names.contains(&"main") && names.contains(&"feature/one"),
        "{names:?}"
    );
    let main = page["refs"]
        .as_array()
        .expect("refs")
        .iter()
        .find(|r| r["name"] == "main")
        .expect("main");
    assert_eq!(main["current"], true);
    // The original keeps `%(upstream)` as Git prints it.
    assert_eq!(main["upstreamRef"], "refs/remotes/origin/main");

    let first = fixture
        .ok(
            "vcs.listRefs",
            json!({"cwd": cwd, "limit": 1, "refKind": "local"}),
        )
        .await;
    assert_eq!(first["refs"].as_array().expect("refs").len(), 1);
    assert_eq!(first["nextCursor"], 1);
    assert_eq!(first["totalCount"], 3);
    let remote = fixture
        .ok("vcs.listRefs", json!({"cwd": cwd, "refKind": "remote"}))
        .await;
    assert!(
        remote["refs"]
            .as_array()
            .expect("refs")
            .iter()
            .all(|r| r["isRemote"] == true && r["remoteName"] == "origin")
    );
    let filtered = fixture
        .ok("vcs.listRefs", json!({"cwd": cwd, "query": "  two \n"}))
        .await;
    assert_eq!(filtered["refs"][0]["name"], "feature/two");

    let plain = fixture.workspace("plain");
    std::fs::create_dir_all(&plain).expect("plain");
    let page = fixture
        .ok("vcs.listRefs", json!({"cwd": text(&plain)}))
        .await;
    assert_eq!(page["isRepo"], false);
    assert_eq!(page["refs"], json!([]));
}

#[tokio::test]
async fn create_and_switch_refs() {
    let fixture = Fixture::new();
    let repo = fixture.repo("repo");
    let cwd = text(&repo);
    let created = fixture
        .ok(
            "vcs.createRef",
            json!({"cwd": cwd, "refName": " feature/x "}),
        )
        .await;
    assert_eq!(created, json!({"refName": "feature/x"}));
    assert_eq!(git(&repo, &["branch", "--show-current"]), "main");

    let switched = fixture
        .ok("vcs.switchRef", json!({"cwd": cwd, "refName": "feature/x"}))
        .await;
    assert_eq!(switched, json!({"refName": "feature/x"}));
    assert_eq!(git(&repo, &["branch", "--show-current"]), "feature/x");

    let created = fixture
        .ok(
            "vcs.createRef",
            json!({"cwd": cwd, "refName": "feature/y", "switchRef": true}),
        )
        .await;
    assert_eq!(created["refName"], "feature/y");
    assert_eq!(git(&repo, &["branch", "--show-current"]), "feature/y");

    let duplicate = fixture
        .fail("vcs.createRef", json!({"cwd": cwd, "refName": "feature/x"}))
        .await;
    assert_eq!(duplicate["_tag"], "GitCommandError");
    assert_eq!(duplicate["reason"], "branch_already_exists");
    assert_eq!(duplicate["exitCode"], 128);

    // `branch -- -D` makes Git refuse the name instead of reading it as an option.
    let option_like = fixture
        .fail("vcs.createRef", json!({"cwd": cwd, "refName": "-D"}))
        .await;
    assert_eq!(option_like["detail"], "git branch create failed");
    assert_eq!(git(&repo, &["branch", "--list", "feature/x"]), "feature/x");

    let missing = fixture
        .fail(
            "vcs.switchRef",
            json!({"cwd": cwd, "refName": "no-such-branch"}),
        )
        .await;
    assert_eq!(missing["_tag"], "GitCommandError");
    assert_eq!(git(&repo, &["branch", "--show-current"]), "feature/y");
}

#[tokio::test]
async fn pull_fast_forwards_from_a_local_bare_origin() {
    let fixture = Fixture::new();
    let repo = fixture.repo("repo");
    let origin = fixture.root.join("origin.git");
    git(
        &fixture.root,
        &["init", "-q", "--bare", "-b", "main", text(&origin)],
    );
    git(&repo, &["remote", "add", "origin", text(&origin)]);
    git(&repo, &["push", "-q", "-u", "origin", "main"]);
    let cwd = text(&repo);

    let skipped = fixture.ok("vcs.pull", json!({"cwd": cwd})).await;
    assert_eq!(
        skipped,
        json!({"status": "skipped_up_to_date", "refName": "main", "upstreamRef": "origin/main"})
    );

    let other = fixture.root.join("other");
    git(&fixture.root, &["clone", "-q", text(&origin), text(&other)]);
    commit_file(&other, "NEW.md", "new\n", "Add a file upstream");
    git(&other, &["push", "-q", "origin", "main"]);

    git(&repo, &["fetch", "-q", "origin"]);
    git(&repo, &["remote", "set-head", "origin", "main"]);
    let automatic = json!({"cwd":cwd,"expectedBranch":"main","automatic":true});
    std::fs::write(repo.join("README.md"), "local edit\n").unwrap();
    fixture.fail("vcs.pull", automatic.clone()).await;
    assert!(!repo.join("NEW.md").exists());
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    let pulled = fixture.ok("vcs.pull", automatic).await;
    assert_eq!(
        pulled,
        json!({"status": "pulled", "refName": "main", "upstreamRef": "origin/main"})
    );
    assert!(repo.join("NEW.md").is_file());

    git(&repo, &["checkout", "-q", "-b", "local-only"]);
    let error = fixture.fail("vcs.pull", json!({"cwd": cwd})).await;
    assert_eq!(
        error["detail"],
        "Current branch has no upstream configured. Push with upstream first."
    );
    git(&repo, &["checkout", "-q", "--detach"]);
    let error = fixture.fail("vcs.pull", json!({"cwd": cwd})).await;
    assert_eq!(error["detail"], "Cannot pull from detached HEAD.");
    assert_eq!(error["operation"], "GitVcsDriver.pullCurrentBranch");
}

// ---------------------------------------------------------------- worktrees

#[tokio::test]
async fn worktrees_live_under_the_state_dir_and_are_removed_cleanly() {
    let fixture = Fixture::new();
    let repo = fixture.repo("project");
    let cwd = text(&repo);
    let created = fixture
        .ok(
            "vcs.createWorktree",
            json!({
                "cwd": cwd, "refName": "main", "newRefName": "t3/feature-a",
                "baseRefName": "main", "path": null,
            }),
        )
        .await;
    let path = PathBuf::from(created["worktree"]["path"].as_str().expect("path"));
    assert_eq!(created["worktree"]["refName"], "t3/feature-a");
    let managed = fixture.ctx.state_dir.join("worktrees").join("project");
    assert_eq!(path.parent(), Some(managed.as_path()));
    let folder = path.file_name().and_then(|n| n.to_str()).expect("folder");
    assert!(folder.starts_with("t3-feature-a-"), "{folder}");
    assert_eq!(folder.len(), "t3-feature-a-".len() + 16);
    assert_eq!(git(&path, &["branch", "--show-current"]), "t3/feature-a");
    assert_eq!(
        git(&repo, &["config", "branch.t3/feature-a.t3-merge-base"]),
        "main"
    );

    // Streams and status work inside a managed worktree too.
    let status = fixture
        .ok("vcs.refreshStatus", json!({"cwd": text(&path)}))
        .await;
    assert_eq!(status["refName"], "t3/feature-a");

    // A second worktree for the same branch name gets its own folder.
    let duplicate = fixture
        .fail(
            "vcs.createWorktree",
            json!({"cwd": cwd, "refName": "main", "newRefName": "t3/feature-a", "path": null}),
        )
        .await;
    assert_eq!(duplicate["_tag"], "GitCommandError");
    assert_eq!(duplicate["reason"], "branch_already_exists");
    assert_eq!(std::fs::read_dir(&managed).expect("managed").count(), 1);
    // The branch that already existed is not the failed call's to delete.
    assert_eq!(git(&path, &["branch", "--show-current"]), "t3/feature-a");

    let removed = fixture
        .ok(
            "vcs.removeWorktree",
            json!({"cwd": cwd, "path": text(&path)}),
        )
        .await;
    assert_eq!(removed, Value::Null);
    assert!(!path.exists());
    assert!(!git(&repo, &["worktree", "list"]).contains(text(&path)));

    // Removing it again succeeds once Git has forgotten it.
    let again = fixture
        .ok(
            "vcs.removeWorktree",
            json!({"cwd": cwd, "path": text(&path)}),
        )
        .await;
    assert_eq!(again, Value::Null);

    let outside = fixture
        .fail(
            "vcs.removeWorktree",
            json!({"cwd": cwd, "path": text(&fixture.root)}),
        )
        .await;
    assert_eq!(
        outside["detail"],
        "Worktree path must stay within the configured workspace root."
    );
}

#[tokio::test]
async fn a_failed_worktree_add_deletes_the_branch_it_created() {
    let fixture = Fixture::new();
    let repo = fixture.repo("project");
    let cwd = text(&repo);
    // A file where the repository's worktree folder belongs makes `worktree add` fail after
    // the new branch exists.
    let managed = fixture.ctx.state_dir.join("worktrees").join("project");
    std::fs::create_dir_all(managed.parent().expect("parent")).expect("worktrees dir");
    std::fs::write(&managed, "in the way").expect("blocker");
    let error = fixture
        .fail(
            "vcs.createWorktree",
            json!({"cwd": cwd, "refName": "main", "newRefName": "t3/orphan", "path": null}),
        )
        .await;
    assert_eq!(error["_tag"], "GitCommandError");
    assert_eq!(error["detail"], "git worktree add failed");
    let branches = git(&repo, &["branch", "--list", "t3/orphan"]);
    assert!(
        branches.is_empty(),
        "the new branch was deleted: {branches}"
    );
    assert!(managed.is_file());

    // A start point that does not exist fails before any branch is made.
    std::fs::remove_file(&managed).expect("unblock");
    let error = fixture
        .fail(
            "vcs.createWorktree",
            json!({"cwd": cwd, "refName": "no-such-base", "newRefName": "t3/orphan", "path": null}),
        )
        .await;
    assert_eq!(error["_tag"], "GitCommandError");
    assert!(git(&repo, &["branch", "--list", "t3/orphan"]).is_empty());
    assert!(!managed.exists());
}

// ---------------------------------------------------------------- status and streams

#[tokio::test]
async fn refresh_status_counts_staged_lines_before_first_commit() {
    let fixture = Fixture::new();
    let repo = fixture.workspace("new");
    std::fs::create_dir_all(&repo).expect("workspace");
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("new file"), "one\ntwo\n").expect("write");
    git(&repo, &["add", "new file"]);
    let status = fixture.ok("vcs.refreshStatus", json!({"cwd": text(&repo)})).await;
    let file = &status["workingTree"]["files"][0];
    assert_eq!(file["path"], "new file");
    assert_eq!(file["insertions"], 2);
    assert_eq!(file["deletions"], 0);
}

#[tokio::test]
async fn refresh_status_reports_the_working_tree_and_upstream() {
    let fixture = Fixture::new();
    let repo = fixture.repo("repo");
    let origin = fixture.root.join("origin.git");
    git(
        &fixture.root,
        &["init", "-q", "--bare", "-b", "main", text(&origin)],
    );
    git(&repo, &["remote", "add", "origin", text(&origin)]);
    git(&repo, &["push", "-q", "-u", "origin", "main"]);
    commit_file(&repo, "ahead.txt", "ahead\n", "Ahead of origin");
    std::fs::write(repo.join("README.md"), "changed\n").expect("edit");
    let cwd = text(&repo);

    let status = fixture.ok("vcs.refreshStatus", json!({"cwd": cwd})).await;
    assert_eq!(status["isRepo"], true);
    assert_eq!(status["refName"], "main");
    assert_eq!(status["hasPrimaryRemote"], true);
    assert_eq!(status["isDefaultRef"], true);
    assert_eq!(status["hasWorkingTreeChanges"], true);
    assert_eq!(status["workingTree"]["files"][0]["path"], "README.md");
    assert_eq!(status["workingTree"]["files"][0]["insertions"], 1);
    assert_eq!(status["workingTree"]["files"][0]["deletions"], 1);
    assert_eq!(status["hasUpstream"], true);
    assert_eq!(status["aheadCount"], 1);
    assert_eq!(status["behindCount"], 0);
    assert_eq!(status["pr"], Value::Null);
    let digest = status["refsDigest"].as_str().expect("digest");
    assert_eq!(digest.len(), 32);
    assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));

    let plain = fixture.workspace("plain");
    std::fs::create_dir_all(&plain).expect("plain");
    let status = fixture
        .ok(
            "vcs.refreshStatus",
            json!({"cwd": text(&plain), "localOnly": true}),
        )
        .await;
    assert_eq!(status["isRepo"], false);
    assert_eq!(status["hasUpstream"], false);

    let refreshed = fixture.ok("vcs.refreshBranch", json!({"cwd": cwd})).await;
    assert_eq!(refreshed, Value::Null);
}

async fn next_batch(updates: &mut tokio::sync::mpsc::Receiver<Vec<Value>>) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(15), updates.recv())
        .await
        .expect("an update within 15 seconds")
        .expect("the stream stays open")
}

#[tokio::test]
async fn status_stream_sends_a_snapshot_then_updates() {
    let fixture = Fixture::new();
    let repo = fixture.repo("repo");
    let cwd = text(&repo);
    let Dispatch::Stream {
        initial,
        mut updates,
    } = fixture
        .call("subscribeVcsStatus", json!({"cwd": cwd}))
        .await
    else {
        panic!("subscribeVcsStatus streams");
    };
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0]["_tag"], "snapshot");
    assert_eq!(initial[0]["local"]["hasWorkingTreeChanges"], false);
    assert_eq!(initial[0]["remote"]["hasUpstream"], false);

    // Staging a file moves the index, which the stream polls.
    std::fs::write(repo.join("staged.txt"), "staged\n").expect("write");
    git(&repo, &["add", "staged.txt"]);
    let batch = next_batch(&mut updates).await;
    let local = batch
        .iter()
        .find(|event| event["_tag"] == "localUpdated")
        .unwrap_or_else(|| panic!("localUpdated in {batch:?}"));
    assert_eq!(local["local"]["hasWorkingTreeChanges"], true);

    // A refresh wakes the stream for edits the index does not show.
    git(&repo, &["commit", "-q", "-m", "Commit staged"]);
    let _ = next_batch(&mut updates).await;
    std::fs::write(repo.join("README.md"), "edited\n").expect("edit");
    fixture.ok("vcs.refreshStatus", json!({"cwd": cwd})).await;
    let batch = next_batch(&mut updates).await;
    assert!(
        batch.iter().any(|event| event["_tag"] == "localUpdated"
            && event["local"]["hasWorkingTreeChanges"] == true),
        "{batch:?}"
    );

    let Dispatch::Stream { initial, .. } = fixture
        .call(
            "subscribeVcsStatus",
            json!({"cwd": cwd, "includeRemote": false}),
        )
        .await
    else {
        panic!("subscribeVcsStatus streams");
    };
    assert_eq!(initial[0]["remote"], Value::Null);
}

#[tokio::test]
async fn branch_stream_follows_ref_switches() {
    let fixture = Fixture::new();
    let repo = fixture.repo("repo");
    let cwd = text(&repo);
    let Dispatch::Stream {
        initial,
        mut updates,
    } = fixture
        .call("subscribeVcsBranch", json!({"cwd": cwd}))
        .await
    else {
        panic!("subscribeVcsBranch streams");
    };
    assert_eq!(initial, vec![json!({"refName": "main", "isRepo": true})]);
    fixture
        .ok(
            "vcs.createRef",
            json!({"cwd": cwd, "refName": "topic", "switchRef": true}),
        )
        .await;
    let batch = next_batch(&mut updates).await;
    assert_eq!(batch, vec![json!({"refName": "topic", "isRepo": true})]);
    drop(updates);

    let plain = fixture.workspace("plain");
    std::fs::create_dir_all(&plain).expect("plain");
    let Dispatch::Stream { initial, .. } = fixture
        .call("subscribeVcsBranch", json!({"cwd": text(&plain)}))
        .await
    else {
        panic!("subscribeVcsBranch streams");
    };
    assert_eq!(initial, vec![json!({"refName": null, "isRepo": false})]);
}

// ---------------------------------------------------------------- review

/// `main` with one commit, then `feature` with two more, an edit and an untracked file.
fn review_repo(fixture: &Fixture) -> PathBuf {
    let repo = fixture.repo("repo");
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    commit_file(&repo, "one.txt", "one\n", "First feature commit");
    commit_file(&repo, "two.txt", "two\n", "Second feature commit");
    std::fs::write(repo.join("one.txt"), "one\nmore\n").expect("edit");
    std::fs::write(repo.join("untracked.txt"), "fresh\n").expect("untracked");
    repo
}

#[tokio::test]
async fn review_lists_branch_commits_newest_first() {
    let fixture = Fixture::new();
    let repo = review_repo(&fixture);
    let cwd = text(&repo);
    let result = fixture
        .ok(
            "review.getBranchCommits",
            json!({"cwd": cwd, "baseRef": "main"}),
        )
        .await;
    assert_eq!(result["truncated"], false);
    let commits = result["commits"].as_array().expect("commits");
    let subjects: Vec<&str> = commits
        .iter()
        .map(|c| c["subject"].as_str().expect("subject"))
        .collect();
    assert_eq!(subjects, ["Second feature commit", "First feature commit"]);
    assert_eq!(commits[0]["sha"], git(&repo, &["rev-parse", "HEAD"]));
    assert!(
        commits[0]["committedAt"]
            .as_str()
            .expect("date")
            .contains('T')
    );

    // With no base configured, the default branch candidates still find `main`.
    let implicit = fixture
        .ok("review.getBranchCommits", json!({"cwd": cwd}))
        .await;
    assert_eq!(implicit["commits"].as_array().expect("commits").len(), 2);

    let plain = fixture.workspace("plain");
    std::fs::create_dir_all(&plain).expect("plain");
    let empty = fixture
        .ok("review.getBranchCommits", json!({"cwd": text(&plain)}))
        .await;
    assert_eq!(empty, json!({"commits": [], "truncated": false}));
}

#[tokio::test]
async fn review_branch_commits_stop_at_one_hundred() {
    let fixture = Fixture::new();
    let repo = fixture.repo("repo");
    git(&repo, &["checkout", "-q", "-b", "long"]);
    for index in 0..101 {
        git(
            &repo,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                &format!("Commit {index}"),
            ],
        );
    }
    let result = fixture
        .ok(
            "review.getBranchCommits",
            json!({"cwd": text(&repo), "baseRef": "main"}),
        )
        .await;
    assert_eq!(result["truncated"], true);
    assert_eq!(result["commits"].as_array().expect("commits").len(), 100);
    assert_eq!(result["commits"][0]["subject"], "Commit 100");
}

#[tokio::test]
async fn review_preview_returns_working_tree_and_branch_sources() {
    let fixture = Fixture::new();
    let repo = review_repo(&fixture);
    let cwd = text(&repo);
    let preview = fixture
        .ok(
            "review.getDiffPreview",
            json!({"cwd": cwd, "baseRef": "main"}),
        )
        .await;
    assert_eq!(preview["cwd"], cwd);
    assert!(
        preview["generatedAt"]
            .as_str()
            .expect("time")
            .ends_with('Z')
    );
    let sources = preview["sources"].as_array().expect("sources");
    assert_eq!(sources.len(), 2);
    let working = &sources[0];
    assert_eq!(working["kind"], "working-tree");
    assert_eq!(working["baseRef"], "HEAD");
    assert_eq!(working["headRef"], Value::Null);
    let diff = working["diff"].as_str().expect("diff");
    assert!(diff.contains("diff --git a/one.txt b/one.txt"), "{diff}");
    assert!(
        diff.contains("b/untracked.txt"),
        "untracked files are new files: {diff}"
    );
    assert_eq!(working["truncated"], false);
    assert_eq!(
        working["files"],
        json!([
            {"path":"one.txt","previousPath":null,"changeType":"change","additions":1,"deletions":0},
            {"path":"untracked.txt","previousPath":null,"changeType":"new","additions":1,"deletions":0}
        ])
    );
    assert_eq!(working["diffHash"].as_str().expect("hash").len(), 64);
    let branch = &sources[1];
    assert_eq!(branch["kind"], "branch-range");
    assert_eq!(branch["files"][0]["changeType"], "new");
    assert_eq!(branch["files"][0]["additions"], 2);
    assert_eq!(branch["title"], "Changes vs main");
    assert_eq!(branch["baseRef"], "main");
    assert_eq!(branch["headRef"], "feature");
    assert_eq!(branch["mergeBase"], git(&repo, &["rev-parse", "main"]));
    assert!(branch["diff"].as_str().expect("diff").contains("b/two.txt"));
    // The review index is a temporary copy; the real index is untouched.
    assert!(git(&repo, &["status", "--porcelain"]).contains("?? untracked.txt"));
    let tmp = fixture.ctx.state_dir.join("tmp");
    assert!(!tmp.exists() || std::fs::read_dir(&tmp).expect("tmp").count() == 0);

    let only = fixture
        .ok(
            "review.getDiffPreview",
            json!({"cwd": cwd, "sourceKind": "working-tree"}),
        )
        .await;
    assert_eq!(only["sources"].as_array().expect("sources").len(), 1);

    let head = git(&repo, &["rev-parse", "HEAD"]);
    let commit = fixture
        .ok(
            "review.getDiffPreview",
            json!({"cwd": cwd, "commitSha": head}),
        )
        .await;
    let source = &commit["sources"][0];
    assert_eq!(source["kind"], "commit");
    assert_eq!(source["id"], head);
    assert_eq!(source["commitSubject"], "Second feature commit");
    assert_eq!(source["files"][0]["path"], "two.txt");
    assert_eq!(source["files"][0]["changeType"], "new");
    assert_eq!(source["baseRef"], git(&repo, &["rev-parse", "HEAD~1"]));
    assert!(source["diff"].as_str().expect("diff").contains("b/two.txt"));

    let missing = fixture
        .fail(
            "review.getDiffPreview",
            json!({"cwd": cwd, "commitSha": "0".repeat(40)}),
        )
        .await;
    assert_eq!(
        missing["detail"],
        "Selected commit is invalid or no longer available."
    );
}

#[tokio::test]
async fn review_metadata_can_defer_patches_and_exclude_untracked_paths() {
    let fixture = Fixture::new();
    let repo = review_repo(&fixture);
    git(&repo, &["mv", "two.txt", "moved file"]);
    let preview = fixture
        .ok(
            "review.getDiffPreview",
            json!({
                "cwd":text(&repo),"sourceKind":"working-tree","trackedOnly":true,"metadataOnly":true
            }),
        )
        .await;
    assert_eq!(preview["incomplete"], true);
    let source = &preview["sources"][0];
    assert_eq!(source["patchesDeferred"], true);
    assert_eq!(source["diff"], "");
    assert_eq!(source["files"].as_array().unwrap().len(), 2);
    assert_eq!(
        source["files"][0],
        json!({"path":"moved file","previousPath":"two.txt","changeType":"rename-pure","additions":0,"deletions":0})
    );
    let full = fixture
        .ok(
            "review.getDiffPreview",
            json!({
                "cwd":text(&repo),"sourceKind":"working-tree","metadataOnly":true
            }),
        )
        .await;
    let complete = &full["sources"][0];
    assert_eq!(complete["files"].as_array().unwrap().len(), 3);
    assert_ne!(complete["diffHash"], source["diffHash"]);
}

#[tokio::test]
async fn review_preview_truncates_large_patches() {
    let fixture = Fixture::new();
    let repo = fixture.repo("repo");
    let big: String = (0..20_000).map(|line| format!("line {line}\n")).collect();
    std::fs::write(repo.join("README.md"), big).expect("big edit");
    let preview = fixture
        .ok(
            "review.getDiffPreview",
            json!({"cwd": text(&repo), "sourceKind": "working-tree"}),
        )
        .await;
    let source = &preview["sources"][0];
    assert_eq!(source["truncated"], true);
    assert!(source["diff"].as_str().expect("diff").len() <= 120_000);
}

#[tokio::test]
async fn review_file_contents_read_both_sides() {
    let fixture = Fixture::new();
    let repo = review_repo(&fixture);
    let cwd = text(&repo);
    let working = fixture
        .ok(
            "review.getDiffFileContents",
            json!({
                "cwd": cwd, "sourceKind": "working-tree", "changeType": "change",
                "baseRef": "HEAD", "headRef": null, "oldPath": "one.txt", "newPath": "one.txt",
            }),
        )
        .await;
    assert_eq!(
        working,
        json!({"oldContents": "one\n", "newContents": "one\nmore\n"})
    );

    let added = fixture
        .ok(
            "review.getDiffFileContents",
            json!({
                "cwd": cwd, "sourceKind": "branch-range", "changeType": "new",
                "baseRef": "main", "headRef": "feature", "oldPath": "two.txt", "newPath": "two.txt",
            }),
        )
        .await;
    assert_eq!(added, json!({"oldContents": "", "newContents": "two\n"}));

    let head = git(&repo, &["rev-parse", "HEAD"]);
    let parent = git(&repo, &["rev-parse", "HEAD~1"]);
    let commit = fixture
        .ok(
            "review.getDiffFileContents",
            json!({
                "cwd": cwd, "sourceKind": "commit", "changeType": "new",
                "baseRef": parent, "headRef": head, "oldPath": "two.txt", "newPath": "two.txt",
            }),
        )
        .await;
    assert_eq!(commit, json!({"oldContents": "", "newContents": "two\n"}));

    let escape = fixture
        .fail(
            "review.getDiffFileContents",
            json!({
                "cwd": cwd, "sourceKind": "working-tree", "changeType": "new",
                "baseRef": "HEAD", "headRef": null, "oldPath": "x", "newPath": "../../outside.txt",
            }),
        )
        .await;
    assert_eq!(escape["_tag"], "GitCommandError");
    assert!(
        escape["detail"]
            .as_str()
            .expect("detail")
            .contains("outside the review workspace")
    );

    std::fs::write(repo.join("binary.bin"), [0u8, 1, 2, 3]).expect("binary");
    let binary = fixture
        .fail(
            "review.getDiffFileContents",
            json!({
                "cwd": cwd, "sourceKind": "working-tree", "changeType": "new",
                "baseRef": "HEAD", "headRef": null, "oldPath": "binary.bin", "newPath": "binary.bin",
            }),
        )
        .await;
    assert_eq!(binary["detail"], "Cannot expand binary file 'binary.bin'.");
}

// ---------------------------------------------------------------- pinned wire samples

/// Each value's JSON type, recursively; arrays by their first element.
fn shape(value: &Value) -> Value {
    match value {
        Value::Null => json!("null"),
        Value::Bool(_) => json!("boolean"),
        Value::Number(_) => json!("number"),
        Value::String(_) => json!("string"),
        Value::Array(items) => json!([items.first().map(shape)]),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), shape(value)))
                .collect(),
        ),
    }
}

/// Live responses for every method, in the order of `tests/fixtures/vcs_wire_samples.json`.
async fn live_samples(fixture: &Fixture) -> Value {
    let repo = review_repo(fixture);
    let cwd = text(&repo);
    let origin = fixture.root.join("origin.git");
    git(
        &fixture.root,
        &["init", "-q", "--bare", "-b", "main", text(&origin)],
    );
    git(&repo, &["remote", "add", "origin", text(&origin)]);
    git(&repo, &["push", "-q", "-u", "origin", "main", "feature"]);
    let fresh = fixture.workspace("fresh");
    std::fs::create_dir_all(&fresh).expect("fresh");
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let parent = git(&repo, &["rev-parse", "HEAD~1"]);
    let mut samples = serde_json::Map::new();
    let mut put = |key: &str, value: Value| {
        samples.insert(key.to_owned(), value);
    };
    put(
        "vcs.init",
        fixture.ok("vcs.init", json!({"cwd": text(&fresh)})).await,
    );
    put(
        "vcs.listRefs",
        fixture
            .ok("vcs.listRefs", json!({"cwd": cwd, "limit": 1}))
            .await,
    );
    put(
        "vcs.createRef",
        fixture
            .ok("vcs.createRef", json!({"cwd": cwd, "refName": "sample"}))
            .await,
    );
    let worktree = fixture
        .ok(
            "vcs.createWorktree",
            json!({"cwd": cwd, "refName": "main", "newRefName": "t3/sample", "path": null}),
        )
        .await;
    let worktree_path = worktree["worktree"]["path"].clone();
    put("vcs.createWorktree", worktree);
    put(
        "vcs.removeWorktree",
        fixture
            .ok(
                "vcs.removeWorktree",
                json!({"cwd": cwd, "path": worktree_path}),
            )
            .await,
    );
    put(
        "vcs.pull",
        fixture.ok("vcs.pull", json!({"cwd": cwd})).await,
    );
    put(
        "vcs.refreshStatus",
        fixture.ok("vcs.refreshStatus", json!({"cwd": cwd})).await,
    );
    put(
        "vcs.refreshBranch",
        fixture.ok("vcs.refreshBranch", json!({"cwd": cwd})).await,
    );
    let Dispatch::Stream {
        initial,
        mut updates,
    } = fixture
        .call("subscribeVcsStatus", json!({"cwd": cwd}))
        .await
    else {
        panic!("stream");
    };
    put("subscribeVcsStatus", initial[0].clone());
    // Moving the tracking ref changes the remote counts; staging changes the local status.
    git(
        &repo,
        &["update-ref", "refs/remotes/origin/feature", &parent],
    );
    std::fs::write(repo.join("three.txt"), "three\n").expect("write");
    git(&repo, &["add", "three.txt"]);
    fixture.ok("vcs.refreshBranch", json!({"cwd": cwd})).await;
    let mut events = Vec::new();
    while !(events.iter().any(|e: &Value| e["_tag"] == "localUpdated")
        && events.iter().any(|e: &Value| e["_tag"] == "remoteUpdated"))
    {
        events.extend(next_batch(&mut updates).await);
    }
    for event in events {
        let key = format!(
            "subscribeVcsStatus#{}",
            event["_tag"].as_str().expect("tag")
        );
        put(&key, event);
    }
    let Dispatch::Stream { initial, .. } = fixture
        .call("subscribeVcsBranch", json!({"cwd": cwd}))
        .await
    else {
        panic!("stream");
    };
    put("subscribeVcsBranch", initial[0].clone());
    put(
        "review.getBranchCommits",
        fixture
            .ok(
                "review.getBranchCommits",
                json!({"cwd": cwd, "baseRef": "main"}),
            )
            .await,
    );
    put(
        "review.getDiffPreview",
        fixture
            .ok(
                "review.getDiffPreview",
                json!({"cwd": cwd, "baseRef": "main"}),
            )
            .await,
    );
    put(
        "review.getDiffPreview#commit",
        fixture
            .ok(
                "review.getDiffPreview",
                json!({"cwd": cwd, "commitSha": head}),
            )
            .await,
    );
    put(
        "review.getDiffFileContents",
        fixture
            .ok(
                "review.getDiffFileContents",
                json!({
                    "cwd": cwd, "sourceKind": "commit", "changeType": "new",
                    "baseRef": parent, "headRef": head, "oldPath": "two.txt", "newPath": "two.txt",
                }),
            )
            .await,
    );
    put(
        "vcs.switchRef",
        fixture
            .ok("vcs.switchRef", json!({"cwd": cwd, "refName": "sample"}))
            .await,
    );
    put(
        "error:vcs.createRef",
        fixture
            .fail("vcs.createRef", json!({"cwd": cwd, "refName": "sample"}))
            .await,
    );
    put(
        "error:vcs.refreshStatus",
        fixture
            .fail("vcs.refreshStatus", json!({"cwd": cwd, "localOnly": 1}))
            .await,
    );
    put(
        "error:review.getDiffPreview",
        fixture
            .fail("review.getDiffPreview", json!({"cwd": "/"}))
            .await,
    );
    put(
        "error:vcs.init",
        fixture
            .fail("vcs.init", json!({"cwd": cwd, "kind": "jj"}))
            .await,
    );
    let denied = Fixture::with_scopes(&[]);
    put(
        "error:vcs.pull",
        match denied.call("vcs.pull", json!({"cwd": cwd})).await {
            Dispatch::Failure(error) => error,
            _ => panic!("denied"),
        },
    );
    Value::Object(samples)
}

#[tokio::test]
async fn responses_match_the_pinned_wire_samples() {
    let fixture = Fixture::new();
    let live = live_samples(&fixture).await;
    if let Some(out) = std::env::var_os("VCS_WIRE_SAMPLES_OUT") {
        let text = serde_json::to_string_pretty(&live).expect("json");
        std::fs::write(out, text + "\n").expect("write samples");
    }
    let pinned: Value = serde_json::from_str(include_str!("fixtures/vcs_wire_samples.json"))
        .expect("pinned samples parse");
    let pinned = pinned.as_object().expect("object");
    let live = live.as_object().expect("object");
    assert_eq!(
        pinned.keys().collect::<Vec<_>>(),
        live.keys().collect::<Vec<_>>(),
        "the pinned file covers every live sample"
    );
    for (method, sample) in pinned {
        assert_eq!(shape(&live[method]), shape(sample), "{method}");
    }
}
