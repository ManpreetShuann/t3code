//! The Providers settings page over a live server, after `ProviderSettingsPanel.tsx`: each
//! provider instance with its status line, version, models and an on/off switch, and a refresh
//! that re-checks them. What the status says is `logic::provider_status`. Not ported: adding,
//! removing or editing instances, sign-in, updates, custom models, project overrides. Nothing
//! here has been seen on a screen.

use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, SharedString, Subscription, Task, Window, div,
    prelude::*, px, rgba,
};
use serde_json::{Value, json};

use crate::live::store::{LiveStore, Status};

use super::{
    logic::provider_status::{
        StatusKey, enable_payload, provider_summary, status_key, version_label,
    },
    theme::{METRICS, Theme, current},
    widgets,
};

pub(crate) struct ProvidersPanel {
    store: Entity<LiveStore>,
    providers: Vec<Value>,
    settings: Value,
    loaded: bool,
    refreshing: bool,
    error: Option<String>,
    task: Option<Task<()>>,
    _subscription: Subscription,
}

impl ProvidersPanel {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&store, |panel, store, cx| {
            if store.read(cx).status == Status::Connected && !panel.loaded && panel.task.is_none() {
                panel.reload(cx);
            }
        });
        let mut panel = Self {
            store,
            providers: Vec::new(),
            settings: json!({}),
            loaded: false,
            refreshing: false,
            error: None,
            task: None,
            _subscription: subscription,
        };
        if panel.store.read(cx).status == Status::Connected {
            panel.reload(cx);
        }
        panel
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        self.task = Some(cx.spawn(async move |this, cx| {
            let config = client.request("server.getConfig", json!({}));
            let settings = client.request("server.getSettings", json!({}));
            let config = config.recv().await;
            let settings = settings.recv().await.ok();
            let _ = this.update(cx, |panel, cx| {
                panel.task = None;
                match config {
                    Ok(config) => {
                        panel.providers = config
                            .get("providers")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        panel.settings = settings
                            .or_else(|| config.get("settings").cloned())
                            .unwrap_or_else(|| json!({}));
                        panel.loaded = true;
                        panel.error = None;
                    }
                    Err(error) => panel.error = Some(error.message()),
                }
                cx.notify();
            });
        }));
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        self.task = Some(cx.spawn(async move |this, cx| {
            let reply = client
                .request(
                    "server.refreshProviders",
                    json!({"refreshModels": true, "reloadSecrets": true}),
                )
                .recv()
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.refreshing = false;
                match reply {
                    Ok(_) => panel.reload(cx),
                    Err(error) => {
                        panel.error = Some(error.message());
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    fn set_enabled(&mut self, instance_id: &str, driver: &str, enabled: bool, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        let payload = enable_payload(&self.settings, instance_id, driver, enabled);
        self.task = Some(cx.spawn(async move |this, cx| {
            let reply = client.request("server.updateSettings", payload).recv().await;
            let _ = this.update(cx, |panel, cx| match reply {
                Ok(_) => panel.reload(cx),
                Err(error) => {
                    panel.error = Some(error.message());
                    cx.notify();
                }
            });
        }));
    }

    fn dot(key: StatusKey, theme: Theme) -> u32 {
        match key {
            StatusKey::Ready => theme.success,
            StatusKey::Warning => theme.warning,
            StatusKey::Error => theme.error,
            StatusKey::Disabled | StatusKey::Neutral => theme.muted_foreground,
        }
    }

    fn row(&self, index: usize, provider: &Value, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let text = |key: &str| provider.get(key).and_then(Value::as_str);
        let instance_id = text("instanceId").unwrap_or_default().to_owned();
        let driver = text("driver").unwrap_or_default().to_owned();
        let name = text("displayName")
            .or_else(|| text("driver"))
            .unwrap_or("Provider")
            .to_owned();
        let enabled = provider.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        let key = status_key(Some(provider));
        let summary = provider_summary(Some(provider));
        let models = provider.get("models").and_then(Value::as_array).map_or(0, Vec::len);
        let mut facts = vec![summary.headline];
        facts.extend(version_label(text("version")));
        if models > 0 {
            facts.push(format!("{models} model{}", if models == 1 { "" } else { "s" }));
        }
        let toggle_instance = instance_id.clone();
        let control = div()
            .id(SharedString::from(format!("provider-toggle-{index}")))
            .cursor_pointer()
            .child(widgets::switch(theme, enabled))
            .on_click(cx.listener(move |panel, _, _, cx| {
                panel.set_enabled(&toggle_instance, &driver, !enabled, cx);
            }));
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_8()
            .px_4()
            .py_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().size(px(8.)).rounded_full().bg(rgba(Self::dot(key, theme))))
                            .child(
                                div()
                                    .text_size(px(METRICS.text_sm))
                                    .text_color(rgba(theme.foreground))
                                    .child(name),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child(facts.join(" · ")),
                    )
                    .children(summary.detail.map(|detail| {
                        div()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child(detail)
                    })),
            )
            .child(control)
            .into_any_element()
    }
}

impl Render for ProvidersPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = current(cx);
        let rows: Vec<AnyElement> = self
            .providers
            .clone()
            .iter()
            .enumerate()
            .map(|(index, provider)| self.row(index, provider, theme, cx))
            .collect();
        let refreshing = self.refreshing;
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .py_3()
            .child(
                div()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(match (&self.error, self.loaded) {
                        (Some(error), _) => error.clone(),
                        (None, false) => "Loading providers…".to_owned(),
                        (None, true) if self.providers.is_empty() => "The server reports no providers.".to_owned(),
                        (None, true) => "Turn a provider off to hide it from the model picker.".to_owned(),
                    }),
            )
            .child(
                div()
                    .id("providers-refresh")
                    .cursor_pointer()
                    .child(widgets::button(theme, if refreshing { "Checking…" } else { "Refresh" }, false))
                    .on_click(cx.listener(|panel, _, _, cx| panel.refresh(cx))),
            )
            .into_any_element();
        let mut section = vec![header];
        section.extend(rows);
        widgets::settings_page(
            theme,
            vec![widgets::settings_section(theme, "Providers", section).into_any_element()],
        )
    }
}
