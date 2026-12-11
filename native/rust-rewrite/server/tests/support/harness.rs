//! A throwaway server process and a plain HTTP client for the route tests.

#![allow(dead_code)]

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::Value;

pub const TIMEOUT: Duration = Duration::from_secs(10);
pub const SIGNING_KEY: [u8; 32] = [7; 32];

pub struct Server {
    child: Child,
    pub address: SocketAddr,
    pub pairing_token: Option<String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Dirs {
    pub _root: tempfile::TempDir,
    pub state: PathBuf,
    pub workspace: PathBuf,
}

pub fn dirs() -> Dirs {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("hello.txt"), "hi").unwrap();
    let state = state.canonicalize().unwrap();
    let workspace = workspace.canonicalize().unwrap();
    Dirs {
        _root: root,
        state,
        workspace,
    }
}

pub fn pin_signing_key(state: &Path) {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    let secrets = state.join("secrets");
    fs::DirBuilder::new().mode(0o700).create(&secrets).unwrap();
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(secrets.join("server-signing-key.bin"))
        .unwrap();
    file.write_all(&SIGNING_KEY).unwrap();
}

pub fn launch(dirs: &Dirs) -> Server {
    let mut child = Command::new(env!("CARGO_BIN_EXE_t3-native-server"))
        .env_clear()
        .current_dir(&dirs.workspace)
        .args(["--listen", "127.0.0.1:0", "--state-dir"])
        .arg(&dirs.state)
        .arg("--workspace-services")
        .arg(&dirs.workspace)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (address_tx, address_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(address) = line
                .strip_prefix("Listening on http://")
                .and_then(|rest| rest.split_once(' '))
                .and_then(|(address, _)| address.parse::<SocketAddr>().ok())
            {
                let _ = address_tx.try_send(address);
            }
        }
    });
    let stdout = child.stdout.take().unwrap();
    let (token_tx, token_rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some((_, token)) = line.trim().split_once("/pair#token=") {
                let _ = token_tx.send(token.to_owned());
            }
        }
    });
    let address = address_rx
        .recv_timeout(TIMEOUT)
        .expect("server must report readiness");
    let pairing_token = token_rx.recv_timeout(Duration::from_millis(200)).ok();
    Server {
        child,
        address,
        pairing_token,
    }
}

pub struct Response {
    pub status: u16,
    pub fields: Vec<(String, String)>,
    pub body: String,
}

impl Response {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|_| panic!("not JSON: {}", self.body))
    }
}

pub fn read_head(stream: &mut BufReader<TcpStream>) -> (u16, Vec<(String, String)>) {
    let mut raw = Vec::new();
    loop {
        assert!(stream.read_until(b'\n', &mut raw).unwrap() > 0);
        if raw.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let raw = String::from_utf8(raw).unwrap();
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
    (status, fields)
}

pub fn connect(address: SocketAddr) -> BufReader<TcpStream> {
    let stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
    BufReader::new(stream)
}

pub fn http(
    address: SocketAddr,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    content_type: &str,
    body: &str,
) -> Response {
    let mut stream = connect(address);
    let out = stream.get_mut();
    write!(
        out,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    )
    .unwrap();
    for (key, value) in extra {
        write!(out, "{key}: {value}\r\n").unwrap();
    }
    write!(out, "\r\n{body}").unwrap();
    let (status, fields) = read_head(&mut stream);
    let mut body = String::new();
    stream.read_to_string(&mut body).unwrap();
    Response {
        status,
        fields,
        body,
    }
}

/// The session cookie the startup pairing link buys.
pub fn pair_cookie(server: &Server) -> String {
    let token = server
        .pairing_token
        .as_deref()
        .expect("startup pairing URL");
    let response = http(
        server.address,
        "POST",
        "/api/auth/browser-session",
        &[],
        "application/json",
        &serde_json::json!({"credential": token}).to_string(),
    );
    assert_eq!(response.status, 200, "{}", response.body);
    response
        .get("set-cookie")
        .expect("session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}
