//! Prove the Rust event store, lease fences, and projector can consume an
//! ACP adapter's actual wire replies without a process, workspace, or server.

#[path = "support/wire_engine_peer.rs"]
mod wire_engine_peer;
#[path = "support/wire_engine_settle.rs"]
mod wire_engine_settle;
#[path = "support/wire_engine_start.rs"]
mod wire_engine_start;
#[path = "support/wire_engine_stop_request.rs"]
mod wire_engine_stop_request;
#[path = "support/wire_engine_stop_settle.rs"]
mod wire_engine_stop_settle;

use std::time::Duration;

use t3_native_server::{
    acp_transport::ProtocolGeneration,
    services::orch_engine::{ids::ProviderTurnId, provider::InterruptInput},
};
use tokio::time::timeout;

use wire_engine_peer::{REPLY, StopBarrier, Terminal, spawn_held_stop_peer, spawn_peer};
use wire_engine_settle::{assert_refused_fixture, next, no_more, record_running, settle_fixture};
use wire_engine_start::start_fixture;
use wire_engine_stop_request::request_stop;
use wire_engine_stop_settle::{assert_stop_not_recorded, settle_stop};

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

#[tokio::test]
async fn wire_stop_waits_for_confirmation_and_survives_sqlite_reopen() {
    check_wire_stop(true).await;
}

#[tokio::test]
async fn late_wire_end_turn_does_not_confirm_or_settle_stop() {
    check_wire_stop(false).await;
}

async fn check_wire_stop(confirmed: bool) {
    for generation in [ProtocolGeneration::V1, ProtocolGeneration::V2] {
        timeout(LIMIT, async {
            let (
                adapter,
                peer,
                StopBarrier {
                    cancel_seen,
                    release_terminal,
                },
            ) = spawn_held_stop_peer(generation, confirmed);
            let mut fixture = start_fixture(&adapter).await;
            let running = next(&mut fixture.frames).await;
            record_running(&fixture, &running);
            let request = request_stop(&fixture, &adapter).await;

            let input = || InterruptInput {
                provider_thread: request.input.provider_thread.clone(),
                provider_turn_id: request.input.provider_turn_id.clone(),
                rest: request.input.rest.clone(),
            };
            let mut wrong_thread = input();
            wrong_thread.provider_thread["nativeThreadRef"]["nativeId"] =
                serde_json::Value::String("another-native-session".into());
            assert!(fixture._session.interrupt_turn(wrong_thread).await.is_err());
            let mut wrong_turn = input();
            wrong_turn.provider_turn_id = ProviderTurnId::new("already-settled-app-turn");
            assert_eq!(
                fixture
                    ._session
                    .interrupt_turn(wrong_turn)
                    .await
                    .unwrap_err()
                    .tag,
                "AcpWireInactive"
            );
            let mut restart = input();
            restart
                .rest
                .insert("requestRuntimeRestart".into(), true.into());
            assert!(fixture._session.interrupt_turn(restart).await.is_err());

            let active_session = fixture._session.clone();
            let (result, ()) = tokio::join!(active_session.interrupt_turn(input()), async {
                cancel_seen.await.expect("peer saw exact cancellation");
                no_more(&mut fixture.frames);
                assert_stop_not_recorded(&fixture, &request);
                release_terminal.send(()).expect("held peer is alive");
            });
            if confirmed {
                result.expect("ACP peer confirms Stop");
                let provider_update = next(&mut fixture.frames).await;
                let terminal = next(&mut fixture.frames).await;
                no_more(&mut fixture.frames);
                settle_stop(&fixture, &request, &provider_update, &terminal);
            } else {
                let error = result.expect_err("late EndTurn cannot confirm Stop");
                assert_eq!(error.tag, "AcpWireStopUnconfirmed");
                let failed = next(&mut fixture.frames).await;
                assert_eq!(failed.kind.as_str(), "turn.terminal");
                assert_eq!(
                    failed.field("status").and_then(serde_json::Value::as_str),
                    Some("failed")
                );
                no_more(&mut fixture.frames);
                assert_stop_not_recorded(&fixture, &request);
            }
            peer.await.unwrap();
        })
        .await
        .expect("isolated ACP Stop exceeded the test deadline");
    }
}
