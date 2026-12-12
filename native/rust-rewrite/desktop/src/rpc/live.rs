//! The RPC client against the real server binary, over loopback.
//!
//! Each test starts `t3-native-server --workspace-services` on a disposable
//! state directory and a generated workspace, so nothing here reads real T3
//! data. Build once through Cargo, or set `T3_TEST_NATIVE_SERVER_BIN` to the
//! absolute server binary built from the same checkout by the test runner.

use std::{
    io::{BufRead, BufReader},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use serde_json::{Value, json};

use super::{Client, RpcError, StreamEvent};

const CREDENTIAL: &str = "4b1d5f0e6a7c8d9e0f1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f70";
const STREAM_DEADLINE: Duration = Duration::from_secs(20);

fn rewrite_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the desktop crate sits inside native/rust-rewrite")
        .to_path_buf()
}

/// Build the server once per test run, however many tests ask for it.
pub(crate) fn server_binary() -> PathBuf {
    static BINARY: OnceLock<PathBuf> = OnceLock::new();
    BINARY
        .get_or_init(|| {
            if let Some(binary) = std::env::var_os("T3_TEST_NATIVE_SERVER_BIN") {
                let binary = PathBuf::from(binary);
                assert!(
                    binary.is_absolute() && binary.is_file(),
                    "T3_TEST_NATIVE_SERVER_BIN must name an existing absolute file"
                );
                return binary;
            }
            let root = rewrite_root();
            let binary = root.join("target/debug/t3-native-server");
            // Let Cargo check fingerprints even if a binary from an older checkout exists.
            let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
                .args([
                    "build",
                    "--locked",
                    "-p",
                    "t3-native-server",
                    "--target-dir",
                    "target",
                ])
                .current_dir(&root)
                // The desktop build's target directory must not pull the server into it.
                .env_remove("CARGO_TARGET_DIR")
                .env("CARGO_PROFILE_DEV_DEBUG", "0")
                .env("CARGO_INCREMENTAL", "0")
                .status()
                .expect("cargo is on PATH");
            assert!(status.success(), "could not build t3-native-server");
            assert!(binary.is_file(), "{} is missing", binary.display());
            binary
        })
        .clone()
}

pub(crate) fn scratch(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "t3-rpc-{label}-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).expect("a temporary directory can be created");
    path
}

/// A disposable server, its state and its workspace. Dropping it stops them.
struct Server {
    child: Child,
    work: PathBuf,
    root: PathBuf,
    address: SocketAddr,
}

impl Server {
    fn start(label: &str) -> Self {
        let work = scratch(label);
        let state = work.join("state");
        let root = work.join("workspace");
        std::fs::create_dir_all(&state).expect("the state directory can be created");
        std::fs::create_dir_all(&root).expect("the workspace directory can be created");
        std::fs::write(root.join("README.md"), "generated\n").expect("the workspace is writable");
        let mut child = Command::new(server_binary())
            .args([
                "--listen",
                "127.0.0.1:0",
                "--state-dir",
                &state.to_string_lossy(),
                "--workspace-services",
                &root.to_string_lossy(),
            ])
            .env("T3_NATIVE_DESKTOP_BOOTSTRAP", CREDENTIAL)
            .env("SHELL", "/bin/sh")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the server binary starts");
        let stderr = child.stderr.take().expect("stderr was piped");
        let mut first = String::new();
        BufReader::new(stderr)
            .read_line(&mut first)
            .expect("the server announces its address");
        let origin = first
            .split_whitespace()
            .nth(2)
            .unwrap_or_default()
            .trim_start_matches("http://")
            .to_owned();
        let address = origin
            .parse()
            .unwrap_or_else(|_| panic!("the server printed an address, got {first:?}"));
        Self {
            child,
            work,
            root,
            address,
        }
    }

    fn client(&self) -> Client {
        Client::connect(self.address, CREDENTIAL).expect("the bootstrap credential signs in")
    }

    fn cwd(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

#[test]
fn a_call_returns_the_method_s_value() {
    let server = Server::start("call");
    let client = server.client();
    let settings = client
        .request("server.getSettings", json!({}))
        .recv_blocking()
        .expect("the owner session may read settings");
    assert!(
        settings.is_object(),
        "getSettings returned {settings} instead of an object"
    );
    assert!(client.scopes().holds("terminal:operate"));
}

#[test]
fn a_rejected_payload_comes_back_as_the_method_s_typed_error() {
    let server = Server::start("typed");
    let client = server.client();
    let error = client
        .request("projects.readFile", json!({"cwd": server.cwd()}))
        .recv_blocking()
        .expect_err("readFile needs a relative path");
    assert_eq!(
        error.tag(),
        Some("ProjectReadFileError"),
        "unexpected error {error:?}"
    );
    assert!(matches!(error, RpcError::Failed(_)));
    assert!(error.message().contains("Invalid payload"));
}

#[test]
fn an_unported_method_comes_back_as_a_defect() {
    let server = Server::start("defect");
    let client = server.client();
    let error = client
        .request("smoke.notAMethod", json!({}))
        .recv_blocking()
        .expect_err("no family owns this tag");
    let RpcError::Died(defect) = &error else {
        panic!("unexpected error {error:?}");
    };
    assert!(defect.contains("smoke.notAMethod"), "{defect}");
}

#[test]
fn a_stream_keeps_arriving_because_every_chunk_is_acknowledged() {
    // The server holds each chunk until the client acknowledges the one before,
    // so a second chunk proves the acknowledgements went out.
    let server = Server::start("stream");
    let client = server.client();
    let terminal = json!({"threadId": "live", "terminalId": "term-1", "cwd": server.cwd()});
    client
        .request("terminal.open", terminal.clone())
        .recv_blocking()
        .expect("the owner session may open a terminal");
    let attached = client.stream("terminal.attach", terminal.clone());
    // A write before attachment can be included in the initial history.
    // Wait for that snapshot so the echo requires a subsequent delivery.
    let deadline = Instant::now() + STREAM_DEADLINE;
    loop {
        match attached.try_next() {
            Some(StreamEvent::Chunk(_)) => break,
            Some(StreamEvent::End(end)) => panic!("attach ended before the snapshot: {end:?}"),
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            None => panic!("terminal attach did not send its initial snapshot"),
        }
    }
    client
        .request(
            "terminal.write",
            json!({"threadId": "live", "terminalId": "term-1", "data": "echo rust-$((40+2))\n"}),
        )
        .recv_blocking()
        .expect("the terminal accepts input");

    let deadline = Instant::now() + STREAM_DEADLINE;
    let mut chunks = 1_usize;
    let mut echoed = false;
    while Instant::now() < deadline && !echoed {
        let Some(event) = attached.try_next() else {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        };
        match event {
            StreamEvent::Chunk(value) => {
                chunks += 1;
                echoed = value.to_string().contains("rust-42");
            }
            StreamEvent::End(end) => panic!("the attach stream ended early: {end:?}"),
        }
    }
    assert!(echoed, "the echoed output never arrived in {chunks} chunks");
    assert!(chunks > 1, "the stream sent one chunk and stopped");
    client
        .request("terminal.close", terminal)
        .recv_blocking()
        .expect("the terminal closes");
}

#[test]
fn an_interrupt_ends_a_live_stream() {
    let server = Server::start("interrupt");
    let client = server.client();
    let mut tasks = client.stream("scheduledTasks.subscribe", json!({}));
    let first = tasks.next_blocking();
    assert!(
        matches!(first, StreamEvent::Chunk(_)),
        "the subscription opened with {first:?}"
    );
    tasks.interrupt();
    let deadline = Instant::now() + STREAM_DEADLINE;
    loop {
        match tasks.next_blocking() {
            StreamEvent::End(end) => {
                assert_eq!(end, Err(RpcError::Interrupted));
                break;
            }
            StreamEvent::Chunk(_) => assert!(
                Instant::now() < deadline,
                "the stream never ended after the interrupt"
            ),
        }
    }
}

#[test]
fn a_call_on_a_closed_connection_answers_instead_of_hanging() {
    let server = Server::start("closed");
    let client = server.client();
    drop(server);
    // The reader notices the socket is gone and ends whatever is waiting on it.
    let deadline = Instant::now() + STREAM_DEADLINE;
    loop {
        let outcome = client
            .request("server.getSettings", json!({}))
            .recv_blocking();
        match outcome {
            Err(RpcError::Closed) => break,
            other => assert!(
                Instant::now() < deadline,
                "the client kept answering after the server stopped: {other:?}"
            ),
        }
    }
}

/// The frames a view reads are plain JSON, so a screen can assert on them.
///
/// `server.getSettings` carries ServerSettings alone. The rows on the general
/// screen are ClientSettings, which the original keeps per device and the Rust
/// server does not store, so that screen uses this call only to find out
/// whether the environment answers at all. These three fields stand for the
/// shape it checks.
#[test]
fn settings_carry_the_server_side_shape_a_screen_reads() {
    let server = Server::start("settings");
    let client = server.client();
    let settings: Value = client
        .request("server.getSettings", json!({}))
        .recv_blocking()
        .expect("the owner session may read settings");
    for field in [
        "addProjectBaseDirectory",
        "branchNamePrefix",
        "newWorktreesStartFromOrigin",
    ] {
        assert!(
            settings.get(field).is_some(),
            "server.getSettings has no {field}: {settings}"
        );
    }
    assert!(
        settings.get("notificationMode").is_none(),
        "notificationMode turned up in ServerSettings; the general screen can read it \
         from the server after all: {settings}"
    );
}
