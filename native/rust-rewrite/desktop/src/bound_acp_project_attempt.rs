//! One preissued Send for an explicitly injected bound ACP composer.
//! Keep this controller outside transient selection state for the life of
//! the handoff. It neither posts requests nor stores a draft itself.

use super::bound_acp_project_wire::{BoundRun, BoundTurn, valid_command_id, valid_prompt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BoundAttemptPhase {
    Ready,
    Unconfirmed,
    Running,
    Stopping,
    Stopped,
    Completed,
    CompletedUnavailable,
}

impl BoundAttemptPhase {
    fn terminal(self) -> bool {
        matches!(
            self,
            Self::Stopped | Self::Completed | Self::CompletedUnavailable
        )
    }
}

// Private selection epoch + request generation: an old HTTP completion
// cannot update the selected view or revive a retired hint.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct BoundAttemptKey {
    visit: u64,
    request: u64,
}

pub(crate) struct BoundProjectAttempt {
    command: String,
    // Captured before dispatch; exact, not normalized or reconstructed from
    // the currently editable UI. Once present this is never replaced.
    submitted: Option<String>,
    phase: BoundAttemptPhase,
    prefix: String,
    stop_requested: bool,
    selected: bool,
    visit: u64,
    request: u64,
}

impl BoundProjectAttempt {
    /// Only a fresh, trusted provisioning may mark the preissued command
    /// Ready. Recovery instead uses `resume` with retained submission data.
    pub(crate) fn new(command: &str) -> Option<Self> {
        valid_command_id(command).then(|| Self {
            command: command.to_owned(),
            submitted: None,
            phase: BoundAttemptPhase::Ready,
            prefix: String::new(),
            stop_requested: false,
            selected: false,
            visit: 0,
            request: 0,
        })
    }

    /// Restore a previously dispatched command, never a second Send.
    #[cfg(test)]
    pub(crate) fn resume(command: &str, submitted: &str) -> Option<Self> {
        let mut attempt = Self::new(command)?;
        if !valid_prompt(submitted) {
            return None;
        }
        attempt.submitted = Some(submitted.to_owned());
        attempt.phase = BoundAttemptPhase::Unconfirmed;
        Some(attempt)
    }

    pub(crate) fn select(&mut self, selected: bool) {
        if self.selected != selected {
            self.selected = selected;
            self.visit = self.visit.wrapping_add(1);
            self.prefix.clear();
            if matches!(
                self.phase,
                BoundAttemptPhase::Running | BoundAttemptPhase::Stopping
            ) {
                self.phase = BoundAttemptPhase::Unconfirmed;
            }
        }
    }

    pub(crate) fn command_id(&self) -> &str {
        &self.command
    }

    pub(crate) fn submitted(&self) -> Option<&str> {
        self.submitted.as_deref()
    }

    pub(crate) fn phase(&self) -> BoundAttemptPhase {
        self.phase
    }

    pub(crate) fn prefix(&self) -> &str {
        if self.selected && !self.stop_requested && self.phase == BoundAttemptPhase::Running {
            &self.prefix
        } else {
            ""
        }
    }

    pub(crate) fn can_send(&self) -> bool {
        self.selected && self.submitted.is_none() && self.phase == BoundAttemptPhase::Ready
    }

    pub(crate) fn begin_send(&mut self, draft: &str) -> Option<BoundAttemptKey> {
        if !self.can_send() || !valid_prompt(draft) {
            return None;
        }
        // Lock before the network call. Unknown and transport errors cannot
        // tell us the request was not delivered.
        self.submitted = Some(draft.to_owned());
        self.phase = BoundAttemptPhase::Unconfirmed;
        Some(self.next())
    }

    pub(crate) fn begin_stop(&mut self) -> Option<BoundAttemptKey> {
        if !self.selected || self.stop_requested || self.phase != BoundAttemptPhase::Running {
            return None;
        }
        self.stop_requested = true;
        self.phase = BoundAttemptPhase::Stopping;
        self.prefix.clear();
        Some(self.next())
    }

    pub(crate) fn begin_read(&mut self) -> Option<BoundAttemptKey> {
        (self.selected && !self.phase.terminal()).then(|| self.next())
    }

    /// Return the only result allowed to clear a matching composer draft:
    /// a new authoritative completion with both exact command and prompt.
    /// The caller still compares the current draft before clearing it.
    pub(crate) fn apply(
        &mut self,
        key: BoundAttemptKey,
        result: Result<BoundRun, &'static str>,
    ) -> Option<BoundTurn> {
        use BoundAttemptPhase as P;
        if !self.selected || self.phase.terminal() || key != self.key() {
            return None;
        }
        // Consume the observation; duplicate callbacks are stale too.
        self.next();
        self.prefix.clear();
        match result {
            Ok(BoundRun::Unknown) if self.phase == P::Ready => {}
            Ok(BoundRun::Running { prefix }) if self.submitted.is_some() => {
                if self.stop_requested {
                    self.phase = P::Stopping;
                } else {
                    self.phase = P::Running;
                    self.prefix = prefix;
                }
            }
            Ok(BoundRun::Stopping) if self.submitted.is_some() => {
                self.stop_requested = true;
                self.phase = P::Stopping;
            }
            Ok(BoundRun::Stopped) => self.phase = P::Stopped,
            Ok(BoundRun::CompletedUnavailable) => self.phase = P::CompletedUnavailable,
            Ok(BoundRun::Completed(turn))
                if turn.ordinal == 1
                    && self.command == turn.command_id
                    && self.submitted() == Some(turn.text.as_str()) =>
            {
                self.phase = P::Completed;
                return Some(turn);
            }
            _ => self.phase = P::Unconfirmed,
        }
        None
    }

    fn key(&self) -> BoundAttemptKey {
        BoundAttemptKey {
            visit: self.visit,
            request: self.request,
        }
    }

    fn next(&mut self) -> BoundAttemptKey {
        self.request = self.request.wrapping_add(1);
        self.key()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND: &str = "417195bb-38c8-4659-8380-60f06db746a9";
    const PROMPT: &str = "Exact draft";

    fn started() -> (BoundProjectAttempt, BoundAttemptKey) {
        let mut attempt = BoundProjectAttempt::new(COMMAND).unwrap();
        attempt.select(true);
        let key = attempt.begin_send(PROMPT).unwrap();
        (attempt, key)
    }

    fn turn(text: &str) -> BoundTurn {
        BoundTurn {
            ordinal: 1,
            command_id: COMMAND.into(),
            text: text.into(),
            reply: "A committed reply".into(),
            completed_at: "2026-12-07T00:00:01.000Z".into(),
        }
    }

    #[test]
    fn uncertain_send_and_late_selection_result_keep_same_locked_attempt() {
        let (mut attempt, send) = started();
        attempt.select(false);
        attempt.select(true);
        assert!(
            attempt
                .apply(send, Ok(BoundRun::Completed(turn(PROMPT))))
                .is_none()
        );
        let read = attempt.begin_read().unwrap();
        assert!(attempt.apply(read, Ok(BoundRun::Unknown)).is_none());
        assert_eq!(attempt.phase(), BoundAttemptPhase::Unconfirmed);
        assert_eq!(attempt.submitted(), Some(PROMPT));
        assert!(attempt.begin_send("changed draft").is_none());
        let read = attempt.begin_read().unwrap();
        assert!(attempt.apply(read, Err("timeout")).is_none());
        assert_eq!(attempt.command_id(), COMMAND);
        assert!(!attempt.can_send());
    }

    #[test]
    fn stop_hides_prefix_and_out_of_order_running_cannot_revive_it() {
        let (mut attempt, send) = started();
        let running = || {
            Ok(BoundRun::Running {
                prefix: "Bound live text".into(),
            })
        };
        attempt.apply(send, running());
        assert!(!attempt.prefix().is_empty());
        let read = attempt.begin_read().unwrap();
        let stop = attempt.begin_stop().unwrap();
        assert_eq!(attempt.prefix(), "");
        attempt.apply(read, running());
        attempt.apply(stop, Err("timeout"));
        let read = attempt.begin_read().unwrap();
        attempt.apply(read, running());
        assert_eq!(attempt.phase(), BoundAttemptPhase::Stopping);
        assert_eq!(attempt.prefix(), "");
        let read = attempt.begin_read().unwrap();
        assert!(attempt.apply(read, Ok(BoundRun::Stopped)).is_none());
        assert_eq!(attempt.submitted(), Some(PROMPT));
        assert!(!attempt.can_send());
    }

    #[test]
    fn only_exact_completion_returns_a_draft_clear_candidate() {
        let (mut attempt, send) = started();
        assert!(
            attempt
                .apply(send, Ok(BoundRun::Completed(turn("different"))))
                .is_none()
        );
        let read = attempt.begin_read().unwrap();
        assert!(
            attempt
                .apply(read, Ok(BoundRun::Completed(turn(PROMPT))))
                .is_some()
        );
        assert_eq!(attempt.phase(), BoundAttemptPhase::Completed);
        assert!(
            attempt
                .apply(read, Ok(BoundRun::Completed(turn(PROMPT))))
                .is_none()
        );

        let (mut attempt, send) = started();
        assert!(
            attempt
                .apply(send, Ok(BoundRun::CompletedUnavailable))
                .is_none()
        );
        assert_eq!(attempt.phase(), BoundAttemptPhase::CompletedUnavailable);
        assert_eq!(attempt.submitted(), Some(PROMPT));
        assert!(!attempt.can_send());
    }

    #[test]
    fn restoration_is_not_a_send_permission() {
        let mut attempt = BoundProjectAttempt::resume(COMMAND, PROMPT).unwrap();
        attempt.select(true);
        let key = attempt.begin_read().unwrap();
        assert!(attempt.apply(key, Ok(BoundRun::Unknown)).is_none());
        assert!(!attempt.can_send());
    }
}
