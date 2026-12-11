//! The New task and Edit task form, and the webhook deliveries under it.
//!
//! Fields are the composer's single-line editor; logic is
//! `logic/scheduled_task_editor.rs`.
//!
//! Gaps: a once schedule is typed as an ISO time with an offset, not picked;
//! webhook filters are kept as stored but not edited; the model, thread and
//! workspace of a task are kept as stored (new tasks use the defaults new
//! threads get).

use gpui::{AnyElement, ClipboardItem, Context, Entity, IntoElement, SharedString, Subscription, div, prelude::*, px, rgba};
use serde_json::Value;

use super::{View, note};
use crate::{
    app::{
        chat::time,
        logic::scheduled_task_editor::{self as editor, Delivery, Draft, FIELDS, Mode},
        theme::{METRICS, Theme},
        widgets,
    },
    composer::{Composer, SendRequested},
};

pub(super) struct TaskForm {
    draft: Draft,
    inputs: Vec<(&'static str, Entity<Composer>)>,
    problem: Option<String>,
    saving: bool,
    deliveries: Option<Result<Vec<Delivery>, String>>,
    raw: Option<Value>,
    _subscriptions: Vec<Subscription>,
}

fn placeholder(name: &str) -> &'static str {
    match name {
        "title" => "Title",
        "prompt" => "What should the agent do?",
        "interval" => "Minutes",
        "time" => "HH:MM",
        "run-at" => "2026-03-12T09:30:00Z",
        "max-age" => "Minutes, blank to run all",
        "replay-key" => "{{body.id}}",
        "coalesce-key" => "{{body.id}}",
        "coalesce-window" => "Seconds, 10 to 3600",
        "signature-secret" => "Signing secret",
        "signature-header" => "x-hub-signature-256",
        _ => "sha256=",
    }
}

impl TaskForm {
    fn new(draft: Draft, raw: Option<Value>, cx: &mut Context<View>) -> Self {
        let mut inputs = Vec::new();
        let mut subscriptions = Vec::new();
        for name in FIELDS {
            let input = cx.new(|cx| {
                if name == "prompt" { Composer::multiline(placeholder(name), cx) } else { Composer::with_placeholder(placeholder(name), true, cx) }
            });
            let text = draft.texts.get(name).to_owned();
            if !text.is_empty() {
                input.update(cx, |field, cx| field.set_draft(&text, cx));
            }
            subscriptions.push(cx.subscribe(&input, |view, _, _: &SendRequested, cx| view.save_task(cx)));
            inputs.push((name, input));
        }
        Self { draft, inputs, problem: None, saving: false, deliveries: None, raw, _subscriptions: subscriptions }
    }

    fn input(&self, name: &str) -> Entity<Composer> {
        self.inputs.iter().find(|(field, _)| *field == name).map(|(_, input)| input.clone()).expect("every field has an input")
    }

    fn sync(&mut self, cx: &mut Context<View>) {
        for (name, input) in &self.inputs {
            let text = input.read(cx).draft().to_owned();
            self.draft.texts.set(name, text);
        }
    }
}

impl View {
    pub(super) fn open_task_form(&mut self, raw: Option<Value>, cx: &mut Context<Self>) {
        match raw {
            Some(raw) => {
                let draft = Draft::from_task(&raw);
                let id = draft.editing.clone();
                let webhook = draft.mode == Mode::Webhook;
                self.form = Some(TaskForm::new(draft, Some(raw), cx));
                if let (true, Some(id)) = (webhook, id) {
                    self.read_deliveries(id, cx);
                }
                cx.notify();
            }
            None => {
                let Some(live) = self.live.clone() else { return };
                let project = {
                    let store = live.read(cx);
                    store.shell.projects().iter().find(|project| project.archived_at.is_none()).map(|project| project.id.clone())
                };
                let Some(project) = project else {
                    self.scheduled_problem = Some("Add a project before creating a task.".into());
                    cx.notify();
                    return;
                };
                let Some(actions) = live.read(cx).actions() else { return };
                self.work.push(cx.spawn(async move |view, cx| {
                    let defaults = actions.thread_defaults(None).await;
                    let _ = view.update(cx, |view, cx| {
                        match defaults {
                            Ok(defaults) => {
                                let draft = Draft::new_task(&project, defaults.model_selection, &defaults.runtime_mode, &defaults.interaction_mode);
                                view.form = Some(TaskForm::new(draft, None, cx));
                            }
                            Err(message) => view.scheduled_problem = Some(message),
                        }
                        cx.notify();
                    });
                }));
            }
        }
    }

    fn read_deliveries(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let (tag, payload) = editor::deliveries_request(&id);
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                if let Some(form) = &mut view.form {
                    form.deliveries = Some(answer.map(|reply| editor::parse_deliveries(&reply)).map_err(|error| error.message()));
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn save_task(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let Some(form) = &mut self.form else { return };
        if form.saving {
            return;
        }
        form.sync(cx);
        let input = match form.draft.upsert() {
            Ok(input) => input,
            Err((title, description)) => {
                form.problem = Some(format!("{title}. {description}"));
                cx.notify();
                return;
            }
        };
        if !client.scopes().holds("orchestration:operate") {
            form.problem = Some("This session cannot save tasks. It needs the orchestration:operate scope.".into());
            cx.notify();
            return;
        }
        form.saving = true;
        form.problem = None;
        let (tag, payload) = editor::upsert_request(input);
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                match answer {
                    Ok(_) => view.form = None,
                    Err(error) => {
                        if let Some(form) = &mut view.form {
                            form.saving = false;
                            form.problem = Some(format!("Could not save scheduled task. {}", error.message()));
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn rotate_token(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let (tag, payload) = editor::rotate_token_request(&id);
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                if let Some(form) = &mut view.form {
                    form.problem = answer.err().map(|error| format!("Could not rotate the webhook token. {}", error.message()));
                    if form.problem.is_none() {
                        form.raw = None;
                    }
                }
                cx.notify();
            });
        }));
    }

    fn pick(&self, id: impl Into<SharedString>, label: &str, active: bool, theme: Theme, on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(id.into())
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| on_click(view, cx)))
            .child(widgets::button(theme, label, active))
            .into_any_element()
    }

    pub(super) fn task_form_page(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(form) = self.form.as_mut() else { return Vec::new() };
        form.sync(cx);
        let draft = form.draft.clone();
        let problem = form.problem.clone();
        let saving = form.saving;
        let deliveries = form.deliveries.clone();
        let webhook = form.raw.as_ref().and_then(|raw| raw.get("webhook")).cloned();
        let inputs: Vec<(&'static str, Entity<Composer>)> = form.inputs.clone();
        let field = |name: &str| -> AnyElement {
            let input = inputs.iter().find(|(field, _)| *field == name).map(|(_, input)| input.clone()).expect("input");
            div().w(px(280.)).child(input).into_any_element()
        };
        let projects: Vec<(String, String)> = self
            .live
            .as_ref()
            .map(|live| live.read(cx).shell.projects().iter().filter(|project| project.archived_at.is_none()).map(|project| (project.id.clone(), project.title.clone())).collect())
            .unwrap_or_default();
        let mut sections: Vec<AnyElement> = Vec::new();
        if let Some(problem) = problem {
            sections.push(note(theme, &problem));
        }

        let project_buttons = projects.into_iter().map(|(id, title)| {
            let active = id == draft.project_id;
            self.pick(SharedString::from(format!("task-project-{id}")), &title, active, theme, move |view, cx| view.edit_draft(cx, |draft| draft.project_id = id.clone()), cx)
        });
        let enabled = draft.enabled;
        let details = vec![
            widgets::settings_row(theme, "Title", "", field("title")),
            widgets::settings_row(theme, "Prompt", "Webhook prompts can use {{body.path}}, {{headers.name}}, {{query.name}} and {{request}}.", field("prompt")),
            widgets::settings_row(theme, "Project", "Where the task runs.", div().flex().flex_wrap().gap_2().children(project_buttons)),
            widgets::settings_row(
                theme,
                "Enabled",
                "",
                div()
                    .id("task-enabled")
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| view.edit_draft(cx, |draft| draft.enabled = !enabled)))
                    .child(widgets::switch(theme, enabled)),
            ),
        ];
        sections.push(widgets::settings_section(theme, if draft.editing.is_some() { "Edit task" } else { "New task" }, details).into_any_element());

        let mode_buttons: Vec<AnyElement> = Mode::ALL
            .iter()
            .map(|mode| {
                let mode = *mode;
                self.pick(SharedString::from(format!("task-mode-{}", mode.label())), mode.label(), draft.mode == mode, theme, move |view, cx| view.edit_draft(cx, |draft| draft.mode = mode), cx)
            })
            .collect();
        let mut schedule = vec![widgets::settings_row(
            theme,
            "Schedule",
            "Run on an interval, at a fixed time, once at a set date, or when a webhook is called.",
            div().flex().flex_wrap().gap_2().children(mode_buttons),
        )];
        match draft.mode {
            Mode::Interval => schedule.push(widgets::settings_row(theme, "Every", "Minutes between runs, at least one.", field("interval"))),
            Mode::FixedTime => {
                schedule.push(widgets::settings_row(theme, "Time", "Local time as HH:MM, such as 09:30.", field("time")));
                let days: Vec<AnyElement> = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
                    .iter()
                    .enumerate()
                    .map(|(index, label)| {
                        self.pick(SharedString::from(format!("task-day-{index}")), label, draft.weekdays[index], theme, move |view, cx| view.edit_draft(cx, |draft| draft.weekdays[index] = !draft.weekdays[index]), cx)
                    })
                    .collect();
                schedule.push(widgets::settings_row(theme, "Days", "Leave all off for every day.", div().flex().flex_wrap().gap_2().children(days)));
            }
            Mode::Once => schedule.push(widgets::settings_row(theme, "Run at", "A date and time with an offset, such as 2026-03-12T09:30:00Z.", field("run-at"))),
            Mode::Webhook => {
                if let Some(webhook) = &webhook {
                    let address = webhook.get("url").and_then(Value::as_str).or_else(|| webhook.get("path").and_then(Value::as_str)).unwrap_or("").to_owned();
                    let copy_address = address.clone();
                    let id = draft.editing.clone().unwrap_or_default();
                    let controls = div()
                        .flex()
                        .gap_2()
                        .child(self.button("copy-webhook-url", "Copy", theme, move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy_address.clone())), cx))
                        .child(self.button("rotate-webhook-token", "Rotate token", theme, move |view, _, cx| view.rotate_token(id.clone(), cx), cx));
                    schedule.push(widgets::settings_row(theme, "Webhook URL", &address, controls));
                }
                schedule.push(widgets::settings_row(theme, "Oldest request", "Skip requests held offline over this many minutes. Blank runs all.", field("max-age")));
                schedule.push(widgets::settings_row(theme, "Duplicate request key", "Requests with the same key run once.", field("replay-key")));
                schedule.push(widgets::settings_row(theme, "Coalesce key", "Requests with the same key within the window run together.", field("coalesce-key")));
                schedule.push(widgets::settings_row(theme, "Coalesce window", "Seconds, default 120.", field("coalesce-window")));
                let signed = draft.signature;
                schedule.push(widgets::settings_row(
                    theme,
                    "Check signature",
                    "HMAC-SHA256 check on the raw body.",
                    div().id("task-signature").cursor_pointer().on_click(cx.listener(move |view, _, _, cx| view.edit_draft(cx, |draft| draft.signature = !signed))).child(widgets::switch(theme, signed)),
                ));
                if signed {
                    let encodings: Vec<AnyElement> = ["hex", "base64"]
                        .iter()
                        .map(|encoding| {
                            let encoding: &'static str = encoding;
                            self.pick(SharedString::from(format!("task-encoding-{encoding}")), encoding, draft.signature_encoding == encoding, theme, move |view, cx| view.edit_draft(cx, |draft| draft.signature_encoding = encoding), cx)
                        })
                        .collect();
                    schedule.push(widgets::settings_row(theme, "Signature header", "Header with the signature.", field("signature-header")));
                    schedule.push(widgets::settings_row(theme, "Encoding", "", div().flex().gap_2().children(encodings)));
                    schedule.push(widgets::settings_row(theme, "Prefix", "Text before the digest. Empty for none.", field("signature-prefix")));
                    schedule.push(widgets::settings_row(theme, "Secret", "Leave blank to keep the stored secret.", field("signature-secret")));
                }
            }
        }
        sections.push(widgets::settings_section(theme, "Schedule", schedule).into_any_element());

        if draft.mode == Mode::Webhook && draft.editing.is_some() {
            let now = time::now_ms();
            let rows: Vec<AnyElement> = match deliveries {
                None => vec![widgets::settings_row(theme, "Loading deliveries\u{2026}", "", div())],
                Some(Err(message)) => vec![widgets::settings_row(theme, "Could not load deliveries", &message, div())],
                Some(Ok(list)) if list.is_empty() => vec![widgets::settings_row(theme, "No deliveries yet", "Requests to the webhook appear here.", div())],
                Some(Ok(list)) => list
                    .iter()
                    .map(|delivery| {
                        let mut description = format!("{} \u{b7} {} \u{b7} {} bytes", time::relative_label(&delivery.received_at, now), delivery.method, delivery.body_bytes);
                        if let Some(error) = &delivery.error {
                            description = format!("{description} \u{b7} {error}");
                        }
                        widgets::settings_row(theme, &delivery.label, &description, div())
                    })
                    .collect(),
            };
            sections.push(widgets::settings_section(theme, "Recent deliveries", rows).into_any_element());
        }

        let actions = div()
            .flex()
            .gap_2()
            .child(self.button("save-task", if saving { "Saving\u{2026}" } else { "Save" }, theme, |view, _, cx| view.save_task(cx), cx))
            .child(self.button("cancel-task", "Cancel", theme, |view, _, cx| {
                view.form = None;
                cx.notify();
            }, cx));
        sections.push(div().px_4().text_size(px(METRICS.text_sm)).text_color(rgba(theme.foreground)).child(actions).into_any_element());
        sections
    }

    fn edit_draft(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Draft)) {
        if let Some(form) = &mut self.form {
            form.sync(cx);
            change(&mut form.draft);
        }
        cx.notify();
    }
}
