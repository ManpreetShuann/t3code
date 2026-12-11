//! The Secrets page: the environment's secret providers, added, edited and
//! removed through `server.updateSettings`.
//!
//! Gaps: only 1Password providers can be added; the account is typed rather
//! than picked from `op account list`.

use std::collections::HashSet;

use gpui::{AnyElement, Context, Entity, IntoElement, SharedString, Subscription, div, prelude::*, px};

use super::{Load, View, note};
use crate::{
    app::{
        logic::secrets::{self, Issues, Kind},
        theme::Theme,
        widgets,
    },
    composer::{Composer, SendRequested},
};

#[derive(Default)]
pub(super) struct Secrets {
    revealed: HashSet<String>,
    form: Option<ProviderForm>,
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

    /// The Voice page's provider keys; entering one needs a masked field, which this client lacks.
    pub(super) fn cloud_speech_section(&self, theme: Theme) -> AnyElement {
        let rows = secrets::CLOUD_SPEECH
            .iter()
            .map(|(provider, label)| widgets::settings_row(theme, label, secrets::cloud_credential_state(&self.settings, provider), div()).into_any_element())
            .collect();
        widgets::settings_section(theme, "Cloud transcription", rows).into_any_element()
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
