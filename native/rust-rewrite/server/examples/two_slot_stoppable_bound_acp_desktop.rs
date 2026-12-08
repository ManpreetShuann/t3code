//! Explicit Linux GPUI demo: two disposable synthetic ACP turns, with Stop
//! on the second. No provider process or ordinary workspace is opened.

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn main() -> std::process::ExitCode {
    eprintln!("The synthetic desktop demo needs Linux x86_64 or aarch64.");
    std::process::ExitCode::FAILURE
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use std::{path::Path, process::ExitCode};

    let mut args = std::env::args_os().skip(1);
    let (argument, mode) = match (args.next(), args.next(), args.next()) {
        (Some(flag), None, None) if flag == "--help" => {
            usage();
            return ExitCode::SUCCESS;
        }
        (Some(path), None, None) => (path, demo::Mode::Manual),
        (Some(flag), Some(path), None) if flag == "--headless" => (path, demo::Mode::Headless),
        (Some(flag), Some(path), None) if flag == "--headless-original-thread-stop" => {
            (path, demo::Mode::OriginalStop)
        }
        (Some(flag), Some(path), None) if flag == "--headless-original-thread-history" => {
            (path, demo::Mode::OriginalHistory)
        }
        (Some(flag), Some(path), None) if flag == "--headless-original-thread-two" => {
            (path, demo::Mode::OriginalTwo)
        }
        (Some(flag), Some(path), None) if flag == "--original-thread" => {
            (path, demo::Mode::OriginalWindow)
        }
        (Some(flag), Some(path), None) if flag == "--headless-original-thread-stop-two" => {
            (path, demo::Mode::OriginalTwoStop)
        }
        _ => {
            usage();
            return ExitCode::FAILURE;
        }
    };
    let result = tokio::task::LocalSet::new()
        .run_until(demo::run(Path::new(&argument), mode))
        .await;
    if let Err(error) = result {
        eprintln!("Synthetic two-turn desktop demo stopped: {error}.");
        return ExitCode::FAILURE;
    }
    if let Some(receipt) = mode.receipt() {
        print!("{receipt}");
    }
    ExitCode::SUCCESS
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn usage() {
    eprintln!(
        "Usage: two_slot_stoppable_bound_acp_desktop [--original-thread | --headless | --headless-original-thread-stop | --headless-original-thread-history | --headless-original-thread-two | --headless-original-thread-stop-two] <absolute canonical freshly built t3-native-desktop executable>"
    );
    eprintln!(
        "Send one message and wait for the canned reply. Send a second, click Stop, then close the window."
    );
    eprintln!(
        "Use --headless to verify the native client against the same disposable synthetic peer without a window."
    );
    eprintln!("Uses a disposable scratch thread and a synthetic peer, not a real provider.");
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
        services::orch_engine::{
            bound_acp_app_handoff::{
                BoundAcpAppHost, provision_generated_event_shell_bound_acp_app,
                provision_generated_event_shell_reopen_app,
                provision_generated_event_shell_two_slot_app,
                provision_generated_event_shell_two_slot_stoppable_app,
                provision_two_slot_stoppable_bound_acp_app,
            },
            bound_acp_native_history::BoundAcpNativeTurn,
            ids::ProviderInstanceId,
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
        time::timeout,
    };

    type Result<T> = std::result::Result<T, &'static str>;
    type DemoOwner = Pin<Box<dyn Future<Output = Result<Option<BoundAcpNativeTurn>>>>>;
    type PeerIn = AcpTransport<BufReader<ReadHalf<DuplexStream>>, Sink>;
    type PeerOut = AcpTransport<BufReader<Empty>, WriteHalf<DuplexStream>>;
    const MODEL: &str = "synthetic-two-slot-model";
    const SESSION: &str = "synthetic-two-slot-peer";
    #[derive(Clone, Copy)]
    pub(super) enum Mode {
        Manual,
        Headless,
        OriginalStop,
        OriginalHistory,
        OriginalTwo,
        OriginalTwoStop,
        OriginalWindow,
    }

    impl Mode {
        fn original(self) -> bool {
            matches!(
                self,
                Self::OriginalStop
                    | Self::OriginalHistory
                    | Self::OriginalTwo
                    | Self::OriginalTwoStop
                    | Self::OriginalWindow
            )
        }

        pub(super) fn receipt(self) -> Option<&'static str> {
            match self {
                Self::Manual | Self::OriginalWindow => None,
                Self::Headless => Some(HEADLESS_RECEIPT),
                Self::OriginalStop
                | Self::OriginalHistory
                | Self::OriginalTwo
                | Self::OriginalTwoStop => {
                    Some("Native client verified the original Rust thread.\n")
                }
            }
        }
    }

    const FIRST: &str = "First synthetic desktop check.";
    const SECOND: &str = "Second synthetic desktop check.";
    pub(super) const HEADLESS_RECEIPT: &str =
        "Bound ACP desktop client verified synthetic second Stop.\n";
    const CHILD_LIMIT: Duration = Duration::from_secs(110);
    const HEADLESS_LIMIT: Duration = Duration::from_secs(20);
    const HEADLESS_STARTUP_LIMIT: Duration = Duration::from_secs(4);
    const CLEANUP: Duration = Duration::from_secs(3);

    pub(super) async fn run(path: &Path, mode: Mode) -> Result<()> {
        let desktop = trusted_binary(path)?;
        let cwd = tempfile::tempdir().map_err(|_| "disposable desktop directory")?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "loopback listener")?;
        let address = listener.local_addr().map_err(|_| "loopback address")?;
        let (transport, peer_side) = duplex(4096);
        let (send_eof, receive_eof) = oneshot::channel();
        let mut peer = tokio::spawn(async move {
            fake_peer(peer_side, mode).await?;
            if matches!(mode, Mode::OriginalHistory) {
                send_eof
                    .send(())
                    .map_err(|_| "read-only reopen owner unavailable")?;
            }
            Ok::<_, &'static str>(())
        });
        let mut access = None;
        let provision = async {
            let deliver = |granted| {
                access = Some(granted);
                Ok(())
            };
            if matches!(mode, Mode::OriginalHistory) {
                provision_generated_event_shell_reopen_app(address, transport, receive_eof, deliver)
                    .await
                    .map(|(router, task)| {
                        let owner: DemoOwner = Box::pin(async move {
                            task.await
                                .map(Some)
                                .map_err(|_| "fresh read-only database proof failed")
                        });
                        (router, owner)
                    })
            } else {
                let (router, task) = if matches!(mode, Mode::OriginalTwoStop) {
                    provision_generated_event_shell_two_slot_stoppable_app(
                        address, transport, deliver,
                    )
                    .await?
                } else if matches!(mode, Mode::OriginalTwo | Mode::OriginalWindow) {
                    provision_generated_event_shell_two_slot_app(address, transport, deliver)
                        .await?
                } else if mode.original() {
                    provision_generated_event_shell_bound_acp_app(address, transport, deliver)
                        .await?
                } else {
                    provision_two_slot_stoppable_bound_acp_app(
                        BoundAcpAppHost {
                            bind: address,
                            instance: ProviderInstanceId::new("synthetic-two-slot-desktop"),
                            model: MODEL.into(),
                        },
                        transport,
                        deliver,
                    )
                    .await?
                };
                let owner: DemoOwner = Box::pin(async move {
                    task.await;
                    Ok(None)
                });
                Ok((router, owner))
            }
        };
        let provisioned = match mode {
            Mode::Manual | Mode::OriginalWindow => provision.await.ok(),
            _ => timeout(HEADLESS_STARTUP_LIMIT, provision)
                .await
                .ok()
                .and_then(std::result::Result::ok),
        };
        let Some((router, owner)) = provisioned else {
            peer.abort();
            let _ = peer.await;
            return Err("synthetic two-slot provisioning");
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
                .filter(|token| {
                    access.authorization().is_sensitive()
                        && token.len() == 64
                        && token
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                })
                .ok_or("desktop capability invalid")?;
            let second = access.second_command.as_ref().map(|id| id.as_str());
            if second.is_some() == matches!(mode, Mode::OriginalStop | Mode::OriginalHistory) {
                return Err("desktop slot scope");
            }
            let mut ids = vec![
                access.project.as_str(),
                access.thread.as_str(),
                access.command.as_str(),
            ];
            ids.extend(second);
            if access.origin != format!("http://{address}")
                || !ids.iter().enumerate().all(|(index, id)| {
                    uuid::Uuid::parse_str(id).is_ok_and(|parsed| {
                        parsed.get_version_num() == 4 && parsed.to_string() == *id
                    }) && !ids[..index].contains(id)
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
                #[serde(skip_serializing_if = "Option::is_none")]
                allow_second_stop: Option<bool>,
            }
            let mut bytes = serde_json::to_vec(&Handoff {
                address: &address.to_string(),
                bearer,
                project_id: ids[0],
                thread_id: ids[1],
                command_id: ids[2],
                second_command_id: second,
                allow_second_stop: matches!(
                    mode,
                    Mode::Manual | Mode::Headless | Mode::OriginalTwoStop
                )
                .then_some(true),
            })
            .map_err(|_| "desktop handoff encoding")?;
            drop(access);
            let launched = run_desktop(&desktop, cwd.path(), &bytes, mode).await;
            bytes.fill(0);
            launched
        }
        .await;

        let _ = shutdown.send(());
        let server_ok = matches!(timeout(CLEANUP, &mut server).await, Ok(Ok(Ok(()))));
        if !server_ok && !server.is_finished() {
            server.abort();
            let _ = server.await;
        }
        let retired = timeout(CLEANUP, &mut owner).await;
        if retired.is_err() && !owner.is_finished() {
            owner.abort();
            let _ = owner.await;
        }
        let peer_ok = matches!(timeout(CLEANUP, &mut peer).await, Ok(Ok(Ok(()))));
        if !peer_ok && !peer.is_finished() {
            peer.abort();
            let _ = peer.await;
        }
        launch?;
        if !server_ok || !peer_ok {
            return Err("synthetic demo did not finish cleanly");
        }
        let retired = retired
            .map_err(|_| "owner cleanup deadline")?
            .map_err(|_| "owner task did not finish")??;
        match (mode, retired) {
            (Mode::OriginalHistory, Some(turn))
                if turn.ordinal == 1
                    && turn.text == "Check the original thread."
                    && turn.reply == "The original thread replied." =>
            {
                println!(
                    "Verified the same original Rust database after closing its writer and peer."
                );
            }
            (Mode::OriginalHistory, _) => return Err("missing exact reopened original thread"),
            (_, None) => {}
            (_, Some(_)) => return Err("unexpected read-only reopen"),
        }
        Ok(())
    }

    fn trusted_binary(path: &Path) -> Result<PathBuf> {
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
        let metadata = canonical
            .metadata()
            .map_err(|_| "desktop executable unavailable")?;
        let mode = metadata.permissions().mode();
        if path.as_os_str() != canonical.as_os_str()
            || !metadata.is_file()
            || mode & 0o111 == 0
            || mode & 0o6022 != 0
        {
            return Err("expected a canonical unprivileged desktop executable");
        }
        Ok(canonical)
    }

    async fn run_desktop(binary: &Path, cwd: &Path, bytes: &[u8], mode: Mode) -> Result<()> {
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "desktop signal guard")?;
        let mut terminate = signal(SignalKind::terminate()).map_err(|_| "desktop signal guard")?;
        let mut command = Command::new(trusted_binary(binary)?);
        command
            .current_dir(cwd)
            .env_clear()
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let limit = match mode {
            Mode::Manual | Mode::OriginalWindow => {
                command
                    .args(["--native-projects", "--private-bound-acp-handoff-stdin"])
                    .stdout(Stdio::null());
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
                CHILD_LIMIT
            }
            _ => {
                command
                    .arg(match mode {
                        Mode::Headless => "--private-bound-acp-stop2-check-stdin",
                        Mode::OriginalStop => {
                            "--private-bound-acp-original-thread-stop-check-stdin"
                        }
                        Mode::OriginalHistory => {
                            "--private-bound-acp-original-thread-history-check-stdin"
                        }
                        Mode::OriginalTwoStop => {
                            "--private-bound-acp-original-thread-two-stop-check-stdin"
                        }
                        Mode::OriginalTwo => "--private-bound-acp-original-thread-two-check-stdin",
                        Mode::Manual | Mode::OriginalWindow => unreachable!("manual handled above"),
                    })
                    .stdout(Stdio::piped());
                HEADLESS_LIMIT
            }
        };
        let mut child = command.spawn().map_err(|_| "native desktop launch")?;
        let result = timeout(limit, async {
            let mut input = child.stdin.take().ok_or("desktop stdin pipe")?;
            input
                .write_all(bytes)
                .await
                .map_err(|_| "desktop handoff write")?;
            drop(input);
            let stdout = child.stdout.take();
            let completed = async {
                if let Some(expected) = mode.receipt() {
                    let stdout = stdout.ok_or("headless desktop stdout pipe")?;
                    let mut receipt = Vec::with_capacity(expected.len() + 1);
                    stdout
                        .take((expected.len() + 1) as u64)
                        .read_to_end(&mut receipt)
                        .await
                        .map_err(|_| "headless desktop receipt read")?;
                    if receipt.as_slice() != expected.as_bytes() {
                        return Err("headless desktop receipt mismatch");
                    }
                }
                let status = child.wait().await.map_err(|_| "desktop wait")?;
                if !status.success() {
                    return Err(match mode {
                        Mode::Manual | Mode::OriginalWindow => {
                            "desktop exit; a working Linux display is required"
                        }
                        _ => "headless desktop check failed",
                    });
                }
                Ok(())
            };
            tokio::select! {
                outcome = completed => outcome?,
                _ = interrupt.recv() => return Err("demo interrupted"),
                _ = terminate.recv() => return Err("demo interrupted"),
            }
            Ok(())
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

    async fn request(peer: &mut PeerIn, expected: &str) -> Result<Option<(RequestId, Value)>> {
        match peer.read_frame().await.map_err(|_| "synthetic request")? {
            Some(Frame::Request {
                id,
                method,
                params: Some(params),
            }) if method == expected => Ok(Some((id, params))),
            None => Ok(None),
            _ => Err("unexpected synthetic request"),
        }
    }

    async fn fake_peer(stream: DuplexStream, mode: Mode) -> Result<()> {
        let model = if mode.original() {
            "inert-dormant-model"
        } else {
            MODEL
        };
        let (read, write) = split(stream);
        let mut input = AcpTransport::new(BufReader::new(read), sink());
        let mut output = AcpTransport::new(BufReader::new(empty()), write);
        let (id, initialize) = request(&mut input, "initialize")
            .await?
            .ok_or("synthetic handshake ended early")?;
        if initialize["protocolVersion"] != 2 {
            return Err("unexpected ACP protocol");
        }
        output.write_frame(&Frame::Success {
            id, result: json!({"protocolVersion":2,"info":{"name":"two-slot-stop-demo","version":"1"}}),
        }).await.map_err(|_| "synthetic handshake")?;
        let (id, start) = request(&mut input, "session/new")
            .await?
            .ok_or("synthetic session ended early")?;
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
                result: json!({"sessionId":SESSION,"configOptions":[{
                    "configId":"model","name":"Synthetic demo","category":"model","type":"select",
                    "currentValue":model,"options":[{"value":model,"name":"Synthetic demo"}]
                }]}),
            })
            .await
            .map_err(|_| "synthetic session")?;

        let Some((first_id, first)) = request(&mut input, "session/prompt").await? else {
            return match mode {
                Mode::Manual | Mode::OriginalWindow => Ok(()),
                _ => Err("headless first prompt missing"),
            };
        };
        let prompt = match mode {
            Mode::Manual | Mode::OriginalWindow => None,
            Mode::Headless => Some(FIRST),
            _ => Some("Check the original thread."),
        };
        check_prompt(&first, prompt)?;
        acknowledge_prompt(&mut output, first_id.clone()).await?;
        let mut ready_second = None;
        if matches!(mode, Mode::OriginalWindow) {
            update(&mut output, json!({
                "sessionUpdate": "agent_message_chunk", "messageId": "synthetic-first-reply",
                "content": {"type":"text", "text":"The original thread is replying on the same local test session."}
            })).await?;
            // A framed read is not cancellation-safe. Retain and finish the
            // same future even when the canned reply's timer wins.
            let (completed, next) = {
                let pending = input.read_frame();
                tokio::pin!(pending);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {
                        update(&mut output, json!({"sessionUpdate":"state_update",
                            "state":"idle", "stopReason":"end_turn"})).await?;
                        (true, pending.await)
                    }
                    result = &mut pending => (false, result),
                }
            };
            match next.map_err(|_| "synthetic first-turn input")? {
                None => return Ok(()),
                Some(Frame::Notification { method, params })
                    if !completed
                        && method == "session/cancel"
                        && params == Some(json!({"sessionId":SESSION})) =>
                {
                    update(
                        &mut output,
                        json!({"sessionUpdate":"state_update",
                            "state":"idle", "stopReason":"cancelled"}),
                    )
                    .await?;
                    return if input
                        .read_frame()
                        .await
                        .map_err(|_| "stopped peer shutdown")?
                        .is_none()
                    {
                        Ok(())
                    } else {
                        Err("unexpected prompt after first-turn Stop")
                    };
                }
                Some(Frame::Request {
                    id,
                    method,
                    params: Some(params),
                }) if completed && method == "session/prompt" => {
                    ready_second = Some((id, params));
                }
                _ => return Err("unexpected input on the original first turn"),
            }
        } else {
            update(&mut output, json!({
            "sessionUpdate":"agent_message_chunk","messageId":"synthetic-first-reply",
            "content":{"type":"text","text":match mode { Mode::OriginalStop => "The original thread replied with a preview before Stop.", Mode::OriginalHistory | Mode::OriginalTwo | Mode::OriginalTwoStop => "The original thread replied.", _ => "Synthetic reply saved. Send one more message, then click Stop." }}
        })).await?;
            if matches!(mode, Mode::OriginalStop) {
                match input
                    .read_frame()
                    .await
                    .map_err(|_| "synthetic first Stop")?
                {
                    Some(Frame::Notification { method, params })
                        if method == "session/cancel"
                            && params == Some(json!({"sessionId":SESSION})) => {}
                    _ => return Err("expected one correlated synthetic first Stop"),
                }
                update(
                    &mut output,
                    json!({"sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"}),
                )
                .await?;
            } else {
                update(
                    &mut output,
                    json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                )
                .await?;
            }
        }
        if matches!(mode, Mode::OriginalStop | Mode::OriginalHistory) {
            return if input
                .read_frame()
                .await
                .map_err(|_| "original-thread peer shutdown")?
                .is_none()
            {
                Ok(())
            } else {
                Err("unexpected extra original-thread peer request")
            };
        }

        let second_prompt = match ready_second {
            Some(prompt) => Some(prompt),
            None => request(&mut input, "session/prompt").await?,
        };
        let Some((second_id, second)) = second_prompt else {
            return match mode {
                Mode::Manual | Mode::OriginalWindow => Ok(()),
                _ => Err("headless second prompt missing"),
            };
        };
        check_prompt(
            &second,
            match mode {
                Mode::Headless => Some(SECOND),
                Mode::OriginalTwo | Mode::OriginalTwoStop => Some("Continue the original thread."),
                _ => None,
            },
        )?;
        if second_id == first_id {
            return Err("synthetic prompt IDs must be distinct");
        }
        acknowledge_prompt(&mut output, second_id).await?;
        if matches!(mode, Mode::OriginalTwo | Mode::OriginalWindow) {
            // This disposable peer models a reply that starts on a later
            // clock tick than Start. The production projection continues to
            // reject a terminal event that cannot advance its app clock.
            tokio::time::sleep(Duration::from_millis(25)).await;
            update(&mut output, json!({
                "sessionUpdate":"agent_message_chunk", "messageId":"synthetic-original-second-reply",
                "content":{"type":"text","text":"The same original thread replied again."}
            })).await?;
            update(
                &mut output,
                json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
            )
            .await?;
            return if input
                .read_frame()
                .await
                .map_err(|_| "original two-turn shutdown")?
                .is_none()
            {
                Ok(())
            } else {
                Err("unexpected third original-thread prompt")
            };
        }
        match input.read_frame().await.map_err(|_| "synthetic Stop")? {
            // Do not manufacture a stopped result if the window simply closed.
            None => {
                return match mode {
                    Mode::Manual => Ok(()),
                    _ => Err("correlated headless Stop missing"),
                };
            }
            Some(Frame::Notification { method, params })
                if method == "session/cancel" && params == Some(json!({"sessionId":SESSION})) => {}
            _ => return Err("expected one correlated synthetic second Stop"),
        }
        update(
            &mut output,
            json!({"sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"}),
        )
        .await?;
        if input
            .read_frame()
            .await
            .map_err(|_| "synthetic shutdown")?
            .is_some()
        {
            return Err("unexpected third prompt or extra cancellation");
        }
        Ok(())
    }

    fn check_prompt(prompt: &Value, expected: Option<&str>) -> Result<()> {
        if prompt["sessionId"] != SESSION
            || !prompt["prompt"].as_array().is_some_and(|parts| {
                matches!(parts.as_slice(), [part] if part["type"] == "text"
                    && part["text"].as_str().is_some_and(|text| !text.trim().is_empty() && text.len() <= 512 && expected.is_none_or(|want| text == want)))
            })
        {
            return Err("unexpected synthetic prompt scope");
        }
        Ok(())
    }

    async fn acknowledge_prompt(peer: &mut PeerOut, id: RequestId) -> Result<()> {
        peer.write_frame(&Frame::Success {
            id,
            result: json!({}),
        })
        .await
        .map_err(|_| "synthetic prompt acknowledgement")
    }

    async fn update(peer: &mut PeerOut, data: Value) -> Result<()> {
        peer.write_frame(&Frame::Notification {
            method: "session/update".into(),
            params: Some(json!({"sessionId":SESSION,"update":data})),
        })
        .await
        .map_err(|_| "synthetic update")
    }
    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn manual_original_peer_preserves_a_pending_read_and_can_stop_first() {
            timeout(Duration::from_secs(8), async {
                for stop in [true, false] {
                    let (stream, wire) = duplex(4096);
                    let peer = tokio::spawn(fake_peer(wire, Mode::OriginalWindow));
                    let (read, write) = split(stream);
                    let mut client = AcpTransport::new(BufReader::new(read), write);
                    for (id, method, params) in [
                        ("init", "initialize", json!({"protocolVersion":2})),
                        ("open", "session/new", json!({"mcpServers":[],"cwd":"/tmp"})),
                        (
                            "first",
                            "session/prompt",
                            json!({"sessionId":SESSION,
                            "prompt":[{"type":"text","text":"First local test."}]}),
                        ),
                    ] {
                        let id = RequestId::String(id.into());
                        client
                            .write_frame(&Frame::Request {
                                id: id.clone(),
                                method: method.into(),
                                params: Some(params),
                            })
                            .await
                            .unwrap();
                        assert!(matches!(client.read_frame().await.unwrap(),
                            Some(Frame::Success {id: got, ..}) if got == id));
                    }
                    assert!(matches!(client.read_frame().await.unwrap(),
                        Some(Frame::Notification { params: Some(params), .. })
                            if params["update"]["sessionUpdate"] == "agent_message_chunk"));
                    if stop {
                        client
                            .write_frame(&Frame::Notification {
                                method: "session/cancel".into(),
                                params: Some(json!({"sessionId":SESSION})),
                            })
                            .await
                            .unwrap();
                    }
                    let reason = if stop { "cancelled" } else { "end_turn" };
                    assert!(matches!(client.read_frame().await.unwrap(),
                        Some(Frame::Notification { params: Some(params), .. })
                            if params["update"]["stopReason"] == reason));
                    if !stop {
                        let id = RequestId::String("second".into());
                        client
                            .write_frame(&Frame::Request {
                                id: id.clone(),
                                method: "session/prompt".into(),
                                params: Some(json!({
                                    "sessionId": SESSION,
                                    "prompt": [{"type":"text","text":"Second local test."}]
                                })),
                            })
                            .await
                            .unwrap();
                        assert!(matches!(client.read_frame().await.unwrap(),
                            Some(Frame::Success {id: got, ..}) if got == id));
                        assert!(matches!(client.read_frame().await.unwrap(),
                            Some(Frame::Notification { params: Some(params), .. })
                                if params["update"]["sessionUpdate"] == "agent_message_chunk"));
                        assert!(matches!(client.read_frame().await.unwrap(),
                            Some(Frame::Notification { params: Some(params), .. })
                                if params["update"]["stopReason"] == "end_turn"));
                    }
                    drop(client);
                    peer.await.unwrap().unwrap();
                }
            })
            .await
            .unwrap();
        }
    }
}
