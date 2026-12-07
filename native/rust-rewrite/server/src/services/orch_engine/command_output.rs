//! `orchestration.subscribeCommandOutput`: a command's output frames.
//!
//! Stage-B stub, owned by ORCH-SUBS. ORCH-CORE wrote this file so that the
//! slice's worker edits nothing shared: the module is declared, the routing
//! already points here, and every signature compiles. Until the worker fills
//! it in, it answers nothing and the existing lane keeps the behaviour it has.

use serde_json::Value;

use super::super::{Dispatch, ServiceContext};

/// The RPC tags this slice answers. Empty while it is a stub, so
/// `orch_engine::owns` claims none of them and the existing lane keeps
/// answering. The slice's worker fills this in and implements [`handle`].
///
/// When ready: `&["orchestration.subscribeCommandOutput"]`.
pub const OWNED_TAGS: &[&str] = &[];

pub async fn handle(_ctx: &ServiceContext, _tag: &str, _payload: &Value) -> Option<Dispatch> {
    None
}

/// A provider-free framing proof for CommandOutputHub.ts at the pinned
/// original. The publisher supplies already-normalized text; this does not
/// implement its terminal parser, timers, buffers shared by multiple
/// subscribers, or projection reads. No runtime dispatch uses this model.
#[cfg(test)]
mod tests {
    const MAX_APPEND_UNITS: usize = 16 * 1024;
    const MAX_TAIL_UNITS: usize = 64 * 1024;

    #[derive(Debug, PartialEq, Eq)]
    enum Kind {
        Replace,
        Append,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Frame<'a> {
        kind: Kind,
        text: std::borrow::Cow<'a, str>,
        truncated: bool,
        running: bool,
    }

    struct Tail<'a> {
        /// Live replacement includes terminal resume state; settled fallback
        /// uses only the printable tail. Both are supplied by the publisher.
        resume: &'a str,
        text: &'a str,
        truncated: bool,
    }

    impl<'a> Tail<'a> {
        fn normalized(resume: &'a str, text: &'a str, truncated: bool) -> Option<Self> {
            (text.encode_utf16().take(MAX_TAIL_UNITS + 1).count() <= MAX_TAIL_UNITS).then_some(
                Self {
                    resume,
                    text,
                    truncated,
                },
            )
        }
    }

    struct Subscriber {
        replace: bool,
        pending: String,
        pending_units: usize,
        closed: bool,
    }

    impl Subscriber {
        fn new() -> Self {
            Self {
                replace: true,
                pending: String::new(),
                pending_units: 0,
                closed: false,
            }
        }

        fn clear_pending(&mut self) {
            self.pending.clear();
            self.pending_units = 0;
        }

        fn invalidate(&mut self) {
            self.replace = true;
            self.clear_pending();
        }

        fn append(&mut self, text: &str) {
            if self.closed || self.replace || text.is_empty() {
                return;
            }
            let units = text.encode_utf16().take(MAX_APPEND_UNITS + 1).count();
            if self.pending_units + units > MAX_APPEND_UNITS {
                self.invalidate();
            } else {
                self.pending_units += units;
                self.pending.push_str(text);
            }
        }

        fn next<'a>(
            &mut self,
            tail: Option<&Tail<'a>>,
            snapshot: &Tail<'a>,
            settled: Option<Option<&Tail<'a>>>,
        ) -> Option<Frame<'a>> {
            if self.closed {
                return None;
            }
            if let Some(persisted) = settled {
                self.closed = true;
                self.clear_pending();
                let output = persisted.or(tail);
                return Some(Frame {
                    kind: Kind::Replace,
                    text: output.map_or("", |output| output.text).into(),
                    truncated: output.is_some_and(|output| output.truncated),
                    running: false,
                });
            }

            if self.replace || tail.is_none() {
                self.replace = false;
                self.clear_pending();
                return Some(Frame {
                    kind: Kind::Replace,
                    text: tail.map_or(snapshot.text, |tail| tail.resume).into(),
                    truncated: tail.unwrap_or(snapshot).truncated,
                    running: true,
                });
            }
            if self.pending.is_empty() {
                return None;
            }
            self.pending_units = 0;
            Some(Frame {
                kind: Kind::Append,
                text: std::mem::take(&mut self.pending).into(),
                truncated: tail.unwrap().truncated,
                running: true,
            })
        }
    }

    #[test]
    fn initial_replace_exact_append_budget_and_overflow_resync_use_utf16_units() {
        let mut subscriber = Subscriber::new();
        let snapshot = Tail::normalized("snapshot", "snapshot", false).unwrap();
        let live = Tail::normalized("resume", "tail", true).unwrap();
        subscriber.append("already included in replacement");
        let first = subscriber.next(Some(&live), &snapshot, None).unwrap();
        assert_eq!(
            (first.kind, first.text.as_ref(), first.running),
            (Kind::Replace, "resume", true)
        );
        assert!(first.truncated);
        assert!(subscriber.next(Some(&live), &snapshot, None).is_none());

        let full = "🧪".repeat(MAX_APPEND_UNITS / 2);
        subscriber.append(&full);
        let append = subscriber.next(Some(&live), &snapshot, None).unwrap();
        assert_eq!(append.kind, Kind::Append);
        assert_eq!(append.text, full);
        assert!(append.truncated && append.running);

        subscriber.append(&full);
        subscriber.append("x");
        subscriber.append("covered by current live tail");
        assert!(subscriber.pending.is_empty());
        let replacement = subscriber.next(Some(&live), &snapshot, None).unwrap();
        assert_eq!(replacement.kind, Kind::Replace);
        assert_eq!(replacement.text, "resume");
        assert!(replacement.running);
    }

    #[test]
    fn a_terminal_replacement_supersedes_buffered_appends_and_closes_once() {
        let live = Tail::normalized("not final resume", "live fallback", true).unwrap();
        let snapshot = Tail::normalized("snapshot", "snapshot", false).unwrap();
        let persisted_empty = Tail::normalized("", "", false).unwrap();
        for (persisted, expected, truncated) in [
            (None, "live fallback", true),
            (Some(&persisted_empty), "", false),
        ] {
            let mut subscriber = Subscriber::new();
            assert!(
                subscriber
                    .next(Some(&live), &snapshot, None)
                    .unwrap()
                    .running
            );
            subscriber.append("must never be delivered");
            let final_frame = subscriber
                .next(Some(&live), &snapshot, Some(persisted))
                .unwrap();
            assert_eq!(final_frame.kind, Kind::Replace);
            assert_eq!(final_frame.text, expected);
            assert_eq!(final_frame.truncated, truncated);
            assert!(!final_frame.running);
            subscriber.append("late");
            assert!(subscriber.pending.is_empty());
            assert!(
                subscriber
                    .next(Some(&live), &snapshot, Some(persisted))
                    .is_none()
            );
        }
    }

    #[test]
    fn absent_live_tail_replaces_from_snapshot_and_final_without_output_is_empty() {
        let mut subscriber = Subscriber::new();
        let snapshot = Tail::normalized("unused state", "snapshot output", true).unwrap();
        assert!(Tail::normalized("", &"x".repeat(MAX_TAIL_UNITS + 1), false).is_none());
        subscriber.invalidate();
        let frame = subscriber.next(None, &snapshot, None).unwrap();
        assert_eq!(frame.kind, Kind::Replace);
        assert_eq!(frame.text, "snapshot output");
        assert!(frame.running && frame.truncated);
        let final_frame = subscriber.next(None, &snapshot, Some(None)).unwrap();
        assert_eq!(final_frame.kind, Kind::Replace);
        assert!(final_frame.text.is_empty());
        assert!(!final_frame.running && !final_frame.truncated);
    }
}
