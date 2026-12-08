//! Framing for one finite search request. The caller owns routing, reads and auth.

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Reservation(u64);

#[derive(Debug, Eq, PartialEq)]
pub(super) enum ReserveError {
    InvalidId,
    Busy,
    Exhausted,
}

enum Phase {
    PendingSnapshot,
    ProvisionalSent { final_value: Value },
    FinalSent,
}

struct Active {
    id: Value,
    reservation: Reservation,
    phase: Phase,
}

/// Exactly one outstanding search. Connection code must prevent ID collisions
/// with other RPCs; handlers must not add a second queue outside this state.
#[derive(Default)]
pub(super) struct SearchLaneState {
    next: u64,
    active: Option<Active>,
}

impl SearchLaneState {
    pub(super) fn reserve(&mut self, id: Value) -> Result<Reservation, ReserveError> {
        if !(id.is_string() || id.is_i64() || id.is_u64()) {
            return Err(ReserveError::InvalidId);
        }
        if self.active.is_some() {
            return Err(ReserveError::Busy);
        }
        self.next = self.next.checked_add(1).ok_or(ReserveError::Exhausted)?;
        let reservation = Reservation(self.next);
        self.active = Some(Active {
            id,
            reservation,
            phase: Phase::PendingSnapshot,
        });
        Ok(reservation)
    }

    #[cfg(unix)]
    pub(super) fn has_id(&self, id: &Value) -> bool {
        self.active.as_ref().is_some_and(|active| &active.id == id)
    }

    #[cfg(unix)]
    pub(super) fn fail(
        &mut self,
        reservation: Reservation,
        reply: impl FnOnce(&Value) -> Value,
    ) -> Option<Value> {
        if !self
            .active
            .as_ref()
            .is_some_and(|active| active.reservation == reservation)
        {
            return None;
        }
        Some(reply(&self.active.take()?.id))
    }

    /// The reservation comes from the accepted Request, not a worker's
    /// client-supplied ID. Stale work cannot revive a canceled request.
    pub(super) fn ready(
        &mut self,
        reservation: Reservation,
        provisional: Option<Value>,
        final_value: Value,
    ) -> Option<Value> {
        let active = self.active.as_mut()?;
        if active.reservation != reservation || !matches!(active.phase, Phase::PendingSnapshot) {
            return None;
        }
        let first = if let Some(provisional) = provisional {
            active.phase = Phase::ProvisionalSent { final_value };
            provisional
        } else {
            active.phase = Phase::FinalSent;
            final_value
        };
        Some(super::chunk(&active.id, vec![first]))
    }

    pub(super) fn ack(&mut self, id: &Value) -> Option<Value> {
        let active = self.active.as_mut().filter(|active| &active.id == id)?;
        if matches!(active.phase, Phase::PendingSnapshot) {
            // No chunk is outstanding, so do not save this as future credit.
            return None;
        }
        match std::mem::replace(&mut active.phase, Phase::FinalSent) {
            Phase::ProvisionalSent { final_value } => {
                Some(super::chunk(&active.id, vec![final_value]))
            }
            Phase::FinalSent => {
                self.active = None;
                Some(super::success(id, Value::Null))
            }
            Phase::PendingSnapshot => unreachable!("snapshot phase handled above"),
        }
    }

    pub(super) fn interrupt(&mut self, id: &Value) -> Option<Value> {
        if !self.active.as_ref().is_some_and(|active| &active.id == id) {
            return None;
        }
        self.active = None;
        Some(json!({
            "_tag":"Exit", "requestId":id,
            "exit":{"_tag":"Failure", "cause":[{"_tag":"Interrupt", "fiberId":null}]}
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_timed_out_reservation_cannot_fail_its_replacement() {
        let mut lane = SearchLaneState::default();
        let id = json!("find");
        let stale = lane.reserve(id.clone()).unwrap();
        assert!(lane.has_id(&id));
        assert!(lane.fail(stale, |_| json!("timeout")).is_some());
        assert!(!lane.has_id(&id));
        let live = lane.reserve(id.clone()).unwrap();
        assert!(lane.fail(stale, |_| panic!("stale callback")).is_none());
        assert!(lane.has_id(&id));
        assert!(lane.ready(live, None, json!({"totalMatches":0})).is_some());
        assert!(lane.ack(&id).is_some());
        assert!(!lane.has_id(&id));
    }

    #[test]
    fn both_chunks_need_matching_ack_and_exit_is_sent_once() {
        let mut state = SearchLaneState::default();
        let id = json!(7);
        let key = state.reserve(id.clone()).unwrap();
        assert_eq!(state.reserve(json!(8)), Err(ReserveError::Busy));
        assert!(state.ack(&id).is_none(), "no credit before the first frame");
        assert!(state.interrupt(&json!("7")).is_none());
        let provisional = json!({"complete":false,"snapshotSequence":4});
        let final_value = json!({"totalMatches":2,"snapshotSequence":4});
        assert_eq!(
            state.ready(key, Some(provisional.clone()), final_value.clone()),
            Some(json!({"_tag":"Chunk","requestId":7,"values":[provisional]}))
        );
        assert!(state.ack(&json!("7")).is_none());
        assert!(state.ready(key, None, json!({})).is_none());
        assert_eq!(
            state.ack(&id),
            Some(json!({"_tag":"Chunk","requestId":7,"values":[final_value]}))
        );
        assert_eq!(
            state.ack(&id),
            Some(json!({"_tag":"Exit","requestId":7,"exit":{"_tag":"Success","value":null}}))
        );
        assert!(state.ack(&id).is_none());
        assert!(state.interrupt(&id).is_none());
    }

    #[test]
    fn final_only_needs_one_ack_and_wrong_ids_cannot_cancel() {
        let mut state = SearchLaneState::default();
        let id = json!("no-match");
        let key = state.reserve(id.clone()).unwrap();
        let final_value = json!({"totalMatches":0,"snapshotSequence":4});
        assert_eq!(
            state.ready(key, None, final_value.clone()).unwrap()["values"],
            json!([final_value])
        );
        assert!(state.interrupt(&json!("other")).is_none());
        assert_eq!(state.ack(&id).unwrap()["exit"]["_tag"], "Success");
    }

    #[test]
    fn malformed_ids_are_rejected_and_final_can_be_interrupted() {
        let mut state = SearchLaneState::default();
        for invalid in [Value::Null, json!(2.5), json!({"id":7}), json!(true)] {
            assert_eq!(state.reserve(invalid), Err(ReserveError::InvalidId));
        }
        let id = json!(7);
        let key = state.reserve(id.clone()).unwrap();
        assert!(state.ready(key, None, json!({})).is_some());
        assert_eq!(
            state.interrupt(&id).unwrap()["exit"]["cause"][0]["_tag"],
            "Interrupt"
        );
        assert!(state.ack(&id).is_none());
    }

    #[test]
    fn interrupt_drops_pending_work_before_or_after_provisional_chunk() {
        for first_sent in [false, true] {
            let mut state = SearchLaneState::default();
            let id = json!("test");
            let key = state.reserve(id.clone()).unwrap();
            if first_sent {
                assert!(
                    state
                        .ready(key, Some(json!({"complete":false})), json!({}))
                        .is_some()
                );
            }
            assert_eq!(
                state.interrupt(&id),
                Some(json!({
                    "_tag":"Exit", "requestId":id,
                    "exit":{"_tag":"Failure", "cause":[{"_tag":"Interrupt", "fiberId":null}]}
                }))
            );
            assert!(state.ack(&id).is_none());
            assert!(state.interrupt(&id).is_none());
            let new_key = state.reserve(id.clone()).unwrap();
            assert_ne!(new_key, key);
            assert!(state.ready(key, None, json!({"stale":true})).is_none());
            assert!(state.ready(new_key, None, json!({})).is_some());
        }
    }
}
