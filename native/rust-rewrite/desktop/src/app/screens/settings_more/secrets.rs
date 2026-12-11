//! The Secrets page: the environment's secret providers, added, edited and
//! removed through `server.updateSettings`.
//!
//! The Voice page's cloud transcription keys and OpenRouter model list also
//! live here, over the server's `/api/voice/cloud` routes.
//!
//! Gaps: only 1Password providers can be added; the account is typed rather
//! than picked from `op account list`. The key field is not masked, secret
//! provider references cannot be chosen for a speech key, and OpenRouter's
//! browser sign-in is not offered.

use std::collections::HashSet;

use gpui::{AnyElement, Context, Entity, IntoElement, SharedString, Subscription, div, prelude::*, px};
use serde_json::json;

use super::{Load, View, note};
use crate::{
    app::{
        client_settings,
        logic::{
            cloud_speech::{self, Model},
            secrets::{self, Issues, Kind},
        },
        theme::{METRICS, Theme},
        widgets,
    },
    composer::{Composer, SendRequested},
};

#[derive(Default)]
pub(super) struct Secrets {
    revealed: HashSet<String>,
    form: Option<ProviderForm>,
    cloud: Option<CloudForm>,
    cloud_busy: bool,
    models: Option<Vec<Model>>,
    models_reading: bool,
    model_search: Option<Entity<Composer>>,
}

struct CloudForm {
    provider: &'static str,
    key: Entity<Composer>,
    issue: Option<String>,
    _subscription: Subscription,
}

struct ProviderForm {
    editing: Option<String>,
    name: Entity<Composer>,
    account: Entity<Composer>,
    issues: Issues,
    _subscriptions: Vec<Subscription>,
}

const PROVIDER_SCOPE: &str = "providers:manage";

impl View {
    fn open_provider_form(&mut self, editing: Option<(String, String, String)>, cx: &mut Context<Self>) {
        let name = cx.new(|cx| Composer::with_placeholder("1Password", true, cx));
        let account = cx.new(|cx| Composer::with_placeholder("my.1password.com", true, cx));
        let id = editing.as_ref().map(|(id, _, _)| id.clone());
        if let Some((_, label, account_value)) = &editing {
            name.update(cx, |field, cx| field.set_draft(label, cx));
            account.update(cx, |field, cx| field.set_draft(account_value, cx));
        }
        let subscriptions = vec![
            cx.subscribe(&name, |view, _, _: &SendRequested, cx| view.submit_provider_form(cx)),
            cx.subscribe(&account, |view, _, _: &SendRequested, cx| view.submit_provider_form(cx)),
        ];
        self.secrets.form = Some(ProviderForm { editing: id, name, account, issues: Issues::default(), _subscriptions: subscriptions });
        cx.notify();
    }

    fn submit_provider_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.secrets.form else { return };
        let existing: Vec<String> = secrets::providers(&self.settings).into_iter().map(|provider| provider.id).collect();
        let draft = (form.name.read(cx).draft().to_owned(), form.account.read(cx).draft().to_owned());
        match secrets::entry_from_draft(&draft.0, &draft.1, &existing, form.editing.as_deref()) {
            Ok((id, entry)) => {
                self.secrets.form = None;
                self.save(secrets::save_patch(&id, entry), cx);
            }
            Err(issues) => {
                if let Some(form) = &mut self.secrets.form {
                    form.issues = issues;
                }
                cx.notify();
            }
        }
    }

    fn open_cloud_form(&mut self, provider: &'static str, cx: &mut Context<Self>) {
        let key = cx.new(|cx| Composer::with_placeholder("Enter API key", true, cx));
        let subscription = cx.subscribe(&key, |view, _, _: &SendRequested, cx| view.submit_cloud_key(cx));
        self.secrets.cloud = Some(CloudForm { provider, key, issue: None, _subscription: subscription });
        cx.notify();
    }

    fn submit_cloud_key(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.secrets.cloud else { return };
        let provider = form.provider;
        match cloud_speech::api_key(form.key.read(cx).draft()) {
            Ok(key) => self.send_cloud_key(provider, Some(key), cx),
            Err(issue) => {
                if let Some(form) = &mut self.secrets.cloud {
                    form.issue = Some(issue.to_owned());
                }
                cx.notify();
            }
        }
    }

    fn send_cloud_key(&mut self, provider: &'static str, key: Option<String>, cx: &mut Context<Self>) {
        let Some((origin, bearer)) = self.live.as_ref().and_then(|live| {
            let store = live.read(cx);
            Some((store.origin.clone(), store.bearer()?))
        }) else {
            self.problem = Some("The server is not connected.".into());
            cx.notify();
            return;
        };
        if self.secrets.cloud_busy {
            return;
        }
        self.secrets.cloud_busy = true;
        self.problem = None;
        let task = cx.background_executor().spawn(async move { cloud_speech::send_key(&origin, &bearer, provider, key.as_deref()) });
        self.work.push(cx.spawn(async move |view, cx| {
            let outcome = task.await;
            let _ = view.update(cx, |view, cx| {
                view.secrets.cloud_busy = false;
                match outcome {
                    Ok(()) => {
                        view.secrets.cloud = None;
                        view.read_settings(cx);
                        if provider == "openrouter" {
                            view.secrets.models = None;
                            view.read_cloud_models(cx);
                        }
                    }
                    Err(message) => match &mut view.secrets.cloud {
                        Some(form) => form.issue = Some(message),
                        None => view.problem = Some(message),
                    },
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn read_cloud_models(&mut self, cx: &mut Context<Self>) {
        if self.secrets.models_reading || self.secrets.models.is_some() {
            return;
        }
        if secrets::cloud_credential_state(&self.settings, "openrouter") == "No key saved" {
            return;
        }
        let Some((origin, bearer)) = self.live.as_ref().and_then(|live| {
            let store = live.read(cx);
            Some((store.origin.clone(), store.bearer()?))
        }) else {
            return;
        };
        self.secrets.models_reading = true;
        let task = cx.background_executor().spawn(async move { cloud_speech::fetch_models(&origin, &bearer) });
        self.work.push(cx.spawn(async move |view, cx| {
            let outcome = task.await;
            let _ = view.update(cx, |view, cx| {
                view.secrets.models_reading = false;
                match outcome {
                    Ok(models) => view.secrets.models = Some(models),
                    Err(message) => view.problem = Some(message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn choose_model(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Err(message) = client_settings::update(cx, &json!({ "openRouterSpeechModel": id })) {
            self.problem = Some(message);
        }
        self.local = client_settings::current(cx).values().clone();
        cx.notify();
    }

    /// The Voice page's provider keys, and the OpenRouter model once its key is saved.
    pub(super) fn cloud_speech_section(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let writable = self.client.as_ref().is_some_and(|client| client.scopes().holds("settings:write"));
        let mut rows: Vec<AnyElement> = Vec::new();
        for (provider, label) in secrets::CLOUD_SPEECH {
            let state = secrets::cloud_credential_state(&self.settings, provider);
            let saved = state != "No key saved";
            let editing = self.secrets.cloud.as_ref().is_some_and(|form| form.provider == provider);
            let mut controls = div().flex().items_center().gap_1();
            if writable && !editing && state != "Reads from a secret provider" {
                controls = controls.child(self.button(
                    SharedString::from(format!("cloud-key-{provider}")),
                    if saved { "Replace key" } else { "Add key" },
                    theme,
                    move |view, _, cx| view.open_cloud_form(provider, cx),
                    cx,
                ));
            }
            if writable && saved && !editing {
                controls = controls.child(self.button(
                    SharedString::from(format!("cloud-key-remove-{provider}")),
                    "Remove key",
                    theme,
                    move |view, _, cx| view.send_cloud_key(provider, None, cx),
                    cx,
                ));
            }
            rows.push(widgets::settings_row(theme, label, state, controls));
            if let Some(form) = self.secrets.cloud.as_ref().filter(|form| form.provider == provider) {
                let key = form.key.clone();
                let description = form.issue.clone().unwrap_or_else(|| format!("Stored on the server. Anyone with dictation access can use this {label} key."));
                let busy = self.secrets.cloud_busy;
                rows.push(widgets::settings_row(
                    theme,
                    "API key",
                    &description,
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(260.)).child(key))
                        .child(self.button("cloud-key-save", if busy { "Saving\u{2026}" } else { "Save" }, theme, |view, _, cx| view.submit_cloud_key(cx), cx))
                        .child(self.button("cloud-key-cancel", "Cancel", theme, |view, _, cx| {
                            view.secrets.cloud = None;
                            cx.notify();
                        }, cx)),
                ));
            }
        }
        let mut sections = vec![widgets::settings_section(theme, "Cloud transcription", rows).into_any_element()];
        if let Some(section) = self.openrouter_model_section(theme, cx) {
            sections.push(section);
        }
        sections
    }

    fn openrouter_model_section(&mut self, theme: Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if secrets::cloud_credential_state(&self.settings, "openrouter") == "No key saved" {
            return None;
        }
        self.read_cloud_models(cx);
        let chosen = self.local.get("openRouterSpeechModel").and_then(|value| value.as_str()).unwrap_or(cloud_speech::DEFAULT_OPENROUTER_MODEL).to_owned();
        let search = self.secrets.model_search.get_or_insert_with(|| {
            let input = cx.new(|cx| Composer::with_placeholder("Search transcription models", true, cx));
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input
        });
        let query = search.read(cx).draft().to_owned();
        let search = search.clone();
        let Some(models) = self.secrets.models.clone() else {
            let text = if self.secrets.models_reading { "Loading transcription models\u{2026}" } else { "Transcription models could not be loaded." };
            return Some(widgets::settings_section(theme, "OpenRouter model", vec![widgets::settings_row(theme, text, &chosen, div())]).into_any_element());
        };
        let delisted = !models.iter().any(|model| model.id == chosen);
        let mut rows = vec![widgets::settings_row(
            theme,
            "OpenRouter model",
            &if delisted { format!("OpenRouter no longer lists {chosen}. Dictation stays off until you choose another model.") } else { chosen.clone() },
            div().w(px(260.)).child(search),
        )];
        let matches = cloud_speech::search(&models, &query);
        if matches.is_empty() {
            rows.push(widgets::settings_row(theme, "No transcription model matches.", "", div()));
        }
        for model in matches.into_iter().take(12) {
            let id = model.id.clone();
            let selected = model.id == chosen;
            rows.push(
                div()
                    .id(SharedString::from(format!("cloud-model-{id}")))
                    .cursor_pointer()
                    .hover(move |style| style.bg(gpui::rgba(theme.accent)))
                    .on_click(cx.listener(move |view, _, _, cx| view.choose_model(&id, cx)))
                    .child(widgets::settings_row(
                        theme,
                        &model.name,
                        &model.id,
                        div().text_size(px(METRICS.text_xs)).child(if selected { "Selected" } else { "" }),
                    ))
                    .into_any_element(),
            );
        }
        Some(widgets::settings_section(theme, "OpenRouter model", rows).into_any_element())
    }

    pub(super) fn secrets_page(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match &self.load {
            Load::Loading => return vec![note(theme, "Reading settings\u{2026}")],
            Load::Failed(message) => return vec![note(theme, &format!("Settings are unavailable. {message}"))],
            Load::Ready => {}
        }
        let writable = self.client.as_ref().is_some_and(|client| client.scopes().holds(PROVIDER_SCOPE) && client.scopes().holds("settings:write"));
        let mut sections: Vec<AnyElement> = Vec::new();
        if !writable {
            sections.push(note(theme, "Secret providers can be changed with the settings:write and providers:manage scopes."));
        }
        let listed = secrets::providers(&self.settings);
        let mut rows: Vec<AnyElement> = if listed.is_empty() {
            vec![widgets::settings_row(theme, "No secret providers configured.", "Add a 1Password account, then pick it as the source of a provider variable.", div())]
        } else {
            listed
                .iter()
                .map(|provider| {
                    let id = provider.id.clone();
                    let (description, edit_fields) = match &provider.kind {
                        Kind::OnePassword { account } => {
                            let shown = if self.secrets.revealed.contains(&id) { account.clone() } else { secrets::redacted_placeholder(account) };
                            (format!("1Password \u{b7} {shown}"), Some((id.clone(), provider.label.clone(), account.clone())))
                        }
                        Kind::Unsupported(kind) => (secrets::unsupported_note(kind), None),
                    };
                    let uses = secrets::uses(&self.settings, &id);
                    let confirming = self.confirm.as_deref() == Some(id.as_str());
                    let mut controls = div().flex().items_center().gap_1();
                    if let Some(account) = &edit_fields {
                        let reveal_id = id.clone();
                        let revealing = self.secrets.revealed.contains(&id);
                        controls = controls.child(self.button(
                            SharedString::from(format!("reveal-secret-{id}")),
                            if revealing { "Hide account" } else { "Show account" },
                            theme,
                            move |view, _, cx| {
                                if !view.secrets.revealed.remove(&reveal_id) {
                                    view.secrets.revealed.insert(reveal_id.clone());
                                }
                                cx.notify();
                            },
                            cx,
                        ));
                        if writable {
                            let account = account.clone();
                            controls = controls.child(self.button(
                                SharedString::from(format!("edit-secret-{id}")),
                                "Edit",
                                theme,
                                move |view, _, cx| view.open_provider_form(Some(account.clone()), cx),
                                cx,
                            ));
                        }
                    }
                    if writable {
                        let remove = id.clone();
                        controls = controls.child(self.button(
                            SharedString::from(format!("remove-secret-{id}")),
                            if confirming { "Remove provider" } else { "Remove" },
                            theme,
                            move |view, _, cx| {
                                if view.confirm.as_deref() == Some(remove.as_str()) {
                                    view.confirm = None;
                                    view.save(secrets::remove_patch(&remove), cx);
                                } else {
                                    view.confirm = Some(remove.clone());
                                    cx.notify();
                                }
                            },
                            cx,
                        ));
                    }
                    let mut description = description;
                    if confirming {
                        description = format!("{description}. {}", secrets::removal_description(&provider.label, &uses));
                        if !uses.is_empty() {
                            description = format!("{description} {}", uses.join(", "));
                        }
                    }
                    widgets::settings_row(theme, &provider.label, &description, controls).into_any_element()
                })
                .collect()
        };
        match &self.secrets.form {
            None if writable => rows.push(widgets::settings_row(
                theme,
                "Add provider",
                "Read provider variables from a 1Password account.",
                self.button("add-secret-provider", "Add provider", theme, |view, _, cx| view.open_provider_form(None, cx), cx),
            )
            .into_any_element()),
            None => {}
            Some(form) => {
                let (name, account) = (form.name.clone(), form.account.clone());
                let (name_issue, account_issue) = (form.issues.name.clone(), form.issues.account.clone());
                let title = if form.editing.is_some() { "Edit secret provider" } else { "Add secret provider" };
                rows.push(widgets::settings_row(theme, "Name", name_issue.as_deref().unwrap_or("Shown wherever a variable picks this provider."), div().w(px(280.)).child(name)).into_any_element());
                rows.push(widgets::settings_row(theme, "1Password account", account_issue.as_deref().unwrap_or("The shorthand, sign-in address or ID that `op --account` accepts."), div().w(px(280.)).child(account)).into_any_element());
                rows.push(
                    widgets::settings_row(
                        theme,
                        title,
                        "",
                        div()
                            .flex()
                            .gap_2()
                            .child(self.button("save-secret-provider", "Save", theme, |view, _, cx| view.submit_provider_form(cx), cx))
                            .child(self.button("cancel-secret-provider", "Cancel", theme, |view, _, cx| {
                                view.secrets.form = None;
                                cx.notify();
                            }, cx)),
                    )
                    .into_any_element(),
                );
            }
        }
        sections.push(widgets::settings_section(theme, "Secret providers", rows).into_any_element());
        sections
    }
}
