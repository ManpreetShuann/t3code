//! Explicit read-only client for a retired, supervisor-owned ACP transcript.
//! No provider, discovery, user path, environment, or ordinary app fallback.

use std::{ffi::OsString, net::SocketAddr, time::Duration};

use serde::Deserialize;

const ORIGINAL_CHECK: &str = "--private-original-reopened-viewer-check-stdin";
pub(crate) const ORIGINAL_CHECK_OK: &str =
    "Native read-only viewer verified the original saved reply.";

pub(crate) fn original_check_selected(args: &[OsString]) -> Result<bool, ()> {
    if !args.iter().any(|arg| arg == ORIGINAL_CHECK) {
        return Ok(false);
    }
    match args {
        [only] if only == ORIGINAL_CHECK => Ok(true),
        _ => Err(()),
    }
}

pub(crate) fn verify_original_saved_reply() -> Result<(), &'static str> {
    let handoff = RetainedHandoff::load_stdin()?;
    let transcript = load(&handoff)?;
    let [user, assistant] = transcript.turns;
    if user.text != "Check the original thread." || assistant.text != "The original thread replied."
    {
        return Err(LOAD_FAILED);
    }
    Ok(())
}

const FLAG: &str = "--retained-bound-acp-stdin";
#[cfg(any(
    test,
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
const MAX_RECORD: usize = 2048;
const MAX_RESPONSE: u64 = 96 * 1024;
const MAX_SAFE_SEQUENCE: u64 = 9_007_199_254_740_991;
#[cfg(any(
    test,
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
const INVALID_RECORD: &str = "The retained ACP launch record is invalid.";
const LOAD_FAILED: &str = "The retained ACP transcript is unavailable.";

pub(crate) struct RetainedHandoff {
    pub(crate) project_id: String,
    pub(crate) thread_id: String,
    pub(crate) command_id: String,
    address: SocketAddr,
    token: String,
}

#[derive(Clone, Copy, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RetainedRole {
    User,
    Assistant,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RetainedTurn {
    pub(crate) role: RetainedRole,
    pub(crate) message_id: String,
    pub(crate) text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RetainedTranscript {
    pub(crate) project_id: String,
    pub(crate) thread_id: String,
    pub(crate) command_id: String,
    pub(crate) snapshot_sequence: u64,
    pub(crate) turns: [RetainedTurn; 2],
}

/// A separate private startup lane, handled before existing flags, startup
/// credentials and provider modes. Refuse an attached value as well.
pub(crate) fn startup_selected(args: &[OsString]) -> Result<bool, ()> {
    let prefixed = args.iter().any(|arg| {
        let raw = arg.as_encoded_bytes();
        raw == FLAG.as_bytes()
            || raw
                .strip_prefix(FLAG.as_bytes())
                .is_some_and(|tail| tail.starts_with(b"="))
    });
    if prefixed {
        if args.len() == 1 && args[0] == FLAG {
            Ok(true)
        } else {
            Err(())
        }
    } else {
        Ok(false)
    }
}

impl RetainedHandoff {
    pub(crate) fn load_stdin() -> Result<Self, &'static str> {
        load_pipe()
    }
}

#[cfg(any(
    test,
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
fn parse_handoff(input: &[u8]) -> Result<RetainedHandoff, &'static str> {
    use crate::bound_acp_project_wire::valid_command_id;
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Wire<'a> {
        origin: &'a str,
        token: &'a str,
        project_id: &'a str,
        thread_id: &'a str,
        command_id: &'a str,
    }

    if input.len() > MAX_RECORD {
        return Err(INVALID_RECORD);
    }
    let wire: Wire<'_> = serde_json::from_slice(input).map_err(|_| INVALID_RECORD)?;
    let address: SocketAddr = wire
        .origin
        .strip_prefix("http://")
        .ok_or(INVALID_RECORD)?
        .parse()
        .map_err(|_| INVALID_RECORD)?;
    if !matches!(address, SocketAddr::V4(local) if *local.ip() == std::net::Ipv4Addr::LOCALHOST && local.port() != 0)
        || wire.origin != format!("http://{address}")
        || wire.token.len() != 64
        || !wire
            .token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || !wire.token.bytes().any(|byte| byte != b'0')
        || ![wire.project_id, wire.thread_id, wire.command_id]
            .into_iter()
            .all(valid_command_id)
        || wire.project_id == wire.thread_id
        || wire.project_id == wire.command_id
        || wire.thread_id == wire.command_id
    {
        return Err(INVALID_RECORD);
    }
    Ok(RetainedHandoff {
        project_id: wire.project_id.to_owned(),
        thread_id: wire.thread_id.to_owned(),
        command_id: wire.command_id.to_owned(),
        address,
        token: wire.token.to_owned(),
    })
}

// Match /proc's anonymous pipe inode, not merely FIFO metadata, and reopen
// read-only/nonblocking without changing the inherited descriptor flags.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn load_pipe() -> Result<RetainedHandoff, &'static str> {
    use std::{
        fs::{self, OpenOptions},
        io::{ErrorKind, Read},
        os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        thread,
        time::Instant,
    };

    const FD: &str = "/proc/self/fd/0";
    const O_NONBLOCK: i32 = 0o4000;
    const PIPE_REQUIRED: &str = "The retained ACP launch requires an anonymous stdin pipe.";
    const HANDOFF_TIMEOUT: &str = "The retained ACP launch pipe did not finish in time.";

    let deadline = Instant::now() + Duration::from_secs(2);
    let link = fs::read_link(FD).map_err(|_| PIPE_REQUIRED)?;
    let inode = link
        .to_str()
        .and_then(|name| name.strip_prefix("pipe:["))
        .and_then(|name| name.strip_suffix(']'))
        .and_then(|digits| digits.parse::<u64>().ok())
        .ok_or(PIPE_REQUIRED)?;
    let mut pipe = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(FD)
        .map_err(|_| PIPE_REQUIRED)?;
    let metadata = pipe.metadata().map_err(|_| PIPE_REQUIRED)?;
    if !metadata.file_type().is_fifo() || metadata.ino() != inode {
        return Err(PIPE_REQUIRED);
    }
    let mut input = [0; MAX_RECORD + 1];
    let mut length = 0;
    let result = loop {
        if Instant::now() >= deadline {
            break Err(HANDOFF_TIMEOUT);
        }
        match pipe.read(&mut input[length..]) {
            Ok(0) => break parse_handoff(&input[..length]),
            Ok(count) => {
                length += count;
                if length > MAX_RECORD {
                    break Err(INVALID_RECORD);
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(
                Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
            ),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => break Err(INVALID_RECORD),
        }
    };
    input.fill(0);
    result
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn load_pipe() -> Result<RetainedHandoff, &'static str> {
    Err("Anonymous retained ACP launch is unavailable on this platform.")
}

/// A fresh no-proxy/no-pool agent makes one bounded authenticated GET.
/// No redirect or ordinary catalog/ACP route fallback is allowed.
pub(crate) fn load(handoff: &RetainedHandoff) -> Result<RetainedTranscript, &'static str> {
    let authority = handoff.address.to_string();
    let origin = format!("http://{authority}");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .max_idle_connections(0)
        .max_idle_connections_per_host(0)
        .timeout_global(Some(Duration::from_secs(4)))
        .build()
        .into();
    let mut response = agent
        .get(format!(
            "{origin}/api/private-retained-acp/{}",
            handoff.thread_id
        ))
        .header("Host", &authority)
        .header("Origin", &origin)
        .header("Authorization", format!("Bearer {}", handoff.token))
        .header("Connection", "close")
        .call()
        .map_err(|_| LOAD_FAILED)?;
    let mut types = response.headers().get_all("Content-Type").iter();
    if response.status() != 200
        || !types
            .next()
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("application/json"))
        || types.next().is_some()
    {
        return Err(LOAD_FAILED);
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE)
        .read_to_vec()
        .map_err(|_| LOAD_FAILED)?;
    decode_transcript(handoff, &body)
}

fn decode_transcript(
    handoff: &RetainedHandoff,
    input: &[u8],
) -> Result<RetainedTranscript, &'static str> {
    if input.len() as u64 > MAX_RESPONSE {
        return Err(LOAD_FAILED);
    }
    let response: RetainedTranscript = serde_json::from_slice(input).map_err(|_| LOAD_FAILED)?;
    let [user, assistant] = &response.turns;
    if response.project_id != handoff.project_id
        || response.thread_id != handoff.thread_id
        || response.command_id != handoff.command_id
        || !(1..=MAX_SAFE_SEQUENCE).contains(&response.snapshot_sequence)
        || user.role != RetainedRole::User
        || assistant.role != RetainedRole::Assistant
        || user.message_id == assistant.message_id
        || [user, assistant]
            .into_iter()
            .any(|turn| !valid_message_id(&turn.message_id))
        || !valid_text(&user.text, 512)
        || !valid_text(&assistant.text, 64 * 1024)
    {
        return Err(LOAD_FAILED);
    }
    Ok(response)
}

fn valid_message_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && id.trim() == id && !id.chars().any(forbidden_control)
}

fn valid_text(text: &str, limit: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= limit
        && !text
            .chars()
            .any(|ch| forbidden_control(ch) && !matches!(ch, '\n' | '\t'))
}

fn forbidden_control(ch: char) -> bool {
    ch.is_control()
        || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const PROJECT: &str = "417195bb-38c8-4659-8380-60f06db746a9";
    const THREAD: &str = "194036bb-978c-4895-a932-ee9114492e83";
    const COMMAND: &str = "453550d6-bb6c-4fae-bf98-959c1dfb36ff";
    const TOKEN: &str = "abcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcd";

    fn record(origin: &str) -> Value {
        json!({"origin":origin,"token":TOKEN,"projectId":PROJECT,"threadId":THREAD,"commandId":COMMAND})
    }

    fn pair() -> Value {
        json!({
            "projectId":PROJECT,"threadId":THREAD,"commandId":COMMAND,"snapshotSequence":31,
            "turns":[
                {"role":"user","messageId":"owned-actual-prompt","text":"Exact saved prompt"},
                {"role":"assistant","messageId":"acp-text-reply:observed","text":"Exact saved answer"}
            ]
        })
    }

    #[test]
    fn original_reopened_viewer_flag_is_explicit_and_exclusive() {
        let mode = |args: &[&str]| {
            original_check_selected(&args.iter().copied().map(OsString::from).collect::<Vec<_>>())
        };
        assert_eq!(mode(&[]), Ok(false));
        assert_eq!(mode(&[FLAG]), Ok(false));
        assert_eq!(mode(&[ORIGINAL_CHECK]), Ok(true));
        assert_eq!(mode(&[ORIGINAL_CHECK, FLAG]), Err(()));
        assert_eq!(mode(&[ORIGINAL_CHECK, "--app"]), Err(()));
    }

    #[test]
    fn startup_is_explicit_and_exclusive() {
        let flags = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            startup_selected(&args)
        };
        assert_eq!(flags(&[]), Ok(false));
        assert_eq!(flags(&["--native-projects"]), Ok(false));
        assert_eq!(flags(&[FLAG]), Ok(true));
        assert_eq!(flags(&[FLAG, "--app"]), Err(()));
        assert_eq!(flags(&["--server", "127.0.0.1:3", FLAG]), Err(()));
        assert_eq!(flags(&["--retained-bound-acp-stdin=secret"]), Err(()));
        assert_eq!(flags(&[FLAG, FLAG]), Err(()));
    }

    #[test]
    fn strict_launch_record_with_exact_loopback_origin_only() {
        let valid = record("http://127.0.0.1:4410");
        let parsed = parse_handoff(valid.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.thread_id, THREAD);
        for other_loopback in ["http://[::1]:4410", "http://127.0.0.2:4410"] {
            assert!(parse_handoff(record(other_loopback).to_string().as_bytes()).is_err());
        }
        for origin in [
            "https://127.0.0.1:4410",
            "http://127.0.0.1:4410/",
            "http://127.0.0.1:4410?a=1",
            "http://127.0.0.1:0",
            "http://localhost:4410",
            "http://192.0.2.9:4410",
            "http://user@127.0.0.1:4410",
        ] {
            assert_eq!(
                parse_handoff(record(origin).to_string().as_bytes()).err(),
                Some(INVALID_RECORD)
            );
        }
        let bytes = valid.to_string();
        assert_eq!(
            parse_handoff(format!("{bytes}\n{bytes}").as_bytes()).err(),
            Some(INVALID_RECORD)
        );
        let duplicate = bytes.replace("\"token\":", &format!("\"token\":\"{TOKEN}\",\"token\":"));
        assert_eq!(
            parse_handoff(duplicate.as_bytes()).err(),
            Some(INVALID_RECORD)
        );
        let mut bad = valid;
        bad["path"] = json!("/not-permitted");
        assert_eq!(
            parse_handoff(bad.to_string().as_bytes()).err(),
            Some(INVALID_RECORD)
        );
        assert_eq!(
            parse_handoff(&[b' '; MAX_RECORD + 1]).err(),
            Some(INVALID_RECORD)
        );
    }

    #[test]
    fn rejects_mismatched_scopes_roles_and_bounds_without_echoing() {
        let handoff =
            parse_handoff(record("http://127.0.0.1:4410").to_string().as_bytes()).unwrap();
        let expected = pair();
        let parsed = decode_transcript(&handoff, expected.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.turns[0].text, "Exact saved prompt");
        assert_eq!(parsed.turns[1].text, "Exact saved answer");
        for (field, value) in [
            ("/projectId", json!(THREAD)),
            ("/threadId", json!(PROJECT)),
            ("/commandId", json!(THREAD)),
            ("/snapshotSequence", json!(0)),
            ("/snapshotSequence", json!(MAX_SAFE_SEQUENCE + 1)),
            ("/turns/0/role", json!("assistant")),
            ("/turns/1/messageId", json!("owned-actual-prompt")),
            ("/turns/0/text", json!("x".repeat(513))),
            ("/turns/1/text", json!("not displayable\u{202e}")),
            ("/turns/1/text", json!("x".repeat(64 * 1024 + 1))),
        ] {
            let mut malformed = expected.clone();
            *malformed.pointer_mut(field).unwrap() = value;
            assert_eq!(
                decode_transcript(&handoff, malformed.to_string().as_bytes()).err(),
                Some(LOAD_FAILED),
                "{field}"
            );
        }
        let mut extra = expected;
        extra["turns"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"assistant","messageId":"extra","text":"extra"}));
        assert_eq!(
            decode_transcript(&handoff, extra.to_string().as_bytes()).err(),
            Some(LOAD_FAILED)
        );
    }

    #[test]
    fn real_loopback_get_uses_only_the_bound_authenticated_route() {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
            thread,
            time::Instant,
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let authority = listener.local_addr().unwrap().to_string();
        let origin = format!("http://{authority}");
        let handoff = parse_handoff(record(&origin).to_string().as_bytes()).unwrap();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("fixture accept failed: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut lines = BufReader::new(&stream).lines();
            assert_eq!(
                lines.next().unwrap().unwrap(),
                format!("GET /api/private-retained-acp/{THREAD} HTTP/1.1")
            );
            let headers: Vec<_> = lines
                .by_ref()
                .take(24)
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect();
            for (name, expected) in [
                ("Host", authority),
                ("Origin", origin),
                ("Authorization", format!("Bearer {TOKEN}")),
            ] {
                assert_eq!(
                    headers
                        .iter()
                        .filter_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case(name).then(|| value.trim())
                        })
                        .collect::<Vec<_>>(),
                    [expected.as_str()]
                );
            }
            let body = pair().to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        assert_eq!(load(&handoff).unwrap().snapshot_sequence, 31);
        server.join().unwrap();
    }
}
