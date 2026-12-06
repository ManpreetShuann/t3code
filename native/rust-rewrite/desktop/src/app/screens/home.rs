//! `home`, from apps/web/src/routes/_chat.index.tsx.
//!
//! The index route opens a draft thread in the most recent project and
//! navigates away. With no project it renders components/NoProjectsHero.tsx,
//! which is the state a `--workspace-services` server is in: its own project
//! and thread list has no port yet, so there is nothing to open.
//!
//! Gap: the original decides between the two from its project store. The Rust
//! server serves no project list, so this port asks the nearest ported read,
//! `orchestration.getThreadTitles`, and draws the hero when it answers.

use gpui::{Context, IntoElement, Render, Window, div, prelude::*, rgba};
use serde_json::json;

use crate::app::{AppState, Screen, theme, widgets};

enum Workspace {
    /// The original renders nothing until an environment has answered.
    Loading,
    Empty,
    Unavailable(String),
}

pub(crate) struct View {
    workspace: Workspace,
}

impl Screen for View {
    const ID: &'static str = "home";
    const TITLE: &'static str = "Home";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let Some(client) = app.client.clone() else {
            return Self {
                workspace: Workspace::Unavailable("The server is not connected.".into()),
            };
        };
        let call = client.request("orchestration.getThreadTitles", json!({"threadIds": []}));
        cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.workspace = match answer {
                    Ok(_) => Workspace::Empty,
                    Err(error) => Workspace::Unavailable(error.message()),
                };
                cx.notify();
            });
        })
        .detach();
        Self {
            workspace: Workspace::Loading,
        }
    }
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        match &self.workspace {
            Workspace::Loading => div().flex_1().bg(rgba(theme.background)).into_any_element(),
            Workspace::Unavailable(reason) => {
                widgets::empty_hero(theme, "Couldn’t reach this workspace", reason, Vec::new())
                    .into_any_element()
            }
            // NoProjectsHero.tsx. Its second action, "Start without a project",
            // appears only where a scratch project can be made, which no ported
            // method offers yet.
            Workspace::Empty => widgets::empty_hero(
                theme,
                "What should we work on?",
                "Add a project to start your first thread.",
                vec![widgets::button(theme, "Add project", true).into_any_element()],
            )
            .into_any_element(),
        }
    }
}
