//! Presentation and request fencing for one selected project's read-only index.
use crate::{
    appearance::Palette,
    thread::{ProjectGitEntry, ProjectGitInventory},
};
use gpui::{Div, div, prelude::*, rgb};

#[derive(Default)]
pub(super) struct View {
    generation: u64,
    target: Option<String>,
    pub(super) state: State,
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

pub(super) fn results(state: &State, palette: Palette) -> Div {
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
        State::Loaded(data) if data.entries.is_empty() => surface.child("No indexed paths."),
        State::Loaded(data) => surface
            .child(div().text_sm().child(format!(
                "{} indexed {}{}",
                data.entries.len(),
                if data.entries.len() == 1 {
                    "entry"
                } else {
                    "entries"
                },
                if data.truncated {
                    " shown · listing is truncated"
                } else {
                    ""
                },
            )))
            .children(data.entries.iter().map(|row: &ProjectGitEntry| {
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
            })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
