//! Pinned sidebar subscriptions for the already authenticated, generated
//! pristine fixture only. No clone registry, file read, Git process, or
//! network lookup is performed. The caller must prove workspace provenance.

use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::git_status::LocalGitStatus;

const MAX_REQUEST_BYTES: usize = 8 * 1024;
const MAX_CWD_BYTES: usize = 4 * 1024;
const MAX_SAFE_ID: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
enum Kind {
    Request,
}

enum Method {
    Clones,
    Vcs(Vcs),
}

#[derive(Deserialize)]
enum CloneMethod {
    #[serde(rename = "subscribeProjectClones")]
    Subscribe,
}

#[derive(Deserialize)]
enum VcsMethod {
    #[serde(rename = "subscribeVcsStatus")]
    Subscribe,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clones {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Vcs {
    cwd: String,
    #[serde(default, rename = "includeRemote", deserialize_with = "optional_bool")]
    _include_remote: Option<bool>,
}

fn optional_bool<'de, D: Deserializer<'de>>(de: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(de).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T, P> {
    #[serde(rename = "_tag")]
    _kind: Kind,
    id: Value,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace: Option<String>,
    #[serde(rename = "spanId")]
    _span: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
    #[serde(rename = "tag")]
    _method: T,
    payload: P,
}

pub(in crate::auth) struct InertSidebarRequest {
    id: Value,
    method: Method,
}

impl InertSidebarRequest {
    pub(in crate::auth) fn id(&self) -> &Value {
        &self.id
    }
}

pub(in crate::auth) fn decode_inert_sidebar_request(raw: &str) -> Option<InertSidebarRequest> {
    if raw.len() > MAX_REQUEST_BYTES || !raw.trim_start().starts_with('{') {
        return None;
    }
    let (id, method) = if let Ok(frame) = serde_json::from_str::<Envelope<CloneMethod, Clones>>(raw)
    {
        (frame.id, Method::Clones)
    } else {
        let frame: Envelope<VcsMethod, Vcs> = serde_json::from_str(raw).ok()?;
        if !valid_workspace(&frame.payload.cwd) {
            return None;
        }
        (frame.id, Method::Vcs(frame.payload))
    };
    let valid_id = id
        .as_str()
        .is_some_and(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
        || id
            .as_i64()
            .is_some_and(|id| id.unsigned_abs() <= MAX_SAFE_ID);
    valid_id.then_some(InertSidebarRequest { id, method })
}

fn valid_workspace(cwd: &str) -> bool {
    cwd.starts_with('/') && cwd.len() <= MAX_CWD_BYTES && !cwd.chars().any(char::is_control)
}

/// One response slot per stream, owned by the authenticated connection.
/// ACK leaves the read subscription live; a matching interrupt releases it.
#[derive(Default)]
pub(in crate::auth) struct InertSidebarStreams {
    clones: Option<Value>,
    vcs: Option<Value>,
}

impl InertSidebarStreams {
    pub(in crate::auth) fn is_active(&self, id: &Value) -> bool {
        self.clones.as_ref() == Some(id) || self.vcs.as_ref() == Some(id)
    }

    pub(in crate::auth) fn start(
        &mut self,
        request: InertSidebarRequest,
        verified_inert_workspace: &str,
    ) -> Option<Value> {
        if !valid_workspace(verified_inert_workspace) || self.is_active(request.id()) {
            return None;
        }
        let InertSidebarRequest { id, method } = request;
        let (slot, item) = match method {
            Method::Clones => (&mut self.clones, json!([])),
            Method::Vcs(Vcs { cwd, .. }) if cwd == verified_inert_workspace => (
                &mut self.vcs,
                json!({
                    "_tag": "snapshot",
                    "local": LocalGitStatus::not_repository(),
                    "remote": null,
                }),
            ),
            Method::Vcs(Vcs { cwd, .. }) => {
                return Some(super::failure(
                    &id,
                    json!({
                        "_tag": "GitManagerError",
                        "operation": "VcsStatusBroadcaster.streamStatus",
                        "cwd": cwd,
                        "detail": "The requested workspace is not available in this fixture.",
                    }),
                ));
            }
        };
        if slot.is_some() {
            return None;
        }
        let response = super::chunk(&id, vec![item]);
        *slot = Some(id);
        Some(response)
    }

    pub(in crate::auth) fn ack(&self, id: &Value) -> bool {
        self.is_active(id)
    }

    pub(in crate::auth) fn interrupt(&mut self, id: &Value) -> Option<Value> {
        if self.clones.as_ref() == Some(id) {
            self.clones = None;
        } else if self.vcs.as_ref() == Some(id) {
            self.vcs = None;
        } else {
            return None;
        }
        Some(json!({
            "_tag": "Exit",
            "requestId": id,
            "exit": {"_tag": "Failure", "cause": [{"_tag": "Interrupt", "fiberId": null}]}
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/generated/workspace";

    fn frame(id: Value, tag: &str, payload: Value) -> String {
        json!({"_tag":"Request","id":id,"tag":tag,"payload":payload,"headers":[]}).to_string()
    }

    #[test]
    fn inert_sidebar_requires_bounded_pinned_fields_and_paths() {
        let clones = frame(json!(1), "subscribeProjectClones", json!({}));
        assert!(decode_inert_sidebar_request(&clones).is_some());
        assert!(
            decode_inert_sidebar_request(&clones.replace("\"headers\":[]", "\"mystery\":1"))
                .is_none()
        );
        for (tag, payload) in [
            ("subscribeProjectClones", json!({ "cwd": ROOT })),
            ("subscribeProjectClones", Value::Null),
            ("subscribeVcsStatus", json!({ "cwd": ROOT, "extra": true })),
            (
                "subscribeVcsStatus",
                json!({ "cwd": ROOT, "includeRemote": null }),
            ),
            ("subscribeVcsStatus", json!({ "cwd": "relative" })),
            ("subscribeVcsStatus", json!({ "cwd": "/bad\u{0}path" })),
            (
                "subscribeVcsStatus",
                json!({ "cwd": format!("/{}", "x".repeat(MAX_CWD_BYTES)) }),
            ),
        ] {
            assert!(decode_inert_sidebar_request(&frame(json!(1), tag, payload)).is_none());
        }
        assert!(
            decode_inert_sidebar_request(&frame(
                json!(MAX_SAFE_ID + 1),
                "subscribeProjectClones",
                json!({})
            ))
            .is_none()
        );
    }

    #[test]
    fn inert_sidebar_chunks_stay_alive_and_refuse_a_foreign_workspace() {
        let clones_id = json!("clones");
        let vcs_id = json!("vcs");
        let mut streams = InertSidebarStreams::default();
        let clones = || {
            decode_inert_sidebar_request(&frame(
                clones_id.clone(),
                "subscribeProjectClones",
                json!({}),
            ))
            .unwrap()
        };
        let vcs = |cwd: &str| {
            decode_inert_sidebar_request(&frame(
                vcs_id.clone(),
                "subscribeVcsStatus",
                json!({"cwd":cwd,"includeRemote":false}),
            ))
            .unwrap()
        };
        assert_eq!(
            streams.start(clones(), ROOT).unwrap()["values"],
            json!([[]])
        );
        let refused = streams.start(vcs("/generated/workspace/"), ROOT).unwrap();
        assert_eq!(
            refused["exit"]["cause"][0]["error"]["_tag"],
            "GitManagerError"
        );
        assert!(!streams.is_active(&vcs_id));
        let live = streams.start(vcs(ROOT), ROOT).unwrap();
        assert_eq!(
            live["values"],
            json!([{"_tag":"snapshot","local":{
            "isRepo":false,"hasPrimaryRemote":false,"isDefaultRef":false,"refName":null,
            "hasWorkingTreeChanges":false,"workingTree":{"files":[],"insertions":0,"deletions":0}
        },"remote":null}])
        );
        assert!(streams.ack(&clones_id));
        assert!(streams.ack(&vcs_id));
        assert!(streams.start(clones(), ROOT).is_none());
        assert!(streams.interrupt(&json!("other")).is_none());
        assert_eq!(
            streams.interrupt(&vcs_id).unwrap()["exit"]["cause"][0]["_tag"],
            "Interrupt"
        );
        assert!(streams.interrupt(&vcs_id).is_none());
        assert!(streams.ack(&clones_id));
    }
}
