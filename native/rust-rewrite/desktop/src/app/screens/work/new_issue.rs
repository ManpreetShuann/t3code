//! The New issue form on the Issues route: a scope, a title, a description,
//! labels and assignees, sent as `issues.create`.
//!
//! Gaps: labels and assignees are typed as comma separated names instead of
//! picked from the tracker's candidates, there are no issue templates or
//! issue types, and the description has no preview.

use gpui::{AnyElement, Context, Entity, IntoElement, SharedString, Subscription, div, prelude::*, px, rgba};

use super::View;
use crate::{
    app::{
        logic::issue_create::{self, Scope},
        theme::{METRICS, Theme},
        widgets,
    },
    composer::{Composer, SendRequested},
};

pub(super) struct Form {
    scopes: Vec<Scope>,
    picked: usize,
    title: Entity<Composer>,
    body: Entity<Composer>,
    labels: Entity<Composer>,
    assignees: Entity<Composer>,
    problem: Option<String>,
    busy: bool,
    _subscription: Subscription,
}

pub(super) const WRITE_SCOPE: &str = "source-control:write";

impl View {
    pub(super) fn open_issue_form(&mut self, cx: &mut Context<Self>) {
        let title = cx.new(|cx| Composer::with_placeholder("Issue title", false, cx));
        let body = cx.new(|cx| Composer::multiline("Describe the issue", cx));
        let labels = cx.new(|cx| Composer::with_placeholder("bug, ui", true, cx));
        let assignees = cx.new(|cx| Composer::with_placeholder("login", true, cx));
        let subscription = cx.subscribe(&title, |view, _, _: &SendRequested, cx| view.submit_issue(cx));
        self.new_issue = Some(Form { scopes: self.scopes.clone(), picked: 0, title, body, labels, assignees, problem: None, busy: false, _subscription: subscription });
        cx.notify();
    }

    pub(super) fn submit_issue(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let Some(form) = &mut self.new_issue else { return };
        if form.busy {
            return;
        }
        let Some(scope) = form.scopes.get(form.picked).cloned() else {
            form.problem = Some("No project with an issue tracker is available to file this in.".into());
            cx.notify();
            return;
        };
        let draft = |input: &Entity<Composer>| input.read(cx).draft().to_owned();
        let request = issue_create::create_request(&scope, &draft(&form.title), &draft(&form.body), &draft(&form.labels), &draft(&form.assignees));
        let (tag, payload) = match request {
            Ok(request) => request,
            Err(problem) => {
                form.problem = Some(problem);
                cx.notify();
                return;
            }
        };
        form.busy = true;
        form.problem = None;
        let call = client.request(tag, payload);
        self.fetch_create = Some(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                match answer {
                    Ok(reply) => {
                        view.new_issue = None;
                        view.created = issue_create::created(&reply);
                        view.refresh(cx);
                    }
                    Err(error) => {
                        if let Some(form) = &mut view.new_issue {
                            form.busy = false;
                            form.problem = Some(error.message());
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn issue_form(&self, theme: Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.new_issue.as_ref()?;
        let field = |label: &str, input: &Entity<Composer>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(label.to_owned()))
                .child(div().rounded(px(METRICS.radius_md)).border_1().border_color(rgba(theme.border)).px_2().py_1().child(input.clone()))
        };
        let scopes = form.scopes.iter().enumerate().map(|(index, scope)| {
            div()
                .id(SharedString::from(format!("new-issue-scope-{index}")))
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(form) = &mut view.new_issue {
                        form.picked = index;
                    }
                    cx.notify();
                }))
                .child(widgets::button(theme, &scope.label(), index == form.picked))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .rounded(px(METRICS.radius_xl))
                .border_1()
                .border_color(rgba(theme.border))
                .bg(rgba(theme.card))
                .child(div().text_size(px(METRICS.text_sm)).font_weight(gpui::FontWeight::SEMIBOLD).child("New issue"))
                .child(if form.scopes.is_empty() {
                    div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("No project with an issue tracker is available to file this in.").into_any_element()
                } else {
                    div().flex().flex_wrap().gap_2().children(scopes).into_any_element()
                })
                .child(field("Title", &form.title))
                .child(field("Description", &form.body))
                .child(field("Labels", &form.labels))
                .child(field("Assignees", &form.assignees))
                .children(form.problem.clone().map(|problem| div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(problem)))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            div()
                                .id("new-issue-submit")
                                .cursor_pointer()
                                .on_click(cx.listener(|view, _, _, cx| view.submit_issue(cx)))
                                .child(widgets::button(theme, if form.busy { "Creating\u{2026}" } else { "Create issue" }, true)),
                        )
                        .child(
                            div()
                                .id("new-issue-cancel")
                                .cursor_pointer()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.new_issue = None;
                                    cx.notify();
                                }))
                                .child(widgets::button(theme, "Cancel", false)),
                        ),
                )
                .into_any_element(),
        )
    }
}
