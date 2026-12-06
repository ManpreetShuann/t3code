//! The family's own local state: the revision readers wait on, the state the page reports back
//! and the caches a write drops. One of these lives per state directory for the life of the
//! process, so one connection's write wakes another connection's subscription.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::decode::{Payload, Reference};
use super::errors;
use super::gh;
use crate::services::Dispatch;

/// `REPORTED_STATE_DEDUPE_MS`: how long the same reported state is treated as already known.
const REPORT_DEDUPE: Duration = Duration::from_secs(5 * 60);
/// `REF_EPOCH_CAPACITY`: how many change requests' reported states are remembered.
const REPORT_CAPACITY: usize = 2_048;

struct Reported {
    state: &'static str,
    is_draft: Option<bool>,
    at: Instant,
}

pub struct Refreshes {
    /// Every revision ever handed out, so no two readers see the same one twice.
    epoch: Mutex<u64>,
    reads: watch::Sender<u64>,
    linked_threads: watch::Sender<u64>,
    reported: Mutex<BTreeMap<String, Reported>>,
}

impl Default for Refreshes {
    fn default() -> Self {
        Self {
            epoch: Mutex::new(0),
            reads: watch::Sender::new(0),
            linked_threads: watch::Sender::new(0),
            reported: Mutex::new(BTreeMap::new()),
        }
    }
}

/// `refScope`: the key a change request's own state is remembered under.
fn scope(reference: &Reference) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}",
        reference.host.as_deref().unwrap_or(""),
        reference.repository.to_lowercase(),
        reference.number
    )
}

impl Refreshes {
    fn next_epoch(&self) -> u64 {
        let mut epoch = self
            .epoch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *epoch += 1;
        *epoch
    }

    /// `pullRequests.invalidate`: drops what the family holds, then wakes every reader.
    pub fn invalidate(&self, fields: &Payload<'_>) -> Result<Value, Value> {
        let invalid = |detail: String| errors::invalid_payload("invalidate", detail);
        let files_viewed_only = fields.flag("filesViewedOnly").map_err(invalid)?;
        let reference = match fields.object("reference").map_err(invalid)? {
            None => None,
            Some(nested) => Some(Reference::decode(&nested).map_err(invalid)?),
        };
        // Nothing of a host's credential is kept past a whole-family invalidate, as the original
        // clears its viewer cache; one change request's reads are not cached here at all.
        if reference.is_none() && files_viewed_only != Some(true) {
            gh::forget_all();
        }
        let revision = self.next_epoch();
        let _ = self.reads.send(revision);
        Ok(Value::Null)
    }

    /// `pullRequests.reportState`: the page telling the server what it already sees, which the
    /// original uses to spare a read. The same report within five minutes changes nothing.
    pub fn report_state(&self, fields: &Payload<'_>) -> Result<Value, Value> {
        let invalid = |detail: String| errors::invalid_payload("reportState", detail);
        let nested = fields
            .object("reference")
            .map_err(invalid)?
            .ok_or_else(|| invalid(fields.invalid("reference", "an object")))?;
        let reference = Reference::decode(&nested).map_err(invalid)?;
        let state = fields
            .required_literal("state", &["open", "closed", "merged"])
            .map_err(invalid)?;
        let is_draft = fields.flag("isDraft").map_err(invalid)?;
        let key = scope(&reference);
        let now = Instant::now();
        let mut reported = self
            .reported
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(seen) = reported.get(&key)
            && seen.state == state
            && seen.is_draft == is_draft
            && now.duration_since(seen.at) < REPORT_DEDUPE
        {
            return Ok(Value::Null);
        }
        reported.remove(&key);
        if reported.len() >= REPORT_CAPACITY
            && let Some(oldest) = reported.keys().next().cloned()
        {
            reported.remove(&oldest);
        }
        reported.insert(
            key,
            Reported {
                state,
                is_draft,
                at: now,
            },
        );
        Ok(Value::Null)
    }

    /// The state the page last reported for this change request, while that report is still
    /// fresh. The original's reads consult their cache with it; this port keeps no read cache, so
    /// only its own tests read it back.
    #[cfg(test)]
    fn reported_state(&self, reference: &Reference) -> Option<(&'static str, Option<bool>)> {
        let reported = self
            .reported
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reported
            .get(&scope(reference))
            .filter(|seen| Instant::now().duration_since(seen.at) < REPORT_DEDUPE)
            .map(|seen| (seen.state, seen.is_draft))
    }

    /// `pullRequests.subscribeRefreshes`, and the linked-thread stream beside it. The original
    /// filters out revision zero, so a fresh subscription sends nothing until something changes.
    pub fn subscribe(&self, linked_threads: bool) -> Dispatch {
        let sender = if linked_threads {
            &self.linked_threads
        } else {
            &self.reads
        };
        let mut changed = sender.subscribe();
        changed.borrow_and_update();
        let (updates_sender, updates) = mpsc::channel(8);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    result = changed.changed() => if result.is_err() { break },
                    () = updates_sender.closed() => break,
                }
                let revision = *changed.borrow_and_update();
                if revision == 0 {
                    continue;
                }
                if updates_sender.send(vec![json!(revision)]).await.is_err() {
                    break;
                }
            }
        });
        Dispatch::Stream {
            initial: Vec::new(),
            updates,
        }
    }

    /// `notifyLinkedThreadsChanged`, for a write that only changes which threads are linked.
    pub fn notify_linked_threads(&self) {
        let revision = self.next_epoch();
        let _ = self.linked_threads.send(revision);
    }

    /// Wakes every reader after a write of this family's own.
    pub fn notify_readers(&self) {
        let revision = self.next_epoch();
        let _ = self.reads.send(revision);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reference(number: u64) -> Reference {
        Reference {
            project_id: "p".to_owned(),
            host: Some("github.com".to_owned()),
            expected_account_id: None,
            allow_stale: false,
            repository: "octo/code".to_owned(),
            number,
        }
    }

    fn payload(value: &Value) -> Payload<'_> {
        Payload::new("pullRequests.reportState", value).expect("an object")
    }

    #[test]
    fn a_scope_ignores_the_repositorys_letter_case() {
        let mut upper = reference(7);
        upper.repository = "Octo/Code".to_owned();
        assert_eq!(scope(&upper), scope(&reference(7)));
        assert_ne!(scope(&reference(7)), scope(&reference(8)));
    }

    #[test]
    fn a_reported_state_is_remembered_for_the_change_request_it_names() {
        let refreshes = Refreshes::default();
        let body = json!({
            "reference": {
                "projectId": "p", "host": "github.com", "repository": "octo/code", "number": 7,
            },
            "state": "merged",
        });
        refreshes.report_state(&payload(&body)).expect("accepts");
        assert_eq!(
            refreshes.reported_state(&reference(7)),
            Some(("merged", None))
        );
        assert_eq!(refreshes.reported_state(&reference(8)), None);
    }

    #[test]
    fn a_report_without_a_reference_is_refused() {
        let refreshes = Refreshes::default();
        let body = json!({ "state": "open" });
        assert!(refreshes.report_state(&payload(&body)).is_err());
    }

    #[test]
    fn every_revision_handed_out_is_a_new_one() {
        let refreshes = Refreshes::default();
        let first = refreshes.next_epoch();
        assert_eq!(refreshes.next_epoch(), first + 1);
    }
}
