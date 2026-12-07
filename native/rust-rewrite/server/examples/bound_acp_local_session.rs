//! Explicit headless application demo. Serves one ephemeral IPv4 loopback
//! listener and talks only to a canned ACP V2 peer over in-memory duplex I/O.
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

    let result = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::task::LocalSet::new().run_until(demo::run()),
    )
    .await;
    match result {
        Ok(Ok(())) => {
            println!(
                "Synthetic native ACP session passed: private native and original catalogs, Send, completed history, no replay."
            );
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
    use std::{net::SocketAddr, time::Duration};

    use serde_json::{Value, json};
    use t3_native_server::{
        acp_transport::{AcpTransport, Frame, RequestId},
        services::orch_engine::{
            bound_acp_app_handoff::{
                BoundAcpAppAccess, BoundAcpAppHost, provision_bound_acp_app_with_original_projects,
            },
            ids::ProviderInstanceId,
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

    pub async fn run() -> Result<()> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "loopback listen")?;
        let bind = listener.local_addr().map_err(|_| "loopback address")?;
        let (wire, peer) = duplex(4096);
        let (allow_reply, reply_gate) = oneshot::channel();
        let peer_job = tokio::spawn(fake_peer(peer, reply_gate));
        let mut access = None;
        let (router, actor) = provision_bound_acp_app_with_original_projects(
            BoundAcpAppHost {
                bind,
                instance: ProviderInstanceId::new("scratch-demo-acp"),
                model: MODEL.into(),
            },
            wire,
            |scoped| {
                access = Some(scoped);
                Ok(())
            },
        )
        .await
        .map_err(|_| "bound app provisioning")?;
        let access = access.ok_or("app capability missing")?;
        let actor_job = tokio::task::spawn_local(actor);
        let (shutdown, stop_server) = oneshot::channel::<()>();
        let server_job = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stop_server.await;
                })
                .await
        });

        let result = exercise_client(bind, &access, allow_reply).await;
        let _ = shutdown.send(());
        server_job
            .await
            .map_err(|_| "listener task")?
            .map_err(|_| "listener shutdown")?;
        // If the client failed, exit now instead of waiting for a synthetic
        // turn's normal deadline. The dedicated current-thread runtime ends.
        result?;
        actor_job.await.map_err(|_| "owner shutdown")?;
        peer_job.await.map_err(|_| "synthetic peer task")??;
        Ok(())
    }

    async fn exercise_client(
        bind: SocketAddr,
        access: &BoundAcpAppAccess,
        allow_reply: oneshot::Sender<()>,
    ) -> Result<()> {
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
        let send_body = json!({"commandId":access.command.as_str(),"text":PROMPT});
        let path = "/bound-acp/send";
        let running = require_code(
            http(bind, access, true, "POST", path, Some(&send_body)).await?,
            200,
        )?;
        if running["phase"] != "running" || !running["turn"].is_null() {
            return Err("initial Send did not enter Running");
        }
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
        require_code(
            http(bind, access, true, "POST", path, Some(&send_body)).await?,
            409,
        )?;
        if require_code(http(bind, access, true, "GET", &history, None).await?, 200)? != expected {
            return Err("duplicate Send altered private history");
        }
        Ok(())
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
