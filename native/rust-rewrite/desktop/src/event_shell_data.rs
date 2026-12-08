//! Read-only display DTOs for the exact standalone event-shell wire shape.
//! Never carry workspace paths, authorization, replay, or execution state.

use std::{collections::HashSet, fmt};

use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value, json};
use uuid::{Uuid, Variant, Version};

pub(super) const ENDPOINT: &str = "/api/orchestration/shell";
pub(super) const MAX_BODY: u64 = 128 * 1024;
pub(super) const INVALID: &str = "The server returned invalid disposable event-shell data.";
const MAX_FRONTIER: u64 = 9_007_199_254_740_991;
const MAX_THREADS: usize = 32;
const INSTANCE: &str = "dormant-shell-scratch";
const MODEL: &str = "inert-dormant-model";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EventShellProject {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EventShellThread {
    pub id: String,
    pub title: String,
    pub creation_source: String,
    pub interaction_mode: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EventShellSnapshot {
    pub sequence: u64,
    pub project: EventShellProject,
    pub threads: Vec<EventShellThread>,
}

/// A short-lived decoder that rejects duplicate keys before comparing the
/// exact dormant shape. Never expose this raw representation to the UI.
pub(super) struct Wire(Value);

impl<'de> Deserialize<'de> for Wire {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Exact;
        impl<'de> Visitor<'de> for Exact {
            type Value = Wire;

            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("bounded shell JSON without duplicate fields")
            }

            fn visit_bool<E: Error>(self, value: bool) -> Result<Wire, E> {
                Ok(Wire(Value::Bool(value)))
            }

            fn visit_u64<E: Error>(self, value: u64) -> Result<Wire, E> {
                Ok(Wire(Value::from(value)))
            }

            fn visit_i64<E: Error>(self, value: i64) -> Result<Wire, E> {
                Ok(Wire(Value::from(value)))
            }

            fn visit_str<E: Error>(self, value: &str) -> Result<Wire, E> {
                Ok(Wire(Value::String(value.to_owned())))
            }

            fn visit_unit<E: Error>(self) -> Result<Wire, E> {
                Ok(Wire(Value::Null))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Wire, A::Error> {
                let mut values = Vec::new();
                while let Some(Wire(value)) = access.next_element()? {
                    if values.len() >= MAX_THREADS {
                        return Err(A::Error::custom("too many event-shell rows"));
                    }
                    values.push(value);
                }
                Ok(Wire(Value::Array(values)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Wire, A::Error> {
                let mut values = Map::new();
                while let Some((key, Wire(value))) = access.next_entry::<String, Wire>()? {
                    if values.len() >= 64 || values.insert(key, value).is_some() {
                        return Err(A::Error::custom("duplicate or excess event-shell field"));
                    }
                }
                Ok(Wire(Value::Object(values)))
            }
        }

        deserializer.deserialize_any(Exact)
    }
}

impl Wire {
    pub(super) fn checked(
        self,
        expected_project: &str,
    ) -> Result<EventShellSnapshot, &'static str> {
        let Value::Object(raw) = self.0 else {
            return Err(INVALID);
        };
        if !canonical_project_id(expected_project)
            || raw.len() != 6
            || raw.get("schemaVersion") != Some(&json!(2))
            || raw.get("archivedThreads") != Some(&json!([]))
            || !raw
                .get("projectIdentities")
                .and_then(Value::as_str)
                .is_some_and(valid_digest)
        {
            return Err(INVALID);
        }
        let sequence = raw
            .get("snapshotSequence")
            .and_then(Value::as_u64)
            .filter(|sequence| (1..=MAX_FRONTIER).contains(sequence))
            .ok_or(INVALID)?;
        let [project] = raw
            .get("projects")
            .and_then(Value::as_array)
            .ok_or(INVALID)?
            .as_slice()
        else {
            return Err(INVALID);
        };
        let project = checked_project(project, expected_project)?;
        let threads = raw
            .get("threads")
            .and_then(Value::as_array)
            .ok_or(INVALID)?;
        if threads.len() > MAX_THREADS {
            return Err(INVALID);
        }
        let mut ids = HashSet::with_capacity(threads.len());
        let mut checked = Vec::with_capacity(threads.len());
        for thread in threads {
            let thread = checked_thread(thread, expected_project)?;
            if !ids.insert(thread.id.clone()) {
                return Err(INVALID);
            }
            checked.push(thread);
        }
        Ok(EventShellSnapshot {
            sequence,
            project,
            threads: checked,
        })
    }
}

fn checked_project(value: &Value, project: &str) -> Result<EventShellProject, &'static str> {
    let title = checked_title(value)?;
    let created = creation_time(value)?;
    // Treat the workspace root as an opaque required wire field. It is
    // never converted into a path, displayed, retained, or opened.
    let workspace = value["workspaceRoot"]
        .as_str()
        .filter(|value| {
            !value.is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
        })
        .ok_or(INVALID)?;
    if value != &project_shape(project, title, workspace, created) {
        return Err(INVALID);
    }
    Ok(EventShellProject {
        id: project.to_owned(),
        title: title.to_owned(),
    })
}

fn checked_thread(value: &Value, project: &str) -> Result<EventShellThread, &'static str> {
    let id = value["id"]
        .as_str()
        .filter(|id| canonical_project_id(id) && *id != project)
        .ok_or(INVALID)?;
    let title = checked_title(value)?;
    let created = creation_time(value)?;
    let source = value["creationSource"]
        .as_str()
        .filter(|source| matches!(*source, "web" | "mobile"))
        .ok_or(INVALID)?;
    let mode = value["interactionMode"]
        .as_str()
        .filter(|mode| matches!(*mode, "default" | "plan"))
        .ok_or(INVALID)?;
    if value != &thread_shape(id, project, title, source, mode, created) {
        return Err(INVALID);
    }
    Ok(EventShellThread {
        id: id.to_owned(),
        title: title.to_owned(),
        creation_source: source.to_owned(),
        interaction_mode: mode.to_owned(),
    })
}

fn project_shape(project: &str, title: &str, workspace: &str, created: &str) -> Value {
    json!({
        "id":project, "title":title, "workspaceRoot":workspace,
        "hasCustomTitle":false, "repositoryIdentity":null,
        "defaultModelSelection":null, "defaultThreadEnvMode":null,
        "autoPull":false, "faviconPath":null, "projectIcon":null, "scripts":[],
        "trackedFolders":[], "pinnedAt":null, "archivedAt":null,
        "createdAt":created, "updatedAt":created
    })
}

fn thread_shape(
    id: &str,
    project: &str,
    title: &str,
    source: &str,
    mode: &str,
    created: &str,
) -> Value {
    let mut thread = json!({
        "createdBy":"user", "creationSource":source,
        "id":id, "projectId":project, "title":title,
        "providerInstanceId":INSTANCE,
        "modelSelection":{"instanceId":INSTANCE,"model":MODEL},
        "runtimeMode":"approval-required", "interactionMode":mode,
        "branch":null, "worktreePath":null, "activeProviderThreadId":null,
        "pullRequests":[],
        "lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":id},
        "forkedFrom":null, "createdAt":created, "updatedAt":created, "archivedAt":null,
        "settledOverride":null, "settledAt":null, "snoozedUntil":null,
        "snoozedAt":null, "lastVisitedAt":null, "deletedAt":null
    });
    let Value::Object(shell_fields) = json!({
        "latestRunId":null, "latestRunRequestedAt":null, "latestRunStartedAt":null,
        "latestRunCompletedAt":null, "latestRunStopRequested":false, "latestRunBackgroundWake":false,
        "activeRunId":null, "blockedOnThreadWait":false, "activityRunStatus":null,
        "activityRunStartedAt":null, "status":"idle", "pendingRuntimeRequest":null,
        "pendingGuestMessageCount":0, "latestVisibleMessage":null, "latestUserMessageAt":null,
        "latestUserAuthoredMessageAt":null, "hasActionableProposedPlan":false,
        "pendingBackgroundTasks":[], "providerInstanceHistory":[], "goal":null,
        "itemCount":0, "visibleItemCount":0, "unsettledAt":null, "pinnedAt":null,
        "autoSettleDisabledAt":null, "pinOrderKey":null, "opens":null,
        "titleRegeneration":null, "lastTitleRegeneration":null, "limitRecovery":null
    }) else {
        unreachable!("the shell fields literal is an object")
    };
    thread
        .as_object_mut()
        .expect("the thread fields literal is an object")
        .extend(shell_fields);
    thread
}

pub(super) fn canonical_project_id(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.to_string() == value
        })
}

fn valid_digest(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
}

fn checked_title(value: &Value) -> Result<&str, &'static str> {
    crate::project_data::validate_title(value["title"].as_str().ok_or(INVALID)?)
        .map_err(|_| INVALID)
}

fn creation_time(value: &Value) -> Result<&str, &'static str> {
    let time = value["createdAt"].as_str().ok_or(INVALID)?;
    if time.len() != 24
        || !time.bytes().enumerate().all(|(offset, byte)| match offset {
            4 | 7 => byte == b'-',
            10 => byte == b'T',
            13 | 16 => byte == b':',
            19 => byte == b'.',
            23 => byte == b'Z',
            _ => byte.is_ascii_digit(),
        })
    {
        return Err(INVALID);
    }
    Ok(time)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
        time::{Duration, Instant},
    };

    use super::super::Session;
    use super::*;

    const PROJECT: &str = "3a70db81-4494-43ba-bfd1-af1682976261";
    const THREAD: &str = "3a70db81-4494-43ba-bfd1-af1682976262";
    const SIBLING: &str = "3a70db81-4494-43ba-bfd1-af1682976263";

    fn response() -> Value {
        let created = "2026-12-08T00:00:00.000Z";
        json!({
            "schemaVersion":2,"snapshotSequence":56,
            "projects":[project_shape(PROJECT, "Disposable event project", "/opaque-do-not-export-this/workspace", created)],
            "threads":[thread_shape(THREAD, PROJECT, "Authored mobile thread", "mobile", "plan", created)],
            "archivedThreads":[],"projectIdentities":"a".repeat(43)
        })
    }

    fn decode(value: &Value, project: &str) -> Result<EventShellSnapshot, &'static str> {
        let wire: Wire = serde_json::from_str(&value.to_string()).map_err(|_| INVALID)?;
        wire.checked(project)
    }

    #[test]
    fn exposes_only_actual_display_facts() {
        let data = decode(&response(), PROJECT).unwrap();
        assert_eq!(data.sequence, 56);
        assert_eq!(data.project.id, PROJECT);
        assert_eq!(data.project.title, "Disposable event project");
        assert_eq!(data.threads[0].id, THREAD);
        assert_eq!(data.threads[0].title, "Authored mobile thread");
        assert_eq!(data.threads[0].creation_source, "mobile");
        assert_eq!(data.threads[0].interaction_mode, "plan");
        assert!(!format!("{data:?}").contains("opaque-do-not-export-this"));
        let mut empty = response();
        empty["threads"] = json!([]);
        assert!(decode(&empty, PROJECT).unwrap().threads.is_empty());
    }

    #[test]
    fn refuses_crossed_active_archived_or_unbounded_payloads() {
        let good = response();
        assert!(decode(&good, SIBLING).is_err());
        assert!(decode(&good, &format!(" {PROJECT}")).is_err());
        for (key, value) in [
            ("schemaVersion", json!(1)),
            ("snapshotSequence", json!(0)),
            ("snapshotSequence", json!(MAX_FRONTIER + 1)),
            ("archivedThreads", json!([{}])),
            (
                "projects",
                json!([good["projects"][0], good["projects"][0]]),
            ),
            ("threads", json!([good["threads"][0], good["threads"][0]])),
            ("threads", json!(vec![good["threads"][0].clone(); 33])),
            ("resumeFrom", json!(56)),
        ] {
            let mut changed = good.clone();
            changed[key] = value;
            assert!(decode(&changed, PROJECT).is_err(), "{key}");
        }
        for (key, value) in [
            ("id", json!(PROJECT)),
            ("projectId", json!(SIBLING)),
            ("archivedAt", json!("2026-12-08T00:00:00.000Z")),
            ("pendingRuntimeRequest", json!({})),
            ("activeRunId", json!("unproved-run")),
            ("providerInstanceId", json!("not-inert")),
            ("createdBy", json!("system")),
            ("creationSource", json!("server")),
            ("worktreePath", json!("/no")),
            ("status", json!("running")),
        ] {
            let mut changed = good.clone();
            changed["threads"][0][key] = value;
            assert!(decode(&changed, PROJECT).is_err(), "{key}");
        }
        let duplicate = good.to_string().replacen(
            r#""status":"idle""#,
            r#""status":"running","status":"idle""#,
            1,
        );
        assert!(serde_json::from_str::<Wire>(&duplicate).is_err());
    }

    #[test]
    fn session_reads_exact_path_with_protocol_origin_and_cookie() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let cookie = format!("t3_native_test={}", "1".repeat(64));
        let expected_cookie = cookie.clone();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut peer = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("scoped GET did not arrive: {error}"),
                }
            };
            peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = String::new();
            {
                let mut reader = BufReader::new(&peer);
                for _ in 0..32 {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    request.push_str(&line);
                }
            }
            assert_eq!(
                request.lines().next(),
                Some("GET /api/orchestration/shell HTTP/1.1")
            );
            for (name, expected) in [
                ("origin", format!("http://{address}")),
                ("host", address.to_string()),
                ("cookie", expected_cookie),
                ("x-t3-orchestration-protocol", "2".to_owned()),
            ] {
                assert!(
                    request.lines().any(|line| {
                        line.split_once(':').is_some_and(|(key, value)| {
                            key.eq_ignore_ascii_case(name) && value.trim() == expected
                        })
                    }),
                    "missing exact {name}"
                );
            }
            let body = response().to_string();
            write!(
                peer,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            ).unwrap();
        });
        let session = Session {
            server: address,
            cookie,
            writable: true,
            acp_drafts_writable: false,
            project_metadata_write: false,
            project_synthetic_chat: false,
            project_generated_composer: false,
            project_acp_drafts: false,
        };
        let decoded = session.event_shell_snapshot(PROJECT).unwrap();
        server.join().unwrap();
        assert_eq!(decoded.sequence, 56);
        assert_eq!(decoded.threads[0].id, THREAD);
    }
}
