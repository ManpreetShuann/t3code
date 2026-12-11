//! The live layer against the real `t3-native-server --workspace-services`.
//!
//! Each test starts a server on a disposable state directory and workspace, so
//! nothing here reads real T3 data. Pairing goes through the same startup
//! `pairingUrl` a user would paste. Set `T3_TEST_NATIVE_SERVER_BIN` to an
//! absolute server binary built from the same checkout, or let the first test
//! build it (see `rpc::live::server_binary`).
//!
//! Projects are seeded straight into `projection_projects`: the Rust server's
//! `projects.mutate` keeps its own catalog and does not yet write the
//! orchestration projection the shell stream reads (see the last test).

use std::{fs, net::SocketAddr, path::PathBuf, time::Duration};

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::rpc::{
    Client, Endpoint, RpcError,
    live::{scratch, server_binary},
};

use super::{
    LiveSession, block_on,
    commands::{self, ThreadAction},
    config::ConfigStore,
    connect::{ConnectError, DEVICE_LABEL, connect},
    local_server::{LocalServer, LocalServerSpec},
    thread::RowKind,
};

const WAIT: Duration = Duration::from_secs(20);
const PROJECT: &str = "6d2b1c0e-3c53-4f6c-9f43-0a52d7a8c001";

struct Harness {
    work: PathBuf,
}

impl Harness {
    fn new(label: &str) -> Self {
        let work = scratch(label);
        fs::create_dir_all(work.join("state")).unwrap();
        fs::create_dir_all(work.join("workspace")).unwrap();
        Self { work }
    }

    fn state(&self) -> PathBuf {
        self.work.join("state")
    }

    fn config(&self) -> ConfigStore {
        ConfigStore::at(self.work.join("client-config"))
    }

    fn start(&self, listen: SocketAddr) -> LocalServer {
        LocalServer::spawn(&LocalServerSpec {
            binary: server_binary(),
            state_dir: self.state(),
            workspace_root: self.work.join("workspace"),
            listen,
        })
        .expect("the server starts and reports its address")
    }

    fn seed_project(&self, id: &str, title: &str) {
        let database = Connection::open(self.state().join("statev2.sqlite")).unwrap();
        database.busy_timeout(Duration::from_secs(5)).unwrap();
        database
            .execute(
                "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at) \
                 VALUES (?1,?2,?3,'[]','2026-12-10T00:00:00.000Z','2026-12-10T00:00:00.000Z')",
                params![id, title, self.work.join("workspace").to_string_lossy()],
            )
            .unwrap();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.work);
    }
}

const ANY_PORT: &str = "127.0.0.1:0";

fn any_port() -> SocketAddr {
    ANY_PORT.parse().unwrap()
}

/// What a returning user's first start does: pair with the startup link.
fn pair(harness: &Harness, server: &LocalServer) -> Client {
    let connected = connect(
        &harness.config(),
        server.endpoint(),
        server.pairing_code(),
        DEVICE_LABEL,
    )
    .unwrap_or_else(|error| panic!("pairing failed: {}", error.message()));
    assert!(connected.paired_now);
    connected.client
}

fn http_json(
    endpoint: &Endpoint,
    path: &str,
    bearer: &str,
    body: Value,
) -> Result<Value, ureq::Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    agent
        .post(format!("{}{path}", endpoint.origin()))
        .header("Origin", endpoint.origin())
        .header("Authorization", format!("Bearer {bearer}"))
        .send_json(body)?
        .body_mut()
        .read_json()
}

fn bearer_of(store: &ConfigStore, endpoint: &Endpoint) -> String {
    store
        .load(endpoint.origin())
        .expect("a saved pairing")
        .bearer
}

#[test]
fn pairing_with_the_startup_link_is_saved_and_reused_after_the_server_restarts() {
    let harness = Harness::new("pair-restart");
    let first = harness.start(any_port());
    let endpoint = first.endpoint().clone();
    let client = pair(&harness, &first);
    let settings = client
        .request("server.getSettings", json!({}))
        .recv_blocking()
        .expect("a paired session reads settings");
    assert!(settings.is_object());
    assert!(client.scopes().holds("orchestration:operate"));
    let saved = bearer_of(&harness.config(), &endpoint);
    assert!(!saved.is_empty());
    drop(client);
    drop(first);

    // The same state directory on the same address: the saved bearer still works.
    let second = harness.start(endpoint.address());
    assert_eq!(second.endpoint(), &endpoint);
    let again = connect(&harness.config(), &endpoint, None, DEVICE_LABEL)
        .unwrap_or_else(|error| panic!("reuse failed: {}", error.message()));
    assert!(!again.paired_now);
    assert_eq!(bearer_of(&harness.config(), &endpoint), saved);
    again
        .client
        .request("server.getSettings", json!({}))
        .recv_blocking()
        .expect("the reused session reads settings");

    // This start's fresh link is not needed while the saved session is good,
    // and a spent link never replaces it.
    let spent = second
        .pairing_code()
        .expect("a fresh pairing link")
        .to_owned();
    connect(&harness.config(), &endpoint, Some(&spent), DEVICE_LABEL)
        .unwrap_or_else(|error| panic!("{}", error.message()));
    let reused =
        connect(&harness.config(), &endpoint, Some(&spent), DEVICE_LABEL).unwrap_or_else(|error| {
            panic!(
                "a spent link falls back to the saved session: {}",
                error.message()
            )
        });
    assert!(!reused.paired_now);
}

#[test]
fn a_wrong_code_and_a_missing_pairing_ask_for_a_pairing_link() {
    let harness = Harness::new("pair-refused");
    let server = harness.start(any_port());
    let endpoint = server.endpoint().clone();
    let refused = |result: Result<_, ConnectError>| match result {
        Err(ConnectError::NeedsPairing(reason)) => reason,
        Err(ConnectError::Unreachable(reason)) => panic!("unreachable: {reason}"),
        Ok(_) => panic!("this must not sign in"),
    };
    let reason = refused(connect(&harness.config(), &endpoint, None, DEVICE_LABEL));
    assert!(reason.contains("pairing link"), "{reason}");
    let reason = refused(connect(
        &harness.config(),
        &endpoint,
        Some("NOTACODE0000"),
        DEVICE_LABEL,
    ));
    assert!(reason.contains("refused the pairing code"), "{reason}");
    assert_eq!(harness.config().load(endpoint.origin()), None);
}

#[test]
fn a_revoked_session_is_forgotten_and_its_open_socket_closes() {
    let harness = Harness::new("revoke");
    let server = harness.start(any_port());
    let endpoint = server.endpoint().clone();
    let desktop = pair(&harness, &server);
    let desktop_bearer = bearer_of(&harness.config(), &endpoint);

    // A second device, paired from the desktop's own session, revokes the desktop.
    let link = http_json(
        &endpoint,
        "/api/auth/pairing-token",
        &desktop_bearer,
        json!({}),
    )
    .expect("the desktop session may mint a pairing link");
    let other = crate::rpc::exchange_pairing(
        &endpoint,
        link["credential"].as_str().expect("a credential"),
        "Other device",
    )
    .expect("the other device pairs");
    let session = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .build();
    let agent: ureq::Agent = session.into();
    let mut state = agent
        .get(format!("{}/api/auth/session", endpoint.origin()))
        .header("Authorization", format!("Bearer {desktop_bearer}"))
        .call()
        .unwrap();
    let state: Value = state.body_mut().read_json().unwrap();
    let revoked = http_json(
        &endpoint,
        "/api/auth/clients/revoke",
        &other.access_token,
        json!({"sessionId": state["sessionId"]}),
    )
    .expect("the other device revokes the desktop");
    assert_eq!(revoked, json!({"revoked": true}));

    // The open socket ends, and the next start finds the saved pairing dead.
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        let call = desktop.request("server.getSettings", json!({}));
        let answer_by = std::time::Instant::now() + Duration::from_millis(500);
        let answer = loop {
            match call.try_recv() {
                Some(answer) => break Some(answer),
                None if std::time::Instant::now() > answer_by => break None,
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        if matches!(answer, Some(Err(RpcError::Closed))) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the revoked socket stayed open: {answer:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    match connect(&harness.config(), &endpoint, None, DEVICE_LABEL) {
        Err(ConnectError::NeedsPairing(reason)) => {
            assert!(reason.contains("no longer valid"), "{reason}");
        }
        Err(ConnectError::Unreachable(reason)) => panic!("unreachable: {reason}"),
        Ok(_) => panic!("a revoked session signed in"),
    }
    assert_eq!(
        harness.config().load(endpoint.origin()),
        None,
        "the dead pairing is forgotten"
    );
}

fn thread_in_shell(session: &LiveSession, id: &str) -> Option<String> {
    session.shell.thread(id).map(|thread| thread.title.clone())
}

#[test]
fn the_sidebar_and_transcript_follow_commands_the_client_sends() {
    let harness = Harness::new("live");
    let server = harness.start(any_port());
    harness.seed_project(PROJECT, "Alpha");
    let client = pair(&harness, &server);
    let mut session = LiveSession::open(client);
    assert!(
        session.wait_until(WAIT, |s| s.shell.synchronized),
        "the shell stream never synchronized"
    );
    let project = session
        .shell
        .project(PROJECT)
        .expect("the seeded project is listed")
        .clone();
    assert_eq!(project.title, "Alpha");
    assert!(session.shell.threads().is_empty());

    let actions = session.actions();
    let thread_id = block_on(actions.create_thread(
        &project.id,
        project.default_model_selection.as_ref(),
        None,
    ))
    .expect("thread.create is accepted");
    assert!(
        session.wait_until(WAIT, |s| thread_in_shell(s, &thread_id).is_some()),
        "the new thread never reached the sidebar"
    );
    assert_eq!(
        thread_in_shell(&session, &thread_id).as_deref(),
        Some(commands::DEFAULT_THREAD_TITLE)
    );
    assert_eq!(session.shell.sidebar()[0].threads[0].id, thread_id);

    session.select_thread(&thread_id);
    assert!(session.wait_until(WAIT, |s| s.thread.as_ref().is_some_and(|t| t.synchronized)));
    assert!(session.thread.as_ref().unwrap().rows().is_empty());

    block_on(actions.send_message(&thread_id, "Explain the build\nin detail", true))
        .expect("message.dispatch is accepted");
    assert!(
        session.wait_until(WAIT, |s| {
            s.thread.as_ref().is_some_and(|thread| {
                thread.rows().iter().any(|row| {
                    row.kind == RowKind::User && row.text == "Explain the build\nin detail"
                })
            })
        }),
        "the sent message never reached the transcript: {:?}",
        session.thread.as_ref().map(|thread| thread.rows())
    );
    assert!(
        session
            .wait_until(WAIT, |s| s.shell.thread(&thread_id).is_some_and(
                |thread| thread.is_running() || thread.raw["itemCount"] == 1
            )),
        "the shell row never showed the run"
    );

    block_on(actions.rename_thread(&thread_id, "Build notes")).expect("rename is accepted");
    assert!(
        session.wait_until(WAIT, |s| thread_in_shell(s, &thread_id).as_deref()
            == Some("Build notes"))
    );
    assert!(
        session.wait_until(WAIT, |s| s.thread.as_ref().and_then(|t| t.title())
            == Some("Build notes"))
    );

    block_on(actions.thread_action(ThreadAction::Pin, &thread_id)).expect("pin is accepted");
    assert!(session.wait_until(WAIT, |s| {
        s.shell.thread(&thread_id).is_some_and(|t| t.is_pinned())
    }));
    block_on(actions.thread_action(ThreadAction::Unpin, &thread_id)).expect("unpin is accepted");
    assert!(session.wait_until(WAIT, |s| {
        s.shell.thread(&thread_id).is_some_and(|t| !t.is_pinned())
    }));

    block_on(actions.thread_action(ThreadAction::Archive, &thread_id))
        .expect("archive is accepted");
    assert!(
        session.wait_until(WAIT, |s| s.shell.threads().is_empty()),
        "the archived thread never left the sidebar"
    );
    assert!(session.shell.sidebar()[0].threads.is_empty());
    block_on(actions.thread_action(ThreadAction::Unarchive, &thread_id))
        .expect("unarchive is accepted");
    assert!(
        session.wait_until(WAIT, |s| s.shell.archived_threads().is_empty()
            && s.shell.threads().len() == 1)
    );

    assert!(
        block_on(actions.thread_action(ThreadAction::MarkUnread, &thread_id)).is_err(),
        "mark-unread needs a completed run, which nothing here produces"
    );
    assert!(
        block_on(actions.thread_action(ThreadAction::Settle, &thread_id)).is_err(),
        "a thread whose run is still starting cannot settle"
    );
    let idle = block_on(actions.create_thread(
        &project.id,
        project.default_model_selection.as_ref(),
        None,
    ))
    .expect("a second thread is created");
    assert!(session.wait_until(WAIT, |s| thread_in_shell(s, &idle).is_some()));
    let wake = {
        use crate::app::logic::snooze::{format_iso, system_clock};
        format_iso(system_clock().now_ms + 3_600_000)
    };
    block_on(actions.snooze_thread(&idle, Some(&wake))).expect("an idle thread snoozes");
    assert!(session.wait_until(WAIT, |s| s
        .shell
        .thread(&idle)
        .is_some_and(|t| t.snoozed_until.as_deref() == Some(wake.as_str()))));
    block_on(actions.snooze_thread(&idle, None)).expect("unsnooze is accepted");
    assert!(session.wait_until(WAIT, |s| s
        .shell
        .thread(&idle)
        .is_some_and(|t| t.snoozed_until.is_none())));
    block_on(actions.thread_action(ThreadAction::Settle, &idle)).expect("an idle thread settles");
    assert!(session.wait_until(WAIT, |s| s.shell.thread(&idle).is_some_and(|t| t.settled)));

    block_on(actions.delete_thread(&thread_id)).expect("delete is accepted");
    assert!(
        session.wait_until(WAIT, |s| s.shell.thread(&thread_id).is_none()),
        "the deleted thread stayed in the sidebar"
    );
}

#[test]
fn a_second_window_sees_what_the_first_one_sends_and_a_restart_keeps_it() {
    let harness = Harness::new("two-windows");
    let server = harness.start(any_port());
    let endpoint = server.endpoint().clone();
    harness.seed_project(PROJECT, "Alpha");
    let mut first = LiveSession::open(pair(&harness, &server));
    let mut second = LiveSession::open(
        connect(&harness.config(), &endpoint, None, DEVICE_LABEL)
            .unwrap_or_else(|error| panic!("{}", error.message()))
            .client,
    );
    assert!(first.wait_until(WAIT, |s| s.shell.synchronized));
    assert!(second.wait_until(WAIT, |s| s.shell.synchronized));

    let thread_id = block_on(first.actions().start_thread_with_message(
        PROJECT,
        None,
        "First question",
    ))
    .expect("the new-thread composer sends");
    assert!(second.wait_until(WAIT, |s| s.shell.thread(&thread_id).is_some()));
    assert!(
        second.wait_until(WAIT, |s| {
            s.shell
                .thread(&thread_id)
                .is_some_and(|thread| thread.title == "First question")
        }),
        "the title seed never reached the other window: {:?}",
        second.shell.thread(&thread_id).map(|t| t.title.clone())
    );
    second.select_thread(&thread_id);
    assert!(second.wait_until(WAIT, |s| {
        s.thread
            .as_ref()
            .is_some_and(|thread| thread.rows().iter().any(|row| row.text == "First question"))
    }));

    // Killing the server ends both sessions; a restart on the same state still has the thread.
    let address = endpoint.address();
    drop(server);
    assert!(
        first.wait_until(WAIT, |s| s.ended.is_some()),
        "the session never noticed the server stopped"
    );
    let restarted = harness.start(address);
    let mut reopened = LiveSession::open(
        connect(&harness.config(), restarted.endpoint(), None, DEVICE_LABEL)
            .unwrap_or_else(|error| panic!("{}", error.message()))
            .client,
    );
    assert!(reopened.wait_until(WAIT, |s| s.shell.thread(&thread_id).is_some()));
    reopened.select_thread(&thread_id);
    assert!(reopened.wait_until(WAIT, |s| {
        s.thread
            .as_ref()
            .is_some_and(|thread| thread.rows().iter().any(|row| row.text == "First question"))
    }));
}

#[test]
fn a_project_added_through_projects_mutate_reaches_the_shell() {
    let harness = Harness::new("projects-mutate");
    let server = harness.start(any_port());
    let mut session = LiveSession::open(pair(&harness, &server));
    assert!(session.wait_until(WAIT, |s| s.shell.synchronized));
    let root = harness.work.join("workspace");
    let project_id = block_on(
        session
            .actions()
            .add_project("Added", &root.to_string_lossy()),
    )
    .expect("projects.mutate accepts the project");
    assert!(
        session.wait_until(WAIT, |s| s.shell.project(&project_id).is_some()),
        "the shell never listed the project projects.mutate added"
    );
    let thread_id = block_on(session.actions().create_thread(&project_id, None, None)).unwrap();
    block_on(session.actions().send_message(&thread_id, "hello", true))
        .expect("a message to a project added through projects.mutate is accepted");
}

#[test]
fn the_composer_s_choices_reach_the_server_and_the_config_decodes() {
    use super::{compose::ComposeOptions, server_config::Snapshot};
    use crate::app::logic::{
        composer_logic::{InteractionMode, RuntimeMode},
        model_picker::ModelSelection,
    };

    let harness = Harness::new("compose");
    let server = harness.start(any_port());
    harness.seed_project(PROJECT, "Alpha");
    let client = pair(&harness, &server);

    let config = block_on(client.request("server.getConfig", json!({})).recv()).expect("config");
    let settings =
        block_on(client.request("server.getSettings", json!({})).recv()).expect("settings");
    let snapshot = Snapshot::from_values(&config, Some(&settings));
    assert!(!snapshot.rules.is_empty());
    let sent = config["keybindings"].as_array().map_or(0, Vec::len);
    assert!(sent == 0 || snapshot.rules.len() <= sent, "{} rules from {sent} sent", snapshot.rules.len());
    assert!(snapshot.settings.is_object());

    let mut session = LiveSession::open(client);
    assert!(session.wait_until(WAIT, |s| s.shell.synchronized));
    let actions = session.actions();
    let defaults =
        block_on(actions.thread_defaults(None)).expect("the server offers a default model");
    let options = ComposeOptions {
        model: ModelSelection::from_json(&defaults.model_selection),
        runtime_mode: Some(RuntimeMode::Auto),
        interaction_mode: Some(InteractionMode::Plan),
        ..Default::default()
    };
    let thread_id =
        block_on(actions.start_thread_composed(PROJECT, None, "Plan the work", &options))
            .expect("a composed thread starts");
    assert!(session.wait_until(WAIT, |s| s.shell.thread(&thread_id).is_some_and(|t| {
        t.raw["runtimeMode"] == "auto" && t.raw["interactionMode"] == "plan"
    })));

    let again = ComposeOptions {
        model: None,
        runtime_mode: Some(RuntimeMode::ApprovalRequired),
        interaction_mode: Some(InteractionMode::Default),
        ..Default::default()
    };
    let current = session.shell.thread(&thread_id).unwrap().raw.clone();
    block_on(actions.send_composed(&thread_id, &current, "Now do it", false, &again))
        .expect("a composed send is accepted");
    assert!(session.wait_until(WAIT, |s| s.shell.thread(&thread_id).is_some_and(|t| {
        t.raw["runtimeMode"] == "approval-required" && t.raw["interactionMode"] == "default"
    })));
}

#[test]
fn the_at_menu_lists_workspace_entries_from_the_server() {
    use crate::app::logic::composer_menu::path_items;

    let harness = Harness::new("at-menu");
    fs::create_dir_all(harness.work.join("workspace/src")).unwrap();
    fs::write(harness.work.join("workspace/src/main.rs"), "fn main() {}\n").unwrap();
    let server = harness.start(any_port());
    let client = pair(&harness, &server);
    let cwd = harness.work.join("workspace").to_string_lossy().into_owned();
    let reply = block_on(
        client
            .request(
                "projects.searchEntries",
                json!({"cwd": cwd, "query": "main", "limit": 20}),
            )
            .recv(),
    )
    .expect("the server searches the workspace");
    let items = path_items(&reply);
    assert!(
        items.iter().any(|item| item.label() == "main.rs" && item.description() == "src"),
        "{reply}"
    );
}

#[test]
fn the_branch_strip_lists_and_switches_refs_on_the_real_server() {
    use crate::app::logic::branch_toolbar::Ref;
    use std::process::Command;

    let harness = Harness::new("branches");
    let repo = harness.work.join("workspace");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
            .args(args)
            .current_dir(&repo)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "first"]);
    git(&["branch", "feature/demo"]);

    let server = harness.start(any_port());
    let client = pair(&harness, &server);
    let cwd = repo.to_string_lossy().into_owned();
    let list = |client: &Client| -> Vec<Ref> {
        let reply = block_on(
            client
                .request("vcs.listRefs", json!({"cwd": cwd, "limit": 100}))
                .recv(),
        )
        .expect("vcs.listRefs");
        assert_eq!(reply["isRepo"], true, "{reply}");
        reply["refs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Ref::from_json)
            .collect()
    };
    let refs = list(&client);
    assert!(refs.iter().any(|r| r.name == "main" && r.current), "{refs:?}");
    assert!(refs.iter().any(|r| r.name == "feature/demo" && !r.current));

    block_on(
        client
            .request("vcs.switchRef", json!({"cwd": cwd, "refName": "feature/demo"}))
            .recv(),
    )
    .expect("vcs.switchRef");
    let refs = list(&client);
    assert!(refs.iter().any(|r| r.name == "feature/demo" && r.current), "{refs:?}");
}

#[test]
fn keybinding_edits_round_trip_through_the_real_server() {
    use crate::app::logic::{
        keybinding_edit::{Row, Source, rows, target, upsert_payload},
        keybindings::rules_from_config,
    };

    let harness = Harness::new("keybindings");
    let server = harness.start(any_port());
    let client = pair(&harness, &server);
    let call = |tag: &str, payload: Value| {
        let reply = block_on(client.request(tag, payload).recv())
            .unwrap_or_else(|error| panic!("{tag}: {}", error.message()));
        rows(&rules_from_config(&reply["keybindings"]))
    };
    let find = |rows: &[Row], key: &str| {
        rows.iter()
            .find(|row| row.command == "chat.new" && row.key == key && row.source == Source::Custom)
            .cloned()
    };

    let saved = call("server.upsertKeybinding", upsert_payload("chat.new", "mod+9", "", None));
    let saved = find(&saved, "mod+9").expect("the saved binding comes back as a custom row");

    let edited = call(
        "server.upsertKeybinding",
        upsert_payload("chat.new", "mod+8", "", Some(&saved)),
    );
    assert!(find(&edited, "mod+9").is_none(), "the replaced binding stayed");
    let edited = find(&edited, "mod+8").expect("the edited binding comes back");

    let removed = call("server.removeKeybinding", target(&edited));
    assert!(find(&removed, "mod+8").is_none(), "the removed binding stayed");
}

#[test]
fn attachments_upload_and_a_follow_up_can_be_queued() {
    use super::compose::ComposeOptions;
    use crate::app::logic::attachments::{self, Delivery};

    let harness = Harness::new("attachments");
    let server = harness.start(any_port());
    harness.seed_project(PROJECT, "Alpha");
    let client = pair(&harness, &server);
    let endpoint = server.endpoint().clone();
    let bearer = bearer_of(&harness.config(), &endpoint);
    let mut session = LiveSession::open(client);
    assert!(session.wait_until(WAIT, |s| s.shell.synchronized));
    let actions = session.actions().with_upload(endpoint.origin().to_owned(), bearer);

    let note = attachments::from_pasted_text(1, "x".repeat(40_000), &[]);
    let pixel = attachments::from_pasted_image(2, "image/png", vec![0x89, b'P', b'N', b'G', 1, 2, 3], &[note.clone()]);
    let uploaded = block_on(actions.upload_attachments(&[note, pixel])).expect("both files upload");
    assert_eq!(uploaded.len(), 2);
    assert_eq!(uploaded[0]["type"], "file");
    assert_eq!(uploaded[0]["source"], json!({"_tag": "pasted-text"}));
    assert_eq!(uploaded[1]["type"], "image");
    assert!(uploaded.iter().all(|a| a["id"].as_str().is_some_and(|id| !id.is_empty())));

    let thread_id = block_on(actions.start_thread_composed(PROJECT, None, "See the files", &ComposeOptions::default()))
        .expect("a thread starts");
    assert!(session.wait_until(WAIT, |s| s.shell.thread(&thread_id).is_some()));

    let current = session.shell.thread(&thread_id).unwrap().raw.clone();
    let queued = ComposeOptions { delivery: Delivery::Queue, ..Default::default() };
    block_on(actions.send_composed(&thread_id, &current, "And then this", false, &queued))
        .expect("a queued follow-up is accepted");

    let bad = ComposeOptions {
        attachments: vec![attachments::from_path(3, "/definitely/missing.txt".into(), 5)],
        ..Default::default()
    };
    let refused = block_on(actions.start_thread_composed(PROJECT, None, "Nope", &bad))
        .expect_err("a missing file stops the launch");
    assert!(refused.contains("Could not read"), "{refused}");
    let fresh = connect(&harness.config(), server.endpoint(), None, DEVICE_LABEL)
        .unwrap_or_else(|e| panic!("{}", e.message())).client;
    let mut refreshed = LiveSession::open(fresh);
    assert!(refreshed.wait_until(WAIT, |s| s.shell.synchronized));
    assert_eq!(refreshed.shell.threads().len(), 1, "failed upload created a thread");
    let error = block_on(actions.send_composed(&thread_id, &current, "Nope", false, &bad))
        .expect_err("an unreadable file stops the send");
    assert!(error.contains("Could not read"), "{error}");
}

#[test]
fn a_new_ref_and_a_worktree_launch_go_to_the_real_server() {
    use super::compose::ComposeOptions;
    use crate::app::logic::new_thread_workspace::Workspace;
    use std::process::Command;

    let harness = Harness::new("worktree-launch");
    let repo = harness.work.join("workspace");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
            .args(args)
            .current_dir(&repo)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "first"]);

    let server = harness.start(any_port());
    harness.seed_project(PROJECT, "Alpha");
    let client = pair(&harness, &server);
    let cwd = repo.to_string_lossy().into_owned();
    let created = block_on(
        client
            .request("vcs.createRef", json!({"cwd": cwd, "refName": "topic/one", "switchRef": true}))
            .recv(),
    )
    .expect("vcs.createRef");
    assert_eq!(created["refName"], "topic/one", "{created}");

    let actions = super::Actions::new(client.clone());
    let options = ComposeOptions {
        workspace: Some(Workspace::NewWorktree { base_ref: "main".into(), start_from_origin: false }),
        ..Default::default()
    };
    let mut session = LiveSession::open(client);
    let created = block_on(actions.start_thread_composed(PROJECT, None, "Work in a worktree", &options)).unwrap();
    assert!(session.wait_until(WAIT, |s| s.shell.thread(&created).is_some()));
    session.select_thread(&created);
    assert!(session.wait_until(WAIT, |s| s.thread.as_ref().is_some_and(|t| {
        t.thread()["worktreePath"].as_str().is_some_and(|path| {
            fs::read_to_string(std::path::Path::new(path).join("a.txt")).as_deref().ok() == Some("a\n")
        }) && t.thread()["branch"].as_str().is_some_and(|name| name.starts_with("t3/"))
    })));
    assert_eq!(fs::read_to_string(repo.join(".git/HEAD")).unwrap().trim(), "ref: refs/heads/topic/one");

    git(&["worktree", "add", "-q", "linked", "main"]);
    let linked = repo.join("linked").canonicalize().unwrap();
    let existing = |path: &std::path::Path, branch: &str| ComposeOptions {
        workspace: Some(Workspace::ExistingWorktree {
            path: path.to_string_lossy().into_owned(),
            branch: Some(branch.into()),
        }),
        ..Default::default()
    };
    for invalid in [existing(&linked, "stale"), existing(&repo.join("other"), "main")] {
        assert!(block_on(actions.start_thread_composed(PROJECT, None, "Rejected", &invalid)).is_err());
    }
    let id = block_on(actions.start_thread_composed(PROJECT, None, "Linked", &existing(&linked, "main"))).unwrap();
    assert!(session.wait_until(WAIT, |s| s.shell.thread(&id).is_some()));
    session.select_thread(&id);
    assert!(session.wait_until(WAIT, |s| s.thread.as_ref().is_some_and(|t| {
        t.thread()["worktreePath"] == json!(linked) && t.thread()["branch"] == "main"
            && t.messages().any(|m| m["text"] == "Linked")
    })));
}

#[test]
fn a_thread_launched_with_an_uploaded_attachment_shows_it_in_the_transcript() {
    use super::compose::ComposeOptions;
    use crate::app::{
        chat::timeline::{self, Row},
        logic::{attachments, new_thread_workspace::Workspace},
    };
    use std::process::Command;

    let harness = Harness::new("launch-attachment");
    let repo = harness.work.join("workspace");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
            .args(args)
            .current_dir(&repo)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "first"]);

    let server = harness.start(any_port());
    harness.seed_project(PROJECT, "Alpha");
    let client = pair(&harness, &server);
    let endpoint = server.endpoint().clone();
    let bearer = bearer_of(&harness.config(), &endpoint);
    let mut session = LiveSession::open(client);
    assert!(session.wait_until(WAIT, |s| s.shell.synchronized));
    let actions = session.actions().with_upload(endpoint.origin().to_owned(), bearer);

    let pixel = attachments::from_pasted_image(1, "image/png", vec![0x89, b'P', b'N', b'G', 1, 2, 3], &[]);
    for workspace in [None, Some(Workspace::Root { branch: None })] {
        let options = ComposeOptions { attachments: vec![pixel.clone()], workspace, ..Default::default() };
        let thread_id = block_on(actions.start_thread_composed(PROJECT, None, "Look at this", &options))
            .expect("a thread starts with its attachment");
        assert!(session.wait_until(WAIT, |s| s.shell.thread(&thread_id).is_some()));
        session.select_thread(&thread_id);
        assert!(
            session.wait_until(WAIT, |s| {
                s.thread.as_ref().is_some_and(|thread| {
                    timeline::build(&thread.ordered_items(), false).iter().any(|row| {
                        matches!(row, Row::User(message) if message.text == "Look at this" && message.attachments.len() == 1)
                    })
                })
            }),
            "the attachment never showed in the transcript: {:?}",
            session.thread.as_ref().map(|thread| thread.messages().cloned().collect::<Vec<_>>())
        );
    }
}

#[test]
fn dropping_threads_pins_and_reorders_them_on_the_real_server() {
    use crate::app::logic::sidebar_drag::{Member, plan_drop};

    let harness = Harness::new("pin-drag");
    let server = harness.start(any_port());
    harness.seed_project(PROJECT, "Alpha");
    let client = pair(&harness, &server);
    let mut session = LiveSession::open(client);
    assert!(session.wait_until(WAIT, |s| s.shell.synchronized));
    let actions = session.actions();
    let mut ids = Vec::new();
    for title in ["one", "two", "three"] {
        let id = block_on(actions.create_thread(PROJECT, None, Some(title))).expect("thread.create");
        ids.push(id);
    }
    assert!(session.wait_until(WAIT, |s| s.shell.sidebar()[0].threads.len() == 3));

    let run = |session: &mut LiveSession, active: &str, target: &str| {
        let sidebar = session.shell.sidebar();
        let members: Vec<Member<'_>> = sidebar[0]
            .threads
            .iter()
            .map(|thread| Member {
                id: &thread.id,
                pinned: thread.is_pinned(),
                key: thread.pin_order_key.as_deref(),
            })
            .collect();
        let steps = plan_drop(&members, active, target);
        assert!(!steps.is_empty(), "{active} on {target} planned nothing");
        for step in steps {
            block_on(actions.dispatch(step.command(&commands::new_id()))).expect("the drop's command");
        }
    };
    let order = |session: &LiveSession| -> Vec<String> {
        session.shell.sidebar()[0].threads.iter().map(|thread| thread.id.clone()).collect()
    };

    block_on(actions.thread_action(ThreadAction::Pin, &ids[0])).expect("pin");
    assert!(session.wait_until(WAIT, |s| s.shell.thread(&ids[0]).is_some_and(|t| t.is_pinned())));
    let rest: Vec<String> = order(&session).into_iter().filter(|id| *id != ids[0]).collect();

    run(&mut session, &rest[0], &ids[0]);
    assert!(
        session.wait_until(WAIT, |s| s.shell.thread(&rest[0]).is_some_and(|t| t.is_pinned())),
        "the dropped thread was never pinned"
    );
    assert_eq!(order(&session)[..2], [rest[0].clone(), ids[0].clone()], "the pin went above its target");

    run(&mut session, &ids[0], &rest[0]);
    assert!(
        session.wait_until(WAIT, |s| s.shell.sidebar()[0].threads[0].id == ids[0]),
        "the reorder never reached the sidebar: {:?}",
        order(&session)
    );
}

#[test]
fn providers_toggle_and_the_access_stream_reports_clients_on_the_real_server() {
    use crate::{
        app::logic::{
            access::{Access, create_link_body, pairing_url},
            provider_status::{create_payload, enable_payload, provider_summary, remove_payload, rename_payload},
        },
        rpc::StreamEvent,
    };

    let harness = Harness::new("providers-access");
    let server = harness.start(any_port());
    let client = pair(&harness, &server);
    let request = |tag: &str, payload: Value| block_on(client.request(tag, payload).recv());

    let config = request("server.getConfig", json!({})).expect("server.getConfig");
    for provider in config["providers"].as_array().cloned().unwrap_or_default() {
        assert!(!provider_summary(Some(&provider)).headline.is_empty());
    }
    request("server.refreshProviders", json!({"refreshModels": false})).expect("server.refreshProviders");

    request("server.updateSettings", create_payload("codex-2", "codex", "Work")).expect("create an instance");
    let stored = request("server.getSettings", json!({})).expect("server.getSettings");
    assert_eq!(stored["providerInstances"]["codex-2"]["displayName"], json!("Work"), "{stored}");
    request("server.updateSettings", enable_payload(&stored, "codex-2", "codex", false)).expect("switch it off");
    let stored = request("server.getSettings", json!({})).expect("server.getSettings");
    assert_eq!(stored["providerInstances"]["codex-2"]["enabled"], json!(false), "{stored}");
    request("server.updateSettings", rename_payload(&stored, "codex-2", "codex", "Home")).expect("rename it");
    let stored = request("server.getSettings", json!({})).expect("server.getSettings");
    assert_eq!(stored["providerInstances"]["codex-2"]["displayName"], json!("Home"), "{stored}");
    request("server.updateSettings", remove_payload("codex-2")).expect("remove it");
    let stored = request("server.getSettings", json!({})).expect("server.getSettings");
    assert!(stored["providerInstances"].get("codex-2").is_none(), "{stored}");

    let stream = client.stream("subscribeAuthAccess", json!({}));
    let mut access = Access::default();
    match stream.next_blocking() {
        StreamEvent::Chunk(event) => assert!(access.apply(&event), "not a snapshot: {event}"),
        StreamEvent::End(result) => panic!("the access stream ended: {result:?}"),
    }
    assert!(access.synchronized);
    assert!(access.clients.iter().any(|client| client.current), "no current client: {:?}", access.clients);

    let bearer = bearer_of(&harness.config(), server.endpoint());
    let origin = server.endpoint().origin().to_owned();
    let minted = http_json(server.endpoint(), "/api/auth/pairing-token", &bearer, create_link_body("Tablet"))
        .expect("create a pairing link");
    let credential = minted["credential"].as_str().expect("a credential").to_owned();
    assert!(pairing_url(&origin, &credential).ends_with(&format!("/pair#token={credential}")));
    match stream.next_blocking() {
        StreamEvent::Chunk(event) => {
            assert!(access.apply(&event), "{event}");
            assert!(access.links.iter().any(|link| link.label.as_deref() == Some("Tablet")), "{:?}", access.links);
        }
        StreamEvent::End(result) => panic!("the access stream ended: {result:?}"),
    }
    let link_id = minted["id"].as_str().expect("an id").to_owned();
    http_json(server.endpoint(), "/api/auth/pairing-links/revoke", &bearer, json!({"id": link_id}))
        .expect("revoke the link");
    match stream.next_blocking() {
        StreamEvent::Chunk(event) => {
            assert!(access.apply(&event), "{event}");
            assert!(access.links.is_empty(), "{:?}", access.links);
        }
        StreamEvent::End(result) => panic!("the access stream ended: {result:?}"),
    }
}

#[test]
fn config_stream_follows_a_second_clients_edits_without_reconnecting() {
    use crate::{
        app::logic::{keybinding_edit::upsert_payload, provider_status::create_payload},
        rpc::StreamEvent,
    };

    let harness = Harness::new("config-stream");
    let server = harness.start(any_port());
    let reader = pair(&harness, &server);
    let writer = connect(&harness.config(), server.endpoint(), None, DEVICE_LABEL)
        .unwrap_or_else(|e| panic!("{}", e.message()))
        .client;
    let stream = reader.stream("subscribeServerConfig", json!({}));
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        for _ in 0..4 {
            let StreamEvent::Chunk(event) = stream.next_blocking() else {
                break;
            };
            if tx.send(event).is_err() {
                break;
            }
        }
    });
    let next = || rx.recv_timeout(WAIT).expect("config stream update");
    let mut snapshot = super::server_config::Snapshot::default();
    let initial = next();
    assert_eq!(initial["type"], "snapshot");
    assert!(snapshot.apply(&initial));
    let saved = writer
        .request(
            "server.upsertKeybinding",
            upsert_payload("chat.new", "mod+9", "", None),
        )
        .recv_blocking()
        .expect("save binding");
    let changed = next();
    assert_eq!(changed["type"], "keybindingsUpdated");
    assert_eq!(changed["payload"]["keybindings"], saved["keybindings"]);
    assert!(snapshot.apply(&changed));
    let mut create = create_payload("acp-atlas", "acpRegistry", "Work");
    create["providerInstanceMutation"]["instance"]["config"] = json!({"agentId": "atlas"});
    writer
        .request("server.updateSettings", create)
        .recv_blocking()
        .expect("create instance");
    let settings = next();
    assert_eq!(settings["type"], "settingsUpdated");
    assert!(snapshot.apply(&settings));
    assert_eq!(
        snapshot.settings["providerInstances"]["acp-atlas"]["displayName"],
        "Work"
    );
    let providers = next();
    assert_eq!(providers["type"], "providerStatuses");
    assert!(snapshot.apply(&providers));
    assert!(
        snapshot
            .providers
            .iter()
            .any(|entry| entry.instance_id == "acp-atlas")
    );
    worker.join().unwrap();
    let config = reader
        .request("server.getConfig", json!({}))
        .recv_blocking()
        .expect("refresh");
    assert_eq!(config["settings"], snapshot.settings);
    assert_eq!(config["keybindings"], saved["keybindings"]);
}
