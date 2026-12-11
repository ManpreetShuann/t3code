//! The side panel's Pull request and Linked items tabs: the thread's pull
//! requests and issues, each opening the shared item detail.
//!
//! The shell lists links in `pullRequests`, `linkedPullRequest`,
//! `branchPullRequest` and `issues`. Gaps: no link or unlink actions, no
//! watch state, and no stack view.

use gpui::{AnyElement, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div, prelude::*, px, rgba};

use crate::{
    app::{
        chat::item_detail::{BackRequested, ItemDetail},
        logic::{
            thread_links::{self, Link},
            work_detail::Target,
        },
        theme::{self, METRICS, Theme},
        widgets,
    },
    live::store::LiveStore,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    PullRequest,
    Linked,
}

pub(crate) struct LinkedPanel {
    store: Entity<LiveStore>,
    kind: Kind,
    open: Option<(Target, Entity<ItemDetail>, Subscription)>,
}

impl LinkedPanel {
    pub(crate) fn new(store: Entity<LiveStore>, kind: Kind, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Self { store, kind, open: None }
    }

    fn links(&self, cx: &Context<Self>) -> (Vec<Link>, Vec<Link>) {
        let state = self.store.read(cx);
        let Some(thread) = state.selected.as_deref().and_then(|id| state.shell.thread(id)) else { return (Vec::new(), Vec::new()) };
        (thread_links::pull_requests(&thread.raw), thread_links::issues(&thread.raw))
    }

    fn open_link(&mut self, link: Link, back: bool, cx: &mut Context<Self>) {
        if self.open.as_ref().is_some_and(|(target, ..)| *target == link.target) {
            return;
        }
        let client = self.store.read(cx).client();
        let target = link.target.clone();
        let detail = cx.new(|cx| ItemDetail::new(client, link.target, link.title, link.url, back, cx));
        let subscription = cx.subscribe(&detail, |panel, _, _: &BackRequested, cx| {
            panel.open = None;
            cx.notify();
        });
        self.open = Some((target, detail, subscription));
        cx.notify();
    }

    fn row(&self, id: String, link: Link, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let (title, subtitle) = (link.title.clone(), link.subtitle.clone());
        div()
            .id(SharedString::from(id))
            .cursor_pointer()
            .on_click(cx.listener(move |panel, _, _, cx| panel.open_link(link.clone(), true, cx)))
            .child(widgets::settings_row(theme, &title, &subtitle, div()))
            .into_any_element()
    }
}

fn empty(theme: Theme, title: &str, text: &str) -> AnyElement {
    widgets::empty_hero(theme, title, text, Vec::new()).into_any_element()
}

impl Render for LinkedPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let (pulls, issues) = self.links(cx);
        if self.kind == Kind::PullRequest && self.open.is_none() {
            if let Some(first) = pulls.first().cloned() {
                self.open_link(first, false, cx);
            }
        }
        let body: AnyElement = match (&self.open, self.kind) {
            (Some((_, detail, _)), _) => detail.clone().into_any_element(),
            (None, Kind::PullRequest) => empty(theme, "No pull request", "A pull request linked to this thread appears here."),
            (None, Kind::Linked) if pulls.is_empty() && issues.is_empty() => empty(theme, "No linked items", "Pull requests and issues linked to this thread appear here."),
            (None, Kind::Linked) => {
                let mut sections: Vec<AnyElement> = Vec::new();
                if !pulls.is_empty() {
                    let rows = pulls.into_iter().enumerate().map(|(index, link)| self.row(format!("linked-pull-{index}"), link, theme, cx)).collect();
                    sections.push(widgets::settings_section(theme, "Pull requests", rows).into_any_element());
                }
                if !issues.is_empty() {
                    let rows = issues.into_iter().enumerate().map(|(index, link)| self.row(format!("linked-issue-{index}"), link, theme, cx)).collect();
                    sections.push(widgets::settings_section(theme, "Issues", rows).into_any_element());
                }
                div().flex().flex_col().gap_4().children(sections).into_any_element()
            }
        };
        div()
            .id(SharedString::from(if self.kind == Kind::PullRequest { "pull-request-panel" } else { "linked-items-panel" }))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .p(px(12.))
            .overflow_y_scroll()
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(theme.foreground))
            .child(body)
    }
}
