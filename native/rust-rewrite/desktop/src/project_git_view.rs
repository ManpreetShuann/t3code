//! Presentation and request fencing for one selected project's read-only index.
use crate::{
    appearance::Palette,
    thread::{ProjectGitEntry, ProjectGitInventory},
};
use gpui::{Div, div, prelude::*, rgb};

const MAX_FILTER_BYTES: usize = 256;

#[derive(Default, PartialEq, Eq, Debug)]
pub(super) enum Filter {
    #[default]
    All,
    Literal(String),
    Invalid,
}

impl Filter {
    pub(super) fn from_input(raw: &str) -> Self {
        if raw.is_empty() {
            Self::All
        } else if raw.len() > MAX_FILTER_BYTES
            || raw.chars().any(|ch| {
                ch.is_control()
                    || matches!(
                        ch,
                        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                            | '\u{2066}'..='\u{2069}'
                    )
            })
        {
            Self::Invalid
        } else {
            Self::Literal(raw.to_lowercase())
        }
    }

    fn matches(&self, path: &str) -> bool {
        match self {
            Self::All => true,
            Self::Literal(query) => path.to_lowercase().contains(query.as_str()),
            Self::Invalid => false,
        }
    }
}

#[derive(Default)]
pub(super) struct View {
    generation: u64,
    target: Option<String>,
    pub(super) state: State,
    pub(super) filter: Filter,
}

#[derive(Default)]
pub(super) enum State {
    #[default]
    Closed,
    Loading,
    Loaded(ProjectGitInventory),
    Error(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Request {
    pub(super) project_id: String,
    generation: u64,
}

impl View {
    pub(super) fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    pub(super) fn start(&mut self, project_id: String) -> Request {
        self.generation = self.generation.wrapping_add(1);
        if self.target() != Some(project_id.as_str()) {
            self.filter = Filter::default();
        }
        self.target = Some(project_id.clone());
        self.state = State::Loading;
        Request {
            project_id,
            generation: self.generation,
        }
    }

    pub(super) fn close(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.target = None;
        self.state = State::Closed;
        self.filter = Filter::default();
    }

    fn accepts(&self, request: &Request, selection: Option<&str>) -> bool {
        self.generation == request.generation
            && self.target() == Some(request.project_id.as_str())
            && self.target() == selection
            && matches!(self.state, State::Loading)
    }

    pub(super) fn applies(
        &mut self,
        request: &Request,
        selection: Option<&str>,
        result: Result<ProjectGitInventory, &'static str>,
    ) -> bool {
        if !self.accepts(request, selection) {
            return false;
        }
        self.state = match result {
            Ok(rows) => State::Loaded(rows),
            Err(reason) => State::Error(reason),
        };
        true
    }
}

/// HEAD is read independently of the index. Opening the pane never starts
/// this state machine; the owning view calls start only after activation.
#[derive(Default)]
pub(super) struct HeadView {
    generation: u64,
    target: Option<String>,
    state: HeadState,
}

#[derive(Default)]
enum HeadState {
    #[default]
    Idle,
    Loading,
    Branch(String),
    Detached,
    Unavailable(&'static str),
}

impl HeadState {
    fn label(&self) -> Option<String> {
        match self {
            Self::Idle => None,
            Self::Loading => Some("Reading Git HEAD…".into()),
            Self::Branch(name) => Some(format!("Branch: {name}")),
            Self::Detached => Some("Detached HEAD".into()),
            Self::Unavailable(_) => Some("HEAD unavailable".into()),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct HeadRequest {
    pub(super) project_id: String,
    generation: u64,
}

impl HeadView {
    pub(super) fn start(&mut self, project_id: String) -> Option<HeadRequest> {
        if self.target.as_deref() == Some(project_id.as_str()) && self.loading() {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.target = Some(project_id.clone());
        self.state = HeadState::Loading;
        Some(HeadRequest {
            project_id,
            generation: self.generation,
        })
    }

    pub(super) fn close(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.target = None;
        self.state = HeadState::Idle;
    }

    pub(super) fn applies(
        &mut self,
        request: &HeadRequest,
        selected_project: Option<&str>,
        result: Result<Option<String>, &'static str>,
    ) -> bool {
        if !self.loading()
            || self.generation != request.generation
            || self.target.as_deref() != Some(request.project_id.as_str())
            || self.target.as_deref() != selected_project
        {
            return false;
        }
        self.state = match result {
            Ok(Some(branch)) => HeadState::Branch(branch),
            Ok(None) => HeadState::Detached,
            Err(reason) => HeadState::Unavailable(reason),
        };
        true
    }

    pub(super) fn loading(&self) -> bool {
        matches!(self.state, HeadState::Loading)
    }

    pub(super) fn button_label(&self) -> &'static str {
        match self.state {
            HeadState::Unavailable(_) => "Retry HEAD",
            HeadState::Loading => "Reading HEAD…",
            _ => "Read HEAD",
        }
    }

    pub(super) fn render(&self, palette: Palette) -> Option<Div> {
        let label = self.state.label()?;
        let detail = match self.state {
            HeadState::Unavailable(reason) => Some(reason),
            _ => None,
        };
        let color = if detail.is_some() {
            palette.error
        } else {
            palette.foreground
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().text_color(rgb(color)).child(label))
                .children(
                    detail
                        .map(|reason| div().text_xs().text_color(rgb(palette.muted)).child(reason)),
                ),
        )
    }
}

pub(super) fn results(state: &State, filter: &Filter, palette: Palette) -> Div {
    let surface = div().flex().flex_col().gap_1();
    match state {
        State::Closed => surface,
        State::Loading => surface.child("Reading indexed paths…"),
        State::Error(message) => surface.child(
            div()
                .text_sm()
                .text_color(rgb(palette.error))
                .child(*message),
        ),
        State::Loaded(data) => {
            let shown = data
                .entries
                .iter()
                .filter(|entry| filter.matches(&entry.path))
                .collect::<Vec<_>>();
            let label = format!(
                "{} of {} loaded index {} shown",
                shown.len(),
                data.entries.len(),
                if data.entries.len() == 1 {
                    "entry"
                } else {
                    "entries"
                },
            );
            surface
                .child(div().text_sm().child(label))
                .children(data.truncated.then(|| {
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("The index listing was truncated. Unloaded paths are not searched.")
                }))
                .children((*filter == Filter::Invalid).then(|| {
                    div().text_sm().text_color(rgb(palette.error)).child(
                        "Use a single-line filter of at most 256 bytes without control characters.",
                    )
                }))
                .children((shown.is_empty() && *filter != Filter::Invalid).then(|| {
                    div().text_sm().child(if data.entries.is_empty() {
                        "No indexed paths were loaded."
                    } else {
                        "No loaded paths match this filter."
                    })
                }))
                .children(shown.into_iter().map(|row: &ProjectGitEntry| {
                    div()
                        .p_2()
                        .min_w_0()
                        .bg(rgb(palette.sidebar))
                        .rounded_md()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_sm().child(row.path.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(format!("Mode {} · Stage {}", row.mode, row.stage)),
                        )
                }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_head_is_explicit_separately_retryable_and_only_labels_known_facts() {
        let mut head = HeadView::default();
        assert!(head.state.label().is_none());
        assert_eq!(head.button_label(), "Read HEAD");
        let request = head.start("project".into()).unwrap();
        assert_eq!(head.button_label(), "Reading HEAD…");
        assert!(head.start("project".into()).is_none());
        assert!(head.applies(&request, Some("project"), Err("Not linked")));
        assert_eq!(head.state.label().as_deref(), Some("HEAD unavailable"));
        assert_eq!(head.button_label(), "Retry HEAD");
        let retry = head.start("project".into()).unwrap();
        assert!(!head.applies(&request, Some("project"), Ok(None)));
        assert!(head.applies(&retry, Some("project"), Ok(Some("work/preview".into()))));
        assert_eq!(head.state.label().as_deref(), Some("Branch: work/preview"));
        let next = head.start("project".into()).unwrap();
        assert!(head.applies(&next, Some("project"), Ok(None)));
        assert_eq!(head.state.label().as_deref(), Some("Detached HEAD"));
    }

    #[test]
    fn git_head_rejects_completion_after_selection_change_or_close() {
        let mut head = HeadView::default();
        let first = head.start("first".into()).unwrap();
        assert!(!head.applies(&first, None, Ok(None)));
        assert!(!head.applies(&first, Some("second"), Ok(None)));
        let second = head.start("second".into()).unwrap();
        assert!(!head.applies(&first, Some("second"), Ok(None)));
        head.close();
        assert!(!head.applies(&second, Some("second"), Ok(None)));
        assert!(head.state.label().is_none());
        let reopened = head.start("second".into()).unwrap();
        assert!(!head.applies(&second, Some("second"), Ok(None)));
        assert!(head.applies(&reopened, Some("second"), Ok(None)));
    }

    #[test]
    fn project_git_filter_matches_case_insensitively_and_keeps_literals() {
        let literal = Filter::from_input("SRC/[ext].RS");
        assert!(literal.matches("src/[ext].rs"));
        assert!(!literal.matches("src/e.rs"));
        assert!(Filter::from_input("📁/Öl").matches("src/📁/Öl/README"));
        assert!(!Filter::from_input(" src").matches("src/file.rs"));
        assert!(Filter::from_input(" ").matches("src/my file.rs"));
        assert!(!Filter::from_input(" ").matches("src/file.rs"));
        assert!(Filter::from_input("").matches("anything"));
    }

    #[test]
    fn project_git_filter_is_bounded_and_resets_for_a_new_project() {
        assert_ne!(Filter::from_input(&"é".repeat(128)), Filter::Invalid);
        assert_eq!(Filter::from_input(&"é".repeat(129)), Filter::Invalid);
        assert_eq!(Filter::from_input("a\nb"), Filter::Invalid);
        assert_eq!(Filter::from_input("a\u{202e}b"), Filter::Invalid);
        assert!(!Filter::Invalid.matches("any path"));

        let mut view = View::default();
        view.start("first".into());
        view.filter = Filter::from_input("literal");
        view.start("first".into());
        assert_eq!(view.filter, Filter::from_input("literal"));
        view.start("second".into());
        assert_eq!(view.filter, Filter::All);
        view.filter = Filter::from_input("another");
        view.close();
        assert_eq!(view.filter, Filter::All);
    }

    #[test]
    fn project_git_index_rejects_stale_reads_and_wrong_project() {
        let mut view = View::default();
        let first = view.start("first".into());
        assert!(view.accepts(&first, Some("first")));
        assert!(!view.accepts(&first, Some("second")));
        assert!(!view.accepts(&first, None));
        let next = view.start("first".into());
        assert!(!view.accepts(&first, Some("first")));
        assert!(view.accepts(&next, Some("first")));
        assert!(view.applies(&next, Some("first"), Err("Link required")));
        assert!(!view.accepts(&next, Some("first")));
        view.close();
        assert!(!view.accepts(&next, Some("first")));
        let second = view.start("second".into());
        assert!(view.accepts(&second, Some("second")));
        assert!(!view.accepts(&next, Some("second")));
    }
}
