//! `orchestration.subscribePromptSuggestion`.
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
/// When ready: `&["orchestration.subscribePromptSuggestion"]`.
pub const OWNED_TAGS: &[&str] = &[];

pub async fn handle(_ctx: &ServiceContext, _tag: &str, _payload: &Value) -> Option<Dispatch> {
    None
}

/// Provider-free model of the pinned ProviderSessionManager's two distinct
/// stages, and the client runtime's zero-idle-TTL composer subscription.
/// No runtime route, provider ingest, or project-store read is connected.
#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    const MAX_SUGGESTIONS: usize = 256;
    // Local proof bounds. The pinned string schema itself is not byte-limited.
    const MAX_ID_BYTES: usize = 128;
    const MAX_TEXT_BYTES: usize = 4096;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Suggestion {
        run_id: String,
        text: String,
    }

    #[derive(Default)]
    struct Cache(VecDeque<(String, Suggestion)>);

    impl Cache {
        fn update(&mut self, thread_id: &str, run_id: &str, text: &str) -> bool {
            if thread_id.is_empty()
                || thread_id.len() > MAX_ID_BYTES
                || run_id.is_empty()
                || run_id.len() > MAX_ID_BYTES
                || text.len() > MAX_TEXT_BYTES
            {
                return false;
            }
            if let Some(index) = self.0.iter().position(|(thread, _)| thread == thread_id) {
                self.0.remove(index);
            }
            if self.0.len() == MAX_SUGGESTIONS {
                self.0.pop_front();
            }
            self.0.push_back((
                thread_id.to_owned(),
                Suggestion {
                    run_id: run_id.to_owned(),
                    text: text.to_owned(),
                },
            ));
            true
        }

        fn latest(&self, thread_id: &str) -> Option<&Suggestion> {
            self.0
                .iter()
                .find_map(|(thread, suggestion)| (thread == thread_id).then_some(suggestion))
        }
    }

    enum ThreadState {
        Present,
        Deleted,
        Missing,
        Unavailable,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Step {
        Emit(Option<Suggestion>),
        Unchanged,
        Closed,
    }

    struct Fold<'a> {
        thread_id: &'a str,
        closed: bool,
        initialized: bool,
        raw: Option<Suggestion>,
        visible: Option<Suggestion>,
    }

    impl<'a> Fold<'a> {
        fn mount(thread_id: &'a str) -> Self {
            Self {
                thread_id,
                closed: false,
                initialized: false,
                raw: None,
                visible: None,
            }
        }

        fn close(&mut self) {
            // An unmounted composer does not keep the subscription's state.
            *self = Self {
                closed: true,
                ..Self::mount(self.thread_id)
            };
        }

        fn observe(&mut self, cache: &Cache, projection: impl FnOnce() -> ThreadState) -> Step {
            if self.closed {
                return Step::Closed;
            }
            let next = cache.latest(self.thread_id);
            if self.initialized && self.raw.as_ref() == next {
                return Step::Unchanged;
            }
            self.raw = next.cloned();
            let visible = next.filter(|_| matches!(projection(), ThreadState::Present));
            if self.initialized && self.visible.as_ref() == visible {
                return Step::Unchanged;
            }
            self.initialized = true;
            self.visible = visible.cloned();
            Step::Emit(self.visible.clone())
        }
    }

    fn suggestion(run_id: &str, text: &str) -> Step {
        Step::Emit(Some(Suggestion {
            run_id: run_id.into(),
            text: text.into(),
        }))
    }

    #[test]
    fn initial_null_same_thread_latest_run_and_distinct_before_projection() {
        let mut cache = Cache::default();
        let mut fold = Fold::mount("a");
        assert_eq!(
            fold.observe(&cache, || panic!("null requires no read")),
            Step::Emit(None)
        );
        cache.update("b", "b-run", "foreign text");
        assert_eq!(
            fold.observe(&cache, || panic!("foreign text requires no read")),
            Step::Unchanged
        );
        cache.update("a", "a-run1", "next prompt café");
        assert_eq!(
            fold.observe(&cache, || ThreadState::Present),
            suggestion("a-run1", "next prompt café")
        );
        cache.update("a", "a-run1", "next prompt café");
        assert_eq!(
            fold.observe(&cache, || panic!("same suggestion requires no read")),
            Step::Unchanged
        );
        cache.update("a", "a-run2", "next prompt café");
        assert_eq!(
            fold.observe(&cache, || ThreadState::Present),
            suggestion("a-run2", "next prompt café")
        );
    }

    #[test]
    fn deleted_missing_and_projection_failure_collapse_to_distinct_null() {
        let mut cache = Cache::default();
        let mut fold = Fold::mount("a");
        cache.update("a", "run1", "first");
        assert_eq!(
            fold.observe(&cache, || ThreadState::Present),
            suggestion("run1", "first")
        );
        for (id, state, expected) in [
            ("run2", ThreadState::Deleted, Step::Emit(None)),
            ("run3", ThreadState::Missing, Step::Unchanged),
            ("run4", ThreadState::Unavailable, Step::Unchanged),
        ] {
            cache.update("a", id, "never publish this");
            assert_eq!(fold.observe(&cache, || state), expected);
        }
        assert_eq!(
            fold.observe(&cache, || panic!("unchanged raw value requires no read")),
            Step::Unchanged
        );
    }

    #[test]
    fn update_recency_controls_eviction_and_oversize_inputs_are_non_mutating() {
        let mut cache = Cache::default();
        for thread in 0..MAX_SUGGESTIONS {
            assert!(cache.update(&thread.to_string(), "id", "hint"));
        }
        let mut fold = Fold::mount("1");
        assert_eq!(
            fold.observe(&cache, || ThreadState::Present),
            suggestion("id", "hint")
        );
        assert!(cache.update("0", "id", "hint")); // Refresh the oldest without changing its value.
        assert!(!cache.update("1", "bad", &"☃".repeat(MAX_TEXT_BYTES)));
        assert!(!cache.update(&"x".repeat(MAX_ID_BYTES + 1), "id", "hint"));
        assert_eq!(cache.0.len(), MAX_SUGGESTIONS);
        assert!(cache.update("new", "id", "hint"));
        assert!(cache.latest("0").is_some());
        assert!(cache.latest("1").is_none());
        assert_eq!(cache.0.len(), MAX_SUGGESTIONS);
        assert_eq!(
            fold.observe(&cache, || panic!("eviction requires no read")),
            Step::Emit(None)
        );
    }

    #[test]
    fn closing_drops_the_fold_and_remount_gets_latest_with_fresh_thread_check() {
        let mut cache = Cache::default();
        let mut fold = Fold::mount("a");
        cache.update("a", "run1", "before close");
        assert_eq!(
            fold.observe(&cache, || ThreadState::Present),
            suggestion("run1", "before close")
        );
        fold.close();
        fold.close();
        assert_eq!(fold.raw, None);
        assert_eq!(fold.visible, None);
        cache.update("a", "run2", "after close");
        assert_eq!(
            fold.observe(&cache, || panic!("closed must not read")),
            Step::Closed
        );
        assert_eq!(
            Fold::mount("a").observe(&cache, || ThreadState::Present),
            suggestion("run2", "after close")
        );
        assert_eq!(
            Fold::mount("a").observe(&cache, || ThreadState::Deleted),
            Step::Emit(None)
        );
    }
}
