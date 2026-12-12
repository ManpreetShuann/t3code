//! The Providers settings page over a live server, after `ProviderSettingsPanel.tsx`: each
//! provider instance with its status line, version, models and an on/off switch, and a refresh
//! that re-checks them, plus adding, renaming and removing instances. What the status says is
//! `logic::provider_status`. Not ported: sign-in, updates, custom models, project overrides.
//! Nothing here has been seen on a screen.

use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, Subscription, Task, Window,
    div, prelude::*, px, rgba,
};
use serde_json::{Value, json};

use crate::{
    composer::Composer,
    live::store::{LiveStore, Status},
};

use super::{
    icons::{Icon, icon},
    logic::provider_status::{
        DRIVERS, StatusKey, create_payload, enable_payload, is_removable, new_instance_id,
        provider_summary, remove_payload, rename_payload, status_key, version_label,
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
    driver: usize,
    selected: Option<String>,
    adding: bool,
    choosing_driver: bool,
    name: Entity<Composer>,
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
        let name = cx.new(|cx| Composer::with_placeholder("Name (optional)", true, cx));
        let mut panel = Self {
            store,
            providers: Vec::new(),
            settings: json!({}),
            loaded: false,
            refreshing: false,
            error: None,
            driver: 0,
            selected: None,
            adding: false,
            choosing_driver: false,
            name,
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
                        if !panel
                            .providers
                            .iter()
                            .any(|p| p["instanceId"].as_str() == panel.selected.as_deref())
                        {
                            panel.selected = panel
                                .providers
                                .first()
                                .and_then(|p| p["instanceId"].as_str())
                                .map(str::to_owned);
                            panel.name.update(cx, |input, cx| input.set_draft("", cx));
                        }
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

    fn set_enabled(
        &mut self,
        instance_id: &str,
        driver: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        let payload = enable_payload(&self.settings, instance_id, driver, enabled);
        self.task = Some(cx.spawn(async move |this, cx| {
            let reply = client
                .request("server.updateSettings", payload)
                .recv()
                .await;
            let _ = this.update(cx, |panel, cx| match reply {
                Ok(_) => panel.reload(cx),
                Err(error) => {
                    panel.error = Some(error.message());
                    cx.notify();
                }
            });
        }));
    }

    fn edit(&mut self, payload: Value, clear_name: bool, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        self.task = Some(cx.spawn(async move |this, cx| {
            let reply = client
                .request("server.updateSettings", payload)
                .recv()
                .await;
            let _ = this.update(cx, |panel, cx| match reply {
                Ok(_) => {
                    if clear_name {
                        panel.adding = false;
                        panel.choosing_driver = false;
                        panel.name.update(cx, |name, cx| name.set_draft("", cx));
                    }
                    panel.error = None;
                    panel.reload(cx);
                }
                Err(error) => {
                    panel.error = Some(error.message());
                    cx.notify();
                }
            });
        }));
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let driver = DRIVERS[self.driver % DRIVERS.len()];
        let existing: Vec<String> = self
            .providers
            .iter()
            .filter_map(|provider| {
                provider
                    .get("instanceId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        let existing: Vec<&str> = existing.iter().map(String::as_str).collect();
        let id = new_instance_id(driver, &existing);
        let name = self.name.read(cx).draft().to_owned();
        self.selected = Some(id.clone());
        self.edit(create_payload(&id, driver, &name), true, cx);
    }

    fn rename(&mut self, instance_id: &str, driver: &str, cx: &mut Context<Self>) {
        let name = self.name.read(cx).draft().to_owned();
        self.edit(
            rename_payload(&self.settings, instance_id, driver, &name),
            true,
            cx,
        );
    }

    fn dot(key: StatusKey, theme: Theme) -> u32 {
        match key {
            StatusKey::Ready => theme.success,
            StatusKey::Warning => theme.warning,
            StatusKey::Error => theme.error,
            StatusKey::Disabled | StatusKey::Neutral => theme.muted_foreground,
        }
    }

    fn begin_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding = true;
        self.choosing_driver = false;
        self.name.update(cx, |input, cx| input.set_draft("", cx));
        self.name.read(cx).focus(window);
        cx.notify();
    }

    fn instance_row(
        &self,
        index: usize,
        provider: &Value,
        selected: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = provider["instanceId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let driver = provider["driver"].as_str().unwrap_or("Provider").to_owned();
        let name = provider["displayName"]
            .as_str()
            .unwrap_or(&driver)
            .to_owned();
        let enabled = provider["enabled"] == true;
        let toggle_id = id.clone();
        let selected_fill = theme.foreground & 0xffffff00 | 15;
        let summary = provider_summary(Some(provider));
        div()
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(72.))
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(rgba(theme.border))
            .when(selected, |r| r.bg(rgba(selected_fill)))
            .when(!selected, |r| r.hover(|s| s.bg(rgba(theme.muted))))
            .child(
                div()
                    .id(("provider-select", index))
                    .flex()
                    .items_start()
                    .gap_3()
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .when(!enabled && !selected, |r| {
                        r.opacity(0.6).hover(|s| s.opacity(1.))
                    })
                    .child(icon(Icon::Bot, 20., theme.icon_muted))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_size(px(METRICS.text_sm))
                                            .child(name),
                                    )
                                    .children(version_label(provider["version"].as_str()).map(
                                        |v| {
                                            div()
                                                .max_w(px(80.))
                                                .truncate()
                                                .text_size(px(METRICS.text_xs))
                                                .text_color(rgba(theme.muted_foreground))
                                                .child(v)
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(rgba(Self::dot(status_key(Some(provider)), theme))),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(METRICS.text_xs))
                                            .text_color(rgba(theme.muted_foreground))
                                            .child(summary.headline),
                                    ),
                            ),
                    )
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.selected = Some(id.clone());
                        panel.adding = false;
                        panel.choosing_driver = false;
                        panel.name.update(cx, |name, cx| name.set_draft("", cx));
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id(("provider-toggle", index))
                    .cursor_pointer()
                    .child(widgets::switch(theme, enabled))
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.set_enabled(&toggle_id, &driver, !enabled, cx)
                    })),
            )
            .into_any_element()
    }

    fn detail(&self, provider: &Value, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = provider["instanceId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let driver = provider["driver"].as_str().unwrap_or("Provider").to_owned();
        let name = provider["displayName"]
            .as_str()
            .unwrap_or(&driver)
            .to_owned();
        let remove = id.clone();
        let removable = is_removable(&id, &driver);
        let summary = provider_summary(Some(provider));
        let mut body = div()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .child(
                div()
                    .text_size(px(METRICS.text_base))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(name),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(METRICS.text_sm))
                    .child(
                        div()
                            .size(px(6.))
                            .rounded_full()
                            .bg(rgba(Self::dot(status_key(Some(provider)), theme))),
                    )
                    .child(summary.headline),
            )
            .children(summary.detail.map(|detail| {
                div()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(detail)
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.name.clone()))
                    .child(
                        div()
                            .id("provider-rename")
                            .cursor_pointer()
                            .child(widgets::button(theme, "Rename", false))
                            .on_click(
                                cx.listener(move |panel, _, _, cx| panel.rename(&id, &driver, cx)),
                            ),
                    ),
            );
        if let Some(models) = provider["models"]
            .as_array()
            .filter(|models| !models.is_empty())
        {
            body = body.child(
                div()
                    .pt_2()
                    .text_size(px(METRICS.text_sm))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(format!("Models ({})", models.len())),
            );
            for model in models {
                if let Some(label) = model
                    .as_str()
                    .or_else(|| model["name"].as_str())
                    .or_else(|| model["id"].as_str())
                    .or_else(|| model["slug"].as_str())
                {
                    body = body.child(
                        div()
                            .text_size(px(METRICS.text_sm))
                            .truncate()
                            .border_t_1()
                            .border_color(rgba(theme.border))
                            .pt_2()
                            .child(label.to_owned()),
                    );
                }
            }
        }
        body.when(removable, |body| {
            body.child(
                div()
                    .id("provider-remove")
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .text_color(rgba(theme.error))
                    .text_size(px(METRICS.text_sm))
                    .child(icon(Icon::X, 14., theme.error))
                    .child("Remove provider")
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.edit(remove_payload(&remove), false, cx)
                    })),
            )
        })
        .into_any_element()
    }

    fn add_form(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let driver = DRIVERS[self.driver % DRIVERS.len()];
        div()
            .flex()
            .flex_col()
            .p_4()
            .gap_3()
            .child(
                div()
                    .text_size(px(METRICS.text_base))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Add provider"),
            )
            .child(
                div()
                    .id("provider-driver")
                    .cursor_pointer()
                    .child(widgets::select(theme, driver, 180.))
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.choosing_driver = !panel.choosing_driver;
                        cx.notify();
                    })),
            )
            .when(self.choosing_driver, |form| {
                form.child(
                    div()
                        .flex()
                        .flex_col()
                        .p_1()
                        .rounded(px(METRICS.radius_lg))
                        .bg(rgba(theme.popover))
                        .border_1()
                        .border_color(rgba(theme.border))
                        .children(DRIVERS.iter().enumerate().map(|(i, label)| {
                            div()
                                .id(("provider-driver-option", i))
                                .px_2()
                                .py_1()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgba(theme.accent)))
                                .text_size(px(METRICS.text_sm))
                                .child((*label).to_owned())
                                .on_click(cx.listener(move |panel, _, _, cx| {
                                    panel.driver = i;
                                    panel.choosing_driver = false;
                                    cx.notify();
                                }))
                        })),
                )
            })
            .child(self.name.clone())
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("provider-cancel")
                            .cursor_pointer()
                            .child(widgets::button(theme, "Cancel", false))
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.adding = false;
                                panel.name.update(cx, |n, cx| n.set_draft("", cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("provider-add")
                            .cursor_pointer()
                            .child(widgets::button(theme, "Add provider", true))
                            .on_click(cx.listener(|panel, _, _, cx| panel.add(cx))),
                    ),
            )
            .into_any_element()
    }
}

impl Render for ProvidersPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = current(cx);
        let width: f32 = window.viewport_size().width.into();
        let height: f32 = window.viewport_size().height.into();
        let wide = width >= 1088.;
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .min_h(px(28.))
            .child(
                div()
                    .text_size(px(METRICS.text_base))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Providers"),
            )
            .child(
                div()
                    .id("providers-new")
                    .size(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(theme.accent)))
                    .child(icon(Icon::Plus, 14., theme.icon_muted))
                    .on_click(cx.listener(|p, _, w, cx| p.begin_add(w, cx))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("providers-refresh")
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(28.))
                    .px_2()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(theme.accent)))
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(icon(Icon::RefreshCw, 14., theme.icon_muted))
                    .child(if self.refreshing {
                        "Checking…"
                    } else {
                        "Refresh provider status"
                    })
                    .on_click(cx.listener(|panel, _, _, cx| panel.refresh(cx))),
            );
        let list = div()
            .id("provider-list")
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .flex_shrink_0()
            .when(wide, |s| s.w(px(272.)).h_full().border_r_1())
            .when(!wide, |s| s.w_full().max_h(px(262.)).border_b_1())
            .border_color(rgba(theme.border))
            .children(self.providers.iter().enumerate().map(|(i, p)| {
                self.instance_row(
                    i,
                    p,
                    !self.adding && self.selected.as_deref() == p["instanceId"].as_str(),
                    theme,
                    cx,
                )
            }))
            .child(
                div()
                    .id("provider-new-row")
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(theme.muted)))
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(theme.muted_foreground))
                    .child(icon(Icon::Plus, 16., theme.icon_muted))
                    .child("Add provider")
                    .on_click(cx.listener(|p, _, w, cx| p.begin_add(w, cx))),
            );
        let detail = if self.adding {
            self.add_form(theme, cx)
        } else if let Some(provider) = self
            .providers
            .iter()
            .find(|p| p["instanceId"].as_str() == self.selected.as_deref())
        {
            self.detail(provider, theme, cx)
        } else {
            div()
                .p_6()
                .text_size(px(METRICS.text_sm))
                .text_color(rgba(theme.muted_foreground))
                .child(if self.loaded {
                    "No providers configured."
                } else {
                    "Loading providers…"
                })
                .into_any_element()
        };
        let section = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(header)
            .children(self.error.clone().map(|err| {
                div()
                    .px_4()
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(theme.error))
                    .child(err)
            }))
            .child(
                div()
                    .flex()
                    .overflow_hidden()
                    .rounded(px(METRICS.radius_xl))
                    .border_1()
                    .border_color(rgba(theme.border))
                    .bg(rgba(theme.card))
                    .when(wide, |s| s.h(px((height - 176.).clamp(512., 704.))))
                    .when(!wide, |s| s.flex_col())
                    .child(list)
                    .child(
                        div()
                            .id("provider-detail")
                            .min_w_0()
                            .when(wide, |s| s.flex_1().overflow_y_scroll())
                            .child(detail),
                    ),
            );
        widgets::settings_page(theme, vec![section.into_any_element()])
    }
}
