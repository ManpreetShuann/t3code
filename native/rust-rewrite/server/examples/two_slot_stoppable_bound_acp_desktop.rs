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
    use std::{
        path::{Path, PathBuf},
        process::ExitCode,
    };

    let mut args = std::env::args_os().skip(1);
    let mut save = None;
    let (argument, mode, title) = match (args.next(), args.next(), args.next(), args.next()) {
        (Some(flag), None, None, None) if flag == "--help" => {
            usage();
            return ExitCode::SUCCESS;
        }
        (Some(path), None, None, None) => (path, demo::Mode::Manual, None),
        (Some(flag), Some(path), None, None) if flag == "--headless" => {
            (path, demo::Mode::Headless, None)
        }
        (Some(flag), Some(path), None, None) if flag == "--headless-original-thread-stop" => {
            (path, demo::Mode::OriginalStop, None)
        }
        (Some(flag), Some(path), None, None) if flag == "--headless-original-thread-history" => {
            (path, demo::Mode::OriginalHistory, None)
        }
        (Some(flag), Some(path), None, None) if flag == "--headless-original-thread-two" => {
            (path, demo::Mode::OriginalTwo, None)
        }
        (Some(flag), Some(path), None, None) if flag == "--original-thread" => {
            (path, demo::Mode::OriginalWindow, None)
        }
        (Some(flag), Some(path), None, None) if flag == "--headless-original-thread-stop-two" => {
            (path, demo::Mode::OriginalTwoStop, None)
        }
        (Some(flag), Some(path), None, None) if flag == "--original-thread-reopen" => {
            (path, demo::Mode::OriginalWindowReopen, None)
        }
        (Some(flag), Some(directory), Some(path), None)
            if flag == "--save-original-transcript"
                || flag == "--headless-save-original-transcript"
                || flag == "--headless-save-original-transcript-two" =>
        {
            let directory = PathBuf::from(directory);
            if !directory.is_absolute() {
                eprintln!("Choose an absolute path for a new private archive directory.");
                return ExitCode::FAILURE;
            }
            save = Some(directory);
            let mode = if flag == "--headless-save-original-transcript-two" {
                demo::Mode::OriginalTwoArchive
            } else if flag == "--headless-save-original-transcript" {
                demo::Mode::OriginalHistory
            } else {
                demo::Mode::OriginalWindowReopen
            };
            (path, mode, None)
        }
        (Some(flag), Some(directory), Some(path), None)
            if flag == "--open-original-transcript"
                || flag == "--headless-open-original-transcript" =>
        {
            let headless = flag == "--headless-open-original-transcript";
            return match demo::open_preview(Path::new(&directory), Path::new(&path), headless).await
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Could not open the archived preview: {error}.");
                    ExitCode::FAILURE
                }
            };
        }
        (Some(flag), Some(title), Some(path), None) if flag == "--new-thread" => {
            let Some(title) = title.to_str().and_then(demo::checked_title) else {
                eprintln!("Use a plain, nonempty thread title of at most 160 UTF-8 bytes.");
                return ExitCode::FAILURE;
            };
            (path, demo::Mode::OriginalWindow, Some(title))
        }
        (Some(flag), Some(path), None, None) if flag == "--headless-new-thread" => {
            let Some(title) = demo::checked_title("A new native preview thread") else {
                return ExitCode::FAILURE;
            };
            (path, demo::Mode::CreatedTitle, Some(title))
        }
        (Some(flag), Some(path), None, None) if flag == "--pick-new-thread" => {
            match demo::pick_title(Path::new(&path)).await {
                Ok(Some(title)) => (path, demo::Mode::OriginalWindow, Some(title)),
                Ok(None) => return ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Could not choose a thread title: {error}.");
                    return ExitCode::FAILURE;
                }
            }
        }
        _ => {
            usage();
            return ExitCode::FAILURE;
        }
    };
    let result = tokio::task::LocalSet::new()
        .run_until(demo::run(
            Path::new(&argument),
            mode,
            title,
            save.as_deref(),
        ))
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
        "Usage: two_slot_stoppable_bound_acp_desktop [--original-thread | --original-thread-reopen | --headless | --headless-original-thread-stop | --headless-original-thread-history | --headless-original-thread-two | --headless-original-thread-stop-two] <absolute canonical freshly built t3-native-desktop executable>"
    );
    eprintln!(
        "Send one message and wait for the canned reply. Send a second, click Stop, then close the window."
    );
    eprintln!(
        "Use --headless to verify the native client against the same disposable synthetic peer without a window."
    );
    eprintln!("--new-thread <title> <desktop path> creates a titled original preview thread.");
    eprintln!("--pick-new-thread <desktop path> opens a title dialog before creating the preview.");
    eprintln!(
        "--headless-new-thread <desktop path> verifies a titled creation with the native client."
    );
    eprintln!(
        "--save-original-transcript <new private archive directory> <desktop path> saves one completed synthetic preview."
    );
    eprintln!(
        "--open-original-transcript <existing private archive directory> <desktop path> opens only the saved display text."
    );
    eprintln!("Prefix either save or open mode with --headless- to check it without a window.");
    eprintln!(
        "--headless-save-original-transcript-two <new private archive directory> <desktop path> saves both completed simulated turns."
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
    use t3_native_protocol::{RETAINED_PREVIEW_MAX_JSON_BYTES, RetainedPreviewTranscriptV2};
    use t3_native_server::{
        acp_transport::{AcpTransport, Frame, RequestId},
        retained_preview_transcript,
        services::orch_engine::{
            bound_acp_app_handoff::{
                BoundAcpAppHost, EventShellPreviewTitle,
                provision_generated_event_shell_bound_acp_app,
                provision_generated_event_shell_reopen_app,
                provision_generated_event_shell_two_slot_history_app,
                provision_generated_event_shell_two_slot_stoppable_app,
                provision_titled_event_shell_bound_acp_app,
                provision_titled_event_shell_two_slot_stoppable_app,
                provision_two_slot_stoppable_bound_acp_app,
            },
            bound_acp_event_shell_reopen::EventShellReopenedTranscript,
            bound_acp_retained_http::provision_reopened_event_shell_readonly,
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
        time::timeout,
    };

    type Result<T> = std::result::Result<T, &'static str>;
    type DemoOwner = Pin<Box<dyn Future<Output = Result<Option<EventShellReopenedTranscript>>>>>;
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
        OriginalTwoArchive,
        OriginalTwoStop,
        OriginalWindow,
        OriginalWindowReopen,
        CreatedTitle,
    }

    impl Mode {
        fn original(self) -> bool {
            matches!(
                self,
                Self::OriginalStop
                    | Self::OriginalHistory
                    | Self::OriginalTwo
                    | Self::OriginalTwoArchive
                    | Self::OriginalTwoStop
                    | Self::OriginalWindow
                    | Self::OriginalWindowReopen
                    | Self::CreatedTitle
            )
        }

        pub(super) fn receipt(self) -> Option<&'static str> {
            match self {
                Self::Manual
                | Self::OriginalWindow
                | Self::OriginalWindowReopen
                | Self::OriginalTwoArchive => None,
                Self::Headless => Some(HEADLESS_RECEIPT),
                Self::OriginalStop
                | Self::OriginalHistory
                | Self::OriginalTwo
                | Self::OriginalTwoStop
                | Self::CreatedTitle => Some("Native client verified the original Rust thread.\n"),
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

    pub(super) fn checked_title(title: &str) -> Option<EventShellPreviewTitle> {
        EventShellPreviewTitle::new(title).ok()
    }

    const TITLE_BYTES: usize = 160;
    fn parse_title_record(bytes: &[u8]) -> Result<Option<EventShellPreviewTitle>> {
        if bytes.is_empty() {
            return Ok(None);
        }
        let body = bytes.strip_suffix(b"\n").ok_or("incomplete title record")?;
        if body.len() > TITLE_BYTES || body.contains(&b'\n') || body.contains(&b'\r') {
            return Err("invalid title record");
        }
        std::str::from_utf8(body)
            .ok()
            .and_then(checked_title)
            .map(Some)
            .ok_or("invalid title record")
    }

    pub(super) async fn pick_title(binary: &Path) -> Result<Option<EventShellPreviewTitle>> {
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "title signal guard")?;
        let mut terminate = signal(SignalKind::terminate()).map_err(|_| "title signal guard")?;
        let cwd = tempfile::tempdir().map_err(|_| "disposable title directory")?;
        let mut command = Command::new(trusted_binary(binary)?);
        command
            .arg("--private-original-new-thread-title-window")
            .current_dir(cwd.path())
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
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
        let mut child = command.spawn().map_err(|_| "native title dialog launch")?;
        let result = timeout(CHILD_LIMIT, async {
            let completed = async {
                let stdout = child.stdout.take().ok_or("title stdout pipe")?;
                let mut record = Vec::with_capacity(TITLE_BYTES + 2);
                stdout
                    .take((TITLE_BYTES + 2) as u64)
                    .read_to_end(&mut record)
                    .await
                    .map_err(|_| "title dialog output read")?;
                let title = parse_title_record(&record)?;
                if child
                    .wait()
                    .await
                    .map_err(|_| "title dialog exit")?
                    .success()
                {
                    Ok(title)
                } else {
                    Err("native title dialog failed")
                }
            };
            tokio::select! {
                outcome = completed => outcome,
                _ = interrupt.recv() => Err("title dialog interrupted"),
                _ = terminate.recv() => Err("title dialog interrupted"),
            }
        })
        .await;
        if !child.try_wait().is_ok_and(|status| status.is_some()) {
            timeout(CLEANUP, child.kill())
                .await
                .map_err(|_| "title dialog reap deadline")?
                .map_err(|_| "title dialog reap")?;
        }
        result.unwrap_or(Err("title dialog deadline"))
    }

    pub(super) async fn run(
        path: &Path,
        mode: Mode,
        title: Option<EventShellPreviewTitle>,
        save: Option<&Path>,
    ) -> Result<()> {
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
            if matches!(mode, Mode::OriginalHistory | Mode::OriginalWindowReopen) {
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
            if matches!(mode, Mode::OriginalHistory | Mode::OriginalWindowReopen) {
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
                let (router, task) = if let Some(title) = title {
                    match mode {
                        Mode::OriginalWindow => {
                            provision_titled_event_shell_two_slot_stoppable_app(
                                address, transport, title, deliver,
                            )
                            .await?
                        }
                        Mode::CreatedTitle => {
                            provision_titled_event_shell_bound_acp_app(
                                address, transport, title, deliver,
                            )
                            .await?
                        }
                        _ => {
                            return Err(t3_native_server::services::orchestration::db::StoreError(
                                "invalid titled preview mode".into(),
                            ));
                        }
                    }
                } else if matches!(mode, Mode::OriginalTwoStop | Mode::OriginalWindow) {
                    provision_generated_event_shell_two_slot_stoppable_app(
                        address, transport, deliver,
                    )
                    .await?
                } else if matches!(mode, Mode::OriginalTwo | Mode::OriginalTwoArchive) {
                    provision_generated_event_shell_two_slot_history_app(
                        address, transport, deliver,
                    )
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
            Mode::Manual | Mode::OriginalWindow | Mode::OriginalWindowReopen => {
                provision.await.ok()
            }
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
            if second.is_some()
                == matches!(
                    mode,
                    Mode::OriginalStop
                        | Mode::OriginalHistory
                        | Mode::OriginalWindowReopen
                        | Mode::CreatedTitle
                )
            {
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
                    Mode::Manual | Mode::Headless | Mode::OriginalTwoStop | Mode::OriginalWindow
                )
                .then_some(true),
            })
            .map_err(|_| "desktop handoff encoding")?;
            let live_ids = (
                access.project.as_str().to_owned(),
                access.thread.as_str().to_owned(),
                access.command.clone(),
            );
            drop(access);
            let launched = run_desktop(&desktop, cwd.path(), &bytes, mode).await;
            bytes.fill(0);
            launched.map(|capture| (live_ids, capture))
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
        let (live_scope, capture) = launch?;
        if !server_ok || !peer_ok {
            return Err("synthetic demo did not finish cleanly");
        }
        let retired = retired
            .map_err(|_| "owner cleanup deadline")?
            .map_err(|_| "owner task did not finish")??;
        if matches!(mode, Mode::OriginalTwoArchive) {
            let directory = save.ok_or("two-turn preview needs a new private archive directory")?;
            if retired.is_some() {
                return Err("unexpected read-only reopen for the two-turn snapshot");
            }
            let record = capture.ok_or("missing verified two-turn snapshot")?;
            retained_preview_transcript::write_new_two(directory, &record)?;
            println!("Both completed synthetic turns saved to the new private archive.");
            return Ok(());
        }
        if let Some(directory) = save {
            if !matches!(mode, Mode::OriginalHistory | Mode::OriginalWindowReopen) {
                return Err("saved preview requires the retired original chat mode");
            }
            let exact = retired.ok_or("no completed original preview to save")?;
            let turn = exact.turn();
            if turn.ordinal != 1
                || (matches!(mode, Mode::OriginalHistory)
                    && (turn.text != "Check the original thread."
                        || turn.reply != "The original thread replied."))
            {
                return Err("retired preview did not match the exact completed scope");
            }
            let record = exact.display_export()?;
            retained_preview_transcript::write_new(directory, &record)?;
            println!("Completed synthetic preview saved to the new private archive.");
            return Ok(());
        }
        match (mode, retired) {
            (Mode::OriginalHistory, Some(turn))
                if turn.turn().ordinal == 1
                    && turn.turn().text == "Check the original thread."
                    && turn.turn().reply == "The original thread replied." =>
            {
                run_reopened_viewer(&desktop, cwd.path(), turn, live_scope, true).await?;
                println!(
                    "Verified the same original Rust database after closing its writer and peer."
                );
            }
            (Mode::OriginalWindowReopen, Some(turn)) => {
                run_reopened_viewer(&desktop, cwd.path(), turn, live_scope, false).await?;
            }
            (Mode::OriginalHistory | Mode::OriginalWindowReopen, _) => {
                return Err("missing exact reopened original thread");
            }
            (_, None) => {}
            (_, Some(_)) => return Err("unexpected read-only reopen"),
        }
        Ok(())
    }

    pub(super) async fn open_preview(
        directory: &Path,
        desktop: &Path,
        headless: bool,
    ) -> Result<()> {
        let desktop = trusted_binary(desktop)?;
        use retained_preview_transcript::RetainedPreviewArchive;
        let bytes = match retained_preview_transcript::read_archive(directory)? {
            RetainedPreviewArchive::One(transcript) => serde_json::to_vec(&transcript),
            RetainedPreviewArchive::Two(transcript) => serde_json::to_vec(&transcript),
        }
        .map_err(|_| "archived preview encoding")?;
        if bytes.len() > RETAINED_PREVIEW_MAX_JSON_BYTES {
            return Err("archived preview size");
        }
        let cwd = tempfile::tempdir().map_err(|_| "archived preview directory")?;
        // This mode creates no catalog, socket, provider or launch credential.
        run_saved_child(&desktop, cwd.path(), &bytes, headless, true).await?;
        if headless {
            println!("Native viewer verified the archived preview offline.");
        }
        Ok(())
    }

    async fn run_reopened_viewer(
        desktop: &Path,
        cwd: &Path,
        transcript: EventShellReopenedTranscript,
        (project, thread, expected): (String, String, CommandId),
        headless: bool,
    ) -> Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "saved transcript listener")?;
        let bind = listener
            .local_addr()
            .map_err(|_| "saved transcript address")?;
        let mut access = None;
        let router =
            provision_reopened_event_shell_readonly(bind, transcript, expected.clone(), |grant| {
                access = Some(grant);
                Ok(())
            })
            .map_err(|_| "saved transcript viewer scope")?;
        let access = access.ok_or("saved transcript capability missing")?;
        if access.origin != format!("http://{bind}")
            || access.project.as_str() != project
            || access.thread.as_str() != thread
            || access.command != expected
        {
            return Err("saved transcript capability scope");
        }
        let token = access
            .authorization()
            .to_str()
            .ok()
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|token| token.len() == 64 && access.authorization().is_sensitive())
            .ok_or("saved transcript capability invalid")?;
        let mut record = serde_json::to_vec(&json!({
            "origin": access.origin, "token":token, "projectId":project,
            "threadId":thread,"commandId":expected.as_str()
        }))
        .map_err(|_| "saved transcript handoff encoding")?;
        drop(access);
        let (stop, shutdown) = oneshot::channel();
        let mut listener_task = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = shutdown.await;
                })
                .await
        });
        let result = run_saved_child(desktop, cwd, &record, headless, false).await;
        record.fill(0);
        let _ = stop.send(());
        let clean = matches!(timeout(CLEANUP, &mut listener_task).await, Ok(Ok(Ok(()))));
        if !clean && !listener_task.is_finished() {
            listener_task.abort();
            let _ = listener_task.await;
        }
        result?;
        if clean {
            Ok(())
        } else {
            Err("saved transcript listener shutdown")
        }
    }

    async fn run_saved_child(
        binary: &Path,
        cwd: &Path,
        record: &[u8],
        headless: bool,
        offline: bool,
    ) -> Result<()> {
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "viewer signal guard")?;
        let mut terminate = signal(SignalKind::terminate()).map_err(|_| "viewer signal guard")?;
        let mut command = Command::new(trusted_binary(binary)?);
        command
            .current_dir(cwd)
            .env_clear()
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let limit = if headless {
            command
                .arg(if offline {
                    "--private-preview-archive-check-stdin"
                } else {
                    "--private-original-reopened-viewer-check-stdin"
                })
                .stdout(Stdio::piped());
            HEADLESS_LIMIT
        } else {
            command
                .arg(if offline {
                    "--private-preview-archive-stdin"
                } else {
                    "--retained-bound-acp-stdin"
                })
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
        };
        let mut child = command.spawn().map_err(|_| "native saved viewer launch")?;
        let result = timeout(limit, async {
            let mut input = child.stdin.take().ok_or("viewer stdin pipe")?;
            input
                .write_all(record)
                .await
                .map_err(|_| "viewer handoff write")?;
            drop(input);
            let completed = async {
                if headless {
                    let stdout = child.stdout.take().ok_or("viewer stdout pipe")?;
                    let receipt: &[u8] = if offline {
                        b"Native offline preview transcript accepted.\n"
                    } else {
                        b"Native read-only viewer verified the original saved reply.\n"
                    };
                    let mut buf = Vec::with_capacity(receipt.len() + 1);
                    stdout
                        .take((receipt.len() + 1) as u64)
                        .read_to_end(&mut buf)
                        .await
                        .map_err(|_| "viewer receipt read")?;
                    if buf.as_slice() != receipt {
                        return Err("viewer receipt mismatch");
                    }
                }
                if child.wait().await.map_err(|_| "viewer exit")?.success() {
                    Ok(())
                } else {
                    Err("native saved viewer failed")
                }
            };
            tokio::select! {
                outcome = completed => outcome,
                _ = interrupt.recv() => Err("viewer interrupted"),
                _ = terminate.recv() => Err("viewer interrupted"),
            }
        })
        .await;
        if !child.try_wait().is_ok_and(|status| status.is_some()) {
            timeout(CLEANUP, child.kill())
                .await
                .map_err(|_| "viewer reap deadline")?
                .map_err(|_| "viewer reap")?;
        }
        result.unwrap_or(Err("saved viewer deadline"))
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

    async fn run_desktop(
        binary: &Path,
        cwd: &Path,
        bytes: &[u8],
        mode: Mode,
    ) -> Result<Option<RetainedPreviewTranscriptV2>> {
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
            Mode::Manual | Mode::OriginalWindow | Mode::OriginalWindowReopen => {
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
                        Mode::CreatedTitle => "--private-original-created-title-check-stdin",
                        Mode::OriginalTwoStop => {
                            "--private-bound-acp-original-thread-two-stop-check-stdin"
                        }
                        Mode::OriginalTwo => "--private-bound-acp-original-thread-two-check-stdin",
                        Mode::OriginalTwoArchive => {
                            "--private-bound-acp-original-thread-two-archive-stdin"
                        }
                        Mode::Manual | Mode::OriginalWindow | Mode::OriginalWindowReopen => {
                            unreachable!("manual handled above")
                        }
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
                let capture = if matches!(mode, Mode::OriginalTwoArchive) {
                    let stdout = stdout.ok_or("two-turn desktop snapshot pipe")?;
                    let mut record = Vec::new();
                    stdout
                        .take((RETAINED_PREVIEW_MAX_JSON_BYTES + 1) as u64)
                        .read_to_end(&mut record)
                        .await
                        .map_err(|_| "two-turn desktop snapshot read")?;
                    Some(exact_two_turn_capture(&record)?)
                } else {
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
                    None
                };
                let status = child.wait().await.map_err(|_| "desktop wait")?;
                if !status.success() {
                    return Err(match mode {
                        Mode::Manual | Mode::OriginalWindow | Mode::OriginalWindowReopen => {
                            "desktop exit; a working Linux display is required"
                        }
                        _ => "headless desktop check failed",
                    });
                }
                Ok(capture)
            };
            tokio::select! {
                outcome = completed => outcome,
                _ = interrupt.recv() => Err("demo interrupted"),
                _ = terminate.recv() => Err("demo interrupted"),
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

    fn exact_two_turn_capture(bytes: &[u8]) -> Result<RetainedPreviewTranscriptV2> {
        let capture =
            RetainedPreviewTranscriptV2::decode(bytes, |bytes| serde_json::from_slice(bytes))?;
        let [first, second] = capture.turns();
        if capture.title() != "Original Rust thread"
            || first.prompt() != "Check the original thread."
            || first.reply() != "The original thread replied."
            || second.prompt() != "Continue the original thread."
            || second.reply() != "The same original thread replied again."
        {
            return Err("captured preview did not match the exact simulated conversation");
        }
        Ok(capture)
    }

    #[cfg(test)]
    mod capture_tests {
        use super::*;

        #[test]
        fn archive_capture_requires_one_exact_disposable_pair() {
            let mut record = json!({
                "formatVersion": 2,
                "title": "Original Rust thread",
                "turns": [
                    {"prompt":"Check the original thread.", "reply":"The original thread replied.", "completedAt":"2026-12-08T00:00:00.000Z"},
                    {"prompt":"Continue the original thread.", "reply":"The same original thread replied again.", "completedAt":"2026-12-08T00:00:01.000Z"}
                ]
            });
            let bytes = serde_json::to_vec(&record).unwrap();
            assert!(exact_two_turn_capture(&bytes).is_ok());
            assert!(
                exact_two_turn_capture(&[bytes.as_slice(), bytes.as_slice()].concat()).is_err()
            );
            record["turns"][1]["reply"] = json!("Other text");
            assert!(exact_two_turn_capture(&serde_json::to_vec(&record).unwrap()).is_err());
        }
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
                Mode::Manual | Mode::OriginalWindow | Mode::OriginalWindowReopen => Ok(()),
                _ => Err("headless first prompt missing"),
            };
        };
        let prompt = match mode {
            Mode::Manual | Mode::OriginalWindow | Mode::OriginalWindowReopen => None,
            Mode::Headless => Some(FIRST),
            _ => Some("Check the original thread."),
        };
        check_prompt(&first, prompt)?;
        acknowledge_prompt(&mut output, first_id.clone()).await?;
        let mut ready_second = None;
        if matches!(mode, Mode::OriginalWindow | Mode::OriginalWindowReopen) {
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
                }) if completed
                    && !matches!(mode, Mode::OriginalWindowReopen)
                    && method == "session/prompt" =>
                {
                    ready_second = Some((id, params));
                }
                _ => return Err("unexpected input on the original first turn"),
            }
        } else {
            update(&mut output, json!({
            "sessionUpdate":"agent_message_chunk","messageId":"synthetic-first-reply",
            "content":{"type":"text","text":match mode { Mode::OriginalStop => "The original thread replied with a preview before Stop.", Mode::OriginalHistory | Mode::OriginalTwo | Mode::OriginalTwoArchive | Mode::OriginalTwoStop | Mode::CreatedTitle => "The original thread replied.", _ => "Synthetic reply saved. Send one more message, then click Stop." }}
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
        if matches!(
            mode,
            Mode::OriginalStop | Mode::OriginalHistory | Mode::CreatedTitle
        ) {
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
                Mode::OriginalTwo | Mode::OriginalTwoArchive | Mode::OriginalTwoStop => {
                    Some("Continue the original thread.")
                }
                _ => None,
            },
        )?;
        if second_id == first_id {
            return Err("synthetic prompt IDs must be distinct");
        }
        acknowledge_prompt(&mut output, second_id).await?;
        if matches!(mode, Mode::OriginalWindow) {
            return finish_original_second_window(&mut input, &mut output).await;
        }
        if matches!(mode, Mode::OriginalTwo | Mode::OriginalTwoArchive) {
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

    async fn finish_original_second_window(input: &mut PeerIn, output: &mut PeerOut) -> Result<()> {
        let (completed, next) = {
            // Preserve the read even if the canned reply's timer wins.
            let pending = input.read_frame();
            tokio::pin!(pending);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(3)) => {
                    update(output, json!({
                        "sessionUpdate":"agent_message_chunk","messageId":"synthetic-original-second-reply",
                        "content":{"type":"text","text":"The same original thread replied again."}
                    })).await?;
                    update(output, json!({
                        "sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"
                    })).await?;
                    (true, pending.await)
                }
                result = &mut pending => (false, result),
            }
        };
        match next.map_err(|_| "synthetic second-turn input")? {
            None => Ok(()),
            Some(Frame::Notification { method, params })
                if !completed
                    && method == "session/cancel"
                    && params == Some(json!({"sessionId": SESSION})) =>
            {
                update(
                    output,
                    json!({
                        "sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"
                    }),
                )
                .await?;
                if input
                    .read_frame()
                    .await
                    .map_err(|_| "stopped peer shutdown")?
                    .is_none()
                {
                    Ok(())
                } else {
                    Err("unexpected prompt after second-turn Stop")
                }
            }
            _ => Err("unexpected input on the original second turn"),
        }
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

        #[test]
        fn user_title_is_checked_before_starting_any_peer() {
            assert!(checked_title("A new native preview thread").is_some());
            assert!(checked_title("").is_none());
            assert!(checked_title("thread\nother").is_none());
            assert!(checked_title("é".repeat(81).as_str()).is_none());
        }

        #[test]
        fn title_dialog_transfers_one_bounded_line_or_cancels() {
            assert!(matches!(parse_title_record(b""), Ok(None)));
            assert!(matches!(
                parse_title_record(b"A new native thread\n"),
                Ok(Some(_))
            ));
            assert!(parse_title_record(b"partial").is_err());
            assert!(parse_title_record(b"two\nselections\n").is_err());
            assert!(parse_title_record(b" title\n").is_err());
            assert!(parse_title_record(&[b'x'; TITLE_BYTES + 2]).is_err());
        }

        #[tokio::test]
        async fn manual_original_peer_preserves_pending_reads_and_can_stop_either_turn() {
            timeout(Duration::from_secs(16), async {
                for stop in [1, 2, 0] {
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
                    if stop == 1 {
                        client
                            .write_frame(&Frame::Notification {
                                method: "session/cancel".into(),
                                params: Some(json!({"sessionId":SESSION})),
                            })
                            .await
                            .unwrap();
                    }
                    let reason = if stop == 1 { "cancelled" } else { "end_turn" };
                    assert!(matches!(client.read_frame().await.unwrap(),
                        Some(Frame::Notification { params: Some(params), .. })
                            if params["update"]["stopReason"] == reason));
                    if stop != 1 {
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
                        if stop == 2 {
                            client
                                .write_frame(&Frame::Notification {
                                    method: "session/cancel".into(),
                                    params: Some(json!({"sessionId":SESSION})),
                                })
                                .await
                                .unwrap();
                        } else {
                            assert!(matches!(client.read_frame().await.unwrap(),
                                Some(Frame::Notification { params: Some(params), .. })
                                    if params["update"]["sessionUpdate"] == "agent_message_chunk"));
                        }
                        let reason = if stop == 2 { "cancelled" } else { "end_turn" };
                        assert!(matches!(client.read_frame().await.unwrap(),
                            Some(Frame::Notification { params: Some(params), .. })
                                if params["update"]["stopReason"] == reason));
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
