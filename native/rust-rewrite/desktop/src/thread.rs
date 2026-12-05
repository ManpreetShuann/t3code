//! Connect to the opt-in synthetic thread using the real loopback transport.
use std::{
    io,
    net::{SocketAddr, TcpStream},
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::{
    Message,
    client::{IntoClientRequest, client_with_config},
    protocol::WebSocketConfig,
};

const TIMEOUT: Duration = Duration::from_secs(3);
const RPC_ID: &str = "native-preview";
const THREAD_ID: &str = "launch-check-thread";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transcript {
    pub title: String,
    pub messages: Vec<TranscriptMessage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptMessage {
    pub author: &'static str,
    pub text: String,
}

type PreviewResult<T> = Result<T, &'static str>;

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
}

pub fn read(server: SocketAddr, nonce: &str) -> PreviewResult<Transcript> {
    if !server.ip().is_loopback() || server.port() == 0 || !token(nonce) {
        return Err("Use a loopback server and a fresh test bootstrap credential.");
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    let origin = format!("http://{server}");
    let session = agent
        .post(format!("{origin}/api/auth/browser-session"))
        .header("Origin", &origin)
        .send_json(json!({"credential": nonce}))
        .map_err(|_| "Test sign-in failed. Restart with a fresh bootstrap credential.")?;
    let cookie = session
        .headers()
        .get("Set-Cookie")
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.split(';').next())
        .filter(|cookie| valid_cookie(cookie))
        .ok_or("The test server did not issue its session cookie.")?;
    let ticket: Ticket = agent
        .post(format!("{origin}/api/auth/websocket-ticket/rpc"))
        .header("Origin", &origin)
        .header("Cookie", cookie)
        .send_empty()
        .map_err(|_| "The test server did not grant an RPC ticket.")?
        .body_mut()
        .with_config()
        .limit(4096)
        .read_json()
        .map_err(|_| "The RPC ticket response was invalid.")?;
    if !token(&ticket.ticket) {
        return Err("The RPC ticket response was invalid.");
    }
    let mut request = format!(
        "ws://{server}/ws?orchestrationProtocol=2&wsTicket={}",
        ticket.ticket
    )
    .into_client_request()
    .map_err(|_| "The test socket address was invalid.")?;
    request.headers_mut().insert(
        "Origin",
        origin
            .parse()
            .map_err(|_| "The test server origin was invalid.")?,
    );
    let socket = TcpStream::connect_timeout(&server, TIMEOUT)
        .and_then(|socket| {
            socket.set_read_timeout(Some(TIMEOUT))?;
            socket.set_write_timeout(Some(TIMEOUT))?;
            Ok::<_, io::Error>(socket)
        })
        .map_err(|_| "The test socket was unavailable.")?;
    let config = WebSocketConfig::default()
        .max_frame_size(Some(64 * 1024))
        .max_message_size(Some(64 * 1024));
    let (mut ws, _) = client_with_config(request, socket, Some(config))
        .map_err(|_| "The test socket rejected the RPC ticket.")?;
    ws.send(message(json!({
        "_tag":"Request","id":RPC_ID,"tag":"orchestration.subscribeThread",
        "payload":{"threadId":THREAD_ID},
    })))
    .map_err(|_| "Could not request the test transcript.")?;
    let mut snapshot = None;
    for _ in 0..8 {
        match ws
            .read()
            .map_err(|_| "No test transcript arrived. Enable the fixture on the server.")?
        {
            Message::Text(frame) => {
                let frame: Value = serde_json::from_str(frame.as_str())
                    .map_err(|_| "Invalid test transcript frame.")?;
                snapshot = Some(decode(&frame)?);
                break;
            }
            Message::Ping(_) | Message::Pong(_) => {
                ws.flush().map_err(|_| "The test socket disconnected.")?
            }
            _ => return Err("The test server did not send a transcript."),
        }
    }
    let snapshot = snapshot.ok_or("The test server did not send a transcript.")?;
    for frame in [
        json!({"_tag":"Ack","requestId":RPC_ID}),
        json!({"_tag":"Interrupt","requestId":RPC_ID,"interruptors":[]}),
    ] {
        ws.send(message(frame))
            .map_err(|_| "The test socket disconnected.")?;
    }
    let _ = ws.close(None);
    Ok(snapshot)
}

fn message(value: Value) -> Message {
    Message::Text(value.to_string().into())
}

fn token(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_cookie(value: &str) -> bool {
    value.split_once('=').is_some_and(|(name, secret)| {
        name.starts_with("t3_native_")
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && token(secret)
    })
}

fn decode(frame: &Value) -> PreviewResult<Transcript> {
    let invalid = "The test server did not send a valid transcript snapshot.";
    if frame["_tag"] != "Chunk" || frame["requestId"] != RPC_ID {
        return Err(invalid);
    }
    let item = &frame["values"][0];
    let thread = &item["projection"]["thread"];
    if item["kind"] != "snapshot" || thread["id"] != THREAD_ID {
        return Err(invalid);
    }
    let title = thread["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(invalid)?
        .to_owned();
    let messages = item["projection"]["visibleTurnItems"]
        .as_array()
        .ok_or(invalid)?
        .iter()
        .filter_map(|row| {
            let item = &row["item"];
            let author = match item["type"].as_str() {
                Some("user_message") => "You",
                Some("assistant_message") => "Assistant",
                _ => return None,
            };
            Some(
                item["text"]
                    .as_str()
                    .map(|text| TranscriptMessage {
                        author,
                        text: text.to_owned(),
                    })
                    .ok_or(invalid),
            )
        })
        .collect::<PreviewResult<_>>()?;
    Ok(Transcript { title, messages })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_mismatched_snapshot_and_malformed_assistant_item() {
        let mut frame = json!({"_tag":"Chunk","requestId":RPC_ID,"values":[{
            "kind":"snapshot","projection":{
                "thread":{"id":THREAD_ID,"title":"Example"},
                "visibleTurnItems":[{"item":{"type":"assistant_message","text":"Hello"}}],
            }
        }]});
        assert_eq!(
            decode(&frame).unwrap(),
            Transcript {
                title: "Example".into(),
                messages: vec![TranscriptMessage {
                    author: "Assistant",
                    text: "Hello".into()
                }]
            }
        );
        frame["values"][0]["projection"]["visibleTurnItems"][0]["item"]["text"] = json!(15);
        assert!(decode(&frame).is_err());
        frame["requestId"] = json!("another-request");
        assert!(decode(&frame).is_err());
    }

    #[test]
    fn test_client_cannot_forward_credentials_to_a_remote_address() {
        assert!(read("192.0.2.1:443".parse().unwrap(), &"a".repeat(64)).is_err());
        assert!(!valid_cookie(&format!("auth={}", "a".repeat(64))));
        assert!(valid_cookie(&format!("t3_native_123={}", "a".repeat(64))));
        assert!(!valid_cookie("t3_native_123=malformed"));
    }
}
