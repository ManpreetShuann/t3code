//! Pure replay planning for `orchestration.subscribeThread`. The existing
//! service still owns the RPC; these helpers read no store and send no frames.

use std::io::{self, Write};

use serde_json::{Value, json};

use super::super::{Dispatch, ServiceContext};

pub const THREAD_RESUME_MAX_REPLAY_EVENTS: usize = 128;
pub const THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES: usize = 1_048_576;
pub const THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES: usize = 1_048_576;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadResumePlan {
    /// The caller must load a real snapshot and use its own sequence for live continuation.
    Snapshot,
    /// Replay the exclusive/inclusive range, then continue live from the store high-water.
    Replay {
        after_sequence: u64,
        through_sequence: u64,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReplayStats {
    pub event_count: usize,
    pub raw_payload_bytes: usize,
    /// True only for retained creation with a currently present thread shell.
    pub has_create_with_current_shell: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReplayWindow {
    pub after_sequence: u64,
    pub high_water: u64,
}

impl ReplayWindow {
    /// Check before loading replay. A thread already at its own high-water
    /// must not be forced to snapshot by pruning elsewhere in the stream.
    pub fn is_available(self, pruned_through: u64) -> bool {
        self.after_sequence <= self.high_water
            && (self.after_sequence == self.high_water || self.after_sequence >= pruned_through)
    }

    /// Check stored stats before decoding/projecting replay rows.
    pub fn admits_stored(self, pruned_through: u64, stats: ReplayStats) -> bool {
        self.is_available(pruned_through)
            && stats.event_count <= THREAD_RESUME_MAX_REPLAY_EVENTS
            && stats.raw_payload_bytes <= THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES
            && !stats.has_create_with_current_shell
    }

    /// Final check with the latest pruning watermark *after* loading replay.
    /// Input must be final projected wire items, after deletion truncation and
    /// update coalescing; no store row or cursor is invented by this helper.
    pub fn finish(
        self,
        pruned_through: u64,
        stats: ReplayStats,
        projected_items: &[Value],
    ) -> ThreadResumePlan {
        if !self.admits_stored(pruned_through, stats)
            || projected_items.len() > THREAD_RESUME_MAX_REPLAY_EVENTS
            || !wire_fits(projected_items)
        {
            return ThreadResumePlan::Snapshot;
        }
        ThreadResumePlan::Replay {
            after_sequence: self.after_sequence,
            through_sequence: self.high_water,
        }
    }
}

/// The wire counts each JSON item in UTF-8, not array brackets or separators.
/// Stream serialization into a bounded counter rather than collecting strings.
fn wire_fits(items: &[Value]) -> bool {
    struct Budget(usize);

    impl Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or_else(|| io::Error::other("thread replay exceeds encoded byte budget"))?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut budget = Budget(THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES);
    items
        .iter()
        .all(|item| serde_json::to_writer(&mut budget, item).is_ok())
}

/// No cursor means a fresh subscription needs a snapshot, not replay from zero.
pub fn replay_window(after_sequence: Option<u64>, high_water: u64) -> Option<ReplayWindow> {
    after_sequence.map(|after_sequence| ReplayWindow {
        after_sequence,
        high_water,
    })
}

/// Append this only *after* a successfully emitted snapshot or replay and
/// before live events; never include it in the replay count or byte budget.
pub fn completion_marker(requested: bool) -> Option<Value> {
    requested.then(|| json!({"kind": "synchronized"}))
}

/// Planning alone does not claim the RPC.
pub const OWNED_TAGS: &[&str] = &[];

pub async fn handle(_ctx: &ServiceContext, _tag: &str, _payload: &Value) -> Option<Dispatch> {
    None
}
