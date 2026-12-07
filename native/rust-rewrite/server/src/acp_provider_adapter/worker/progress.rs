//! Test-only volatile latest-value progress. This cannot affect the adapter's
//! terminal broadcast, transport confirmations, or eventual SQLite result.

use std::sync::Mutex;

use tokio::sync::watch;

use crate::services::orch_engine::ids::ProviderTurnId;

const MAX_PREFIX_BYTES: usize = 2048;
const COALESCE_BYTES: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ProvisionalText {
    pub(super) turn: ProviderTurnId,
    pub(super) ordinal: i64,
    pub(super) revision: u64,
    pub(super) prefix: String,
}

/// No guard into the watch's storage can escape to a slow consumer.
pub(super) struct ProgressReader(watch::Receiver<Option<ProvisionalText>>);

impl ProgressReader {
    pub(super) fn snapshot(&self) -> Option<ProvisionalText> {
        self.0.borrow().clone()
    }
}

pub(super) struct Progress {
    source: watch::Sender<Option<ProvisionalText>>,
    state: Mutex<ProgressState>,
}

#[derive(Default)]
struct ProgressState {
    ordinal: i64,
    revision: u64,
    current: Option<Current>,
}

struct Current {
    turn: ProviderTurnId,
    prefix: String,
    published_len: usize,
    full: bool,
}

pub(super) fn channel() -> (Progress, ProgressReader) {
    let (source, reader) = watch::channel(None);
    (
        Progress {
            source,
            state: Mutex::new(ProgressState::default()),
        },
        ProgressReader(reader),
    )
}

impl Progress {
    pub(super) fn start(&self, turn: &ProviderTurnId, ordinal: i64) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if ordinal <= state.ordinal {
            return;
        }
        state.ordinal = ordinal;
        state.current = Some(Current {
            turn: turn.clone(),
            prefix: String::new(),
            published_len: 0,
            full: false,
        });
        self.clear_snapshot();
    }

    pub(super) fn append(&self, turn: &ProviderTurnId, chunk: &str) {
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
        let Some(revision) = state.revision.checked_add(1) else {
            state.current = None;
            self.clear_snapshot();
            return;
        };
        state.revision = revision;
        self.source.send_replace(Some(ProvisionalText {
            turn: turn.clone(),
            ordinal: state.ordinal,
            revision,
            prefix,
        }));
    }

    pub(super) fn retire(&self, turn: &ProviderTurnId) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state
            .current
            .as_ref()
            .is_some_and(|current| &current.turn == turn)
        {
            state.current = None;
            self.clear_snapshot();
        }
    }

    fn clear_snapshot(&self) {
        self.source.send_if_modified(|value| value.take().is_some());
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
