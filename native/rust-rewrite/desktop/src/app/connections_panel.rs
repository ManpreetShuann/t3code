//! The Environments settings page over a live server, after `ConnectionsSettings.tsx` and
//! `AuthorizedClientsSettings.tsx`: this app's connection, and the clients and pairing links the
//! server's `subscribeAuthAccess` stream reports, with Revoke for another client
//! (`POST /api/auth/clients/revoke`), and pairing links that can be created and revoked
//! (`POST /api/auth/pairing-token`, `/api/auth/pairing-links/revoke`). Not ported: other
//! environments, adding one, network exposure, Tailscale, device approval. Nothing here has been
//! seen on a screen.

use gpui::{
    AnyElement, ClipboardItem, Context, Entity, IntoElement, Render, SharedString, Subscription, Task, Window, div,
    prelude::*, px, rgba,
};
use serde_json::json;

use crate::{
    live::{
        store::{LiveStore, Status},
        upload::{UploadTarget, post_json, post_json_reply},
    },
    composer::Composer,
    rpc::StreamEvent,
};

use super::{
    logic::access::{Access, ClientSession, PairingLink, create_link_body, pairing_url},
    theme::{METRICS, Theme, current},
    widgets,
};

pub(crate) struct ConnectionsPanel {
    access_only: bool,
    store: Entity<LiveStore>,
    access: Access,
    error: Option<String>,
    revoking: Option<String>,
    label: Entity<Composer>,
    created: Option<String>,
    feed: Option<Task<()>>,
    task: Option<Task<()>>,
    _subscription: Subscription,
}

impl ConnectionsPanel {
    pub(crate) fn new(store: Entity<LiveStore>, access_only: bool, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&store, |panel, store, cx| {
            if store.read(cx).status == Status::Connected && panel.feed.is_none() {
                panel.follow(cx);
            }
            cx.notify();
        });
        let label = cx.new(|cx| Composer::with_placeholder("Label (optional)", true, cx));
        let mut panel = Self {
            access_only,
            store,
            access: Access::default(),
            error: None,
            revoking: None,
            label,
            created: None,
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

    fn target(&mut self, cx: &mut Context<Self>) -> Option<UploadTarget> {
        let store = self.store.read(cx);
        let (origin, bearer) = (store.origin.clone(), store.bearer());
        match bearer {
            Some(bearer) => Some(UploadTarget { origin, bearer }),
            None => {
                self.error = Some("This connection has no saved credentials.".into());
                cx.notify();
                None
            }
        }
    }

    fn create_link(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.target(cx) else {
            return;
        };
        let body = create_link_body(self.label.read(cx).draft());
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let reply = post_json_reply(&target, "/api/auth/pairing-token", &body).await;
            let _ = this.update(cx, |panel, cx| {
                match reply {
                    Ok(reply) => match reply.get("credential").and_then(|value| value.as_str()) {
                        Some(credential) => {
                            panel.created = Some(pairing_url(&target.origin, credential));
                            panel.label.update(cx, |label, cx| label.set_draft("", cx));
                        }
                        None => panel.error = Some("The server returned no pairing credential.".into()),
                    },
                    Err(error) => panel.error = Some(error),
                }
                cx.notify();
            });
        }));
    }

    fn revoke_link(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(target) = self.target(cx) else {
            return;
        };
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = post_json(&target, "/api/auth/pairing-links/revoke", &json!({"id": id})).await;
            let _ = this.update(cx, |panel, cx| {
                if let Err(error) = result {
                    panel.error = Some(error);
                }
                cx.notify();
            });
        }));
    }

    fn link_row(&self, link: &PairingLink, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = link.id.clone();
        let title = link.label.clone().unwrap_or_else(|| "Pairing link".to_owned());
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
                    .gap_1()
                    .child(div().text_size(px(METRICS.text_sm)).text_color(rgba(theme.foreground)).child(title))
                    .child(
                        div()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child(format!("Expires {}", link.expires_at)),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("revoke-link-{id}")))
                    .cursor_pointer()
                    .child(widgets::button(theme, "Revoke", false))
                    .on_click(cx.listener(move |panel, _, _, cx| panel.revoke_link(id.clone(), cx))),
            )
            .into_any_element()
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
        let mut link_rows = vec![
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py_3()
                .child(div().flex_1().child(self.label.clone()))
                .child(
                    div()
                        .id("create-pairing-link")
                        .cursor_pointer()
                        .child(widgets::button(theme, "Create pairing link", true))
                        .on_click(cx.listener(|panel, _, _, cx| panel.create_link(cx))),
                )
                .into_any_element(),
        ];
        if let Some(url) = self.created.clone() {
            let copy = url.clone();
            link_rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.foreground))
                            .child(url),
                    )
                    .child(
                        div()
                            .id("copy-pairing-link")
                            .cursor_pointer()
                            .child(widgets::button(theme, "Copy", false))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            })),
                    )
                    .into_any_element(),
            );
        }
        let links: Vec<AnyElement> = self
            .access
            .sorted_links()
            .into_iter()
            .map(|link| self.link_row(link, theme, cx))
            .collect();
        link_rows.extend(links);
        let pairing = widgets::settings_section(theme, "Pairing links", link_rows).into_any_element();
        let sections = if self.access_only {
            vec![authorized, pairing]
        } else {
            vec![this_app]
        };
        widgets::settings_page(theme, sections)
    }
}
