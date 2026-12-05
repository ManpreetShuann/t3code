//! Opt-in launch diagnostic for the first exchange of the Codex App Server protocol.
//! It does not run a provider turn, read accounts, or register callback handlers.
use std::{io, path::Path, process::Stdio, time::Duration};

use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    time::timeout,
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const EXIT_GRACE: Duration = Duration::from_millis(250);
const MAX_FRAME: usize = 64 * 1024;
const MAX_PRE_INIT_FRAMES: usize = 16;

pub async fn probe(executable: &Path) -> io::Result<()> {
    probe_with_timeout(executable, HANDSHAKE_TIMEOUT).await
}

async fn probe_with_timeout(executable: &Path, deadline: Duration) -> io::Result<()> {
    if !executable.is_absolute() {
        return Err(invalid(
            "Provide an absolute path to a trusted Codex executable.",
        ));
    }
    let executable = executable
        .canonicalize()
        .map_err(|_| invalid("The trusted Codex executable could not be resolved."))?;
    if !executable.is_file() {
        return Err(invalid("The trusted Codex executable must be a file."));
    }

    // Avoid reading live configuration, credentials, or repository state. A
    // trusted binary is still required: changing cwd/environment is not sandboxing.
    let state = tempfile::Builder::new()
        .prefix("t3-codex-probe-")
        .tempdir()
        .map_err(|_| io::Error::other("Could not create disposable probe state."))?;
    let mut command = Command::new(executable);
    command
        .arg("app-server")
        .current_dir(state.path())
        .env_clear()
        .env("HOME", state.path())
        .env("USERPROFILE", state.path())
        .env("XDG_CONFIG_HOME", state.path())
        .env("XDG_DATA_HOME", state.path())
        .env("XDG_CACHE_HOME", state.path())
        .env("APPDATA", state.path())
        .env("LOCALAPPDATA", state.path())
        .env("CODEX_HOME", state.path())
        .env("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "T3 Code")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // No user agent, path, provider errors, or stderr body reaches our logs.
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|_| io::Error::other("Could not start the trusted Codex executable."))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let result = match (stdin, stdout) {
        (Some(stdin), Some(stdout)) => match timeout(deadline, handshake(stdin, stdout)).await {
            Ok(result) => result,
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Codex App Server did not complete the handshake before the deadline.",
            )),
        },
        _ => Err(io::Error::other(
            "The Codex probe did not acquire its pipes.",
        )),
    };

    // The handshake owns both pipes, which close on success, failure or
    // timeout. Reap the process regardless of result; cancellation's fallback
    // is Tokio's kill-on-drop.
    if result.is_ok() {
        match timeout(EXIT_GRACE, child.wait()).await {
            Ok(Ok(status)) if status.success() => return Ok(()),
            Ok(Ok(_)) => return Err(io::Error::other("Codex App Server exited unsuccessfully.")),
            Ok(Err(_)) | Err(_) => {}
        }
    }
    child
        .kill()
        .await
        .map_err(|_| io::Error::other("Could not stop the Codex probe subprocess."))?;
    result
}

async fn handshake(mut stdin: ChildStdin, stdout: ChildStdout) -> io::Result<()> {
    // Match buildCodexInitializeParams in the original Codex provider probe,
    // not the orchestration adapter's optional tool-related extensions.
    send(
        &mut stdin,
        &json!({
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": {
                    "name": "T3 Code",
                    "title": "T3 Code",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": { "experimentalApi": true },
            },
        }),
    )
    .await?;

    let mut reader = BufReader::new(stdout);
    for _ in 0..MAX_PRE_INIT_FRAMES {
        let line = read_frame(&mut reader).await?;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let envelope: Envelope = serde_json::from_slice(&line)
            .map_err(|_| invalid("Codex App Server returned a malformed handshake frame."))?;
        if envelope.method.is_some() {
            if envelope.id.is_some() {
                return Err(invalid(
                    "Codex App Server requested an unsupported callback.",
                ));
            }
            if envelope.result.is_none() && envelope.error.is_none() {
                continue;
            }
            return Err(invalid(
                "Codex App Server returned a malformed notification.",
            ));
        }
        let correct_id = matches!(envelope.id, Some(Value::Number(ref id)) if id.as_u64() == Some(1))
            || matches!(envelope.id, Some(Value::String(ref id)) if id == "1");
        if !correct_id {
            return Err(invalid(
                "Codex App Server returned the wrong handshake request ID.",
            ));
        }
        if envelope.error.is_some() {
            return Err(invalid("Codex App Server rejected initialize."));
        }
        let _: InitializeResult = serde_json::from_value(
            envelope
                .result
                .ok_or_else(|| invalid("Codex App Server did not return an initialize result."))?,
        )
        .map_err(|_| invalid("Codex App Server returned an invalid initialize result."))?;
        send(&mut stdin, &json!({ "method": "initialized" })).await?;
        return Ok(());
    }
    Err(invalid(
        "Too many Codex App Server frames before initialize completed.",
    ))
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default, deserialize_with = "present")]
    id: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    method: Option<String>,
    #[serde(default, deserialize_with = "present")]
    result: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    error: Option<Value>,
}

// A present null field is not the same as omitting it. This matters when
// distinguishing a one-way notification from a callback carrying an ID.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct InitializeResult {
    #[serde(rename = "codexHome")]
    _codex_home: String,
    #[serde(rename = "platformFamily")]
    _platform_family: String,
    #[serde(rename = "platformOs")]
    _platform_os: String,
    #[serde(rename = "userAgent")]
    _user_agent: String,
}

async fn send(writer: &mut (impl AsyncWrite + Unpin), value: &Value) -> io::Result<()> {
    let mut encoded = serde_json::to_vec(value)
        .map_err(|_| invalid("Could not encode the Codex handshake frame."))?;
    encoded.push(b'\n');
    writer
        .write_all(&encoded)
        .await
        .map_err(|_| io::Error::other("Could not write the Codex handshake frame."))
}

async fn read_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    loop {
        let chunk = reader
            .fill_buf()
            .await
            .map_err(|_| io::Error::other("Could not read the Codex handshake frame."))?;
        if chunk.is_empty() {
            return Err(invalid(
                "Codex App Server closed its pipe before it completed the handshake.",
            ));
        }
        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let len = newline.unwrap_or(chunk.len());
        if frame.len() + len > MAX_FRAME {
            return Err(invalid(
                "Codex App Server handshake frame exceeded its size limit.",
            ));
        }
        frame.extend_from_slice(&chunk[..len]);
        reader.consume(len + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(frame);
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_oversized_and_truncated_frames() {
        let max = [b' '; MAX_FRAME];
        let mut oversized = max.to_vec();
        oversized.extend(b"x\n");
        assert_eq!(
            read_frame(&mut BufReader::new(oversized.as_slice()))
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(
            read_frame(&mut BufReader::new(b"{}".as_slice()))
                .await
                .is_err()
        );
        let mut exact = max.to_vec();
        exact.push(b'\n');
        assert_eq!(
            read_frame(&mut BufReader::new(exact.as_slice()))
                .await
                .unwrap()
                .len(),
            MAX_FRAME
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn provider_process_is_stopped_on_timeout() {
        use std::{fs, os::unix::fs::PermissionsExt, time::Instant};

        let mock = tempfile::tempdir().unwrap();
        let executable = mock.path().join("mock-stalled-codex");
        // Replace this shell with sleep, so there is no grandchild to manage.
        fs::write(&executable, "#!/bin/sh\nread -r _\nexec /bin/sleep 20\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let start = Instant::now();
        let result = probe_with_timeout(&executable, Duration::from_millis(250)).await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
