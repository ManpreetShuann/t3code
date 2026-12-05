//! Opt-in launch diagnostic for the first exchange of the Codex App Server protocol.
//! It does not run a provider turn, read accounts, or register callback handlers.
use std::{io, path::Path, process::Stdio, time::Duration};

use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream},
    process::Command,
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
        (Some(mut stdin), Some(stdout)) => {
            match timeout(deadline, handshake(&mut stdin, &mut BufReader::new(stdout))).await {
                Ok(result) => result,
                Err(_) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Codex App Server did not complete the handshake before the deadline.",
                )),
            }
        }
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

async fn handshake(
    stdin: &mut (impl AsyncWrite + Unpin),
    reader: &mut (impl AsyncBufRead + Unpin),
) -> io::Result<()> {
    // Match buildCodexInitializeParams in the original Codex provider probe,
    // not the orchestration adapter's optional tool-related extensions.
    send(
        stdin,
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

    for _ in 0..MAX_PRE_INIT_FRAMES {
        let line = read_frame(reader).await?;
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
        send(stdin, &json!({ "method": "initialized" })).await?;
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
    params: Option<Value>,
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

// The mock uses no executable, external state, or user input. The real
// handshake diagnostic above cannot enter this turn lifecycle.
const MOCK_THREAD: &str = "fixture-thread";
const MOCK_TURN: &str = "fixture-turn";
const MOCK_ITEM: &str = "fixture-item";
const MOCK_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_TURN_FRAMES: usize = 64;
const MAX_REPLY: usize = 16 * 1024;
const INTERRUPT_ID: u64 = 4;

pub async fn probe_mock_turn() -> io::Result<usize> {
    let (text, count) = mock_roundtrip(MockResponse::Complete).await?;
    if text != "Synthetic reply." || count != 2 {
        return Err(invalid("The synthetic reply did not match its fixture."));
    }
    Ok(count)
}

pub async fn probe_mock_interrupt() -> io::Result<usize> {
    let (partial, count) =
        mock_roundtrip(MockResponse::Interrupt(InterruptScenario::Acknowledged)).await?;
    if partial != "Synthetic" || count != 1 {
        return Err(invalid(
            "The interrupted synthetic reply did not match its fixture.",
        ));
    }
    Ok(count)
}

async fn mock_roundtrip(scenario: MockResponse) -> io::Result<(String, usize)> {
    let (client, peer) = tokio::io::duplex(8192);
    let (result, ()) = timeout(MOCK_TIMEOUT, async {
        tokio::try_join!(
            run_mock_client(client, matches!(scenario, MockResponse::Interrupt(_))),
            mock_peer(peer, scenario)
        )
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Synthetic turn did not complete."))??;
    Ok(result)
}

async fn next_envelope(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Envelope> {
    let frame = read_frame(reader).await?;
    serde_json::from_slice(&frame)
        .map_err(|_| invalid("The synthetic peer returned an invalid RPC frame."))
}

async fn read_response(reader: &mut (impl AsyncBufRead + Unpin), id: u64) -> io::Result<Value> {
    let envelope = next_envelope(reader).await?;
    if envelope.method.is_some()
        || envelope.id != Some(json!(id))
        || envelope.error.is_some()
        || envelope.params.is_some()
    {
        return Err(invalid(
            "The synthetic peer returned an unexpected RPC response.",
        ));
    }
    envelope
        .result
        .filter(Value::is_object)
        .ok_or_else(|| invalid("The synthetic peer returned an invalid RPC result."))
}

async fn run_mock_client(stream: DuplexStream, interrupt: bool) -> io::Result<(String, usize)> {
    let (read, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read);
    handshake(&mut write, &mut read).await?;
    send(
        &mut write,
        &json!({
            "id":2,"method":"thread/start",
            "params":{"approvalPolicy":"never","ephemeral":true,"sandbox":"read-only"},
        }),
    )
    .await?;
    let response = read_response(&mut read, 2).await?;
    let thread = response["thread"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("The synthetic thread result did not include a thread ID."))?;
    if response["thread"]["ephemeral"] != true {
        return Err(invalid(
            "The synthetic peer returned a non-ephemeral thread.",
        ));
    }
    send(
        &mut write,
        &json!({
            "id":3,"method":"turn/start",
            "params":{
                "threadId":thread, "input":[{"type":"text","text":"A synthetic turn"}],
                "approvalPolicy":"never","sandboxPolicy":{"type":"readOnly","networkAccess":false},
            },
        }),
    )
    .await?;
    let response = read_response(&mut read, 3).await?;
    let turn = response["turn"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("The synthetic turn result did not include a turn ID."))?;
    if response["turn"]["status"] != "inProgress" {
        return Err(invalid("The synthetic peer did not start the turn."));
    }
    read_turn(&mut read, &mut write, thread, turn, interrupt).await
}

async fn read_turn(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    thread: &str,
    turn: &str,
    interrupt: bool,
) -> io::Result<(String, usize)> {
    let mut reply = String::new();
    let mut item_id: Option<String> = None;
    let mut deltas = 0;
    let mut started = false;
    let mut interrupt_sent = false;
    let mut interrupt_acknowledged = false;
    let mut interrupted = false;
    for _ in 0..MAX_TURN_FRAMES {
        let envelope = next_envelope(read).await?;
        if interrupt_sent
            && envelope.id == Some(json!(INTERRUPT_ID))
            && envelope.method.is_none()
            && envelope.params.is_none()
            && envelope.error.is_none()
            && envelope.result.as_ref().is_some_and(Value::is_object)
        {
            if interrupt_acknowledged {
                return Err(invalid(
                    "The synthetic peer acknowledged the interruption twice.",
                ));
            }
            interrupt_acknowledged = true;
            if interrupted {
                return Ok((reply, deltas));
            }
            continue;
        }
        if envelope.id.is_some() || envelope.result.is_some() || envelope.error.is_some() {
            return Err(invalid(
                "The synthetic turn received an unsupported callback or response.",
            ));
        }
        let params = envelope
            .params
            .ok_or_else(|| invalid("The synthetic event did not include parameters."))?;
        if params["threadId"] != thread {
            return Err(invalid(
                "The synthetic event belonged to a different thread.",
            ));
        }
        match envelope.method.as_deref() {
            Some("turn/started")
                if !started
                    && params["turn"]["id"] == turn
                    && params["turn"]["status"] == "inProgress" =>
            {
                started = true;
            }
            Some("item/agentMessage/delta")
                if started && !interrupted && params["turnId"] == turn =>
            {
                let item = params["itemId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("The synthetic delta did not include an item ID."))?;
                let delta = params["delta"]
                    .as_str()
                    .ok_or_else(|| invalid("The synthetic delta did not include text."))?;
                if item_id.as_deref().is_some_and(|previous| previous != item)
                    || reply.len() + delta.len() > MAX_REPLY
                {
                    return Err(invalid(
                        "The synthetic reply used an unexpected item or exceeded its size limit.",
                    ));
                }
                if item_id.is_none() {
                    item_id = Some(item.to_owned());
                }
                reply.push_str(delta);
                deltas += 1;
                if interrupt && !interrupt_sent {
                    send(write, &interrupt_request(thread, turn)).await?;
                    interrupt_sent = true;
                }
            }
            Some("turn/completed") if started && params["turn"]["id"] == turn => {
                let completed = &params["turn"];
                if interrupt {
                    if !interrupt_sent
                        || interrupted
                        || completed["status"] != "interrupted"
                        || !completed["items"].is_array()
                    {
                        return Err(invalid(
                            "The synthetic peer did not report a correlated interrupted turn.",
                        ));
                    }
                    interrupted = true;
                    if interrupt_acknowledged {
                        return Ok((reply, deltas));
                    }
                    continue;
                }
                if completed["status"] != "completed" {
                    return Err(invalid(
                        "The synthetic peer reported an unsuccessful terminal status.",
                    ));
                }
                let id = item_id
                    .as_deref()
                    .ok_or_else(|| invalid("The synthetic completed turn had no deltas."))?;
                let valid = completed["items"].as_array().is_some_and(|items| {
                    items.len() == 1
                        && items[0]["type"] == "agentMessage"
                        && items[0]["id"] == id
                        && items[0]["text"] == reply
                });
                if !valid {
                    return Err(invalid(
                        "The synthetic terminal reply did not match the streamed deltas.",
                    ));
                }
                return Ok((reply, deltas));
            }
            _ => {
                return Err(invalid(
                    "The synthetic turn received an unsupported or out-of-order notification.",
                ));
            }
        }
    }
    Err(invalid("The synthetic turn exceeded its frame limit."))
}

#[derive(Clone, Copy)]
enum MockResponse {
    Complete,
    Interrupt(InterruptScenario),
    #[cfg(test)]
    Callback,
    #[cfg(test)]
    WrongTurn,
    #[cfg(test)]
    Failed,
}

#[derive(Clone, Copy)]
enum InterruptScenario {
    Acknowledged,
    #[cfg(test)]
    TerminalFirst,
    #[cfg(test)]
    WrongRequestId,
    #[cfg(test)]
    WrongTerminalTurn,
    #[cfg(test)]
    CompletedInstead,
    #[cfg(test)]
    MissingResponse,
}

fn interrupt_request(thread: &str, turn: &str) -> Value {
    json!({"id": INTERRUPT_ID, "method": "turn/interrupt", "params": {"threadId": thread, "turnId": turn}})
}

async fn mock_interrupt_peer(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    scenario: InterruptScenario,
) -> io::Result<()> {
    send(
        write,
        &json!({"method":"item/agentMessage/delta","params":{
            "threadId":MOCK_THREAD,"turnId":MOCK_TURN,"itemId":MOCK_ITEM,"delta":"Synthetic",
        }}),
    )
    .await?;
    let request: Value = serde_json::from_slice(&read_frame(read).await?)
        .map_err(|_| invalid("The synthetic client sent an invalid interrupt RPC frame."))?;
    if request
        != json!({"id":4,"method":"turn/interrupt","params":{
            "threadId":MOCK_THREAD,"turnId":MOCK_TURN,
        }})
    {
        return Err(invalid(
            "The synthetic client did not request the expected interruption.",
        ));
    }

    let (ack, turn, status, terminal_first) = match scenario {
        InterruptScenario::Acknowledged => (Some(INTERRUPT_ID), MOCK_TURN, "interrupted", false),
        #[cfg(test)]
        InterruptScenario::TerminalFirst => (Some(INTERRUPT_ID), MOCK_TURN, "interrupted", true),
        #[cfg(test)]
        InterruptScenario::WrongRequestId => {
            (Some(INTERRUPT_ID + 1), MOCK_TURN, "interrupted", false)
        }
        #[cfg(test)]
        InterruptScenario::WrongTerminalTurn => {
            (Some(INTERRUPT_ID), "other-turn", "interrupted", false)
        }
        #[cfg(test)]
        InterruptScenario::CompletedInstead => (Some(INTERRUPT_ID), MOCK_TURN, "completed", false),
        #[cfg(test)]
        InterruptScenario::MissingResponse => (None, MOCK_TURN, "interrupted", true),
    };
    if !terminal_first && let Some(id) = ack {
        send(write, &json!({"id":id,"result":{}})).await?;
    }
    send(
        write,
        &json!({"method":"turn/completed","params":{"threadId":MOCK_THREAD,"turn":{
            "id":turn,"status":status,"items":[],"itemsView":"notLoaded","error":null,
        }}}),
    )
    .await?;
    if terminal_first && let Some(id) = ack {
        send(write, &json!({"id":id,"result":{}})).await?;
    }
    Ok(())
}

async fn mock_peer(stream: DuplexStream, scenario: MockResponse) -> io::Result<()> {
    let (reader, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(reader);
    let expected = [
        json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"T3 Code","title":"T3 Code",
            "version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}}),
        json!({"method":"initialized"}),
        json!({"id":2,"method":"thread/start","params":{"approvalPolicy":"never","ephemeral":true,"sandbox":"read-only"}}),
        json!({"id":3,"method":"turn/start","params":{"threadId":MOCK_THREAD,
            "input":[{"type":"text","text":"A synthetic turn"}],"approvalPolicy":"never",
            "sandboxPolicy":{"type":"readOnly","networkAccess":false}}}),
    ];
    let thread = json!({
        "id":2,"result":{"thread":{"id":MOCK_THREAD,"sessionId":MOCK_THREAD,
            "ephemeral":true,"cliVersion":"0.0.0","createdAt":0,"updatedAt":0,"cwd":"/fixture",
            "preview":"","projectId":null,"modelProvider":"fixture","source":"cli","status":{"type":"idle"},"turns":[]},
            "cwd":"/fixture","approvalPolicy":"never","approvalsReviewer":"user","model":"fixture-model",
            "modelProvider":"fixture","sandbox":{"type":"readOnly","networkAccess":false}},
    });
    let progress = json!({"id":MOCK_TURN,"status":"inProgress","items":[],"itemsView":"notLoaded"});
    for (index, request) in expected.into_iter().enumerate() {
        let input: Value = serde_json::from_slice(&read_frame(&mut read).await?)
            .map_err(|_| invalid("The synthetic client sent an invalid RPC frame."))?;
        if input != request {
            return Err(invalid("The synthetic client sent an unexpected request."));
        }
        match index {
            0 => {
                send(
                    &mut write,
                    &json!({"id":1,"result":{"userAgent":"fixture","platformFamily":"unix",
                "platformOs":"linux","codexHome":"/fixture"}}),
                )
                .await?
            }
            2 => send(&mut write, &thread).await?,
            3 => send(&mut write, &json!({"id":3,"result":{"turn":progress}})).await?,
            _ => {}
        }
    }
    send(
        &mut write,
        &json!({"method":"turn/started","params":{"threadId":MOCK_THREAD,"turn":progress}}),
    )
    .await?;
    let turn_id = match scenario {
        MockResponse::Complete => MOCK_TURN,
        MockResponse::Interrupt(interruption) => {
            return mock_interrupt_peer(&mut read, &mut write, interruption).await;
        }
        #[cfg(test)]
        MockResponse::WrongTurn => "unexpected-turn",
        #[cfg(test)]
        MockResponse::Callback => {
            return send(
                &mut write,
                &json!({"id":4,"method":"item/tool/call","params":{}}),
            )
            .await;
        }
        #[cfg(test)]
        MockResponse::Failed => MOCK_TURN,
    };
    for delta in ["Synthetic", " reply."] {
        send(
            &mut write,
            &json!({"method":"item/agentMessage/delta","params":{"threadId":MOCK_THREAD,
            "turnId":turn_id,"itemId":MOCK_ITEM,"delta":delta}}),
        )
        .await?;
    }
    let status = match scenario {
        #[cfg(test)]
        MockResponse::Failed => "failed",
        _ => "completed",
    };
    send(
        &mut write,
        &json!({"method":"turn/completed","params":{"threadId":MOCK_THREAD,"turn":{
            "id":MOCK_TURN,"status":status,"items":[{"id":MOCK_ITEM,"type":"agentMessage",
                "text":"Synthetic reply."}],"itemsView":"summary","error":null,
        }}}),
    )
    .await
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

    #[tokio::test]
    async fn runs_one_fixed_turn_over_the_mock_transport() {
        assert_eq!(probe_mock_turn().await.unwrap(), 2);
    }

    #[tokio::test]
    async fn rejects_callbacks_mismatched_turns_and_terminal_errors() {
        for (response, expected) in [
            (MockResponse::Callback, "unsupported callback"),
            (MockResponse::WrongTurn, "out-of-order"),
            (MockResponse::Failed, "unsuccessful terminal status"),
        ] {
            let error = mock_roundtrip(response).await.unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[tokio::test]
    async fn confirms_mock_interruption_in_both_acknowledgement_orders() {
        assert_eq!(probe_mock_interrupt().await.unwrap(), 1);
        let (text, count) =
            mock_roundtrip(MockResponse::Interrupt(InterruptScenario::TerminalFirst))
                .await
                .unwrap();
        assert_eq!((text.as_str(), count), ("Synthetic", 1));
    }

    #[tokio::test]
    async fn rejects_unconfirmed_or_mismatched_interrupts() {
        for (scenario, expected) in [
            (
                InterruptScenario::WrongRequestId,
                "unsupported callback or response",
            ),
            (InterruptScenario::WrongTerminalTurn, "out-of-order"),
            (
                InterruptScenario::CompletedInstead,
                "correlated interrupted turn",
            ),
            (InterruptScenario::MissingResponse, "closed its pipe"),
        ] {
            let error = mock_roundtrip(MockResponse::Interrupt(scenario))
                .await
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}
