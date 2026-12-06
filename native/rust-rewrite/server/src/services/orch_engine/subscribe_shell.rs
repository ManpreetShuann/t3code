//! Pure source-window planning for `orchestration.subscribeShell`.
//! No projections, storage reads, or RPC routing are performed here.

use serde_json::{Value, json};

use super::super::{Dispatch, ServiceContext};

pub const SHELL_RESUME_MAX_GAP: u64 = 1_000;
pub const SHELL_REPLAY_PAYLOAD_BUDGET_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellResumePlan {
    /// Load a socket snapshot and continue live from its actual sequence.
    Snapshot,
    /// Emit only the resync marker and end the stream; the client fetches HTTP.
    SnapshotRequired,
    /// Replay the validated source range, then continue live from its upper bound.
    Replay {
        after_sequence: u64,
        through_sequence: u64,
    },
}

impl ShellResumePlan {
    pub fn resync_item(self) -> Option<Value> {
        (self == Self::SnapshotRequired).then(|| json!({"kind": "snapshot-required"}))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellResumeStart {
    Ready(ShellResumePlan),
    /// Read stats for this range before loading any replay events.
    CheckReplay(ShellReplayWindow),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellReplayWindow {
    after_sequence: u64,
    through_sequence: u64,
    fallback: ShellResumePlan,
}

impl ShellReplayWindow {
    /// Source range is (after_sequence, through_sequence].
    pub fn bounds(self) -> (u64, u64) {
        (self.after_sequence, self.through_sequence)
    }

    /// Use the total raw stored JSON bytes, not the projected/filtered items.
    pub fn admit_stored(
        self,
        raw_payload_bytes: u64,
    ) -> Result<AdmittedShellReplay, ShellResumePlan> {
        if raw_payload_bytes > SHELL_REPLAY_PAYLOAD_BUDGET_BYTES {
            return Err(self.fallback);
        }
        Ok(AdmittedShellReplay(self))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdmittedShellReplay(ShellReplayWindow);

impl AdmittedShellReplay {
    pub fn bounds(self) -> (u64, u64) {
        self.0.bounds()
    }

    /// Recheck the pruning watermark after reading; a prune racing the fetch
    /// must not allow a partial replay. The caller must discard replay on fallback.
    pub fn finish(self, pruned_through: u64) -> ShellResumePlan {
        let (after_sequence, through_sequence) = self.bounds();
        if after_sequence < pruned_through {
            return self.0.fallback;
        }
        ShellResumePlan::Replay {
            after_sequence,
            through_sequence,
        }
    }
}

/// Pin the source high-water for stats, replay, and live continuation. Match
/// the original ShellStream.ts gap and pruning checks, including at-head resume.
pub fn start_resume(
    after_sequence: Option<u64>,
    high_water: u64,
    pruned_through: u64,
    http_snapshot_fallback: bool,
) -> ShellResumeStart {
    let Some(after_sequence) = after_sequence else {
        return ShellResumeStart::Ready(ShellResumePlan::Snapshot);
    };
    if after_sequence == high_water {
        return ShellResumeStart::Ready(ShellResumePlan::Replay {
            after_sequence,
            through_sequence: high_water,
        });
    }

    let fallback = if http_snapshot_fallback {
        ShellResumePlan::SnapshotRequired
    } else {
        ShellResumePlan::Snapshot
    };
    if !matches!(high_water.checked_sub(after_sequence), Some(gap) if gap <= SHELL_RESUME_MAX_GAP)
        || after_sequence < pruned_through
    {
        return ShellResumeStart::Ready(fallback);
    }

    ShellResumeStart::CheckReplay(ShellReplayWindow {
        after_sequence,
        through_sequence: high_water,
        fallback,
    })
}

/// Planning alone does not claim the RPC.
pub const OWNED_TAGS: &[&str] = &[];

pub async fn handle(_ctx: &ServiceContext, _tag: &str, _payload: &Value) -> Option<Dispatch> {
    None
}
