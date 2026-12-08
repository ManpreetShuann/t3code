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
    updated_at: String,
}

#[cfg(test)]
impl EventShellThread {
    pub(crate) fn fixture(id: &str, title: &str) -> Self {
        Self {
            id: id.to_owned(),
            title: title.to_owned(),
            creation_source: "mobile".to_owned(),
            interaction_mode: "plan".to_owned(),
            updated_at: "2026-12-08T00:00:00.000Z".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EventShellSnapshot {
    pub sequence: u64,
    pub project: EventShellProject,
    pub threads: Vec<EventShellThread>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EventShellThreadProjection {
    pub thread: EventShellThread,
}

/// Validate the original unary wire reply against the selected verified
/// sidebar row. No raw path, runtime state, transcript or cursor escapes.
pub(crate) fn decode_event_shell_thread_projection_exit(
    bytes: &[u8],
    request_id: &str,
    project: &str,
    selected: &EventShellThread,
) -> Result<EventShellThreadProjection, &'static str> {
    if bytes.len() > MAX_BODY as usize
        || !canonical_project_id(project)
        || !canonical_project_id(&selected.id)
        || selected.id == project
    {
        return Err(INVALID);
    }
    let Wire(raw) = serde_json::from_slice::<Wire>(bytes).map_err(|_| INVALID)?;
    let renamed = match raw["exit"]["value"]["thread"].get("titleRenamed") {
        None => false,
        Some(Value::Bool(true)) => true,
        _ => return Err(INVALID),
    };
    let mut thread = app_thread_shape(
        &selected.id,
        project,
        &selected.title,
        &selected.creation_source,
        &selected.interaction_mode,
        &selected.updated_at,
    );
    if renamed {
        thread["titleRenamed"] = json!(true);
    }
    if raw != projection_exit_shape(request_id, thread, &selected.updated_at) {
        return Err(INVALID);
    }
    Ok(EventShellThreadProjection {
        thread: selected.clone(),
    })
}

fn projection_exit_shape(request_id: &str, thread: Value, updated_at: &str) -> Value {
    json!({
        "_tag":"Exit", "requestId":request_id,
        "exit":{"_tag":"Success", "value":{
            "thread":thread, "updatedAt":updated_at,
            "runs":[], "attempts":[], "nodes":[], "subagents":[],
            "providerSessions":[], "providerThreads":[], "providerTurns":[],
            "runtimeRequests":[], "messages":[], "plans":[], "turnItems":[],
            "checkpointScopes":[], "checkpoints":[], "contextHandoffs":[],
            "contextTransfers":[], "visibleTurnItems":[]
        }}
    })
}

/// Applies only immutable authored thread creations to the authorized GET seed.
pub(crate) struct EventShellReducer {
    snapshot: EventShellSnapshot,
    synchronized: bool,
    failed: bool,
}

pub(crate) struct EventShellAdvance {
    pub snapshot: EventShellSnapshot,
    pub synchronized: bool,
    pub changed: bool,
}

impl EventShellReducer {
    pub(crate) fn new(snapshot: EventShellSnapshot) -> Self {
        Self {
            snapshot,
            synchronized: false,
            failed: false,
        }
    }

    pub(crate) fn apply_frame(
        &mut self,
        bytes: &[u8],
        request_id: &str,
    ) -> Result<EventShellAdvance, &'static str> {
        if self.failed {
            return Err(INVALID);
        }
        match self.checked_frame(bytes, request_id) {
            Ok(advance) => {
                self.snapshot = advance.snapshot.clone();
                self.synchronized = advance.synchronized;
                Ok(advance)
            }
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    fn checked_frame(
        &self,
        bytes: &[u8],
        request_id: &str,
    ) -> Result<EventShellAdvance, &'static str> {
        if bytes.len() > MAX_BODY as usize {
            return Err(INVALID);
        }
        let Wire(Value::Object(frame)) =
            serde_json::from_slice::<Wire>(bytes).map_err(|_| INVALID)?
        else {
            return Err(INVALID);
        };
        if frame.len() != 3
            || frame.get("_tag").and_then(Value::as_str) != Some("Chunk")
            || frame.get("requestId").and_then(Value::as_str) != Some(request_id)
        {
            return Err(INVALID);
        }
        let items = frame
            .get("values")
            .and_then(Value::as_array)
            .ok_or(INVALID)?;
        if items.is_empty() {
            return Err(INVALID);
        }
        let mut next = self.snapshot.clone();
        let mut synchronized = self.synchronized;
        let mut changed = false;
        for (index, item) in items.iter().enumerate() {
            let fields = item.as_object().ok_or(INVALID)?;
            match fields.get("kind").and_then(Value::as_str) {
                Some("synchronized")
                    if fields.len() == 1 && !synchronized && index + 1 == items.len() =>
                {
                    synchronized = true;
                }
                Some("thread.updated") if fields.len() == 4 => {
                    if fields.get("location").and_then(Value::as_str) != Some("active")
                        || next.threads.len() >= MAX_THREADS
                    {
                        return Err(INVALID);
                    }
                    let sequence = fields
                        .get("sequence")
                        .and_then(Value::as_u64)
                        .filter(|sequence| *sequence > next.sequence && *sequence <= MAX_FRONTIER)
                        .ok_or(INVALID)?;
                    let thread =
                        checked_thread(fields.get("thread").ok_or(INVALID)?, &next.project.id)?;
                    // This owner only authors new dormant threads. Even an otherwise
                    // well-formed update to a known thread is outside this lane.
                    if next.threads.iter().any(|known| known.id == thread.id) {
                        return Err(INVALID);
                    }
                    next.sequence = sequence;
                    next.threads.push(thread);
                    changed = true;
                }
                _ => return Err(INVALID),
            }
        }
        if changed {
            next.threads.sort_by(|left, right| {
                (&left.updated_at, &left.id).cmp(&(&right.updated_at, &right.id))
            });
        }
        Ok(EventShellAdvance {
            snapshot: next,
            synchronized,
            changed,
        })
    }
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
        updated_at: created.to_owned(),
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

fn app_thread_shape(
    id: &str,
    project: &str,
    title: &str,
    source: &str,
    mode: &str,
    created: &str,
) -> Value {
    json!({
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
        "lastVisitedAt":null, "deletedAt":null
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
    let mut thread = app_thread_shape(id, project, title, source, mode, created);
    thread["snoozedAt"] = Value::Null;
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

    const REQUEST: &str = "1";
    const ANOTHER: &str = "3a70db81-4494-43ba-bfd1-af1682976260";

    fn delta(id: &str, sequence: u64, created: &str) -> Value {
        json!({
            "kind":"thread.updated","sequence":sequence,"location":"active",
            "thread":thread_shape(id, PROJECT, "Another authored thread", "web", "default", created)
        })
    }

    fn frame(values: Vec<Value>) -> String {
        json!({"_tag":"Chunk","requestId":REQUEST,"values":values}).to_string()
    }

    fn seed() -> EventShellReducer {
        EventShellReducer::new(decode(&response(), PROJECT).unwrap())
    }

    #[test]
    fn stream_accepts_event_holes_sorts_actual_rows_and_marks_sync_once() {
        let mut reducer = seed();
        let items = frame(vec![
            delta(SIBLING, 63, "2026-12-08T00:00:00.000Z"),
            delta(ANOTHER, 81, "2026-12-07T23:59:59.999Z"),
            json!({"kind":"synchronized"}),
        ]);
        let advance = reducer.apply_frame(items.as_bytes(), REQUEST).unwrap();
        assert!(advance.changed && advance.synchronized);
        assert_eq!(advance.snapshot.sequence, 81);
        assert_eq!(advance.snapshot.project, reducer.snapshot.project);
        assert_eq!(
            advance
                .snapshot
                .threads
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            [ANOTHER, THREAD, SIBLING]
        );
        assert!(
            reducer
                .apply_frame(
                    frame(vec![json!({"kind":"synchronized"})]).as_bytes(),
                    REQUEST
                )
                .is_err()
        );
    }

    #[test]
    fn empty_replay_can_synchronize_then_receive_live_rows() {
        let mut reducer = seed();
        let caught_up = frame(vec![json!({"kind":"synchronized"})]);
        let advance = reducer.apply_frame(caught_up.as_bytes(), REQUEST).unwrap();
        assert!(advance.synchronized && !advance.changed);
        assert_eq!(advance.snapshot.sequence, 56);
        let live = frame(vec![delta(SIBLING, 79, "2026-12-08T00:00:00.000Z")]);
        let advance = reducer.apply_frame(live.as_bytes(), REQUEST).unwrap();
        assert!(advance.synchronized && advance.changed);
        assert_eq!(advance.snapshot.sequence, 79);
    }

    #[test]
    fn rejected_chunk_rolls_back_whole_batch_and_latches_first_failure() {
        let time = "2026-12-08T00:00:00.000Z";
        let good = delta(SIBLING, 64, time);
        let mut crossed = delta(ANOTHER, 65, time);
        crossed["thread"]["projectId"] = json!(SIBLING);
        let mut archived = delta(ANOTHER, 65, time);
        archived["location"] = json!("archived");
        let mut hidden = delta(ANOTHER, 65, time);
        hidden["thread"]["worktreePath"] = json!("/untrusted");
        for rejected in [
            delta(SIBLING, 65, time),
            delta(THREAD, 65, time),
            delta(ANOTHER, 64, time),
            delta(ANOTHER, 56, time),
            delta(ANOTHER, MAX_FRONTIER + 1, time),
            crossed,
            archived,
            hidden,
            json!({"kind":"synchronized","sequence":64}),
            json!({"kind":"snapshot-required"}),
        ] {
            let mut reducer = seed();
            let baseline = reducer.snapshot.clone();
            let bad = frame(vec![good.clone(), rejected]);
            assert!(reducer.apply_frame(bad.as_bytes(), REQUEST).is_err());
            assert_eq!(reducer.snapshot, baseline);
            assert!(!reducer.synchronized);
            assert!(
                reducer
                    .apply_frame(frame(vec![good.clone()]).as_bytes(), REQUEST)
                    .is_err()
            );
        }
    }

    #[test]
    fn stream_envelope_and_marker_reject_extra_duplicate_or_empty_items() {
        let time = "2026-12-08T00:00:00.000Z";
        let good = frame(vec![delta(SIBLING, 64, time)]);
        for bad in [
            good.replace(r#""_tag":"Chunk""#, r#""_tag":"Exit","_tag":"Chunk""#),
            good.replace(r#""sequence":64"#, r#""sequence":63,"sequence":64"#),
            good.replace(r#""requestId":"1""#, r#""requestId":"different""#),
            frame(vec![]),
            frame(vec![
                json!({"kind":"synchronized"}),
                delta(SIBLING, 64, time),
            ]),
        ] {
            assert!(
                seed().apply_frame(bad.as_bytes(), REQUEST).is_err(),
                "{bad}"
            );
        }
    }

    fn projection_reply() -> Value {
        let created = "2026-12-08T00:00:00.000Z";
        let mut thread = app_thread_shape(
            THREAD,
            PROJECT,
            "Authored mobile thread",
            "mobile",
            "plan",
            created,
        );
        thread["titleRenamed"] = json!(true);
        projection_exit_shape("projection-1", thread, created)
    }

    #[test]
    fn projection_accepts_only_verified_empty_display_facts() {
        let baseline = decode(&response(), PROJECT).unwrap();
        let selected = &baseline.threads[0];
        let mut reply = projection_reply();
        assert_eq!(
            *selected,
            EventShellThread::fixture(THREAD, "Authored mobile thread")
        );
        let result = decode_event_shell_thread_projection_exit(
            reply.to_string().as_bytes(),
            "projection-1",
            PROJECT,
            selected,
        )
        .unwrap();
        assert_eq!(&result.thread, selected);
        reply["exit"]["value"]["thread"]
            .as_object_mut()
            .unwrap()
            .remove("titleRenamed");
        assert!(
            decode_event_shell_thread_projection_exit(
                reply.to_string().as_bytes(),
                "projection-1",
                PROJECT,
                selected,
            )
            .is_ok()
        );
    }

    #[test]
    fn projection_refuses_unmatched_facts_extras_transcripts_or_duplicate_keys() {
        let baseline = decode(&response(), PROJECT).unwrap();
        let selected = &baseline.threads[0];
        let projected = projection_reply();
        let checked = |raw: &str| {
            decode_event_shell_thread_projection_exit(
                raw.as_bytes(),
                "projection-1",
                PROJECT,
                selected,
            )
        };
        for (key, change) in [
            ("id", json!(SIBLING)),
            ("projectId", json!(SIBLING)),
            ("title", json!("Other")),
            ("creationSource", json!("web")),
            ("interactionMode", json!("default")),
            ("runtimeMode", json!("full-access")),
            (
                "modelSelection",
                json!({"instanceId":INSTANCE,"model":"other"}),
            ),
            ("titleRenamed", json!(false)),
            ("titleRenamed", Value::Null),
            ("worktreePath", json!("/not-a-path-we-open")),
            ("createdAt", json!("2026-12-08T00:00:00.001Z")),
            ("updatedAt", json!("2026-12-08T00:00:00.001Z")),
            ("lineage", json!({"rootThreadId":SIBLING})),
            ("snoozedAt", Value::Null),
        ] {
            let mut altered = projected.clone();
            altered["exit"]["value"]["thread"][key] = change;
            assert!(checked(&altered.to_string()).is_err(), "{key}");
        }
        for (key, change) in [
            ("messages", json!([{}])),
            ("visibleTurnItems", json!([{}])),
            ("runs", json!([{}])),
            ("providerSessions", json!([{}])),
            ("cursor", json!(56)),
            ("updatedAt", Value::Null),
        ] {
            let mut altered = projected.clone();
            altered["exit"]["value"][key] = change;
            assert!(checked(&altered.to_string()).is_err(), "{key}");
        }
        for bad in [
            projected.to_string().replace(
                r#""titleRenamed":true"#,
                r#""titleRenamed":false,"titleRenamed":true"#,
            ),
            projected
                .to_string()
                .replace(r#""requestId":"projection-1""#, r#""requestId":"other""#),
            projected
                .to_string()
                .replace(r#""_tag":"Success""#, r#""_tag":"Failure""#),
        ] {
            assert!(checked(&bad).is_err(), "{bad}");
        }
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
            writable: false,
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
