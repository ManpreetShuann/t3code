//! Explicit Linux GPUI demo for a selected thread in a fresh disposable catalog.
//! The only provider peer is a canned in-memory ACP V2 exchange.

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn main() -> std::process::ExitCode {
    eprintln!("The isolated desktop demo needs Linux x86_64 or aarch64.");
    std::process::ExitCode::FAILURE
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use std::{path::PathBuf, process::ExitCode};

    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(flag), None) if flag == "--help" => {
            print_usage();
            return ExitCode::SUCCESS;
        }
        (Some(path), None) => {
            let Ok(binary) = demo::trusted_binary(&PathBuf::from(path)) else {
                print_usage();
                return ExitCode::FAILURE;
            };
            if let Err(stage) = tokio::task::LocalSet::new()
                .run_until(demo::run(binary))
                .await
            {
                eprintln!("Selected-thread synthetic desktop demo stopped: {stage}.");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        _ => {
            print_usage();
            ExitCode::FAILURE
        }
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn print_usage() {
    eprintln!(
        "Usage: selected_bound_acp_desktop <absolute canonical trusted t3-native-desktop executable>"
    );
    eprintln!(
        "Opens one disposable thread with a synthetic reply and optional Stop. No real provider or workspace."
    );
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod demo {
    use std::{
        net::Ipv4Addr,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        process::Stdio,
        time::Duration,
    };

    use serde::Serialize;
    use serde_json::{Value, json};
    use t3_native_server::{
        acp_transport::{AcpTransport, Frame, RequestId},
        native_project_store::{Command as CatalogCommand, SupervisorDisposableCatalog},
        services::orch_engine::{
            bound_acp_app_handoff::{BoundAcpAppHost, provision_selected_bound_acp_app},
            ids::ProviderInstanceId,
        },
    };
    use tokio::{
        io::{
            AsyncWriteExt, BufReader, DuplexStream, Empty, ReadHalf, Sink, WriteHalf, duplex,
            empty, sink, split,
        },
        net::TcpListener,
        process::Command,
        signal::unix::{SignalKind, signal},
        sync::oneshot,
        time::{sleep, timeout},
    };

    type Result<T> = std::result::Result<T, &'static str>;
    type PeerIn = AcpTransport<BufReader<ReadHalf<DuplexStream>>, Sink>;
    type PeerOut = AcpTransport<BufReader<Empty>, WriteHalf<DuplexStream>>;
    const MODEL: &str = "selected-demo-model";
    const PEER_SESSION: &str = "selected-demo-peer";
    const CHILD_LIMIT: Duration = Duration::from_secs(120);
    const CLEANUP: Duration = Duration::from_secs(3);

    pub(super) fn trusted_binary(path: &Path) -> Result<PathBuf> {
        if !path.is_absolute()
            || path
                .file_name()
                .is_none_or(|name| name != "t3-native-desktop")
        {
            return Err("expected an explicit trusted desktop executable");
        }
        let canonical = path
            .canonicalize()
            .map_err(|_| "desktop executable unavailable")?;
        let meta = canonical
            .metadata()
            .map_err(|_| "desktop executable unavailable")?;
        let mode = meta.permissions().mode();
        if path.as_os_str() != canonical.as_os_str()
            || !meta.is_file()
            || mode & 0o111 == 0
            || mode & 0o6000 != 0
        {
            return Err("expected a canonical unprivileged desktop executable");
        }
        Ok(canonical)
    }

    pub(super) async fn run(binary: PathBuf) -> Result<()> {
        let catalog = SupervisorDisposableCatalog::new().map_err(|_| "disposable catalog")?;
        let id = || uuid::Uuid::new_v4().to_string();
        let project_id = id();
        let thread_id = id();
        catalog
            .apply(CatalogCommand::ProjectCreate {
                command_id: id(),
                project_id: project_id.clone(),
                title: "Synthetic ACP desktop demo".into(),
            })
            .map_err(|_| "demo project creation")?;
        catalog
            .apply(CatalogCommand::ThreadCreate {
                command_id: id(),
                project_id: project_id.clone(),
                thread_id: thread_id.clone(),
                title: "Selected demo thread".into(),
            })
            .map_err(|_| "demo thread creation")?;
        let selected = catalog
            .select(&project_id, &thread_id)
            .map_err(|_| "demo selection")?;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "loopback listener")?;
        let address = listener.local_addr().map_err(|_| "loopback address")?;
        let cwd = tempfile::tempdir().map_err(|_| "disposable desktop directory")?;
        let (transport, fake) = duplex(4096);
        let peer = tokio::spawn(fake_peer(fake));
        let mut access = None;
        let provisioned = provision_selected_bound_acp_app(
            BoundAcpAppHost {
                bind: address,
                instance: ProviderInstanceId::new("selected-desktop-demo"),
                model: MODEL.into(),
            },
            catalog,
            selected,
            transport,
            |granted| {
                access = Some(granted);
                Ok(())
            },
        )
        .await;
        let Ok((router, owner)) = provisioned else {
            peer.abort();
            let _ = peer.await;
            return Err("selected-thread provisioning");
        };
        let mut owner = tokio::task::spawn_local(owner);
        let (shutdown, stop) = oneshot::channel();
        let mut server = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stop.await;
                })
                .await
        });
        let launch = async {
            let access = access.ok_or("desktop capability missing")?;
            let bearer = access
                .authorization()
                .to_str()
                .ok()
                .and_then(|value| value.strip_prefix("Bearer "))
                .filter(|token| token.len() == 64 && access.authorization().is_sensitive())
                .ok_or("desktop capability invalid")?;
            if access.origin != format!("http://{address}")
                || access.project.as_str() != project_id
                || access.thread.as_str() != thread_id
                || access.second_command.is_some()
            {
                return Err("desktop capability scope");
            }
            #[derive(Serialize)]
            #[serde(rename_all = "camelCase")]
            struct Handoff<'a> {
                address: &'a str,
                bearer: &'a str,
                project_id: &'a str,
                thread_id: &'a str,
                command_id: &'a str,
            }
            let mut bytes = serde_json::to_vec(&Handoff {
                address: &address.to_string(),
                bearer,
                project_id: &project_id,
                thread_id: &thread_id,
                command_id: access.command.as_str(),
            })
            .map_err(|_| "desktop handoff encoding")?;
            drop(access);
            let result = run_desktop(&binary, cwd.path(), &bytes).await;
            bytes.fill(0);
            result
        }
        .await;
        let _ = shutdown.send(());
        let clean_server = matches!(timeout(CLEANUP, &mut server).await, Ok(Ok(Ok(()))));
        if !clean_server && !server.is_finished() {
            server.abort();
            let _ = server.await;
        }
        let clean_owner = matches!(timeout(CLEANUP, &mut owner).await, Ok(Ok(())));
        if !clean_owner && !owner.is_finished() {
            owner.abort();
            let _ = owner.await;
        }
        let mut peer = peer;
        let clean_peer = matches!(timeout(CLEANUP, &mut peer).await, Ok(Ok(Ok(()))));
        if !clean_peer && !peer.is_finished() {
            peer.abort();
            let _ = peer.await;
        }
        launch?;
        if !clean_server || !clean_owner || !clean_peer {
            return Err("isolated demo teardown");
        }
        Ok(())
    }

    async fn run_desktop(binary: &Path, cwd: &Path, bytes: &[u8]) -> Result<()> {
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "desktop signal guard")?;
        let mut terminate = signal(SignalKind::terminate()).map_err(|_| "desktop signal guard")?;
        let mut command = Command::new(trusted_binary(binary)?);
        command
            .args(["--native-projects", "--private-bound-acp-handoff-stdin"])
            .current_dir(cwd)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for key in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XDG_RUNTIME_DIR",
            "XAUTHORITY",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut child = command.spawn().map_err(|_| "native desktop launch")?;
        let result = timeout(CHILD_LIMIT, async {
            let mut input = child.stdin.take().ok_or("desktop stdin pipe")?;
            input
                .write_all(bytes)
                .await
                .map_err(|_| "desktop handoff write")?;
            drop(input);
            let status = tokio::select! {
                status = child.wait() => status.map_err(|_| "desktop wait")?,
                _ = interrupt.recv() => return Err("demo interrupted"),
                _ = terminate.recv() => return Err("demo interrupted"),
            };
            if status.success() {
                Ok(())
            } else {
                Err("desktop exit; a working Linux display is required")
            }
        })
        .await;
        if !child.try_wait().is_ok_and(|status| status.is_some()) {
            timeout(CLEANUP, child.kill())
                .await
                .map_err(|_| "desktop reap deadline")?
                .map_err(|_| "desktop reap")?;
        }
        result.unwrap_or(Err("desktop viewing deadline"))
    }

    async fn receive(peer: &mut PeerIn, method: &str) -> Result<(RequestId, Value)> {
        match peer.read_frame().await.map_err(|_| "synthetic request")? {
            Some(Frame::Request {
                id,
                method: seen,
                params: Some(params),
            }) if seen == method => Ok((id, params)),
            _ => Err("unexpected synthetic request"),
        }
    }

    async fn fake_peer(stream: DuplexStream) -> Result<()> {
        let (read, write) = split(stream);
        let mut input = AcpTransport::new(BufReader::new(read), sink());
        let mut output = AcpTransport::new(BufReader::new(empty()), write);
        let (id, init) = receive(&mut input, "initialize").await?;
        if init["protocolVersion"] != 2 {
            return Err("unexpected ACP protocol");
        }
        output.write_frame(&Frame::Success {
            id,
            result: json!({"protocolVersion":2,"info":{"name":"selected-desktop-demo","version":"1"}}),
        }).await.map_err(|_| "synthetic handshake")?;
        let (id, start) = receive(&mut input, "session/new").await?;
        if start["mcpServers"] != json!([])
            || !start["cwd"]
                .as_str()
                .is_some_and(|cwd| Path::new(cwd).is_absolute())
        {
            return Err("unexpected synthetic session scope");
        }
        output
            .write_frame(&Frame::Success {
                id,
                result: json!({"sessionId":PEER_SESSION,"configOptions":[{
                    "configId":"model","name":"Synthetic demo","category":"model",
                    "type":"select","currentValue":MODEL,
                    "options":[{"value":MODEL,"name":"Synthetic demo"}]
                }]}),
            })
            .await
            .map_err(|_| "synthetic session")?;

        let Some(frame) = input.read_frame().await.map_err(|_| "synthetic prompt")? else {
            // Closing the desktop without sending is a valid demo exit.
            return Ok(());
        };
        let Frame::Request {
            id,
            method,
            params: Some(prompt),
        } = frame
        else {
            return Err("unexpected synthetic turn");
        };
        if method != "session/prompt"
            || prompt["sessionId"] != PEER_SESSION
            || !prompt["prompt"].as_array().is_some_and(|parts| {
                matches!(parts.as_slice(), [part]
                    if part["type"] == "text" && part["text"].as_str().is_some_and(|text|
                        !text.trim().is_empty() && text.len() <= 512))
            })
        {
            return Err("unexpected synthetic turn scope");
        }
        output
            .write_frame(&Frame::Success {
                id,
                result: json!({}),
            })
            .await
            .map_err(|_| "synthetic acknowledgement")?;
        update(
            &mut output,
            json!({"sessionUpdate":"agent_message_chunk","messageId":"selected-demo-reply",
                "content":{"type":"text","text":"The synthetic peer is replying. "}}),
        )
        .await?;

        {
            // Keep the exact pending read across natural completion: dropping
            // read_frame during a crossing Stop would poison the input.
            let mut next = std::pin::pin!(input.read_frame());
            let reason = tokio::select! {
                // Leave time to exercise the first-turn Stop control.
                () = sleep(Duration::from_secs(4)) => {
                    update(&mut output, json!({"sessionUpdate":"agent_message_chunk",
                        "messageId":"selected-demo-reply",
                        "content":{"type":"text","text":"This is the saved demo reply."}})).await?;
                    "end_turn"
                }
                frame = &mut next => match frame.map_err(|_| "synthetic Stop")? {
                    Some(frame) if is_cancel(&frame) => "cancelled",
                    None => return Ok(()),
                    _ => return Err("unexpected synthetic in-flight frame"),
                }
            };
            update(
                &mut output,
                json!({"sessionUpdate":"state_update","state":"idle","stopReason":reason}),
            )
            .await?;
            if reason == "end_turn" {
                match next.await.map_err(|_| "synthetic shutdown")? {
                    None => return Ok(()),
                    Some(frame) if is_cancel(&frame) => {}
                    _ => return Err("unexpected second synthetic prompt"),
                }
            }
        }
        match input.read_frame().await.map_err(|_| "synthetic shutdown")? {
            None => Ok(()),
            _ => Err("unexpected second synthetic prompt"),
        }
    }

    fn is_cancel(frame: &Frame) -> bool {
        matches!(frame, Frame::Notification { method, params } if method == "session/cancel"
            && params.as_ref() == Some(&json!({"sessionId":PEER_SESSION})))
    }

    async fn update(peer: &mut PeerOut, data: Value) -> Result<()> {
        peer.write_frame(&Frame::Notification {
            method: "session/update".into(),
            params: Some(json!({"sessionId":PEER_SESSION,"update":data})),
        })
        .await
        .map_err(|_| "synthetic update")
    }
}
