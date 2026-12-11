//! Diagnostics and the Maintenance storage cleanup, the parts of Settings that
//! call the server for live data rather than reading `server.getSettings`.
//!
//! The trace and resource history sections live in `traces.rs`; the cleanup
//! rules for worktrees live on the Worktrees page.

use std::collections::HashSet;

use gpui::{AnyElement, Context, IntoElement, SharedString, div, prelude::*, px, rgba};
use serde_json::json;

use super::{View, note};
use crate::{
    app::{
        chat::time,
        logic::{
            diagnostics::{self, Process, Processes, SignalOutcome},
            storage_cleanup::{self, Report},
        },
        theme::{METRICS, Theme},
        widgets,
    },
    rpc::StreamEvent,
};

const RETENTION_FIRST_DAYS: u64 = 8;
const RETENTION_MAX_DAYS: u64 = 3650;

#[derive(Default)]
pub(super) struct Diagnostics {
    data: Option<Processes>,
    problem: Option<String>,
    reading: bool,
    collapsed: HashSet<u64>,
    signaling: Option<u64>,
    confirm_kill: Option<u64>,
    notice: Option<String>,
}

#[derive(Default)]
pub(super) struct Cleanup {
    report: Option<Report>,
    watching: bool,
    loaded: bool,
    failed: bool,
    running: bool,
    problem: Option<String>,
    last_run_open: bool,
}

impl View {
    fn holds(&self, scope: &str) -> bool {
        self.client.as_ref().is_some_and(|client| client.scopes().holds(scope))
    }

    pub(super) fn read_processes(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        if self.diagnostics.reading {
            return;
        }
        self.diagnostics.reading = true;
        let (tag, payload) = diagnostics::request();
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.diagnostics.reading = false;
                match answer {
                    Ok(reply) => {
                        view.diagnostics.data = Some(diagnostics::parse(&reply));
                        view.diagnostics.problem = None;
                    }
                    Err(error) => view.diagnostics.problem = Some(error.message()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn signal_process(&mut self, process: Process, signal: &'static str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        if self.diagnostics.signaling.is_some() || !self.holds("environment:maintain") {
            return;
        }
        if signal == "SIGKILL" && self.diagnostics.confirm_kill != Some(process.pid) {
            self.diagnostics.confirm_kill = Some(process.pid);
            cx.notify();
            return;
        }
        self.diagnostics.confirm_kill = None;
        self.diagnostics.signaling = Some(process.pid);
        let (tag, payload) = diagnostics::signal_request(&process, signal);
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.diagnostics.signaling = None;
                view.diagnostics.notice = match answer {
                    Ok(reply) => match diagnostics::signal_outcome(&reply, signal) {
                        SignalOutcome::Sent => None,
                        SignalOutcome::AlreadyExited => Some("Process already exited. The process is not a child of the T3 Server. It might already have exited.".to_owned()),
                        SignalOutcome::Failed(message) => Some(format!("Could not send {signal}. {message}")),
                    },
                    Err(error) => Some(format!("Could not send {signal}. {}", error.message())),
                };
                view.diagnostics.reading = false;
                view.read_processes(cx);
            });
        }));
        cx.notify();
    }

    pub(super) fn diagnostics_page(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.client.is_none() {
            return vec![note(theme, "Connect an environment to see diagnostics.")];
        }
        if !self.holds("diagnostics:read") {
            return vec![note(theme, "This session does not hold the diagnostics:read scope.")];
        }
        let can_signal = self.holds("environment:maintain");
        let mut sections: Vec<AnyElement> = Vec::new();
        if let Some(problem) = self.diagnostics.problem.clone().or_else(|| self.diagnostics.data.as_ref().and_then(|data| data.error.clone())) {
            sections.push(note(theme, &problem));
        }
        if let Some(notice) = self.diagnostics.notice.clone() {
            sections.push(note(theme, &notice));
        }
        let data = self.diagnostics.data.clone();
        let loading = data.is_none();
        let value = |text: Option<String>| text.unwrap_or_else(|| "...".to_owned());
        let stat = |title: &str, description: &str, text: Option<String>| {
            widgets::settings_row(theme, title, description, div().text_size(px(METRICS.text_sm)).text_color(rgba(theme.foreground)).child(value(text)))
        };
        let checked = data.as_ref().map_or(String::new(), |data| format!("Checked {}.", time::relative_label(&data.read_at, time::now_ms())));
        let refresh = self.button("refresh-processes", if self.diagnostics.reading { "Refreshing\u{2026}" } else { "Refresh" }, theme, |view, _, cx| view.read_processes(cx), cx);
        let summary = vec![
            stat("Child Processes", &checked, data.as_ref().map(|data| group(data.count))),
            stat(
                "CPU",
                "Total CPU across live child processes of the current server process. The desktop shell and other parent processes are not included.",
                data.as_ref().map(|data| format!("{:.1}%", data.total_cpu_percent)),
            ),
            stat(
                "Memory",
                "Total resident memory across live child processes of the current server process. The desktop shell and other parent processes are not included.",
                data.as_ref().map(|data| diagnostics::format_bytes(data.total_rss_bytes)),
            ),
            stat("Server PID", "", data.as_ref().map(|data| data.server_pid.to_string())),
            widgets::settings_row(theme, "Refresh process diagnostics", "", refresh),
        ];
        sections.push(widgets::settings_section(theme, "Live Processes", summary).into_any_element());
        let processes = data.map(|data| data.processes).unwrap_or_default();
        let visible = diagnostics::visible_tree(&processes, &self.diagnostics.collapsed);
        let rows: Vec<AnyElement> = if visible.is_empty() {
            let text = if loading { "Loading live processes..." } else { "No live descendant processes found." };
            vec![div().px_4().py_3().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(text).into_any_element()]
        } else {
            visible.into_iter().map(|process| self.process_row(process.clone(), can_signal, theme, cx)).collect()
        };
        sections.push(widgets::settings_section(theme, "Processes", rows).into_any_element());
        sections.extend(self.trace_sections(theme, cx));
        sections
    }

    fn process_row(&self, process: Process, can_signal: bool, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let pid = process.pid;
        let name = diagnostics::process_name(&process.command);
        let has_children = !process.child_pids.is_empty();
        let collapsed = self.diagnostics.collapsed.contains(&pid);
        let busy = self.diagnostics.signaling == Some(pid) || !can_signal;
        let confirming = self.diagnostics.confirm_kill == Some(pid);
        let title = format!("{}{}{}", "    ".repeat(process.depth.min(6) as usize), if has_children { if collapsed { "\u{25b8} " } else { "\u{25be} " } } else { "" }, name);
        let description = format!(
            "{} \u{b7} CPU {:.1}% \u{b7} {} \u{b7} PID {} \u{b7} {}",
            process.kind(),
            process.cpu_percent,
            diagnostics::format_bytes(process.rss_bytes),
            pid,
            process.command
        );
        let toggle = has_children.then(|| {
            div()
                .id(SharedString::from(format!("collapse-{pid}")))
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !view.diagnostics.collapsed.remove(&pid) {
                        view.diagnostics.collapsed.insert(pid);
                    }
                    cx.notify();
                }))
                .child(widgets::button(theme, if collapsed { "Expand" } else { "Collapse" }, false))
        });
        let signal_button = |label: &'static str, signal: &'static str, process: Process, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(format!("{signal}-{pid}")))
                .when(!busy, |element| element.cursor_pointer())
                .when(busy, |element| element.opacity(0.5))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !busy {
                        view.signal_process(process.clone(), signal, cx);
                    }
                }))
                .child(widgets::button(theme, label, false))
        };
        let controls = div()
            .flex()
            .items_center()
            .gap_2()
            .children(toggle)
            .child(signal_button("INT", "SIGINT", process.clone(), cx))
            .child(signal_button(if confirming { "Confirm KILL" } else { "KILL" }, "SIGKILL", process, cx));
        widgets::settings_row(theme, &title, &description, controls)
    }

    pub(super) fn watch_cleanup(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        if self.cleanup.watching || !self.holds("orchestration:read") {
            return;
        }
        self.cleanup.watching = true;
        let subscription = client.stream(storage_cleanup::REPORT_STREAM, json!({}));
        self.work.push(cx.spawn(async move |view, cx| {
            loop {
                match subscription.next().await {
                    StreamEvent::Chunk(chunk) => {
                        let alive = view.update(cx, |view, cx| {
                            view.cleanup.report = storage_cleanup::parse(&chunk);
                            view.cleanup.loaded = true;
                            cx.notify();
                        });
                        if alive.is_err() {
                            return;
                        }
                    }
                    StreamEvent::End(result) => {
                        let _ = view.update(cx, |view, cx| {
                            view.cleanup.failed = result.is_err() && !view.cleanup.loaded;
                            view.cleanup.loaded = true;
                            view.cleanup.watching = false;
                            cx.notify();
                        });
                        return;
                    }
                }
            }
        }));
    }

    fn run_cleanup(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        if self.cleanup.running {
            return;
        }
        self.cleanup.running = true;
        self.cleanup.problem = None;
        let (tag, payload) = storage_cleanup::run_request();
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.cleanup.running = false;
                match answer {
                    Ok(reply) => {
                        let report = storage_cleanup::parse(&reply);
                        view.cleanup.problem = report
                            .as_ref()
                            .and_then(|report| report.entries.iter().find(|entry| entry.failed()))
                            .map(|entry| format!("Cleanup failed. {}", entry.reason));
                        view.cleanup.report = report;
                    }
                    Err(error) => view.cleanup.problem = Some(format!("Could not run cleanup. {}", error.message())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn retention_row(&self, id: &'static str, title: &str, description: &str, key: &'static str, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let days = self.settings["storageCleanup"][key].as_u64();
        let writable = self.can_write(&json!({}));
        let set = move |value: Option<u64>, cx: &mut Context<Self>, view: &mut Self| {
            view.save(json!({"storageCleanup": {key: value.map(|days| days.clamp(1, RETENTION_MAX_DAYS))}}), cx);
        };
        let step = |label: &'static str, up: bool, days: u64, cx: &mut Context<Self>| {
            let next = if up { days + 1 } else { days.saturating_sub(1) };
            let enabled = writable && next >= 1 && next <= RETENTION_MAX_DAYS;
            div()
                .id(SharedString::from(format!("{id}-{label}")))
                .when(enabled, |element| element.cursor_pointer())
                .when(!enabled, |element| element.opacity(0.5))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if enabled {
                        set(Some(next), cx, view);
                    }
                }))
                .child(widgets::button(theme, label, false))
        };
        let on = days.is_some();
        let mut controls: Vec<AnyElement> = Vec::new();
        match days {
            Some(days) => {
                controls.push(step("\u{2212}", false, days, cx).into_any_element());
                controls.push(
                    div()
                        .min_w(px(64.))
                        .flex()
                        .justify_center()
                        .text_size(px(METRICS.text_sm))
                        .text_color(rgba(theme.foreground))
                        .child(format!("{days} {}", if days == 1 { "day" } else { "days" }))
                        .into_any_element(),
                );
                controls.push(step("+", true, days, cx).into_any_element());
            }
            None => controls.push(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("Off").into_any_element()),
        }
        controls.push(
            div()
                .id(SharedString::from(format!("switch-{id}")))
                .when(writable, |element| element.cursor_pointer())
                .when(!writable, |element| element.opacity(0.5))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if writable {
                        set(if on { None } else { Some(RETENTION_FIRST_DAYS) }, cx, view);
                    }
                }))
                .child(widgets::switch(theme, on))
                .into_any_element(),
        );
        widgets::settings_row(theme, title, description, div().flex().items_center().gap_2().children(controls))
    }

    pub(super) fn storage_sections(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let retention = vec![
            self.retention_row(
                "browser-artifacts",
                "Delete old browser artifacts",
                "Delete saved browser captures after this many days. Older capture links will no longer open.",
                "browserArtifactsAfterDays",
                theme,
                cx,
            ),
            self.retention_row(
                "rotated-logs",
                "Delete old rotated logs",
                "Delete inactive rotated log files after this many days. Current logs are kept.",
                "logsAfterDays",
                theme,
                cx,
            ),
        ];
        let mut sections = vec![widgets::settings_section(theme, "Artifacts and logs", retention).into_any_element()];
        let now = time::now_ms();
        let has_rules = storage_cleanup::has_rules(&self.settings);
        let allowed = self.holds("settings:write");
        let description = storage_cleanup::delete_now_description(&self.settings, self.cleanup.report.as_ref(), self.cleanup.failed, !self.cleanup.loaded, now);
        let enabled = has_rules && allowed && !self.cleanup.running;
        let delete = div()
            .id("delete-now")
            .when(enabled, |element| element.cursor_pointer())
            .when(!enabled, |element| element.opacity(0.5))
            .on_click(cx.listener(move |view, _, _, cx| {
                if enabled {
                    view.run_cleanup(cx);
                }
            }))
            .child(widgets::button(theme, if self.cleanup.running { "Deleting\u{2026}" } else { "Delete now" }, false));
        let title = crate::app::logic::server_settings::row("storage-delete-now").map_or("Delete now".to_owned(), |row| row.title.clone());
        let mut rows = vec![widgets::settings_row(theme, &title, &description, delete)];
        if let Some(problem) = self.cleanup.problem.clone() {
            rows.push(div().px_4().py_2().text_size(px(METRICS.text_xs)).text_color(rgba(theme.error_foreground)).child(problem).into_any_element());
        }
        sections.push(widgets::settings_section(theme, "Cleanup", rows).into_any_element());
        if let Some(report) = self.cleanup.report.clone() {
            let open = self.cleanup.last_run_open;
            let header = widgets::settings_row(
                theme,
                "Last run",
                &report.counts(),
                div()
                    .id("toggle-last-run")
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.cleanup.last_run_open = !view.cleanup.last_run_open;
                        cx.notify();
                    }))
                    .child(widgets::button(theme, if open { "Hide" } else { "Show" }, false)),
            );
            let mut rows = vec![header];
            if open {
                rows.extend(report.entries.iter().map(|entry| {
                    let mut description = entry.reason.clone();
                    for (label, value) in entry.details() {
                        description = format!("{description}\n{label}: {value}");
                    }
                    let size = entry.size().unwrap_or_default();
                    widgets::settings_row(theme, &entry.name(), &description, div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(size))
                }));
                let footer = report.omitted_note().or_else(|| report.nothing_needed_cleanup().then(|| "Nothing needed cleanup.".to_owned()));
                if let Some(text) = footer {
                    rows.push(div().px_4().py_2().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(text).into_any_element());
                }
            }
            sections.push(widgets::settings_section(theme, "Last run", rows).into_any_element());
        }
        sections
    }
}

fn group(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}
