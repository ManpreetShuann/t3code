//! Explicit loopback client for the separately constructed bound ACP router.
//! It has no bootstrap, global configuration, ordinary project fallback or
//! mutation retry. An ambiguous write must be reconciled by a read.

use std::{net::SocketAddr, time::Duration};

use serde::Serialize;
use ureq::{Agent, Body, http::Response};

use crate::project_data::{self, Snapshot};

use super::bound_acp_project_wire::{
    BoundRun, decode_bound_history, decode_bound_run, valid_command_id, valid_prompt,
};

const TIMEOUT: Duration = Duration::from_secs(4);
const MAX_REQUEST: usize = 2048;
const MAX_RESPONSE: u64 = 8 * 1024;
const INVALID_TARGET: &str = "Use an explicit loopback address and a bound ACP credential.";
const INVALID_COMMAND: &str = "The bound ACP command ID is invalid.";
const INVALID_PROMPT: &str = "The bound ACP prompt is invalid.";
const UNCONFIRMED: &str =
    "Bound ACP did not confirm the request. Check status or history without resending.";
const READ_FAILED: &str = "Unable to read the bound ACP route.";
const CATALOG_FAILED: &str = "Unable to read the bound ACP project and thread.";

pub(crate) struct BoundAcpProjectClient {
    agent: Agent,
    authority: String,
    origin: String,
    authorization: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SendBody<'a> {
    command_id: &'a str,
    text: &'a str,
}

#[derive(Clone, Copy)]
enum ReadRoute {
    Status,
    History,
}

impl BoundAcpProjectClient {
    pub(crate) fn new(address: SocketAddr, bearer: &str) -> Result<Self, &'static str> {
        if !address.ip().is_loopback()
            || address.port() == 0
            || matches!(address, SocketAddr::V6(v6) if v6.scope_id() != 0 || v6.flowinfo() != 0)
            || bearer.len() != 64
            || !bearer
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || !bearer.bytes().any(|b| b != b'0')
        {
            return Err(INVALID_TARGET);
        }
        let authority = address.to_string();
        let origin = format!("http://{authority}");
        let agent = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .max_idle_connections(0)
            .max_idle_connections_per_host(0)
            .timeout_global(Some(TIMEOUT))
            .build()
            .into();
        Ok(Self {
            agent,
            authority,
            origin,
            authorization: format!("Bearer {bearer}"),
        })
    }

    pub(crate) fn send(&self, command_id: &str, text: &str) -> Result<BoundRun, &'static str> {
        check_command(command_id, Some(text))?;
        let body = serde_json::to_vec(&SendBody { command_id, text })
            .ok()
            .filter(|bytes| bytes.len() <= MAX_REQUEST)
            .ok_or(INVALID_PROMPT)?;
        let response = self
            .agent
            .post(format!("{}/bound-acp/send", self.origin))
            .header("Host", &self.authority)
            .header("Origin", &self.origin)
            .header("Authorization", &self.authorization)
            .header("Connection", "close")
            .header("Content-Type", "application/json")
            .send(body);
        decode_write(response, command_id, Some(text))
    }

    pub(crate) fn stop(
        &self,
        command_id: &str,
        submitted: Option<&str>,
    ) -> Result<BoundRun, &'static str> {
        check_command(command_id, submitted)?;
        let response = self
            .agent
            .post(format!("{}/bound-acp/{command_id}/stop", self.origin))
            .header("Host", &self.authority)
            .header("Origin", &self.origin)
            .header("Authorization", &self.authorization)
            .header("Connection", "close")
            .send(());
        decode_write(response, command_id, submitted)
    }

    pub(crate) fn status(
        &self,
        command_id: &str,
        submitted: Option<&str>,
    ) -> Result<BoundRun, &'static str> {
        self.read(ReadRoute::Status, command_id, submitted)
    }

    pub(crate) fn history(
        &self,
        command_id: &str,
        submitted: Option<&str>,
    ) -> Result<BoundRun, &'static str> {
        self.read(ReadRoute::History, command_id, submitted)
    }

    /// Read the server-owned catalog only after the explicit handoff names its
    /// scope. It cannot add unrelated rows or fall back to the ordinary catalog.
    pub(crate) fn catalog(&self, project: &str, thread: &str) -> Result<Snapshot, &'static str> {
        if !valid_command_id(project) || !valid_command_id(thread) {
            return Err(CATALOG_FAILED);
        }
        let bytes = self.get(project_data::API_PATH).ok_or(CATALOG_FAILED)?;
        decode_catalog(&bytes, project, thread)
    }

    fn read(
        &self,
        route: ReadRoute,
        command_id: &str,
        submitted: Option<&str>,
    ) -> Result<BoundRun, &'static str> {
        check_command(command_id, submitted)?;
        let suffix = match route {
            ReadRoute::Status => "status",
            ReadRoute::History => "history",
        };
        let bytes = self
            .get(&format!("/bound-acp/{command_id}/{suffix}"))
            .ok_or(READ_FAILED)?;
        match route {
            ReadRoute::Status => decode_bound_run(&bytes, command_id, submitted),
            ReadRoute::History => decode_bound_history(&bytes, command_id, submitted),
        }
    }

    fn get(&self, path: &str) -> Option<Vec<u8>> {
        self.agent
            .get(format!("{}{path}", self.origin))
            .header("Host", &self.authority)
            .header("Origin", &self.origin)
            .header("Authorization", &self.authorization)
            .header("Connection", "close")
            .call()
            .ok()
            .and_then(read_json)
    }
}

fn decode_catalog(bytes: &[u8], project: &str, thread: &str) -> Result<Snapshot, &'static str> {
    let snapshot = serde_json::from_slice::<Snapshot>(bytes)
        .ok()
        .and_then(|snapshot| snapshot.checked().ok())
        .ok_or(CATALOG_FAILED)?;
    match (snapshot.projects.as_slice(), snapshot.threads.as_slice()) {
        ([row], [child])
            if row.id == project
                && child.project_id == project
                && child.id == thread
                && child.archived_sequence.is_none() =>
        {
            Ok(snapshot)
        }
        _ => Err(CATALOG_FAILED),
    }
}

fn check_command(command_id: &str, submitted: Option<&str>) -> Result<(), &'static str> {
    if !valid_command_id(command_id) {
        return Err(INVALID_COMMAND);
    }
    if submitted.is_some_and(|text| !valid_prompt(text)) {
        return Err(INVALID_PROMPT);
    }
    Ok(())
}

fn decode_write(
    response: Result<Response<Body>, ureq::Error>,
    command_id: &str,
    submitted: Option<&str>,
) -> Result<BoundRun, &'static str> {
    let bytes = response.ok().and_then(read_json).ok_or(UNCONFIRMED)?;
    decode_bound_run(&bytes, command_id, submitted).map_err(|_| UNCONFIRMED)
}

fn read_json(mut response: Response<Body>) -> Option<Vec<u8>> {
    let content_types = response.headers().get_all("Content-Type");
    let mut content_types = content_types.iter();
    if response.status() != 200
        || !content_types
            .next()
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("application/json"))
        || content_types.next().is_some()
        || response.headers().contains_key("Content-Encoding")
        || response
            .headers()
            .get("Cache-Control")
            .and_then(|value| value.to_str().ok())
            != Some("no-store")
    {
        return None;
    }
    response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE)
        .read_to_vec()
        .ok()
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        thread,
    };

    use super::*;

    const COMMAND: &str = "417195bb-38c8-4659-8380-60f06db746a9";
    const TOKEN: &str = "abcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcd";
    const PROMPT: &str = "Exact prompt";
    const PROJECT: &str = "194036bb-978c-4895-a932-ee9114492e83";
    const THREAD: &str = "453550d6-bb6c-4fae-bf98-959c1dfb36ff";
    const CATALOG: &str = r#"{"sequence":2,
        "projects":[{"id":"194036bb-978c-4895-a932-ee9114492e83","title":"Native"}],
        "threads":[{"id":"453550d6-bb6c-4fae-bf98-959c1dfb36ff","title":"Scoped",
        "projectId":"194036bb-978c-4895-a932-ee9114492e83","archivedSequence":null}]}"#;

    #[test]
    fn rejected_target_and_path_input_are_checked_before_network() {
        for target in ["192.0.2.1:4100", "0.0.0.0:4100", "127.0.0.1:0"] {
            assert!(BoundAcpProjectClient::new(target.parse().unwrap(), TOKEN).is_err());
        }
        let scoped = std::net::SocketAddrV6::new(std::net::Ipv6Addr::LOCALHOST, 4100, 0, 2);
        assert!(BoundAcpProjectClient::new(scoped.into(), TOKEN).is_err());
        let address = "127.0.0.1:4100".parse().unwrap();
        for token in ["", &"a".repeat(63), &"A".repeat(64), &"0".repeat(64)] {
            assert!(BoundAcpProjectClient::new(address, token).is_err());
        }
        let client = BoundAcpProjectClient::new(address, TOKEN).unwrap();
        assert_eq!(client.status("../send", None), Err(INVALID_COMMAND));
        assert_eq!(
            client.stop(&COMMAND.to_uppercase(), None),
            Err(INVALID_COMMAND)
        );
        assert_eq!(client.send(COMMAND, "a\u{202e}b"), Err(INVALID_PROMPT));
        assert_eq!(client.catalog("../send", THREAD), Err(CATALOG_FAILED));
    }

    #[test]
    fn sends_exact_once_and_reads_only_exact_status_history_and_catalog() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let client = BoundAcpProjectClient::new(address, TOKEN).unwrap();
        listener.set_nonblocking(true).unwrap();
        let worker = thread::spawn(move || {
            let cases = [
                (
                    "POST /bound-acp/send",
                    r#"{"phase":"running","text":"","turn":null}"#,
                ),
                (
                    "GET /bound-acp/",
                    r#"{"phase":"unconfirmed","text":"","turn":null}"#,
                ),
                (
                    "GET /bound-acp/",
                    r#"{"phase":"unconfirmed","turns":[],"before":null}"#,
                ),
                (
                    "POST /bound-acp/",
                    r#"{"phase":"stopping","text":"","turn":null}"#,
                ),
                ("GET /api/native-projects", CATALOG),
            ];
            for (index, (prefix, response)) in cases.into_iter().enumerate() {
                let stream = accept(&listener);
                let path = match index {
                    0 => prefix.to_owned(),
                    1 => format!("{prefix}{COMMAND}/status"),
                    2 => format!("{prefix}{COMMAND}/history"),
                    3 => format!("{prefix}{COMMAND}/stop"),
                    _ => prefix.to_owned(),
                };
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), format!("{path} HTTP/1.1"));
                let mut headers = std::collections::HashMap::new();
                loop {
                    line.clear();
                    assert_ne!(stream.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let (key, value) = line.split_once(':').unwrap();
                    headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
                }
                assert_eq!(headers["host"], address.to_string());
                assert_eq!(headers["origin"], format!("http://{address}"));
                assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
                let length = headers
                    .get("content-length")
                    .map_or(0, |v| v.parse().unwrap());
                assert!(length <= MAX_REQUEST);
                let mut body = vec![0; length];
                stream.read_exact(&mut body).unwrap();
                if index == 0 {
                    assert_eq!(headers["content-type"], "application/json");
                    assert_eq!(body, br#"{"commandId":"417195bb-38c8-4659-8380-60f06db746a9","text":"Exact prompt"}"#);
                } else {
                    assert!(body.is_empty());
                }
                json_reply(stream.get_mut(), response);
            }
        });
        assert_eq!(
            client.send(COMMAND, PROMPT).unwrap(),
            BoundRun::Running {
                prefix: String::new()
            }
        );
        assert_eq!(
            client.status(COMMAND, Some(PROMPT)).unwrap(),
            BoundRun::Unconfirmed
        );
        assert_eq!(
            client.history(COMMAND, Some(PROMPT)).unwrap(),
            BoundRun::Unconfirmed
        );
        assert_eq!(
            client.stop(COMMAND, Some(PROMPT)).unwrap(),
            BoundRun::Stopping
        );
        let catalog = client.catalog(PROJECT, THREAD).unwrap();
        assert_eq!(
            (&*catalog.projects[0].title, &*catalog.threads[0].title),
            ("Native", "Scoped")
        );
        worker.join().unwrap();
    }

    #[test]
    fn catalog_requires_one_exact_active_pair() {
        use serde_json::{Value, json};

        let snapshot = decode_catalog(CATALOG.as_bytes(), PROJECT, THREAD).unwrap();
        assert_eq!(snapshot.projects[0].id, PROJECT);
        assert_eq!(snapshot.threads[0].id, THREAD);
        assert_eq!(
            decode_catalog(CATALOG.as_bytes(), PROJECT, COMMAND),
            Err(CATALOG_FAILED),
        );
        let pristine: Value = serde_json::from_str(CATALOG).unwrap();
        let mut archived = pristine.clone();
        archived["threads"][0]["archivedSequence"] = json!(2);
        let mut wrong_parent = pristine.clone();
        wrong_parent["threads"][0]["projectId"] = json!(THREAD);
        let mut extra = pristine.clone();
        extra["sequence"] = json!(3);
        extra["projects"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":COMMAND,"title":"Other"}));
        let mut missing_active_flag = pristine;
        missing_active_flag["threads"][0]
            .as_object_mut()
            .unwrap()
            .remove("archivedSequence");
        for invalid in [archived, wrong_parent, extra, missing_active_flag] {
            assert_eq!(
                decode_catalog(&serde_json::to_vec(&invalid).unwrap(), PROJECT, THREAD),
                Err(CATALOG_FAILED),
            );
        }
    }

    #[test]
    fn rejects_redirect_and_oversized_write_response_without_reposting() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let client = BoundAcpProjectClient::new(address, TOKEN).unwrap();
        listener.set_nonblocking(true).unwrap();
        let worker = thread::spawn(move || {
            let mut redirect = accept(&listener);
            // Drain the initial method, headers and request bytes before replying.
            drain_request(&mut redirect);
            write!(
                redirect,
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{address}/redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ).unwrap();
            let mut stop = accept(&listener);
            let line = drain_request(&mut stop);
            assert_eq!(
                line.trim_end(),
                format!("POST /bound-acp/{COMMAND}/stop HTTP/1.1")
            );
            json_reply(&mut stop, &" ".repeat(MAX_RESPONSE as usize + 1));
        });
        assert_eq!(client.send(COMMAND, PROMPT), Err(UNCONFIRMED));
        assert_eq!(client.stop(COMMAND, Some(PROMPT)), Err(UNCONFIRMED));
        worker.join().unwrap();
    }

    fn json_reply(stream: &mut TcpStream, response: &str) {
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            response.len()
        ).unwrap();
        // The bounded reader may close an oversized response immediately.
        let write = stream.write_all(response.as_bytes());
        if response.len() <= MAX_RESPONSE as usize {
            write.unwrap();
        }
    }

    fn accept(listener: &TcpListener) -> TcpStream {
        let deadline = std::time::Instant::now() + TIMEOUT;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
                    return stream;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "request did not arrive"
                    );
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("test listener failed: {error}"),
            }
        }
    }

    fn drain_request(stream: &mut TcpStream) -> String {
        let mut reader = BufReader::new(stream);
        let mut method = String::new();
        assert_ne!(reader.read_line(&mut method).unwrap(), 0);
        let mut length: usize = 0;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (key, value) = line.split_once(':').unwrap();
            if key.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
        assert!(length <= MAX_REQUEST);
        reader.read_exact(&mut vec![0; length]).unwrap();
        method
    }
}
