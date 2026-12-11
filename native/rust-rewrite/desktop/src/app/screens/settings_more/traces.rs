//! Trace diagnostics and process resource history, the lower sections of the
//! Diagnostics page, over `server.getTraceDiagnostics` and
//! `server.getProcessResourceHistory`.
//!
//! Gaps: no logs-folder button, no per-process tooltips, and the chart is one
//! bar per bucket (peak CPU) without axes. Resource telemetry streams
//! (`subscribeResourceTelemetry`) are not shown.

use gpui::{AnyElement, Context, IntoElement, SharedString, div, prelude::*, px, relative, rgba};

use super::{View, note};
use crate::app::{
    chat::time,
    logic::{
        diagnostics::{format_bytes, format_duration, short_process_name},
        trace_diagnostics::{self as logic, History, Trace},
    },
    theme::{METRICS, Theme},
    widgets,
};

#[derive(Default)]
pub(super) struct Traces {
    trace: Option<Trace>,
    trace_problem: Option<String>,
    trace_reading: bool,
    history: Option<History>,
    history_problem: Option<String>,
    history_reading: bool,
    window_ms: Option<u64>,
}

impl View {
    pub(super) fn read_traces(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        if self.traces.trace_reading {
            return;
        }
        self.traces.trace_reading = true;
        let (tag, payload) = logic::trace_request();
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.traces.trace_reading = false;
                match answer {
                    Ok(reply) => {
                        view.traces.trace = Some(logic::parse_trace(&reply));
                        view.traces.trace_problem = None;
                    }
                    Err(error) => view.traces.trace_problem = Some(error.message()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn read_history(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        if self.traces.history_reading {
            return;
        }
        self.traces.history_reading = true;
        let (tag, payload) = logic::history_request(self.traces.window_ms.unwrap_or(logic::DEFAULT_WINDOW_MS));
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.traces.history_reading = false;
                match answer {
                    Ok(reply) => {
                        view.traces.history = Some(logic::parse_history(&reply));
                        view.traces.history_problem = None;
                    }
                    Err(error) => view.traces.history_problem = Some(error.message()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn read_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.read_processes(cx);
        self.read_traces(cx);
        self.read_history(cx);
    }

    pub(super) fn trace_sections(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut sections = self.history_sections(theme, cx);
        sections.extend(self.trace_tables(theme, cx));
        sections
    }

    fn history_sections(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let window = self.traces.window_ms.unwrap_or(logic::DEFAULT_WINDOW_MS);
        let history = self.traces.history.clone();
        let mut sections: Vec<AnyElement> = Vec::new();
        if let Some(problem) = self.traces.history_problem.clone().or_else(|| history.as_ref().and_then(|history| history.error.clone())) {
            sections.push(note(theme, &problem));
        }
        let windows: Vec<AnyElement> = logic::WINDOWS
            .iter()
            .map(|(option, _)| {
                let option = *option;
                div()
                    .id(SharedString::from(format!("resource-window-{option}")))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.traces.window_ms = Some(option);
                        view.traces.history = None;
                        view.traces.history_reading = false;
                        view.read_history(cx);
                    }))
                    .child(widgets::button(theme, &logic::window_label(option), option == window))
                    .into_any_element()
            })
            .collect();
        let refresh = self.button("refresh-resources", if self.traces.history_reading { "Refreshing\u{2026}" } else { "Refresh" }, theme, |view, _, cx| view.read_history(cx), cx);
        let value = |text: Option<String>| text.unwrap_or_else(|| "...".to_owned());
        let stat = |title: &str, description: &str, text: Option<String>| {
            widgets::settings_row(theme, title, description, div().text_size(px(METRICS.text_sm)).text_color(rgba(theme.foreground)).child(value(text))).into_any_element()
        };
        let mut rows = vec![
            widgets::settings_row(theme, "Window", "", div().flex().gap_1().children(windows)).into_any_element(),
            stat(
                "CPU Time",
                "Approximate active CPU time for the T3 server root process and its descendants during the selected window. It grows only while sampled processes use CPU and older samples leave as the window moves.",
                history.as_ref().map(|history| logic::format_cpu_time(history.total_cpu_seconds)),
            ),
            stat(
                "Samples",
                "In-memory process samples retained by the server. The server samples only while diagnostics is open, and this resets when the server restarts.",
                history.as_ref().map(|history| logic::format_count(history.retained_samples)),
            ),
            stat("Interval", "", history.as_ref().map(History::interval_label)),
            stat("Processes", "", history.as_ref().map(|history| logic::format_count(history.processes.len() as u64))),
        ];
        if let Some(history) = &history {
            let bars = logic::bar_heights(&history.buckets);
            if !bars.is_empty() {
                rows.push(
                    div()
                        .flex()
                        .items_end()
                        .gap(px(2.))
                        .h(px(64.))
                        .px_4()
                        .py_2()
                        .children(bars.into_iter().map(|height| div().flex_1().h(relative(height.max(0.02))).rounded(px(2.)).bg(rgba(theme.primary))))
                        .into_any_element(),
                );
            }
        }
        rows.push(widgets::settings_row(theme, "Refresh resource history", "", refresh).into_any_element());
        sections.push(widgets::settings_section(theme, "Resource History", rows).into_any_element());
        let shallowest = history.as_ref().and_then(History::shallowest_child_depth);
        let process_rows: Vec<AnyElement> = match &history {
            Some(history) if !history.processes.is_empty() => history
                .processes
                .iter()
                .map(|process| {
                    let title = format!("{}{}", "    ".repeat(process.visual_depth(shallowest).min(6) as usize), short_process_name(&process.command));
                    let description = format!(
                        "CPU time {} \u{b7} now {:.1}% \u{b7} avg {:.1}% \u{b7} peak {:.1}% \u{b7} max mem {} \u{b7} PID {} \u{b7} {}",
                        logic::format_cpu_time(process.cpu_seconds),
                        process.current_cpu,
                        process.avg_cpu,
                        process.max_cpu,
                        format_bytes(process.max_rss_bytes),
                        process.pid,
                        process.command
                    );
                    widgets::settings_row(theme, &title, &description, div()).into_any_element()
                })
                .collect(),
            Some(_) => vec![empty(theme, "No process resource samples found for this window.")],
            None => vec![empty(theme, "Collecting process resource samples...")],
        };
        sections.push(widgets::settings_section(theme, "Process Resources", process_rows).into_any_element());
        sections
    }

    fn trace_tables(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let trace = self.traces.trace.clone();
        let loading = trace.is_none();
        let now = time::now_ms();
        let mut sections: Vec<AnyElement> = Vec::new();
        if let Some(problem) = self.traces.trace_problem.clone().or_else(|| trace.as_ref().and_then(Trace::error_line)) {
            sections.push(note(theme, &problem));
        }
        let value = |text: Option<String>| text.unwrap_or_else(|| "...".to_owned());
        let stat = |title: &str, description: &str, text: Option<String>| {
            widgets::settings_row(theme, title, description, div().text_size(px(METRICS.text_sm)).text_color(rgba(theme.foreground)).child(value(text))).into_any_element()
        };
        let checked = trace.as_ref().map_or(String::new(), |trace| format!("Checked {}.", time::relative_label(&trace.read_at, now)));
        let slow_description = trace.as_ref().map_or("Spans at or above the configured slow-span threshold.".to_owned(), |trace| {
            format!("Spans with a duration of {} or longer.", format_duration(trace.slow_threshold_ms as f64))
        });
        let refresh = self.button("refresh-traces", if self.traces.trace_reading { "Refreshing\u{2026}" } else { "Refresh" }, theme, |view, _, cx| view.read_traces(cx), cx);
        let summary = vec![
            stat("Spans", &checked, trace.as_ref().map(|trace| logic::format_count(trace.record_count))),
            stat("Failures", "", trace.as_ref().map(|trace| logic::format_count(trace.failure_count))),
            stat("Slow Spans", &slow_description, trace.as_ref().map(|trace| logic::format_count(trace.slow_count))),
            stat("Parse Errors", "", trace.as_ref().map(|trace| logic::format_count(trace.parse_error_count))),
            widgets::settings_row(theme, "Refresh trace diagnostics", "", refresh).into_any_element(),
        ];
        sections.push(widgets::settings_section(theme, "Trace Diagnostics", summary).into_any_element());
        let Some(trace) = trace else {
            return sections;
        };
        let when = |iso: &str| time::relative_label(iso, now);
        let table = |title: &str, rows: Vec<AnyElement>, loading_text: &str, empty_text: &str| {
            let rows = if rows.is_empty() { vec![empty(theme, if loading { loading_text } else { empty_text })] } else { rows };
            widgets::settings_section(theme, title, rows).into_any_element()
        };
        let trace_cell = |id: &str| format!("Trace {}", logic::shorten_trace_id(id));
        sections.push(table(
            "Latest Failures",
            trace
                .latest_failures
                .iter()
                .map(|failure| {
                    widgets::settings_row(theme, &failure.name, &format!("{} \u{b7} {} \u{b7} {}", failure.cause, format_duration(failure.duration_ms), when(&failure.at)), div()).into_any_element()
                })
                .collect(),
            "Loading failures...",
            "No failed spans found.",
        ));
        sections.push(table(
            "Most Common Failures",
            trace
                .common_failures
                .iter()
                .map(|failure| {
                    widgets::settings_row(theme, &failure.name, &format!("{} \u{b7} {} \u{b7} last seen {}", failure.cause, failure.count, when(&failure.last_seen_at)), div()).into_any_element()
                })
                .collect(),
            "Loading failure groups...",
            "No repeated failures found.",
        ));
        sections.push(table(
            "Slowest Spans",
            trace
                .slowest
                .iter()
                .map(|span| {
                    widgets::settings_row(theme, &span.name, &format!("{} \u{b7} {} \u{b7} {}", format_duration(span.duration_ms), when(&span.at), trace_cell(&span.trace_id)), div()).into_any_element()
                })
                .collect(),
            "Loading slow spans...",
            "No spans found.",
        ));
        sections.push(table(
            "Span Logs",
            trace
                .logs
                .iter()
                .map(|event| {
                    widgets::settings_row(
                        theme,
                        &event.span_name,
                        &format!("{} {} \u{b7} {} \u{b7} {}", event.level.to_uppercase(), event.message, when(&event.seen_at), trace_cell(&event.trace_id)),
                        div(),
                    )
                    .into_any_element()
                })
                .collect(),
            "Loading recent logs...",
            "No warnings or errors found.",
        ));
        sections.push(table(
            "Top Span Names",
            trace
                .top_spans
                .iter()
                .map(|span| {
                    widgets::settings_row(
                        theme,
                        &span.name,
                        &format!("{} spans \u{b7} {} failures \u{b7} avg {} \u{b7} max {}", logic::format_count(span.count), logic::format_count(span.failure_count), format_duration(span.average_ms), format_duration(span.max_ms)),
                        div(),
                    )
                    .into_any_element()
                })
                .collect(),
            "Loading span names...",
            "No spans found.",
        ));
        sections
    }
}

fn empty(theme: Theme, text: &str) -> AnyElement {
    div().px_4().py_3().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(text.to_owned()).into_any_element()
}
