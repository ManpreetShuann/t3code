//! The Environments settings page over a live server, after `ConnectionsSettings.tsx` and
//! `AuthorizedClientsSettings.tsx`: this app's connection, and the clients and pairing links the
//! server's `subscribeAuthAccess` stream reports, with Revoke for another client
//! (`POST /api/auth/clients/revoke`). Not ported: other environments, adding one, network
//! exposure, Tailscale, creating pairing links, device approval. Nothing here has been seen on a
//! screen.

use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, SharedString, Subscription, Task, Window, div,
    prelude::*, px, rgba,
};
use serde_json::json;

use crate::{
    live::{
        store::{LiveStore, Status},
        upload::{UploadTarget, post_json},
    },
    rpc::StreamEvent,
};

use super::{
    logic::access::{Access, ClientSession},
    theme::{METRICS, Theme, current},
    widgets,
};

pub(crate) struct ConnectionsPanel {
    store: Entity<LiveStore>,
    access: Access,
    error: Option<String>,
    revoking: Option<String>,
    feed: Option<Task<()>>,
    task: Option<Task<()>>,
    _subscription: Subscription,
}

impl ConnectionsPanel {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&store, |panel, store, cx| {
            if store.read(cx).status == Status::Connected && panel.feed.is_none() {
                panel.follow(cx);
            }
            cx.notify();
        });
        let mut panel = Self {
            store,
            access: Access::default(),
            error: None,
            revoking: None,
            feed: None,
            task: None,
            _subscription: subscription,
        };
        if panel.store.read(cx).status == Status::Connected {
            panel.follow(cx);
        }
        panel
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        self.feed = Some(cx.spawn(async move |this, cx| {
            let stream = client.stream("subscribeAuthAccess", json!({}));
            loop {
                match stream.next().await {
                    StreamEvent::Chunk(event) => {
                        let alive = this.update(cx, |panel, cx| {
                            if panel.access.apply(&event) {
                                cx.notify();
                            }
                        });
                        if alive.is_err() {
                            return;
                        }
                    }
                    StreamEvent::End(result) => {
                        let _ = this.update(cx, |panel, cx| {
                            panel.feed = None;
                            if let Err(error) = result {
                                panel.error = Some(error.message());
                            }
                            cx.notify();
                        });
                        return;
                    }
                }
            }
        }));
    }

    fn revoke(&mut self, session_id: String, cx: &mut Context<Self>) {
        let (origin, bearer) = {
            let store = self.store.read(cx);
            (store.origin.clone(), store.bearer())
        };
        let Some(bearer) = bearer else {
            self.error = Some("This connection has no saved credentials to revoke with.".into());
            cx.notify();
            return;
        };
        if self.revoking.is_some() {
            return;
        }
        self.revoking = Some(session_id.clone());
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let target = UploadTarget { origin, bearer };
            let result = post_json(&target, "/api/auth/clients/revoke", &json!({"sessionId": session_id})).await;
            let _ = this.update(cx, |panel, cx| {
                panel.revoking = None;
                if let Err(error) = result {
                    panel.error = Some(error);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn client_row(&self, client: &ClientSession, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let live = client.is_live();
        let id = client.session_id.clone();
        let revoking = self.revoking.as_deref() == Some(client.session_id.as_str());
        let scopes = if client.scopes.is_empty() {
            String::new()
        } else {
            format!("{} scopes", client.scopes.len())
        };
        let detail = [client.device_line(), scopes]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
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
                            .child(div().size(px(8.)).rounded_full().bg(rgba(if live {
                                theme.success
                            } else {
                                theme.muted_foreground
                            })))
                            .child(
                                div()
                                    .text_size(px(METRICS.text_sm))
                                    .text_color(rgba(theme.foreground))
                                    .child(client.title()),
                            )
                            .when(client.current, |row| {
                                row.child(
                                    div()
                                        .text_size(px(METRICS.text_xs))
                                        .text_color(rgba(theme.muted_foreground))
                                        .child("This device"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child(detail),
                    ),
            )
            .when(!client.current, |row| {
                row.child(
                    div()
                        .id(SharedString::from(format!("revoke-{id}")))
                        .cursor_pointer()
                        .child(widgets::button(theme, if revoking { "Revoking…" } else { "Revoke" }, false))
                        .on_click(cx.listener(move |panel, _, _, cx| panel.revoke(id.clone(), cx))),
                )
            })
            .into_any_element()
    }
}

impl Render for ConnectionsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = current(cx);
        let (origin, status) = {
            let store = self.store.read(cx);
            let status = match &store.status {
                Status::Starting => "Starting".to_owned(),
                Status::NeedsPairing(_) => "Needs pairing".to_owned(),
                Status::Connected => "Connected".to_owned(),
                Status::Reconnecting { attempt, .. } => format!("Reconnecting (attempt {attempt})"),
            };
            (store.origin.clone(), status)
        };
        let this_app = widgets::settings_section(
            theme,
            "This app",
            vec![
                widgets::settings_row(theme, "Server", &origin, div().child(status)),
            ],
        )
        .into_any_element();
        let clients: Vec<AnyElement> = self
            .access
            .sorted_clients()
            .into_iter()
            .map(|client| self.client_row(client, theme, cx))
            .collect();
        let heading = match (&self.error, self.access.synchronized) {
            (Some(error), _) => error.clone(),
            (None, false) => "Loading clients…".to_owned(),
            (None, true) => self.access.summary(),
        };
        let mut rows = vec![
            div()
                .px_4()
                .py_3()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .child(heading)
                .into_any_element(),
        ];
        rows.extend(clients);
        let authorized =
            widgets::settings_section(theme, "Authorized clients", rows).into_any_element();
        widgets::settings_page(theme, vec![this_app, authorized])
    }
}
