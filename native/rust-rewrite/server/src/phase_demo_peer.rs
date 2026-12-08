//! The fixed, one-turn ACP V2 peer for an explicitly opted-in Rust demo.
//! This peer only speaks over an injected in-memory duplex stream. It opens
//! no paths, processes, sockets, provider accounts, or credentials.

use std::{io, path::Path, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{BufReader, DuplexStream, ReadHalf, WriteHalf, split},
    sync::oneshot,
    time::timeout,
};

use crate::acp_transport::{AcpTransport, Frame, RequestId};

pub(crate) const MODEL: &str = "inert-dormant-model";
pub(crate) const PROMPT: &str = "Send on the signed original socket.";
pub(crate) const REPLY: &str = "This reply belongs to the signed original command.";

const SESSION: &str = "signed-original-dispatch-peer";
const HANDSHAKE: Duration = Duration::from_secs(5);
const WAIT_FOR_CLIENT: Duration = Duration::from_secs(90);

type Wire = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

pub(crate) async fn run(stream: DuplexStream, eof: oneshot::Sender<()>) -> io::Result<()> {
    let (read, write) = split(stream);
    let mut wire = AcpTransport::new(BufReader::new(read), write);

    let (init_id, init) = read_request(&mut wire, "initialize", HANDSHAKE).await?;
    let info = init
        .get("info")
        .and_then(Value::as_object)
        .ok_or_else(refused)?;
    if !["name", "version"].into_iter().all(|field| {
        info.get(field)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty() && s.len() <= 128)
    }) || init
        != json!({
            "protocolVersion": 2,
            "info": info,
            "capabilities": {},
            "clientInfo": info,
            "clientCapabilities": {}
        })
    {
        return Err(refused());
    }
    send(
        &mut wire,
        Frame::Success {
            id: init_id.clone(),
            result: json!({"protocolVersion":2,"info":{"name":"authored-fixture","version":"1"}}),
        },
    )
    .await?;

    let (session_id, request) = read_request(&mut wire, "session/new", HANDSHAKE).await?;
    let cwd = request
        .get("cwd")
        .and_then(Value::as_str)
        .ok_or_else(refused)?;
    if session_id == init_id
        || cwd.len() > 16 * 1024
        || cwd.contains('\0')
        || !Path::new(cwd).is_absolute()
        || request != json!({"cwd":cwd,"mcpServers":[]})
    {
        return Err(refused());
    }
    send(
        &mut wire,
        Frame::Success {
            id: session_id.clone(),
            result: json!({"sessionId":SESSION,"configOptions":[{
                "configId":"model","name":"Fixture model","category":"model",
                "type":"select","currentValue":MODEL,
                "options":[{"value":MODEL,"name":"Fixture model"}]
            }]}),
        },
    )
    .await?;

    let (prompt_id, request) = read_request(&mut wire, "session/prompt", WAIT_FOR_CLIENT).await?;
    if prompt_id == init_id
        || prompt_id == session_id
        || request != json!({"sessionId":SESSION,"prompt":[{"type":"text","text":PROMPT}]})
    {
        return Err(refused());
    }
    // The phased responder acknowledges prompt admission before emitting the
    // text and V2 terminal update. No second prompt is accepted.
    send(
        &mut wire,
        Frame::Success {
            id: prompt_id,
            result: json!({}),
        },
    )
    .await?;
    for update in [
        json!({"sessionUpdate":"agent_message_chunk","messageId":"authored-fixture-reply",
            "content":{"type":"text","text":REPLY}}),
        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
    ] {
        send(
            &mut wire,
            Frame::Notification {
                method: "session/update".into(),
                params: Some(json!({"sessionId":SESSION,"update":update})),
            },
        )
        .await?;
    }
    if timeout(WAIT_FOR_CLIENT, wire.read_frame())
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())?
        .is_some()
    {
        return Err(refused());
    }
    // Only a clean EOF after the one exact turn can attest peer retirement.
    drop(wire);
    eof.send(()).map_err(|_| refused())
}

async fn read_request(
    wire: &mut Wire,
    expected: &str,
    limit: Duration,
) -> io::Result<(RequestId, Value)> {
    match timeout(limit, wire.read_frame())
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())?
    {
        Some(Frame::Request {
            id,
            method,
            params: Some(params),
        }) if method == expected => Ok((id, params)),
        _ => Err(refused()),
    }
}

async fn send(wire: &mut Wire, frame: Frame) -> io::Result<()> {
    timeout(HANDSHAKE, wire.write_frame(&frame))
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())
}

fn refused() -> io::Error {
    io::Error::other("The in-process ACP demo did not complete its one authorized turn.")
}
