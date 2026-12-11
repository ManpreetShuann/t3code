//! The Tools page: the environment's MCP servers and the ones agents load
//! from their own configs.
//!
//! Servers can be added by address or command, switched on or off, removed,
//! signed in or out through the gateway, and copied from an agent's config
//! when T3 can run them as they are.
//!
//! Gaps: no edit dialog for headers, variables or OAuth clients, and no
//! project overrides. The Rust server does not answer `mcpGateway.*` yet, so
//! status and sign-in show its refusal.

use gpui::{AnyElement, Context, Entity, IntoElement, SharedString, Subscription, div, prelude::*, px};
use serde_json::Value;

use super::{Load, View, note};
use crate::{
    app::{
        logic::tools::{self, AgentServer, GatewayServer},
        theme::Theme,
        widgets,
    },
    composer::{Composer, SendRequested},
};

#[derive(Default)]
pub(super) struct Tools {
    agents: Option<Result<Vec<AgentServer>, String>>,
    reading: bool,
    gateway: Option<Result<Vec<GatewayServer>, String>>,
    add: Option<AddServer>,
    signing_in: Option<(String, Entity<Composer>, Subscription)>,
    message: Option<String>,
}

pub(super) struct AddServer {
    http: bool,
    name: Entity<Composer>,
    target: Entity<Composer>,
    _subscriptions: Vec<Subscription>,
}

impl View {
    fn open_add_server(&mut self, cx: &mut Context<Self>) {
        let name = cx.new(|cx| Composer::with_placeholder("server-name", true, cx));
        let target = cx.new(|cx| Composer::with_placeholder("https://example.com/mcp", true, cx));
        let subscriptions = vec![
            cx.subscribe(&name, |view, _, _: &SendRequested, cx| view.submit_add_server(cx)),
            cx.subscribe(&target, |view, _, _: &SendRequested, cx| view.submit_add_server(cx)),
        ];
        self.tools.add = Some(AddServer { http: true, name, target, _subscriptions: subscriptions });
        cx.notify();
    }

    fn submit_add_server(&mut self, cx: &mut Context<Self>) {
        let Some(add) = &self.tools.add else { return };
        let (name, target, http) = (add.name.read(cx).draft().to_owned(), add.target.read(cx).draft().to_owned(), add.http);
        match tools::add_patch(&name, http, &target, &tools::servers(&self.settings)) {
            Ok(patch) => {
                self.tools.add = None;
                self.tools.message = None;
                self.save(patch, cx);
            }
            Err(message) => {
                self.tools.message = Some(message);
                cx.notify();
            }
        }
    }

    pub(super) fn read_gateway(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let (tag, payload) = tools::gateway_request();
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.tools.gateway = Some(answer.map(|reply| tools::parse_gateway(&reply)).map_err(|error| error.message()));
                cx.notify();
            });
        }));
    }

    fn start_sign_in(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let (tag, payload) = tools::sign_in_start_request(&name);
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                match answer {
                    Ok(reply) => match tools::authorization_url(&reply) {
                        Some(url) => {
                            cx.open_url(url);
                            let input = cx.new(|cx| Composer::with_placeholder("Paste the address you were sent to", true, cx));
                            let target = name.clone();
                            let subscription = cx.subscribe(&input, move |view, _, _: &SendRequested, cx| view.finish_sign_in(target.clone(), cx));
                            view.tools.signing_in = Some((name, input, subscription));
                            view.tools.message = None;
                        }
                        None => view.tools.message = Some("The server sent no sign-in address.".into()),
                    },
                    Err(error) => view.tools.message = Some(format!("Couldn't sign in to {name}. {}", error.message())),
                }
                cx.notify();
            });
        }));
    }

    fn finish_sign_in(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let Some((_, input, _)) = &self.tools.signing_in else { return };
        let callback = input.read(cx).draft().to_owned();
        let (tag, payload) = tools::sign_in_complete_request(&name, &callback);
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                match answer {
                    Ok(_) => {
                        view.tools.signing_in = None;
                        view.tools.message = None;
                        view.read_gateway(cx);
                    }
                    Err(error) => view.tools.message = Some(format!("Couldn't sign in to {name}. {}", error.message())),
                }
                cx.notify();
            });
        }));
    }

    fn sign_out(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let (tag, payload) = tools::sign_out_request(&name);
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.tools.message = answer.err().map(|error| format!("Couldn't sign out of {name}. {}", error.message()));
                view.read_gateway(cx);
                cx.notify();
            });
        }));
    }

    pub(super) fn read_agent_servers(&mut self, cx: &mut Context<Self>) {
        self.read_gateway(cx);
        let Some(client) = self.client.clone() else { return };
        if self.tools.reading || !client.scopes().holds("providers:manage") {
            return;
        }
        self.tools.reading = true;
        let (tag, payload) = tools::agent_servers_request();
        let call = client.request(tag, payload);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.tools.reading = false;
                view.tools.agents = Some(answer.map(|reply| tools::parse_agent_servers(&reply)).map_err(|error| error.message()));
                cx.notify();
            });
        }));
    }

    fn add_server_section(&mut self, writable: bool, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let rows = match &self.tools.add {
            None => vec![widgets::settings_row(
                theme,
                "Add server",
                "Give every agent in this environment another MCP server.",
                div()
                    .id("open-add-server")
                    .when(writable, |element| element.cursor_pointer())
                    .when(!writable, |element| element.opacity(0.5))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if writable {
                            view.open_add_server(cx);
                        }
                    }))
                    .child(widgets::button(theme, "Add server", false)),
            )],
            Some(add) => {
                let (http, name, target) = (add.http, add.name.clone(), add.target.clone());
                let kinds: Vec<AnyElement> = [(true, "HTTP address"), (false, "Command")]
                    .into_iter()
                    .map(|(value, label)| {
                        div()
                            .id(SharedString::from(format!("add-kind-{value}")))
                            .cursor_pointer()
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(add) = &mut view.tools.add {
                                    add.http = value;
                                }
                                cx.notify();
                            }))
                            .child(widgets::button(theme, label, http == value))
                            .into_any_element()
                    })
                    .collect();
                vec![
                    widgets::settings_row(theme, "Name", "Lowercase letters, digits, - and _.", div().w(px(280.)).child(name)),
                    widgets::settings_row(theme, "Kind", "", div().flex().gap_2().children(kinds)),
                    widgets::settings_row(
                        theme,
                        if http { "Address" } else { "Command" },
                        if http { "The server's MCP address." } else { "The command and its arguments." },
                        div().w(px(280.)).child(target),
                    ),
                    widgets::settings_row(
                        theme,
                        "",
                        "",
                        div()
                            .flex()
                            .gap_2()
                            .child(self.button("save-add-server", "Add", theme, |view, _, cx| view.submit_add_server(cx), cx))
                            .child(self.button("cancel-add-server", "Cancel", theme, |view, _, cx| {
                                view.tools.add = None;
                                cx.notify();
                            }, cx)),
                    ),
                ]
            }
        };
        widgets::settings_section(theme, "New server", rows).into_any_element()
    }

    pub(super) fn tools_page(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match &self.load {
            Load::Loading => return vec![note(theme, "Reading settings\u{2026}")],
            Load::Failed(message) => return vec![note(theme, &format!("Settings are unavailable. {message}"))],
            Load::Ready => {}
        }
        let writable = self.can_write(&serde_json::json!({})) && self.client.as_ref().is_some_and(|client| client.scopes().holds("providers:manage"));
        let configured = tools::servers(&self.settings);
        let mut sections: Vec<AnyElement> = Vec::new();
        if let Some(message) = self.tools.message.clone() {
            sections.push(note(theme, &message));
        }
        if !writable {
            sections.push(note(theme, "MCP servers can be changed with the settings:write and providers:manage scopes."));
        }
        let rows: Vec<AnyElement> = if configured.is_empty() {
            vec![widgets::settings_row(theme, "No MCP servers", "Servers you add are available to every agent in this environment.", div())]
        } else {
            configured
                .iter()
                .map(|server| {
                    let name = server.name.clone();
                    let remove = name.clone();
                    let controls = div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(self.button(
                            SharedString::from(format!("remove-mcp-{name}")),
                            if self.confirm.as_deref() == Some(name.as_str()) { "Confirm remove" } else { "Remove" },
                            theme,
                            move |view, _, cx| {
                                if !writable {
                                    return;
                                }
                                if view.confirm.as_deref() == Some(remove.as_str()) {
                                    view.confirm = None;
                                    view.save(tools::remove_patch(&remove), cx);
                                } else {
                                    view.confirm = Some(remove.clone());
                                    cx.notify();
                                }
                            },
                            cx,
                        ))
                        .child({
                            let (toggle, on) = (name.clone(), server.enabled);
                            div()
                                .id(SharedString::from(format!("enable-mcp-{name}")))
                                .when(writable, |element| element.cursor_pointer())
                                .when(!writable, |element| element.opacity(0.5))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if writable {
                                        view.save(tools::enabled_patch(&toggle, !on), cx);
                                    }
                                }))
                                .child(widgets::switch(theme, on))
                        });
                    let status = match &self.tools.gateway {
                        Some(Ok(list)) => list.iter().find(|entry| entry.name == server.name).cloned(),
                        _ => None,
                    };
                    let mut description = server.summary.clone();
                    let mut sign_buttons: Vec<AnyElement> = Vec::new();
                    if let Some(status) = &status {
                        if let Some((label, detail)) = status.note(tools::has_headers(&self.settings, &server.name)) {
                            description = format!("{description} \u{b7} {label}. {detail}");
                        }
                        let target = server.name.clone();
                        if status.needs_sign_in() {
                            sign_buttons.push(self.button(SharedString::from(format!("sign-in-{target}")), "Sign in", theme, move |view, _, cx| view.start_sign_in(target.clone(), cx), cx));
                        } else if status.signed_in() {
                            sign_buttons.push(self.button(SharedString::from(format!("sign-out-{target}")), "Sign out", theme, move |view, _, cx| view.sign_out(target.clone(), cx), cx));
                        }
                    }
                    let waiting = self.tools.signing_in.as_ref().filter(|(waiting, ..)| *waiting == server.name).map(|(waiting, input, _)| (waiting.clone(), input.clone()));
                    let controls = div().flex().items_center().gap_2().children(sign_buttons).child(controls);
                    let row = widgets::settings_row(theme, &server.name, &description, controls);
                    match waiting {
                        Some((target, input)) => div()
                            .flex()
                            .flex_col()
                            .child(row)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .px_4()
                                    .pb_3()
                                    .child(div().w(px(320.)).child(input))
                                    .child(self.button("finish-sign-in", "Finish sign-in", theme, move |view, _, cx| view.finish_sign_in(target.clone(), cx), cx)),
                            )
                            .into_any_element(),
                        None => row,
                    }
                })
                .collect()
        };
        sections.push(widgets::settings_section(theme, "MCP servers", rows).into_any_element());
        sections.push(self.add_server_section(writable, theme, cx));
        if self.client.as_ref().is_some_and(|client| client.scopes().holds("providers:manage")) {
            let rows: Vec<AnyElement> = match &self.tools.agents {
                None => vec![widgets::settings_row(theme, "Reading your agents' configs\u{2026}", "", div())],
                Some(Err(message)) => vec![widgets::settings_row(theme, "Couldn't read your agents' configs", message, div())],
                Some(Ok(found)) if found.is_empty() => vec![widgets::settings_row(
                    theme,
                    "No MCP servers found",
                    "None of Claude, Codex, Grok Build, Kiro, Antigravity or fx names one in its config.",
                    div(),
                )],
                Some(Ok(found)) => found
                    .clone()
                    .into_iter()
                    .map(|server| {
                        let blocked = server.blocked(&configured);
                        let description = format!("{} \u{b7} {}", server.summary(), server.sources.join(", "));
                        let patch = server.add_patch();
                        let enabled = blocked.is_none() && writable;
                        let controls = div().flex().items_center().gap_2().children(blocked.map(|reason| div().text_xs().child(reason))).child(
                            div()
                                .id(SharedString::from(format!("add-mcp-{}", server.name)))
                                .when(enabled, |element| element.cursor_pointer())
                                .when(!enabled, |element| element.opacity(0.5))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if let (true, Some(patch)) = (enabled, patch.clone()) {
                                        view.save(patch, cx);
                                    }
                                }))
                                .child(widgets::button(theme, "Add", false)),
                        );
                        widgets::settings_row(theme, &server.name, &description, controls)
                    })
                    .collect(),
            };
            sections.push(widgets::settings_section(theme, "Found in your agents", rows).into_any_element());
        }
        sections
    }
}
