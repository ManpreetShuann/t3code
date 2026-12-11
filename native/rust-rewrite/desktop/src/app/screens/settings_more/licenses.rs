//! The Open source licenses page (components/settings/OpenSourceLicenses.tsx):
//! one collapsible row per notice, a count and a search field.
//!
//! Gaps: the manifest is bundled (custom notices only) because the original
//! builds it with the web bundle from `node_modules`, so there is no load
//! error or retry state. The search field is always open.

use gpui::{AnyElement, Context, Entity, FontWeight, IntoElement, SharedString, div, prelude::*, px, rgba};

use super::View;
use crate::{
    app::{
        icons::{Icon, icon},
        logic::licenses::{self, Entry},
        theme::{METRICS, Theme},
    },
    composer::Composer,
};

#[derive(Default)]
pub(super) struct Licenses {
    entries: Vec<Entry>,
    problem: Option<String>,
    query: Option<Entity<Composer>>,
    open: Option<String>,
}

impl View {
    pub(super) fn open_licenses(&mut self, cx: &mut Context<Self>) {
        if self.licenses.query.is_some() {
            return;
        }
        match licenses::bundled() {
            Ok(entries) => self.licenses.entries = entries,
            Err(message) => self.licenses.problem = Some(message),
        }
        let query = cx.new(|cx| Composer::with_placeholder("Search licenses", true, cx));
        cx.observe(&query, |_, _, cx| cx.notify()).detach();
        self.licenses.query = Some(query);
    }

    pub(super) fn licenses_page(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.open_licenses(cx);
        let Some(query) = self.licenses.query.clone() else { return Vec::new() };
        let draft = query.read(cx).draft().to_owned();
        let shown = licenses::filter(&self.licenses.entries, &draft);
        let count = licenses::count_label(shown.len(), self.licenses.entries.len());
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .child(
                div()
                    .text_size(px(METRICS.text_base))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgba(theme.foreground))
                    .child("Third-party notices"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(count))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .w(px(176.))
                            .h(px(28.))
                            .px_2()
                            .rounded(px(METRICS.radius_md))
                            .border_1()
                            .border_color(rgba(theme.border))
                            .child(icon(Icon::Search, 12., theme.muted_foreground))
                            .child(div().flex_1().min_w_0().child(query)),
                    ),
            );
        let body: Vec<AnyElement> = if let Some(problem) = &self.licenses.problem {
            vec![div().px_4().py_5().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(problem.clone()).into_any_element()]
        } else if shown.is_empty() {
            vec![div()
                .px_4()
                .py_8()
                .flex()
                .justify_center()
                .text_size(px(METRICS.text_sm))
                .text_color(rgba(theme.muted_foreground))
                .child("No licenses match that search.")
                .into_any_element()]
        } else {
            shown.into_iter().map(|entry| self.notice_row(entry, theme, cx)).collect()
        };
        let count_rows = body.len();
        let card = div()
            .flex()
            .flex_col()
            .rounded(px(METRICS.radius_xl))
            .border_1()
            .border_color(rgba(theme.border))
            .bg(rgba(theme.card))
            .children(body.into_iter().enumerate().map(|(index, row)| {
                div().when(index + 1 < count_rows, |row| row.border_b_1().border_color(rgba(theme.border))).child(row)
            }));
        vec![div().flex().flex_col().gap(px(10.)).child(header).child(card).into_any_element()]
    }

    fn notice_row(&self, entry: &Entry, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let key = entry.key();
        let open = self.licenses.open.as_deref() == Some(key.as_str());
        let toggle = key.clone();
        let mut line = div()
            .flex()
            .items_center()
            .min_h(px(36.))
            .child(
                div()
                    .id(SharedString::from(format!("license-{key}")))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(10.))
                    .px_4()
                    .min_h(px(36.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgba(theme.accent)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.licenses.open = if view.licenses.open.as_deref() == Some(toggle.as_str()) { None } else { Some(toggle.clone()) };
                        cx.notify();
                    }))
                    .child(icon(if open { Icon::ChevronDown } else { Icon::ChevronRight }, 14., theme.muted_foreground))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_baseline()
                            .gap_2()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(METRICS.text_sm))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgba(theme.foreground))
                                    .child(entry.name.clone()),
                            )
                            .children(entry.version.clone().map(|version| {
                                div().flex_shrink_0().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(version)
                            })),
                    )
                    .child(
                        div()
                            .max_w(px(260.))
                            .flex_shrink_0()
                            .truncate()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child(format!("{} \u{b7} {}", entry.license, licenses::format_bundles(&entry.bundles))),
                    ),
            );
        if let Some(url) = entry.source_url.clone() {
            line = line.child(
                div()
                    .id(SharedString::from(format!("license-source-{key}")))
                    .flex()
                    .size(px(20.))
                    .mx_4()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .rounded(px(METRICS.radius_md))
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgba(theme.accent)))
                    .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url)))
                    .child(icon(Icon::ExternalLink, 12., theme.muted_foreground)),
            );
        }
        div()
            .flex()
            .flex_col()
            .child(line)
            .when(open, |row| {
                row.child(
                    div()
                        .px(px(40.))
                        .pt_1()
                        .pb_4()
                        .child(
                            div()
                                .max_w(px(640.))
                                .font_family("monospace")
                                .text_size(px(METRICS.text_xs))
                                .line_height(px(20.))
                                .text_color(rgba(theme.foreground))
                                .child(entry.notice_text.clone()),
                        ),
                )
            })
            .into_any_element()
    }
}

