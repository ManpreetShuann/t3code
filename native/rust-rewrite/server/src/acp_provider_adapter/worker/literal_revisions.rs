//! Bounded opt-in observation of the exact native assistant text. Never
//! writes events, claims a receipt, or outlives the running provider turn.

use tokio::sync::watch;

use crate::services::orch_engine::ids::ProviderTurnId;

const MAX_NATIVE_MESSAGE_BYTES: usize = 128;
const MAX_TEXT_BYTES: usize = super::MAX_OUTPUT_BYTES;
const MAX_REVISIONS: u64 = 32;
const COALESCE_BYTES: usize = 128;

pub(crate) struct LiteralRevision {
    pub(crate) revision: u64,
    pub(crate) native_message_id: String,
    pub(crate) text: String,
}

pub(crate) struct LiteralRevisionReader(watch::Receiver<Option<ScopedRevision>>);

impl LiteralRevisionReader {
    pub(crate) fn snapshot(&self, turn: &ProviderTurnId, ordinal: i64) -> Option<LiteralRevision> {
        if self.0.has_changed().is_err() {
            return None;
        }
        let value = self.0.borrow();
        let current = value
            .as_ref()
            .filter(|current| &current.turn == turn && current.ordinal == ordinal)?;
        Some(LiteralRevision {
            revision: current.revision.revision,
            native_message_id: current.revision.native_message_id.clone(),
            text: current.revision.text.clone(),
        })
    }
}

struct ScopedRevision {
    turn: ProviderTurnId,
    ordinal: i64,
    revision: LiteralRevision,
}

pub(super) struct LiteralRevisions(watch::Sender<Option<ScopedRevision>>);

impl LiteralRevisions {
    pub(super) fn open() -> (Self, LiteralRevisionReader) {
        let (tx, rx) = watch::channel(None);
        (Self(tx), LiteralRevisionReader(rx))
    }

    pub(super) fn start<'a>(&'a self, turn: &'a ProviderTurnId, ordinal: i64) -> LiteralTurn<'a> {
        self.clear();
        LiteralTurn {
            source: self,
            turn,
            ordinal,
            native_message: None,
            text: String::new(),
            last_published: 0,
            revision: 0,
            retired: false,
        }
    }

    pub(super) fn clear(&self) {
        self.0.send_replace(None);
    }
}

pub(super) struct LiteralTurn<'a> {
    source: &'a LiteralRevisions,
    turn: &'a ProviderTurnId,
    ordinal: i64,
    native_message: Option<String>,
    text: String,
    last_published: usize,
    revision: u64,
    retired: bool,
}

impl LiteralTurn<'_> {
    pub(super) fn observe(&mut self, chunk: &str, native_message: Option<&str>) {
        if self.retired {
            return;
        }
        let Some(native_message) = native_message.filter(|id| {
            !id.is_empty()
                && id.len() <= MAX_NATIVE_MESSAGE_BYTES
                && id.trim() == *id
                && !id.chars().any(char::is_control)
        }) else {
            self.retire();
            return;
        };
        if self
            .native_message
            .as_deref()
            .is_some_and(|id| id != native_message)
            || chunk.contains('\0')
            || chunk.len() > MAX_TEXT_BYTES.saturating_sub(self.text.len())
        {
            self.retire();
            return;
        }
        if chunk.is_empty() {
            return;
        }
        self.native_message
            .get_or_insert_with(|| native_message.to_owned());
        self.text.push_str(chunk);
        if self.revision < MAX_REVISIONS
            && (self.revision == 0
                || self.text.len() - self.last_published >= COALESCE_BYTES
                || chunk.contains('\n'))
            && !self.text.trim().is_empty()
        {
            self.revision += 1;
            self.last_published = self.text.len();
            self.source.0.send_replace(Some(ScopedRevision {
                turn: self.turn.clone(),
                ordinal: self.ordinal,
                revision: LiteralRevision {
                    revision: self.revision,
                    native_message_id: native_message.to_owned(),
                    text: self.text.clone(),
                },
            }));
        }
    }

    pub(super) fn retire(&mut self) {
        self.source.clear();
        self.retired = true;
        self.native_message = None;
        self.text.clear();
    }
}

impl Drop for LiteralTurn<'_> {
    fn drop(&mut self) {
        self.source.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_literal_cumulative_text_only_for_exact_live_turn() {
        let turn = ProviderTurnId::new("exact-turn");
        let wrong = ProviderTurnId::new("wrong-turn");
        let (source, reader) = LiteralRevisions::open();
        {
            let mut live = source.start(&turn, 1);
            live.observe(" First 🦀\r\n", Some("message"));
            assert!(reader.snapshot(&wrong, 1).is_none());
            assert!(reader.snapshot(&turn, 2).is_none());
            let first = reader.snapshot(&turn, 1).unwrap();
            assert_eq!(first.text, " First 🦀\r\n");
            live.observe("Second\tpart\n", Some("message"));
            let second = reader.snapshot(&turn, 1).unwrap();
            assert_eq!(second.revision, first.revision + 1);
            assert_eq!(second.native_message_id, "message");
            assert_eq!(second.text, " First 🦀\r\nSecond\tpart\n");
        }
        assert!(reader.snapshot(&turn, 1).is_none());
    }

    #[test]
    fn invalid_or_unbound_observations_retire_without_resurrection() {
        let turn = ProviderTurnId::new("turn");
        let (source, reader) = LiteralRevisions::open();
        for (chunk, id) in [
            ("no id".to_owned(), None),
            ("new native message".to_owned(), Some("different")),
            ("unsafe NUL\0".to_owned(), Some("message")),
            ("x".repeat(MAX_TEXT_BYTES), Some("message")),
        ] {
            let mut live = source.start(&turn, 1);
            live.observe("Visible", Some("message"));
            assert!(reader.snapshot(&turn, 1).is_some());
            live.observe(&chunk, id);
            live.observe("Never restored\n", Some("message"));
            assert!(reader.snapshot(&turn, 1).is_none());
        }
    }

    #[test]
    fn publications_are_bounded_even_across_many_small_chunks() {
        let turn = ProviderTurnId::new("turn");
        let (source, reader) = LiteralRevisions::open();
        let mut live = source.start(&turn, 1);
        for _ in 0..(MAX_REVISIONS * 3) {
            live.observe("x\n", Some("same"));
        }
        let last = reader.snapshot(&turn, 1).unwrap();
        assert_eq!(last.revision, MAX_REVISIONS);
        assert_eq!(last.text.len() as u64, MAX_REVISIONS * 2);
        source.clear();
        assert!(reader.snapshot(&turn, 1).is_none());
    }
}
