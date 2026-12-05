//! One-shot ACP diagnosis against an explicitly trusted local executable.
//! Isolating startup state and environment is not a security sandbox.
use std::{io, path::Path, process::Stdio, time::Duration};

use t3_native_server::acp_transport::{
    AcpTransport, ClientInfo, FIRST_TYPED_REQUEST_ID, RequestId,
};
use tokio::{io::BufReader, process::Command, time::timeout};

#[cfg(all(test, target_os = "linux"))]
use t3_native_server::acp_transport::PromptStopReason;

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const EXIT_GRACE: Duration = Duration::from_millis(250);

enum ProbeMode {
    Startup,
    // Compiled only into Linux tests. No prompt path in the shipped binary.
    #[cfg(all(test, target_os = "linux"))]
    TextFixture,
}

#[derive(Debug, Eq, PartialEq)]
enum ProbeOutcome {
    Startup,
    #[cfg(all(test, target_os = "linux"))]
    TextFixture {
        chunks: Vec<(String, Option<String>)>,
        stop: PromptStopReason,
    },
}

pub async fn probe(executable: &Path) -> io::Result<()> {
    probe_with_timeout(executable, PROBE_TIMEOUT, ProbeMode::Startup)
        .await
        .map(|_| ())
}

async fn probe_with_timeout(
    executable: &Path,
    deadline: Duration,
    mode: ProbeMode,
) -> io::Result<ProbeOutcome> {
    if !executable.is_absolute() {
        return Err(invalid(
            "Provide an absolute path to a trusted ACP executable.",
        ));
    }
    let executable = executable
        .canonicalize()
        .map_err(|_| invalid("The trusted ACP executable could not be resolved."))?;
    if !executable.is_file() || !native_command(&executable) {
        return Err(invalid(
            "The trusted ACP executable must be an executable file (a native .exe on Windows).",
        ));
    }

    let scratch = tempfile::Builder::new()
        .prefix("t3-acp-probe-")
        .tempdir()
        .map_err(|_| io::Error::other("Could not create disposable ACP probe state."))?;
    let directory = scratch
        .path()
        .canonicalize()
        .map_err(|_| io::Error::other("Could not resolve disposable ACP probe state."))?;
    let cwd = directory.to_str().ok_or_else(|| {
        invalid("Disposable ACP probe state could not be represented on the wire.")
    })?;

    let mut command = Command::new(executable);
    command
        .current_dir(&directory)
        .env_clear()
        .env("HOME", &directory)
        .env("USERPROFILE", &directory)
        .env("XDG_CONFIG_HOME", &directory)
        .env("XDG_DATA_HOME", &directory)
        .env("XDG_CACHE_HOME", &directory)
        .env("XDG_STATE_HOME", &directory)
        .env("APPDATA", &directory)
        .env("LOCALAPPDATA", &directory)
        .env("TMPDIR", &directory)
        .env("TMP", &directory)
        .env("TEMP", &directory)
        .env("CODEX_HOME", &directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Discard rather than buffer any provider output unrelated to protocol.
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|_| io::Error::other("Could not start the trusted ACP executable."))?;
    let result = match (child.stdin.take(), child.stdout.take()) {
        (Some(stdin), Some(stdout)) => {
            timeout(deadline, async {
                let mut transport = AcpTransport::new(BufReader::new(stdout), stdin);
                transport.initialize(
                    RequestId::Number(FIRST_TYPED_REQUEST_ID.into()),
                    &ClientInfo {
                        name: "t3-code".into(),
                        version: env!("CARGO_PKG_VERSION").into(),
                        title: Some("T3 Code".into()),
                    },
                ).await.map_err(io::Error::other)?;
                let session = transport
                    .new_session(RequestId::Number((FIRST_TYPED_REQUEST_ID + 1).into()), cwd)
                    .await
                    .map_err(io::Error::other)?;
                match mode {
                    ProbeMode::Startup => {
                        drop(session);
                        Ok(ProbeOutcome::Startup)
                    }
                    #[cfg(all(test, target_os = "linux"))]
                    ProbeMode::TextFixture => {
                        let mut chunks = Vec::new();
                        let stop = transport
                            .prompt_text(
                                RequestId::Number((FIRST_TYPED_REQUEST_ID + 2).into()),
                                &session.session_id,
                                "Fixture text, not a live prompt.",
                                |text, message_id| {
                                    chunks.push((text.to_owned(), message_id.map(str::to_owned)));
                                },
                            )
                            .await
                            .map_err(io::Error::other)?;
                        Ok(ProbeOutcome::TextFixture { chunks, stop })
                    }
                }
            }).await.unwrap_or_else(|_| Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "ACP agent did not complete initialization and session creation before the deadline.",
            )))
        }
        _ => Err(io::Error::other("The ACP probe did not acquire its pipes.")),
    };

    // Taking the pipes into the exchange ensures EOF before the exit grace,
    // and discards partial protocol on failure. Child::kill kills and waits.
    if result.is_ok() {
        match timeout(EXIT_GRACE, child.wait()).await {
            Ok(Ok(status)) if status.success() => return result,
            Ok(Ok(_)) => return Err(io::Error::other("ACP agent exited unsuccessfully.")),
            Ok(Err(_)) | Err(_) => {}
        }
    }
    child
        .kill()
        .await
        .map_err(|_| io::Error::other("Could not stop and reap the ACP probe subprocess."))?;
    result
}

fn native_command(path: &Path) -> bool {
    // std::process can start batch files via cmd.exe on Windows. This probe
    // accepts only .exe there to avoid implicit shell invocation.
    !cfg!(windows)
        || path
            .extension()
            .is_some_and(|value| value.eq_ignore_ascii_case("exe"))
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn scripted_agent(version: u8) -> String {
        include_str!("../fixtures/acp-probe-text-peer.py")
            .replace("1  # FIXTURE_VERSION", &version.to_string())
    }

    #[tokio::test]
    async fn verifies_text_turn_over_a_disposable_child_in_both_protocol_generations() {
        for version in [1, 2] {
            let fixture_dir = tempfile::tempdir().unwrap();
            let executable = fixture_dir.path().join("fixture-agent");
            fs::write(&executable, scripted_agent(version)).unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();

            let actual =
                probe_with_timeout(&executable, Duration::from_secs(4), ProbeMode::TextFixture)
                    .await
                    .unwrap();
            let message_id = (version == 2).then(|| "message-1".to_owned());
            assert_eq!(
                actual,
                ProbeOutcome::TextFixture {
                    chunks: vec![
                        ("one ".to_owned(), message_id.clone()),
                        ("two ✓".to_owned(), message_id)
                    ],
                    stop: PromptStopReason::EndTurn,
                }
            );

            // The mock records actual cwd and PID in its own temporary
            // directory. The process runner must remove the probe directory.
            let receipts = fs::read_to_string(fixture_dir.path().join("receipt")).unwrap();
            let (cwd, pid) = receipts.split_once('\n').unwrap();
            assert!(
                !Path::new(cwd).exists(),
                "probe scratch directory was not removed"
            );
            assert!(
                !Path::new("/proc").join(pid).exists(),
                "child was not reaped"
            );
        }
    }

    #[tokio::test]
    async fn stalled_mock_is_killed_and_reaped_after_deadline() {
        let test = tempfile::tempdir().unwrap();
        let executable = test.path().join("stalled");
        fs::write(
            &executable,
            "#!/usr/bin/python3\nimport pathlib, os, time\npathlib.Path(__file__).with_name('pid').write_text(str(os.getpid()))\ntime.sleep(20)\n",
        ).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let result =
            probe_with_timeout(&executable, Duration::from_millis(750), ProbeMode::Startup).await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        let pid = fs::read_to_string(test.path().join("pid")).unwrap();
        assert!(
            !Path::new("/proc").join(pid).exists(),
            "stalled child was not reaped"
        );
    }
}
