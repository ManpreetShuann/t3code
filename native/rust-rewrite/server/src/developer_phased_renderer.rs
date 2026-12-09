//! Opt-in Linux developer session using an admitted prebuilt renderer and one
//! in-process synthetic turn. Not invoked by the normal server executable.

use std::{
    future::{IntoFuture, pending},
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::duplex,
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::oneshot,
    task::{LocalSet, spawn_local},
    time::timeout,
};
use uuid::Uuid;

use crate::{
    auth::{self, BrowserAuth},
    phase_demo_peer,
    renderer_static::RendererDist,
    services::orch_engine::bound_acp_app_handoff::{
        EventShellReopenTask, EventShellStoppedReopenTask,
    },
};

const CREATE_LIMIT: Duration = Duration::from_secs(90);
const ACTIVATE_LIMIT: Duration = Duration::from_secs(6);
const SEND_LIMIT: Duration = Duration::from_secs(80);
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(3);
const REOPEN_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum Mode {
    Natural,
    GeneratedText,
    BrowserComposer,
    DiscardedStop,
}

enum Reopen {
    Natural(EventShellReopenTask),
    DiscardedStop(EventShellStoppedReopenTask),
}

/// Serve one admitted local prebuilt bundle and one generated project/thread.
/// SIGUSR1 requests activation after the signed Create receipt. SIGINT or
/// SIGTERM retires the listener after the client closes its last WebSocket.
pub async fn run(bootstrap: &str, renderer_dist: &Path) -> io::Result<()> {
    run_mode(bootstrap, renderer_dist, Mode::Natural, false).await
}

/// Exercise the pinned browser's same-origin cookie upgrade shape against
/// this generated session. The regular runner still requires signed tickets.
pub async fn run_stock_cookie_upgrade(bootstrap: &str, renderer_dist: &Path) -> io::Result<()> {
    run_mode(bootstrap, renderer_dist, Mode::Natural, true).await
}

/// Exercise bounded selected text on the authenticated generated-workspace fixture.
pub async fn run_stock_generated_text(bootstrap: &str, renderer_dist: &Path) -> io::Result<()> {
    run_mode(bootstrap, renderer_dist, Mode::GeneratedText, true).await
}

/// Exercise one client-allocated stock composer Send on generated local data.
pub async fn run_stock_browser_composer(bootstrap: &str, renderer_dist: &Path) -> io::Result<()> {
    run_mode(bootstrap, renderer_dist, Mode::BrowserComposer, true).await
}

/// Run one generated Stop test, discarding all provisional assistant text.
pub async fn run_discarded_stop(bootstrap: &str, renderer_dist: &Path) -> io::Result<()> {
    run_mode(bootstrap, renderer_dist, Mode::DiscardedStop, false).await
}

enum Reopened {
    Natural(
        crate::services::orch_engine::bound_acp_event_shell_reopen::EventShellReopenedTranscript,
    ),
    DiscardedStop(crate::services::orch_engine::bound_acp_stopped_reopen_proof::StoppedReopenProof),
}

async fn run_mode(
    bootstrap: &str,
    renderer_dist: &Path,
    mode: Mode,
    stock_cookie_upgrade: bool,
) -> io::Result<()> {
    if bootstrap.len() != 64 || !bootstrap.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let renderer = RendererDist::open(renderer_dist).map_err(|_| refused())?;
    timeout(
        CREATE_LIMIT + ACTIVATE_LIMIT + SEND_LIMIT + SHUTDOWN_LIMIT + REOPEN_LIMIT,
        LocalSet::new().run_until(serve_once(bootstrap, renderer, mode, stock_cookie_upgrade)),
    )
    .await
    .map_err(|_| io::ErrorKind::TimedOut)?
}

async fn serve_once(
    bootstrap: &str,
    renderer: RendererDist,
    mode: Mode,
    stock_cookie_upgrade: bool,
) -> io::Result<()> {
    // Register local-only controls before publishing the offered scope.
    let mut activate = signal(SignalKind::user_defined1())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut retire = std::pin::pin!(async {
        let received = tokio::select! {
            event = interrupt.recv() => event,
            event = terminate.recv() => event,
        };
        received.ok_or_else(refused)
    });

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?;
    let address = listener.local_addr()?;
    let environment = Uuid::new_v4();
    let auth = BrowserAuth::new(address, environment, Some(bootstrap))?;
    let (auth, supervisor, actor) = if stock_cookie_upgrade {
        auth.with_private_registered_stock_cookie_phased_client_thread_create(environment)?
    } else {
        auth.with_private_discoverable_phased_client_thread_create(environment)?
    };
    let offer = supervisor.scope().clone();
    if offer.model != phase_demo_peer::MODEL {
        return Err(refused());
    }

    // Only this explicit stock-cookie mode proves an actually started
    // in-process driver before announcing the offer. It is not an ACP session
    // until activation after Create.
    let actor = spawn_local(actor.run());
    let mut parked_peer = if stock_cookie_upgrade {
        let peer = match mode {
            Mode::Natural => phase_demo_peer::ParkedNatural::start().await?,
            Mode::GeneratedText | Mode::BrowserComposer => {
                let workspace = supervisor.verified_generated_fixture_workspace().await?;
                phase_demo_peer::ParkedNatural::start_generated_text(workspace).await?
            }
            Mode::DiscardedStop => return Err(refused()),
        };
        supervisor.register_parked_synthetic_catalog(peer.readiness())?;
        Some(peer)
    } else {
        None
    };
    let router = renderer.mount_for_origin(auth::routes(auth), address);
    let (shutdown, stop) = oneshot::channel::<()>();
    let mut server = Box::pin(
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = stop.await;
            })
            .into_future(),
    );
    announce(&json!({
        "event": "ready",
        "origin": format!("http://{address}"),
        "projectId": offer.project.as_str(),
        "threadId": offer.thread.as_str(),
        "createCommandId": offer.command.as_str(),
        "instanceId": offer.instance.as_str(),
        "model": offer.model,
    }))?;

    tokio::select! {
        result = &mut server => {
            result?;
            return Err(refused());
        }
        _ = &mut retire => return Err(refused()),
        _ = async {
            match &mut parked_peer {
                Some(parked) => parked.wait_for_exit().await,
                None => pending::<()>().await,
            }
        } => return Err(refused()),
        event = timeout(CREATE_LIMIT, activate.recv()) => {
            event.map_err(|_| io::ErrorKind::TimedOut)?.ok_or_else(refused)?;
        }
    }

    let (stream, closed, mut peer) = if let Some(parked) = parked_peer {
        parked.activate()?
    } else {
        let (stream, synthetic) = duplex(4096);
        let (eof, closed) = oneshot::channel();
        let peer = spawn_local(async move {
            match mode {
                Mode::Natural => phase_demo_peer::run(synthetic, eof).await,
                Mode::DiscardedStop => phase_demo_peer::run_stopped(synthetic, eof).await,
                Mode::GeneratedText | Mode::BrowserComposer => Err(refused()),
            }
        });
        (stream, closed, peer)
    };
    let activation = async {
        match mode {
            Mode::Natural | Mode::GeneratedText => supervisor
                .activate(stream, closed, false)
                .await
                .map(|(bound, reopen)| (bound, Reopen::Natural(reopen))),
            Mode::BrowserComposer => supervisor
                .activate_generated_client_send(stream, closed)
                .await
                .map(|(bound, reopen)| (bound, Reopen::Natural(reopen))),
            Mode::DiscardedStop => supervisor
                .activate_stopped_reopen(stream, closed)
                .await
                .map(|(bound, reopen)| (bound, Reopen::DiscardedStop(reopen))),
        }
    };
    let (bound, reopen) = tokio::select! {
        result = &mut server => {
            result?;
            return Err(refused());
        }
        _ = &mut retire => return Err(refused()),
        _ = &mut peer => return Err(refused()),
        result = timeout(ACTIVATE_LIMIT, activation) => {
            result.map_err(|_| io::ErrorKind::TimedOut)?.map_err(|_| refused())?
        }
    };
    if bound.bind() != address
        || bound.project() != &offer.project
        || bound.thread() != &offer.thread
    {
        return Err(refused());
    }
    let stop = match (mode, bound.stop_command()) {
        (Mode::Natural | Mode::GeneratedText | Mode::BrowserComposer, None) => None,
        (Mode::DiscardedStop, Some(stop)) if stop != bound.command() => Some(stop),
        _ => return Err(refused()),
    };
    let mut announcement = json!({"event": "bound", "sendCommandId": bound.command().as_str()});
    if let Some(stop) = stop {
        announcement["stopCommandId"] = json!(stop.as_str());
    }
    announce(&announcement)?;

    let mut reopen = spawn_local(async move {
        match reopen {
            Reopen::Natural(task) => task.await.map(Reopened::Natural),
            Reopen::DiscardedStop(task) => task.await.map(Reopened::DiscardedStop),
        }
    });

    tokio::select! {
        result = &mut server => {
            result?;
            return Err(refused());
        }
        _ = &mut peer => return Err(refused()),
        _ = &mut reopen => return Err(refused()),
        result = timeout(SEND_LIMIT, &mut retire) => {
            result.map_err(|_| io::ErrorKind::TimedOut)??;
        }
    }

    // Retire HTTP first. The router/socket owns the live dispatcher, so
    // dropping the finished server allows its actor to shut down the peer.
    shutdown.send(()).map_err(|_| refused())?;
    timeout(SHUTDOWN_LIMIT, &mut server)
        .await
        .map_err(|_| io::ErrorKind::TimedOut)??;
    drop(server);
    let verified = timeout(REOPEN_LIMIT, async {
        peer.await.map_err(|_| refused())??;
        actor.await.map_err(|_| refused())?;
        reopen.await.map_err(|_| refused())?.map_err(|_| refused())
    })
    .await
    .map_err(|_| io::ErrorKind::TimedOut)??;

    // Both results come from the same, now read-only reopened SQLite ledger.
    let mut completed = json!({
        "event": "completed",
        "threadId": bound.thread().as_str(),
        "reopened": true,
    });
    match (verified, stop) {
        (Reopened::Natural(verified), None) => {
            let turn = verified.turn();
            let matches = match mode {
                Mode::Natural => {
                    turn.text == phase_demo_peer::PROMPT && turn.reply == phase_demo_peer::REPLY
                }
                Mode::GeneratedText | Mode::BrowserComposer => {
                    turn.reply == format!("Synthetic echo: {}", turn.text)
                }
                Mode::DiscardedStop => false,
            };
            // The opt-in actor's same-store reopen already checks the actual fresh
            // command receipt; the other modes still require the original offered ID.
            let offered_id = &turn.command_id == bound.command();
            if turn.ordinal != 1 || offered_id == matches!(mode, Mode::BrowserComposer) || !matches
            {
                return Err(refused());
            }
        }
        (Reopened::DiscardedStop(proof), Some(stop)) => {
            let (stop_sequence, terminal_sequence) = proof.sequences();
            if proof.project() != bound.project()
                || proof.thread() != bound.thread()
                || proof.commands() != (bound.command(), stop)
                || stop_sequence == 0
                || terminal_sequence <= stop_sequence
            {
                return Err(refused());
            }
            completed["stopped"] = json!(true);
        }
        _ => return Err(refused()),
    }
    announce(&completed)
}

fn announce(value: &Value) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, value).map_err(io::Error::other)?;
    writeln!(stdout)?;
    stdout.flush()
}

fn refused() -> io::Error {
    io::Error::other("phased renderer session did not verify")
}
