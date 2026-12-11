//! The work routes of the original: Issues (`_chat.issues.tsx`), Pull requests
//! (`_chat.pull-requests.tsx`), Workflows (`_chat.workflows.tsx`) and Usage
//! (`_chat.usage.tsx`), one screen with its own list of routes.
//!
//! Each route reads through the server's real methods (`issues.list`,
//! `pullRequests.list`, `workflows.subscribe`, `server.getUsageSummary`) and
//! shows the rows the originals' lists lead with. Issues and pull requests
//! open a detail view (`work/detail.rs`) with comments, issue state changes,
//! pull request actions and reviews. Issues can be created from the New issue
//! form (`work/new_issue.rs`) and both lists page with Load more. Filters are
//! state and involvement. Gaps: no pull request creation form, no charts or
//! limits tab on Usage.

mod new_issue;

use serde_json::Value;
use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, SharedString, Subscription, Task, Window, div, prelude::*, px, rgba,
};
use crate::{
    app::{
        AppState, Screen,
        chat::{item_detail::{BackRequested, ItemDetail}, time},
        logic::{work_detail, work_lists::{self, Row, UsageTotals}},
        theme::{self, METRICS, Theme},
        widgets,
    },
    rpc::{Client, StreamEvent},
};

const NAV: [(&str, &str); 4] = [
    ("issues", "Issues"),
    ("pull-requests", "Pull requests"),
    ("workflows", "Workflows"),
    ("usage", "Usage"),
];

enum Load<T> {
    Idle,
    Loading,
    Ready(T),
    Failed(String),
}

pub(crate) struct View {
    client: Option<Client>,
    route: &'static str,
    state: &'static str,
    involvement: &'static str,
    days: u32,
    rows: Load<Vec<Row>>,
    cursors: Option<Value>,
    paging: bool,
    scopes: Vec<crate::app::logic::issue_create::Scope>,
    new_issue: Option<new_issue::Form>,
    created: Option<(String, String)>,
    fetch_create: Option<Task<()>>,
    usage: Load<UsageTotals>,
    fetch: Option<Task<()>>,
    open: Option<(Entity<ItemDetail>, Subscription)>,
}

impl Screen for View {
    const ID: &'static str = "work";
    const TITLE: &'static str = "Work";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            client: app.client.clone(),
            route: NAV[0].0,
            state: "open",
            involvement: "all",
            days: 30,
            rows: Load::Idle,
            cursors: None,
            paging: false,
            scopes: Vec::new(),
            new_issue: None,
            created: None,
            fetch_create: None,
            usage: Load::Idle,
            fetch: None,
            open: None,
        };
        view.refresh(cx);
        view
    }
}

impl View {
    fn open_detail(&mut self, route: &str, row: &Row, cx: &mut Context<Self>) -> bool {
        let Some(target) = work_detail::target_of(route, &row.raw) else { return false };
        let client = self.client.clone();
        let (title, url) = (row.title.clone(), row.url.clone());
        let detail = cx.new(|cx| ItemDetail::new(client, target, title, url, true, cx));
        let subscription = cx.subscribe(&detail, |view, _, _: &BackRequested, cx| {
            view.open = None;
            cx.notify();
        });
        self.open = Some((detail, subscription));
        cx.notify();
        true
    }

    fn go(&mut self, route: &'static str, cx: &mut Context<Self>) {
        self.route = route;
        self.state = "open";
        self.involvement = "all";
        self.open = None;
        self.new_issue = None;
        self.created = None;
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.rows = Load::Failed("The server is not connected.".into());
            self.usage = Load::Failed("The server is not connected.".into());
            return;
        };
        let route = self.route;
        let now = time::now_ms();
        match route {
            "usage" => {
                self.usage = Load::Loading;
                let (tag, payload) = work_lists::usage_request(self.days, now, &work_lists::local_time_zone());
                let call = client.request(tag, payload);
                self.fetch = Some(cx.spawn(async move |view, cx| {
                    let answer = call.recv().await;
                    let _ = view.update(cx, |view, cx| {
                        if view.route == "usage" {
                            view.usage = match answer {
                                Ok(summary) => Load::Ready(work_lists::summarize_usage(&summary)),
                                Err(error) => Load::Failed(error.message()),
                            };
                            cx.notify();
                        }
                    });
                }));
            }
            "workflows" => {
                self.rows = Load::Loading;
                let (tag, payload) = work_lists::workflows_request();
                let subscription = client.stream(tag, payload);
                self.fetch = Some(cx.spawn(async move |view, cx| {
                    loop {
                        match subscription.next().await {
                            StreamEvent::Chunk(update) => {
                                let alive = view.update(cx, |view, cx| {
                                    if view.route != "workflows" {
                                        return;
                                    }
                                    if let Some(rows) = work_lists::parse_workflow_runs(&update, time::now_ms()) {
                                        view.rows = Load::Ready(rows);
                                        cx.notify();
                                    }
                                });
                                if alive.is_err() {
                                    return;
                                }
                            }
                            StreamEvent::End(result) => {
                                let _ = view.update(cx, |view, cx| {
                                    if let (Err(error), "workflows") = (result, view.route) {
                                        view.rows = Load::Failed(error.message());
                                        cx.notify();
                                    }
                                });
                                return;
                            }
                        }
                    }
                }));
            }
            _ => {
                self.rows = Load::Loading;
                self.cursors = None;
                self.paging = false;
                let (tag, payload) = if route == "issues" {
                    work_lists::issues_request(self.state, self.involvement)
                } else {
                    work_lists::pull_requests_request(self.state, self.involvement)
                };
                let call = client.request(tag, payload);
                self.fetch = Some(cx.spawn(async move |view, cx| {
                    let answer = call.recv().await;
                    let _ = view.update(cx, |view, cx| {
                        if view.route != route {
                            return;
                        }
                        view.cursors = answer.as_ref().ok().and_then(work_lists::next_cursors);
                        if route == "issues" {
                            if let Ok(reply) = &answer {
                                view.scopes = crate::app::logic::issue_create::scopes(reply);
                            }
                        }
                        view.rows = match answer {
                            Ok(reply) => Load::Ready(if route == "issues" {
                                work_lists::parse_issues(&reply, time::now_ms())
                            } else {
                                work_lists::parse_pull_requests(&reply, time::now_ms())
                            }),
                            Err(error) => Load::Failed(error.message()),
                        };
                        cx.notify();
                    });
                }));
            }
        }
        cx.notify();
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(cursors)) = (self.client.clone(), self.cursors.clone()) else { return };
        if self.paging {
            return;
        }
        let route = self.route;
        let request = if route == "issues" {
            work_lists::issues_request(self.state, self.involvement)
        } else {
            work_lists::pull_requests_request(self.state, self.involvement)
        };
        let (tag, payload) = work_lists::continued(request, &cursors);
        let call = client.request(tag, payload);
        self.paging = true;
        self.fetch = Some(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                if view.route != route {
                    return;
                }
                view.paging = false;
                match answer {
                    Ok(reply) => {
                        view.cursors = work_lists::next_cursors(&reply);
                        let page = if route == "issues" { work_lists::parse_issues(&reply, time::now_ms()) } else { work_lists::parse_pull_requests(&reply, time::now_ms()) };
                        if let Load::Ready(rows) = &mut view.rows {
                            work_lists::append_page(rows, page);
                        }
                    }
                    Err(error) => view.rows = Load::Failed(error.message()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn chips(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut chips: Vec<AnyElement> = Vec::new();
        let chip = |id: String, label: &str, active: bool, cx: &mut Context<Self>, action: Box<dyn Fn(&mut Self, &mut Context<Self>)>| {
            div()
                .id(SharedString::from(id))
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, _, cx| action(view, cx)))
                .child(widgets::button(theme, label, active))
                .into_any_element()
        };
        match self.route {
            "issues" | "pull-requests" => {
                let states: &[(&'static str, &'static str)] =
                    if self.route == "issues" { &work_lists::ISSUE_STATES } else { &work_lists::PULL_REQUEST_STATES };
                for (value, label) in states {
                    let value: &'static str = value;
                    chips.push(chip(format!("work-state-{value}"), label, self.state == value, cx, Box::new(move |view, cx| {
                        view.state = value;
                        view.refresh(cx);
                    })));
                }
                let involvement: &[(&'static str, &'static str)] =
                    if self.route == "issues" { &work_lists::ISSUE_INVOLVEMENT } else { &work_lists::PULL_REQUEST_INVOLVEMENT };
                for (value, label) in involvement {
                    let value: &'static str = value;
                    chips.push(chip(format!("work-involvement-{value}"), label, self.involvement == value, cx, Box::new(move |view, cx| {
                        view.involvement = value;
                        view.refresh(cx);
                    })));
                }
            }
            "usage" => {
                for (days, label) in work_lists::USAGE_WINDOWS {
                    chips.push(chip(format!("work-window-{days}"), label, self.days == days, cx, Box::new(move |view, cx| {
                        view.days = days;
                        view.refresh(cx);
                    })));
                }
            }
            _ => {}
        }
        chips.push(chip("work-refresh".into(), "Refresh", false, cx, Box::new(|view, cx| view.refresh(cx))));
        let can_create = self.client.as_ref().is_some_and(|client| client.scopes().holds(new_issue::WRITE_SCOPE));
        if self.route == "issues" && can_create {
            chips.push(chip("work-new-issue".into(), "New issue", true, cx, Box::new(|view, cx| view.open_issue_form(cx))));
        }
        div().flex().flex_wrap().gap_2().children(chips).into_any_element()
    }

    fn list(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let (empty_title, empty_text) = match self.route {
            "issues" => ("No issues", "Issues from the trackers your projects use appear here."),
            "pull-requests" => ("No pull requests", "Pull requests from your projects' hosts appear here."),
            _ => ("No workflow runs", "Runs of the workflows in this server's T3 home appear here."),
        };
        match &self.rows {
            Load::Idle | Load::Loading => text(theme, "Loading\u{2026}"),
            Load::Failed(message) => div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(message.clone()).into_any_element(),
            Load::Ready(rows) if rows.is_empty() => widgets::empty_hero(theme, empty_title, empty_text, Vec::new()).into_any_element(),
            Load::Ready(rows) => {
                let items = rows.iter().cloned().map(|row| {
                    let url = row.url.clone();
                    let opened = row.clone();
                    let control = div().flex().items_center().gap_2().children(row.badge.clone().map(|badge| {
                        div()
                            .px_2()
                            .rounded(px(METRICS.radius_md))
                            .border_1()
                            .border_color(rgba(theme.border))
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child(badge)
                    }));
                    div()
                        .id(SharedString::from(format!("work-row-{}", row.id)))
                        .when(url.is_some(), |element| element.cursor_pointer())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let route = view.route;
                            if view.open_detail(route, &opened, cx) {
                                return;
                            }
                            if let Some(url) = &url {
                                cx.open_url(url);
                            }
                        }))
                        .child(widgets::settings_row(theme, &row.title, &row.meta, control))
                        .into_any_element()
                });
                let more = self.cursors.is_some().then(|| {
                    div()
                        .id("work-load-more")
                        .flex()
                        .justify_center()
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, _, cx| view.load_more(cx)))
                        .child(widgets::button(theme, if self.paging { "Loading\u{2026}" } else { "Load more" }, false))
                });
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(widgets::settings_section(theme, "", items.collect()))
                    .children(more)
                    .into_any_element()
            }
        }
    }

    fn usage_page(&self, theme: Theme) -> AnyElement {
        match &self.usage {
            Load::Idle | Load::Loading => text(theme, "Loading usage\u{2026}"),
            Load::Failed(message) => div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(message.clone()).into_any_element(),
            Load::Ready(totals) if totals.models.is_empty() => {
                widgets::empty_hero(theme, "No activity", "No activity in this window.", Vec::new()).into_any_element()
            }
            Load::Ready(totals) => {
                let stat = |label: &str, value: String| widgets::settings_row(theme, label, "", div().text_size(px(METRICS.text_sm)).child(value));
                let totals_rows = vec![
                    stat("Processed tokens", work_lists::format_tokens(totals.tokens)),
                    stat("Cached input", work_lists::format_tokens(totals.cached_input)),
                    stat("Uncached input", work_lists::format_tokens(totals.uncached_input)),
                    stat("Cache savings", work_lists::format_usd(totals.savings)),
                    stat("Cost", work_lists::format_usd(totals.cost)),
                ];
                let models = totals
                    .models
                    .iter()
                    .map(|model| {
                        let share = if totals.tokens == 0 { 0.0 } else { model.tokens as f64 / totals.tokens as f64 };
                        let cost = if model.unpriced { "Unpriced".to_owned() } else { work_lists::format_usd(model.cost) };
                        widgets::settings_row(
                            theme,
                            &model.model,
                            &format!("{} \u{b7} {} of tokens", model.provider, work_lists::format_percent(share)),
                            div().flex().gap_4().text_size(px(METRICS.text_sm)).child(work_lists::format_tokens(model.tokens)).child(cost),
                        )
                    })
                    .collect();
                let days = totals
                    .days
                    .iter()
                    .map(|(day, tokens, cost)| {
                        widgets::settings_row(theme, day, "", div().flex().gap_4().text_size(px(METRICS.text_sm)).child(work_lists::format_tokens(*tokens)).child(work_lists::format_usd(*cost)))
                    })
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap_8()
                    .child(widgets::settings_section(theme, "Totals", totals_rows))
                    .child(widgets::settings_section(theme, "Breakdown", models))
                    .child(widgets::settings_section(theme, "Days", days))
                    .into_any_element()
            }
        }
    }
}

fn text(theme: Theme, message: &str) -> AnyElement {
    div().text_size(px(METRICS.text_sm)).text_color(rgba(theme.muted_foreground)).child(message.to_owned()).into_any_element()
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let body = if self.open.is_some() {
            self.open.as_ref().map_or_else(|| div().into_any_element(), |(detail, _)| detail.clone().into_any_element())
        } else if self.route == "usage" {
            self.usage_page(theme)
        } else {
            self.list(theme, cx)
        };
        let title = NAV.iter().find(|(route, _)| *route == self.route).map_or("", |(_, title)| *title);
        let nav = NAV.iter().map(|(route, title)| {
            let route: &'static str = route;
            div()
                .id(SharedString::from(format!("work-nav-{route}")))
                .flex()
                .items_center()
                .h(px(32.))
                .px_2()
                .rounded(px(METRICS.radius_md))
                .text_size(px(METRICS.text_sm))
                .cursor_pointer()
                .when(route == self.route, |element| element.bg(rgba(theme.accent)))
                .hover(move |style| style.bg(rgba(theme.accent)))
                .on_click(cx.listener(move |view, _, _, cx| view.go(route, cx)))
                .child(*title)
        }).collect::<Vec<_>>();
        let chips = if self.open.is_some() { div().into_any_element() } else { self.chips(theme, cx) };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .bg(rgba(theme.background))
            .text_color(rgba(theme.foreground))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .w(px(192.))
                    .flex_shrink_0()
                    .p_2()
                    .border_r_1()
                    .border_color(rgba(theme.border))
                    .children(nav),
            )
            .child(
                div()
                    .id("work-page")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_4()
                    .px_4()
                    .py_6()
                    .overflow_y_scroll()
                    .child(div().text_size(px(METRICS.text_base)).font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                    .child(chips)
                    .children(self.created.clone().filter(|_| self.route == "issues").map(|(title, url)| {
                        div()
                            .id("work-created")
                            .cursor_pointer()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.success))
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url)))
                            .child(format!("{title}. Open it."))
                    }))
                    .children(self.issue_form(theme, cx))
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_matches_the_original_route_titles() {
        let titles: Vec<&str> = NAV.iter().map(|(_, title)| *title).collect();
        assert_eq!(titles, ["Issues", "Pull requests", "Workflows", "Usage"]);
    }
}
