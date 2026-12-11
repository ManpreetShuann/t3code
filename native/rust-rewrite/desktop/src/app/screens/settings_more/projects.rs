//! The Projects page: pin, archive and remove, over `projects.mutate`.
//!
//! Gaps: no rename field, icon picker, checkout list or project actions;
//! they need text inputs and the per-project settings panel.

use gpui::{AnyElement, Context, IntoElement, SharedString, div, prelude::*, px, rgba};

use super::{View, note};
use crate::{
    app::{theme::Theme, widgets},
    live::commands::{self, new_id},
};

impl View {
    fn mutate_project(&mut self, mutation: serde_json::Value, cx: &mut Context<Self>) {
        let Some(actions) = self.live.as_ref().and_then(|live| live.read(cx).actions()) else { return };
        self.work.push(cx.spawn(async move |view, cx| {
            let result = actions.mutate_project(mutation).await;
            let _ = view.update(cx, |view, cx| {
                view.problem = result.err();
                view.confirm = None;
                cx.notify();
            });
        }));
    }

    pub(super) fn projects_page(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(live) = self.live.clone() else {
            return vec![note(theme, "Projects are available when connected to a server.")];
        };
        let projects: Vec<_> = live.read(cx).shell.projects().to_vec();
        if projects.is_empty() {
            return vec![widgets::empty_hero(theme, "No projects", "Add a project from the sidebar to configure it here.", Vec::new()).into_any_element()];
        }
        projects
            .into_iter()
            .map(|project| {
                let id = project.id.clone();
                let pinned = project.pinned_at.is_some();
                let archived = project.archived_at.is_some();
                let confirming = self.confirm.as_deref() == Some(id.as_str());
                let flag = |name: &'static str, on: bool, cx: &mut Context<Self>| {
                    let id = id.clone();
                    div()
                        .id(SharedString::from(format!("{name}-{id}")))
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, _, cx| view.mutate_project(commands::project_flag(&new_id(), &id, name, !on), cx)))
                        .child(widgets::switch(theme, on))
                };
                let remove_id = id.clone();
                let remove = div()
                    .id(SharedString::from(format!("remove-project-{id}")))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.confirm.as_deref() == Some(remove_id.as_str()) {
                            view.mutate_project(commands::project_delete(&new_id(), &remove_id), cx);
                        } else {
                            view.confirm = Some(remove_id.clone());
                            cx.notify();
                        }
                    }))
                    .child(widgets::button(theme, if confirming { "Confirm remove" } else { "Remove project" }, false));
                let rows = vec![
                    widgets::settings_row(theme, "Pin", "Pinned projects come first in project pickers.", flag("pinned", pinned, cx)),
                    widgets::settings_row(
                        theme,
                        "Archive",
                        if archived { "Hidden from project pickers. Threads and files are kept." } else { "Hides the project from project pickers. Threads and files are kept." },
                        flag("archived", archived, cx),
                    ),
                    widgets::settings_row(theme, "Remove project", "Deletes the project entry and its threads. Files on disk are not touched.", remove),
                ];
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(widgets::settings_section(theme, &project.title, rows))
                    .child(div().px_4().text_size(px(12.)).text_color(rgba(theme.muted_foreground)).child(project.workspace_root.clone()))
                    .into_any_element()
            })
            .collect()
    }
}
