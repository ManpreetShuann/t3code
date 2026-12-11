//! The Tools page: the environment's MCP servers and the ones agents load
//! from their own configs.
//!
//! Gaps: no add or edit dialog, no sign-in or per-server status, and no
//! project overrides; servers can be switched on or off, removed, and copied
//! from an agent's config when T3 can run them as they are.

use gpui::{AnyElement, Context, IntoElement, SharedString, div, prelude::*};

use super::{Load, View, note};
use crate::app::{
    logic::tools::{self, AgentServer},
    theme::Theme,
    widgets,
};

#[derive(Default)]
pub(super) struct Tools {
    agents: Option<Result<Vec<AgentServer>, String>>,
    reading: bool,
}

impl View {
    pub(super) fn read_agent_servers(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn tools_page(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match &self.load {
            Load::Loading => return vec![note(theme, "Reading settings\u{2026}")],
            Load::Failed(message) => return vec![note(theme, &format!("Settings are unavailable. {message}"))],
            Load::Ready => {}
        }
        let writable = self.can_write(&serde_json::json!({})) && self.client.as_ref().is_some_and(|client| client.scopes().holds("providers:manage"));
        let configured = tools::servers(&self.settings);
        let mut sections: Vec<AnyElement> = Vec::new();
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
                    widgets::settings_row(theme, &server.name, &server.summary, controls)
                })
                .collect()
        };
        sections.push(widgets::settings_section(theme, "MCP servers", rows).into_any_element());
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
