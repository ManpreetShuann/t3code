//! Prove the Rust event store, lease fences, and projector can consume an
//! ACP adapter's actual wire replies without a process, workspace, or server.

#[path = "support/wire_engine_peer.rs"]
mod wire_engine_peer;
#[path = "support/wire_engine_settle.rs"]
mod wire_engine_settle;
#[path = "support/wire_engine_start.rs"]
mod wire_engine_start;

use std::time::Duration;

use t3_native_server::acp_transport::ProtocolGeneration;
use tokio::time::timeout;

use wire_engine_peer::{REPLY, Terminal, spawn_peer};
use wire_engine_settle::{assert_refused_fixture, settle_fixture};
use wire_engine_start::start_fixture;

const LIMIT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn wire_completion_survives_sqlite_reopen_and_exact_replay() {
    for generation in [ProtocolGeneration::V1, ProtocolGeneration::V2] {
        timeout(LIMIT, async {
            let (adapter, peer) = spawn_peer(generation, Terminal::Complete);
            let fixture = start_fixture(&adapter).await;
            let report = settle_fixture(fixture).await;
            assert_eq!(report.reply, REPLY);
            assert_eq!(report.replayed_events, 19);
            peer.await.unwrap();
        })
        .await
        .expect("isolated ACP completion exceeded the test deadline");
    }
}

#[tokio::test]
async fn malformed_wire_terminal_does_not_commit_provisional_reply() {
    for generation in [ProtocolGeneration::V1, ProtocolGeneration::V2] {
        timeout(LIMIT, async {
            let (adapter, peer) = spawn_peer(generation, Terminal::Malformed);
            let fixture = start_fixture(&adapter).await;
            assert_refused_fixture(fixture).await;
            peer.await.unwrap();
        })
        .await
        .expect("isolated ACP failure exceeded the test deadline");
    }
}
