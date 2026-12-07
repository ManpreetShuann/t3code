//! Checked handoff of facts already observed on an opened ACP transport.
//! This is not authority to start a process, access the cwd, or send a prompt.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use super::ids::{ProjectId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, ThreadId};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX_RECORD_BYTES: usize = 64 * 1024;
const MAX_VALUE_DEPTH: usize = 12;
const MAX_VALUE_NODES: usize = 1024;

pub struct BoundAcpStart {
    project: ProjectId,
    thread: ThreadId,
    session: ProviderSessionId,
    instance: ProviderInstanceId,
    cwd: String,
    provider_thread: ProviderThreadId,
    native_session: String,
    ready: Value,
    idle: Value,
}

impl BoundAcpStart {
    /// Capture ready and idle facts from the same already opened owner.
    /// The caller supplies the already canonical host directory and retains
    /// the exact transport; this check performs no filesystem operation and
    /// does not attest sandboxing or the peer's effective model.
    pub fn capture(
        project: &ProjectId,
        thread: &ThreadId,
        session: &ProviderSessionId,
        instance: &ProviderInstanceId,
        cwd: &Path,
        ready: &Value,
        idle: &Value,
    ) -> Stored<Self> {
        let cwd = canonical_spelling(cwd).ok_or_else(conflict)?;
        if ![
            project.as_str(),
            thread.as_str(),
            session.as_str(),
            instance.as_str(),
        ]
        .into_iter()
        .all(entity)
            || !bounded(ready)
            || !bounded(idle)
            || !fields(
                ready,
                &[
                    ("id", session.as_str()),
                    ("driver", "acp"),
                    ("status", "ready"),
                    ("providerInstanceId", instance.as_str()),
                    ("cwd", cwd),
                ],
            )
            || ready.get("lastError") != Some(&Value::Null)
            || !optional_empty(ready, "extensionStatuses")
            || !optional_null(ready, &["startupPhase", "startupPhaseThreadId"])
            || ready
                .get("model")
                .is_some_and(|v| !v.is_null() && !v.as_str().is_some_and(entity))
            || !ready.get("capabilities").is_some_and(Value::is_object)
            || !time_ordered(ready)
            || !fields(
                idle,
                &[
                    ("driver", "acp"),
                    ("status", "idle"),
                    ("appThreadId", thread.as_str()),
                    ("providerInstanceId", instance.as_str()),
                    ("providerSessionId", session.as_str()),
                ],
            )
            || !required_null(
                idle,
                &[
                    "ownerNodeId",
                    "firstRunOrdinal",
                    "lastRunOrdinal",
                    "nativeConversationHeadRef",
                    "forkedFrom",
                    "contextUsage",
                ],
            )
            || !optional_empty(idle, "pendingBackgroundTasks")
            || !idle.get("handoffIds").is_some_and(empty_array)
            || !time_ordered(idle)
            || time(ready, "createdAt") > time(idle, "createdAt")
        {
            return Err(conflict());
        }
        let ready_fields = [
            "id",
            "driver",
            "providerInstanceId",
            "status",
            "cwd",
            "model",
            "capabilities",
            "extensionStatuses",
            "createdAt",
            "updatedAt",
            "lastError",
            "startupPhase",
            "startupPhaseThreadId",
        ];
        let idle_fields = [
            "id",
            "driver",
            "providerInstanceId",
            "providerSessionId",
            "appThreadId",
            "ownerNodeId",
            "nativeThreadRef",
            "nativeConversationHeadRef",
            "status",
            "firstRunOrdinal",
            "lastRunOrdinal",
            "handoffIds",
            "forkedFrom",
            "pendingBackgroundTasks",
            "contextUsage",
            "createdAt",
            "updatedAt",
        ];
        if !known_keys(ready, &ready_fields) || !known_keys(idle, &idle_fields) {
            return Err(conflict());
        }
        let provider_thread = idle
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| entity(id));
        let native = idle.get("nativeThreadRef").ok_or_else(conflict)?;
        let native_id = native
            .get("nativeId")
            .and_then(Value::as_str)
            .filter(|id| entity(id));
        if !native.as_object().is_some_and(|row| row.len() == 3)
            || !fields(native, &[("driver", "acp"), ("strength", "strong")])
        {
            return Err(conflict());
        }
        let provider_thread = provider_thread.ok_or_else(conflict)?;
        let native_id = native_id.ok_or_else(conflict)?;
        Ok(Self {
            project: project.clone(),
            thread: thread.clone(),
            session: session.clone(),
            instance: instance.clone(),
            cwd: cwd.to_owned(),
            provider_thread: ProviderThreadId::new(provider_thread),
            native_session: native_id.to_owned(),
            ready: ready.clone(),
            idle: idle.clone(),
        })
    }

    pub fn project(&self) -> &ProjectId {
        &self.project
    }
    pub fn thread(&self) -> &ThreadId {
        &self.thread
    }
    pub fn session(&self) -> &ProviderSessionId {
        &self.session
    }
    pub fn instance(&self) -> &ProviderInstanceId {
        &self.instance
    }
    pub fn cwd(&self) -> &str {
        &self.cwd
    }
    pub fn provider_thread(&self) -> &ProviderThreadId {
        &self.provider_thread
    }
    pub fn native_session(&self) -> &str {
        &self.native_session
    }
    pub fn ready(&self) -> &Value {
        &self.ready
    }
    pub fn idle(&self) -> &Value {
        &self.idle
    }
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn canonical_spelling(path: &Path) -> Option<&str> {
    let text = path.to_str()?;
    if !path.is_absolute() || text.len() > 4096 || text.chars().any(char::is_control) {
        return None;
    }
    let mut spelled = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir | Component::ParentDir => return None,
            part => spelled.push(part.as_os_str()),
        }
    }
    (path.as_os_str() == spelled.as_os_str()).then_some(text)
}

fn fields(row: &Value, fields: &[(&str, &str)]) -> bool {
    fields
        .iter()
        .all(|(key, value)| row.get(key).and_then(Value::as_str) == Some(*value))
}

fn known_keys(row: &Value, keys: &[&str]) -> bool {
    row.as_object()
        .is_some_and(|object| object.keys().all(|key| keys.contains(&key.as_str())))
}

fn required_null(row: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|key| row.get(key) == Some(&Value::Null))
}

fn optional_null(row: &Value, keys: &[&str]) -> bool {
    keys.iter()
        .all(|key| row.get(key).is_none_or(Value::is_null))
}

fn optional_empty(row: &Value, key: &str) -> bool {
    row.get(key).is_none_or(empty_array)
}

fn empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn time(row: &Value, key: &str) -> Option<jiff::Timestamp> {
    let stamp = row.get(key)?.as_str()?;
    if !stamp.ends_with('Z') || !entity(stamp) {
        return None;
    }
    stamp.parse().ok()
}

fn time_ordered(row: &Value) -> bool {
    time(row, "createdAt")
        .zip(time(row, "updatedAt"))
        .is_some_and(|(a, b)| a <= b)
}

fn bounded(value: &Value) -> bool {
    // Reject deep, over-wide or oversized values before cloning or serializing.
    let mut pending = vec![(value, 0_usize)];
    let mut remaining = MAX_VALUE_NODES;
    let mut text = 0_usize;
    while let Some((value, depth)) = pending.pop() {
        if depth > MAX_VALUE_DEPTH || remaining == 0 {
            return false;
        }
        remaining -= 1;
        match value {
            Value::String(v) => text = text.saturating_add(v.len()),
            Value::Array(v) if v.len() <= remaining.saturating_sub(pending.len()) => {
                pending.extend(v.iter().map(|entry| (entry, depth + 1)));
            }
            Value::Object(v) if v.len() <= remaining.saturating_sub(pending.len()) => {
                for (key, entry) in v {
                    text = text.saturating_add(key.len());
                    pending.push((entry, depth + 1));
                }
            }
            Value::Array(_) | Value::Object(_) => return false,
            _ => {}
        }
        if text > MAX_RECORD_BYTES {
            return false;
        }
    }
    serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= MAX_RECORD_BYTES)
}

fn conflict() -> StoreError {
    StoreError("invalid scoped ACP start binding".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;

    fn records() -> (Value, Value) {
        let at = "2026-12-07T20:00:00.123456789Z";
        (
            json!({
                "id":"session", "providerInstanceId":"local-acp", "driver":"acp",
                "status":"ready", "cwd":"/private/run", "model":null, "capabilities":{},
                "extensionStatuses":[], "createdAt":at, "updatedAt":at, "lastError":null,
            }),
            json!({
                "id":"provider-thread", "driver":"acp", "providerInstanceId":"local-acp",
                "providerSessionId":"session", "appThreadId":"thread", "ownerNodeId":null,
                "nativeThreadRef":{"driver":"acp","nativeId":"actual-from-peer","strength":"strong"},
                "nativeConversationHeadRef":null, "status":"idle",
                "firstRunOrdinal":null, "lastRunOrdinal":null, "handoffIds":[], "forkedFrom":null,
                "pendingBackgroundTasks":[], "contextUsage":null, "createdAt":at, "updatedAt":at,
            }),
        )
    }

    fn capture(path: &str, ready: &Value, idle: &Value) -> Stored<BoundAcpStart> {
        BoundAcpStart::capture(
            &ProjectId::new("project"),
            &ThreadId::new("thread"),
            &ProviderSessionId::new("session"),
            &ProviderInstanceId::new("local-acp"),
            Path::new(path),
            ready,
            idle,
        )
    }

    #[test]
    fn captures_peer_native_identity_without_rewriting_observed_records() {
        let (ready, idle) = records();
        let binding = capture("/private/run", &ready, &idle).unwrap();
        assert_eq!(binding.project().as_str(), "project");
        assert_eq!(binding.thread().as_str(), "thread");
        assert_eq!(binding.session().as_str(), "session");
        assert_eq!(binding.instance().as_str(), "local-acp");
        assert_eq!(binding.cwd(), "/private/run");
        assert_eq!(binding.provider_thread().as_str(), "provider-thread");
        assert_eq!(binding.native_session(), "actual-from-peer");
        assert_eq!(binding.ready(), &ready);
        assert_eq!(binding.idle(), &idle);
    }

    #[test]
    fn refuses_mismatched_scope_and_non_pristine_thread() {
        for (field, value) in [
            ("providerInstanceId", json!("other")),
            ("appThreadId", json!("sibling")),
            ("providerSessionId", json!("other")),
            ("status", json!("active")),
            ("forkedFrom", json!({})),
            ("ownerNodeId", json!("parent")),
            ("firstRunOrdinal", json!(1)),
            ("handoffIds", json!(["handoff"])),
            (
                "nativeThreadRef",
                json!({"driver":"acp","nativeId":"peer","strength":"weak"}),
            ),
        ] {
            let (ready, mut idle) = records();
            idle[field] = value;
            assert!(capture("/private/run", &ready, &idle).is_err(), "{field}");
        }
        let (ready, idle) = records();
        for cwd in [
            "private/run",
            "/private/./run",
            "/private/a/../run",
            "/private/run/",
            "/private//run",
            "/other/run",
        ] {
            assert!(capture(cwd, &ready, &idle).is_err(), "{cwd}");
        }
    }
}
