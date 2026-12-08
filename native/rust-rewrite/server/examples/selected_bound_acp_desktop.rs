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
    let (path, mode) = match (args.next(), args.next(), args.next()) {
        (Some(flag), None, None) if flag == "--help" => {
            print_usage();
            return ExitCode::SUCCESS;
        }
        (Some(path), None, None) => (path, demo::Mode::Window),
        (Some(flag), Some(path), None) if flag == "--reopen" => (path, demo::Mode::Reopen),
        (Some(flag), Some(path), None) if flag == "--headless-two" => {
            (path, demo::Mode::HeadlessTwo)
        }
        _ => {
            print_usage();
            return ExitCode::FAILURE;
        }
    };
    let Ok(binary) = demo::trusted_binary(&PathBuf::from(path)) else {
        print_usage();
        return ExitCode::FAILURE;
    };
    if let Err(stage) = tokio::task::LocalSet::new()
        .run_until(demo::run(binary, mode))
        .await
    {
        eprintln!("Selected-thread synthetic desktop demo stopped: {stage}.");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn print_usage() {
    eprintln!(
        "Usage: selected_bound_acp_desktop [--reopen | --headless-two] <absolute canonical trusted t3-native-desktop executable>"
    );
    eprintln!(
        "Opens one disposable thread with a synthetic reply and optional Stop. No real provider or workspace."
    );
    eprintln!(
        "With --reopen, let a reply finish before closing the first window to view it read-only."
    );
    eprintln!(
        "With --headless-two, verify two simulated replies on one selected thread without a window."
    );
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod demo {
    use std::{
        future::Future,
        net::Ipv4Addr,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        pin::Pin,
        process::Stdio,
        time::Duration,
    };

    use serde::Serialize;
    use serde_json::{Value, json};
    use t3_native_server::{
        acp_transport::{AcpTransport, Frame, RequestId},
        native_project_store::{Command as CatalogCommand, SupervisorDisposableCatalog},
        services::orch_engine::{
            bound_acp_app_handoff::{
                BoundAcpAppHost, activate_selected_natural_two_slot_bound_acp_app,
                prepare_selected_bound_acp_app, provision_selected_bound_acp_app,
                provision_selected_retained_bound_acp_app,
            },
            bound_acp_owned_store::SelectedRetiredArtifact,
            bound_acp_retained_http::provision_selected_retained_readonly,
            ids::{CommandId, ProviderInstanceId},
        },
    };
    use tokio::{
        io::{
            AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, Empty, ReadHalf, Sink, WriteHalf,
            duplex, empty, sink, split,
        },
        net::TcpListener,
        process::Command,
        signal::unix::{SignalKind, signal},
        sync::oneshot,
        time::{sleep, timeout},
    };

    type Result<T> = std::result::Result<T, &'static str>;
    type DemoOwner = Pin<Box<dyn Future<Output = Result<Option<SelectedRetiredArtifact>>>>>;
    type PeerIn = AcpTransport<BufReader<ReadHalf<DuplexStream>>, Sink>;
    type PeerOut = AcpTransport<BufReader<Empty>, WriteHalf<DuplexStream>>;
    const MODEL: &str = "selected-demo-model";
    const PEER_SESSION: &str = "selected-demo-peer";
    const CHILD_LIMIT: Duration = Duration::from_secs(120);
    const HEADLESS_LIMIT: Duration = Duration::from_secs(20);
    const CLEANUP: Duration = Duration::from_secs(3);
    const TWO_RECEIPT: &str = "Native client verified the selected Rust thread twice.\n";

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum Mode {
        Window,
        Reopen,
        HeadlessTwo,
    }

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

    pub(super) async fn run(binary: PathBuf, mode: Mode) -> Result<()> {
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
        let headless_two = mode == Mode::HeadlessTwo;
        let peer = tokio::spawn(fake_peer(fake, headless_two));
        let mut access = None;
        let host = BoundAcpAppHost {
            bind: address,
            instance: ProviderInstanceId::new("selected-desktop-demo"),
            model: MODEL.into(),
        };
        let deliver = |granted| {
            access = Some(granted);
            Ok(())
        };
        let provisioned = if headless_two {
            async {
                let mut prepared = prepare_selected_bound_acp_app(host, catalog, selected)?;
                let witness = prepared.activation_witness()?;
                activate_selected_natural_two_slot_bound_acp_app(
                    prepared, witness, transport, deliver,
                )
                .await
            }
            .await
            .map(|(router, owner)| {
                let owner: DemoOwner = Box::pin(async move {
                    owner.await;
                    Ok(None)
                });
                (router, owner)
            })
        } else if mode == Mode::Reopen {
            provision_selected_retained_bound_acp_app(host, catalog, selected, transport, deliver)
                .await
                .map(|(router, owner)| {
                    let owner: DemoOwner = Box::pin(async move {
                        owner
                            .await
                            .map(Some)
                            .map_err(|_| "no completed saved reply was available to reopen")
                    });
                    (router, owner)
                })
        } else {
            provision_selected_bound_acp_app(host, catalog, selected, transport, deliver)
                .await
                .map(|(router, owner)| {
                    let owner: DemoOwner = Box::pin(async move {
                        owner.await;
                        Ok(None)
                    });
                    (router, owner)
                })
        };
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
            let second = access.second_command.as_ref().map(|id| id.as_str());
            let command = access.command.as_str();
            if access.origin != format!("http://{address}")
                || access.project.as_str() != project_id
                || access.thread.as_str() != thread_id
                || second.is_some() != headless_two
                || second.is_some_and(|second| {
                    let exact_id = |value: &str| {
                        uuid::Uuid::parse_str(value).is_ok_and(|parsed| {
                            parsed.get_version_num() == 4 && parsed.to_string() == value
                        })
                    };
                    second == command
                        || [command, second].into_iter().any(|value| {
                            value == project_id || value == thread_id || !exact_id(value)
                        })
                })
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
                #[serde(skip_serializing_if = "Option::is_none")]
                second_command_id: Option<&'a str>,
            }
            let mut bytes = serde_json::to_vec(&Handoff {
                address: &address.to_string(),
                bearer,
                project_id: &project_id,
                thread_id: &thread_id,
                command_id: access.command.as_str(),
                second_command_id: second,
            })
            .map_err(|_| "desktop handoff encoding")?;
            let expected = access.command.clone();
            drop(access);
            let window = if headless_two {
                ComposerWindow::HeadlessTwo
            } else {
                ComposerWindow::Live
            };
            let result = run_desktop(&binary, cwd.path(), window, &bytes).await;
            bytes.fill(0);
            result.map(|()| expected)
        }
        .await;
        let _ = shutdown.send(());
        let clean_server = matches!(timeout(CLEANUP, &mut server).await, Ok(Ok(Ok(()))));
        if !clean_server && !server.is_finished() {
            server.abort();
            let _ = server.await;
        }
        let retired = timeout(CLEANUP, &mut owner).await;
        if retired.is_err() && !owner.is_finished() {
            owner.abort();
            let _ = owner.await;
        }
        let mut peer = peer;
        let clean_peer = matches!(timeout(CLEANUP, &mut peer).await, Ok(Ok(Ok(()))));
        if !clean_peer && !peer.is_finished() {
            peer.abort();
            let _ = peer.await;
        }
        let expected = launch?;
        if !clean_server || !clean_peer {
            return Err("isolated demo teardown");
        }
        let artifact = retired
            .map_err(|_| "isolated owner shutdown deadline")?
            .map_err(|_| "isolated owner shutdown")??;
        if mode == Mode::Reopen {
            let artifact = artifact.ok_or("no completed saved reply was available to reopen")?;
            run_reopened(&binary, artifact, expected, &project_id, &thread_id).await?;
        } else if headless_two {
            if artifact.is_some() {
                return Err("unexpected retired artifact for two-turn demo");
            }
            print!("{TWO_RECEIPT}");
        }
        Ok(())
    }

    enum ComposerWindow {
        Live,
        Saved,
        HeadlessTwo,
    }

    async fn run_reopened(
        binary: &Path,
        artifact: SelectedRetiredArtifact,
        expected: CommandId,
        project_id: &str,
        thread_id: &str,
    ) -> Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "saved transcript listener")?;
        let bind = listener
            .local_addr()
            .map_err(|_| "saved transcript address")?;
        let cwd = tempfile::tempdir().map_err(|_| "disposable viewer directory")?;
        let mut access = None;
        let router =
            provision_selected_retained_readonly(bind, artifact, expected.clone(), |granted| {
                access = Some(granted);
                Ok(())
            })
            .map_err(|_| "no completed saved reply was available to reopen")?;
        let access = access.ok_or("saved transcript capability missing")?;
        let token = access
            .authorization()
            .to_str()
            .ok()
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|token| token.len() == 64 && access.authorization().is_sensitive())
            .ok_or("saved transcript capability invalid")?;
        if access.origin != format!("http://{bind}")
            || access.project.as_str() != project_id
            || access.thread.as_str() != thread_id
            || access.command != expected
        {
            return Err("saved transcript capability scope");
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Handoff<'a> {
            origin: &'a str,
            token: &'a str,
            project_id: &'a str,
            thread_id: &'a str,
            command_id: &'a str,
        }
        let mut bytes = serde_json::to_vec(&Handoff {
            origin: &access.origin,
            token,
            project_id,
            thread_id,
            command_id: expected.as_str(),
        })
        .map_err(|_| "saved transcript handoff encoding")?;
        drop(access);
        let (shutdown, stop) = oneshot::channel();
        let mut server = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stop.await;
                })
                .await
        });
        let result = run_desktop(binary, cwd.path(), ComposerWindow::Saved, &bytes).await;
        bytes.fill(0);
        let _ = shutdown.send(());
        match timeout(CLEANUP, &mut server).await {
            Ok(Ok(Ok(()))) => result,
            Ok(_) => Err("saved transcript listener failed"),
            Err(_) => {
                server.abort();
                let _ = server.await;
                Err("saved transcript listener shutdown")
            }
        }
    }

    async fn run_desktop(
        binary: &Path,
        cwd: &Path,
        window: ComposerWindow,
        bytes: &[u8],
    ) -> Result<()> {
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "desktop signal guard")?;
        let mut terminate = signal(SignalKind::terminate()).map_err(|_| "desktop signal guard")?;
        let mut command = Command::new(trusted_binary(binary)?);
        let arguments: &[&str] = match window {
            ComposerWindow::Live => &["--native-projects", "--private-bound-acp-handoff-stdin"],
            ComposerWindow::Saved => &["--retained-bound-acp-stdin"],
            ComposerWindow::HeadlessTwo => &["--private-selected-two-check-stdin"],
        };
        let headless_two = matches!(window, ComposerWindow::HeadlessTwo);
        command
            .args(arguments)
            .current_dir(cwd)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(if headless_two {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if !headless_two {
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
        }
        let mut child = command.spawn().map_err(|_| "native desktop launch")?;
        let limit = if headless_two {
            HEADLESS_LIMIT
        } else {
            CHILD_LIMIT
        };
        let result = timeout(limit, async {
            let mut input = child.stdin.take().ok_or("desktop stdin pipe")?;
            input
                .write_all(bytes)
                .await
                .map_err(|_| "desktop handoff write")?;
            drop(input);
            let completed = async {
                if headless_two {
                    let mut receipt = Vec::with_capacity(TWO_RECEIPT.len() + 1);
                    child
                        .stdout
                        .take()
                        .ok_or("desktop receipt pipe")?
                        .take((TWO_RECEIPT.len() + 1) as u64)
                        .read_to_end(&mut receipt)
                        .await
                        .map_err(|_| "desktop receipt read")?;
                    if receipt != TWO_RECEIPT.as_bytes() {
                        return Err("desktop receipt mismatch");
                    }
                }
                child.wait().await.map_err(|_| "desktop wait")
            };
            let status = tokio::select! {
                status = completed => status?,
                _ = interrupt.recv() => return Err("demo interrupted"),
                _ = terminate.recv() => return Err("demo interrupted"),
            };
            if status.success() {
                Ok(())
            } else if headless_two {
                Err("selected two-turn desktop check failed")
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

    async fn fake_peer(stream: DuplexStream, headless_two: bool) -> Result<()> {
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

        if headless_two {
            return complete_two(&mut input, &mut output).await;
        }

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

    async fn complete_two(input: &mut PeerIn, output: &mut PeerOut) -> Result<()> {
        let mut first_id = None;
        for (text, message, reply) in [
            (
                "Check the original thread.",
                "selected-demo-first-reply",
                "The original thread replied.",
            ),
            (
                "Continue the original thread.",
                "selected-demo-second-reply",
                "The same original thread replied again.",
            ),
        ] {
            let (id, prompt) = receive(input, "session/prompt").await?;
            if first_id.as_ref() == Some(&id)
                || prompt
                    != json!({"sessionId":PEER_SESSION,"prompt":[{"type":"text","text":text}]})
            {
                return Err("unexpected exact selected turn scope");
            }
            if first_id.is_none() {
                first_id = Some(id.clone());
            }
            output
                .write_frame(&Frame::Success {
                    id,
                    result: json!({}),
                })
                .await
                .map_err(|_| "synthetic acknowledgement")?;
            // Advance the app clock before emitting terminal facts.
            sleep(Duration::from_millis(25)).await;
            update(
                output,
                json!({
                    "sessionUpdate":"agent_message_chunk",
                    "messageId":message,
                    "content":{"type":"text","text":reply}
                }),
            )
            .await?;
            update(
                output,
                json!({
                    "sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"
                }),
            )
            .await?;
        }
        match input.read_frame().await.map_err(|_| "synthetic shutdown")? {
            None => Ok(()),
            _ => Err("unexpected third selected turn or Stop"),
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
