//! An opt-in permission challenge for a generated, in-memory ACP peer only.
//! This is not an authorization mechanism for running local tools.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::{sync::oneshot, time::Instant};
use uuid::Uuid;

use super::{Failure, Key, Phase, Runs, canonical_uuid};
use crate::{fixture_acp_permission::FixturePermissionDecision, native_project_store::StoreError};

const FIXTURE_LABEL: &str = "Show a generated preview message";
const LEASE: Duration = Duration::from_secs(3);
const LIFETIME: Duration = Duration::from_secs(14);
pub(super) const RUN_TIMEOUT: Duration = Duration::from_secs(17);

#[derive(Serialize)]
pub(super) struct Snapshot<'a> {
    challenge: &'a str,
    label: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Answer {
    challenge: String,
    decision: Choice,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Choice {
    AllowOnce,
    Deny,
}

pub(super) struct Pending {
    challenge: String,
    lease_until: Instant,
    expires_at: Instant,
    sender: oneshot::Sender<FixturePermissionDecision>,
}

impl Pending {
    fn new(now: Instant, sender: oneshot::Sender<FixturePermissionDecision>) -> Self {
        Self {
            challenge: Uuid::new_v4().to_string(),
            lease_until: now + LEASE,
            expires_at: now + LIFETIME,
            sender,
        }
    }

    pub(super) fn refresh(&mut self, now: Instant) {
        // A missed heartbeat cannot reopen the permission, even if the worker
        // which is waiting on the deadline has not been polled again yet.
        if self.is_live(now) {
            self.lease_until = self.expires_at.min(now + LEASE);
        }
    }

    pub(super) fn snapshot(&self, now: Instant) -> Option<Snapshot<'_>> {
        self.is_live(now).then_some(Snapshot {
            challenge: &self.challenge,
            label: FIXTURE_LABEL,
        })
    }

    fn is_live(&self, now: Instant) -> bool {
        now < self.lease_until
    }

    pub(super) fn accepts(&self, answer: &Answer, now: Instant) -> bool {
        self.is_live(now) && canonical_uuid(&answer.challenge) && self.challenge == answer.challenge
    }

    pub(super) fn answer(self, answer: Answer) -> Result<(), Failure> {
        let decision = match answer.decision {
            Choice::AllowOnce => FixturePermissionDecision::AllowOnce,
            Choice::Deny => FixturePermissionDecision::Deny,
        };
        self.sender
            .send(decision)
            .map_err(|_| Failure::Store(StoreError::Conflict))
    }
}

pub(super) async fn wait(runs: &Runs, key: &Key) -> FixturePermissionDecision {
    let (sender, mut receiver) = oneshot::channel();
    let deadline = {
        let Ok(mut entries) = runs.entries() else {
            return FixturePermissionDecision::Cancelled;
        };
        let Some(entry) = entries.get_mut(key) else {
            return FixturePermissionDecision::Cancelled;
        };
        if entry.phase != Phase::Running || !entry.permission_mode || entry.permission.is_some() {
            return FixturePermissionDecision::Cancelled;
        }
        let pending = Pending::new(Instant::now(), sender);
        let deadline = pending.lease_until;
        entry.permission = Some(pending);
        deadline
    };
    let mut deadline = deadline;
    loop {
        tokio::select! {
            biased;
            result = &mut receiver => return result.unwrap_or(FixturePermissionDecision::Cancelled),
            () = tokio::time::sleep_until(deadline) => {
                let Ok(mut entries) = runs.entries() else {
                    return FixturePermissionDecision::Cancelled;
                };
                let Some(entry) = entries.get_mut(key) else {
                    return FixturePermissionDecision::Cancelled;
                };
                let Some(pending) = entry.permission.as_ref() else {
                    // Successful Answer also takes the slot while holding this
                    // lock before sending the decision on the channel.
                    return receiver.try_recv().unwrap_or(FixturePermissionDecision::Cancelled);
                };
                if !pending.is_live(Instant::now()) {
                    entry.permission = None;
                    return FixturePermissionDecision::Cancelled;
                }
                deadline = pending.lease_until;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(challenge: &str) -> Answer {
        Answer {
            challenge: challenge.into(),
            decision: Choice::AllowOnce,
        }
    }

    #[test]
    fn stale_or_wrong_challenges_never_become_usable() {
        let start = Instant::now();
        let (sender, _) = oneshot::channel();
        let mut pending = Pending::new(start, sender);
        let exact = answer(&pending.challenge);
        assert!(pending.accepts(&exact, start));
        assert!(!pending.accepts(&answer(&Uuid::new_v4().to_string()), start));
        assert!(!pending.accepts(&answer(&pending.challenge.to_uppercase()), start));
        let expired = start + LEASE;
        pending.refresh(expired);
        assert!(pending.snapshot(expired).is_none());
        assert!(!pending.accepts(&exact, expired));
    }

    #[test]
    fn authenticated_heartbeats_extend_lease_but_not_hard_deadline() {
        let start = Instant::now();
        let (sender, _) = oneshot::channel();
        let mut pending = Pending::new(start, sender);
        for elapsed in (2..14).step_by(2) {
            let now = start + Duration::from_secs(elapsed);
            assert!(pending.snapshot(now).is_some());
            pending.refresh(now);
        }
        assert!(pending.snapshot(start + LIFETIME).is_none());
        assert_eq!(pending.lease_until, start + LIFETIME);
    }

    #[test]
    fn exact_deny_is_delivered_as_negative_choice() {
        let (sender, mut receiver) = oneshot::channel();
        let pending = Pending::new(Instant::now(), sender);
        let mut input = answer(&pending.challenge);
        input.decision = Choice::Deny;
        assert!(pending.answer(input).is_ok());
        assert!(matches!(
            receiver.try_recv(),
            Ok(FixturePermissionDecision::Deny)
        ));
    }
}
