//! Explicit supervisor for the native read-only Event Shell sidebar.
//! Fresh disposable event owner and one trusted desktop child; no provider,
//! existing workspace, or normal desktop profile is admitted.

use std::process::ExitCode;

fn usage() {
    eprintln!(
        "Usage: event_shell_sidebar [--check] <absolute canonical trusted t3-native-desktop executable>"
    );
    eprintln!("Uses one disposable Rust event project. The Linux window needs a working display.");
    eprintln!("--check verifies the same local snapshot without opening a window.");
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
    let (path, check) = match (args.next(), args.next(), args.next()) {
        (Some(flag), None, None) if flag == "--help" => {
            usage();
            return ExitCode::SUCCESS;
        }
        (Some(flag), Some(path), None) if flag == "--check" => (path, true),
        (Some(path), None, None) => (path, false),
        _ => {
            usage();
            return ExitCode::FAILURE;
        }
    };
    let Ok(binary) = supervisor::trusted_binary(&PathBuf::from(path)) else {
        usage();
        return ExitCode::FAILURE;
    };
    if let Err(stage) = supervisor::run(binary, check).await {
        eprintln!("Disposable Event Shell supervisor stopped: {stage}.");
        return ExitCode::FAILURE;
    }
    if check {
        println!("{}", supervisor::CHECK_MESSAGE);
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
    use t3_native_server::auth::{BrowserAuth, routes};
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
    }

    pub(super) async fn run(binary: PathBuf, check: bool) -> Result<()> {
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
            .and_then(BrowserAuth::with_project_rpc_event_shell)
            .map_err(|_| "private event-shell owner")?;
        let project_id = auth
            .event_shell_project_id()
            .ok_or("generated project identity")?;
        let mut handoff = serde_json::to_vec(&Handoff {
            address: &address.to_string(),
            project_id,
            bootstrap: &bootstrap,
        })
        .map_err(|_| "desktop handoff encoding")?;
        drop(bootstrap);

        // No credentials in arguments, inherited environment, or terminal.
        // Only a human-invoked display mode receives the GUI allowlist.
        let mut command = Command::new(binary);
        command
            .arg(if check {
                "--private-event-shell-sidebar-check-stdin"
            } else {
                "--private-event-shell-sidebar-stdin"
            })
            .current_dir(cwd.path())
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(if check { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if !check {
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
        let result = supervise(command, &handoff, check).await;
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

    async fn supervise(mut command: Command, handoff: &[u8], check: bool) -> Result<()> {
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "interrupt control")?;
        let mut terminate = signal(SignalKind::terminate()).map_err(|_| "termination control")?;
        let mut child = command.spawn().map_err(|_| "desktop launch")?;
        let limit = if check { CHECK_LIMIT } else { VIEW_LIMIT };
        let outcome = tokio::select! {
            result = timeout(limit, exchange(&mut child, handoff, check)) => {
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

    async fn exchange(child: &mut Child, handoff: &[u8], check: bool) -> Result<()> {
        let mut stdin = child.stdin.take().ok_or("desktop anonymous stdin")?;
        stdin
            .write_all(handoff)
            .await
            .map_err(|_| "desktop handoff delivery")?;
        drop(stdin);
        if check {
            let stdout = child.stdout.take().ok_or("desktop diagnostic channel")?;
            let mut captured = Vec::new();
            stdout
                .take((CHECK_MESSAGE.len() + 2) as u64)
                .read_to_end(&mut captured)
                .await
                .map_err(|_| "desktop diagnostic output")?;
            // Never relay raw child output; only emit the known fixed line.
            if captured.strip_suffix(b"\n") != Some(CHECK_MESSAGE.as_bytes()) {
                return Err("desktop did not confirm its authorized snapshot");
            }
        }
        let status = child.wait().await.map_err(|_| "desktop wait")?;
        if !status.success() {
            return Err("desktop exited unsuccessfully");
        }
        Ok(())
    }
}
