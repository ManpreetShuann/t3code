//! Explicit loopback client for the separately constructed bound ACP router.
//! It has no bootstrap, global configuration, ordinary project fallback or
//! mutation retry. An ambiguous write must be reconciled by a read.

use std::{net::SocketAddr, time::Duration};

use serde::{Deserialize, Serialize};
use ureq::{Agent, Body, http::Response};

use crate::project_data::{self, Snapshot};

use super::bound_acp_project_wire::{
    BoundRun, decode_bound_history, decode_bound_history_slot, decode_bound_history_with_stop,
    decode_bound_run, decode_bound_run_slot, decode_bound_run_with_stop, valid_command_id,
    valid_prompt,
};

const TIMEOUT: Duration = Duration::from_secs(4);
const MAX_REQUEST: usize = 2048;
const MAX_RESPONSE: u64 = 8 * 1024;
const MAX_ELIGIBILITY_RESPONSE: usize = 128;
const INVALID_TARGET: &str = "Use an explicit loopback address and a bound ACP credential.";
const INVALID_COMMAND: &str = "The bound ACP command ID is invalid.";
const INVALID_SLOT: &str = "The bound ACP command slot is invalid.";
const INVALID_PROMPT: &str = "The bound ACP prompt is invalid.";
const UNCONFIRMED: &str =
    "Bound ACP did not confirm the request. Check status or history without resending.";
const READ_FAILED: &str = "Unable to read the bound ACP route.";
const CATALOG_FAILED: &str = "Unable to read the bound ACP project and thread.";
const ELIGIBILITY_FAILED: &str = "Unable to confirm whether the bound ACP follow-up is available.";

pub(crate) struct BoundAcpProjectClient {
    agent: Agent,
    authority: String,
    origin: String,
    authorization: String,
    second_stop_command: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SendBody<'a> {
    command_id: &'a str,
    text: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Eligibility {
    eligible: bool,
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
            second_stop_command: None,
        })
    }

    /// Installed only from an explicit trusted startup record, never from a
    /// network response. A second Stop targets just this command.
    pub(crate) fn with_second_stop_command(
        mut self,
        command_id: &str,
    ) -> Result<Self, &'static str> {
        check_command(command_id, None)?;
        if self.second_stop_command.is_some() {
            return Err(INVALID_SLOT);
        }
        self.second_stop_command = Some(command_id.to_owned());
        Ok(self)
    }

    pub(crate) fn can_stop_second(&self, command_id: &str) -> bool {
        self.second_stop_command.as_deref() == Some(command_id)
    }

    pub(crate) fn send(&self, command_id: &str, text: &str) -> Result<BoundRun, &'static str> {
        self.send_for(command_id, text, 1)
    }

    pub(crate) fn send_slot(
        &self,
        command_id: &str,
        text: &str,
        ordinal: u64,
    ) -> Result<BoundRun, &'static str> {
        match ordinal {
            1 => self.send(command_id, text),
            2 => self.send_for(command_id, text, ordinal),
            _ => Err(INVALID_SLOT),
        }
    }

    fn send_for(
        &self,
        command_id: &str,
        text: &str,
        ordinal: u64,
    ) -> Result<BoundRun, &'static str> {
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
        decode_write(response, command_id, Some(text), ordinal)
    }

    pub(crate) fn stop(
        &self,
        command_id: &str,
        submitted: Option<&str>,
    ) -> Result<BoundRun, &'static str> {
        self.stop_for(command_id, submitted, 1)
    }

    pub(crate) fn stop_slot(
        &self,
        command_id: &str,
        submitted: Option<&str>,
        ordinal: u64,
    ) -> Result<BoundRun, &'static str> {
        match ordinal {
            1 => self.stop(command_id, submitted),
            2 if submitted.is_some() && self.can_stop_second(command_id) => {
                self.stop_for(command_id, submitted, ordinal)
            }
            _ => Err(INVALID_SLOT),
        }
    }

    fn stop_for(
        &self,
        command_id: &str,
        submitted: Option<&str>,
        ordinal: u64,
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
        if ordinal == 1 {
            decode_write(response, command_id, submitted, ordinal)
        } else {
            let bytes = response.ok().and_then(read_json).ok_or(UNCONFIRMED)?;
            decode_bound_run_with_stop(&bytes, command_id, submitted, ordinal, true)
                .map_err(|_| UNCONFIRMED)
        }
    }

    pub(crate) fn status(
        &self,
        command_id: &str,
        submitted: Option<&str>,
    ) -> Result<BoundRun, &'static str> {
        self.read(ReadRoute::Status, command_id, submitted, 1)
    }

    pub(crate) fn status_slot(
        &self,
        command_id: &str,
        submitted: Option<&str>,
        ordinal: u64,
    ) -> Result<BoundRun, &'static str> {
        match ordinal {
            1 => self.status(command_id, submitted),
            2 => self.read(ReadRoute::Status, command_id, submitted, ordinal),
            _ => Err(INVALID_SLOT),
        }
    }

    pub(crate) fn history(
        &self,
        command_id: &str,
        submitted: Option<&str>,
    ) -> Result<BoundRun, &'static str> {
        self.read(ReadRoute::History, command_id, submitted, 1)
    }

    pub(crate) fn history_slot(
        &self,
        command_id: &str,
        submitted: Option<&str>,
        ordinal: u64,
    ) -> Result<BoundRun, &'static str> {
        match ordinal {
            1 => self.history(command_id, submitted),
            2 => self.read(ReadRoute::History, command_id, submitted, ordinal),
            _ => Err(INVALID_SLOT),
        }
    }

    /// Only an exact positive reply may arm the second preissued command.
    /// A missing, failed, or malformed check never permits a Send.
    pub(crate) fn second_eligible(&self, second_command_id: &str) -> Result<bool, &'static str> {
        check_command(second_command_id, None)?;
        let bytes = self
            .get_limit(
                &format!("/bound-acp/{second_command_id}/eligibility"),
                MAX_ELIGIBILITY_RESPONSE as u64,
            )
            .ok_or(ELIGIBILITY_FAILED)?;
        decode_eligibility(&bytes)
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
        ordinal: u64,
    ) -> Result<BoundRun, &'static str> {
        check_command(command_id, submitted)?;
        let suffix = match route {
            ReadRoute::Status => "status",
            ReadRoute::History => "history",
        };
        let bytes = self
            .get(&format!("/bound-acp/{command_id}/{suffix}"))
            .ok_or(READ_FAILED)?;
        let allow_second_stop =
            ordinal == 2 && submitted.is_some() && self.can_stop_second(command_id);
        match (route, ordinal) {
            (ReadRoute::Status, 1) => decode_bound_run(&bytes, command_id, submitted),
            (ReadRoute::History, 1) => decode_bound_history(&bytes, command_id, submitted),
            (ReadRoute::Status, _) if allow_second_stop => {
                decode_bound_run_with_stop(&bytes, command_id, submitted, ordinal, true)
            }
            (ReadRoute::History, _) if allow_second_stop => {
                decode_bound_history_with_stop(&bytes, command_id, submitted, ordinal, true)
            }
            (ReadRoute::Status, _) => decode_bound_run_slot(&bytes, command_id, submitted, ordinal),
            (ReadRoute::History, _) => {
                decode_bound_history_slot(&bytes, command_id, submitted, ordinal)
            }
        }
    }

    fn get(&self, path: &str) -> Option<Vec<u8>> {
        self.get_limit(path, MAX_RESPONSE)
    }

    fn get_limit(&self, path: &str, limit: u64) -> Option<Vec<u8>> {
        self.agent
            .get(format!("{}{path}", self.origin))
            .header("Host", &self.authority)
            .header("Origin", &self.origin)
            .header("Authorization", &self.authorization)
            .header("Connection", "close")
            .call()
            .ok()
            .and_then(|response| read_json_limit(response, limit))
    }
}

fn decode_eligibility(bytes: &[u8]) -> Result<bool, &'static str> {
    if bytes.len() > MAX_ELIGIBILITY_RESPONSE {
        return Err(ELIGIBILITY_FAILED);
    }
    serde_json::from_slice::<Eligibility>(bytes)
        .map(|response| response.eligible)
        .map_err(|_| ELIGIBILITY_FAILED)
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
    ordinal: u64,
) -> Result<BoundRun, &'static str> {
    let bytes = response.ok().and_then(read_json).ok_or(UNCONFIRMED)?;
    let decoded = if ordinal == 1 {
        decode_bound_run(&bytes, command_id, submitted)
    } else {
        decode_bound_run_slot(&bytes, command_id, submitted, ordinal)
    };
    decoded.map_err(|_| UNCONFIRMED)
}

fn read_json(response: Response<Body>) -> Option<Vec<u8>> {
    read_json_limit(response, MAX_RESPONSE)
}

fn read_json_limit(mut response: Response<Body>, limit: u64) -> Option<Vec<u8>> {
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
        .limit(limit)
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
    const SECOND: &str = "517195bb-38c8-4659-8380-60f06db746a8";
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
        assert_eq!(client.send_slot(COMMAND, PROMPT, 3), Err(INVALID_SLOT));
        assert_eq!(client.status_slot(COMMAND, None, 0), Err(INVALID_SLOT));
        assert_eq!(client.history_slot(COMMAND, None, 3), Err(INVALID_SLOT));
        assert_eq!(client.second_eligible("../send"), Err(INVALID_COMMAND));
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
                ("GET /bound-acp/", r#"{"eligible":true}"#),
                (
                    "POST /bound-acp/send",
                    r#"{"phase":"running","text":"","turn":null}"#,
                ),
                (
                    "GET /bound-acp/",
                    r#"{"phase":"completedUnavailable","text":"","turn":null}"#,
                ),
                (
                    "GET /bound-acp/",
                    r#"{"phase":"completed","turns":[{"ordinal":2,"commandId":"517195bb-38c8-4659-8380-60f06db746a8","text":"Exact prompt","reply":"done","completedAt":"2026-12-07T12:00:00.000Z"}],"before":null}"#,
                ),
            ];
            for (index, (prefix, response)) in cases.into_iter().enumerate() {
                let stream = accept(&listener);
                let path = match index {
                    0 => prefix.to_owned(),
                    1 => format!("{prefix}{COMMAND}/status"),
                    2 => format!("{prefix}{COMMAND}/history"),
                    3 => format!("{prefix}{COMMAND}/stop"),
                    5 => format!("{prefix}{SECOND}/eligibility"),
                    7 => format!("{prefix}{SECOND}/status"),
                    8 => format!("{prefix}{SECOND}/history"),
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
                if index == 0 || index == 6 {
                    assert_eq!(headers["content-type"], "application/json");
                    let id = if index == 0 { COMMAND } else { SECOND };
                    assert_eq!(
                        body,
                        format!(r#"{{"commandId":"{id}","text":"{PROMPT}"}}"#).as_bytes()
                    );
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
        assert_eq!(client.second_eligible(SECOND), Ok(true));
        assert_eq!(
            client.send_slot(SECOND, PROMPT, 2),
            Ok(BoundRun::Running {
                prefix: String::new()
            })
        );
        assert_eq!(
            client.status_slot(SECOND, Some(PROMPT), 2),
            Ok(BoundRun::CompletedUnavailable)
        );
        assert!(matches!(
            client.history_slot(SECOND, Some(PROMPT), 2),
            Ok(BoundRun::Completed(turn)) if turn.ordinal == 2 && turn.command_id == SECOND
        ));
        worker.join().unwrap();
    }

    #[test]
    fn follow_up_eligibility_requires_one_bounded_boolean() {
        assert_eq!(decode_eligibility(br#"{"eligible":true}"#), Ok(true));
        assert_eq!(decode_eligibility(br#"{"eligible":false}"#), Ok(false));
        for bad in [
            &br#"{}"#[..],
            br#"{"eligible":"true"}"#,
            br#"{"eligible":null}"#,
            br#"{"eligible":true,"eligible":true}"#,
            br#"{"eligible":true,"mode":"other"}"#,
            br#"{"eligible":true}{}"#,
        ] {
            assert_eq!(decode_eligibility(bad), Err(ELIGIBILITY_FAILED));
        }
        let oversized = format!(
            "{}{{\"eligible\":true}}",
            " ".repeat(MAX_ELIGIBILITY_RESPONSE)
        );
        assert_eq!(
            decode_eligibility(oversized.as_bytes()),
            Err(ELIGIBILITY_FAILED)
        );
    }

    #[test]
    fn only_the_exact_opted_in_second_command_can_post_stop_or_decode_its_receipts() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let legacy = BoundAcpProjectClient::new(address, TOKEN).unwrap();
        let enabled = BoundAcpProjectClient::new(address, TOKEN)
            .unwrap()
            .with_second_stop_command(SECOND)
            .unwrap();
        assert_eq!(legacy.stop_slot(SECOND, Some(PROMPT), 2), Err(INVALID_SLOT));
        assert_eq!(
            enabled.stop_slot(COMMAND, Some(PROMPT), 2),
            Err(INVALID_SLOT)
        );
        assert_eq!(enabled.stop_slot(SECOND, None, 2), Err(INVALID_SLOT));
        listener.set_nonblocking(true).unwrap();
        let worker = thread::spawn(move || {
            for (method, route, body) in [
                (
                    "POST",
                    "stop",
                    r#"{"phase":"stopping","text":"","turn":null}"#,
                ),
                (
                    "GET",
                    "status",
                    r#"{"phase":"stopped","text":"","turn":null}"#,
                ),
                (
                    "GET",
                    "history",
                    r#"{"phase":"stopped","turns":[],"before":null}"#,
                ),
                (
                    "GET",
                    "status",
                    r#"{"phase":"stopped","text":"","turn":null}"#,
                ),
            ] {
                let mut stream = accept(&listener);
                let request = drain_request(&mut stream);
                assert_eq!(
                    request.trim(),
                    format!("{method} /bound-acp/{SECOND}/{route} HTTP/1.1")
                );
                json_reply(&mut stream, body);
            }
        });
        assert_eq!(
            enabled.stop_slot(SECOND, Some(PROMPT), 2),
            Ok(BoundRun::Stopping)
        );
        assert_eq!(
            enabled.status_slot(SECOND, Some(PROMPT), 2),
            Ok(BoundRun::Stopped)
        );
        assert_eq!(
            enabled.history_slot(SECOND, Some(PROMPT), 2),
            Ok(BoundRun::Stopped)
        );
        assert!(legacy.status_slot(SECOND, Some(PROMPT), 2).is_err());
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
