//! One-shot ACP diagnosis against an explicitly trusted local executable.
//! Isolating startup state and environment is not a security sandbox.
use std::{io, path::Path, process::Stdio, time::Duration};

use serde::Serialize;
use t3_native_server::acp_transport::{
    AcpTransport, AgentMetadata, ClientInfo, FIRST_TYPED_REQUEST_ID, ProtocolGeneration, RequestId,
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

/// Redacted evidence from an explicit probe that reached `session/new` and
/// then reaped its child. It is not installation or provider-readiness proof.
#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupProbeSummary {
    #[serde(flatten)]
    metadata: StartupMetadata,
    completed_stage: CompletedStage,
    process_exit: ProcessExit,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct StartupMetadata {
    generation: &'static str,
    protocol_version: u16,
    advertised_session_capabilities: AdvertisedSessionCapabilities,
}

impl From<&AgentMetadata> for StartupMetadata {
    fn from(metadata: &AgentMetadata) -> Self {
        let caps = &metadata.capabilities;
        Self {
            // A v1-shaped response can legitimately report version 2.
            generation: match metadata.generation {
                ProtocolGeneration::V1 => "v1",
                ProtocolGeneration::V2 => "v2",
            },
            protocol_version: metadata.protocol_version,
            advertised_session_capabilities: AdvertisedSessionCapabilities {
                load: caps.load_session,
                list: caps.session_list,
                resume: caps.session_resume,
                close: caps.session_close,
            },
        }
    }
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct AdvertisedSessionCapabilities {
    load: bool,
    list: bool,
    resume: bool,
    close: bool,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CompletedStage {
    SessionNew,
}

/// Reports OS child cleanup; it makes no claim that session/close was sent.
#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ProcessExit {
    ExitedSuccessfully,
    KilledAndReaped,
}

#[derive(Debug, Eq, PartialEq)]
enum ProbeOutcome {
    Startup(StartupMetadata),
    #[cfg(all(test, target_os = "linux"))]
    TextFixture {
        chunks: Vec<(String, Option<String>)>,
        stop: PromptStopReason,
    },
}

pub async fn probe(executable: &Path) -> io::Result<StartupProbeSummary> {
    let (outcome, process_exit) =
        probe_with_timeout(executable, PROBE_TIMEOUT, ProbeMode::Startup).await?;
    match outcome {
        ProbeOutcome::Startup(metadata) => Ok(StartupProbeSummary {
            metadata,
            completed_stage: CompletedStage::SessionNew,
            process_exit,
        }),
        #[cfg(all(test, target_os = "linux"))]
        ProbeOutcome::TextFixture { .. } => Err(io::Error::other(
            "ACP startup probe returned a test-only outcome.",
        )),
    }
}

async fn probe_with_timeout(
    executable: &Path,
    deadline: Duration,
    mode: ProbeMode,
) -> io::Result<(ProbeOutcome, ProcessExit)> {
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
                let metadata = transport.initialize(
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
                        Ok(ProbeOutcome::Startup(StartupMetadata::from(&metadata)))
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
            Ok(Ok(status)) if status.success() => {
                return result.map(|outcome| (outcome, ProcessExit::ExitedSuccessfully));
            }
            Ok(Ok(_)) => return Err(io::Error::other("ACP agent exited unsuccessfully.")),
            Ok(Err(_)) | Err(_) => {}
        }
    }
    child
        .kill()
        .await
        .map_err(|_| io::Error::other("Could not stop and reap the ACP probe subprocess."))?;
    result.map(|outcome| (outcome, ProcessExit::KilledAndReaped))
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

#[cfg(test)]
mod summary_tests {
    use super::*;
    use serde_json::{json, to_value};
    use t3_native_server::acp_transport::AgentCapabilities;

    #[test]
    fn projects_only_negotiated_shape_version_and_whitelisted_advertised_booleans() {
        let metadata = AgentMetadata {
            generation: ProtocolGeneration::V1,
            protocol_version: 2,
            info: Some(ClientInfo {
                name: "untrusted provider name".into(),
                title: Some("/private/path/credential".into()),
                version: "untrusted version string".into(),
            }),
            capabilities: AgentCapabilities {
                load_session: true,
                session_resume: true,
                image: true,
                mcp_http: true,
                providers: true,
                ..AgentCapabilities::default()
            },
        };
        let summary = StartupProbeSummary {
            metadata: StartupMetadata::from(&metadata),
            completed_stage: CompletedStage::SessionNew,
            process_exit: ProcessExit::ExitedSuccessfully,
        };
        assert_eq!(
            to_value(&summary).unwrap(),
            json!({
                "generation":"v1", "protocolVersion":2, "completedStage":"session_new",
                "processExit":"exited_successfully",
                "advertisedSessionCapabilities":{"load":true,"list":false,"resume":true,"close":false},
            })
        );
        let debug = format!("{summary:?}");
        assert!(!debug.contains("untrusted"));
        assert!(!debug.contains("/private/path"));
    }

    #[test]
    fn clean_protocol_startup_remains_distinct_from_child_cleanup_and_advertised_close() {
        let metadata = AgentMetadata {
            generation: ProtocolGeneration::V2,
            protocol_version: 2,
            info: None,
            capabilities: AgentCapabilities {
                session_list: true,
                session_close: true,
                ..AgentCapabilities::default()
            },
        };
        let summary = StartupProbeSummary {
            metadata: StartupMetadata::from(&metadata),
            completed_stage: CompletedStage::SessionNew,
            process_exit: ProcessExit::KilledAndReaped,
        };
        assert_eq!(
            to_value(summary).unwrap(),
            json!({
                "generation":"v2", "protocolVersion":2, "completedStage":"session_new",
                "processExit":"killed_and_reaped",
                "advertisedSessionCapabilities":{"load":false,"list":true,"resume":false,"close":true},
            })
        );
    }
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

            let (actual, _) =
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
