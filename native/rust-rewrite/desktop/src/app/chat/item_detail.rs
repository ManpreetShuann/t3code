//! One issue or pull request: the facts and body, the conversation, and the
//! comment, state, merge and review calls. It is the Work routes' detail page
//! and the thread side panel's Pull request and Linked items views.
//!
//! Gaps: bodies show as plain text rather than markdown; no labels,
//! assignees, reactions, edit, reviewer or check views; reviews carry no line
//! comments; older comments (`commentsCursor`) are not paged in.

use gpui::{AnyElement, Context, Entity, EventEmitter, IntoElement, Render, SharedString, Subscription, Task, Window, div, prelude::*, px, rgba};
use serde_json::Value;

use crate::{
    app::{
        chat::time,
        logic::work_detail::{self, Comment, Detail, Target},
        theme::{self, METRICS, Theme},
        widgets,
    },
    composer::{Composer, SendRequested},
    rpc::Client,
};

enum Load {
    Loading,
    Failed(String),
    Ready(Detail),
}

/// The Back button was pressed.
pub(crate) struct BackRequested;

pub(crate) struct ItemDetail {
    client: Option<Client>,
    target: Target,
    title: String,
    url: Option<String>,
    detail: Load,
    activity: Vec<Comment>,
    input: Entity<Composer>,
    notice: Option<String>,
    busy: bool,
    back: bool,
    jobs: Vec<Task<()>>,
    _subscription: Subscription,
}

impl EventEmitter<BackRequested> for ItemDetail {}

fn text(theme: Theme, message: &str) -> AnyElement {
    div().text_size(px(METRICS.text_sm)).text_color(rgba(theme.muted_foreground)).child(message.to_owned()).into_any_element()
}

impl ItemDetail {
    /// `back` shows a Back button that emits `BackRequested`.
    pub(crate) fn new(client: Option<Client>, target: Target, title: String, url: Option<String>, back: bool, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Composer::multiline("Leave a comment", cx));
        let subscription = cx.subscribe(&input, |view, _, _: &SendRequested, cx| view.send_comment(cx));
        let mut view = Self {
            client,
            target,
            title,
            url,
            detail: Load::Loading,
            activity: Vec::new(),
            input,
            notice: None,
            busy: false,
            back,
            jobs: Vec::new(),
            _subscription: subscription,
        };
        view.read_detail(cx);
        view
    }

    pub(crate) fn target(&self) -> &Target {
        &self.target
    }

    fn read_detail(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.detail = Load::Failed("The server is not connected.".into());
            return;
        };
        let target = self.target.clone();
        let (tag, payload) = work_detail::detail_request(&target);
        let call = client.request(tag, payload);
        let activity = match &target {
            Target::PullRequest(reference) => {
                let (tag, payload) = work_detail::activity_request(reference);
                Some(client.request(tag, payload))
            }
            Target::Issue(_) => None,
        };
        self.jobs.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let conversation = match activity {
                Some(call) => call.recv().await.ok(),
                None => None,
            };
            let _ = view.update(cx, |view, cx| {
                let now = time::now_ms();
                view.detail = match answer {
                    Ok(reply) => Load::Ready(match &target {
                        Target::Issue(_) => work_detail::parse_issue(&reply, now),
                        Target::PullRequest(_) => work_detail::parse_pull_request(&reply),
                    }),
                    Err(error) => Load::Failed(error.message()),
                };
                if let Some(reply) = conversation {
                    view.activity = work_detail::parse_activity(&reply, now);
                }
                cx.notify();
            });
        }));
    }

    fn run_call(&mut self, request: Result<(&'static str, Value), &'static str>, clear_input: bool, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let (tag, payload) = match request {
            Ok(request) => request,
            Err(message) => {
                self.notice = Some(message.to_owned());
                cx.notify();
                return;
            }
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = None;
        let call = client.request(tag, payload);
        self.jobs.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                let succeeded = answer.is_ok();
                view.busy = false;
                view.notice = answer.err().map(|error| error.message());
                if succeeded && clear_input {
                    view.input.update(cx, |field, cx| field.set_draft("", cx));
                }
                if succeeded {
                    view.read_detail(cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn send_comment(&mut self, cx: &mut Context<Self>) {
        let body = self.input.read(cx).draft().to_owned();
        let request = work_detail::comment_request(&self.target, &body);
        self.run_call(request, true, cx);
    }

    fn send_review(&mut self, verdict: &'static str, cx: &mut Context<Self>) {
        let Target::PullRequest(reference) = &self.target else { return };
        let body = self.input.read(cx).draft().to_owned();
        let head = match &self.detail {
            Load::Ready(detail) => detail.head_sha.clone(),
            _ => None,
        };
        let request = work_detail::submit_review_request(reference, verdict, &body, head.as_deref());
        self.run_call(request, true, cx);
    }

    fn change_state(&mut self, state: String, cx: &mut Context<Self>) {
        let Target::Issue(reference) = self.target.clone() else { return };
        self.run_call(Ok(work_detail::set_state_request(&reference, &state)), false, cx);
    }

    fn run_action(&mut self, action: String, cx: &mut Context<Self>) {
        let Target::PullRequest(reference) = &self.target else { return };
        let (method, head) = match &self.detail {
            Load::Ready(detail) => (detail.merge_method.clone(), detail.head_sha.clone()),
            _ => (None, None),
        };
        let request = work_detail::pull_request_action_request(reference, &action, method.as_deref(), head.as_deref());
        self.run_call(Ok(request), false, cx);
    }

    fn action_button(&self, id: String, label: &str, theme: Theme, on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(SharedString::from(id))
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| on_click(view, cx)))
            .child(widgets::button(theme, label, false))
            .into_any_element()
    }

    fn back_row(&self, theme: Theme, title: &str, url: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let url = url.map(str::to_owned);
        div()
            .flex()
            .items_center()
            .gap_2()
            .children(self.back.then(|| self.action_button("detail-back".into(), "Back", theme, |_, cx| cx.emit(BackRequested), cx)))
            .child(div().flex_1().min_w_0().text_size(px(METRICS.text_base)).font_weight(gpui::FontWeight::SEMIBOLD).child(title.to_owned()))
            .children(url.map(|url| self.action_button("detail-open".into(), "Open in browser", theme, move |_, cx| cx.open_url(&url), cx)))
            .into_any_element()
    }
}

impl Render for ItemDetail {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let (title, url, input, notice, busy) = (self.title.clone(), self.url.clone(), self.input.clone(), self.notice.clone(), self.busy);
        let is_issue = matches!(self.target, Target::Issue(_));
        let conversation = self.activity.clone();
        let detail = match &self.detail {
            Load::Loading => return div().flex().flex_col().gap_4().child(self.back_row(theme, &title, None, cx)).child(text(theme, "Loading\u{2026}")).into_any_element(),
            Load::Failed(message) => {
                let failure = div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(message.clone());
                return div().flex().flex_col().gap_4().child(self.back_row(theme, &title, url.as_deref(), cx)).child(failure).into_any_element();
            }
            Load::Ready(detail) => detail.clone(),
        };
        let mut page = div().flex().flex_col().gap_4();
        page = page.child(self.back_row(theme, &detail.title, detail.url.as_deref().or(url.as_deref()), cx));
        if !detail.subtitle.is_empty() {
            page = page.child(text(theme, &detail.subtitle));
        }
        if let Some(notice) = notice {
            page = page.child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(notice));
        }
        let fact_rows = detail
            .facts
            .iter()
            .map(|(label, value)| widgets::settings_row(theme, label, "", div().text_size(px(METRICS.text_sm)).child(value.clone())).into_any_element())
            .collect();
        page = page.child(widgets::settings_section(theme, "Details", fact_rows));
        if !detail.body.trim().is_empty() {
            page = page.child(widgets::settings_section(
                theme,
                "Description",
                vec![div().px_4().py_3().text_size(px(METRICS.text_sm)).child(detail.body.clone()).into_any_element()],
            ));
        }
        let mut controls: Vec<AnyElement> = Vec::new();
        for state in detail.states.iter().cloned() {
            controls.push(self.action_button(format!("issue-state-{state}"), &format!("Move to {state}"), theme, {
                let state = state.clone();
                move |view, cx| view.change_state(state.clone(), cx)
            }, cx));
        }
        for (action, label) in detail.actions.iter().cloned() {
            controls.push(self.action_button(format!("pr-action-{action}"), label, theme, move |view, cx| view.run_action(action.clone(), cx), cx));
        }
        if !controls.is_empty() {
            page = page.child(widgets::settings_section(
                theme,
                if is_issue { "State" } else { "Actions" },
                vec![div().flex().flex_wrap().gap_2().px_4().py_3().children(controls).into_any_element()],
            ));
        }
        let comments: Vec<&Comment> = if is_issue { detail.comments.iter().collect() } else { conversation.iter().collect() };
        let mut rows: Vec<AnyElement> = comments
            .into_iter()
            .map(|comment| {
                let head = [Some(comment.author.clone()), (!comment.when.is_empty()).then(|| comment.when.clone()), comment.note.clone()].into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} ");
                widgets::settings_row(theme, &head, &comment.body, div()).into_any_element()
            })
            .collect();
        for event in &detail.events {
            rows.push(div().px_4().py_2().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(event.clone()).into_any_element());
        }
        if rows.is_empty() {
            rows.push(div().px_4().py_3().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("No comments yet.").into_any_element());
        }
        page = page.child(widgets::settings_section(theme, "Conversation", rows));
        if detail.can_comment {
            let mut buttons: Vec<AnyElement> = vec![self.action_button("detail-comment".into(), if busy { "Sending\u{2026}" } else { "Comment" }, theme, |view, cx| view.send_comment(cx), cx)];
            for verdict in detail.verdicts.iter().copied().filter(|verdict| *verdict != "comment") {
                buttons.push(self.action_button(format!("review-{verdict}"), work_detail::verdict_label(verdict), theme, move |view, cx| view.send_review(verdict, cx), cx));
            }
            page = page.child(widgets::settings_section(
                theme,
                "Reply",
                vec![div().flex().flex_col().gap_2().px_4().py_3().child(div().min_h(px(72.)).child(input)).child(div().flex().gap_2().children(buttons)).into_any_element()],
            ));
        }
        page.into_any_element()
    }
}
