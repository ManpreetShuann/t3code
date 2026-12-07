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

async fn open_against_v1(expected: ProtocolGeneration) -> Result<String, TextSessionError> {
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
        let Frame::Request { id, method, .. } = peer.read_frame().await.unwrap().unwrap() else {
            panic!("expected initialize");
        };
        assert_eq!(method, "initialize");
        peer.write_frame(&Frame::Success {
            id,
            result: json!({"protocolVersion":1}),
        })
        .await
        .unwrap();
        let next = peer.read_frame().await.unwrap();
        if expected == ProtocolGeneration::V2 {
            assert!(
                next.is_none(),
                "mismatched peer must not see a session request"
            );
            return;
        }
        let Frame::Request { id, method, params } = next.unwrap() else {
            panic!("expected session/new");
        };
        assert_eq!(method, "session/new");
        let params: Value = params.unwrap();
        assert_eq!(params["cwd"], test_cwd());
        assert_eq!(params["mcpServers"], json!([]));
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
    assert_eq!(
        open_against_v1(ProtocolGeneration::V2).await,
        Err(TextSessionError::Transport(
            TransportError::UnsupportedProtocol
        ))
    );
}

#[tokio::test]
async fn expected_generation_exposes_only_correlated_peer_session_id() {
    assert_eq!(
        open_against_v1(ProtocolGeneration::V1).await.unwrap(),
        "generated-native-id"
    );
}
