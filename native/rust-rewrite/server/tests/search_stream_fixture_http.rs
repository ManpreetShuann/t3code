//! Real CLI, cookie bootstrap, one-use ticket and WebSocket checks with no
//! developer state directory, provider, or external network.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};
use t3_native_protocol::AUTH_BROWSER_SESSION_PATH;
use uuid::Uuid;

const TICKET: &str = "/api/auth/websocket-ticket/search-fixture";
const SOCKET: &str = "/ws/search-fixture";
const THREAD: &str = "c1d54c86-b620-448d-99cb-8d77e088c147";
const SIBLING: &str = "b65a806e-d966-4993-be80-08763b681b31";
const FIRST_ENTRY: &str = "02cbf2ae-e85f-4bef-9490-6ce04ebd0008";
const ENTRY: &str = "f3a5ed18-6c93-4d5d-b4c8-d191808eef24";
const RUN: &str = "010fc028-b374-4eea-993e-197df746c2ca";
const TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_LIMIT: u64 = 16 * 1024;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn launch(scratch: &tempfile::TempDir, nonce: &str, enabled: bool) -> (Server, SocketAddr) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_t3-native-server"));
    command
        .env_clear()
        .env("T3_NATIVE_DESKTOP_BOOTSTRAP", nonce)
        .current_dir(scratch.path())
        .args(["--listen", "127.0.0.1:0"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if enabled {
        command.arg("--enable-search-stream-fixture");
    }
    let mut server = Server(command.spawn().unwrap());
    let stderr = server.0.stderr.take().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(address) = line
                .strip_prefix("Listening on http://")
                .and_then(|rest| rest.split_once(' '))
                .and_then(|(address, _)| address.parse::<SocketAddr>().ok())
            {
                let _ = tx.try_send(address);
            }
        }
    });
    let address = rx.recv_timeout(TIMEOUT).expect("CLI must report readiness");
    assert!(address.ip().is_loopback());
    (server, address)
}

fn connect(address: SocketAddr) -> BufReader<TcpStream> {
    let stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
    BufReader::new(stream)
}

struct Headers {
    status: u16,
    fields: Vec<(String, String)>,
}

impl Headers {
    fn get(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn headers(stream: &mut BufReader<TcpStream>) -> Headers {
    let mut raw = Vec::new();
    let mut limited = stream.take(HTTP_LIMIT);
    loop {
        assert!(limited.read_until(b'\n', &mut raw).unwrap() > 0);
        if raw.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let raw = std::str::from_utf8(&raw).unwrap();
    let mut lines = raw.lines();
    let status = lines
        .next()
        .unwrap()
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let fields = lines
        .take_while(|line| !line.is_empty())
        .map(|line| {
            let (key, value) = line.split_once(':').unwrap();
            (key.to_owned(), value.trim().to_owned())
        })
        .collect();
    Headers { status, fields }
}

fn post(
    address: SocketAddr,
    path: &str,
    origin: &str,
    cookie: Option<&str>,
    body: &str,
) -> (Headers, String) {
    let mut stream = connect(address);
    let out = stream.get_mut();
    write!(
        out,
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    )
    .unwrap();
    if let Some(cookie) = cookie {
        write!(out, "Cookie: {cookie}\r\n").unwrap();
    }
    write!(out, "\r\n{body}").unwrap();
    let response = headers(&mut stream);
    let mut body = String::new();
    stream.take(HTTP_LIMIT).read_to_string(&mut body).unwrap();
    assert!((body.len() as u64) < HTTP_LIMIT);
    (response, body)
}

fn login(address: SocketAddr, nonce: &str) -> String {
    let origin = format!("http://{address}");
    let body = json!({"credential":nonce}).to_string();
    let (headers, body) = post(address, AUTH_BROWSER_SESSION_PATH, &origin, None, &body);
    assert_eq!(headers.status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["authenticated"],
        true
    );
    let cookie = headers.get("set-cookie").expect("fixture cookie");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    cookie.split(';').next().unwrap().to_owned()
}

fn ticket(address: SocketAddr, cookie: &str) -> String {
    let (headers, body) = post(
        address,
        TICKET,
        &format!("http://{address}"),
        Some(cookie),
        "",
    );
    assert_eq!(headers.status, 200);
    assert_eq!(headers.get("cache-control"), Some("private, no-store"));
    let response: Value = serde_json::from_str(&body).unwrap();
    let value = response["ticket"].as_str().unwrap();
    assert_eq!(value.len(), 64);
    assert!(value.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert!(response["expiresAt"].is_string());
    value.to_owned()
}

fn upgrade(
    address: SocketAddr,
    path: &str,
    origin: &str,
    cookie: Option<&str>,
) -> (u16, BufReader<TcpStream>) {
    let mut stream = connect(address);
    let out = stream.get_mut();
    write!(
        out,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
    )
    .unwrap();
    if let Some(cookie) = cookie {
        write!(out, "Cookie: {cookie}\r\n").unwrap();
    }
    write!(out, "\r\n").unwrap();
    let response = headers(&mut stream);
    if response.status == 101 {
        assert_eq!(
            response.get("sec-websocket-accept"),
            Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
        );
    }
    (response.status, stream)
}

fn send_json(ws: &mut BufReader<TcpStream>, value: Value) {
    let json = value.to_string();
    let bytes = json.as_bytes();
    assert!(bytes.len() <= 1024);
    let mut frame = vec![0x81];
    if bytes.len() < 126 {
        frame.push(0x80 | bytes.len() as u8);
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    }
    let mask = Uuid::new_v4().into_bytes();
    frame.extend_from_slice(&mask[..4]);
    frame.extend(bytes.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    ws.get_mut().write_all(&frame).unwrap();
}

fn read_frame(ws: &mut BufReader<TcpStream>) -> (u8, Vec<u8>) {
    let mut header = [0; 2];
    ws.read_exact(&mut header).unwrap();
    assert_eq!(header[0] & 0xf0, 0x80, "whole frame required");
    assert_eq!(header[1] & 0x80, 0, "server frame must not be masked");
    let len = match header[1] {
        126 => {
            let mut bytes = [0; 2];
            ws.read_exact(&mut bytes).unwrap();
            usize::from(u16::from_be_bytes(bytes))
        }
        127 => panic!("unexpected large fixture frame"),
        n => usize::from(n),
    };
    assert!(len <= 4096);
    let mut bytes = vec![0; len];
    ws.read_exact(&mut bytes).unwrap();
    (header[0] & 0x0f, bytes)
}

fn read_json(ws: &mut BufReader<TcpStream>) -> Value {
    let (opcode, bytes) = read_frame(ws);
    assert_eq!(opcode, 1);
    serde_json::from_slice(&bytes).unwrap()
}

fn request(id: Value, thread: &str, query: &str) -> Value {
    json!({
        "_tag":"Request", "id":id, "tag":"orchestration.searchThreadStream",
        "payload":{"threadId":thread,"query":query,"start":{"entryId":ENTRY,"occurrence":1}}
    })
}

fn chunk(id: Value, complete: bool, total: u64, index: u64) -> Value {
    let mut item = json!({
        "snapshotSequence":7, "totalMatches":total, "activeIndex":index,
        "match":{"entryId":ENTRY,"runId":RUN,"occurrence":1}
    });
    if complete {
        item["navigation"] = json!([
            {"entryId":FIRST_ENTRY,"runId":RUN,"count":1,"startIndex":0},
            {"entryId":ENTRY,"runId":RUN,"count":2,"startIndex":1},
        ]);
    } else {
        item["complete"] = json!(false);
    }
    json!({"_tag":"Chunk","requestId":id,"values":[item]})
}

fn ack(ws: &mut BufReader<TcpStream>, id: Value) {
    send_json(ws, json!({"_tag":"Ack","requestId":id}));
}

fn barrier(ws: &mut BufReader<TcpStream>) {
    // A Pong after a deliberately wrong ACK/interrupt proves no search frame
    // was unblocked; unlike a sleep, this flushes the preceding input.
    send_json(ws, json!({"_tag":"Ping"}));
    assert_eq!(read_json(ws), json!({"_tag":"Pong"}));
}

fn open(address: SocketAddr, cookie: &str) -> BufReader<TcpStream> {
    let ticket = ticket(address, cookie);
    let path = format!("{SOCKET}?orchestrationProtocol=2&wsTicket={ticket}");
    let origin = format!("http://{address}");
    assert_eq!(
        upgrade(address, &path, "http://foreign.invalid", None).0,
        403
    );
    let (status, ws) = upgrade(address, &path, &origin, None);
    assert_eq!(status, 101);
    assert_eq!(
        upgrade(address, &path, &origin, None).0,
        401,
        "one-use ticket"
    );
    ws
}

#[test]
fn search_stream_fixture_is_opt_in_and_does_not_mount_legacy_routes() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    for enabled in [false, true] {
        let (_server, address) = launch(&scratch, &nonce, enabled);
        let origin = format!("http://{address}");
        if enabled {
            assert_eq!(upgrade(address, "/ws", &origin, None).0, 404);
            assert_eq!(
                post(address, "/api/auth/websocket-ticket/rpc", &origin, None, "")
                    .0
                    .status,
                404
            );
            assert_eq!(
                upgrade(address, "/api/orchestration/shell", &origin, None).0,
                404
            );
        } else {
            assert_eq!(post(address, TICKET, &origin, None, "").0.status, 404);
            assert_eq!(upgrade(address, SOCKET, &origin, None).0, 404);
        }
    }
}

#[test]
fn authenticated_search_requires_typed_acks_and_closes_after_exit_or_interrupt() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (_server, address) = launch(&scratch, &nonce, true);
    let origin = format!("http://{address}");
    assert_eq!(post(address, TICKET, &origin, None, "").0.status, 401);
    let cookie = login(address, &nonce);
    assert_eq!(
        post(address, TICKET, "http://foreign.invalid", Some(&cookie), "")
            .0
            .status,
        403
    );
    assert_ne!(upgrade(address, SOCKET, &origin, Some(&cookie)).0, 101);

    let mut ws = open(address, &cookie);
    let id = json!(9);
    send_json(&mut ws, request(id.clone(), THREAD, "résumé"));
    assert_eq!(read_json(&mut ws), chunk(id.clone(), false, 1, 0));
    ack(&mut ws, json!("9"));
    send_json(&mut ws, json!({"_tag":"Interrupt","requestId":"9"}));
    barrier(&mut ws);
    ack(&mut ws, id.clone());
    assert_eq!(read_json(&mut ws), chunk(id.clone(), true, 3, 2));
    barrier(&mut ws);
    ack(&mut ws, id.clone());
    assert_eq!(
        read_json(&mut ws),
        json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":null}})
    );
    assert_eq!(read_frame(&mut ws).0, 8);

    let mut ws = open(address, &cookie);
    let id = json!("stop");
    send_json(&mut ws, request(id.clone(), THREAD, "résumé"));
    assert_eq!(read_json(&mut ws), chunk(id.clone(), false, 1, 0));
    send_json(&mut ws, json!({"_tag":"Interrupt","requestId":id}));
    assert_eq!(
        read_json(&mut ws),
        json!({"_tag":"Exit","requestId":id,
               "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}})
    );
    assert_eq!(read_frame(&mut ws).0, 8);

    let mut ws = open(address, &cookie);
    send_json(&mut ws, request(json!("sibling"), SIBLING, "résumé"));
    assert_eq!(
        read_json(&mut ws),
        json!({
            "_tag":"Exit","requestId":"sibling","exit":{"_tag":"Failure","cause":[{
                "_tag":"Fail","error":{"_tag":"OrchestrationV2SearchThreadError","cause":"Thread not found"}
            }]}
        })
    );
    assert_eq!(read_frame(&mut ws).0, 8);

    let mut ws = open(address, &cookie);
    let id = json!("empty");
    send_json(&mut ws, request(id.clone(), THREAD, "not in the fixture"));
    assert_eq!(
        read_json(&mut ws),
        json!({
            "_tag":"Chunk","requestId":id,"values":[{
                "snapshotSequence":7,"totalMatches":0,"activeIndex":0,
                "match":null,"navigation":[]
            }]
        })
    );
    barrier(&mut ws);
    ack(&mut ws, id.clone());
    assert_eq!(
        read_json(&mut ws),
        json!({
            "_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":null}
        })
    );
    assert_eq!(read_frame(&mut ws).0, 8);

    let mut ws = open(address, &cookie);
    let mut legacy = request(json!("legacy"), THREAD, "résumé");
    legacy["tag"] = json!("orchestration.searchThread");
    send_json(&mut ws, legacy);
    let (opcode, bytes) = read_frame(&mut ws);
    assert_eq!(opcode, 8, "legacy method cannot emit a search chunk");
    assert_eq!(bytes.get(..2), Some(1008u16.to_be_bytes().as_slice()));
}

#[test]
fn parallel_fixture_sockets_keep_colliding_request_ids_and_auth_isolated() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (_server, address) = launch(&scratch, &nonce, true);
    let origin = format!("http://{address}");
    let cookie = login(address, &nonce);
    // Only one browser grant is allowed. Two separately minted tickets
    // authorize two independent socket lanes under that same grant.
    let mut stopped = open(address, &cookie);
    let mut finishes = open(address, &cookie);
    let id = json!("same-request-id");
    for socket in [&mut stopped, &mut finishes] {
        send_json(socket, request(id.clone(), THREAD, "résumé"));
        assert_eq!(read_json(socket), chunk(id.clone(), false, 1, 0));
    }

    ack(&mut finishes, id.clone());
    assert_eq!(read_json(&mut finishes), chunk(id.clone(), true, 3, 2));
    barrier(&mut stopped); // The other socket's ACK did not advance this lane.

    send_json(&mut stopped, json!({"_tag":"Interrupt","requestId":id}));
    assert_eq!(
        read_json(&mut stopped),
        json!({"_tag":"Exit","requestId":id,
               "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}})
    );
    assert_eq!(read_frame(&mut stopped).0, 8);

    // Neither opening another search socket nor interrupting one creates a
    // second browser session or relaxes anonymous ticket rules.
    let replay = post(
        address,
        AUTH_BROWSER_SESSION_PATH,
        &origin,
        None,
        &json!({"credential":nonce}).to_string(),
    )
    .0;
    assert_eq!(replay.status, 401);
    assert_eq!(replay.get("set-cookie"), None);
    assert_eq!(post(address, TICKET, &origin, None, "").0.status, 401);

    barrier(&mut finishes); // Still waiting for this socket's own final ACK.
    ack(&mut finishes, id.clone());
    assert_eq!(
        read_json(&mut finishes),
        json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":null}})
    );
    assert_eq!(read_frame(&mut finishes).0, 8);
}
