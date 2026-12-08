//! Explicit supervisor for the native read-only Event Shell sidebar.
//! Fresh disposable event owner and one trusted desktop child; no provider,
//! existing workspace, or normal desktop profile is admitted.

use std::process::ExitCode;

fn usage() {
    eprintln!(
        "Usage: event_shell_sidebar [--check | --check-delta] <absolute canonical trusted t3-native-desktop executable>"
    );
    eprintln!("Uses one disposable Rust event project. The Linux window needs a working display.");
    eprintln!("--check verifies the same local snapshot without opening a window.");
    eprintln!("--check-delta verifies one committed synthetic live update without a window.");
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    if matches!((args.next(), args.next()), (Some(flag), None) if flag == "--help") {
        usage();
        return ExitCode::SUCCESS;
    }
    eprintln!("The disposable Event Shell supervisor needs Linux x86_64 or aarch64.");
    ExitCode::FAILURE
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    use std::path::PathBuf;

    let mut args = std::env::args_os().skip(1);
    let (path, mode) = match (args.next(), args.next(), args.next()) {
        (Some(flag), None, None) if flag == "--help" => {
            usage();
            return ExitCode::SUCCESS;
        }
        (Some(flag), Some(path), None) if flag == "--check" => (path, supervisor::Mode::Check),
        (Some(flag), Some(path), None) if flag == "--check-delta" => {
            (path, supervisor::Mode::DeltaCheck)
        }
        (Some(path), None, None) => (path, supervisor::Mode::Window),
        _ => {
            usage();
            return ExitCode::FAILURE;
        }
    };
    let Ok(binary) = supervisor::trusted_binary(&PathBuf::from(path)) else {
        usage();
        return ExitCode::FAILURE;
    };
    if let Err(stage) = supervisor::run(binary, mode).await {
        eprintln!("Disposable Event Shell supervisor stopped: {stage}.");
        return ExitCode::FAILURE;
    }
    match mode {
        supervisor::Mode::Window => {}
        supervisor::Mode::Check => println!("{}", supervisor::CHECK_MESSAGE),
        supervisor::Mode::DeltaCheck => println!("{}", supervisor::DELTA_MESSAGE),
    }
    ExitCode::SUCCESS
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod supervisor {
    use std::{
        net::Ipv4Addr,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        process::Stdio,
        time::Duration,
    };

    use serde::Serialize;
    use t3_native_server::auth::{BrowserAuth, EventShellDeltaFixture, routes};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        process::{Child, Command},
        signal::unix::{SignalKind, signal},
        sync::oneshot,
        time::timeout,
    };
    use uuid::Uuid;

    type Result<T> = std::result::Result<T, &'static str>;
    const VIEW_LIMIT: Duration = Duration::from_secs(120);
    const CHECK_LIMIT: Duration = Duration::from_secs(15);
    const CLEANUP_LIMIT: Duration = Duration::from_secs(3);
    const DELTA_LIMIT: Duration = Duration::from_secs(20);
    const SYNCHRONIZED_MESSAGE: &str = "Native event-shell sidebar synchronized.";
    pub(super) const DELTA_MESSAGE: &str =
        "Native event-shell sidebar verified a committed Rust delta.";

    #[derive(Clone, Copy)]
    pub(super) enum Mode {
        Window,
        Check,
        DeltaCheck,
    }

    impl Mode {
        const fn desktop_arg(self) -> &'static str {
            match self {
                Self::Window => "--private-event-shell-sidebar-stdin",
                Self::Check => "--private-event-shell-sidebar-check-stdin",
                Self::DeltaCheck => "--private-event-shell-sidebar-delta-check-stdin",
            }
        }

        const fn timeout(self) -> Duration {
            match self {
                Self::Window => VIEW_LIMIT,
                Self::Check => CHECK_LIMIT,
                Self::DeltaCheck => DELTA_LIMIT,
            }
        }

        const fn headless(self) -> bool {
            !matches!(self, Self::Window)
        }
    }
    pub(super) const CHECK_MESSAGE: &str =
        "Native event-shell sidebar read its authorized Rust snapshot.";

    pub(super) fn trusted_binary(path: &Path) -> Result<PathBuf> {
        if !path.is_absolute()
            || path
                .file_name()
                .is_none_or(|name| name != "t3-native-desktop")
        {
            return Err("expected the explicit trusted desktop executable");
        }
        let canonical = path
            .canonicalize()
            .map_err(|_| "desktop executable unavailable")?;
        let meta = canonical
            .metadata()
            .map_err(|_| "desktop executable unavailable")?;
        let mode = meta.permissions().mode();
        if path.as_os_str() != canonical.as_os_str()
            || !meta.is_file()
            || mode & 0o111 == 0
            || mode & 0o6000 != 0
        {
            return Err("expected a canonical unprivileged desktop executable");
        }
        Ok(canonical)
    }

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Handoff<'a> {
        address: &'a str,
        project_id: &'a str,
        bootstrap: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        expected_thread_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        expected_thread_title: Option<&'a str>,
    }

    pub(super) async fn run(binary: PathBuf, mode: Mode) -> Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "loopback listener")?;
        let address = listener.local_addr().map_err(|_| "loopback address")?;
        let cwd = tempfile::tempdir().map_err(|_| "desktop scratch directory")?;
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|_| "bootstrap generation")?;
        let bootstrap = hex::encode(random);
        random.fill(0);
        let auth = BrowserAuth::new(address, Uuid::new_v4(), Some(&bootstrap))
            .map_err(|_| "private event-shell owner")?;
        let (auth, delta) = match mode {
            Mode::DeltaCheck => {
                let (auth, author) = auth
                    .with_private_event_shell_delta_test()
                    .map_err(|_| "private event-shell delta fixture")?;
                (auth, Some(author))
            }
            Mode::Window | Mode::Check => (
                auth.with_private_event_shell_viewer()
                    .map_err(|_| "private event-shell owner")?,
                None,
            ),
        };
        let project_id = auth
            .event_shell_project_id()
            .ok_or("generated project identity")?;
        let mut handoff = serde_json::to_vec(&Handoff {
            address: &address.to_string(),
            project_id,
            bootstrap: &bootstrap,
            expected_thread_id: delta.as_ref().map(EventShellDeltaFixture::thread_id),
            expected_thread_title: delta.as_ref().map(EventShellDeltaFixture::title),
        })
        .map_err(|_| "desktop handoff encoding")?;
        drop(bootstrap);

        // No credentials in arguments, inherited environment, or terminal.
        // Only a human-invoked display mode receives the GUI allowlist.
        let mut command = Command::new(binary);
        command
            .arg(mode.desktop_arg())
            .current_dir(cwd.path())
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(if mode.headless() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if !mode.headless() {
            for key in [
                "DISPLAY",
                "WAYLAND_DISPLAY",
                "XDG_RUNTIME_DIR",
                "XAUTHORITY",
            ] {
                if let Some(value) = std::env::var_os(key) {
                    command.env(key, value);
                }
            }
        }

        let (shutdown, stop) = oneshot::channel::<()>();
        let mut server = tokio::spawn(async move {
            axum::serve(listener, routes(auth))
                .with_graceful_shutdown(async {
                    let _ = stop.await;
                })
                .await
        });
        let result = supervise(command, &handoff, mode, delta).await;
        handoff.fill(0);
        let _ = shutdown.send(());
        let stopped = match timeout(CLEANUP_LIMIT, &mut server).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(_) => Err("loopback listener did not shut down cleanly"),
            Err(_) => {
                server.abort();
                let _ = server.await;
                Err("loopback shutdown deadline")
            }
        };
        result.and(stopped)
    }

    async fn supervise(
        mut command: Command,
        handoff: &[u8],
        mode: Mode,
        delta: Option<EventShellDeltaFixture>,
    ) -> Result<()> {
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "interrupt control")?;
        let mut terminate = signal(SignalKind::terminate()).map_err(|_| "termination control")?;
        let mut child = command.spawn().map_err(|_| "desktop launch")?;
        let outcome = tokio::select! {
            result = timeout(mode.timeout(), exchange(&mut child, handoff, mode, delta)) => {
                result.unwrap_or(Err("desktop deadline"))
            }
            _ = interrupt.recv() => Err("interrupted"),
            _ = terminate.recv() => Err("terminated"),
        };
        if outcome.is_ok() {
            return Ok(());
        }

        // This is solely the child the supervisor just launched. On timeout,
        // signal or protocol error, close it and explicitly reap it.
        let _ = child.start_kill();
        timeout(CLEANUP_LIMIT, child.wait())
            .await
            .map_err(|_| "desktop reap deadline")?
            .map_err(|_| "desktop reap")?;
        outcome
    }

    async fn exchange(
        child: &mut Child,
        handoff: &[u8],
        mode: Mode,
        delta: Option<EventShellDeltaFixture>,
    ) -> Result<()> {
        let mut stdin = child.stdin.take().ok_or("desktop anonymous stdin")?;
        stdin
            .write_all(handoff)
            .await
            .map_err(|_| "desktop handoff delivery")?;
        drop(stdin);
        match (mode, delta) {
            (Mode::Window, None) => {}
            (Mode::Check, None) => {
                let stdout = child.stdout.take().ok_or("desktop diagnostic channel")?;
                require_final_receipt(stdout, CHECK_MESSAGE)
                    .await
                    .map_err(|_| "desktop did not confirm its authorized snapshot")?;
            }
            (Mode::DeltaCheck, Some(author)) => {
                let mut stdout = child.stdout.take().ok_or("desktop diagnostic channel")?;
                let mut synchronized = [0_u8; SYNCHRONIZED_MESSAGE.len() + 1];
                stdout
                    .read_exact(&mut synchronized)
                    .await
                    .map_err(|_| "desktop synchronization receipt")?;
                if synchronized.strip_suffix(b"\n") != Some(SYNCHRONIZED_MESSAGE.as_bytes()) {
                    return Err("desktop did not synchronize with the disposable event shell");
                }
                // Only the supervisor owns this one-shot author. It becomes
                // usable here, after the child has confirmed its read-only
                // baseline; no HTTP/browser/child action can issue the write.
                let sequence = tokio::task::spawn_blocking(move || author.commit())
                    .await
                    .map_err(|_| "synthetic delta commit")?
                    .map_err(|_| "synthetic delta commit")?;
                if sequence == 0 {
                    return Err("synthetic delta commit did not advance");
                }
                require_final_receipt(stdout, DELTA_MESSAGE)
                    .await
                    .map_err(|_| "desktop did not verify the committed synthetic delta")?;
            }
            _ => return Err("unexpected desktop diagnostic mode"),
        }
        let status = child.wait().await.map_err(|_| "desktop wait")?;
        if !status.success() {
            return Err("desktop exited unsuccessfully");
        }
        Ok(())
    }

    async fn require_final_receipt(
        stdout: impl tokio::io::AsyncRead + Unpin,
        expected: &'static str,
    ) -> Result<()> {
        let mut captured = Vec::with_capacity(expected.len() + 2);
        stdout
            .take((expected.len() + 2) as u64)
            .read_to_end(&mut captured)
            .await
            .map_err(|_| "desktop diagnostic output")?;
        // Never relay raw child output; any additional bytes fail closed.
        if captured.strip_suffix(b"\n") != Some(expected.as_bytes()) {
            return Err("unexpected desktop diagnostic receipt");
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn legacy_handoff_never_includes_delta_expectations() {
            let value = serde_json::to_value(Handoff {
                address: "127.0.0.1:3001",
                project_id: "generated-project",
                bootstrap: "opaque",
                expected_thread_id: None,
                expected_thread_title: None,
            })
            .unwrap();
            assert_eq!(
                value,
                serde_json::json!({
                    "address":"127.0.0.1:3001","projectId":"generated-project","bootstrap":"opaque"
                })
            );
            assert_eq!(
                Mode::DeltaCheck.desktop_arg(),
                "--private-event-shell-sidebar-delta-check-stdin"
            );
        }

        #[tokio::test]
        async fn requires_exact_final_receipt_and_eof() {
            let clean = format!("{DELTA_MESSAGE}\n");
            let extra = format!("{DELTA_MESSAGE}\nunexpected");
            assert!(
                require_final_receipt(clean.as_bytes(), DELTA_MESSAGE)
                    .await
                    .is_ok()
            );
            assert!(
                require_final_receipt(extra.as_bytes(), DELTA_MESSAGE)
                    .await
                    .is_err()
            );
            assert!(
                require_final_receipt(DELTA_MESSAGE.as_bytes(), DELTA_MESSAGE)
                    .await
                    .is_err()
            );
        }
    }
}
