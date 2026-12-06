//! The preview family through its own dispatch: the session registry and its
//! event stream, the browser-profile catalog, the HTML preview palettes, and
//! local dev-server discovery against a real loopback listener.
//!
//! No test reaches the network: every HTTP request a scan makes goes to a
//! listener this test opened on 127.0.0.1.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use t3_native_server::services::preview::{self, DiscoveryOptions, PreviewServices};
use t3_native_server::services::{Dispatch, ServiceContext};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

const OPERATE: &str = "preview:operate";
const READ: &str = "orchestration:read";
const TERMINAL_OPERATE: &str = "terminal:operate";
const ALL: &[&str] = &[OPERATE, READ, TERMINAL_OPERATE];

fn context(state_dir: &Path, scopes: &[&str]) -> ServiceContext {
    ServiceContext {
        state_dir: state_dir.to_path_buf(),
        workspace_root: state_dir.parent().unwrap().to_path_buf(),
        granted_scopes: scopes.iter().map(|scope| scope.to_string()).collect(),
    }
}

fn state_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::tempdir().expect("a temp dir");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state dir");
    (root, state)
}

/// Drives the family through the free `dispatch`, which is what the RPC lane
/// calls, so the shared per-state-directory registry is exercised too.
struct Fixture {
    _root: tempfile::TempDir,
    ctx: ServiceContext,
}

impl Fixture {
    fn new() -> Self {
        Self::with_scopes(ALL)
    }

    fn with_scopes(scopes: &[&str]) -> Self {
        let (root, state) = state_dir();
        Self {
            ctx: context(&state, scopes),
            _root: root,
        }
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        preview::dispatch(&self.ctx, tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is not owned by the preview family"))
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

    async fn stream(&self, tag: &str, payload: Value) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
        match self.call(tag, payload).await {
            Dispatch::Stream { initial, updates } => (initial, updates),
            Dispatch::Success(value) => panic!("{tag} answered {value}"),
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
        }
    }

    /// Opens a tab and returns its id.
    async fn open(&self, thread_id: &str, payload: Value) -> String {
        let mut input = payload;
        input["threadId"] = json!(thread_id);
        self.ok("preview.open", input).await["tabId"]
            .as_str()
            .expect("a tab id")
            .to_owned()
    }
}

async fn next(updates: &mut mpsc::Receiver<Vec<Value>>, what: &str) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(20), updates.recv())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .unwrap_or_else(|| panic!("the stream of {what} ended"))
}

#[tokio::test]
async fn opening_a_tab_answers_a_snapshot_and_publishes_it() {
    let fixture = Fixture::new();
    let (initial, mut events) = fixture.stream("subscribePreviewEvents", json!({})).await;
    assert!(initial.is_empty(), "events start with no chunk");

    let snapshot = fixture
        .ok(
            "preview.open",
            json!({"threadId": "thread-a", "url": "localhost:5173"}),
        )
        .await;
    assert_eq!(snapshot["threadId"], "thread-a");
    assert_eq!(
        snapshot["navStatus"],
        json!({"_tag": "Loading", "url": "http://localhost:5173/", "title": ""})
    );
    assert_eq!(snapshot["canGoBack"], json!(false));
    assert_eq!(snapshot["viewport"], json!({"_tag": "fill"}));
    // Optional fields the client did not send are left out, not set to null.
    for absent in [
        "profileId",
        "runtime",
        "colorScheme",
        "zoomFactor",
        "reveal",
    ] {
        assert!(snapshot.get(absent).is_none(), "{absent} should be absent");
    }
    assert!(
        snapshot["tabId"].as_str().unwrap().starts_with("tab_"),
        "{snapshot}"
    );

    let batch = next(&mut events, "the opened event").await;
    assert_eq!(batch.len(), 1);
    let event = &batch[0];
    assert_eq!(event["type"], "opened");
    assert_eq!(event["tabId"], snapshot["tabId"]);
    assert_eq!(event["createdAt"], snapshot["updatedAt"]);
    assert_eq!(event["revision"], json!(1));
    assert_eq!(event["snapshot"], snapshot);
    assert!(event["serverEpoch"].as_str().unwrap().len() >= 36);
}

#[tokio::test]
async fn a_tab_opened_without_a_url_is_idle() {
    let fixture = Fixture::new();
    let snapshot = fixture
        .ok("preview.open", json!({"threadId": "thread-a"}))
        .await;
    assert_eq!(snapshot["navStatus"], json!({"_tag": "Idle"}));
}

#[tokio::test]
async fn a_server_runtime_tab_carries_the_epoch_in_its_tab_id() {
    let fixture = Fixture::new();
    let snapshot = fixture
        .ok(
            "preview.open",
            json!({
                "threadId": "thread-a",
                "runtime": "server",
                "profileId": "work",
                "colorScheme": "dark",
                "zoomFactor": 1.25,
                "reveal": true,
                "viewport": {"_tag": "preset", "width": 390, "height": 844, "presetId": "iphone-12-pro"},
            }),
        )
        .await;
    let epoch = fixture
        .ok("preview.list", json!({"threadId": "thread-a"}))
        .await["serverEpoch"]
        .as_str()
        .unwrap()
        .to_owned();
    // A persisted client surface must not bind to a different tab after a
    // restart, so a server tab's id names the epoch that created it.
    let tab = snapshot["tabId"].as_str().unwrap();
    assert!(tab.starts_with("tab_"), "{tab}");
    assert_eq!(
        tab,
        format!(
            "{}_{epoch}",
            tab.split('_').take(2).collect::<Vec<_>>().join("_")
        )
    );
    assert_eq!(snapshot["runtime"], "server");
    assert_eq!(snapshot["profileId"], "work");
    assert_eq!(snapshot["zoomFactor"], json!(1.25));
    assert_eq!(snapshot["reveal"], json!(true));
    assert_eq!(snapshot["viewport"]["presetId"], "iphone-12-pro");
}

#[tokio::test]
async fn an_unopenable_url_fails_with_the_contract_error() {
    let fixture = Fixture::new();
    let error = fixture
        .fail(
            "preview.open",
            json!({"threadId": "thread-a", "url": "mailto:someone@example.com"}),
        )
        .await;
    assert_eq!(error["_tag"], "PreviewInvalidUrlError");
    assert_eq!(error["reason"], "unsupported-protocol");
    assert_eq!(error["protocol"], "mailto:");
    assert_eq!(error["inputLength"], json!(26));
    assert!(
        error["cause"]
            .as_str()
            .unwrap()
            .contains("Invalid preview URL")
    );
    // The refused open changed nothing.
    let list = fixture
        .ok("preview.list", json!({"threadId": "thread-a"}))
        .await;
    assert_eq!(list["sessions"], json!([]));
    assert_eq!(list["revision"], json!(0));
}

#[tokio::test]
async fn resizing_and_adjusting_a_tab_publish_the_new_snapshot() {
    let fixture = Fixture::new();
    let (_, mut events) = fixture.stream("subscribePreviewEvents", json!({})).await;
    let tab = fixture.open("thread-a", json!({})).await;
    next(&mut events, "the opened event").await;

    let resized = fixture
        .ok(
            "preview.resize",
            json!({
                "threadId": "thread-a",
                "tabId": tab,
                "viewport": {"_tag": "freeform", "width": 800, "height": 600},
            }),
        )
        .await;
    assert_eq!(
        resized["viewport"],
        json!({"_tag": "freeform", "width": 800, "height": 600})
    );
    let event = next(&mut events, "the resized event").await.remove(0);
    assert_eq!(event["type"], "resized");
    assert_eq!(event["revision"], json!(2));
    assert_eq!(event["snapshot"], resized);
    assert!(event.get("request").is_none());

    let adjusted = fixture
        .ok(
            "preview.adjust",
            json!({
                "threadId": "thread-a",
                "tabId": tab,
                "colorScheme": "light",
                "zoomFactor": 1.5,
                "hardReload": true,
                "clear": "cookies",
            }),
        )
        .await;
    assert_eq!(adjusted["colorScheme"], "light");
    assert_eq!(adjusted["zoomFactor"], json!(1.5));
    // The viewport the resize set is untouched.
    assert_eq!(adjusted["viewport"], resized["viewport"]);
    let event = next(&mut events, "the adjusted event").await.remove(0);
    assert_eq!(event["type"], "resized");
    assert_eq!(event["revision"], json!(3));
    assert_eq!(
        event["request"],
        json!({"hardReload": true, "clear": "cookies"})
    );
}

#[tokio::test]
async fn an_adjust_that_asks_for_nothing_sends_no_request() {
    let fixture = Fixture::new();
    let (_, mut events) = fixture.stream("subscribePreviewEvents", json!({})).await;
    let tab = fixture.open("thread-a", json!({})).await;
    next(&mut events, "the opened event").await;
    fixture
        .ok(
            "preview.adjust",
            json!({"threadId": "thread-a", "tabId": tab, "colorScheme": "dark"}),
        )
        .await;
    let event = next(&mut events, "the adjusted event").await.remove(0);
    assert!(event.get("request").is_none(), "{event}");
}

#[tokio::test]
async fn a_reported_load_failure_publishes_a_failed_event() {
    let fixture = Fixture::new();
    let (_, mut events) = fixture.stream("subscribePreviewEvents", json!({})).await;
    let tab = fixture
        .open("thread-a", json!({"url": "localhost:5173"}))
        .await;
    next(&mut events, "the opened event").await;

    fixture
        .ok(
            "preview.reportStatus",
            json!({
                "threadId": "thread-a",
                "tabId": tab,
                "canGoBack": true,
                "canGoForward": false,
                "navStatus": {
                    "_tag": "LoadFailed",
                    "url": "http://localhost:5173/",
                    "title": "Vite",
                    "code": -102,
                    "description": "ERR_CONNECTION_REFUSED",
                    "download": {"id": "d1", "fileName": "app.zip"},
                },
            }),
        )
        .await;
    let event = next(&mut events, "the failed event").await.remove(0);
    assert_eq!(event["type"], "failed");
    assert_eq!(event["code"], json!(-102));
    assert_eq!(event["description"], "ERR_CONNECTION_REFUSED");
    assert_eq!(event["url"], "http://localhost:5173/");
    assert_eq!(event["title"], "Vite");
    assert_eq!(
        event["download"],
        json!({"id": "d1", "fileName": "app.zip"})
    );
    // A failed event carries no snapshot, but the session still records it.
    assert!(event.get("snapshot").is_none());
    let list = fixture
        .ok("preview.list", json!({"threadId": "thread-a"}))
        .await;
    assert_eq!(list["sessions"][0]["navStatus"]["_tag"], "LoadFailed");
    assert_eq!(list["sessions"][0]["canGoBack"], json!(true));
}

#[tokio::test]
async fn a_successful_report_publishes_a_navigated_event() {
    let fixture = Fixture::new();
    let (_, mut events) = fixture.stream("subscribePreviewEvents", json!({})).await;
    let tab = fixture.open("thread-a", json!({})).await;
    next(&mut events, "the opened event").await;
    fixture
        .ok(
            "preview.reportStatus",
            json!({
                "threadId": "thread-a",
                "tabId": tab,
                "canGoBack": false,
                "canGoForward": false,
                "navStatus": {"_tag": "Success", "url": "http://localhost:5173/", "title": "App"},
            }),
        )
        .await;
    let event = next(&mut events, "the navigated event").await.remove(0);
    assert_eq!(event["type"], "navigated");
    assert_eq!(event["snapshot"]["navStatus"]["title"], "App");
}

#[tokio::test]
async fn a_client_cannot_report_for_a_server_driven_tab() {
    let fixture = Fixture::new();
    let tab = fixture.open("thread-a", json!({"runtime": "server"})).await;
    let error = fixture
        .fail(
            "preview.reportStatus",
            json!({
                "threadId": "thread-a",
                "tabId": tab,
                "canGoBack": false,
                "canGoForward": false,
                "navStatus": {"_tag": "Idle"},
            }),
        )
        .await;
    assert_eq!(
        error,
        json!({"_tag": "PreviewControlRequiredError", "tabId": tab})
    );
}

#[tokio::test]
async fn a_method_naming_an_unknown_tab_fails_with_a_lookup_error() {
    let fixture = Fixture::new();
    fixture.open("thread-a", json!({})).await;
    let error = fixture
        .fail(
            "preview.resize",
            json!({
                "threadId": "thread-a",
                "tabId": "tab_missing",
                "viewport": {"_tag": "fill"},
            }),
        )
        .await;
    assert_eq!(
        error,
        json!({
            "_tag": "PreviewSessionLookupError",
            "threadId": "thread-a",
            "tabId": "tab_missing",
        })
    );
}

#[tokio::test]
async fn a_thread_lists_only_its_own_tabs_oldest_first() {
    let fixture = Fixture::new();
    let first = fixture.open("thread-a", json!({})).await;
    let second = fixture.open("thread-a", json!({})).await;
    let other = fixture.open("thread-b", json!({})).await;

    let list = fixture
        .ok("preview.list", json!({"threadId": "thread-a"}))
        .await;
    let tabs: Vec<&str> = list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["tabId"].as_str().unwrap())
        .collect();
    assert_eq!(tabs, [first.as_str(), second.as_str()]);
    assert_eq!(list["revision"], json!(3));
    let other_list = fixture
        .ok("preview.list", json!({"threadId": "thread-b"}))
        .await;
    assert_eq!(other_list["sessions"][0]["tabId"], json!(other));
    // The revision is the whole registry's, shared with the event stream.
    assert_eq!(other_list["revision"], json!(3));
    assert_eq!(other_list["serverEpoch"], list["serverEpoch"]);
}

#[tokio::test]
async fn closing_one_tab_leaves_the_rest_and_closing_a_thread_takes_them_all() {
    let fixture = Fixture::new();
    let (_, mut events) = fixture.stream("subscribePreviewEvents", json!({})).await;
    let first = fixture.open("thread-a", json!({})).await;
    let second = fixture.open("thread-a", json!({})).await;
    for _ in 0..2 {
        next(&mut events, "an opened event").await;
    }

    fixture
        .ok(
            "preview.close",
            json!({"threadId": "thread-a", "tabId": first}),
        )
        .await;
    let event = next(&mut events, "the closed event").await.remove(0);
    assert_eq!(event["type"], "closed");
    assert_eq!(event["tabId"], json!(first));
    assert_eq!(event["revision"], json!(3));
    assert!(event.get("snapshot").is_none());
    let list = fixture
        .ok("preview.list", json!({"threadId": "thread-a"}))
        .await;
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1);

    fixture
        .ok("preview.close", json!({"threadId": "thread-a"}))
        .await;
    let event = next(&mut events, "the second closed event").await.remove(0);
    assert_eq!(event["tabId"], json!(second));
    assert_eq!(event["revision"], json!(4));
    let list = fixture
        .ok("preview.list", json!({"threadId": "thread-a"}))
        .await;
    assert_eq!(list["sessions"], json!([]));

    // Closing a thread with nothing open publishes nothing and keeps the revision.
    fixture
        .ok("preview.close", json!({"threadId": "thread-a"}))
        .await;
    assert_eq!(
        fixture
            .ok("preview.list", json!({"threadId": "thread-a"}))
            .await["revision"],
        json!(4)
    );
}

#[tokio::test]
async fn a_second_subscriber_sees_only_what_follows_its_subscription() {
    let fixture = Fixture::new();
    let (_, mut first) = fixture.stream("subscribePreviewEvents", json!({})).await;
    fixture.open("thread-a", json!({})).await;
    next(&mut first, "the opened event").await;
    let (_, mut second) = fixture.stream("subscribePreviewEvents", json!({})).await;
    let tab = fixture.open("thread-a", json!({})).await;
    let event = next(&mut second, "the second opened event").await.remove(0);
    assert_eq!(event["tabId"], json!(tab));
    assert_eq!(event["revision"], json!(2));
}

#[tokio::test]
async fn reported_profiles_build_a_catalog_that_outlives_the_report() {
    let (root, state) = state_dir();
    let services = PreviewServices::new(&state, DiscoveryOptions::default());
    let ctx = context(&state, ALL);
    let reply = services
        .dispatch(
            &ctx,
            "viewer-1",
            "preview.reportProfiles",
            &json!({
                "profiles": [
                    {"id": "work", "name": "Work", "kind": "persistent"},
                    {"id": "scratch", "name": "Scratch", "kind": "incognito"},
                ],
                "defaultProfileId": "work",
                "recordingFrameRate": 60,
            }),
        )
        .await
        .expect("the method is owned");
    assert!(matches!(reply, Dispatch::Success(Value::Null)));
    assert_eq!(services.recording_frame_rate(), 60.0);

    let catalog = services.profile_catalog();
    let ids: Vec<&str> = catalog
        .profiles
        .iter()
        .map(|profile| profile["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["default", "incognito", "work", "scratch"]);
    assert_eq!(catalog.default_profile_id, "work");
    // Only the built-in incognito partition is really ephemeral.
    assert_eq!(catalog.profiles[3]["kind"], "persistent");

    // The catalog is kept for an agent that opens a profile after a restart.
    let saved = std::fs::read_to_string(state.join(preview::PROFILES_FILE)).expect("the catalog");
    assert!(saved.contains("\"work\""), "{saved}");
    assert!(!saved.contains("\"Default\""), "{saved}");
    drop(root);
}

#[tokio::test]
async fn clearing_a_profile_removes_its_partition() {
    let fixture = Fixture::new();
    let partition = fixture
        .ctx
        .state_dir
        .join("server-browser")
        .join("profiles")
        .join("work");
    std::fs::create_dir_all(&partition).unwrap();
    std::fs::write(partition.join("Cookies"), "x").unwrap();
    fixture
        .ok("preview.clearProfile", json!({"profileId": "work"}))
        .await;
    assert!(!partition.exists());
    // Clearing a profile that was never opened is not an error.
    fixture
        .ok("preview.clearProfile", json!({"profileId": "work"}))
        .await;
}

#[tokio::test]
async fn an_html_preview_palette_lasts_as_long_as_its_viewer() {
    let (root, state) = state_dir();
    let services = PreviewServices::new(&state, DiscoveryOptions::default());
    let ctx = context(&state, ALL);
    let theme = json!({
        "appearance": "dark",
        "colors": {"--text-primary": "oklch(0.92 0 0)", "--surface-1": "#101114"},
    });
    let reply = services
        .dispatch(
            &ctx,
            "viewer-1",
            "subscribeHtmlPreviewTheme",
            &json!({"threadId": "thread-a", "theme": theme}),
        )
        .await
        .expect("the method is owned");
    let Dispatch::Stream { initial, updates } = reply else {
        panic!("subscribeHtmlPreviewTheme did not stream");
    };
    assert_eq!(initial, vec![json!(true)]);
    assert_eq!(services.themes().theme("thread-a"), Some(theme));
    assert_eq!(services.themes().theme("thread-b"), None);

    drop(updates);
    for _ in 0..200 {
        if services.themes().theme("thread-a").is_none() {
            drop(root);
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the palette outlived its viewer");
}

#[tokio::test]
async fn a_palette_outside_the_contract_is_refused() {
    let fixture = Fixture::new();
    let error = fixture
        .fail(
            "subscribeHtmlPreviewTheme",
            json!({
                "threadId": "thread-a",
                "theme": {"appearance": "dark", "colors": {"--x": "url(http://evil.test/a)"}},
            }),
        )
        .await;
    assert_eq!(error["_tag"], "PreviewInvalidPayload");
}

#[tokio::test]
async fn each_method_checks_the_scope_the_original_requires() {
    let operate_only = Fixture::with_scopes(&[OPERATE]);
    let read_only = Fixture::with_scopes(&[READ]);
    let none = Fixture::with_scopes(&[]);

    for (tag, payload) in [
        ("preview.open", json!({"threadId": "thread-a"})),
        (
            "preview.resize",
            json!({"threadId": "t", "tabId": "tab_1", "viewport": {"_tag": "fill"}}),
        ),
        ("preview.adjust", json!({"threadId": "t", "tabId": "tab_1"})),
        ("preview.close", json!({"threadId": "t"})),
        (
            "preview.reportStatus",
            json!({
                "threadId": "t", "tabId": "tab_1", "canGoBack": false, "canGoForward": false,
                "navStatus": {"_tag": "Idle"},
            }),
        ),
        ("preview.clearProfile", json!({"profileId": "work"})),
        (
            "preview.reportProfiles",
            json!({"profiles": [], "defaultProfileId": "default"}),
        ),
    ] {
        let error = read_only.fail(tag, payload).await;
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{tag}");
        assert_eq!(error["requiredPermission"], OPERATE, "{tag}");
        assert_eq!(error["requiredScope"], "orchestration:operate", "{tag}");
    }

    for (tag, payload) in [
        ("preview.list", json!({"threadId": "thread-a"})),
        ("subscribePreviewEvents", json!({})),
        (
            "subscribeHtmlPreviewTheme",
            json!({"threadId": "t", "theme": {"appearance": "dark", "colors": {}}}),
        ),
        ("subscribeDiscoveredLocalServers", json!({})),
    ] {
        let error = operate_only.fail(tag, payload).await;
        assert_eq!(error["requiredPermission"], READ, "{tag}");
        assert_eq!(error["requiredScope"], READ, "{tag}");
    }

    let error = none
        .fail(
            "preview.stopLocalServer",
            json!({"pid": 999_999, "port": 3000}),
        )
        .await;
    assert_eq!(error["requiredPermission"], TERMINAL_OPERATE);
}

#[tokio::test]
async fn a_payload_that_fails_its_schema_is_rejected_before_the_scope_is_checked() {
    let read_only = Fixture::with_scopes(&[READ]);
    for (tag, payload) in [
        ("preview.open", json!({"threadId": "   "})),
        (
            "preview.open",
            json!({"threadId": "t", "runtime": "mobile"}),
        ),
        (
            "preview.resize",
            json!({"threadId": "t", "tabId": "tab_1", "viewport": {"_tag": "freeform", "width": 10, "height": 10}}),
        ),
        (
            "preview.adjust",
            json!({"threadId": "t", "tabId": "tab_1", "clear": "everything"}),
        ),
        ("preview.list", json!({})),
        ("preview.stopLocalServer", json!({"pid": 1, "port": 0})),
        ("subscribePreviewEvents", json!("not an object")),
        (
            "subscribeDiscoveredLocalServers",
            json!({"configuredUrls": ["   "]}),
        ),
    ] {
        let error = read_only.fail(tag, payload.clone()).await;
        assert_eq!(
            error["_tag"], "PreviewInvalidPayload",
            "{tag} with {payload}"
        );
        assert!(error["message"].as_str().is_some_and(|m| !m.is_empty()));
    }
}

#[tokio::test]
async fn a_tag_another_family_owns_is_not_answered() {
    let fixture = Fixture::new();
    assert!(
        preview::dispatch(&fixture.ctx, "vcs.listRefs", &json!({}))
            .await
            .is_none()
    );
}

// ---------------------------------------------------------------- discovery

/// A loopback listener that answers one HTML page per connection, so a scan's
/// probe has something real to talk to. Returns its port.
async fn html_listener() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 13\r\n\r\n<html></html>",
                )
                .await;
            let _ = stream.flush().await;
        }
    });
    (port, task)
}

/// A listener that answers something a preview cannot open.
async fn json_listener() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
                )
                .await;
            let _ = stream.flush().await;
        }
    });
    (port, task)
}

fn servers(list: &Value) -> Vec<(u16, String)> {
    list["servers"]
        .as_array()
        .expect("a server list")
        .iter()
        .map(|server| {
            (
                u16::try_from(server["port"].as_u64().unwrap()).unwrap(),
                server["url"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_configured_url_that_answers_as_a_page_is_discovered() {
    let (page_port, page) = html_listener().await;
    let (data_port, data) = json_listener().await;
    let fixture = Fixture::new();
    let (initial, _updates) = fixture
        .stream(
            "subscribeDiscoveredLocalServers",
            json!({"configuredUrls": [
                format!("http://127.0.0.1:{page_port}/app"),
                format!("http://127.0.0.1:{data_port}/"),
            ]}),
        )
        .await;
    assert_eq!(initial.len(), 1);
    let list = &initial[0];
    assert_eq!(list["configuredUrlProbing"], json!(true));
    assert!(list["scannedAt"].as_str().unwrap().ends_with('Z'));
    let found = servers(list);
    assert!(
        found.contains(&(page_port, format!("http://127.0.0.1:{page_port}/app"))),
        "{found:?} should hold the HTML listener"
    );
    assert!(
        !found.iter().any(|(port, _)| *port == data_port),
        "{found:?} should not hold the JSON listener"
    );
    let entry = list["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|server| server["port"].as_u64() == Some(u64::from(page_port)))
        .unwrap();
    // The scan found the listener itself, so the probe reports that listener's
    // host and pid under the configured URL rather than a bare entry.
    assert_eq!(entry["host"], "localhost");
    assert_eq!(entry["terminal"], Value::Null);
    assert_eq!(entry["pid"], json!(std::process::id()));
    page.abort();
    data.abort();
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_owned_listener_is_discovered_and_streamed() {
    let (first_port, first) = html_listener().await;
    let (root, state) = state_dir();
    let services = PreviewServices::new(&state, DiscoveryOptions::default());
    let ctx = context(&state, ALL);
    services
        .discovery()
        .register_terminal_processes("thread-a", "term-1", &[std::process::id()]);

    let reply = services
        .dispatch(
            &ctx,
            "viewer-1",
            "subscribeDiscoveredLocalServers",
            &json!({"configuredUrls": [format!("http://127.0.0.1:{first_port}/")]}),
        )
        .await
        .expect("the method is owned");
    let Dispatch::Stream {
        initial,
        mut updates,
    } = reply
    else {
        panic!("subscribeDiscoveredLocalServers did not stream");
    };
    let found = servers(&initial[0]);
    assert!(
        found.iter().any(|(port, _)| *port == first_port),
        "{found:?} should hold this test's listener"
    );
    let owned = initial[0]["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|server| server["port"].as_u64() == Some(u64::from(first_port)))
        .expect("the listener");
    assert_eq!(
        owned["terminal"],
        json!({"threadId": "thread-a", "terminalId": "term-1"})
    );
    assert_eq!(owned["pid"], json!(std::process::id()));
    assert_eq!(owned["agent"], Value::Null);

    // A second listener in the same process joins the list at the next poll.
    let (second_port, second) = html_listener().await;
    for _ in 0..8 {
        let batch = next(&mut updates, "a discovery update").await;
        let found = servers(&batch[0]);
        if found.iter().any(|(port, _)| *port == second_port) {
            first.abort();
            second.abort();
            drop(root);
            return;
        }
    }
    panic!("the new listener never reached the stream");
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_server_that_is_not_listed_fails_with_not_found() {
    let fixture = Fixture::new();
    // This process listens on nothing registered to a terminal or an agent.
    let error = fixture
        .fail(
            "preview.stopLocalServer",
            json!({"pid": std::process::id(), "port": 65_535}),
        )
        .await;
    assert_eq!(
        error,
        json!({"_tag": "PreviewStopLocalServerError", "reason": "not-found"})
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_server_in_this_servers_own_group_is_refused() {
    let (port, listener) = html_listener().await;
    let (root, state) = state_dir();
    let services = PreviewServices::new(&state, DiscoveryOptions::default());
    let ctx = context(&state, ALL);
    services
        .discovery()
        .register_terminal_processes("thread-a", "term-1", &[std::process::id()]);
    let reply = services
        .dispatch(
            &ctx,
            "viewer-1",
            "preview.stopLocalServer",
            &json!({"pid": std::process::id(), "port": port}),
        )
        .await
        .expect("the method is owned");
    let Dispatch::Failure(error) = reply else {
        panic!("stopping this server's own group was allowed");
    };
    assert_eq!(error["reason"], "shared-group");
    listener.abort();
    drop(root);
}

// ---------------------------------------------------------------- wire fixture

/// Volatile values the fixture pins, so a reply's shape is all it records.
const FIXTURE_AT: &str = "2026-03-01T12:00:00.000Z";
const FIXTURE_EPOCH: &str = "00000000-0000-4000-8000-000000000000";
const FIXTURE_PORT: u16 = 5173;
const FIXTURE_PID: u32 = 4242;
const FIXTURE_FILE: &str = "preview-wire.json";

/// Replaces the values that differ between runs: the tab counter, the
/// timestamps, and the per-process epoch.
fn pin_values(value: &mut Value, tabs: &mut Vec<String>, epoch: &str) {
    match value {
        Value::Object(map) => {
            for (key, nested) in map.iter_mut() {
                match (key.as_str(), &nested) {
                    ("tabId", Value::String(tab)) => {
                        let (sequence, suffixed) = match tab.strip_suffix(epoch) {
                            Some(head) => (head.trim_end_matches('_').to_owned(), true),
                            None => (tab.clone(), false),
                        };
                        if !tabs.contains(&sequence) {
                            tabs.push(sequence.clone());
                        }
                        let index = tabs.iter().position(|seen| *seen == sequence).unwrap() + 1;
                        *nested = json!(if suffixed {
                            format!("tab_{index}_{FIXTURE_EPOCH}")
                        } else {
                            format!("tab_{index}")
                        });
                    }
                    ("updatedAt" | "createdAt" | "scannedAt", _) => *nested = json!(FIXTURE_AT),
                    ("serverEpoch", _) => *nested = json!(FIXTURE_EPOCH),
                    _ => pin_values(nested, tabs, epoch),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                pin_values(item, tabs, epoch);
            }
        }
        _ => {}
    }
}

/// Collects one live payload and reply of each kind per method.
struct Recorder {
    wire: serde_json::Map<String, Value>,
    services: PreviewServices,
    ctx: ServiceContext,
}

impl Recorder {
    fn record(&mut self, tag: &str, kind: &str, value: Value) {
        self.wire
            .entry(tag.to_owned())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap()
            .entry(kind.to_owned())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap()
            .push(value);
    }

    async fn call(&mut self, tag: &str, payload: Value) -> Dispatch {
        self.record(tag, "payloads", payload.clone());
        self.services
            .dispatch(&self.ctx, "viewer-1", tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is not owned"))
    }

    async fn ok(&mut self, tag: &str, payload: Value) -> Value {
        match self.call(tag, payload).await {
            Dispatch::Success(value) => {
                self.record(tag, "success", value.clone());
                value
            }
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
            Dispatch::Stream { .. } => panic!("{tag} streamed"),
        }
    }

    async fn err(&mut self, tag: &str, payload: Value) {
        match self.call(tag, payload).await {
            Dispatch::Failure(error) => self.record(tag, "error", error),
            Dispatch::Success(value) => panic!("{tag} succeeded: {value}"),
            Dispatch::Stream { .. } => panic!("{tag} streamed"),
        }
    }

    async fn stream(&mut self, tag: &str, payload: Value) -> mpsc::Receiver<Vec<Value>> {
        match self.call(tag, payload).await {
            Dispatch::Stream { initial, updates } => {
                for item in initial {
                    self.record(tag, "success", item);
                }
                updates
            }
            Dispatch::Success(value) => panic!("{tag} answered {value}"),
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
        }
    }

    /// Opens a tab and returns its id.
    async fn open(&mut self, payload: Value) -> String {
        self.ok("preview.open", payload).await["tabId"]
            .as_str()
            .expect("a tab id")
            .to_owned()
    }
}

/// One payload and one reply of each kind for every owned method, pinned so
/// `tools/verify-preview.mjs` can decode them with the original schemas. Set
/// `T3_UPDATE_FIXTURES=1` to rewrite the file after an intended change.
///
/// Linux only: a real stop is one of the pinned replies, and stopping a
/// process group is Linux's own path.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn the_pinned_wire_fixture_matches_live_replies() {
    let (page_port, page) = html_listener().await;
    let (root, state) = state_dir();
    let mut wire = Recorder {
        wire: serde_json::Map::new(),
        ctx: context(&state, ALL),
        services: PreviewServices::new(
            &state,
            DiscoveryOptions {
                server_pid: std::process::id(),
                launcher_pid: None,
                // Only the configured URL is probed, so the fixture does not
                // depend on what else this host is listening on.
                listener_discovery: false,
            },
        ),
    };

    let mut events = wire.stream("subscribePreviewEvents", json!({})).await;

    let server_tab = wire
        .open(json!({
            "threadId": "thread-a",
            "url": "localhost:5173",
            "runtime": "server",
            "profileId": "work",
            "colorScheme": "dark",
            "zoomFactor": 1.25,
            "reveal": true,
            "viewport": {
                "_tag": "preset", "width": 390, "height": 844, "presetId": "iphone-12-pro",
            },
        }))
        .await;
    let tab = wire.open(json!({"threadId": "thread-a"})).await;
    wire.ok(
        "preview.resize",
        json!({
            "threadId": "thread-a",
            "tabId": tab,
            "viewport": {"_tag": "freeform", "width": 800, "height": 600},
        }),
    )
    .await;
    wire.ok(
        "preview.adjust",
        json!({
            "threadId": "thread-a",
            "tabId": tab,
            "colorScheme": "light",
            "zoomFactor": 2,
            "hardReload": true,
            "clear": "cache",
        }),
    )
    .await;
    wire.ok(
        "preview.reportStatus",
        json!({
            "threadId": "thread-a", "tabId": tab, "canGoBack": true, "canGoForward": false,
            "navStatus": {"_tag": "Success", "url": "http://localhost:5173/", "title": "App"},
        }),
    )
    .await;
    wire.ok(
        "preview.reportStatus",
        json!({
            "threadId": "thread-a", "tabId": tab, "canGoBack": true, "canGoForward": false,
            "navStatus": {
                "_tag": "LoadFailed", "url": "http://localhost:5173/app.zip", "title": "",
                "code": -3, "description": "ERR_ABORTED",
                "download": {"id": "d1", "fileName": "app.zip"},
            },
        }),
    )
    .await;
    wire.ok("preview.list", json!({"threadId": "thread-a"}))
        .await;
    wire.ok(
        "preview.close",
        json!({"threadId": "thread-a", "tabId": tab}),
    )
    .await;
    wire.ok(
        "preview.reportProfiles",
        json!({
            "profiles": [{"id": "work", "name": "Work", "kind": "persistent"}],
            "defaultProfileId": "work",
            "recordingFrameRate": 60,
        }),
    )
    .await;
    wire.ok("preview.clearProfile", json!({"profileId": "work"}))
        .await;

    wire.err(
        "preview.open",
        json!({"threadId": "thread-a", "url": "ftp://example.com"}),
    )
    .await;
    wire.err(
        "preview.resize",
        json!({
            "threadId": "thread-a", "tabId": "tab_missing",
            "viewport": {"_tag": "fill"},
        }),
    )
    .await;
    wire.err(
        "preview.reportStatus",
        json!({
            "threadId": "thread-a", "tabId": server_tab,
            "canGoBack": false, "canGoForward": false,
            "navStatus": {"_tag": "Idle"},
        }),
    )
    .await;
    wire.err(
        "preview.stopLocalServer",
        json!({"pid": 999_999, "port": 65_535}),
    )
    .await;
    // A real stop, so the success reply is recorded from a signal that landed
    // rather than from a refusal. A second registry scans listeners; the
    // snapshot above stays limited to the configured URL.
    let (mut child, child_port) = spawn_listener_child();
    let child_pid = child.id();
    let stopping = Recorder {
        wire: serde_json::Map::new(),
        ctx: context(&state, ALL),
        services: PreviewServices::new(
            &state,
            // Naming another pid as this server makes the child an ordinary
            // dev server rather than one this process spawned.
            DiscoveryOptions {
                server_pid: 1,
                launcher_pid: None,
                listener_discovery: true,
            },
        ),
    };
    stopping
        .services
        .discovery()
        .register_terminal_processes("thread-a", "term-1", &[child_pid]);
    let mut stopping = stopping;
    stopping
        .ok(
            "preview.stopLocalServer",
            json!({"pid": child_pid, "port": child_port}),
        )
        .await;
    for (kind, values) in stopping.wire["preview.stopLocalServer"]
        .as_object()
        .unwrap()
        .clone()
    {
        for value in values.as_array().unwrap() {
            wire.record("preview.stopLocalServer", &kind, value.clone());
        }
    }
    tokio::task::spawn_blocking(move || child.wait())
        .await
        .expect("the wait task")
        .expect("the child's status");
    // A partition path that is a file, not a directory, is what the original
    // reports a clear failure for.
    let partition = state.join("server-browser").join("profiles").join("broken");
    std::fs::create_dir_all(partition.parent().unwrap()).unwrap();
    std::fs::write(&partition, "not a directory").unwrap();
    wire.err("preview.clearProfile", json!({"profileId": "broken"}))
        .await;

    wire.stream(
        "subscribeHtmlPreviewTheme",
        json!({
            "threadId": "thread-a",
            "theme": {
                "appearance": "dark",
                "colors": {"--text-primary": "oklch(0.92 0 0)", "--surface-1": "#101114"},
            },
        }),
    )
    .await;
    wire.stream(
        "subscribeDiscoveredLocalServers",
        json!({"configuredUrls": [format!("http://127.0.0.1:{page_port}/app")]}),
    )
    .await;
    // Every event the methods above published, in order.
    let mut published = 0;
    while let Ok(Some(batch)) = tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
        for event in batch {
            wire.record("subscribePreviewEvents", "success", event);
            published += 1;
        }
    }
    assert!(published >= 6, "only {published} events were published");
    page.abort();

    let epoch = server_tab
        .rsplit_once('_')
        .map(|(_, epoch)| epoch.to_owned())
        .expect("the server tab names the epoch");
    let pinned = serde_json::to_string(&Value::Object(wire.wire))
        .unwrap()
        .replace(&page_port.to_string(), &FIXTURE_PORT.to_string())
        .replace(&child_port.to_string(), "4173")
        .replace(&child_pid.to_string(), "4243")
        .replace(&std::process::id().to_string(), &FIXTURE_PID.to_string());
    let mut pinned: Value = serde_json::from_str(&pinned).unwrap();
    pin_values(&mut pinned, &mut Vec::new(), &epoch);
    let pinned = format!("{}\n", serde_json::to_string_pretty(&pinned).unwrap());

    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(FIXTURE_FILE);
    if std::env::var("T3_UPDATE_FIXTURES").is_ok() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &pinned).expect("the fixture");
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        committed, pinned,
        "fixtures/{FIXTURE_FILE} is out of date; rerun with T3_UPDATE_FIXTURES=1"
    );
    drop(root);
}

/// Re-runs this test binary as a listening child in its own process group, so
/// a stop has a real server to signal. The child prints its port and waits.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn listener_child() {
    if std::env::var("T3_PREVIEW_LISTENER").is_err() {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    println!("PORT {}", listener.local_addr().unwrap().port());
    use std::io::Write;
    std::io::stdout().flush().ok();
    while let Ok((mut stream, _)) = listener.accept().await {
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n")
            .await;
    }
}

/// Spawns the listener child and reads the port it printed.
#[cfg(target_os = "linux")]
fn spawn_listener_child() -> (std::process::Child, u16) {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;

    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "listener_child", "--nocapture"])
        .env("T3_PREVIEW_LISTENER", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .expect("the listener child");
    let port = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("PORT ").map(str::to_owned))
        .expect("the child's port")
        .parse()
        .expect("a port number");
    (child, port)
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_listed_server_signals_its_own_group() {
    let (mut child, port) = spawn_listener_child();
    let child_pid = child.id();

    let (root, state) = state_dir();
    // The child is this test's own child, which the original never stops; a
    // real server's children are agent CLIs and terminal shells. Naming
    // another pid as this server makes the child an ordinary dev server.
    let services = PreviewServices::new(
        &state,
        DiscoveryOptions {
            server_pid: 1,
            launcher_pid: None,
            listener_discovery: true,
        },
    );
    let ctx = context(&state, ALL);
    services
        .discovery()
        .register_terminal_processes("thread-a", "term-1", &[child_pid]);

    let reply = services
        .dispatch(
            &ctx,
            "viewer-1",
            "preview.stopLocalServer",
            &json!({"pid": child_pid, "port": port}),
        )
        .await
        .expect("the method is owned");
    match reply {
        Dispatch::Success(Value::Null) => {}
        Dispatch::Failure(error) => panic!("the stop failed: {error}"),
        other => panic!(
            "unexpected reply: {}",
            matches!(other, Dispatch::Stream { .. })
        ),
    }
    let exited = tokio::task::spawn_blocking(move || child.wait())
        .await
        .expect("the wait task")
        .expect("the child's status");
    assert!(!exited.success() || exited.code() == Some(0), "{exited:?}");
    drop(root);
}
