//! Explicit client-side draft controls for one selected synthetic thread.

use crate::thread::ComposerDraft;

pub(super) enum Action {
    Read,
    Save(Option<String>),
    Remove(String),
}

impl Action {
    pub(super) fn writing(&self) -> bool {
        !matches!(self, Self::Read)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Request {
    generation: u64,
    writing: bool,
}

/// Capability for the one verified snapshot and confirmation phase that
/// rendered a Load/Confirm control. A reread invalidates it even when the
/// server still returns the same revision.
#[derive(Clone)]
pub(super) struct LoadGate {
    generation: u64,
    revision: String,
    confirming: bool,
}

impl LoadGate {
    pub(super) fn confirming(&self) -> bool {
        self.confirming
    }
}

#[derive(Default)]
pub(super) struct State {
    pub(super) open: bool,
    generation: u64,
    active: Option<Request>,
    /// None is unverified, Some(None) is a verified absent draft.
    pub(super) saved: Option<Option<ComposerDraft>>,
    pub(super) error: Option<&'static str>,
    pub(super) notice: Option<&'static str>,
    pub(super) confirm: Option<Replace>,
}

pub(super) struct Replace {
    revision: String,
    local: String,
}

impl Replace {
    pub(super) fn new(saved: &ComposerDraft, local: &str) -> Self {
        Self {
            revision: saved.revision.clone(),
            local: local.to_owned(),
        }
    }

    pub(super) fn matches(&self, saved: &ComposerDraft, local: &str) -> bool {
        self.revision == saved.revision && self.local == local
    }
}

impl State {
    pub(super) fn busy(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn writing(&self) -> bool {
        self.active.is_some_and(|request| request.writing)
    }

    pub(super) fn load_gate(&self) -> Option<LoadGate> {
        if !self.open || self.busy() {
            return None;
        }
        let saved = self.saved.as_ref()?.as_ref()?;
        Some(LoadGate {
            generation: self.generation,
            revision: saved.revision.clone(),
            confirming: self.confirm.is_some(),
        })
    }

    pub(super) fn matches_load_gate(&self, gate: &LoadGate) -> bool {
        self.open
            && !self.busy()
            && self.generation == gate.generation
            && self.confirm.is_some() == gate.confirming
            && self
                .saved
                .as_ref()
                .and_then(Option::as_ref)
                .is_some_and(|saved| saved.revision == gate.revision)
    }

    pub(super) fn begin(&mut self, writing: bool) -> Option<Request> {
        if !self.open || self.active.is_some() || (writing && self.saved.is_none()) {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let request = Request {
            generation: self.generation,
            writing,
        };
        self.active = Some(request);
        self.confirm = None;
        self.error = None;
        self.notice = None;
        self.saved = None;
        Some(request)
    }

    pub(super) fn finish(
        &mut self,
        request: Request,
        read: Result<Option<ComposerDraft>, &'static str>,
        change: Result<Option<&'static str>, &'static str>,
    ) -> bool {
        if !self.open || self.active != Some(request) {
            return false;
        }
        self.active = None;
        match change {
            Ok(notice) => self.notice = notice,
            Err(error) => self.error = Some(error),
        }
        match read {
            Ok(saved) => self.saved = Some(saved),
            Err(error) if self.error.is_none() => self.error = Some(error),
            Err(_) => {
                self.notice =
                    Some("The saved draft could not be reloaded. Select Reload saved draft.")
            }
        }
        true
    }

    pub(super) fn close(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.open = false;
        self.active = None;
        self.saved = None;
        self.confirm = None;
        self.error = None;
        self.notice = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_cannot_write_without_explicit_open_and_authoritative_revision() {
        let mut view = State::default();
        assert!(view.begin(false).is_none());
        assert!(view.begin(true).is_none());
        view.open = true;
        assert!(view.begin(true).is_none());
        let read = view.begin(false).unwrap();
        assert!(view.begin(true).is_none());
        assert!(view.finish(read, Ok(None), Ok(None)));
        assert_eq!(view.saved, Some(None));
        let write = view.begin(true).unwrap();
        assert!(view.writing());
        assert!(view.finish(write, Err("reload failed"), Err("conflict")));
        assert_eq!(view.error, Some("conflict"));
        assert!(view.begin(true).is_none());
    }

    #[test]
    fn draft_reload_invalidates_confirmation_even_if_same_revision_is_returned() {
        let mut view = State {
            open: true,
            ..State::default()
        };
        let saved = ComposerDraft {
            text: "saved".into(),
            revision: "first".into(),
        };
        let first = view.begin(false).unwrap();
        assert!(view.finish(first, Ok(Some(saved.clone())), Ok(None)));
        let load = view.load_gate().unwrap();
        assert!(!load.confirming());
        assert!(view.matches_load_gate(&load));

        view.confirm = Some(Replace::new(&saved, "preserve my local draft"));
        let confirm = view.load_gate().unwrap();
        assert!(confirm.confirming());
        assert!(view.matches_load_gate(&confirm));
        assert!(!view.matches_load_gate(&load));

        let reread = view.begin(false).unwrap();
        assert!(view.load_gate().is_none());
        assert!(!view.matches_load_gate(&confirm));
        assert!(!view.finish(first, Ok(None), Ok(None)));
        assert!(view.finish(reread, Ok(Some(saved.clone())), Ok(None)));
        assert!(view.confirm.is_none());
        assert!(!view.matches_load_gate(&load));

        view.confirm = Some(Replace::new(&saved, "preserve my local draft"));
        assert!(!view.matches_load_gate(&confirm));
        assert!(view.matches_load_gate(&view.load_gate().unwrap()));

        let revised = ComposerDraft {
            text: "new saved draft".into(),
            revision: "second".into(),
        };
        let next = view.begin(false).unwrap();
        assert!(view.finish(next, Ok(Some(revised)), Ok(None)));
        assert!(!view.matches_load_gate(&confirm));
        assert!(view.matches_load_gate(&view.load_gate().unwrap()));
    }

    #[test]
    fn draft_close_rejects_late_results_and_replacement_covers_exact_current_text() {
        let mut view = State {
            open: true,
            ..State::default()
        };
        let old = view.begin(false).unwrap();
        view.close();
        view.open = true;
        let new = view.begin(false).unwrap();
        assert!(!view.finish(old, Ok(None), Ok(None)));
        assert!(view.finish(new, Ok(None), Ok(None)));
        let saved = ComposerDraft {
            text: "saved".into(),
            revision: "one".into(),
        };
        let confirm = Replace::new(&saved, "current text");
        assert!(confirm.matches(&saved, "current text"));
        assert!(!confirm.matches(&saved, "different text"));
        assert!(!confirm.matches(
            &ComposerDraft {
                revision: "two".into(),
                ..saved
            },
            "current text"
        ));
    }
}
