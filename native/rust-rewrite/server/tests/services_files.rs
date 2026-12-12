//! Behavior of the files family over temp folders only: listings, searches,
//! reads and writes, metadata, browsing and the editor launcher (driven by a
//! fake host, so no editor ever starts).

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::Duration,
};

use serde_json::{Value, json};
use t3_native_server::services::{
    Dispatch, ServiceContext,
    files::{EditorHost, dispatch, open_in_editor},
};
use tempfile::TempDir;

const ALL_SCOPES: [&str; 3] = [
    "filesystem:read",
    "filesystem:write",
    "orchestration:operate",
];

struct Fixture {
    _dirs: (TempDir, TempDir),
    root: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let workspace = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let root = fs::canonicalize(workspace.path()).unwrap();
        let state_path = fs::canonicalize(state.path()).unwrap();
        Self {
            _dirs: (workspace, state),
            root,
            state: state_path,
        }
    }

    fn ctx(&self, scopes: &[&str]) -> ServiceContext {
        ServiceContext {
            state_dir: self.state.clone(),
            workspace_root: self.root.clone(),
            granted_scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        }
    }

    fn write(&self, relative: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    fn path(&self, relative: &str) -> String {
        self.root.join(relative).to_string_lossy().into_owned()
    }

    fn cwd(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }

    async fn call(&self, tag: &str, payload: Value) -> Result<Value, Value> {
        outcome(
            dispatch(&self.ctx(&ALL_SCOPES), tag, &payload)
                .await
                .expect("owned tag"),
        )
    }
}

fn outcome(reply: Dispatch) -> Result<Value, Value> {
    match reply {
        Dispatch::Success(value) => Ok(value),
        Dispatch::Failure(error) => Err(error),
        Dispatch::Stream { .. } => panic!("the files family has no streams"),
    }
}

fn git(cwd: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CEILING_DIRECTORIES", cwd.parent().unwrap())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn paths(result: &Value, key: &str) -> Vec<String> {
    result[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn unowned_tags_pass_and_owned_tags_check_payload_then_scope() {
    let fixture = Fixture::new();
    assert!(
        dispatch(&fixture.ctx(&ALL_SCOPES), "git.status", &json!({}))
            .await
            .is_none()
    );

    let methods = [
        ("projects.listEntries", "ProjectListEntriesError"),
        ("projects.readFile", "ProjectReadFileError"),
        ("projects.writeFile", "ProjectWriteFileError"),
        ("projects.searchEntries", "ProjectSearchEntriesError"),
        ("projects.searchContents", "ProjectSearchContentsError"),
        ("projects.listIgnoredFiles", "ProjectListEntriesError"),
        ("filesystem.browse", "FilesystemBrowseError"),
        (
            "filesystem.getMetadata",
            "FilesystemGetMetadataInvalidPayload",
        ),
        ("shell.openInEditor", "ExternalLauncherUnknownEditorError"),
    ];
    for (tag, error_tag) in methods {
        let error = fixture.call(tag, json!({ "cwd": 7 })).await.unwrap_err();
        assert_eq!(error["_tag"], error_tag, "{tag}");
        // The launcher error declares only `editor`, so the reason rides there.
        let reason = if tag == "shell.openInEditor" {
            assert!(error.get("message").is_none());
            &error["editor"]
        } else {
            &error["message"]
        };
        assert!(
            reason.as_str().unwrap().starts_with("Invalid payload"),
            "{tag}"
        );
    }
    let blank = fixture
        .call("projects.listEntries", json!({ "cwd": "   " }))
        .await
        .unwrap_err();
    assert_eq!(blank["_tag"], "ProjectListEntriesError");
    let over = fixture
        .call(
            "projects.searchEntries",
            json!({ "cwd": fixture.cwd(), "query": "a", "limit": 201 }),
        )
        .await
        .unwrap_err();
    assert_eq!(over["_tag"], "ProjectSearchEntriesError");

    let cases = [
        (
            "projects.listEntries",
            json!({ "cwd": fixture.cwd() }),
            "filesystem:read",
        ),
        (
            "projects.writeFile",
            json!({ "cwd": fixture.cwd(), "relativePath": "a.txt", "contents": "x" }),
            "filesystem:write",
        ),
        ("projects.ensureScratch", json!({}), "orchestration:operate"),
        (
            "filesystem.getMetadata",
            json!({ "paths": [fixture.cwd()] }),
            "filesystem:read",
        ),
    ];
    for (tag, payload, scope) in cases {
        let reply = dispatch(&fixture.ctx(&[]), tag, &payload).await.unwrap();
        let error = outcome(reply).unwrap_err();
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{tag}");
        assert_eq!(error["requiredPermission"], scope, "{tag}");
    }
    assert!(
        !fixture.root.join("a.txt").exists(),
        "a refused write leaves nothing"
    );
}

#[tokio::test]
async fn read_file_follows_the_original_limits_and_shapes() {
    let fixture = Fixture::new();
    fixture.write("src/main.rs", "\u{feff}fn main() {}\n");
    fixture.write("bin.dat", b"ab\0cd");
    fixture.write("big.txt", "é".repeat(600 * 1024));
    let cwd = fixture.cwd();

    let read = |relative: &str, allow_missing: bool| {
        fixture.call(
            "projects.readFile",
            json!({ "cwd": cwd, "relativePath": relative, "allowMissing": allow_missing }),
        )
    };
    assert_eq!(
        read("src/main.rs", false).await.unwrap(),
        json!({ "relativePath": "src/main.rs", "contents": "fn main() {}\n", "byteLength": 16, "truncated": false })
    );
    assert_eq!(
        read("src/missing.rs", true).await.unwrap(),
        json!({ "relativePath": "src/missing.rs", "contents": "", "byteLength": 0, "truncated": false, "exists": false })
    );
    let big = read("big.txt", false).await.unwrap();
    assert_eq!(big["truncated"], true);
    assert_eq!(big["byteLength"], 600 * 1024 * 2);
    // The read stops at 1 MiB and drops the character the limit split.
    assert_eq!(big["contents"].as_str().unwrap().len(), 1024 * 1024);

    let binary = read("bin.dat", false).await.unwrap_err();
    assert_eq!(binary["failure"], "binary_file");
    assert_eq!(
        binary["message"],
        format!("Failed to read workspace file 'bin.dat' in '{cwd}'.")
    );
    assert_eq!(
        read("src", false).await.unwrap_err()["failure"],
        "path_not_file"
    );
    let missing = read("src/missing.rs", false).await.unwrap_err();
    assert_eq!(missing["failure"], "operation_failed");
    assert_eq!(missing["operation"], "realpath-target");
    let escape = read("../outside.txt", false).await.unwrap_err();
    assert_eq!(escape["failure"], "workspace_path_outside_root");
    assert_eq!(escape["cause"]["name"], "WorkspacePathOutsideRootError");
}

#[cfg(unix)]
#[tokio::test]
async fn reads_and_writes_respect_links_git_folders_and_the_state_folder() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    fixture.write("proj/a.txt", "a");
    fixture.write("shared/notes.txt", "shared");
    symlink(
        fixture.root.join("shared/notes.txt"),
        fixture.root.join("proj/notes.txt"),
    )
    .unwrap();
    symlink(
        outside.path().join("secret.txt"),
        fixture.root.join("proj/secret.txt"),
    )
    .unwrap();
    fs::create_dir_all(fixture.root.join("proj/.git")).unwrap();
    let project = fixture.path("proj");

    let read = |relative: &str| {
        fixture.call(
            "projects.readFile",
            json!({ "cwd": project, "relativePath": relative }),
        )
    };
    let shared = read("notes.txt").await.unwrap();
    assert_eq!(shared["contents"], "shared");
    assert_eq!(shared["readOnly"], true);
    let secret = read("secret.txt").await.unwrap_err();
    assert_eq!(secret["failure"], "resolved_path_outside_root");
    // Absolute paths inside the served root read as written; others do not.
    let absolute = read(&fixture.path("shared/notes.txt")).await.unwrap();
    assert!(absolute.get("readOnly").is_none());
    let foreign = read(&outside.path().join("secret.txt").to_string_lossy())
        .await
        .unwrap_err();
    assert_eq!(foreign["failure"], "workspace_path_outside_root");

    let write = |relative: &str, contents: &str| {
        fixture.call(
            "projects.writeFile",
            json!({ "cwd": project, "relativePath": relative, "contents": contents }),
        )
    };
    assert_eq!(
        write("deep/new/file.txt", "hi").await.unwrap(),
        json!({ "relativePath": "deep/new/file.txt" })
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("proj/deep/new/file.txt")).unwrap(),
        "hi"
    );
    let git = write(".git/config", "x").await.unwrap_err();
    assert_eq!(git["failure"], "resolved_path_outside_root");
    assert!(!fixture.root.join("proj/.git/config").exists());
    let escaped = write("secret.txt", "overwrite").await.unwrap_err();
    assert_eq!(escaped["failure"], "resolved_path_outside_root");
    assert_eq!(
        fs::read_to_string(outside.path().join("secret.txt")).unwrap(),
        "secret"
    );

    fixture.write("proj/bom.txt", "\u{feff}old");
    write("bom.txt", "new").await.unwrap();
    assert_eq!(
        fs::read(fixture.root.join("proj/bom.txt")).unwrap(),
        b"\xef\xbb\xbfnew"
    );

    // The server's own state folder is never served, even inside the workspace.
    let nested_state = fixture.root.join("proj/.state");
    fs::create_dir_all(&nested_state).unwrap();
    fs::write(nested_state.join("token"), "t").unwrap();
    let ctx = ServiceContext {
        state_dir: nested_state.clone(),
        ..fixture.ctx(&ALL_SCOPES)
    };
    let payload = json!({ "cwd": project, "relativePath": ".state/token" });
    let refused =
        outcome(dispatch(&ctx, "projects.readFile", &payload).await.unwrap()).unwrap_err();
    assert_eq!(refused["failure"], "workspace_path_outside_root");
    let listed = outcome(
        dispatch(&ctx, "projects.listEntries", &json!({ "cwd": project }))
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        !paths(&listed, "entries")
            .iter()
            .any(|path| path.starts_with(".state"))
    );

    let outside_cwd = fixture
        .call(
            "projects.writeFile",
            json!({ "cwd": outside.path(), "relativePath": "x.txt", "contents": "x" }),
        )
        .await
        .unwrap_err();
    assert_eq!(outside_cwd["failure"], "workspace_path_outside_root");
    assert_eq!(outside_cwd["cause"]["name"], "UnknownWorkspaceError");
    assert!(!outside.path().join("x.txt").exists());
}

#[tokio::test]
async fn lists_and_searches_the_index_with_ignore_rules() {
    let fixture = Fixture::new();
    git(&fixture.root, &["init", "-q"]);
    fixture.write(".gitignore", "dist/\n*.log\n");
    fixture.write("src/components/Button.tsx", "");
    fixture.write("src/components/ButtonGroup.tsx", "");
    fixture.write("src/index.ts", "");
    fixture.write("src/utils.ts", "");
    fixture.write("docs/README.md", "");
    fixture.write("assets/logo.png", "");
    fixture.write("dist/bundle.js", "");
    fixture.write("debug.log", "");
    fixture.write(".env.example", "");
    let cwd = fixture.cwd();

    let listed = fixture
        .call("projects.listEntries", json!({ "cwd": cwd }))
        .await
        .unwrap();
    assert_eq!(listed["truncated"], false);
    assert_eq!(
        paths(&listed, "entries"),
        [
            ".env.example",
            ".gitignore",
            "assets",
            "assets/logo.png",
            "docs",
            "docs/README.md",
            "src",
            "src/components",
            "src/components/Button.tsx",
            "src/components/ButtonGroup.tsx",
            "src/index.ts",
            "src/utils.ts",
        ]
    );

    let search = |query: &str, limit: u64, extra: Value| {
        let mut payload = json!({ "cwd": cwd, "query": query, "limit": limit });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        fixture.call("projects.searchEntries", payload)
    };
    let found = search("button.tsx", 1, json!({})).await.unwrap();
    assert_eq!(paths(&found, "entries"), ["src/components/Button.tsx"]);
    assert_eq!(found["truncated"], true);
    let folders = search("comp", 5, json!({ "kind": "directory" }))
        .await
        .unwrap();
    assert_eq!(paths(&folders, "entries"), ["src/components"]);
    assert_eq!(folders["entries"][0]["kind"], "directory");
    let images = search("", 5, json!({ "imageOnly": true })).await.unwrap();
    assert_eq!(paths(&images, "entries"), ["assets/logo.png"]);
    let none = search("dist/bundle", 5, json!({})).await.unwrap();
    assert!(!paths(&none, "entries").contains(&"dist/bundle.js".to_owned()));

    let directory = fixture
        .call(
            "projects.listEntries",
            json!({ "cwd": cwd, "directoryPath": "" }),
        )
        .await
        .unwrap();
    let mut entries = directory["entries"].as_array().unwrap().clone();
    entries.sort_by_key(|entry| entry["path"].as_str().unwrap().to_owned());
    let dist = entries
        .iter()
        .find(|entry| entry["path"] == "dist")
        .unwrap();
    assert_eq!(
        dist,
        &json!({ "path": "dist", "kind": "directory", "ignored": true })
    );
    let src = entries.iter().find(|entry| entry["path"] == "src").unwrap();
    assert_eq!(src, &json!({ "path": "src", "kind": "directory" }));
    assert!(!entries.iter().any(|entry| entry["path"] == ".git"));

    let escape = fixture
        .call(
            "projects.listEntries",
            json!({ "cwd": cwd, "directoryPath": "../" }),
        )
        .await
        .unwrap_err();
    assert_eq!(escape["failure"], "directory_list_failed");
    assert_eq!(
        escape["cause"]["name"],
        "WorkspaceEntriesReadDirectoryError"
    );

    let ignored = fixture
        .call("projects.listIgnoredFiles", json!({ "cwd": cwd }))
        .await
        .unwrap();
    assert_eq!(
        ignored,
        json!({ "files": [{ "path": "debug.log", "byteLength": 0 }], "truncated": false })
    );

    let missing = fixture
        .call(
            "projects.listEntries",
            json!({ "cwd": fixture.path("nope") }),
        )
        .await
        .unwrap_err();
    assert_eq!(missing["failure"], "workspace_root_not_found");
    let outside = fixture
        .call("projects.listEntries", json!({ "cwd": "/" }))
        .await
        .unwrap_err();
    assert_eq!(outside["failure"], "workspace_root_not_found");
}

#[tokio::test]
async fn searches_contents_with_the_original_match_shape() {
    let fixture = Fixture::new();
    fixture.write("a.ts", "const foo = 1;\nconst food = foo + 2;\r\n");
    fixture.write("b.ts", "😀 foo\n");
    fixture.write("c.bin", b"foo\0");
    let cwd = fixture.cwd();
    let search = |query: &str, limit: u64, whole_word: bool, use_regex: bool| {
        fixture.call(
            "projects.searchContents",
            json!({
                "cwd": cwd, "query": query, "limit": limit,
                "caseSensitive": false, "wholeWord": whole_word, "useRegex": use_regex,
            }),
        )
    };
    let words = search("FOO", 10, true, false).await.unwrap();
    assert_eq!(
        words,
        json!({
            "matches": [
                { "path": "a.ts", "lineNumber": 1, "lineContent": "const foo = 1;", "matchRanges": [{ "start": 6, "end": 9 }] },
                { "path": "a.ts", "lineNumber": 2, "lineContent": "const food = foo + 2;", "matchRanges": [{ "start": 13, "end": 16 }] },
                { "path": "b.ts", "lineNumber": 1, "lineContent": "😀 foo", "matchRanges": [{ "start": 3, "end": 6 }] },
            ],
            "truncated": false,
        })
    );
    let limited = search("foo", 1, false, false).await.unwrap();
    assert_eq!(limited["matches"].as_array().unwrap().len(), 1);
    assert_eq!(limited["truncated"], true);
    let fallback = search("foo(", 10, false, true).await.unwrap();
    assert!(
        fallback["regexFallbackError"]
            .as_str()
            .unwrap()
            .contains("unclosed group")
    );
    assert_eq!(fallback["matches"], json!([]));
    let regex = search("fo+d", 10, false, true).await.unwrap();
    assert_eq!(
        regex["matches"][0]["matchRanges"],
        json!([{ "start": 6, "end": 10 }])
    );
}

#[tokio::test]
async fn metadata_and_browse_stay_inside_the_served_root() {
    let fixture = Fixture::new();
    fixture.write("Makefile", "all:\n");
    fixture.write("tool", "#!/usr/bin/env python3\nprint()\n");
    fixture.write("pic", b"\x89PNG\r\n\x1a\nxxxx");
    fs::create_dir_all(fixture.root.join("apps/web")).unwrap();
    fs::create_dir_all(fixture.root.join("apps/Api")).unwrap();
    fs::create_dir_all(fixture.root.join("apps/.hidden")).unwrap();
    fs::create_dir_all(fixture.root.join("apps/app10")).unwrap();
    fs::create_dir_all(fixture.root.join("apps/app2")).unwrap();

    let metadata = fixture
        .call(
            "filesystem.getMetadata",
            json!({ "paths": [
                fixture.path("Makefile"), fixture.path("tool"), fixture.path("pic"),
                fixture.path("apps"), fixture.path("missing"), "relative/path", "/etc/hostname",
                fixture.path("tool"),
            ] }),
        )
        .await
        .unwrap();
    assert_eq!(
        metadata,
        json!({ "entries": [
            { "kind": "file", "byteLength": 5 },
            { "kind": "file", "byteLength": 31, "mimeType": "text/x-python" },
            { "kind": "file", "byteLength": 12, "mimeType": "image/png" },
            { "kind": "directory" },
            null, null, null,
            { "kind": "file", "byteLength": 31, "mimeType": "text/x-python" },
        ] })
    );

    let browse = |partial: String, cwd: Option<String>| {
        let mut payload = json!({ "partialPath": partial });
        if let Some(cwd) = cwd {
            payload["cwd"] = cwd.into();
        }
        fixture.call("filesystem.browse", payload)
    };
    let all = browse(format!("{}/", fixture.path("apps")), None)
        .await
        .unwrap();
    let names: Vec<_> = all["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, [".hidden", "Api", "app2", "app10", "web"]);
    assert_eq!(all["parentPath"], fixture.path("apps"));
    let prefixed = browse(fixture.path("apps/ap"), None).await.unwrap();
    let names: Vec<_> = prefixed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Api", "app2", "app10"]);
    assert_eq!(prefixed["entries"][0]["fullPath"], fixture.path("apps/Api"));
    let relative = browse("./apps/w".into(), Some(fixture.cwd()))
        .await
        .unwrap();
    assert_eq!(relative["entries"][0]["name"], "web");

    let needs_project = browse("./apps".into(), None).await.unwrap_err();
    assert_eq!(needs_project["failure"], "current_project_required");
    let windows = browse("C:\\Users".into(), None).await.unwrap_err();
    assert_eq!(windows["failure"], "windows_path_unsupported");
    let missing = browse(format!("{}/", fixture.path("gone")), None)
        .await
        .unwrap_err();
    assert_eq!(missing["failure"], "read_directory_failed");
    assert_eq!(missing["pathMissing"], true);
    let elsewhere = browse("/".into(), None).await.unwrap();
    assert_eq!(elsewhere, json!({ "parentPath": "/", "entries": [] }));
}

#[tokio::test]
async fn ensure_scratch_reports_the_missing_project_store() {
    let fixture = Fixture::new();
    let error = fixture
        .call("projects.ensureScratch", json!({}))
        .await
        .unwrap_err();
    assert_eq!(error["_tag"], "OrchestrationDispatchCommandError");
}

#[derive(Default)]
struct FakeHost {
    commands: Vec<&'static str>,
    display: bool,
    spawned: Mutex<Vec<(String, Vec<String>)>>,
}

impl EditorHost for FakeHost {
    fn platform(&self) -> &'static str {
        "linux"
    }
    fn env_var(&self, key: &str) -> Option<String> {
        (self.display && key == "DISPLAY").then(|| ":0".to_owned())
    }
    fn has_command(&self, command: &str) -> bool {
        self.commands.contains(&command)
    }
    fn spawn_detached(&self, command: &str, args: &[String]) -> Result<(), String> {
        self.spawned
            .lock()
            .unwrap()
            .push((command.to_owned(), args.to_vec()));
        Ok(())
    }
    fn run(&self, command: &str, _args: &[String], _timeout: Duration) -> Option<(i32, String)> {
        match command {
            "xdg-mime" => Some((0, "org.gnome.Nautilus.desktop\n".into())),
            _ => Some((1, String::new())),
        }
    }
}

#[tokio::test]
async fn open_in_editor_resolves_like_the_original_without_launching() {
    let fixture = Fixture::new();
    let file = fixture.write("src/main.rs", "fn main() {}\n");
    let file = file.to_string_lossy().into_owned();
    let ctx = fixture.ctx(&ALL_SCOPES);
    let host = FakeHost {
        commands: vec!["code", "idea", "xdg-open", "xdg-mime"],
        display: true,
        ..FakeHost::default()
    };
    let open = |payload: Value| {
        let (ctx, host) = (&ctx, &host);
        async move { outcome(open_in_editor(ctx, &payload, host).await) }
    };

    let opened =
        open(json!({ "cwd": file, "editor": "vscode", "position": { "line": 3, "column": 2 } }))
            .await;
    assert_eq!(opened, Ok(Value::Null));
    open(json!({ "cwd": fixture.cwd(), "editor": "vscode" }))
        .await
        .unwrap();
    open(json!({ "cwd": file, "editor": "idea", "projectRoot": fixture.cwd(), "position": { "line": 3 } }))
        .await
        .unwrap();
    open(json!({ "cwd": fixture.path("src"), "editor": "file-manager" }))
        .await
        .unwrap();
    assert_eq!(
        *host.spawned.lock().unwrap(),
        [
            (
                "code".to_owned(),
                vec!["--goto".to_owned(), format!("{file}:3:2")]
            ),
            (
                "code".to_owned(),
                vec!["--new-window".to_owned(), fixture.cwd()]
            ),
            (
                "idea".to_owned(),
                vec![fixture.cwd(), "--line".into(), "3".into(), file.clone()],
            ),
            ("xdg-open".to_owned(), vec![fixture.path("src")]),
        ]
    );

    let missing = open(json!({ "cwd": file, "editor": "zed" }))
        .await
        .unwrap_err();
    assert_eq!(
        missing,
        json!({ "_tag": "ExternalLauncherCommandNotFoundError", "editor": "zed", "command": "zed" })
    );
    let unknown = open(json!({ "cwd": file, "editor": "notepad" }))
        .await
        .unwrap_err();
    assert_eq!(
        unknown,
        json!({ "_tag": "ExternalLauncherUnknownEditorError", "editor": "notepad" })
    );
    let reveal =
        open(json!({ "cwd": fixture.path("gone.txt"), "editor": "file-manager", "reveal": true }))
            .await
            .unwrap_err();
    assert_eq!(reveal["_tag"], "ExternalLauncherRevealTargetMissingError");
    let elsewhere = open(json!({ "cwd": "/etc", "editor": "vscode" }))
        .await
        .unwrap_err();
    assert_eq!(
        elsewhere["_tag"],
        "ExternalLauncherRevealTargetMissingError"
    );
    let headless = FakeHost {
        commands: vec!["xdg-open"],
        ..FakeHost::default()
    };
    let unsupported = outcome(
        open_in_editor(
            &ctx,
            &json!({ "cwd": file, "editor": "file-manager" }),
            &headless,
        )
        .await,
    )
    .unwrap_err();
    assert_eq!(
        unsupported,
        json!({ "_tag": "ExternalLauncherUnsupportedEditorError", "editor": "file-manager" })
    );
    let denied = outcome(
        open_in_editor(
            &fixture.ctx(&["filesystem:read"]),
            &json!({ "cwd": file, "editor": "vscode" }),
            &host,
        )
        .await,
    )
    .unwrap_err();
    assert_eq!(denied["requiredPermission"], "orchestration:operate");
    assert_eq!(
        host.spawned.lock().unwrap().len(),
        4,
        "refused launches start nothing"
    );
}

/// Responses whose shape the original contracts decoded (see the task log);
/// the Rust output must stay byte-for-byte the same JSON.
#[tokio::test]
async fn pinned_fixture_matches_the_decoded_shapes() {
    let fixture = Fixture::new();
    fixture.write("notes.txt", "hello\n");
    let cwd = fixture.cwd();
    let read = fixture
        .call(
            "projects.readFile",
            json!({ "cwd": cwd, "relativePath": "notes.txt" }),
        )
        .await
        .unwrap();
    assert_eq!(
        read,
        json!({ "relativePath": "notes.txt", "contents": "hello\n", "byteLength": 6, "truncated": false })
    );
    let not_file = fixture
        .call(
            "projects.readFile",
            json!({ "cwd": cwd, "relativePath": "nested/../notes.txt/x" }),
        )
        .await
        .unwrap_err();
    assert_eq!(not_file["_tag"], "ProjectReadFileError");
    let error = fixture
        .call(
            "projects.listEntries",
            json!({ "cwd": fixture.path("missing") }),
        )
        .await
        .unwrap_err();
    let normalized = fixture.path("missing");
    assert_eq!(
        error,
        json!({
            "_tag": "ProjectListEntriesError",
            "cwd": normalized,
            "failure": "workspace_root_not_found",
            "normalizedCwd": normalized,
            "message": format!("Failed to list workspace entries in '{normalized}'."),
            "cause": {
                "name": "WorkspaceRootNotExistsError",
                "message": format!("Workspace root does not exist: {normalized}"),
            },
        })
    );
}

#[tokio::test]
async fn raster_previews_are_opt_in_bounded_and_header_checked() {
    let fixture = Fixture::new();
    fixture.write("picture.png", b"\x89PNG\r\n\x1a\n");
    fixture.write("fake.png", b"\x00unknown");
    fixture.write("large.gif", [b"GIF89a".to_vec(), vec![0; 1024 * 1024]].concat());
    let read = |path: &str, preview: bool| fixture.call("projects.readFile", json!({
        "cwd":fixture.cwd(), "relativePath": path, "imagePreview": preview
    }));
    assert_eq!(read("picture.png", false).await.unwrap_err()["failure"], "binary_file");
    assert_eq!(read("fake.png", true).await.unwrap_err()["failure"], "binary_file");
    let png = read("picture.png", true).await.unwrap();
    assert_eq!(png["imageBase64"], "iVBORw0KGgo=");
    assert_eq!(png["mimeType"], "image/png");
    assert_eq!(png["readOnly"], true);
    let large = read("large.gif", true).await.unwrap();
    assert_eq!(large["truncated"], true);
    assert!(large["imageBase64"].is_null());
}
