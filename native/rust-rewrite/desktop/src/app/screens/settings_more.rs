//! The settings pages that read and save through the server's settings and
//! scheduling methods, and the device-local Chat and Diffs pages: Chat, Diffs,
//! Threads, Archived threads, Scheduled tasks, Browser, Maintenance (with
//! storage cleanup), Diagnostics, Secrets, Tools, Projects, Labs and About.
//!
//! The original lists them in its settings sidebar (SettingsSidebarNav.tsx);
//! The shell routes each sidebar entry to the corresponding section here.
//! Rows, copy and defaults come from `logic/server_settings.rs` and
//! `logic/scheduled_tasks.rs`. Writes go out as `server.updateSettings`
//! patches and are gated on the scope the server checks for that patch.
//!
//! Gaps:
//! the Voice page has no microphone list, destination, language list, model
//! browser or cloud key entry (audio capture is not available); the open source
//! licenses page is not ported because its manifest is a web build artifact.

mod projects;
mod secrets;
mod system;
mod task_form;
mod thread_defaults;
mod tools;
mod traces;

use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, SharedString, Task, Window, div, prelude::*,
    px, rgba,
};
use serde_json::{Value, json};

use crate::{
    app::{
        AppState, Screen,
        chat::time,
        client_settings,
        icons::{Icon, icon},
        logic::{
            scheduled_tasks::{self, Task as ScheduledTask},
            server_settings::{self, Field, Kind, Page},
        },
        theme::{self, METRICS, Theme},
        widgets,
    },
    live::{commands::ThreadAction, store::LiveStore},
    rpc::{Client, StreamEvent},
};

pub(crate) const ROUTES: &[(&str, &str)] = &[
    ("settings-chat", "chat"), ("settings-diffs", "diffs"),
    ("settings-threads", "threads"), ("settings-archived", "archived"),
    ("settings-scheduled-tasks", "scheduled-tasks"), ("settings-browser", "browser"),
    ("settings-tools", "tools"), ("settings-voice", "voice"),
    ("settings-access", "access"), ("settings-snap-shot", "snap-shot"),
    ("settings-devices", "devices"), ("settings-secrets", "secrets"),
    ("settings-storage", "maintenance"), ("settings-projects", "projects"),
    ("settings-diagnostics", "diagnostics"), ("settings-labs", "labs"),
    ("settings-about", "about"),
];

pub(crate) const NAV: [(&str, &str); 17] = [
    ("snap-shot", "SnapShots"),
    ("devices", "Devices"),
    ("access", "Sharing & access"),
    ("chat", "Chat"),
    ("diffs", "Diffs"),
    ("projects", "Projects"),
    ("threads", "Threads"),
    ("archived", "Archived threads"),
    ("scheduled-tasks", "Scheduled tasks"),
    ("browser", "Browser"),
    ("tools", "Tools"),
    ("voice", "Voice"),
    ("secrets", "Secrets"),
    ("maintenance", "Maintenance"),
    ("diagnostics", "Diagnostics"),
    ("labs", "Labs"),
    ("about", "About"),
];

const PRIVACY_POLICY_URL: &str = "https://t3.codes/privacy-policy";
const NUMBER_STEP: u32 = 100;

enum Load {
    Loading,
    Ready,
    Failed(String),
}

pub(crate) struct View {
    client: Option<Client>,
    live: Option<Entity<LiveStore>>,
    access: Option<Entity<crate::app::connections_panel::ConnectionsPanel>>,
    route: &'static str,
    snooze_editor: Option<thread_defaults::SnoozeEditor>,
    base_directory: Entity<crate::composer::Composer>,
    providers: Option<Entity<crate::live::server_config::ServerConfig>>,
    dropdown: Dropdown,
    advanced: bool,
    settings: Value,
    local: Value,
    load: Load,
    problem: Option<String>,
    scheduled: Option<Vec<ScheduledTask>>,
    scheduled_problem: Option<String>,
    confirm: Option<String>,
    diagnostics: system::Diagnostics,
    cleanup: system::Cleanup,
    tools: tools::Tools,
    secrets: secrets::Secrets,
    traces: traces::Traces,
    form: Option<task_form::TaskForm>,
    rename_inputs: std::collections::HashMap<String, Entity<crate::composer::Composer>>,
    rename_subscriptions: Vec<gpui::Subscription>,
    work: Vec<Task<()>>,
}

impl Screen for View {
    const ID: &'static str = "settings-more";
    const TITLE: &'static str = "Settings";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let base_directory = cx.new(|cx| crate::composer::Composer::search("~/", cx));
        cx.subscribe(&base_directory, |view, input, _: &crate::composer::SendRequested, cx| {
            let path = input.read(cx).draft().trim().to_owned();
            view.save(json!({"addProjectBaseDirectory":path}), cx);
        }).detach();
        let mut view = Self {
            snooze_editor: None,
            base_directory,
            providers: None,
            client: app.client.clone(),
            live: app.live.clone(),
            access: None,
            route: "threads",
            dropdown: None,
            advanced: false,
            settings: json!({}),
            local: json!({}),
            load: Load::Loading,
            problem: None,
            scheduled: None,
            scheduled_problem: None,
            confirm: None,
            diagnostics: system::Diagnostics::default(),
            cleanup: system::Cleanup::default(),
            tools: tools::Tools::default(),
            secrets: secrets::Secrets::default(),
            traces: traces::Traces::default(),
            form: None,
            rename_inputs: std::collections::HashMap::new(),
            rename_subscriptions: Vec::new(),
            work: Vec::new(),
        };
        view.local = client_settings::current(cx).values().clone();
        if let Some(live) = &view.live {
            cx.observe(live, |_, _, cx| cx.notify()).detach();
        }
        view.read_settings(cx);
        view
    }
}

pub(super) type Dropdown = Option<(&'static str, usize)>;

/// Keep focus on the trigger so tab traversal works with the popup open or closed.
pub(super) fn choice_menu<V: 'static>(
    id: &'static str,
    options: Vec<(String, Value)>,
    label: String,
    width: f32,
    writable: bool,
    theme: Theme,
    dropdown: Dropdown,
    state: fn(&mut V) -> &mut Dropdown,
    save: impl Fn(&mut V, Value, &mut Context<V>) + Copy + 'static,
    cx: &Context<V>,
) -> AnyElement {
    let mut trigger = div().id(SharedString::from(format!("select-{id}")))
        .relative().child(widgets::select(theme, &label, width));
    if !writable || options.is_empty() { return trigger.opacity(0.5).into_any_element(); }
    let current = options.iter().position(|(name, _)| *name == label).unwrap_or(0);
    let n = options.len();
    let active = dropdown.filter(|entry| entry.0 == id).map(|entry| entry.1.min(n - 1));
    trigger = trigger.focusable().tab_stop(true).cursor_pointer()
        .rounded(px(METRICS.radius_lg))
        .focus(|f| f.shadow(vec![gpui::BoxShadow {
            color: rgba(theme.ring).into(), spread_radius: px(2.),
            offset: gpui::point(px(0.), px(0.)), blur_radius: px(0.),
        }]))
        .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |view, _, _, cx| {
            *state(view) = active.is_none().then_some((id, current));
            cx.notify();
        }));
    if let Some(highlight) = active {
        let rows = options.iter().enumerate().map(|(index, (name, value))| {
            let patch = value.clone();
            div().id((id, index)).flex().items_center().justify_between().px_2().py_1()
                .rounded_md().text_sm().cursor_pointer()
                .when(index == highlight, |row| row.bg(rgba(theme.accent)))
                .hover(|row| row.bg(rgba(theme.accent)))
                .child(name.clone())
                .when(index == current, |row| row.child(icon(Icon::Check, 14., theme.icon_muted)))
                .on_click(cx.listener(move |view, _, _, cx| {
                    *state(view) = None;
                    save(view, patch.clone(), cx);
                    cx.notify();
                    cx.stop_propagation();
                }))
        }).collect::<Vec<_>>();
        let menu = div().id("setting-options").occlude().max_h(px(220.)).overflow_y_scroll()
            .w(px(234.)).p_1().rounded_lg().shadow_lg().border_1()
            .bg(rgba(theme.popover)).border_color(rgba(theme.border))
            .children(rows)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |view, _, _, cx| {
                *state(view) = None;
                cx.notify();
            }));
        let popup = div().absolute().right_0().top_full().mt_1()
            .child(gpui::anchored().anchor(gpui::Corner::TopRight).child(menu));
        trigger = trigger.child(gpui::deferred(popup).with_priority(4));
    }
    trigger.on_key_down(cx.listener(move |view, event: &gpui::KeyDownEvent, _, cx| {
        let key = event.keystroke.key.as_str();
        match (key, active) {
            ("tab" | "escape", Some(_)) => *state(view) = None,
            ("down" | "up" | "enter" | "space", None) => *state(view) = Some((id, current)),
            ("down", Some(i)) => *state(view) = Some((id, (i + 1) % n)),
            ("up", Some(i)) => *state(view) = Some((id, (i + n - 1) % n)),
            ("enter" | "space", Some(i)) => {
                *state(view) = None;
                save(view, options[i].1.clone(), cx);
            }
            _ => return,
        }
        cx.notify();
        if key != "tab" { cx.stop_propagation(); }
    })).into_any_element()
}

impl View {
    fn read_settings(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.load = Load::Failed("The server is not connected.".into());
            return;
        };
        let call = client.request("server.getSettings", json!({}));
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                match answer {
                    Ok(settings) => {
                        let path = settings["addProjectBaseDirectory"].as_str().unwrap_or("");
                        view.base_directory.update(cx, |input, cx| input.set_draft(path, cx));
                        view.settings = settings;
                        view.load = Load::Ready;
                    }
                    Err(error) => view.load = Load::Failed(error.message()),
                }
                cx.notify();
            });
        }));
    }

    fn can_write(&self, patch: &Value) -> bool {
        self.client.as_ref().is_some_and(|client| client.scopes().holds(server_settings::required_scope(patch)))
    }

    fn save_field(&mut self, field: Field, patch: Value, cx: &mut Context<Self>) {
        if field.local {
            self.save_local(patch, cx);
        } else {
            self.save(patch, cx);
        }
    }

    fn save_local(&mut self, patch: Value, cx: &mut Context<Self>) {
        self.problem = client_settings::update(cx, &patch).err();
        self.local = client_settings::current(cx).values().clone();
        cx.notify();
    }

    fn save(&mut self, patch: Value, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        if !self.can_write(&patch) {
            self.problem = Some(format!("This session cannot change settings. It needs the {} scope.", server_settings::required_scope(&patch)));
            cx.notify();
            return;
        }
        self.problem = None;
        let (tag, payload) = server_settings::update_request(patch);
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                match answer {
                    Ok(settings) => view.settings = settings,
                    Err(error) => view.problem = Some(error.message()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn go(&mut self, route: &'static str, cx: &mut Context<Self>) {
        if route == "threads" && self.providers.is_none() && let Some(store) = self.live.clone() {
            let config = cx.new(|cx| crate::live::server_config::ServerConfig::new(store, cx));
            cx.observe(&config, |_, _, cx| cx.notify()).detach();
            self.providers = Some(config);
        }
        self.route = route;
        self.dropdown = None;
        self.advanced = false;
        self.problem = None;
        self.confirm = None;
        if route == "scheduled-tasks" && self.scheduled.is_none() {
            self.watch_scheduled(cx);
        }
        match route {
            "access" if self.access.is_none() => {
                self.access = self.live.clone().map(|store| cx.new(|cx| {
                    crate::app::connections_panel::ConnectionsPanel::new(store, true, cx)
                }));
            }
            "diagnostics" => self.read_diagnostics(cx),
            "maintenance" => self.watch_cleanup(cx),
            "tools" => self.read_agent_servers(cx),
            _ => {}
        }
        cx.notify();
    }

    fn watch_scheduled(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.scheduled_problem = Some("The server is not connected.".into());
            return;
        };
        let subscription = client.stream("scheduledTasks.subscribe", json!({}));
        self.work.push(cx.spawn(async move |view, cx| {
            loop {
                match subscription.next().await {
                    StreamEvent::Chunk(chunk) => {
                        let alive = view.update(cx, |view, cx| {
                            view.scheduled = Some(scheduled_tasks::parse_listing(&chunk).tasks);
                            view.scheduled_problem = None;
                            cx.notify();
                        });
                        if alive.is_err() {
                            return;
                        }
                    }
                    StreamEvent::End(result) => {
                        let _ = view.update(cx, |view, cx| {
                            if let Err(error) = result {
                                view.scheduled_problem = Some(error.message());
                            }
                            cx.notify();
                        });
                        return;
                    }
                }
            }
        }));
    }

    fn task_call(&mut self, request: (&'static str, Value), cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let call = client.request(request.0, request.1);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.scheduled_problem = answer.err().map(|error| error.message());
                cx.notify();
            });
        }));
    }

    fn thread_call(&mut self, action: Option<ThreadAction>, id: String, cx: &mut Context<Self>) {
        let Some(live) = self.live.clone() else { return };
        let task = live.update(cx, |store, cx| match action {
            Some(action) => store.thread_action(action, id, cx),
            None => store.delete_thread(id, cx),
        });
        self.work.push(cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                view.problem = result.err();
                view.confirm = None;
                cx.notify();
            });
        }));
    }

    fn button(&self, id: impl Into<SharedString>, label: &str, theme: Theme, on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(id.into())
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| on_click(view, window, cx)))
            .child(widgets::button(theme, label, false))
            .into_any_element()
    }

    fn control(&self, field: Field, writable: bool, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let settings = if field.local { &self.local } else { &self.settings };
        let id = field.id;
        let mut controls: Vec<AnyElement> = Vec::new();
        if writable && !field.is_default(settings) {
            controls.push(
                div()
                    .id(SharedString::from(format!("reset-{id}")))
                    .flex()
                    .size(px(28.))
                    .items_center()
                    .justify_center()
                    .rounded(px(METRICS.radius_md))
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgba(theme.accent)))
                    .on_click(cx.listener(move |view, _, _, cx| view.save_field(field, field.reset_patch(), cx)))
                    .child(icon(Icon::RotateCcw, 14., theme.muted_foreground))
                    .into_any_element(),
            );
        }
        match field.kind {
            Kind::Switch(_) => {
                let on = field.on(settings);
                controls.push(
                    div()
                        .id(SharedString::from(format!("switch-{id}")))
                        .cursor_pointer()
                        .when(writable, |element| {
                            element.on_click(cx.listener(move |view, _, _, cx| view.save_field(field, field.patch(json!(!on)), cx)))
                        })
                        .when(!writable, |element| element.opacity(0.5))
                        .child(widgets::switch(theme, on))
                        .into_any_element(),
                );
            }
            Kind::Number { max, .. } => {
                let value = field.number(settings);
                let step = |id: &'static str, label: &'static str, next: u32, enabled: bool, cx: &mut Context<Self>| {
                    div()
                        .id(SharedString::from(format!("{id}-{}", field.id)))
                        .when(enabled && writable, |element| {
                            element.cursor_pointer().on_click(cx.listener(move |view, _, _, cx| view.save_field(field, field.patch(json!(field.clamp(next))), cx)))
                        })
                        .when(!(enabled && writable), |element| element.opacity(0.5))
                        .child(widgets::button(theme, label, false))
                        .into_any_element()
                };
                controls.push(step("less", "\u{2212}", value.saturating_sub(NUMBER_STEP), value > 0, cx));
                controls.push(
                    div()
                        .min_w(px(56.))
                        .flex()
                        .justify_center()
                        .text_size(px(METRICS.text_sm))
                        .text_color(rgba(theme.foreground))
                        .child(value.to_string())
                        .into_any_element(),
                );
                controls.push(step("more", "+", value + NUMBER_STEP, value < max, cx));
            }
            Kind::Flag { .. } | Kind::Choice { .. } => {
                controls.push(self.dropdown(field, settings, writable, theme, cx));
            }
        }
        div().flex().items_center().gap_2().children(controls).into_any_element()
    }

    fn dropdown(&self, field: Field, settings: &Value, writable: bool, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let options = match field.kind {
            Kind::Flag { yes, no, .. } => vec![(no.to_owned(), field.patch(json!(false))), (yes.to_owned(), field.patch(json!(true)))],
            Kind::Choice { options, .. } => options.iter().map(|(v, label, _)| (label.to_string(), field.patch(json!(v)))).collect(),
            _ => unreachable!(),
        };
        self.choice(field.id, options, field.label(settings), field.local, writable, theme, cx)
    }

    fn choice(&self, id: &'static str, options: Vec<(String, Value)>, label: String, local: bool,
        writable: bool, theme: Theme, cx: &Context<Self>) -> AnyElement {
        choice_menu(id, options, label, 160., writable, theme, self.dropdown,
            |view: &mut Self| &mut view.dropdown,
            move |view, patch, cx| {
                if local { view.save_local(patch, cx); } else { view.save(patch, cx); }
            }, cx)
    }

    fn server_page(&self, page: &'static Page, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut sections: Vec<AnyElement> = Vec::new();
        let needs_server = page.sections.iter().any(|section| section.fields.iter().any(|field| !field.local));
        if needs_server {
            match &self.load {
                Load::Loading => return vec![note(theme, "Reading settings\u{2026}")],
                Load::Failed(message) => return vec![note(theme, &format!("Settings are unavailable. {message}"))],
                Load::Ready => {}
            }
        }
        let writable = self.can_write(&json!({}));
        if needs_server && !writable {
            sections.push(note(theme, "Settings are read-only here. This session does not hold the settings:write scope."));
        }
        for section in page.sections {
            let mut rows = Vec::new();
            for field in section.fields {
                if field.id == "skills-in-slash-menu" {
                    rows.push(div().id("advanced-composer").flex().items_center().gap_1()
                        .h(px(40.)).px_4().text_xs().text_color(rgba(theme.muted_foreground))
                        .cursor_pointer().hover(|s| s.bg(rgba(theme.accent)))
                        .child(icon(if self.advanced { Icon::ChevronDown } else { Icon::ChevronRight }, 14., theme.icon_muted))
                        .child("Advanced").on_click(cx.listener(|view, _, _, cx| {
                            view.advanced = !view.advanced;
                            cx.notify();
                        })).into_any_element());
                    if !self.advanced { continue; }
                }
                let values = if field.local { &self.local } else { &self.settings };
                rows.push(widgets::settings_row(theme, &field.title(), &field.description(values),
                    self.control(*field, writable || field.local, theme, cx)));
            }
            sections.push(widgets::settings_section(theme, section.title, rows).into_any_element());
        }
        sections
    }

    fn archived_page(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(live) = self.live.clone() else {
            return vec![note(theme, "Archived threads are available when connected to a server.")];
        };
        let now = time::now_ms();
        let rows: Vec<(String, String, String, String)> = {
            let store = live.read(cx);
            store
                .shell
                .archived_threads()
                .iter()
                .map(|thread| {
                    let project = store.shell.project(&thread.project_id).map_or_else(String::new, |project| project.title.clone());
                    let archived = time::relative_label(thread.archived_at.as_deref().unwrap_or(&thread.created_at), now);
                    let created = time::relative_label(&thread.created_at, now);
                    (thread.id.clone(), thread.title.clone(), project, format!("Archived {archived} \u{b7} Created {created}"))
                })
                .collect()
        };
        if rows.is_empty() {
            return vec![
                widgets::empty_hero(theme, "No archived threads", "Archived threads will appear here.", Vec::new()).into_any_element(),
            ];
        }
        let mut groups: Vec<(String, Vec<AnyElement>)> = Vec::new();
        for (id, title, project, description) in rows {
            let confirming = self.confirm.as_deref() == Some(id.as_str());
            let unarchive_id = id.clone();
            let delete_id = id.clone();
            let controls = div()
                .flex()
                .gap_2()
                .child(self.button(SharedString::from(format!("unarchive-{id}")), "Unarchive", theme, move |view, _, cx| view.thread_call(Some(ThreadAction::Unarchive), unarchive_id.clone(), cx), cx))
                .child(self.button(
                    SharedString::from(format!("delete-{id}")),
                    if confirming { "Confirm delete" } else { "Delete" },
                    theme,
                    move |view, _, cx| {
                        if view.confirm.as_deref() == Some(delete_id.as_str()) {
                            view.thread_call(None, delete_id.clone(), cx);
                        } else {
                            view.confirm = Some(delete_id.clone());
                            cx.notify();
                        }
                    },
                    cx,
                ));
            let row = widgets::settings_row(theme, &title, &description, controls);
            match groups.iter_mut().find(|(name, _)| *name == project) {
                Some((_, rows)) => rows.push(row),
                None => groups.push((project, vec![row])),
            }
        }
        groups
            .into_iter()
            .map(|(project, rows)| widgets::settings_section(theme, if project.is_empty() { "Archived threads" } else { &project }, rows).into_any_element())
            .collect()
    }

    fn scheduled_page(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(tasks) = self.scheduled.clone() else {
            let text = self.scheduled_problem.clone().unwrap_or_else(|| "Reading scheduled tasks\u{2026}".into());
            return vec![note(theme, &text)];
        };
        let now = time::now_ms();
        let mut sections: Vec<AnyElement> = Vec::new();
        if let Some(problem) = &self.scheduled_problem {
            sections.push(note(theme, problem));
        }
        let new_task = widgets::settings_row(
            theme,
            "New task",
            "Run a prompt on an interval, at a fixed time, once, or when a webhook is called.",
            self.button("new-task", "New task", theme, |view, _, cx| view.open_task_form(None, cx), cx),
        );
        sections.push(widgets::settings_section(theme, "Create", vec![new_task]).into_any_element());
        if tasks.is_empty() {
            sections.push(widgets::empty_hero(theme, "No scheduled tasks", "Scheduled tasks run a prompt on a schedule or from a webhook.", Vec::new()).into_any_element());
            return sections;
        }
        let rows = tasks
            .into_iter()
            .map(|task| {
                let enabled = task.enabled;
                let blocked = task.blocked_by_policy.is_some();
                let toggle_id = task.id.clone();
                let run_id = task.id.clone();
                let delete_id = task.id.clone();
                let raw = task.raw.clone();
                let confirming = self.confirm.as_deref() == Some(task.id.as_str());
                let mut description = task.summary(now);
                if let Some(reason) = &task.blocked_by_policy {
                    description = format!("{description} \u{b7} {reason}");
                }
                if let Some(error) = task.last_run_error.as_ref().filter(|_| task.last_run_status == "failed") {
                    description = format!("{description} \u{b7} {error}");
                }
                let controls = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.button(SharedString::from(format!("edit-{}", task.id)), "Edit", theme, move |view, _, cx| view.open_task_form(Some(raw.clone()), cx), cx))
                    .child(self.button(SharedString::from(format!("run-{}", task.id)), "Run now", theme, move |view, _, cx| view.task_call(scheduled_tasks::run_now_request(&run_id), cx), cx))
                    .child(self.button(
                        SharedString::from(format!("remove-{}", task.id)),
                        if confirming { "Confirm delete" } else { "Delete" },
                        theme,
                        move |view, _, cx| {
                            if view.confirm.as_deref() == Some(delete_id.as_str()) {
                                view.confirm = None;
                                view.task_call(scheduled_tasks::delete_request(&delete_id), cx);
                            } else {
                                view.confirm = Some(delete_id.clone());
                                cx.notify();
                            }
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .id(SharedString::from(format!("enable-{}", task.id)))
                            .cursor_pointer()
                            .when(blocked, |element| element.opacity(0.5))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if !blocked {
                                    view.task_call(scheduled_tasks::set_enabled_request(&toggle_id, !enabled), cx);
                                }
                            }))
                            .child(widgets::switch(theme, enabled)),
                    );
                widgets::settings_row(theme, &task.title, &description, controls)
            })
            .collect();
        sections.push(widgets::settings_section(theme, "Scheduled tasks", rows).into_any_element());
        sections
    }

    fn about_page(&self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let version = widgets::settings_row(
            theme,
            &server_settings::row("app-version").map_or("Version".to_owned(), |row| row.title.clone()),
            &format!("{}. {}", env!("CARGO_PKG_VERSION"), server_settings::row("app-version").and_then(|row| row.description.clone()).unwrap_or_default()),
            div(),
        );
        let policy = widgets::settings_row(
            theme,
            &server_settings::row("privacy-policy").map_or("Privacy policy".to_owned(), |row| row.title.clone()),
            "How we handle your data.",
            self.button("privacy-policy", "View policy", theme, |_, _, cx| cx.open_url(PRIVACY_POLICY_URL), cx),
        );
        vec![
            widgets::settings_section(theme, "App", vec![version]).into_any_element(),
            widgets::settings_section(theme, "Legal", vec![policy]).into_any_element(),
        ]
    }
}

fn note(theme: Theme, text: &str) -> AnyElement {
    div()
        .px_4()
        .py_2()
        .rounded(px(METRICS.radius_lg))
        .bg(rgba(theme.warning_surface))
        .text_size(px(METRICS.text_xs))
        .text_color(rgba(theme.warning_foreground))
        .child(text.to_owned())
        .into_any_element()
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let mut sections = match self.route {
            "access" => match &self.access {
                Some(panel) => return panel.clone().into_any_element(),
                None => vec![note(theme, "Connect to a server to manage clients and pairing links.")],
            },
            "snap-shot" => vec![widgets::settings_section(theme, "SnapShots", vec![
                widgets::settings_row(theme, "SnapShots",
                    "Capture a window and attach it to your current draft.",
                    div().opacity(0.5).child(widgets::switch(theme, false))),
                note(theme, "Window capture is unavailable in this native build."),
            ]).into_any_element()],
            "archived" => self.archived_page(theme, cx),
            "scheduled-tasks" if self.form.is_some() => self.task_form_page(theme, cx),
            "scheduled-tasks" => self.scheduled_page(theme, cx),
            "about" => self.about_page(theme, cx),
            "diagnostics" => self.diagnostics_page(theme, cx),
            "projects" => self.projects_page(theme, cx),
            "tools" => self.tools_page(theme, cx),
            "secrets" => self.secrets_page(theme, cx),
            route => match server_settings::page(route) {
                Some(page) => {
                    let mut sections = self.server_page(page, theme, cx);
                    if route == "maintenance" && matches!(self.load, Load::Ready) {
                        sections.extend(self.storage_sections(theme, cx));
                    }
                    if route == "voice" && matches!(self.load, Load::Ready) {
                        sections.push(self.cloud_speech_section(theme));
                    }
                    sections
                }
                None => Vec::new(),
            },
        };
        if self.route == "threads" && matches!(self.load, Load::Ready) {
            let mut defaults = self.thread_defaults(theme, cx);
            defaults.append(&mut sections);
            sections = defaults;
        }
        if matches!(self.route, "chat" | "diffs" | "threads" | "voice" | "labs" | "browser") {
            sections.insert(0, widgets::device_scope(theme));
        }
        if let Some(problem) = &self.problem {
            sections.insert(0, note(theme, problem));
        }
        widgets::settings_page(theme, sections).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_nav_entry_has_a_page() {
        for (route, _) in NAV {
            assert_eq!(ROUTES.iter().filter(|entry| entry.1 == route).count(), 1);
            let known = matches!(route, "access" | "snap-shot" | "archived" | "scheduled-tasks" | "about" | "diagnostics" | "projects" | "tools" | "secrets") || server_settings::page(route).is_some();
            assert!(known, "{route} has no page");
        }
    }

    #[test]
    fn nav_titles_match_the_catalog() {
        let catalog_title = |id: &str| server_settings::row(id).map(|row| row.title.clone());
        assert_eq!(catalog_title("archive").as_deref(), Some("Archived threads"));
        for (route, title) in NAV {
            if let Some(page) = server_settings::page(route) {
                assert_eq!(page.title, title);
            }
        }
    }

    #[test]
    fn about_rows_come_from_the_catalog() {
        assert_eq!(server_settings::row("app-version").unwrap().title, "Version");
        assert_eq!(server_settings::row("privacy-policy").unwrap().title, "Privacy policy");
    }
}
