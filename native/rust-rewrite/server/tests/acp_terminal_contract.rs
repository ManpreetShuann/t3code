//! In-memory contract test for pinned generated v1/v2 stop schemas,
//! client.ts's v2 idle default, and the adapter's v2 error extension.

use std::time::Duration;

use serde_json::{Value, json};
use t3_native_server::acp_transport::{
    AcpTransport, ClientInfo, Frame, PromptStopReason, ProtocolGeneration, RequestId,
    TransportError,
};
use tokio::{
    io::{BufReader, duplex, split},
    time::timeout,
};

async fn classify(
    generation: u8,
    reason: Option<Value>,
    structured_error: bool,
) -> Result<PromptStopReason, TransportError> {
    let (client_io, peer_io) = duplex(4096);
    let (read, write) = split(client_io);
    let mut client = AcpTransport::new(BufReader::new(read), write);
    let (read, write) = split(peer_io);
    let mut peer = AcpTransport::new(BufReader::new(read), write);
    let id = |n: u32| RequestId::Number(n.into());
    let session = "terminal-contract-fixture";

    let client_task = async {
        let initialized = client
            .initialize(
                id(1),
                &ClientInfo {
                    name: "terminal-contract-fixture".into(),
                    version: "1".into(),
                    title: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            initialized.generation,
            if generation == 1 {
                ProtocolGeneration::V1
            } else {
                ProtocolGeneration::V2
            }
        );
        let cwd = if cfg!(windows) {
            r"C:\terminal-contract-fixture"
        } else {
            "/terminal-contract-fixture"
        };
        client.new_session(id(2), cwd).await.unwrap();
        client
            .prompt_text(id(3), session, "fixture", |_, _| {
                panic!("terminal-only peer emitted a chunk")
            })
            .await
    };

    let peer_task = async {
        let handshake = if generation == 1 {
            json!({"protocolVersion": 1})
        } else {
            json!({"protocolVersion": 2, "info": {"name": "fixture", "version": "1"}})
        };
        for (request_id, tag, result) in [
            (1, "initialize", handshake),
            (2, "session/new", json!({"sessionId": session})),
        ] {
            assert!(matches!(
                peer.read_frame().await.unwrap(),
                Some(Frame::Request { id: actual, method, .. })
                    if actual == id(request_id) && method == tag
            ));
            peer.write_frame(&Frame::Success {
                id: id(request_id),
                result,
            })
            .await
            .unwrap();
        }
        assert!(matches!(
            peer.read_frame().await.unwrap(),
            Some(Frame::Request { id: actual, method, .. })
                if actual == id(3) && method == "session/prompt"
        ));

        let mut result = json!({});
        if let Some(reason) = reason {
            result["stopReason"] = reason;
        }
        if generation == 1 {
            peer.write_frame(&Frame::Success { id: id(3), result })
                .await
                .unwrap();
        } else {
            peer.write_frame(&Frame::Success {
                id: id(3),
                result: json!({}),
            })
            .await
            .unwrap();
            result["sessionUpdate"] = json!("state_update");
            result["state"] = json!("idle");
            if structured_error {
                result["error"] = json!({"code": -32603, "message": "opaque fixture text"});
            }
            peer.write_frame(&Frame::Notification {
                method: "session/update".into(),
                params: Some(json!({"sessionId": session, "update": result})),
            })
            .await
            .unwrap();
        }
    };

    let (result, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(client_task, peer_task)
    })
    .await
    .unwrap();
    result
}

#[tokio::test]
async fn standard_stop_reasons_match_in_v1_and_v2() {
    use PromptStopReason::*;
    for generation in [1, 2] {
        for (wire, expected) in [
            ("end_turn", EndTurn),
            ("max_tokens", MaxTokens),
            ("max_turn_requests", MaxTurnRequests),
            ("refusal", Refusal),
            ("cancelled", Cancelled),
        ] {
            assert_eq!(
                classify(generation, Some(json!(wire)), false).await,
                Ok(expected)
            );
        }
    }
}

#[tokio::test]
async fn v2_optional_and_extension_reasons_remain_distinct_from_failures() {
    use TransportError::{InvalidPromptResult, PromptRejected};
    for reason in [None, Some(Value::Null)] {
        assert_eq!(
            classify(1, reason.clone(), false).await,
            Err(InvalidPromptResult)
        );
        assert_eq!(
            classify(2, reason, false).await,
            Ok(PromptStopReason::EndTurn)
        );
    }
    assert_eq!(
        classify(1, Some(json!("_possible_extension")), false).await,
        Err(InvalidPromptResult)
    );
    assert_eq!(
        classify(2, Some(json!("_possible_extension")), false).await,
        Ok(PromptStopReason::Other)
    );
    assert_eq!(
        classify(2, Some(json!(true)), false).await,
        Err(InvalidPromptResult)
    );
    assert_eq!(
        classify(2, Some(json!("error")), false).await,
        Err(PromptRejected)
    );
    assert_eq!(classify(2, None, true).await, Err(PromptRejected));
}
