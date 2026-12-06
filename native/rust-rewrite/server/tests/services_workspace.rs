//! Behavior tests for the workspace family: folder scanning and listing, worktree-layout
//! approvals, task folders, project create/mutate/delete with the original's command receipts,
//! and repository cloning with its progress subscription.
//!
//! Every path lives in a temp dir. A clone's remote is a local bare repository reached by a
//! `file://` URL, so nothing touches the network, and Git never reads the machine's own
//! configuration.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::time::Duration;

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, workspace};
use tempfile::TempDir;

const ALL_SCOPES: [&str; 5] = [
    "filesystem:read",
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "source-control:write",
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

    /// A folder inside the workspace that is not a repository.
    fn folder(&self, name: &str) -> PathBuf {
        let path = self.workspace(name);
        std::fs::create_dir_all(&path).expect("folder");
        path
    }

    /// A repository on `main` with one commit, inside the workspace.
    fn repo(&self, name: &str) -> PathBuf {
        let path = self.folder(name);
        git(&path, &["init", "-q", "-b", "main"]);
        std::fs::write(path.join("README.md"), "hello\n").expect("write");
        git(&path, &["add", "README.md"]);
        git(&path, &["commit", "-q", "-m", "Initial commit"]);
        path
    }

    /// A bare repository with one commit, to clone from over `file://`.
    fn origin(&self, name: &str) -> String {
        let source = self.root.join(format!("{name}-source"));
        std::fs::create_dir_all(&source).expect("source");
        git(&source, &["init", "-q", "-b", "main"]);
        std::fs::write(source.join("README.md"), "origin\n").expect("write");
        git(&source, &["add", "README.md"]);
        git(&source, &["commit", "-q", "-m", "Initial commit"]);
        let bare = self.root.join(format!("{name}.git"));
        git(
            &self.root,
            &["clone", "-q", "--bare", text(&source), text(&bare)],
        );
        format!("file://{}", text(&bare))
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        workspace::dispatch(&self.ctx, tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is owned by the workspace family"))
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
                    Dispatch::Success(value) => value,
                    Dispatch::Failure(error) => error,
                    Dispatch::Stream { .. } => unreachable!(),
                }
            ),
        }
    }

    /// A project whose workspace root is `root`, created through `projects.mutate`.
    async fn project(&self, project_id: &str, root: &Path) -> Value {
        self.ok(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": format!("create-{project_id}"),
                "projectId": project_id,
                "title": project_id,
                "workspaceRoot": text(root),
            }),
        )
        .await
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

/// The clone snapshots of the newest event, waiting for one that satisfies `done`.
async fn await_clone(
    updates: &mut tokio::sync::mpsc::Receiver<Vec<Value>>,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut last = Value::Null;
    loop {
        let event = tokio::time::timeout_at(deadline, updates.recv())
            .await
            .unwrap_or_else(|_| panic!("no clone event matched; last was {last}"))
            .expect("the clone stream stays open");
        let list = event.first().cloned().unwrap_or(Value::Null);
        let snapshot = list
            .as_array()
            .and_then(|clones| clones.first())
            .cloned()
            .unwrap_or(Value::Null);
        if done(&snapshot) {
            return snapshot;
        }
        last = snapshot;
    }
}

// ---------------------------------------------------------------- routing and permissions

#[tokio::test]
async fn other_families_tags_are_not_owned() {
    let fixture = Fixture::new();
    for tag in [
        "files.read",
        "vcs.status",
        "projects.ensureScratch",
        "projects.searchEntries",
        "workspace.unknown",
    ] {
        assert!(
            workspace::dispatch(&fixture.ctx, tag, &json!({}))
                .await
                .is_none(),
            "{tag}"
        );
    }
}

#[tokio::test]
async fn every_method_names_the_scope_it_needs() {
    let cases: [(&str, &str, Value); 16] = [
        (
            "workspace.listFolders",
            "filesystem:read",
            json!({"projectId": "p1"}),
        ),
        (
            "workspace.scanFolders",
            "filesystem:read",
            json!({"workspaceRoot": "/tmp"}),
        ),
        (
            "workspace.taskFolder",
            "filesystem:read",
            json!({"worktreePath": "/tmp"}),
        ),
        (
            "workspace.layoutCommands",
            "filesystem:read",
            json!({"projectId": "p1"}),
        ),
        (
            "workspace.addTaskFolderRepository",
            "source-control:write",
            json!({"threadId": "t1", "repositoryPath": "/tmp"}),
        ),
        (
            "workspace.approveLayoutCommands",
            "terminal:operate",
            json!({"projectId": "p1", "approvals": []}),
        ),
        (
            "projects.createNew",
            "orchestration:operate",
            json!({"name": "New"}),
        ),
        (
            "projects.mutate",
            "orchestration:operate",
            json!({"type": "project.delete", "commandId": "c1", "projectId": "p1"}),
        ),
        (
            "projects.createFromThread",
            "orchestration:operate",
            json!({"threadId": "t1"}),
        ),
        (
            "threads.moveWorkspace",
            "orchestration:operate",
            json!({"threadId": "t1", "target": {"type": "scratch"}}),
        ),
        (
            "projectClone.start",
            "source-control:write",
            json!({
                "projectId": "p1",
                "title": "P",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "destinationPath": "/tmp/x",
            }),
        ),
        (
            "projectClone.retry",
            "source-control:write",
            json!({"projectId": "p1"}),
        ),
        (
            "projectClone.cancel",
            "source-control:write",
            json!({"projectId": "p1"}),
        ),
        ("subscribeProjectClones", "orchestration:read", json!({})),
        (
            "subscribeWorktreeSetup",
            "orchestration:read",
            json!({"threadId": "t1"}),
        ),
        (
            "worktreeSetup.cancel",
            "orchestration:operate",
            json!({"threadId": "t1"}),
        ),
    ];
    for (tag, scope, payload) in cases {
        let scopes: Vec<&str> = ALL_SCOPES
            .iter()
            .copied()
            .chain(["terminal:operate"])
            .filter(|granted| *granted != scope)
            .collect();
        let fixture = Fixture::with_scopes(&scopes);
        let error = fixture.fail(tag, payload).await;
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{tag}");
        assert_eq!(error["requiredPermission"], scope, "{tag}");
    }
}

#[tokio::test]
async fn a_mutation_that_saves_scripts_also_needs_settings_write() {
    let scopes = ["orchestration:operate", "filesystem:read"];
    let fixture = Fixture::with_scopes(&scopes);
    let error = fixture
        .fail(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "c1",
                "projectId": "p1",
                "scripts": [],
            }),
        )
        .await;
    assert_eq!(error["requiredPermission"], "settings:write");
    // Without scripts the same method needs nothing more than orchestration:operate.
    let refused = fixture
        .fail(
            "projects.mutate",
            json!({"type": "project.update", "commandId": "c1", "projectId": "p1"}),
        )
        .await;
    assert_eq!(refused["_tag"], "ProjectMutationError");
}

// ---------------------------------------------------------------- payload refusals

#[tokio::test]
async fn each_method_refuses_a_bad_payload_with_its_own_error() {
    let fixture = Fixture::with_scopes(
        &ALL_SCOPES
            .iter()
            .copied()
            .chain(["terminal:operate"])
            .collect::<Vec<_>>(),
    );
    let cases: [(&str, Value, &str); 10] = [
        (
            "workspace.listFolders",
            json!({"projectId": "   "}),
            "WorkspaceFoldersError",
        ),
        ("workspace.scanFolders", json!({}), "WorkspaceFoldersError"),
        (
            "workspace.taskFolder",
            json!({"worktreePath": 7}),
            "TaskFolderError",
        ),
        (
            "workspace.layoutCommands",
            json!({"projectId": null}),
            "TaskFolderError",
        ),
        (
            "workspace.approveLayoutCommands",
            json!({"projectId": "p1", "approvals": [{"kind": "both", "command": "x"}]}),
            "TaskFolderError",
        ),
        (
            "projects.createNew",
            json!({"name": " "}),
            "OrchestrationDispatchCommandError",
        ),
        (
            "projects.createFromThread",
            json!({}),
            "OrchestrationDispatchCommandError",
        ),
        (
            "threads.moveWorkspace",
            json!({"threadId": "t1", "target": {"type": "project"}}),
            "OrchestrationDispatchCommandError",
        ),
        (
            "projects.mutate",
            json!({"type": "project.rename", "commandId": "c1", "projectId": "p1"}),
            "ProjectMutationError",
        ),
        (
            "projectClone.retry",
            json!({"projectId": ""}),
            "SourceControlRepositoryError",
        ),
    ];
    for (tag, payload, expected) in cases {
        let error = fixture.fail(tag, payload).await;
        assert_eq!(error["_tag"], expected, "{tag}: {error}");
    }
}

#[tokio::test]
async fn a_method_whose_errors_cannot_carry_a_refusal_raises_a_defect() {
    let fixture = Fixture::new();
    for (tag, payload) in [
        ("projectClone.cancel", json!({})),
        ("subscribeWorktreeSetup", json!({"threadId": 1})),
        ("worktreeSetup.cancel", json!({"threadId": " "})),
    ] {
        let error = fixture.fail(tag, payload).await;
        // `service_lane` turns a tag ending in `InvalidPayload` into the Die defect the
        // original's RPC layer raises when a payload fails to decode.
        assert!(
            error["_tag"]
                .as_str()
                .is_some_and(|tag| tag.ends_with("InvalidPayload")),
            "{tag}: {error}"
        );
    }
}

#[tokio::test]
async fn a_null_optional_key_is_refused_but_an_absent_one_is_not() {
    let fixture = Fixture::new();
    let root = fixture.folder("p");
    fixture.project("p1", &root).await;
    let refused = fixture
        .fail(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "c-null",
                "projectId": "p1",
                "pinned": null,
            }),
        )
        .await;
    assert_eq!(refused["_tag"], "ProjectMutationError");
    let updated = fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "c-absent",
                "projectId": "p1",
                "faviconPath": null,
            }),
        )
        .await;
    // `faviconPath` is nullable, so null is the value that clears it.
    assert_eq!(updated["faviconPath"], Value::Null);
}

// ---------------------------------------------------------------- folder scanning

#[tokio::test]
async fn a_scan_lists_child_repositories_and_plain_folders() {
    let fixture = Fixture::new();
    let root = fixture.folder("mono");
    git(&root, &["init", "-q", "-b", "main"]);
    fixture.repo("mono/one");
    // A wrapper folder is looked into once, so a repository one level down is found too.
    fixture.repo("mono/packages/two");
    // Neither a plain folder with no repository in it nor a file is offered.
    fixture.folder("mono/plain");
    fixture.folder("mono/.hidden");
    fixture.repo("mono/node_modules/dep");
    std::fs::write(root.join("note.txt"), "x").expect("write");
    let result = fixture
        .ok(
            "workspace.scanFolders",
            json!({"workspaceRoot": text(&root)}),
        )
        .await;
    assert_eq!(result["workspaceRoot"], json!(text(&root)));
    assert_eq!(result["isGitRepository"], json!(true));
    assert_eq!(result["codeWorkspaceFile"], Value::Null);
    let folders = result["folders"].as_array().expect("folders");
    let listed: Vec<(&str, bool, &str)> = folders
        .iter()
        .map(|folder| {
            (
                folder["name"].as_str().expect("name"),
                folder["isGitRepository"].as_bool().expect("flag"),
                folder["source"].as_str().expect("source"),
            )
        })
        .collect();
    assert_eq!(
        listed,
        vec![("one", true, "child"), ("two", true, "child")],
        "only folders with their own history are offered, in order"
    );
}

#[tokio::test]
async fn a_code_workspace_file_replaces_the_child_scan() {
    let fixture = Fixture::new();
    let root = fixture.folder("ws");
    fixture.repo("ws/alpha");
    fixture.folder("ws/beta");
    let file = root.join("team.code-workspace");
    std::fs::write(
        &file,
        json!({"folders": [{"path": "alpha", "name": "Alpha"}, {"path": "../outside"}]})
            .to_string(),
    )
    .expect("write");
    fixture.folder("outside");
    let result = fixture
        .ok(
            "workspace.scanFolders",
            json!({"workspaceRoot": text(&root)}),
        )
        .await;
    assert_eq!(result["codeWorkspaceFile"], json!(text(&file)));
    let folders = result["folders"].as_array().expect("folders");
    assert_eq!(folders.len(), 2);
    assert_eq!(folders[0]["name"], "Alpha");
    assert_eq!(folders[0]["source"], "code-workspace");
    assert_eq!(folders[0]["isGitRepository"], json!(true));
    assert_eq!(folders[1]["name"], "outside");
}

#[tokio::test]
async fn a_scan_of_a_missing_folder_is_refused() {
    let fixture = Fixture::new();
    let missing = fixture.workspace("not-here");
    let error = fixture
        .fail(
            "workspace.scanFolders",
            json!({"workspaceRoot": text(&missing)}),
        )
        .await;
    assert_eq!(error["_tag"], "WorkspaceFoldersError");
    assert_eq!(error["operation"], "scan");
    assert!(
        error["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("Could not read")),
        "{error}"
    );
}

#[tokio::test]
async fn listing_a_projects_folders_discovers_repositories_and_keeps_added_ones() {
    let fixture = Fixture::new();
    let root = fixture.folder("proj");
    let inner = fixture.repo("proj/inner");
    let added = fixture.repo("added");
    let empty = fixture.folder("empty-repo");
    git(&empty, &["init", "-q", "-b", "main"]);
    let gone = fixture.repo("gone");
    fixture.project("p1", &root).await;
    fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "track",
                "projectId": "p1",
                "trackFolders": [
                    {"path": text(&added), "name": "Added"},
                    {"path": text(&empty), "name": "Empty"},
                    {"path": text(&gone), "name": "Gone"},
                ],
            }),
        )
        .await;
    // A folder that was tracked and has since been removed is reported as missing.
    std::fs::remove_dir_all(&gone).expect("remove");
    let result = fixture
        .ok("workspace.listFolders", json!({"projectId": "p1"}))
        .await;
    let folders = result["folders"].as_array().expect("folders");
    let listed: Vec<(&str, &str, bool)> = folders
        .iter()
        .map(|folder| {
            (
                folder["name"].as_str().expect("name"),
                folder["state"].as_str().expect("state"),
                folder["discovered"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    assert_eq!(
        listed,
        vec![
            ("inner", "git", true),
            ("Added", "git", false),
            ("Empty", "git", false),
            ("Gone", "missing", false),
        ],
        "discovered repositories come first, then the folders someone added"
    );
    assert_eq!(folders[0]["path"], json!(text(&inner)));
    // A repository with no commit has nothing for a worktree to check out.
    assert_eq!(folders[2]["hasCommits"], json!(false));
    assert!(folders[1].get("hasCommits").is_none());
}

#[tokio::test]
async fn listing_the_folders_of_an_unknown_project_is_refused() {
    let fixture = Fixture::new();
    let error = fixture
        .fail("workspace.listFolders", json!({"projectId": "nope"}))
        .await;
    assert_eq!(error["_tag"], "WorkspaceFoldersError");
    assert_eq!(error["operation"], "list");
}

// ---------------------------------------------------------------- layout commands

#[tokio::test]
async fn layout_commands_come_from_the_projects_t3_file() {
    let fixture = Fixture::new();
    let root = fixture.folder("laid-out");
    std::fs::write(
        root.join("t3.json"),
        r#"{
            // the layout this project wants
            "worktreeLayout": {"create": "./setup.sh", "remove": "./teardown.sh"},
        }"#,
    )
    .expect("write");
    fixture.project("p1", &root).await;
    let result = fixture
        .ok("workspace.layoutCommands", json!({"projectId": "p1"}))
        .await;
    assert_eq!(
        result["commands"],
        json!([
            {"kind": "create", "command": "./setup.sh", "approved": false},
            {"kind": "remove", "command": "./teardown.sh", "approved": false},
        ])
    );
}

#[tokio::test]
async fn a_project_with_no_t3_file_declares_no_layout() {
    let fixture = Fixture::new();
    let root = fixture.folder("plain");
    fixture.project("p1", &root).await;
    let result = fixture
        .ok("workspace.layoutCommands", json!({"projectId": "p1"}))
        .await;
    assert_eq!(result["commands"], json!([]));
}

#[tokio::test]
async fn an_approval_covers_the_exact_text_that_was_shown() {
    let fixture = Fixture::with_scopes(
        &ALL_SCOPES
            .iter()
            .copied()
            .chain(["terminal:operate"])
            .collect::<Vec<_>>(),
    );
    let root = fixture.folder("approve");
    let t3 = root.join("t3.json");
    std::fs::write(
        &t3,
        json!({"worktreeLayout": {"create": "./setup.sh"}}).to_string(),
    )
    .expect("write");
    fixture.project("p1", &root).await;
    let approved = fixture
        .ok(
            "workspace.approveLayoutCommands",
            json!({
                "projectId": "p1",
                "approvals": [{"kind": "create", "command": "./setup.sh"}],
            }),
        )
        .await;
    assert_eq!(approved["commands"][0]["approved"], json!(true));

    // The file changed after the approval, so the new text is not approved.
    std::fs::write(
        &t3,
        json!({"worktreeLayout": {"create": "./setup.sh --force"}}).to_string(),
    )
    .expect("write");
    let after = fixture
        .ok("workspace.layoutCommands", json!({"projectId": "p1"}))
        .await;
    assert_eq!(after["commands"][0]["command"], "./setup.sh --force");
    assert_eq!(after["commands"][0]["approved"], json!(false));

    // Null withdraws the approval, and the old text is no longer approved either.
    std::fs::write(
        &t3,
        json!({"worktreeLayout": {"create": "./setup.sh"}}).to_string(),
    )
    .expect("write");
    let withdrawn = fixture
        .ok(
            "workspace.approveLayoutCommands",
            json!({
                "projectId": "p1",
                "approvals": [{"kind": "create", "command": null}],
            }),
        )
        .await;
    assert_eq!(withdrawn["commands"][0]["approved"], json!(false));
}

#[tokio::test]
async fn an_approval_for_an_unknown_project_is_still_recorded_then_refused() {
    let fixture = Fixture::with_scopes(&["terminal:operate", "filesystem:read"]);
    let error = fixture
        .fail(
            "workspace.approveLayoutCommands",
            json!({
                "projectId": "ghost",
                "approvals": [{"kind": "create", "command": "x"}],
            }),
        )
        .await;
    assert_eq!(error["_tag"], "TaskFolderError");
    assert_eq!(error["operation"], "read");
}

// ---------------------------------------------------------------- task folders

#[tokio::test]
async fn a_path_outside_every_task_folder_has_none() {
    let fixture = Fixture::new();
    let result = fixture
        .ok(
            "workspace.taskFolder",
            json!({"worktreePath": text(&fixture.root)}),
        )
        .await;
    assert_eq!(result["taskFolder"], Value::Null);
}

#[tokio::test]
async fn adding_a_repository_to_a_task_folder_is_refused_without_threads() {
    let fixture = Fixture::new();
    let error = fixture
        .fail(
            "workspace.addTaskFolderRepository",
            json!({"threadId": "t1", "repositoryPath": "/tmp/repo"}),
        )
        .await;
    assert_eq!(error["_tag"], "TaskFolderError");
    assert_eq!(error["operation"], "add-repository");
}

// ---------------------------------------------------------------- projects

#[tokio::test]
async fn creating_a_project_returns_the_whole_project() {
    let fixture = Fixture::new();
    let root = fixture.folder("created");
    let project = fixture.project("p1", &root).await;
    assert_eq!(project["id"], "p1");
    assert_eq!(project["title"], "p1");
    assert_eq!(project["workspaceRoot"], json!(text(&root)));
    assert_eq!(project["repositoryIdentity"], Value::Null);
    assert_eq!(project["scripts"], json!([]));
    assert_eq!(project["trackedFolders"], json!([]));
    assert_eq!(project["deletedAt"], Value::Null);
    assert!(project.get("autoPull").is_none(), "unset keys stay absent");
    assert!(
        project["createdAt"]
            .as_str()
            .is_some_and(|text| text.ends_with('Z')),
        "{project}"
    );
}

#[tokio::test]
async fn a_create_can_make_its_workspace_root() {
    let fixture = Fixture::new();
    let root = fixture.workspace("fresh/deep");
    let project = fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "c1",
                "projectId": "p1",
                "title": "Fresh",
                "workspaceRoot": text(&root),
                "createWorkspaceRootIfMissing": true,
            }),
        )
        .await;
    assert_eq!(project["workspaceRoot"], json!(text(&root)));
    assert!(root.is_dir());
}

#[tokio::test]
async fn a_create_without_the_flag_refuses_a_missing_root() {
    let fixture = Fixture::new();
    let root = fixture.workspace("absent");
    let error = fixture
        .fail(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "c1",
                "projectId": "p1",
                "title": "Absent",
                "workspaceRoot": text(&root),
            }),
        )
        .await;
    assert_eq!(error["_tag"], "ProjectMutationError");
    assert_eq!(error["commandId"], "c1");
    assert_eq!(error["message"], "Failed to mutate project.");
}

#[tokio::test]
async fn a_command_replays_its_first_outcome() {
    let fixture = Fixture::new();
    let first = fixture.folder("first");
    let second = fixture.folder("second");
    let created = fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "once",
                "projectId": "p1",
                "title": "First",
                "workspaceRoot": text(&first),
            }),
        )
        .await;
    // The same command id, different fields: the receipt replays the project it made.
    let replayed = fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "once",
                "projectId": "p1",
                "title": "Second",
                "workspaceRoot": text(&second),
            }),
        )
        .await;
    assert_eq!(created, replayed);
    assert_eq!(replayed["title"], "First");
}

#[tokio::test]
async fn a_command_id_used_for_another_project_is_refused() {
    let fixture = Fixture::new();
    let first = fixture.folder("one");
    let second = fixture.folder("two");
    fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "shared",
                "projectId": "p1",
                "title": "One",
                "workspaceRoot": text(&first),
            }),
        )
        .await;
    let error = fixture
        .fail(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "shared",
                "projectId": "p2",
                "title": "Two",
                "workspaceRoot": text(&second),
            }),
        )
        .await;
    assert_eq!(error["_tag"], "ProjectMutationError");
    assert_eq!(error["commandId"], "shared");
}

#[tokio::test]
async fn two_projects_cannot_own_one_folder() {
    let fixture = Fixture::new();
    let root = fixture.folder("shared-root");
    fixture.project("p1", &root).await;
    let error = fixture
        .fail(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "c2",
                "projectId": "p2",
                "title": "Second",
                "workspaceRoot": text(&root),
            }),
        )
        .await;
    assert_eq!(error["message"], "Failed to mutate project.");
    // The refusal is a receipt too, so the same command replays it rather than succeeding.
    let again = fixture
        .fail(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "c2",
                "projectId": "p2",
                "title": "Second",
                "workspaceRoot": text(&root),
            }),
        )
        .await;
    assert_eq!(error, again);
}

#[tokio::test]
async fn a_delete_frees_the_folder_for_another_project() {
    let fixture = Fixture::new();
    let root = fixture.folder("reused");
    fixture.project("p1", &root).await;
    let deleted = fixture
        .ok(
            "projects.mutate",
            json!({"type": "project.delete", "commandId": "d1", "projectId": "p1"}),
        )
        .await;
    assert!(
        deleted["deletedAt"].as_str().is_some(),
        "a deleted project keeps its row: {deleted}"
    );
    let reused = fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "c2",
                "projectId": "p2",
                "title": "Reused",
                "workspaceRoot": text(&root),
            }),
        )
        .await;
    assert_eq!(reused["id"], "p2");
    // A deleted project is no longer readable by the folder methods.
    let error = fixture
        .fail("workspace.listFolders", json!({"projectId": "p1"}))
        .await;
    assert_eq!(error["operation"], "list");
}

#[tokio::test]
async fn deleting_a_project_that_is_not_there_is_refused() {
    let fixture = Fixture::new();
    let error = fixture
        .fail(
            "projects.mutate",
            json!({"type": "project.delete", "commandId": "d1", "projectId": "ghost"}),
        )
        .await;
    assert_eq!(error["_tag"], "ProjectMutationError");
    assert_eq!(error["message"], "Failed to mutate project.");
}

#[tokio::test]
async fn an_update_changes_only_the_keys_it_carries() {
    let fixture = Fixture::new();
    let root = fixture.folder("updated");
    let moved = fixture.folder("moved");
    let created = fixture.project("p1", &root).await;
    let updated = fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "u1",
                "projectId": "p1",
                "title": "  Renamed  ",
                "workspaceRoot": text(&moved),
                "autoPull": true,
                "pinned": true,
                "defaultThreadEnvMode": "worktree",
                "projectIcon": {"kind": "monogram", "text": "RN", "color": "teal"},
                "defaultModelSelection": {
                    "instanceId": "anthropic",
                    "model": "sonnet",
                    "options": [{"id": "effort", "value": "high"}],
                },
                "scripts": [{
                    "id": "dev",
                    "name": "Dev",
                    "command": "npm run dev",
                    "icon": "play",
                    "runOnWorktreeCreate": false,
                }],
            }),
        )
        .await;
    assert_eq!(updated["title"], "Renamed");
    assert_eq!(updated["workspaceRoot"], json!(text(&moved)));
    assert_eq!(updated["autoPull"], json!(true));
    assert_eq!(updated["defaultThreadEnvMode"], "worktree");
    assert_eq!(updated["projectIcon"]["text"], "RN");
    assert_eq!(updated["defaultModelSelection"]["instanceId"], "anthropic");
    assert_eq!(updated["scripts"][0]["id"], "dev");
    assert!(updated["pinnedAt"].as_str().is_some(), "{updated}");
    assert_eq!(updated["id"], created["id"]);
    assert_eq!(updated["createdAt"], created["createdAt"]);

    // A later update that carries nothing else leaves all of it in place.
    let touched = fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "u2",
                "projectId": "p1",
                "archived": true,
            }),
        )
        .await;
    assert_eq!(touched["title"], "Renamed");
    assert_eq!(touched["scripts"], updated["scripts"]);
    assert!(touched["archivedAt"].as_str().is_some(), "{touched}");
}

#[tokio::test]
async fn tracked_folders_are_added_and_removed_by_path() {
    let fixture = Fixture::new();
    let root = fixture.folder("tracking");
    let one = fixture.repo("one");
    let two = fixture.repo("two");
    fixture.project("p1", &root).await;
    let tracked = fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "t1",
                "projectId": "p1",
                "trackFolders": [
                    {"path": text(&one), "name": "One"},
                    {"path": text(&two), "name": "Two"},
                ],
            }),
        )
        .await;
    assert_eq!(
        tracked["trackedFolders"],
        json!([
            {"path": text(&one), "name": "One"},
            {"path": text(&two), "name": "Two"},
        ])
    );
    let untracked = fixture
        .ok(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "t2",
                "projectId": "p1",
                "untrackFolders": [text(&one)],
            }),
        )
        .await;
    assert_eq!(
        untracked["trackedFolders"],
        json!([{"path": text(&two), "name": "Two"}])
    );
}

#[tokio::test]
async fn a_script_with_an_unusable_id_is_refused() {
    let fixture = Fixture::new();
    let root = fixture.folder("scripts");
    fixture.project("p1", &root).await;
    let error = fixture
        .fail(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "s1",
                "projectId": "p1",
                "scripts": [{
                    "id": "Dev Script",
                    "name": "Dev",
                    "command": "npm run dev",
                    "icon": "play",
                    "runOnWorktreeCreate": false,
                }],
            }),
        )
        .await;
    assert_eq!(error["_tag"], "ProjectMutationError");
    assert_eq!(error["commandId"], "s1");
}

#[tokio::test]
async fn a_new_named_project_is_scaffolded_and_registered() {
    let fixture = Fixture::new();
    let result = fixture
        .ok("projects.createNew", json!({"name": "  Café Notes  "}))
        .await;
    let root = PathBuf::from(result["workspaceRoot"].as_str().expect("workspaceRoot"));
    assert!(root.join("README.md").is_file());
    assert!(root.join("assets/icon.svg").is_file());
    assert_eq!(
        root.file_name().and_then(|name| name.to_str()),
        Some("cafe-notes"),
        "the folder name folds the accent"
    );
    assert_eq!(git(&root, &["log", "-1", "--format=%s"]), "Initial commit");
    assert!(result.get("commitError").is_none(), "{result}");
    // The project is in the store under the id the result names.
    let project_id = result["projectId"].as_str().expect("projectId");
    let folders = fixture
        .ok("workspace.listFolders", json!({"projectId": project_id}))
        .await;
    assert_eq!(folders["folders"], json!([]));
}

#[tokio::test]
async fn a_second_project_of_the_same_name_claims_another_folder() {
    let fixture = Fixture::new();
    let first = fixture
        .ok("projects.createNew", json!({"name": "Notes"}))
        .await;
    let second = fixture
        .ok("projects.createNew", json!({"name": "Notes"}))
        .await;
    assert_ne!(first["workspaceRoot"], second["workspaceRoot"]);
    assert_ne!(first["projectId"], second["projectId"]);
    assert!(
        second["workspaceRoot"]
            .as_str()
            .is_some_and(|root| root.ends_with("notes-2")),
        "{second}"
    );
}

#[tokio::test]
async fn the_methods_that_need_a_thread_report_a_typed_refusal() {
    let fixture = Fixture::new();
    let from_thread = fixture
        .fail("projects.createFromThread", json!({"threadId": "t1"}))
        .await;
    assert_eq!(from_thread["_tag"], "OrchestrationDispatchCommandError");
    assert!(
        from_thread["message"]
            .as_str()
            .is_some_and(|message| message.contains("thread record")),
        "{from_thread}"
    );
    for target in [
        json!({"type": "scratch"}),
        json!({"type": "project", "projectId": "p1"}),
        json!({"type": "directory", "path": "/tmp"}),
        json!({"type": "project-directory", "path": "/tmp"}),
    ] {
        let moved = fixture
            .fail(
                "threads.moveWorkspace",
                json!({"threadId": "t1", "target": target}),
            )
            .await;
        assert_eq!(moved["_tag"], "OrchestrationDispatchCommandError");
    }
}

// ---------------------------------------------------------------- worktree setup

#[tokio::test]
async fn a_thread_with_no_setup_streams_one_null_and_cancels_nothing() {
    let fixture = Fixture::new();
    let (initial, mut updates) = fixture
        .stream("subscribeWorktreeSetup", json!({"threadId": "t1"}))
        .await;
    assert_eq!(initial, vec![Value::Null]);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), updates.recv())
            .await
            .is_err(),
        "no update follows"
    );
    let cancelled = fixture
        .ok("worktreeSetup.cancel", json!({"threadId": "t1"}))
        .await;
    assert_eq!(cancelled, json!({"cancelled": false}));
}

// ---------------------------------------------------------------- cloning

#[tokio::test]
async fn a_clone_reports_progress_and_finishes() {
    let fixture = Fixture::new();
    let url = fixture.origin("remote");
    let destination = fixture.workspace("cloned");
    let (initial, mut updates) = fixture.stream("subscribeProjectClones", json!({})).await;
    assert_eq!(initial, vec![json!([])]);
    let started = fixture
        .ok(
            "projectClone.start",
            json!({
                "projectId": "p1",
                "title": "Cloned",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "remoteUrl": url,
                "destinationPath": text(&destination),
            }),
        )
        .await;
    assert_eq!(
        started,
        json!({
            "projectId": "p1",
            "cwd": text(&destination),
            "remoteUrl": url,
            "repository": Value::Null,
        })
    );
    let done = await_clone(&mut updates, |snapshot| snapshot["phase"] == "done").await;
    // `ProjectCloneStage` has no finished member, so the stage stays where the clone got to.
    assert!(
        [
            "connecting",
            "counting",
            "receiving",
            "resolving",
            "checkout"
        ]
        .contains(&done["stage"].as_str().expect("stage")),
        "{done}"
    );
    assert_eq!(done["percent"], json!(100));
    assert_eq!(done["error"], Value::Null);
    assert_eq!(done["stalled"], json!(false));
    assert!(done["endedAt"].as_str().is_some(), "{done}");
    assert!(destination.join("README.md").is_file());
    assert!(destination.join(".git").exists());
    // The project the clone registered owns the destination.
    let folders = fixture
        .ok("workspace.listFolders", json!({"projectId": "p1"}))
        .await;
    assert_eq!(folders["folders"], json!([]));
}

#[tokio::test]
async fn a_clone_from_a_url_that_is_not_there_fails_with_a_redacted_remote() {
    let fixture = Fixture::new();
    let missing = fixture.root.join("no-such.git");
    let url = format!("https://user:secret@example.invalid/{}", text(&missing));
    let destination = fixture.workspace("broken");
    let (_, mut updates) = fixture.stream("subscribeProjectClones", json!({})).await;
    fixture
        .ok(
            "projectClone.start",
            json!({
                "projectId": "p1",
                "title": "Broken",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "remoteUrl": url,
                "destinationPath": text(&destination),
            }),
        )
        .await;
    let failed = await_clone(&mut updates, |snapshot| snapshot["phase"] == "failed").await;
    assert!(failed["error"].as_str().is_some(), "{failed}");
    let reported = serde_json::to_string(&failed).expect("json");
    assert!(
        !reported.contains("secret"),
        "the password never reaches a snapshot: {reported}"
    );
    assert!(
        !reported.contains("user:"),
        "the userinfo is gone from the remote and the error alike: {reported}"
    );
    assert!(
        failed["remoteUrl"]
            .as_str()
            .is_some_and(|remote| remote.starts_with("https://example.invalid/")),
        "the path stays, as the original's redaction leaves it: {failed}"
    );
    // A failed clone can be retried, which clears what it left behind.
    let retried = fixture
        .ok("projectClone.retry", json!({"projectId": "p1"}))
        .await;
    assert_eq!(retried, json!({"applied": true}));
}

#[tokio::test]
async fn cancelling_a_clone_ends_it() {
    let fixture = Fixture::new();
    let url = fixture.origin("cancelled");
    let destination = fixture.workspace("to-cancel");
    let (_, mut updates) = fixture.stream("subscribeProjectClones", json!({})).await;
    fixture
        .ok(
            "projectClone.start",
            json!({
                "projectId": "p1",
                "title": "Cancel",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "remoteUrl": url,
                "destinationPath": text(&destination),
            }),
        )
        .await;
    let applied = fixture
        .ok("projectClone.cancel", json!({"projectId": "p1"}))
        .await;
    assert_eq!(applied, json!({"applied": true}));
    let settled = await_clone(&mut updates, |snapshot| {
        snapshot["phase"] == "cancelled" || snapshot["phase"] == "done"
    })
    .await;
    // A clone that finished before the cancel landed is reported as done, not cancelled.
    assert!(
        settled["phase"] == "cancelled" || settled["phase"] == "done",
        "{settled}"
    );
    // Cancelling again changes nothing.
    let again = fixture
        .ok("projectClone.cancel", json!({"projectId": "p1"}))
        .await;
    assert_eq!(again, json!({"applied": false}));
}

#[tokio::test]
async fn a_clone_needs_a_remote_to_clone_from() {
    let fixture = Fixture::new();
    let destination = fixture.workspace("nothing");
    let error = fixture
        .fail(
            "projectClone.start",
            json!({
                "projectId": "p1",
                "title": "Nothing",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "destinationPath": text(&destination),
            }),
        )
        .await;
    assert_eq!(error["_tag"], "SourceControlRepositoryError");
    assert_eq!(error["operation"], "cloneRepository");
    assert_eq!(
        error["detail"],
        "Enter a repository path or clone URL before cloning."
    );
}

#[tokio::test]
async fn a_repository_without_a_provider_asks_for_one() {
    let fixture = Fixture::new();
    let destination = fixture.workspace("no-provider");
    let error = fixture
        .fail(
            "projectClone.start",
            json!({
                "projectId": "p1",
                "title": "Pick one",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "provider": "unknown",
                "repository": "owner/name",
                "destinationPath": text(&destination),
            }),
        )
        .await;
    assert_eq!(error["provider"], "unknown");
    assert_eq!(
        error["detail"],
        "Choose a source control provider before continuing."
    );
}

#[tokio::test]
async fn a_repository_on_a_provider_cannot_be_looked_up_here() {
    let fixture = Fixture::new();
    let destination = fixture.workspace("forge");
    let error = fixture
        .fail(
            "projectClone.start",
            json!({
                "projectId": "p1",
                "title": "Forge",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "provider": "github",
                "repository": "owner/name",
                "destinationPath": text(&destination),
            }),
        )
        .await;
    assert_eq!(error["_tag"], "SourceControlRepositoryError");
    assert_eq!(error["provider"], "github");
    assert_eq!(
        error["detail"],
        "The source control operation could not be completed."
    );
}

#[tokio::test]
async fn a_destination_that_is_not_empty_is_refused() {
    let fixture = Fixture::new();
    let url = fixture.origin("busy");
    let destination = fixture.folder("occupied");
    std::fs::write(destination.join("file.txt"), "x").expect("write");
    let error = fixture
        .fail(
            "projectClone.start",
            json!({
                "projectId": "p1",
                "title": "Occupied",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "remoteUrl": url,
                "destinationPath": text(&destination),
            }),
        )
        .await;
    assert_eq!(error["_tag"], "SourceControlRepositoryError");
    assert_eq!(error["provider"], "unknown");
}

#[tokio::test]
async fn a_second_clone_into_the_same_destination_waits_for_the_first() {
    let fixture = Fixture::new();
    let url = fixture.origin("twice");
    let destination = fixture.workspace("one-at-a-time");
    let payload = json!({
        "projectId": "p1",
        "title": "Once",
        "createdAt": "2026-01-01T00:00:00.000Z",
        "remoteUrl": url,
        "destinationPath": text(&destination),
    });
    fixture.ok("projectClone.start", payload.clone()).await;
    let mut second = payload;
    second["projectId"] = json!("p2");
    second["title"] = json!("Twice");
    let error = fixture.fail("projectClone.start", second).await;
    assert_eq!(error["_tag"], "SourceControlRepositoryError");
    assert_eq!(
        error["detail"],
        "A clone into this destination is already in progress."
    );
}

#[tokio::test]
async fn cancelling_or_retrying_a_clone_nobody_started_changes_nothing() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture
            .ok("projectClone.cancel", json!({"projectId": "ghost"}))
            .await,
        json!({"applied": false})
    );
    assert_eq!(
        fixture
            .ok("projectClone.retry", json!({"projectId": "ghost"}))
            .await,
        json!({"applied": false})
    );
}

#[tokio::test]
async fn deleting_a_project_forgets_its_clone() {
    let fixture = Fixture::new();
    let url = fixture.origin("forgotten");
    let destination = fixture.workspace("to-forget");
    let (_, mut updates) = fixture.stream("subscribeProjectClones", json!({})).await;
    fixture
        .ok(
            "projectClone.start",
            json!({
                "projectId": "p1",
                "title": "Forget",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "remoteUrl": url,
                "destinationPath": text(&destination),
            }),
        )
        .await;
    await_clone(&mut updates, |snapshot| snapshot["phase"] == "done").await;
    fixture
        .ok(
            "projects.mutate",
            json!({"type": "project.delete", "commandId": "d1", "projectId": "p1"}),
        )
        .await;
    let (initial, _) = fixture.stream("subscribeProjectClones", json!({})).await;
    assert_eq!(initial, vec![json!([])]);
}

// ---------------------------------------------------------------- pinned wire samples

/// The shape of a value: keys and types, not the paths and ids a temp dir makes up.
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

/// Live responses for every reply family, in the order of
/// `tests/fixtures/workspace_wire_samples.json`.
async fn live_samples(fixture: &Fixture) -> Value {
    let root = fixture.folder("samples");
    std::fs::write(
        root.join("t3.json"),
        json!({"worktreeLayout": {"create": "./setup.sh", "remove": "./teardown.sh"}}).to_string(),
    )
    .expect("write");
    let inner = fixture.repo("samples/inner");
    let url = fixture.origin("samples-remote");
    let destination = fixture.workspace("samples-clone");
    let mut samples = serde_json::Map::new();
    let mut put = |key: &str, value: Value| {
        samples.insert(key.to_owned(), value);
    };
    put(
        "projects.mutate",
        fixture
            .ok(
                "projects.mutate",
                json!({
                    "type": "project.create",
                    "commandId": "sample-create",
                    "projectId": "sample",
                    "title": "Sample",
                    "workspaceRoot": text(&root),
                    "trackedFolders": [{"path": text(&inner), "name": "Inner"}],
                }),
            )
            .await,
    );
    put(
        "projects.mutate.update",
        fixture
            .ok(
                "projects.mutate",
                json!({
                    "type": "project.update",
                    "commandId": "sample-update",
                    "projectId": "sample",
                    "autoPull": true,
                    "pinned": true,
                    "archived": true,
                    "faviconPath": "assets/icon.svg",
                    "defaultThreadEnvMode": "worktree",
                    "projectIcon": {"kind": "lucide", "name": "rocket", "color": "violet"},
                    "defaultModelSelection": {
                        "instanceId": "anthropic",
                        "model": "sonnet",
                        "options": [{"id": "effort", "value": "high"}],
                    },
                    "scripts": [{
                        "id": "dev",
                        "name": "Dev",
                        "command": "npm run dev",
                        "icon": "play",
                        "runOnWorktreeCreate": true,
                        "runOnSettle": false,
                        "stopOnSettle": true,
                        "async": true,
                        "autoOpenPreview": false,
                        "previewUrl": "http://127.0.0.1:5173",
                    }],
                }),
            )
            .await,
    );
    put(
        "workspace.listFolders",
        fixture
            .ok("workspace.listFolders", json!({"projectId": "sample"}))
            .await,
    );
    put(
        "workspace.scanFolders",
        fixture
            .ok(
                "workspace.scanFolders",
                json!({"workspaceRoot": text(&root)}),
            )
            .await,
    );
    put(
        "workspace.taskFolder",
        fixture
            .ok("workspace.taskFolder", json!({"worktreePath": text(&root)}))
            .await,
    );
    put(
        "workspace.layoutCommands",
        fixture
            .ok("workspace.layoutCommands", json!({"projectId": "sample"}))
            .await,
    );
    put(
        "workspace.approveLayoutCommands",
        fixture
            .ok(
                "workspace.approveLayoutCommands",
                json!({
                    "projectId": "sample",
                    "approvals": [{"kind": "create", "command": "./setup.sh"}],
                }),
            )
            .await,
    );
    put(
        "projects.createNew",
        fixture
            .ok("projects.createNew", json!({"name": "Sample New"}))
            .await,
    );
    let (initial, mut updates) = fixture.stream("subscribeProjectClones", json!({})).await;
    put(
        "subscribeProjectClones.initial",
        initial.first().cloned().expect("one initial event"),
    );
    put(
        "projectClone.start",
        fixture
            .ok(
                "projectClone.start",
                json!({
                    "projectId": "clone-sample",
                    "title": "Clone Sample",
                    "createdAt": "2026-01-01T00:00:00.000Z",
                    "remoteUrl": url,
                    "destinationPath": text(&destination),
                }),
            )
            .await,
    );
    put(
        "subscribeProjectClones.update",
        json!([await_clone(&mut updates, |snapshot| snapshot["phase"] == "done").await]),
    );
    put(
        "projectClone.cancel",
        fixture
            .ok("projectClone.cancel", json!({"projectId": "clone-sample"}))
            .await,
    );
    put(
        "projectClone.retry",
        fixture
            .ok("projectClone.retry", json!({"projectId": "clone-sample"}))
            .await,
    );
    let (setup, _) = fixture
        .stream(
            "subscribeWorktreeSetup",
            json!({"threadId": "sample-thread"}),
        )
        .await;
    put(
        "subscribeWorktreeSetup.initial",
        setup.first().cloned().expect("one initial event"),
    );
    put(
        "worktreeSetup.cancel",
        fixture
            .ok("worktreeSetup.cancel", json!({"threadId": "sample-thread"}))
            .await,
    );
    put(
        "error.WorkspaceFoldersError",
        fixture
            .fail("workspace.listFolders", json!({"projectId": "ghost"}))
            .await,
    );
    put(
        "error.TaskFolderError",
        fixture
            .fail(
                "workspace.addTaskFolderRepository",
                json!({"threadId": "t1", "repositoryPath": "/tmp/repo"}),
            )
            .await,
    );
    put(
        "error.OrchestrationDispatchCommandError",
        fixture
            .fail("projects.createFromThread", json!({"threadId": "t1"}))
            .await,
    );
    put(
        "error.ProjectMutationError",
        fixture
            .fail(
                "projects.mutate",
                json!({"type": "project.delete", "commandId": "sample-missing", "projectId": "ghost"}),
            )
            .await,
    );
    put(
        "error.SourceControlRepositoryError",
        fixture
            .fail(
                "projectClone.start",
                json!({
                    "projectId": "no-remote",
                    "title": "No remote",
                    "createdAt": "2026-01-01T00:00:00.000Z",
                    "destinationPath": text(&fixture.workspace("no-remote")),
                }),
            )
            .await,
    );
    put(
        "error.EnvironmentAuthorizationError",
        Fixture::with_scopes(&[])
            .fail("workspace.listFolders", json!({"projectId": "sample"}))
            .await,
    );
    Value::Object(samples)
}

#[tokio::test]
async fn responses_match_the_pinned_wire_samples() {
    let fixture = Fixture::with_scopes(
        &ALL_SCOPES
            .iter()
            .copied()
            .chain(["terminal:operate"])
            .collect::<Vec<_>>(),
    );
    let live = live_samples(&fixture).await;
    if let Some(out) = std::env::var_os("WORKSPACE_WIRE_SAMPLES_OUT") {
        let text = serde_json::to_string_pretty(&live).expect("json");
        std::fs::write(out, text + "\n").expect("write samples");
    }
    let pinned: Value = serde_json::from_str(include_str!("fixtures/workspace_wire_samples.json"))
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
