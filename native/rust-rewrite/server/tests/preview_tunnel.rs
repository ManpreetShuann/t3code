//! `/api/preview/tunnel`: a WebSocket that carries raw bytes to a loopback
//! port, driven over TCP against the server binary.

use std::{
    fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    thread,
};

#[path = "support/harness.rs"]
mod harness;
use harness::*;

struct Fixture {
    dirs: Dirs,
    server: Server,
    cookie: String,
    origin: String,
}

fn fixture(settings: Option<&str>) -> Fixture {
    let dirs = dirs();
    pin_signing_key(&dirs.state);
    if let Some(settings) = settings {
        fs::write(dirs.state.join("settings.json"), settings).unwrap();
    }
    let server = launch(&dirs);
    let cookie = pair_cookie(&server);
    let origin = format!("http://{}", server.address);
    Fixture {
        dirs,
        server,
        cookie,
        origin,
    }
}

fn echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            thread::spawn(move || {
                let mut stream = stream;
                let mut buffer = [0_u8; 1024];
                while let Ok(count) = stream.read(&mut buffer) {
                    if count == 0 || stream.write_all(&buffer[..count]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

fn dead_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn upgrade(
    address: SocketAddr,
    path: &str,
    extra: &[(&str, &str)],
) -> (u16, Vec<(String, String)>, std::io::BufReader<TcpStream>) {
    let mut stream = connect(address);
    let out = stream.get_mut();
    write!(out, "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n").unwrap();
    for (key, value) in extra {
        write!(out, "{key}: {value}\r\n").unwrap();
    }
    write!(out, "\r\n").unwrap();
    let (status, fields) = read_head(&mut stream);
    (status, fields, stream)
}

fn field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

impl Fixture {
    fn tunnel(&self, query: &str) -> (u16, Vec<(String, String)>, std::io::BufReader<TcpStream>) {
        upgrade(
            self.server.address,
            &format!("/api/preview/tunnel{query}"),
            &[("Cookie", &self.cookie), ("Origin", &self.origin)],
        )
    }
}

fn masked_binary(payload: &[u8]) -> Vec<u8> {
    let mask = [1_u8, 2, 3, 4];
    let mut frame = vec![0x82, 0x80 | payload.len() as u8];
    frame.extend_from_slice(&mask);
    frame.extend(
        payload
            .iter()
            .enumerate()
            .map(|(i, byte)| byte ^ mask[i % 4]),
    );
    frame
}

fn read_frame(stream: &mut std::io::BufReader<TcpStream>) -> Vec<u8> {
    let mut head = [0_u8; 2];
    stream.read_exact(&mut head).unwrap();
    assert_eq!(head[0], 0x82, "a binary frame");
    let length = (head[1] & 0x7f) as usize;
    assert!(length < 126);
    let mut payload = vec![0_u8; length];
    stream.read_exact(&mut payload).unwrap();
    payload
}

#[test]
fn requests_that_are_not_a_tunnel_are_bad_requests_before_any_auth() {
    let fixture = fixture(None);
    let address = fixture.server.address;
    let plain = http(
        address,
        "GET",
        "/api/preview/tunnel?port=3000",
        &[],
        "text/plain",
        "",
    );
    assert_eq!(plain.status, 400);
    assert_eq!(plain.body, "Bad Request");
    for query in ["", "?port=0", "?port=70000", "?port=abc", "?port=80.5"] {
        let (status, ..) = upgrade(address, &format!("/api/preview/tunnel{query}"), &[]);
        assert_eq!(status, 400, "{query}");
    }
    let (status, ..) = upgrade(address, "/api/preview/tunnel?port=3000", &[]);
    assert!(status == 401 || status == 403, "unauthenticated: {status}");
}

#[test]
fn the_tunnel_refuses_its_own_port_and_a_dead_one() {
    let fixture = fixture(None);
    let own = fixture.server.address.port();
    let (status, fields, _) = fixture.tunnel(&format!("?port={own}"));
    assert_eq!(status, 403);
    assert_eq!(field(&fields, "x-t3-tunnel-port-refused"), Some("1"));

    let (status, fields, mut stream) = fixture.tunnel(&format!("?port={}", dead_port()));
    assert_eq!(status, 404);
    assert_eq!(field(&fields, "x-t3-tunnel-port-refused"), Some("1"));
    let length: usize = field(&fields, "content-length").unwrap().parse().unwrap();
    let mut body = vec![0_u8; length];
    stream.read_exact(&mut body).unwrap();
    assert!(
        String::from_utf8(body)
            .unwrap()
            .starts_with("Nothing accepted a connection on loopback port")
    );
}

#[test]
fn the_tunnel_is_off_when_settings_say_so() {
    let fixture = fixture(Some(r#"{"enablePreviewTunnel": false}"#));
    let (status, fields, _) = fixture.tunnel(&format!("?port={}", echo_server()));
    assert_eq!(status, 403);
    assert_eq!(field(&fields, "x-t3-tunnel-disabled"), Some("1"));
    assert_eq!(field(&fields, "x-t3-tunnel-port-refused"), None);
    drop(fixture.dirs);
}

#[test]
fn bytes_pass_both_ways_between_the_socket_and_the_port() {
    let fixture = fixture(None);
    let (status, _, mut stream) = fixture.tunnel(&format!("?port={}", echo_server()));
    assert_eq!(status, 101);
    for payload in [&b"hello"[..], &[0, 255, 7, 1][..]] {
        stream.get_mut().write_all(&masked_binary(payload)).unwrap();
        assert_eq!(read_frame(&mut stream), payload);
    }
}
