//! An exact selected catalog thread reaches one bound synthetic ACP Send.
//! The supervisor owns fresh private state and injects in-memory duplex data.

#![cfg(unix)]

use std::{net::SocketAddr, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, Response, StatusCode, header},
};
use serde_json::{Value, json};
use t3_native_server::{
    acp_transport::{AcpTransport, Frame},
    native_project_store::{Command, SupervisorDisposableCatalog},
    services::orch_engine::{
        bound_acp_app_handoff::{
            BoundAcpAppAccess, BoundAcpAppHost, provision_selected_bound_acp_app,
        },
        ids::ProviderInstanceId,
    },
};
use tokio::{
    io::{BufReader, DuplexStream, duplex, split},
    net::TcpListener,
    sync::oneshot,
    task::LocalSet,
    time::timeout,
};
use tower::ServiceExt;
use uuid::Uuid;

const MODEL: &str = "selected-fixture-model";
const PROJECT_TITLE: &str = "Selected project with its authored title";
const THREAD_TITLE: &str = "Selected thread with its authored title";
const PROMPT: &str = "Show exactly this selected synthetic thread.";
const REPLY: &str = "One response on the selected fixture only.";
const PEER_SESSION: &str = "selected-disposable-transport";
const TEST_LIMIT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn selected_native_catalog_pair_can_run_one_bound_prompt_without_replay() {
    timeout(TEST_LIMIT, LocalSet::new().run_until(exercise_selected()))
        .await
        .expect("selected ACP one-turn test deadline");
}

async fn exercise_selected() {
    let catalog = SupervisorDisposableCatalog::new().unwrap();
    let (project, thread) = create_pair(&catalog, PROJECT_TITLE, THREAD_TITLE);
    let (foreign_project, _) =
        create_pair(&catalog, "Other catalog project", "Other catalog thread");
    let sibling = create_thread(&catalog, &project, "Sibling within the selected project");
    let selected = catalog.select(&project, &thread).unwrap();

    // Keep the selected authorization address reserved. Exercise the actual
    // private Axum router in-process; no CLI, socket peer or provider binary.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (wire, peer) = duplex(4096);
    let (allow_reply, gate) = oneshot::channel();
    let (observed, prompt_seen) = oneshot::channel();
    let peer = tokio::spawn(synthetic_peer(peer, observed, gate));
    let mut handed = None;
    let (router, owner) =
        provision_selected_bound_acp_app(host(address), catalog, selected, wire, |access| {
            assert!(handed.replace(access).is_none());
            Ok(())
        })
        .await
        .expect("authorized selected scratch handoff");
    let access = handed.expect("explicit selected capability");
    assert_eq!(access.project.as_str(), project);
    assert_eq!(access.thread.as_str(), thread);
    assert!(access.second_command.is_none());
    assert!(access.authorization().is_sensitive());
    let owner = tokio::task::spawn_local(owner);
    let api = Api {
        address,
        router,
        access,
    };

    assert_eq!(
        api.request("GET", "/api/native-projects", None, Access::Anonymous)
            .await
            .status(),
        StatusCode::FORBIDDEN,
    );
    let catalog_view = body(
        api.request("GET", "/api/native-projects", None, Access::Exact)
            .await,
        StatusCode::OK,
    )
    .await;
    let projects = catalog_view["projects"].as_array().unwrap();
    let threads = catalog_view["threads"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(threads.len(), 1);
    assert_eq!(projects[0]["id"], project);
    assert_eq!(projects[0]["title"], PROJECT_TITLE);
    assert_eq!(threads[0]["id"], thread);
    assert_eq!(threads[0]["projectId"], project);
    assert_eq!(threads[0]["title"], THREAD_TITLE);
    assert!(!projects.iter().any(|p| p["id"] == foreign_project));
    assert!(!threads.iter().any(|t| t["id"] == sibling));
    assert_eq!(
        api.request("GET", "/api/projects", None, Access::Exact)
            .await
            .status(),
        StatusCode::NOT_FOUND,
        "selected native handoff does not opt into the original router"
    );

    let status = format!("/bound-acp/{}/status", api.access.command);
    let history = format!("/bound-acp/{}/history", api.access.command);
    let replay = json!({"commandId":api.access.command.as_str(),"text":PROMPT});
    let mismatched = json!({"commandId":sibling,"text":PROMPT});
    let absent = api.read(&status).await;
    assert_eq!(absent, json!({"phase":"unknown","text":"","turn":null}));
    assert_eq!(
        api.request(
            "POST",
            "/bound-acp/send",
            Some(replay.clone()),
            Access::ForeignOrigin
        )
        .await
        .status(),
        StatusCode::FORBIDDEN,
    );
    assert_eq!(
        api.request("POST", "/bound-acp/send", Some(mismatched), Access::Exact)
            .await
            .status(),
        StatusCode::BAD_REQUEST,
    );
    let started = body(
        api.request(
            "POST",
            "/bound-acp/send",
            Some(replay.clone()),
            Access::Exact,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(started["phase"], "running");
    assert!(started["turn"].is_null());
    prompt_seen.await.unwrap();
    assert_eq!(api.read(&status).await["phase"], "running");
    let pending = api.read(&history).await;
    assert!(matches!(
        pending["phase"].as_str(),
        Some("unconfirmed" | "running")
    ));
    assert_eq!(pending["turns"], json!([]));

    allow_reply.send(()).unwrap();
    let finished = loop {
        let result = api.read(&status).await;
        match result["phase"].as_str() {
            Some("completed") => break result,
            Some("running") => tokio::time::sleep(Duration::from_millis(10)).await,
            _ => panic!("expected selected scoped completion"),
        }
    };
    let turn = &finished["turn"];
    assert_eq!(finished["text"], REPLY);
    assert_eq!(turn["commandId"], api.access.command.as_str());
    assert_eq!(turn["ordinal"], 1);
    assert_eq!(turn["text"], PROMPT);
    assert_eq!(turn["reply"], REPLY);
    assert!(
        turn["completedAt"]
            .as_str()
            .is_some_and(|date| date.parse::<jiff::Timestamp>().is_ok())
    );
    let expected_history = json!({"phase":"completed","turns":[turn],"before":null});
    assert_eq!(api.read(&history).await, expected_history);
    assert_eq!(
        api.request("POST", "/bound-acp/send", Some(replay), Access::Exact)
            .await
            .status(),
        StatusCode::CONFLICT,
    );
    assert_eq!(api.read(&history).await, expected_history);
    assert_eq!(api.read("/api/native-projects").await, catalog_view);
    assert_eq!(
        api.request(
            "GET",
            &format!("/bound-acp/{sibling}/status"),
            None,
            Access::Exact
        )
        .await
        .status(),
        StatusCode::NOT_FOUND,
    );
    assert_eq!(
        api.request(
            "GET",
            &format!("/bound-acp/{}/two-turn-history", api.access.command),
            None,
            Access::Exact
        )
        .await
        .status(),
        StatusCode::NOT_FOUND,
    );

    drop(api);
    drop(listener);
    owner.await.unwrap();
    peer.await.unwrap();
}

#[tokio::test]
async fn archived_selection_does_not_open_an_injected_peer_or_issue_access() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(async {
            let catalog = SupervisorDisposableCatalog::new().unwrap();
            let (project, thread) = create_pair(&catalog, PROJECT_TITLE, THREAD_TITLE);
            let selected = catalog.select(&project, &thread).unwrap();
            catalog
                .apply(Command::ThreadArchive {
                    command_id: identifier(),
                    thread_id: thread,
                })
                .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let (wire, peer) = duplex(4096);
            let probe = tokio::spawn(async move {
                let (reader, writer) = split(peer);
                let mut peer = AcpTransport::new(BufReader::new(reader), writer);
                assert!(
                    peer.read_frame().await.unwrap().is_none(),
                    "stale selection reached provider negotiation"
                );
            });
            let attempt = provision_selected_bound_acp_app(
                host(listener.local_addr().unwrap()),
                catalog,
                selected,
                wire,
                |_| panic!("archived selection produced a private capability"),
            )
            .await;
            assert!(attempt.is_err());
            probe.await.unwrap();
        }),
    )
    .await
    .expect("selected ACP rejection test deadline");
}

fn identifier() -> String {
    Uuid::new_v4().to_string()
}

fn host(bind: SocketAddr) -> BoundAcpAppHost {
    BoundAcpAppHost {
        bind,
        instance: ProviderInstanceId::new("selected-fixture-acp"),
        model: MODEL.to_owned(),
    }
}

fn create_pair(
    catalog: &SupervisorDisposableCatalog,
    project_title: &str,
    thread_title: &str,
) -> (String, String) {
    let project = identifier();
    catalog
        .apply(Command::ProjectCreate {
            command_id: identifier(),
            project_id: project.clone(),
            title: project_title.to_owned(),
        })
        .unwrap();
    let thread = create_thread(catalog, &project, thread_title);
    (project, thread)
}

fn create_thread(catalog: &SupervisorDisposableCatalog, project: &str, title: &str) -> String {
    let thread = identifier();
    catalog
        .apply(Command::ThreadCreate {
            command_id: identifier(),
            thread_id: thread.clone(),
            project_id: project.to_owned(),
            title: title.to_owned(),
        })
        .unwrap();
    thread
}

#[derive(Clone, Copy)]
enum Access {
    Exact,
    Anonymous,
    ForeignOrigin,
}

struct Api {
    address: SocketAddr,
    router: Router,
    access: BoundAcpAppAccess,
}

impl Api {
    async fn request(
        &self,
        method: &str,
        path: &str,
        payload: Option<Value>,
        access: Access,
    ) -> Response<Body> {
        let origin = if matches!(access, Access::ForeignOrigin) {
            "http://foreign.invalid"
        } else {
            self.access.origin.as_str()
        };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, self.address.to_string())
            .header(header::ORIGIN, origin);
        if !matches!(access, Access::Anonymous) {
            request = request.header(header::AUTHORIZATION, self.access.authorization().clone());
        }
        let request_body = if let Some(payload) = payload {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(payload.to_string())
        } else {
            Body::empty()
        };
        self.router
            .clone()
            .oneshot(request.body(request_body).unwrap())
            .await
            .unwrap()
    }

    async fn read(&self, path: &str) -> Value {
        body(
            self.request("GET", path, None, Access::Exact).await,
            StatusCode::OK,
        )
        .await
    }
}

async fn body(response: Response<Body>, expected: StatusCode) -> Value {
    assert_eq!(response.status(), expected);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).expect("selected fixture JSON")
}

async fn synthetic_peer(
    stream: DuplexStream,
    observed: oneshot::Sender<()>,
    gate: oneshot::Receiver<()>,
) {
    let (read, write) = split(stream);
    let mut peer = AcpTransport::new(BufReader::new(read), write);
    for (want, result) in [
        (
            "initialize",
            json!({"protocolVersion":2,"info":{"name":"selected-fixture","version":"1"}}),
        ),
        (
            "session/new",
            json!({"sessionId":PEER_SESSION,"configOptions":[{
                "configId":"model","name":"Selected fixture model","category":"model",
                "type":"select","currentValue":MODEL,"options":[{"value":MODEL,"name":"Selected fixture model"}]
            }]}),
        ),
        ("session/prompt", json!({})),
    ] {
        let Some(Frame::Request {
            id,
            method,
            params: Some(params),
        }) = peer.read_frame().await.unwrap()
        else {
            panic!("missing fixture wire request");
        };
        assert_eq!(method, want);
        if want == "initialize" {
            assert_eq!(params["protocolVersion"], 2);
        } else if want == "session/new" {
            let cwd = std::path::Path::new(params["cwd"].as_str().unwrap());
            assert!(cwd.is_absolute() && cwd.read_dir().unwrap().next().is_none());
            assert_eq!(params["mcpServers"], json!([]));
        } else {
            assert_eq!(
                params,
                json!({"sessionId":PEER_SESSION,"prompt":[{"type":"text","text":PROMPT}]})
            );
        }
        peer.write_frame(&Frame::Success { id, result })
            .await
            .unwrap();
    }
    observed.send(()).unwrap();
    gate.await.unwrap();
    for update in [
        json!({"sessionUpdate":"agent_message_chunk","messageId":"selected-fixture-reply","content":{"type":"text","text":REPLY}}),
        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
    ] {
        peer.write_frame(&Frame::Notification {
            method: "session/update".to_owned(),
            params: Some(json!({"sessionId":PEER_SESSION,"update":update})),
        })
        .await
        .unwrap();
    }
    assert!(
        peer.read_frame().await.unwrap().is_none(),
        "duplicate Send must not reach the exact peer"
    );
}
