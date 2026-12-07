//! Opt-in volatile latest-value progress. This cannot affect the adapter's
//! terminal broadcast, transport confirmations, or eventual SQLite result.

use std::sync::Mutex;

use serde_json::Value;
use tokio::sync::watch;

use super::fixture_plan::{PlanView, convert};
use crate::acp_transport::PlanUpdate;

use crate::services::orch_engine::ids::ProviderTurnId;

const MAX_PREFIX_BYTES: usize = 2048;
const COALESCE_BYTES: usize = 64;
const MAX_MESSAGE_ID_BYTES: usize = 128;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ProvisionalText {
    pub(super) turn: ProviderTurnId,
    pub(super) ordinal: i64,
    pub(super) revision: u64,
    pub(super) prefix: String,
    message_id: Option<String>,
}

/// No guard into the watch's storage can escape to a slow consumer.
#[cfg(test)]
pub(super) struct ProgressReader(watch::Receiver<Option<ProvisionalText>>);

#[cfg(test)]
impl ProgressReader {
    pub(super) fn snapshot(&self) -> Option<ProvisionalText> {
        self.0.borrow().clone()
    }
}

pub(in crate::acp_provider_adapter) struct Progress {
    exact_message: bool,
    source: watch::Sender<Option<ProvisionalText>>,
    state: Mutex<ProgressState>,
    plan: Option<watch::Sender<Option<ProvisionalPlan>>>,
    ack: Option<watch::Sender<Option<PromptAcknowledgement>>>,
}

#[derive(Default)]
struct ProgressState {
    ordinal: i64,
    revision: u64,
    current: Option<Current>,
    held: Option<ProviderTurnId>,
}

#[derive(Clone)]
struct ProvisionalPlan {
    turn: ProviderTurnId,
    ordinal: i64,
    value: Value,
}

struct PromptAcknowledgement {
    turn: ProviderTurnId,
    ordinal: i64,
}

struct Current {
    plan_revision: u64,
    plan_closed: bool,
    message_id: Option<String>,
    turn: ProviderTurnId,
    prefix: String,
    published_len: usize,
    full: bool,
}

#[cfg(test)]
pub(super) fn channel() -> (Progress, ProgressReader) {
    let (progress, reader) = new_channel(false);
    (progress, ProgressReader(reader))
}

pub(in crate::acp_provider_adapter) fn fixture_channel() -> (Progress, FixtureProgressReader) {
    let (mut progress, reader) = new_channel(true);
    let (ack, ack_reader) = watch::channel(None);
    progress.ack = Some(ack);
    (
        progress,
        FixtureProgressReader {
            text: reader,
            plan: None,
            ack: ack_reader,
        },
    )
}

pub(in crate::acp_provider_adapter) fn fixture_plan_channel() -> (Progress, FixtureProgressReader) {
    let (mut progress, mut progress_reader) = fixture_channel();
    let (plan, reader) = watch::channel(None);
    progress.plan = Some(plan);
    progress_reader.plan = Some(reader);
    (progress, progress_reader)
}

fn new_channel(exact_message: bool) -> (Progress, watch::Receiver<Option<ProvisionalText>>) {
    let (source, reader) = watch::channel(None);
    (
        Progress {
            source,
            state: Mutex::new(ProgressState::default()),
            exact_message,
            plan: None,
            ack: None,
        },
        reader,
    )
}

pub(crate) struct FixtureProgressReader {
    text: watch::Receiver<Option<ProvisionalText>>,
    plan: Option<watch::Receiver<Option<ProvisionalPlan>>>,
    ack: watch::Receiver<Option<PromptAcknowledgement>>,
}

impl FixtureProgressReader {
    /// Live fixture-only wire acknowledgment, not proof of completion or
    /// a receipt that can be used after restart.
    pub(crate) fn acknowledged(&self, turn: &ProviderTurnId, ordinal: i64) -> bool {
        self.ack
            .borrow()
            .as_ref()
            .is_some_and(|value| &value.turn == turn && value.ordinal == ordinal)
    }

    pub(crate) fn snapshot(
        &self,
        turn: &ProviderTurnId,
        ordinal: i64,
        message_id: &str,
    ) -> Option<String> {
        let state = self.text.borrow();
        let current = state.as_ref().filter(|v| {
            &v.turn == turn && v.ordinal == ordinal && v.message_id.as_deref() == Some(message_id)
        })?;
        Some(current.prefix.clone())
    }

    pub(crate) fn plan(&self, turn: &ProviderTurnId, ordinal: i64) -> Option<Value> {
        let state = self.plan.as_ref()?.borrow();
        let current = state
            .as_ref()
            .filter(|value| &value.turn == turn && value.ordinal == ordinal)?;
        Some(current.value.clone())
    }
}

impl Progress {
    #[cfg(test)]
    pub(super) fn test_reader(&self) -> ProgressReader {
        ProgressReader(self.source.subscribe())
    }

    pub(super) fn start(&self, turn: &ProviderTurnId, ordinal: i64) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if ordinal <= state.ordinal {
            return;
        }
        state.ordinal = ordinal;
        state.held = None;
        state.current = Some(Current {
            plan_revision: 0,
            plan_closed: false,
            message_id: None,
            turn: turn.clone(),
            prefix: String::new(),
            published_len: 0,
            full: false,
        });
        self.clear_snapshot();
    }

    #[cfg(test)]
    pub(super) fn append(&self, turn: &ProviderTurnId, chunk: &str) {
        self.append_observed(turn, chunk, None)
    }

    pub(super) fn append_observed(
        &self,
        turn: &ProviderTurnId,
        chunk: &str,
        message_id: Option<&str>,
    ) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let Some(current) = state
            .current
            .as_mut()
            .filter(|current| &current.turn == turn)
        else {
            return;
        };
        if self.exact_message {
            let valid = message_id.filter(|id| {
                !id.is_empty()
                    && id.len() <= MAX_MESSAGE_ID_BYTES
                    && id.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.')
                    })
            });
            let Some(id) =
                valid.filter(|id| current.message_id.as_deref().is_none_or(|old| old == *id))
            else {
                state.current = None;
                self.clear_snapshot();
                return;
            };
            if current.message_id.is_none() {
                current.message_id = Some(id.to_owned());
            }
        }
        if !displayable(chunk) {
            // Once poisoned, later data on this turn cannot revive a preview.
            state.current = None;
            self.clear_snapshot();
            return;
        }
        if chunk.is_empty() || current.full {
            return;
        }
        let available = MAX_PREFIX_BYTES - current.prefix.len();
        let mut end = chunk.len().min(available);
        while !chunk.is_char_boundary(end) {
            end -= 1;
        }
        current.prefix.push_str(&chunk[..end]);
        // Freeze an actual UTF-8 prefix. If a whole next scalar does not
        // fit, don't skip it and resume at later text.
        current.full = end != chunk.len() || current.prefix.len() == MAX_PREFIX_BYTES;
        let size = current.prefix.len();
        if size == current.published_len
            || (current.published_len > 0
                && size - current.published_len < COALESCE_BYTES
                && !current.full)
        {
            return;
        }
        current.published_len = size;
        let prefix = current.prefix.clone();
        let message_id = current.message_id.clone();
        let Some(revision) = state.revision.checked_add(1) else {
            state.current = None;
            self.clear_snapshot();
            return;
        };
        state.revision = revision;
        self.source.send_replace(Some(ProvisionalText {
            turn: turn.clone(),
            ordinal: state.ordinal,
            message_id,
            revision,
            prefix,
        }));
    }

    pub(super) fn acknowledge(&self, turn: &ProviderTurnId, ordinal: i64) {
        let Some(writer) = &self.ack else {
            return;
        };
        let Ok(state) = self.state.lock() else {
            return;
        };
        if ordinal != state.ordinal
            || state
                .current
                .as_ref()
                .is_none_or(|current| &current.turn != turn)
        {
            return;
        }
        writer.send_if_modified(|value| {
            if value.is_some() {
                return false;
            }
            *value = Some(PromptAcknowledgement {
                turn: turn.clone(),
                ordinal,
            });
            true
        });
    }

    pub(super) fn observes_plan(&self) -> bool {
        self.plan.is_some()
    }

    pub(super) fn observe_plan(&self, turn: &ProviderTurnId, update: PlanUpdate) {
        let Some(writer) = &self.plan else {
            return;
        };
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let ordinal = state.ordinal;
        if !matches!(ordinal, 1 | 2) {
            return;
        }
        let Some(current) = state
            .current
            .as_mut()
            .filter(|c| !c.plan_closed && &c.turn == turn)
        else {
            return;
        };
        let revision = current.plan_revision.saturating_add(1);
        let id = crate::preview_wire_peer::staged_plan_id(ordinal as usize);
        match convert(update, id, revision) {
            PlanView::Ignore => {}
            PlanView::Clear => {
                current.plan_closed = true;
                writer.send_if_modified(|value| value.take().is_some());
            }
            PlanView::Replace(value) => {
                current.plan_revision = revision;
                writer.send_replace(Some(ProvisionalPlan {
                    turn: turn.clone(),
                    ordinal,
                    value,
                }));
            }
        }
    }

    pub(super) fn retire(&self, turn: &ProviderTurnId) {
        self.finish(turn, false);
    }

    /// Retire mutable progress for one turn. Only an explicitly opted-in
    /// fixture whose caller validated natural completion may keep the watch
    /// values already published while the actor settles the durable result.
    /// An exact reader can see that prefix only through the still-running
    /// actor slot; this never flushes the coalesced tail or yields a terminal
    /// outcome. The next accepted start and worker drop clear the watch values.
    pub(super) fn finish(&self, turn: &ProviderTurnId, hold_natural: bool) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state
            .current
            .as_ref()
            .is_some_and(|current| &current.turn == turn)
        {
            state.current = None;
            if self.exact_message && hold_natural {
                state.held = Some(turn.clone());
            } else {
                self.clear_snapshot();
            }
        } else if !hold_natural && state.held.as_ref() == Some(turn) {
            // If broadcasting the natural tail loses its consumer, a second
            // exact retirement scrubs the provisional handoff immediately.
            state.held = None;
            self.clear_snapshot();
        }
    }

    fn clear_snapshot(&self) {
        self.source.send_if_modified(|value| value.take().is_some());
        if let Some(writer) = &self.ack {
            writer.send_if_modified(|value| value.take().is_some());
        }
        if let Some(writer) = &self.plan {
            writer.send_if_modified(|value| value.take().is_some());
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        // Worker task abort, timeout, or address loss must not leave a
        // previously cloned reader able to observe stale provisional text.
        self.clear_snapshot();
    }
}

fn displayable(text: &str) -> bool {
    !text.chars().any(|ch| {
        (ch.is_control() && !matches!(ch, '\n' | '\t'))
            || matches!(
                ch,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_acknowledgement_is_scoped_and_never_revives_retired_progress() {
        let (progress, reader) = fixture_plan_channel();
        let turn = ProviderTurnId::new("scoped");
        let sibling = ProviderTurnId::new("sibling");
        progress.start(&turn, 1);
        assert!(!reader.acknowledged(&turn, 1));
        progress.acknowledge(&sibling, 1);
        progress.acknowledge(&turn, 2);
        assert!(!reader.acknowledged(&turn, 1));

        progress.acknowledge(&turn, 1);
        progress.acknowledge(&turn, 1);
        assert!(reader.acknowledged(&turn, 1));
        assert!(!reader.acknowledged(&sibling, 1));
        assert!(!reader.acknowledged(&turn, 2));
        progress.finish(&turn, true);
        assert!(reader.acknowledged(&turn, 1));

        // A newer ordinal cannot inherit an acknowledgement, even when the
        // fixture deliberately reuses the identity to probe this fence.
        progress.start(&turn, 2);
        progress.acknowledge(&turn, 1);
        assert!(!reader.acknowledged(&turn, 1));
        assert!(!reader.acknowledged(&turn, 2));
        progress.acknowledge(&turn, 2);
        assert!(reader.acknowledged(&turn, 2));
        progress.retire(&turn);
        progress.acknowledge(&turn, 2);
        assert!(!reader.acknowledged(&turn, 2));
    }

    #[test]
    fn fixture_acknowledgement_clears_on_invalidated_text_failure_and_drop() {
        let (progress, reader) = fixture_channel();
        let turn = ProviderTurnId::new("scoped");
        progress.start(&turn, 1);
        progress.acknowledge(&turn, 1);
        assert!(reader.acknowledged(&turn, 1));
        progress.append_observed(&turn, "first", Some("id"));
        progress.append_observed(&turn, "wrong message", Some("unrelated"));
        progress.acknowledge(&turn, 1);
        assert!(!reader.acknowledged(&turn, 1));

        progress.start(&turn, 2);
        progress.acknowledge(&turn, 2);
        progress.finish(&turn, false);
        assert!(!reader.acknowledged(&turn, 2));

        progress.start(&turn, 3);
        progress.acknowledge(&turn, 3);
        progress.finish(&turn, true);
        assert!(reader.acknowledged(&turn, 3));
        drop(progress);
        assert!(!reader.acknowledged(&turn, 3));
    }

    #[test]
    fn fixture_reader_requires_exact_turn_ordinal_and_one_bounded_wire_id() {
        let (progress, reader) = fixture_channel();
        let turn = ProviderTurnId::new("current");
        let other = ProviderTurnId::new("other");
        progress.start(&turn, 1);
        progress.append_observed(&turn, "prefix", Some("exact-id"));
        assert_eq!(
            reader.snapshot(&turn, 1, "exact-id").as_deref(),
            Some("prefix")
        );
        assert!(reader.snapshot(&other, 1, "exact-id").is_none());
        assert!(reader.snapshot(&turn, 2, "exact-id").is_none());
        assert!(reader.snapshot(&turn, 1, "wrong-id").is_none());
        progress.append_observed(&turn, "must not mix", Some("wrong-id"));
        progress.append_observed(&turn, "must not revive", Some("exact-id"));
        assert!(reader.snapshot(&turn, 1, "exact-id").is_none());
        progress.start(&other, 2);
        progress.append_observed(&other, "no V2 ID", None);
        assert!(reader.snapshot(&other, 2, "exact-id").is_none());
    }

    #[test]
    fn fixture_natural_finish_freezes_only_the_published_exact_prefix() {
        let (progress, reader) = fixture_channel();
        let first = ProviderTurnId::new("first");
        let second = ProviderTurnId::new("second");
        progress.start(&first, 1);
        progress.append_observed(&first, "visible prefix", Some("first-message"));
        progress.append_observed(&first, " coalesced tail", Some("first-message"));
        progress.finish(&second, true);
        progress.finish(&first, true);
        progress.append_observed(
            &first,
            &"late".repeat(COALESCE_BYTES),
            Some("first-message"),
        );
        assert_eq!(
            reader.snapshot(&first, 1, "first-message").as_deref(),
            Some("visible prefix")
        );
        assert!(reader.snapshot(&first, 2, "first-message").is_none());
        assert!(reader.snapshot(&first, 1, "wrong-message").is_none());
        assert!(reader.snapshot(&second, 1, "first-message").is_none());

        progress.start(&first, 1);
        assert_eq!(
            reader.snapshot(&first, 1, "first-message").as_deref(),
            Some("visible prefix")
        );
        progress.start(&second, 2);
        progress.finish(&first, true);
        assert!(reader.snapshot(&first, 1, "first-message").is_none());
        progress.append_observed(&second, "new prefix", Some("second-message"));
        assert_eq!(
            reader.snapshot(&second, 2, "second-message").as_deref(),
            Some("new prefix")
        );
        progress.finish(&second, false);
        assert!(reader.snapshot(&second, 2, "second-message").is_none());
    }

    #[test]
    fn natural_finish_requires_opt_in_and_drop_scrubs_held_fixture() {
        let turn = ProviderTurnId::new("turn");
        let (plain, plain_reader) = channel();
        plain.start(&turn, 1);
        plain.append(&turn, "plain");
        plain.finish(&turn, true);
        assert!(plain_reader.snapshot().is_none());

        let (fixture, fixture_reader) = fixture_channel();
        fixture.start(&turn, 1);
        fixture.append_observed(&turn, "fixture", Some("message"));
        fixture.finish(&turn, true);
        assert!(fixture_reader.snapshot(&turn, 1, "message").is_some());
        fixture.retire(&ProviderTurnId::new("sibling"));
        assert!(fixture_reader.snapshot(&turn, 1, "message").is_some());
        fixture.retire(&turn);
        assert!(fixture_reader.snapshot(&turn, 1, "message").is_none());

        fixture.start(&turn, 2);
        fixture.append_observed(&turn, "fixture", Some("message"));
        fixture.finish(&turn, true);
        assert!(fixture_reader.snapshot(&turn, 2, "message").is_some());
        drop(fixture);
        assert!(fixture_reader.snapshot(&turn, 2, "message").is_none());
    }

    #[test]
    fn exact_monotonic_turn_coalesces_and_retires_without_history() {
        let first = ProviderTurnId::new("first");
        let second = ProviderTurnId::new("second");
        let (progress, reader) = channel();
        progress.start(&first, 1);
        assert!(reader.snapshot().is_none());
        progress.append(&first, "a");
        let one = reader.snapshot().unwrap();
        progress.append(&first, "b");
        assert_eq!(reader.snapshot().unwrap(), one); // Tiny update coalesced.
        progress.append(&first, &"c".repeat(COALESCE_BYTES));
        let two = reader.snapshot().unwrap();
        assert_eq!(two.revision, one.revision + 1);
        assert!(two.prefix.starts_with("ab"));
        progress.retire(&first);
        progress.append(&first, "never publish after cancellation");
        assert!(reader.snapshot().is_none());
        progress.start(&second, 2);
        progress.start(&first, 1);
        progress.append(&first, "wrong turn");
        progress.retire(&first);
        progress.append(&second, "next");
        let next = reader.snapshot().unwrap();
        assert_eq!(next.turn, second);
        assert_eq!(next.ordinal, 2);
        assert!(next.revision > two.revision);
        assert_eq!(next.prefix, "next");
        drop(progress);
        assert!(reader.snapshot().is_none());
    }

    #[test]
    fn bounds_prefix_without_skipping_a_scalar_and_scrubs_unsafe_chunks() {
        let turn = ProviderTurnId::new("turn");
        let (progress, reader) = channel();
        progress.start(&turn, 1);
        let ascii = "x".repeat(MAX_PREFIX_BYTES - 2);
        progress.append(&turn, &ascii);
        progress.append(&turn, "a€tail");
        let capped = reader.snapshot().unwrap();
        assert_eq!(capped.prefix, format!("{ascii}a"));
        assert_eq!(capped.prefix.len(), MAX_PREFIX_BYTES - 1);
        progress.append(&turn, "z");
        assert_eq!(reader.snapshot().unwrap(), capped);
        progress.append(&turn, "\u{202e}unsafe");
        assert!(reader.snapshot().is_none());
        progress.append(&turn, "valid but poisoned");
        assert!(reader.snapshot().is_none());
    }

    #[test]
    fn slow_consumer_holds_only_a_detached_copy_and_can_read_latest() {
        let turn = ProviderTurnId::new("slow-reader");
        let (progress, mut reader) = channel();
        progress.start(&turn, 1);
        progress.append(&turn, "first");
        let early = reader.snapshot().unwrap();
        let _ = reader.0.borrow_and_update();

        let chunk = "é".repeat(COALESCE_BYTES / 2);
        // Deliberately do not poll the receiver during this burst. A slow
        // subscriber gets one latest, capped prefix, not a queue of deltas.
        for _ in 0..MAX_PREFIX_BYTES {
            progress.append(&turn, &chunk);
        }
        assert!(reader.0.has_changed().unwrap());
        let latest = reader.snapshot().unwrap();
        assert_eq!(latest.prefix.len(), MAX_PREFIX_BYTES - 1);
        assert!(latest.prefix.starts_with("first"));
        assert!(latest.prefix[5..].chars().all(|ch| ch == 'é'));
        assert_eq!(latest.turn, turn);
        assert_eq!(latest.ordinal, 1);
        assert!(latest.revision > early.revision);
        assert_eq!(early.prefix, "first");

        assert_eq!(*reader.0.borrow_and_update(), Some(latest));
        assert!(!reader.0.has_changed().unwrap());
        progress.retire(&turn);
        assert!(reader.0.has_changed().unwrap());
        assert!(reader.snapshot().is_none());
    }

    #[test]
    fn retirement_never_flushes_a_coalesced_tail_to_recovering_readers() {
        let (progress, mut fast) = channel();
        let mut stalled = ProgressReader(progress.source.subscribe());

        // The watch is turn-scoped, not a replay of the original segment
        // events. Retirement must discard bytes held behind the coalescing
        // threshold rather than carrying them into a subsequent start.
        let turn = ProviderTurnId::new("replayed-wire-id");
        progress.start(&turn, 1);
        progress.append(&turn, "old prefix");
        let old = fast.0.borrow_and_update().clone().unwrap();
        progress.append(&turn, " pending tail");
        assert!(!fast.0.has_changed().unwrap());

        progress.retire(&turn);
        assert!(fast.0.has_changed().unwrap());
        assert!(fast.0.borrow_and_update().is_none());
        let mut recovered = ProgressReader(progress.source.subscribe());
        assert!(recovered.snapshot().is_none());
        assert!(!recovered.0.has_changed().unwrap());

        progress.start(&turn, 1);
        progress.append(&turn, &"x".repeat(COALESCE_BYTES));
        assert!(!fast.0.has_changed().unwrap());
        assert!(!recovered.0.has_changed().unwrap());
        assert!(stalled.snapshot().is_none());

        // A strictly newer ordinal is a fresh start even if the provider
        // reuses an identifier; no old snapshot or unpublished bytes join it.
        progress.start(&turn, 2);
        progress.append(&turn, "new prefix");
        let new = fast.0.borrow_and_update().clone().unwrap();
        assert_eq!(new.ordinal, 2);
        assert_eq!(new.revision, old.revision + 1);
        assert_eq!(new.prefix, "new prefix");
        assert_eq!(*stalled.0.borrow_and_update(), Some(new.clone()));
        assert_eq!(*recovered.0.borrow_and_update(), Some(new));
        assert!(!stalled.0.has_changed().unwrap());
        assert!(!recovered.0.has_changed().unwrap());
    }

    #[test]
    fn poisoned_unpublished_tail_scrubs_the_last_snapshot_and_allows_fresh_recovery() {
        let old = ProviderTurnId::new("poisoned");
        let next = ProviderTurnId::new("recovery");
        let (progress, mut reader) = channel();
        progress.start(&old, 1);
        progress.append(&old, "visible");
        let prior = reader.0.borrow_and_update().clone().unwrap();
        progress.append(&old, &"a".repeat(COALESCE_BYTES - 1));
        assert!(!reader.0.has_changed().unwrap());

        // A single unsafe scalar must scrub even though this chunk alone
        // would not have been eligible as useful output.
        progress.append(&old, "\u{2067}");
        assert!(reader.0.has_changed().unwrap());
        assert!(reader.0.borrow_and_update().is_none());
        progress.append(&old, &"b".repeat(COALESCE_BYTES));
        assert!(!reader.0.has_changed().unwrap());

        progress.start(&next, 2);
        progress.append(&next, "fresh");
        let after = reader.0.borrow_and_update().clone().unwrap();
        assert_eq!(after.turn, next);
        assert_eq!(after.ordinal, 2);
        assert_eq!(after.revision, prior.revision + 1);
        assert_eq!(after.prefix, "fresh");
        assert_eq!(prior.prefix, "visible");
    }

    #[test]
    fn a_late_reader_gets_exact_current_turn_after_all_readers_leave() {
        let first = ProviderTurnId::new("lost-reader");
        let second = ProviderTurnId::new("new-reader");
        let (progress, reader) = channel();
        progress.start(&first, 1);
        progress.append(&first, "old prefix");
        let old_revision = reader.snapshot().unwrap().revision;
        drop(reader);
        assert_eq!(progress.source.receiver_count(), 0);

        progress.start(&second, 2);
        assert!(progress.source.borrow().is_none());
        progress.start(&first, 1);
        progress.append(&first, "not retained");
        progress.append(&second, "fresh prefix");
        progress.retire(&first);

        let late = ProgressReader(progress.source.subscribe());
        let current = late.snapshot().unwrap();
        assert_eq!(current.turn, second);
        assert_eq!(current.ordinal, 2);
        assert_eq!(current.revision, old_revision + 1);
        assert_eq!(current.prefix, "fresh prefix");
        drop(progress);
        assert!(late.snapshot().is_none());
    }
}
