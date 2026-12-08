//! Feature-gated control loop for the one-shot private first-message example.
//! Not mounted or invoked by the normal server executable.

use std::{
    future::IntoFuture,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    sync::oneshot,
    task::LocalSet,
    time::{timeout, timeout_at},
};
use uuid::Uuid;

use crate::auth::{self, BrowserAuth};

const INGRESS_LIMIT: Duration = Duration::from_secs(45);
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(3);
const COMPLETION_LIMIT: Duration = Duration::from_secs(12);

/// Serve a single signed launch locally and complete it using the injected peer.
/// The caller must supply a fresh independently generated bootstrap string.
pub async fn run(bootstrap: &str) -> io::Result<()> {
    if bootstrap.len() != 64 || !bootstrap.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    timeout(
        INGRESS_LIMIT + SHUTDOWN_LIMIT + COMPLETION_LIMIT,
        LocalSet::new().run_until(serve_once(bootstrap)),
    )
    .await
    .map_err(|_| io::ErrorKind::TimedOut)?
}

async fn serve_once(bootstrap: &str) -> io::Result<()> {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?;
    let address = listener.local_addr()?;
    let ingress_deadline = Instant::now() + INGRESS_LIMIT;
    let (auth, scope, supervisor, actor, client_closed) =
        BrowserAuth::new(address, Uuid::new_v4(), Some(bootstrap))?
            .with_private_first_message_fixture(ingress_deadline)?;

    announce(&json!({
        "event": "ready",
        "origin": format!("http://{address}"),
        "projectId": scope.project.as_str(),
        "threadId": scope.thread.as_str(),
        "commandId": scope.launch_command.as_str(),
        "providerInstanceId": scope.instance.as_str(),
        "model": scope.model,
    }))?;

    let expected_thread = scope.thread;
    let run = async move {
        let (shutdown, stop) = oneshot::channel::<()>();
        let server = axum::serve(listener, auth::routes(auth))
            .with_graceful_shutdown(async move {
                let _ = stop.await;
            })
            .into_future();
        tokio::pin!(server);

        // Keep the exact signed session and its actor alive until the trusted
        // supervisor consumes the handoff. A closed sender is not a signal.
        let handoff = async {
            timeout_at(ingress_deadline.into(), client_closed)
                .await
                .map_err(|_| io::ErrorKind::TimedOut)?
                .map_err(|_| refused())?;
            supervisor.handoff().await.map_err(|_| refused())
        };
        let launch = tokio::select! {
            result = &mut server => {
                result?;
                return Err(refused());
            }
            result = handoff => result,
        };
        // Retire the HTTP listener before mounting the only synthetic peer.
        let _ = shutdown.send(());
        timeout(SHUTDOWN_LIMIT, &mut server)
            .await
            .map_err(|_| io::ErrorKind::TimedOut)??;
        let validated = timeout(COMPLETION_LIMIT, launch?.complete_developer_launch())
            .await
            .map_err(|_| io::ErrorKind::TimedOut)??;
        let sequence = validated["launchSequence"]
            .as_u64()
            .filter(|sequence| (1..=9_007_199_254_740_991).contains(sequence))
            .ok_or_else(refused)?;
        if validated["threadId"].as_str() != Some(expected_thread.as_str())
            || validated["promptCount"].as_u64() != Some(1)
            || validated["reopened"].as_bool() != Some(true)
        {
            return Err(refused());
        }
        announce(&json!({
            "event": "completed",
            "threadId": expected_thread.as_str(),
            "launchSequence": sequence,
            "promptCount": 1,
            "reopened": true,
        }))
    };
    // Poll the single !Send SQLite actor in the same LocalSet. Joining rather
    // than detaching makes dropping this request tear down its owned futures.
    let (_, result) = tokio::join!(actor.run(), run);
    result
}

fn announce(value: &Value) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, value).map_err(io::Error::other)?;
    writeln!(stdout)?;
    stdout.flush()
}

fn refused() -> io::Error {
    io::Error::other("private first-message fixture did not verify")
}
