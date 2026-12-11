//! The Projects page: pin, archive and remove, over `projects.mutate`.
//!
//! Gaps: no icon picker, checkout list or project actions; they need the
//! per-project settings panel.

use gpui::{AnyElement, Context, IntoElement, SharedString, div, prelude::*, px, rgba};

use crate::composer::{Composer, SendRequested};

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

    fn rename_project(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(input) = self.rename_inputs.get(id).cloned() else { return };
        let title = input.read(cx).draft().trim().to_owned();
        if title.is_empty() {
            self.problem = Some("Project title cannot be empty".into());
            cx.notify();
            return;
        }
        self.mutate_project(commands::project_rename(&new_id(), id, &title), cx);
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
                if !self.rename_inputs.contains_key(&id) {
                    let input = cx.new(|cx| Composer::with_placeholder("Project name", false, cx));
                    let title = project.title.clone();
                    input.update(cx, |field, cx| field.set_draft(&title, cx));
                    let target = id.clone();
                    self.rename_subscriptions.push(cx.subscribe(&input, move |view, _, _: &SendRequested, cx| view.rename_project(&target, cx)));
                    self.rename_inputs.insert(id.clone(), input);
                }
                let name_input = self.rename_inputs[&id].clone();
                let rename_id = id.clone();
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
                let rename = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(220.)).child(name_input))
                    .child(self.button(SharedString::from(format!("rename-{id}")), "Rename", theme, move |view, _, cx| view.rename_project(&rename_id, cx), cx));
                let rows = vec![
                    widgets::settings_row(theme, "Name", "The shared name for this project group in the sidebar and thread lists.", rename),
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
