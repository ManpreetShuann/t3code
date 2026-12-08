//! Explicit application demo. Serves ephemeral IPv4 loopback listeners and
//! talks only to a canned ACP V2 peer over in-memory duplex I/O.
//! No capability, workspace path, or request/response dump is printed.

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("The isolated ACP demo requires Unix scratch storage.");
    std::process::ExitCode::FAILURE
}

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use std::{process::ExitCode, time::Duration};

    let mut args = std::env::args_os().skip(1);
    let mode = match (args.next(), args.next(), args.next()) {
        (None, None, None) => demo::Mode::Headless,
        (Some(arg), None, None) if arg == "--retained-readonly" => demo::Mode::RetainedReadonly,
        #[cfg(target_os = "linux")]
        (Some(arg), Some(path), None) if arg == "--retained-viewer" => {
            let Ok(binary) = demo::trusted_viewer(&std::path::PathBuf::from(path)) else {
                eprintln!(
                    "Use the absolute canonical path to a trusted, locally built t3-native-desktop executable."
                );
                return ExitCode::FAILURE;
            };
            demo::Mode::RetainedViewer(binary)
        }
        _ => {
            #[cfg(target_os = "linux")]
            eprintln!(
                "Usage: bound_acp_local_session [--retained-readonly | --retained-viewer <absolute t3-native-desktop path>]"
            );
            #[cfg(not(target_os = "linux"))]
            eprintln!("Usage: bound_acp_local_session [--retained-readonly]");
            return ExitCode::FAILURE;
        }
    };
    let deadline = if mode.viewer() { 115 } else { 15 };
    let success = mode.success();
    let result = tokio::time::timeout(
        Duration::from_secs(deadline),
        tokio::task::LocalSet::new().run_until(demo::run(mode)),
    )
    .await;
    match result {
        Ok(Ok(())) => {
            println!("{success}");
            ExitCode::SUCCESS
        }
        Ok(Err(stage)) => {
            eprintln!("Synthetic native ACP session failed: {stage}.");
            ExitCode::FAILURE
        }
        Err(_) => {
            eprintln!("Synthetic native ACP session exceeded its deadline.");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
mod demo {
    use std::{future::Future, net::SocketAddr, time::Duration};
    #[cfg(target_os = "linux")]
    use std::{
        os::unix::fs::PermissionsExt as _,
        path::{Path, PathBuf},
        process::Stdio,
    };

    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    #[cfg(target_os = "linux")]
    use serde::Serialize;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    #[cfg(target_os = "linux")]
    use t3_native_server::services::orch_engine::{
        bound_acp_owned_store::BoundAcpRetainedArtifact,
        bound_acp_retained_http::provision_retained_bound_acp_readonly,
    };
    use t3_native_server::{
        acp_transport::{AcpTransport, Frame, RequestId},
        services::orch_engine::{
            bound_acp_app_handoff::{
                BoundAcpAppAccess, BoundAcpAppHost, provision_bound_acp_app_with_original_projects,
                provision_retained_bound_acp_app,
            },
            bound_acp_retained_snapshot::read_retained_bound_acp_completed_snapshot,
            ids::{CommandId, ProviderInstanceId},
        },
    };
    use tokio::{
        io::{
            AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf, duplex,
            split,
        },
        net::{TcpListener, TcpStream},
        sync::oneshot,
    };

    type Result<T> = std::result::Result<T, &'static str>;
    type Peer = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;
    const MODEL: &str = "scratch-demo-model";
    const PEER_SESSION: &str = "scratch-demo-peer-session";
    const PROMPT: &str = "Show one disposable ACP turn.";
    const REPLY: &str = "One verified reply from the in-memory demo peer.";
    const MAX_RESPONSE_BYTES: u64 = 32 * 1024;
    // This disposable DB has one stream: intake, root start including
    // attachment, Running provider turn, and final message/item/settlement.
    const COMPLETED_EVENT_WATERMARK: u64 = 7 + 6 + 1 + 7;

    pub enum Mode {
        Headless,
        RetainedReadonly,
        #[cfg(target_os = "linux")]
        RetainedViewer(PathBuf),
    }

    impl Mode {
        pub fn viewer(&self) -> bool {
            match self {
                #[cfg(target_os = "linux")]
                Self::RetainedViewer(_) => true,
                Self::Headless | Self::RetainedReadonly => false,
            }
        }

        pub fn success(&self) -> &'static str {
            match self {
                Self::Headless => {
                    "Synthetic native ACP session passed: private catalogs, Send, original bounded snapshot and history, no replay."
                }
                Self::RetainedReadonly => {
                    "Synthetic ACP session passed: after clean shutdown, a read-only reopen matched the completed snapshot and refused a wrong command."
                }
                #[cfg(target_os = "linux")]
                Self::RetainedViewer(_) => {
                    "Synthetic ACP retired cleanly; the separately hosted read-only desktop viewer exited."
                }
            }
        }
    }

    pub async fn run(mode: Mode) -> Result<()> {
        let fixture_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "loopback listen")?;
        let bind = listener.local_addr().map_err(|_| "loopback address")?;
        let (wire, peer) = duplex(4096);
        let (allow_reply, reply_gate) = oneshot::channel();
        let peer_job = tokio::spawn(fake_peer(peer, reply_gate));
        let host = BoundAcpAppHost {
            bind,
            instance: ProviderInstanceId::new("scratch-demo-acp"),
            model: MODEL.into(),
        };
        let mut access = None;
        if !matches!(mode, Mode::Headless) {
            let (router, actor) = tokio::time::timeout_at(
                fixture_deadline,
                provision_retained_bound_acp_app(host, wire, |scoped| {
                    access = Some(scoped);
                    Ok(())
                }),
            )
            .await
            .map_err(|_| "retained bound app provisioning deadline")?
            .map_err(|_| "retained bound app provisioning")?;
            let access = access.ok_or("app capability missing")?;
            let (completed, artifact) = tokio::time::timeout_at(
                fixture_deadline,
                exercise_server(listener, router, actor, &access, allow_reply),
            )
            .await
            .map_err(|_| "retained bound app shutdown deadline")??;
            let artifact = artifact.map_err(|_| "retained artifact unavailable after shutdown")?;
            tokio::time::timeout_at(fixture_deadline, peer_job)
                .await
                .map_err(|_| "synthetic peer shutdown deadline")?
                .map_err(|_| "synthetic peer task")??;
            // No listener, actor, or peer remains. This is a new read-only
            // SQLite connection after clean owner shutdown, not a crash or
            // process-restart test.
            let reopened = read_retained_bound_acp_completed_snapshot(&artifact, &access.command)
                .map_err(|_| "retained read-only snapshot")?;
            if reopened != completed {
                return Err("retained snapshot differs after clean read-only reopen");
            }
            let wrong = CommandId::new(uuid::Uuid::new_v4().to_string());
            if wrong == access.command
                || read_retained_bound_acp_completed_snapshot(&artifact, &wrong).is_ok()
            {
                return Err("retained read accepted another command");
            }
            #[cfg(target_os = "linux")]
            if let Mode::RetainedViewer(binary) = mode {
                view_retained(binary, artifact, access.command).await?;
            }
        } else {
            let (router, actor) =
                provision_bound_acp_app_with_original_projects(host, wire, |scoped| {
                    access = Some(scoped);
                    Ok(())
                })
                .await
                .map_err(|_| "bound app provisioning")?;
            let access = access.ok_or("app capability missing")?;
            exercise_server(listener, router, actor, &access, allow_reply).await?;
            peer_job.await.map_err(|_| "synthetic peer task")??;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub fn trusted_viewer(path: &Path) -> Result<PathBuf> {
        if !path.is_absolute()
            || path
                .file_name()
                .is_none_or(|name| name != "t3-native-desktop")
        {
            return Err("viewer binary scope");
        }
        // This is an explicit developer-supplied, trusted local build, not
        // a sandbox or signature check. Never resolve it through PATH.
        let canonical = path.canonicalize().map_err(|_| "viewer binary scope")?;
        let metadata = canonical.metadata().map_err(|_| "viewer binary scope")?;
        let mode = metadata.permissions().mode();
        if canonical != path || !metadata.is_file() || mode & 0o111 == 0 || mode & 0o6000 != 0 {
            return Err("viewer binary scope");
        }
        Ok(canonical)
    }

    #[cfg(target_os = "linux")]
    async fn view_retained(
        binary: PathBuf,
        artifact: BoundAcpRetainedArtifact,
        expected: CommandId,
    ) -> Result<()> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "retained viewer listen")?;
        let bind = listener
            .local_addr()
            .map_err(|_| "retained viewer address")?;
        let mut access = None;
        let router = provision_retained_bound_acp_readonly(bind, artifact, expected, |scoped| {
            access = Some(scoped);
            Ok(())
        })
        .map_err(|_| "retained viewer provisioning")?;
        let access = access.ok_or("retained viewer capability missing")?;
        let token = access
            .authorization()
            .to_str()
            .ok()
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|token| access.authorization().is_sensitive() && token.len() == 64)
            .ok_or("retained viewer capability invalid")?;
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Handoff<'a> {
            origin: &'a str,
            token: &'a str,
            project_id: &'a str,
            thread_id: &'a str,
            command_id: &'a str,
        }
        let mut handoff = serde_json::to_vec(&Handoff {
            origin: &access.origin,
            token,
            project_id: access.project.as_str(),
            thread_id: access.thread.as_str(),
            command_id: access.command.as_str(),
        })
        .map_err(|_| "retained viewer handoff encoding")?;
        drop(access);
        // Do not give the viewer a provider directory, HOME, PATH or
        // inherited terminal. Display gateway variables are the only input.
        let cwd = tempfile::tempdir().map_err(|_| "retained viewer scratch")?;
        let mut command = tokio::process::Command::new(trusted_viewer(&binary)?);
        command
            .arg("--retained-bound-acp-stdin")
            .current_dir(cwd.path())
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

        let (shutdown, stop_server) = oneshot::channel::<()>();
        let mut server = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stop_server.await;
                })
                .await
        });
        let result = run_viewer(&mut command, &handoff).await;
        handoff.fill(0);
        let _ = shutdown.send(());
        match tokio::time::timeout(Duration::from_secs(3), &mut server).await {
            Ok(Ok(Ok(()))) => result,
            Ok(_) => Err("retained viewer listener failed"),
            Err(_) => {
                server.abort();
                let _ = server.await;
                Err("retained viewer listener shutdown")
            }
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_viewer(command: &mut tokio::process::Command, handoff: &[u8]) -> Result<()> {
        let mut child = command.spawn().map_err(|_| "retained viewer launch")?;
        let result = tokio::time::timeout(Duration::from_secs(90), async {
            let mut input = child.stdin.take().ok_or("retained viewer input")?;
            input
                .write_all(handoff)
                .await
                .map_err(|_| "retained viewer handoff write")?;
            // EOF delimits this one JSON object. Never write it elsewhere.
            drop(input);
            let status = child.wait().await.map_err(|_| "retained viewer wait")?;
            if status.success() {
                Ok(())
            } else {
                Err("retained viewer exited unsuccessfully; a working Linux display is required")
            }
        })
        .await;
        if matches!(result, Ok(Ok(()))) {
            return Ok(());
        }
        // wait() already reaped an ordinary unsuccessful exit. Otherwise
        // kill() sends termination and waits; kill_on_drop is a last resort.
        if !child.try_wait().is_ok_and(|status| status.is_some()) {
            tokio::time::timeout(Duration::from_secs(3), child.kill())
                .await
                .map_err(|_| "retained viewer reap deadline")?
                .map_err(|_| "retained viewer reap")?;
        }
        result.unwrap_or(Err("retained viewer exceeded its deadline"))
    }

    async fn exercise_server<T: 'static>(
        listener: TcpListener,
        router: axum::Router,
        actor: impl Future<Output = T> + 'static,
        access: &BoundAcpAppAccess,
        allow_reply: oneshot::Sender<()>,
    ) -> Result<(Value, T)> {
        let bind = listener.local_addr().map_err(|_| "loopback address")?;
        let actor_job = tokio::task::spawn_local(actor);
        let (shutdown, stop_server) = oneshot::channel::<()>();
        let server_job = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stop_server.await;
                })
                .await
        });

        let result = exercise_client(bind, access, allow_reply).await;
        let _ = shutdown.send(());
        server_job
            .await
            .map_err(|_| "listener task")?
            .map_err(|_| "listener shutdown")?;
        // If the client failed, exit now instead of waiting for a synthetic
        // turn's normal deadline. The dedicated current-thread runtime ends.
        let snapshot = result?;
        let outcome = actor_job.await.map_err(|_| "owner shutdown")?;
        Ok((snapshot, outcome))
    }

    async fn exercise_client(
        bind: SocketAddr,
        access: &BoundAcpAppAccess,
        allow_reply: oneshot::Sender<()>,
    ) -> Result<Value> {
        if access.origin != format!("http://{bind}") || !access.authorization().is_sensitive() {
            return Err("unexpected app capability");
        }
        require_code(
            http(bind, access, false, "GET", "/api/native-projects", None).await?,
            403,
        )?;
        let catalog = require_code(
            http(bind, access, true, "GET", "/api/native-projects", None).await?,
            200,
        )?;
        let projects = catalog["projects"]
            .as_array()
            .ok_or("catalog project shape")?;
        let threads = catalog["threads"]
            .as_array()
            .ok_or("catalog thread shape")?;
        if projects.len() != 1
            || threads.len() != 1
            || catalog["sequence"] != 2
            || projects[0]["id"] != access.project.as_str()
            || threads[0]["id"] != access.thread.as_str()
            || threads[0]["projectId"] != access.project.as_str()
            || threads[0]
                .get("archivedSequence")
                .is_some_and(|value| !value.is_null())
        {
            return Err("catalog is not the exact isolated scope");
        }
        require_code(
            http(bind, access, false, "GET", "/api/projects", None).await?,
            403,
        )?;
        let original = require_code(
            http(bind, access, true, "GET", "/api/projects", None).await?,
            200,
        )?;
        let [project] = original["projects"]
            .as_array()
            .map(Vec::as_slice)
            .ok_or("original project shape")?
        else {
            return Err("original project is not the exact isolated scope");
        };
        if project["id"] != access.project.as_str()
            || project["title"] != projects[0]["title"]
            || !project["workspaceRoot"]
                .as_str()
                .is_some_and(|root| std::path::Path::new(root).is_absolute())
            || !project["defaultModelSelection"].is_null()
            || project["scripts"] != json!([])
            || !original["updatedAt"]
                .as_str()
                .is_some_and(|stamp| stamp.parse::<jiff::Timestamp>().is_ok())
        {
            return Err("original project snapshot differs from the private scope");
        }
        let original_history = format!("/api/orchestration/threads/{}/history", access.thread);
        let detail_path = format!("/api/orchestration/threads/{}", access.thread);
        let bounded_path = format!("{detail_path}/bounded");
        let export_path = format!("{detail_path}/transcript");
        for path in [&detail_path, &export_path] {
            require_code(http(bind, access, false, "GET", path, None).await?, 403)?;
            require_code(http(bind, access, true, "GET", path, None).await?, 404)?;
        }
        require_code(
            http(bind, access, false, "GET", &bounded_path, None).await?,
            403,
        )?;
        require_code(
            http(bind, access, true, "GET", &bounded_path, None).await?,
            404,
        )?;
        let sibling_history = format!(
            "/api/orchestration/threads/{}/history",
            uuid::Uuid::new_v4()
        );
        let user_item = item_id_for_message(&intake_id(access, "message"));
        let assistant_item = item_id_for_message(&format!(
            "acp-text-reply:acp-text-turn:{}:1",
            intake_id(access, "attempt")
        ));
        let full_cursor = original_history_page_path(
            &original_history,
            access,
            COMPLETED_EVENT_WATERMARK,
            &assistant_item,
            1,
            2,
            true,
        );
        require_code(
            http(bind, access, false, "GET", &full_cursor, None).await?,
            403,
        )?;
        let sibling_cursor = original_history_page_path(
            &sibling_history,
            access,
            COMPLETED_EVENT_WATERMARK,
            &assistant_item,
            1,
            2,
            true,
        );
        require_code(
            http(bind, access, true, "GET", &sibling_cursor, None).await?,
            404,
        )?;
        require_code(
            http(bind, access, true, "GET", &original_history, None).await?,
            400,
        )?;
        require_code(
            http(bind, access, true, "GET", &full_cursor, None).await?,
            404,
        )?;
        let send_body = json!({"commandId":access.command.as_str(),"text":PROMPT});
        let path = "/bound-acp/send";
        let running = require_code(
            http(bind, access, true, "POST", path, Some(&send_body)).await?,
            200,
        )?;
        if running["phase"] != "running" || !running["turn"].is_null() {
            return Err("initial Send did not enter Running");
        }
        // Whether or not the peer has acknowledged yet, it cannot supply a
        // terminal result before this gate opens. No partial page is served.
        require_code(
            http(bind, access, true, "GET", &full_cursor, None).await?,
            409,
        )?;
        require_code(
            http(bind, access, true, "GET", &bounded_path, None).await?,
            409,
        )?;
        allow_reply.send(()).map_err(|_| "reply gate")?;

        let status = format!("/bound-acp/{}/status", access.command.as_str());
        let history = format!("/bound-acp/{}/history", access.command.as_str());
        let completed = loop {
            let result = require_code(http(bind, access, true, "GET", &status, None).await?, 200)?;
            match result["phase"].as_str() {
                Some("running") => tokio::time::sleep(Duration::from_millis(20)).await,
                Some("completed") => break result,
                _ => return Err("unexpected status before completion"),
            }
        };
        let turn = &completed["turn"];
        if completed["text"] != REPLY
            || turn["reply"] != REPLY
            || turn["text"] != PROMPT
            || turn["ordinal"] != 1
            || turn["commandId"] != access.command.as_str()
            || !turn["completedAt"]
                .as_str()
                .is_some_and(|date| date.parse::<jiff::Timestamp>().is_ok())
        {
            return Err("terminal turn differs from exact verified reply");
        }
        let expected = json!({"phase":"completed","turns":[turn],"before":null});
        if require_code(http(bind, access, true, "GET", &history, None).await?, 200)? != expected {
            return Err("private history differs from terminal turn");
        }
        let original = require_code(
            http(bind, access, true, "GET", &full_cursor, None).await?,
            200,
        )?;
        require_original_history(&original, access, turn)?;
        let bounded = match http(bind, access, true, "GET", &bounded_path, None).await? {
            (200, bytes) => serde_json::from_slice::<Value>(&bytes)
                .map_err(|_| "original bounded JSON shape")?,
            _ => return Err("original bounded completed scope"),
        };
        let projection = &bounded["projection"];
        if bounded["snapshotSequence"] != original["snapshotSequence"]
            || bounded["historyCursor"] != Value::Null
            || bounded["hasMoreHistory"] != false
            || bounded["latestLocalTurnOrdinal"] != 2
            || projection["thread"]["id"] != access.thread.as_str()
            || projection["thread"]["projectId"] != access.project.as_str()
            || projection["thread"]["modelSelection"]["model"] != MODEL
            || projection["messages"][1]["createdBy"] != "agent"
            || projection["messages"][1]["creationSource"] != "provider"
            || projection["visibleTurnItems"] != original["items"]
        {
            return Err("original bounded snapshot differs from durable local history");
        }
        let detail = require_code(
            http(bind, access, true, "GET", &detail_path, None).await?,
            200,
        )?;
        if detail != json!({"snapshotSequence":bounded["snapshotSequence"],"projection":projection})
        {
            return Err("original detail differs from the full durable snapshot");
        }
        let export = require_code(
            http(bind, access, true, "GET", &export_path, None).await?,
            200,
        )?;
        if export
            != json!({
                "threadId":access.thread.as_str(),
                "title":projection["thread"]["title"],
                "updatedAt":projection["updatedAt"],
                "items":original["items"],
            })
        {
            return Err("original transcript differs from the scoped durable history");
        }
        for (source, position, ordinal, items) in [
            (assistant_item.as_str(), 1, 2, json!([original["items"][0]])),
            (user_item.as_str(), 0, 1, json!([])),
        ] {
            let earlier_path = original_history_page_path(
                &original_history,
                access,
                COMPLETED_EVENT_WATERMARK,
                source,
                position,
                ordinal,
                false,
            );
            let earlier = require_code(
                http(bind, access, true, "GET", &earlier_path, None).await?,
                200,
            )?;
            if earlier
                != json!({
                    "snapshotSequence":COMPLETED_EVENT_WATERMARK,
                    "items":items, "nextCursor":null, "hasMoreHistory":false,
                })
            {
                return Err("original history exclusive cursor selected the wrong prefix");
            }
        }
        for (watermark, source) in [
            (COMPLETED_EVENT_WATERMARK - 1, assistant_item.as_str()),
            (COMPLETED_EVENT_WATERMARK, user_item.as_str()),
        ] {
            let wrong_anchor = original_history_page_path(
                &original_history,
                access,
                watermark,
                source,
                1,
                2,
                true,
            );
            require_code(
                http(bind, access, true, "GET", &wrong_anchor, None).await?,
                400,
            )?;
        }
        require_code(
            http(bind, access, true, "GET", &sibling_cursor, None).await?,
            404,
        )?;
        require_code(
            http(
                bind,
                access,
                true,
                "GET",
                &format!("{original_history}?cursor=unrecognized"),
                None,
            )
            .await?,
            400,
        )?;
        require_code(
            http(bind, access, true, "POST", path, Some(&send_body)).await?,
            409,
        )?;
        if require_code(http(bind, access, true, "GET", &history, None).await?, 200)? != expected {
            return Err("duplicate Send altered private history");
        }
        if require_code(
            http(bind, access, true, "GET", &full_cursor, None).await?,
            200,
        )? != original
        {
            return Err("duplicate Send changed the original event watermark or items");
        }
        Ok(bounded)
    }

    fn original_history_page_path(
        path: &str,
        access: &BoundAcpAppAccess,
        sequence: u64,
        item: &str,
        position: u64,
        ordinal: u64,
        inclusive: bool,
    ) -> String {
        // Pinned v1 cursor layout. The simulated caller already has its
        // exact item IDs and sequence; no code solicits a server-issued cursor.
        let cursor = json!({
            "v":1, "seq":sequence, "st":access.thread.as_str(), "si":item, "p":position,
            "o":ordinal, "inclusive":inclusive,
        });
        format!(
            "{path}?cursor={}",
            URL_SAFE_NO_PAD.encode(cursor.to_string())
        )
    }

    fn require_original_history(
        page: &Value,
        access: &BoundAcpAppAccess,
        native_turn: &Value,
    ) -> Result<()> {
        let [user, assistant] = page["items"]
            .as_array()
            .map(Vec::as_slice)
            .ok_or("original history items")?
        else {
            return Err("original history must contain the two durable items");
        };
        if page["snapshotSequence"].as_u64() != Some(COMPLETED_EVENT_WATERMARK)
            || page.get("nextCursor") != Some(&Value::Null)
            || page["hasMoreHistory"] != false
        {
            return Err("original history watermark or cursor");
        }
        let user_message = intake_id(access, "message");
        let provider_turn = format!("acp-text-turn:{}:1", intake_id(access, "attempt"));
        let assistant_message = format!("acp-text-reply:{provider_turn}");
        let run = intake_id(access, "run");
        let root = intake_id(access, "root");
        for (position, row, message, kind, expected_text) in [
            (0_u64, user, &user_message, "user_message", PROMPT),
            (
                1_u64,
                assistant,
                &assistant_message,
                "assistant_message",
                REPLY,
            ),
        ] {
            let item = &row["item"];
            let item_id = item_id_for_message(message);
            if row["position"] != position
                || row["visibility"] != "local"
                || row["sourceThreadId"] != access.thread.as_str()
                || row["sourceItemId"] != item_id
                || item["id"] != item_id
                || item["threadId"] != access.thread.as_str()
                || item["runId"] != run
                || item["nodeId"] != root
                || item["messageId"] != message.as_str()
                || item["ordinal"] != position + 1
                || item["type"] != kind
                || item["text"] != expected_text
                || item["status"] != "completed"
                || item["attachments"] != json!([])
                || item.get("nativeItemRef") != Some(&Value::Null)
                || item.get("parentItemId") != Some(&Value::Null)
            {
                return Err("original history row differs from its authoritative item");
            }
        }
        let user = &user["item"];
        let assistant = &assistant["item"];
        if user.get("providerTurnId") != Some(&Value::Null)
            || user["providerThreadId"].as_str().is_none_or(str::is_empty)
            || user["providerThreadId"] != assistant["providerThreadId"]
            || user["inputIntent"] != "turn_start"
            || user["createdBy"] != "user"
            || user["creationSource"] != "web"
            || assistant["phase"] != "final_answer"
            || assistant["streaming"] != false
            || assistant["providerTurnId"] != provider_turn
            || assistant["completedAt"] != native_turn["completedAt"]
            || assistant["updatedAt"] != native_turn["completedAt"]
        {
            return Err("original history author or terminal scope");
        }
        Ok(())
    }

    fn item_id_for_message(message: &str) -> String {
        format!("turn-item:message:{}", message.replace(':', "%3A"))
    }

    // HTTP deterministic owned-intake identities for this proof. Keep the
    // command capability and the derived values local; nothing is logged.
    fn intake_id(access: &BoundAcpAppAccess, kind: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(b"t3-bound-acp-http-v1");
        for part in [kind, access.thread.as_str(), access.command.as_str()] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        format!("bound-acp-{kind}-{:x}", hash.finalize())
    }

    // Only this tiny demo client speaks raw HTTP. Every connection targets
    // the already selected loopback address, does not redirect, and closes
    // after one bounded response. Never return or log request bytes.
    async fn http(
        bind: SocketAddr,
        access: &BoundAcpAppAccess,
        authenticated: bool,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Vec<u8>)> {
        let mut socket = TcpStream::connect(bind)
            .await
            .map_err(|_| "local client connect")?;
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {bind}\r\nOrigin: {}\r\nConnection: close\r\n",
            access.origin
        );
        socket
            .write_all(request.as_bytes())
            .await
            .map_err(|_| "local client headers")?;
        if authenticated {
            socket
                .write_all(b"Authorization: ")
                .await
                .map_err(|_| "local client authorization")?;
            socket
                .write_all(access.authorization().as_bytes())
                .await
                .map_err(|_| "local client authorization")?;
            socket
                .write_all(b"\r\n")
                .await
                .map_err(|_| "local client headers")?;
        }
        if let Some(body) = body {
            let body = body.to_string();
            let headers = format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            socket
                .write_all(headers.as_bytes())
                .await
                .map_err(|_| "local client body header")?;
            socket
                .write_all(body.as_bytes())
                .await
                .map_err(|_| "local client body")?;
        } else {
            socket
                .write_all(b"\r\n")
                .await
                .map_err(|_| "local client headers")?;
        }
        let mut bytes = Vec::new();
        socket
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "local client response")?;
        if bytes.len() as u64 > MAX_RESPONSE_BYTES {
            return Err("local response too large");
        }
        let split = bytes
            .windows(4)
            .position(|pair| pair == b"\r\n\r\n")
            .ok_or("local response boundary")?;
        let headers = std::str::from_utf8(&bytes[..split]).map_err(|_| "local response headers")?;
        let mut lines = headers.split("\r\n");
        let mut first_line = lines
            .next()
            .ok_or("local response status")?
            .split_ascii_whitespace();
        if first_line.next() != Some("HTTP/1.1") {
            return Err("local response protocol");
        }
        let code = first_line
            .next()
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or("local response status")?;
        if !lines.any(|line| line.eq_ignore_ascii_case("cache-control: no-store")) {
            return Err("local response is missing its private cache directive");
        }
        Ok((code, bytes.split_off(split + 4)))
    }

    fn require_code((actual, body): (u16, Vec<u8>), expected: u16) -> Result<Value> {
        if actual != expected {
            return Err("unexpected private HTTP response status");
        }
        if (200..300).contains(&expected) {
            serde_json::from_slice(&body).map_err(|_| "private HTTP JSON shape")
        } else {
            Ok(Value::Null)
        }
    }

    async fn receive(peer: &mut Peer, expected: &str) -> Result<(RequestId, Value)> {
        match peer.read_frame().await.map_err(|_| "synthetic ACP read")? {
            Some(Frame::Request {
                id,
                method,
                params: Some(params),
            }) if method == expected => Ok((id, params)),
            _ => Err("unexpected synthetic ACP request"),
        }
    }

    async fn fake_peer(stream: DuplexStream, release: oneshot::Receiver<()>) -> Result<()> {
        let (read, write) = split(stream);
        let mut peer = AcpTransport::new(BufReader::new(read), write);
        let (id, init) = receive(&mut peer, "initialize").await?;
        if init["protocolVersion"] != 2 {
            return Err("synthetic ACP version");
        }
        peer.write_frame(&Frame::Success {
            id,
            result: json!({"protocolVersion":2,"info":{"name":"scratch-demo","version":"1"}}),
        })
        .await
        .map_err(|_| "synthetic ACP initialize response")?;
        let (id, open) = receive(&mut peer, "session/new").await?;
        if !open["cwd"]
            .as_str()
            .is_some_and(|cwd| std::path::Path::new(cwd).is_absolute())
            || open["mcpServers"] != json!([])
        {
            return Err("unexpected synthetic ACP open scope");
        }
        peer.write_frame(&Frame::Success {
            id,
            result: json!({"sessionId":PEER_SESSION,"configOptions":[{
                "configId":"model","name":"Scratch model","category":"model",
                "type":"select","currentValue":MODEL,
                "options":[{"value":MODEL,"name":"Scratch model"}]
            }]}),
        })
        .await
        .map_err(|_| "synthetic ACP new response")?;
        let (id, prompt) = receive(&mut peer, "session/prompt").await?;
        if prompt["sessionId"] != PEER_SESSION
            || prompt["prompt"] != json!([{"type":"text","text":PROMPT}])
        {
            return Err("unexpected synthetic ACP prompt");
        }
        peer.write_frame(&Frame::Success {
            id,
            result: json!({}),
        })
        .await
        .map_err(|_| "synthetic ACP prompt response")?;
        release.await.map_err(|_| "synthetic ACP reply gate")?;
        for update in [
            json!({"sessionUpdate":"agent_message_chunk","messageId":"scratch-reply","content":{"type":"text","text":REPLY}}),
            json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
        ] {
            peer.write_frame(&Frame::Notification {
                method: "session/update".into(),
                params: Some(json!({"sessionId":PEER_SESSION,"update":update})),
            })
            .await
            .map_err(|_| "synthetic ACP update")?;
        }
        if peer
            .read_frame()
            .await
            .map_err(|_| "synthetic ACP shutdown")?
            .is_some()
        {
            return Err("unexpected extra wire request after completion");
        }
        Ok(())
    }
}
