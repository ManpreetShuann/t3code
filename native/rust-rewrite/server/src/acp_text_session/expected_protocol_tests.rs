use super::*;
use crate::acp_transport::Frame;
use serde_json::{Value, json};
use std::{future::pending, time::Duration};
use tokio::{
    io::{BufReader, duplex, split},
    time::timeout,
};

const TIME: Duration = Duration::from_secs(2);

fn test_cwd() -> &'static str {
    if cfg!(windows) {
        r"C:\generated-acp-session"
    } else {
        "/generated-acp-session"
    }
}

async fn open_against(
    expected: ProtocolGeneration,
    initialize_result: Value,
    should_open_session: bool,
) -> Result<String, TextSessionError> {
    let (client_io, peer_io) = duplex(4096);
    let (read, write) = split(client_io);
    let (peer_read, peer_write) = split(peer_io);
    let mut peer = AcpTransport::new(BufReader::new(peer_read), peer_write);
    let client = ClientInfo {
        name: "generated-test-client".into(),
        version: "1".into(),
        title: None,
    };
    let client_turn = async {
        AcpTextSession::open_expected(
            BufReader::new(read),
            write,
            &client,
            test_cwd(),
            expected,
            pending(),
        )
        .await
        .map(|session| session.native_session_id().to_owned())
    };
    let peer_turn = async {
        let Frame::Request { id, method, params } = peer.read_frame().await.unwrap().unwrap()
        else {
            panic!("expected initialize");
        };
        assert_eq!(method, "initialize");
        assert_eq!(id, request_id(0));
        assert_eq!(
            params,
            Some(json!({
                "protocolVersion": 2,
                "info": {"name":"generated-test-client","version":"1"},
                "capabilities": {},
                "clientInfo": {"name":"generated-test-client","version":"1"},
                "clientCapabilities": {},
            }))
        );
        peer.write_frame(&Frame::Success {
            id,
            result: initialize_result,
        })
        .await
        .unwrap();
        let next = peer.read_frame().await.unwrap();
        if !should_open_session {
            assert!(
                next.is_none(),
                "refused initialize must close the wire before session/new"
            );
            return;
        }
        let Frame::Request { id, method, params } = next.unwrap() else {
            panic!("expected session/new");
        };
        assert_eq!(method, "session/new");
        assert_eq!(id, request_id(1));
        assert_eq!(params, Some(json!({"cwd":test_cwd(),"mcpServers":[]})));
        peer.write_frame(&Frame::Success {
            id,
            result: json!({"sessionId":"generated-native-id"}),
        })
        .await
        .unwrap();
    };
    let (result, ()) = timeout(TIME, async { tokio::join!(client_turn, peer_turn) })
        .await
        .expect("bounded in-memory handshake");
    result
}

#[tokio::test]
async fn generation_mismatch_drops_transport_before_session_new() {
    for (expected, init) in [
        (ProtocolGeneration::V2, json!({"protocolVersion":1})),
        // The legacy dialect may advertise version 2; its shape still
        // does not satisfy an explicitly pinned V2 session.
        (
            ProtocolGeneration::V2,
            json!({"protocolVersion":2,"agentInfo":{"name":"legacy","version":"1"}}),
        ),
        (
            ProtocolGeneration::V1,
            json!({"protocolVersion":2,"info":{"name":"current","version":"1"}}),
        ),
        (
            ProtocolGeneration::V2,
            json!({"protocolVersion":3,"info":{"name":"future","version":"1"}}),
        ),
    ] {
        assert_eq!(
            open_against(expected, init, false).await,
            Err(TextSessionError::Transport(
                TransportError::UnsupportedProtocol
            ))
        );
    }
}

#[tokio::test]
async fn malformed_initialize_drops_transport_before_session_new() {
    for init in [
        json!({"info":{"name":"current","version":"1"}}),
        json!({"protocolVersion":"2","info":{"name":"current","version":"1"}}),
        json!({"protocolVersion":2,"info":{"name":"current"}}),
        json!({"protocolVersion":2,"info":{"name":"current","version":"1"},"capabilities":{"session":true}}),
    ] {
        assert_eq!(
            open_against(ProtocolGeneration::V2, init, false).await,
            Err(TextSessionError::Transport(
                TransportError::InvalidInitializeResult
            ))
        );
    }
}

#[tokio::test]
async fn expected_generation_exposes_only_correlated_peer_session_id() {
    for (expected, init) in [
        (ProtocolGeneration::V1, json!({"protocolVersion":1})),
        (
            ProtocolGeneration::V2,
            json!({"protocolVersion":2,"info":{"name":"current","version":"1"},
            "capabilities":{"session":{"mcp":{"stdio":{},"http":{}}}}}),
        ),
    ] {
        // Even if the V2 peer advertises MCP, this text-only session requests none.
        assert_eq!(
            open_against(expected, init, true).await.unwrap(),
            "generated-native-id"
        );
    }
}
