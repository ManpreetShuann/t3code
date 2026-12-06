//! The preview session registry: the original `apps/server/src/preview/Manager.ts`.
//!
//! One registry per state directory holds every open tab's snapshot, a
//! monotonic revision shared with `preview.list`, and the `subscribePreviewEvents`
//! subscribers. Events publish while the state lock is held, so an event's
//! revision always matches the state it describes, as the original's
//! `SynchronizedRef.modifyEffect` guarantees.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use super::input::{AdjustInput, OpenInput, ReportStatusInput, ResizeInput};
use super::url;

/// The original's `newPreviewTabId`, a module-global sequence in base 36.
static NEXT_TAB: AtomicU64 = AtomicU64::new(0);

fn next_tab_id() -> String {
    let sequence = NEXT_TAB.fetch_add(1, Ordering::Relaxed) + 1;
    format!("tab_{}", base36(sequence))
}

fn base36(mut value: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_owned();
    }
    let mut out = Vec::new();
    while value > 0 {
        out.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `DateTime.formatIso(DateTime.now)`, which is JavaScript's `toISOString`.
pub fn now_iso() -> String {
    format!("{:.3}", jiff::Timestamp::now())
}

/// A tagged error from `PreviewError`, the union every mutating method reports.
pub enum SessionError {
    /// `PreviewSessionLookupError`: no tab by that thread and tab id.
    Lookup { thread_id: String, tab_id: String },
    /// `PreviewControlRequiredError`: a server-runtime tab only takes status
    /// from the server browser that drives it.
    ControlRequired { tab_id: String },
}

impl SessionError {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Lookup { thread_id, tab_id } => json!({
                "_tag": "PreviewSessionLookupError",
                "threadId": thread_id,
                "tabId": tab_id,
            }),
            Self::ControlRequired { tab_id } => json!({
                "_tag": "PreviewControlRequiredError",
                "tabId": tab_id,
            }),
        }
    }
}

struct Session {
    thread_id: String,
    tab_id: String,
    snapshot: Map<String, Value>,
}

/// Insertion-ordered, like the original's `Map`: `preview.close` without a tab
/// closes a thread's tabs in the order they opened.
struct State {
    sessions: Vec<Session>,
    revision: u64,
    subscribers: Vec<mpsc::UnboundedSender<Value>>,
}

pub struct Sessions {
    /// `random.uuidV4()` once per process, so a client can tell a restart from
    /// a revision reset.
    server_epoch: String,
    state: Mutex<State>,
}

/// What a mutation publishes, before the registry stamps it with the epoch and
/// the revision it is committing.
struct EventDraft {
    event_type: &'static str,
    thread_id: String,
    tab_id: String,
    created_at: String,
    /// `opened`, `navigated` and `resized` carry the snapshot they produced.
    snapshot: Option<Map<String, Value>>,
    /// `failed` carries the failure instead of a snapshot.
    failure: Option<Map<String, Value>>,
    /// A `resized` event from `preview.adjust` repeats what the client asked.
    request: Option<Map<String, Value>>,
}

impl EventDraft {
    fn new(
        event_type: &'static str,
        session: &Session,
        created_at: String,
        snapshot: Option<Map<String, Value>>,
    ) -> Self {
        Self {
            event_type,
            thread_id: session.thread_id.clone(),
            tab_id: session.tab_id.clone(),
            created_at,
            snapshot,
            failure: None,
            request: None,
        }
    }
}

impl Default for Sessions {
    fn default() -> Self {
        Self::new()
    }
}

impl Sessions {
    pub fn new() -> Self {
        Self {
            server_epoch: uuid::Uuid::new_v4().to_string(),
            state: Mutex::new(State {
                sessions: Vec::new(),
                revision: 0,
                subscribers: Vec::new(),
            }),
        }
    }

    pub fn server_epoch(&self) -> &str {
        &self.server_epoch
    }

    fn locked(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `subscribePreviewEvents`. The original's `PubSub` is unbounded and each
    /// subscriber sees every event published after it subscribes, so each
    /// subscription takes an unbounded queue and a task that forwards from it.
    pub fn subscribe(&self) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
        let (publish, mut queued) = mpsc::unbounded_channel();
        self.locked().subscribers.push(publish);
        let (batches, receiver) = mpsc::channel(16);
        tokio::spawn(async move {
            while let Some(event) = queued.recv().await {
                if batches.send(vec![event]).await.is_err() {
                    return;
                }
            }
        });
        (Vec::new(), receiver)
    }

    /// `preview.open`. The tab id's sequence advances before the URL is
    /// checked, as the original computes it first.
    pub fn open(&self, input: &OpenInput) -> Result<Value, url::InvalidUrl> {
        let server_runtime = input.runtime.as_deref() == Some("server");
        let tab_id = if server_runtime {
            format!("{}_{}", next_tab_id(), self.server_epoch)
        } else {
            next_tab_id()
        };
        let updated_at = now_iso();
        let nav_status = match &input.url {
            Some(raw) => json!({"_tag": "Loading", "url": url::normalize(raw)?, "title": ""}),
            None => json!({"_tag": "Idle"}),
        };
        let mut snapshot = Map::new();
        snapshot.insert("threadId".into(), json!(input.thread_id));
        snapshot.insert("tabId".into(), json!(tab_id));
        snapshot.insert("navStatus".into(), nav_status);
        snapshot.insert("canGoBack".into(), json!(false));
        snapshot.insert("canGoForward".into(), json!(false));
        snapshot.insert(
            "viewport".into(),
            input
                .viewport
                .clone()
                .unwrap_or_else(|| json!({"_tag": "fill"})),
        );
        for (key, value) in [
            ("profileId", input.profile_id.as_ref().map(|id| json!(id))),
            ("runtime", input.runtime.as_ref().map(|id| json!(id))),
            (
                "colorScheme",
                input.color_scheme.as_ref().map(|value| json!(value)),
            ),
            ("zoomFactor", input.zoom_factor.map(|value| json!(value))),
            (
                "automationOwner",
                input
                    .automation_owner
                    .as_ref()
                    .filter(|_| server_runtime)
                    .map(|owner| json!(owner)),
            ),
            ("reveal", input.reveal.map(|value| json!(value))),
        ] {
            if let Some(value) = value {
                snapshot.insert(key.into(), value);
            }
        }
        snapshot.insert("updatedAt".into(), json!(updated_at));

        let mut state = self.locked();
        state.revision += 1;
        let session = Session {
            thread_id: input.thread_id.clone(),
            tab_id: tab_id.clone(),
            snapshot: snapshot.clone(),
        };
        let draft = EventDraft::new("opened", &session, updated_at, Some(snapshot.clone()));
        state.sessions.push(session);
        publish(&mut state, draft, &self.server_epoch);
        Ok(Value::Object(snapshot))
    }

    /// `preview.reportStatus`. `server_controlled` is set by the server browser
    /// that owns a server-runtime tab; a client reporting for one is refused.
    pub fn report_status(
        &self,
        input: &ReportStatusInput,
        server_controlled: bool,
    ) -> Result<(), SessionError> {
        self.mutate(&input.thread_id, &input.tab_id, |session, now| {
            if session.snapshot.get("runtime") == Some(&json!("server")) && !server_controlled {
                return Err(SessionError::ControlRequired {
                    tab_id: input.tab_id.clone(),
                });
            }
            let mut snapshot = session.snapshot.clone();
            snapshot.insert("navStatus".into(), input.nav_status.clone());
            snapshot.insert("canGoBack".into(), json!(input.can_go_back));
            snapshot.insert("canGoForward".into(), json!(input.can_go_forward));
            if !snapshot.contains_key("viewport") {
                snapshot.insert("viewport".into(), json!({"_tag": "fill"}));
            }
            snapshot.insert("updatedAt".into(), json!(now));
            let failed = input.nav_status.get("_tag") == Some(&json!("LoadFailed"));
            let mut draft = EventDraft::new(
                if failed { "failed" } else { "navigated" },
                session,
                now.to_owned(),
                (!failed).then(|| snapshot.clone()),
            );
            if failed {
                let mut failure = Map::new();
                for key in ["url", "title", "code", "description", "download"] {
                    if let Some(value) = input.nav_status.get(key) {
                        failure.insert(key.into(), value.clone());
                    }
                }
                draft.failure = Some(failure);
            }
            Ok((snapshot, Some(draft), Value::Null))
        })
        .map(|_| ())
    }

    /// `preview.resize`.
    pub fn resize(&self, input: &ResizeInput) -> Result<Value, SessionError> {
        self.mutate(&input.thread_id, &input.tab_id, |session, now| {
            let mut snapshot = session.snapshot.clone();
            snapshot.insert("viewport".into(), input.viewport.clone());
            snapshot.insert("updatedAt".into(), json!(now));
            let draft = EventDraft::new("resized", session, now.to_owned(), Some(snapshot.clone()));
            let result = Value::Object(snapshot.clone());
            Ok((snapshot, Some(draft), result))
        })
    }

    /// `preview.adjust`. A hard reload or a clear travels in the event's
    /// `request`, because only a client can carry it out.
    pub fn adjust(&self, input: &AdjustInput) -> Result<Value, SessionError> {
        self.mutate(&input.thread_id, &input.tab_id, |session, now| {
            let mut snapshot = session.snapshot.clone();
            if let Some(scheme) = &input.color_scheme {
                snapshot.insert("colorScheme".into(), json!(scheme));
            }
            if let Some(zoom) = input.zoom_factor {
                snapshot.insert("zoomFactor".into(), json!(zoom));
            }
            snapshot.insert("updatedAt".into(), json!(now));
            let mut draft =
                EventDraft::new("resized", session, now.to_owned(), Some(snapshot.clone()));
            let mut request = Map::new();
            if input.hard_reload == Some(true) {
                request.insert("hardReload".into(), json!(true));
            }
            if let Some(clear) = &input.clear {
                request.insert("clear".into(), json!(clear));
            }
            if !request.is_empty() {
                draft.request = Some(request);
            }
            let result = Value::Object(snapshot.clone());
            Ok((snapshot, Some(draft), result))
        })
    }

    /// Records that a server tab runs headless; it stays headless until it
    /// closes. The original's `markHeadless`, for the server browser host.
    pub fn mark_headless(&self, thread_id: &str, tab_id: &str) -> Result<(), SessionError> {
        self.mutate(thread_id, tab_id, |session, now| {
            if session.snapshot.get("headless") == Some(&json!(true)) {
                return Ok((session.snapshot.clone(), None, Value::Null));
            }
            let mut snapshot = session.snapshot.clone();
            snapshot.insert("headless".into(), json!(true));
            snapshot.insert("updatedAt".into(), json!(now));
            let draft = EventDraft::new("resized", session, now.to_owned(), Some(snapshot.clone()));
            Ok((snapshot, Some(draft), Value::Null))
        })
        .map(|_| ())
    }

    /// Publishes the tab's unchanged snapshot again, for a client that dropped
    /// the tab. The original's `announce`.
    pub fn announce(&self, thread_id: &str, tab_id: &str) -> Result<(), SessionError> {
        self.mutate(thread_id, tab_id, |session, now| {
            let snapshot = session.snapshot.clone();
            let draft = EventDraft::new("resized", session, now.to_owned(), Some(snapshot.clone()));
            Ok((snapshot, Some(draft), Value::Null))
        })
        .map(|_| ())
    }

    /// Asks the owning client to bring the tab forward. The original's
    /// `requestReveal`.
    pub fn request_reveal(
        &self,
        thread_id: &str,
        tab_id: &str,
        force: bool,
    ) -> Result<(), SessionError> {
        let request_id = uuid::Uuid::new_v4().to_string();
        self.mutate(thread_id, tab_id, |session, now| {
            let mut snapshot = session.snapshot.clone();
            snapshot.insert("reveal".into(), json!(true));
            snapshot.insert(
                "revealRequest".into(),
                json!({"id": request_id, "force": force}),
            );
            snapshot.insert("updatedAt".into(), json!(now));
            let draft =
                EventDraft::new("navigated", session, now.to_owned(), Some(snapshot.clone()));
            Ok((snapshot, Some(draft), Value::Null))
        })
        .map(|_| ())
    }

    /// `preview.close`. Without a tab id, every tab of the thread closes; one
    /// `closed` event and one revision per tab, in the order they opened.
    pub fn close(&self, thread_id: &str, tab_id: Option<&str>) {
        let created_at = now_iso();
        let mut state = self.locked();
        let targets: Vec<(String, String)> = state
            .sessions
            .iter()
            .filter(|session| {
                session.thread_id == thread_id
                    && tab_id.is_none_or(|wanted| session.tab_id == wanted)
            })
            .map(|session| (session.thread_id.clone(), session.tab_id.clone()))
            .collect();
        for (thread, tab) in targets {
            let Some(index) = state
                .sessions
                .iter()
                .position(|session| session.thread_id == thread && session.tab_id == tab)
            else {
                continue;
            };
            state.sessions.remove(index);
            state.revision += 1;
            let draft = EventDraft {
                event_type: "closed",
                thread_id: thread,
                tab_id: tab,
                created_at: created_at.clone(),
                snapshot: None,
                failure: None,
                request: None,
            };
            publish(&mut state, draft, &self.server_epoch);
        }
    }

    /// `preview.list`: the thread's tabs oldest first by `updatedAt`.
    pub fn list(&self, thread_id: &str) -> Value {
        let state = self.locked();
        let mut sessions: Vec<Map<String, Value>> = state
            .sessions
            .iter()
            .filter(|session| session.thread_id == thread_id)
            .map(|session| session.snapshot.clone())
            .collect();
        sessions.sort_by(|left, right| {
            let at = |snapshot: &Map<String, Value>| {
                snapshot
                    .get("updatedAt")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            at(left).cmp(&at(right))
        });
        json!({
            "sessions": sessions,
            "serverEpoch": self.server_epoch,
            "revision": state.revision,
        })
    }

    /// The registry's one mutation path: find the tab, let the caller build the
    /// next snapshot and the event it publishes, then commit both under the
    /// lock. A mutator that emits nothing leaves the revision alone.
    fn mutate<F>(&self, thread_id: &str, tab_id: &str, mutator: F) -> Result<Value, SessionError>
    where
        F: FnOnce(
            &Session,
            &str,
        ) -> Result<(Map<String, Value>, Option<EventDraft>, Value), SessionError>,
    {
        let now = now_iso();
        let mut state = self.locked();
        let Some(index) = state
            .sessions
            .iter()
            .position(|session| session.thread_id == thread_id && session.tab_id == tab_id)
        else {
            return Err(SessionError::Lookup {
                thread_id: thread_id.to_owned(),
                tab_id: tab_id.to_owned(),
            });
        };
        let (snapshot, draft, result) = mutator(&state.sessions[index], &now)?;
        if draft.is_some() {
            state.revision += 1;
        }
        state.sessions[index].snapshot = snapshot;
        if let Some(draft) = draft {
            publish(&mut state, draft, &self.server_epoch);
        }
        Ok(result)
    }
}

/// Stamps a draft with the committing revision and the server epoch, then
/// hands it to every live subscriber. A subscriber whose queue is gone is
/// dropped, which is how a closed stream leaves the registry.
fn publish(state: &mut State, draft: EventDraft, server_epoch: &str) {
    let mut event = Map::new();
    if let Some(request) = draft.request {
        event.insert("request".into(), Value::Object(request));
    }
    event.insert("type".into(), json!(draft.event_type));
    event.insert("threadId".into(), json!(draft.thread_id));
    event.insert("tabId".into(), json!(draft.tab_id));
    event.insert("createdAt".into(), json!(draft.created_at));
    event.insert("serverEpoch".into(), json!(server_epoch));
    event.insert("revision".into(), json!(state.revision));
    if let Some(snapshot) = draft.snapshot {
        event.insert("snapshot".into(), Value::Object(snapshot));
    }
    if let Some(failure) = draft.failure {
        for (key, value) in failure {
            event.insert(key, value);
        }
    }
    let event = Value::Object(event);
    state
        .subscribers
        .retain(|subscriber| subscriber.send(event.clone()).is_ok());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_ids_count_up_in_base_36() {
        assert_eq!(base36(1), "1");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
    }

    #[test]
    fn iso_timestamps_carry_milliseconds_and_a_zulu_suffix() {
        let now = now_iso();
        assert_eq!(now.len(), 24, "{now}");
        assert!(now.ends_with('Z'), "{now}");
        assert_eq!(&now[10..11], "T", "{now}");
        assert_eq!(&now[19..20], ".", "{now}");
    }
}
