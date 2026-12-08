//! Environment defaults from the pinned Worktrees page. Only the default
//! starting-branch preference is editable; no worktree operations run here.

use std::{
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
    time::Duration,
};

use gpui::{
    AnyElement, Context, FocusHandle, IntoElement, KeyDownEvent, Render, Task, Window, div,
    prelude::*, px, rgba,
};
use serde_json::{Value, json};

use crate::{
    app::{
        AppState, Screen,
        theme::{self, METRICS, Theme},
        widgets,
    },
    rpc::{Client, RpcError},
};

const READ: &str = "server.getSettings";
const WRITE: &str = "server.updateSettings";
const START_REMOTE: &str = "newWorktreesStartFromOrigin";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Read,
    SaveStartRemote(bool),
}

impl Operation {
    fn request(self) -> (&'static str, Value) {
        match self {
            Self::Read => (READ, json!({})),
            Self::SaveStartRemote(value) => (WRITE, json!({"patch": {(START_REMOTE): value}})),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Defaults {
    start_remote: bool,
    submodules: &'static str,
    branch_naming: &'static str,
}

/// Only project the defaults this screen displays. No filesystem paths,
/// instructions, credentials, provider records, or error bodies are retained.
fn decode(value: &Value) -> Option<Defaults> {
    let start_remote = value.get(START_REMOTE)?.as_bool()?;
    let submodules = match value.get("worktreeSubmodules")? {
        Value::Null => "No environment override",
        value => match value.as_str()? {
            "recursive" => "Recursive",
            "top-level" => "Top level only",
            "none" => "Skip",
            _ => return None,
        },
    };
    let branch_naming = match value.get("branchNamingMode")?.as_str()? {
        "static" => "Static prefix",
        "semantic" => "Semantic prefix",
        "custom" => "Custom instructions",
        _ => return None,
    };
    Some(Defaults {
        start_remote,
        submodules,
        branch_naming,
    })
}

pub(crate) fn check_defaults(value: &Value) -> Result<(), &'static str> {
    decode(value)
        .map(|_| ())
        .ok_or("The server did not return recognizable worktree defaults.")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Busy(Operation),
    Disconnected,
    Denied,
    Invalid,
    Unavailable,
    SaveUnconfirmed,
    Ready(Defaults),
}

impl State {
    fn from_reply(operation: Operation, reply: Option<Result<Value, RpcError>>) -> Self {
        if let Operation::SaveStartRemote(expected) = operation {
            return match reply.and_then(Result::ok).as_ref().and_then(decode) {
                Some(defaults) if defaults.start_remote == expected => Self::Ready(defaults),
                _ => Self::SaveUnconfirmed,
            };
        }
        match reply {
            Some(Ok(value)) => decode(&value).map_or(Self::Invalid, Self::Ready),
            Some(Err(error)) if error.tag() == Some("EnvironmentAuthorizationError") => {
                Self::Denied
            }
            _ => Self::Unavailable,
        }
    }

    fn notice(self, writable: bool) -> &'static str {
        match self {
            Self::Busy(Operation::Read) => "Reading environment defaults…",
            Self::Busy(Operation::SaveStartRemote(_)) => "Saving the starting-branch preference…",
            Self::Disconnected => "Not connected to an environment.",
            Self::Denied => "This connection cannot read environment settings.",
            Self::Invalid => "The environment did not return recognizable worktree defaults.",
            Self::Unavailable => "Could not read worktree defaults from this environment.",
            Self::Ready(_) if writable => {
                "Environment defaults · Only Start from remote is editable here."
            }
            Self::Ready(_) => "Environment defaults · This connection is read-only.",
            Self::SaveUnconfirmed => {
                "Could not confirm the save. Refresh to see the current value."
            }
        }
    }
}

pub(crate) struct View {
    client: Option<Client>,
    state: State,
    refresh_focus: FocusHandle,
    start_remote_focus: FocusHandle,
    _request: Option<Task<()>>,
}

impl Screen for View {
    const ID: &'static str = "settings-worktrees";
    const TITLE: &'static str = "Worktrees";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let (client, state) = match &app.client {
            None => (None, State::Disconnected),
            Some(client) if client.scopes().holds("orchestration:read") => {
                (Some(client.clone()), State::Unavailable)
            }
            Some(_) => (None, State::Denied),
        };
        let mut view = Self {
            client,
            state,
            refresh_focus: cx.focus_handle(),
            start_remote_focus: cx.focus_handle(),
            _request: None,
        };
        view.begin(Operation::Read, cx);
        view
    }
}

impl View {
    fn writable(&self) -> bool {
        self.client
            .as_ref()
            .is_some_and(|client| client.scopes().holds("settings:write"))
    }

    fn toggle_start_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Ready(defaults) = self.state else {
            return;
        };
        if self.writable() {
            self.begin(Operation::SaveStartRemote(!defaults.start_remote), cx);
            // The editing control disappears while waiting for acknowledgement.
            window.focus(&self.refresh_focus);
        }
    }

    fn begin(&mut self, operation: Operation, cx: &mut Context<Self>) {
        let Some(client) = &self.client else {
            return;
        };
        if matches!(self.state, State::Busy(_)) {
            return;
        }
        if let Operation::SaveStartRemote(expected) = operation
            && (!self.writable()
                || !matches!(self.state, State::Ready(defaults) if defaults.start_remote != expected))
        {
            return;
        }
        let (method, payload) = operation.request();
        let call = client.request(method, payload);
        self.state = State::Busy(operation);
        let timer = cx.background_executor().timer(Duration::from_secs(4));
        self._request = Some(cx.spawn(async move |view, cx| {
            let mut answer = pin!(call.recv());
            let mut deadline = pin!(timer);
            let reply = poll_fn(|cx| match answer.as_mut().poll(cx) {
                Poll::Ready(reply) => Poll::Ready(Some(reply)),
                Poll::Pending => deadline.as_mut().poll(cx).map(|_| None),
            })
            .await;
            let _ = view.update(cx, |view, cx| {
                view.state = State::from_reply(operation, reply);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn start_remote_control(
        &self,
        theme: Theme,
        window: &Window,
        cx: &mut Context<Self>,
        checked: bool,
    ) -> AnyElement {
        let label = if checked { "On" } else { "Off" };
        let text = div().text_size(px(METRICS.text_sm)).child(label);
        if !self.writable() {
            return text.into_any_element();
        }
        let focus = &self.start_remote_focus;
        div()
            .id("settings-worktrees-start-remote")
            .track_focus(focus)
            .tab_stop(true)
            .flex()
            .items_center()
            .gap_2()
            .border_1()
            .border_color(rgba(if focus.is_focused(window) {
                theme.ring
            } else {
                theme.border
            }))
            .rounded(px(METRICS.radius_md))
            .px_2()
            .py_1()
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme.accent)))
            .child(text)
            .child(widgets::switch(theme, checked))
            .on_click(cx.listener(|view, _, window, cx| view.toggle_start_remote(window, cx)))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !event.is_held
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    view.toggle_start_remote(window, cx);
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }

    fn notice(&self, theme: Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep the button (and keyboard focus) during refresh.
        let refresh = self.client.is_some().then(|| {
            let focus = self.refresh_focus.clone();
            div()
                .id("settings-worktrees-refresh")
                .track_focus(&focus)
                .tab_stop(true)
                .px_2()
                .py_1()
                .rounded(px(METRICS.radius_md))
                .text_size(px(METRICS.text_sm))
                .border_1()
                .border_color(rgba(if focus.is_focused(window) {
                    theme.ring
                } else {
                    theme.border
                }))
                .when(!matches!(self.state, State::Busy(_)), |button| {
                    button
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(theme.accent)))
                })
                .child("Refresh")
                .on_click(cx.listener(move |view, _, window, cx| {
                    window.focus(&focus);
                    view.begin(Operation::Read, cx);
                }))
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                    if !event.is_held
                        && event.keystroke.modifiers.number_of_modifiers() == 0
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        view.begin(Operation::Read, cx);
                        cx.stop_propagation();
                    }
                }))
        });
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .px_4()
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(theme.muted_foreground))
            .child(self.state.notice(self.writable()))
            .children(refresh)
    }
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let mut sections = vec![self.notice(theme, window, cx).into_any_element()];
        if let State::Ready(defaults) = self.state {
            let read_value = |value: &'static str| {
                div()
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(theme.foreground))
                    .child(value)
            };
            sections.push(
                widgets::settings_section(
                    theme,
                    "Creation",
                    vec![
                        widgets::settings_row(
                            theme,
                            "Start from remote",
                            "Prefer the latest commit of the tracked remote branch. Fall back to the local branch if the remote branch is missing.",
                            self.start_remote_control(theme, window, cx, defaults.start_remote),
                        ),
                        widgets::settings_row(
                            theme,
                            "Submodules",
                            "How new worktrees populate Git submodules. Projects and their t3.json can override it.",
                            read_value(defaults.submodules),
                        ),
                    ],
                )
                .into_any_element(),
            );
            sections.push(
                widgets::settings_section(
                    theme,
                    "Branches",
                    vec![widgets::settings_row(
                        theme,
                        "Worktree branch naming",
                        "How new worktree branches are named from your first message.",
                        read_value(defaults.branch_naming),
                    )],
                )
                .into_any_element(),
            );
        }
        widgets::settings_page(theme, sections)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_settings_decode_explicit_values_without_retaining_other_fields() {
        let reply = json!({
            "newWorktreesStartFromOrigin": false,
            "worktreeSubmodules": "top-level",
            "branchNamingMode": "custom",
            "branchNameInstructions": "internal instructions",
            "worktreesDirectory": "/private/path"
        });
        assert_eq!(
            State::from_reply(Operation::Read, Some(Ok(reply))),
            State::Ready(Defaults {
                start_remote: false,
                submodules: "Top level only",
                branch_naming: "Custom instructions"
            })
        );
        assert_eq!(
            decode(&json!({
                "newWorktreesStartFromOrigin": true,
                "worktreeSubmodules": null,
                "branchNamingMode": "static"
            }))
            .unwrap()
            .submodules,
            "No environment override"
        );
    }

    #[test]
    fn worktree_settings_save_is_one_boolean_and_requires_exact_confirmation() {
        let operation = Operation::SaveStartRemote(false);
        assert_eq!(
            operation.request(),
            (
                WRITE,
                json!({"patch": {"newWorktreesStartFromOrigin": false}})
            )
        );
        let defaults = |remote| {
            json!({
                "newWorktreesStartFromOrigin": remote,
                "worktreeSubmodules": null,
                "branchNamingMode": "static",
            })
        };
        assert!(matches!(
            State::from_reply(operation, Some(Ok(defaults(false)))),
            State::Ready(Defaults {
                start_remote: false,
                ..
            })
        ));
        for reply in [
            None,
            Some(Ok(defaults(true))),
            Some(Ok(json!({"ok": true}))),
        ] {
            assert_eq!(State::from_reply(operation, reply), State::SaveUnconfirmed);
        }
    }

    #[test]
    fn worktree_settings_do_not_substitute_defaults_for_unknown_replies() {
        for reply in [
            json!({}),
            json!({"newWorktreesStartFromOrigin": "true", "worktreeSubmodules": null, "branchNamingMode": "static"}),
            json!({"newWorktreesStartFromOrigin": true, "branchNamingMode": "static"}),
            json!({"newWorktreesStartFromOrigin": true, "worktreeSubmodules": "new-mode", "branchNamingMode": "static"}),
            json!({"newWorktreesStartFromOrigin": true, "worktreeSubmodules": null, "branchNamingMode": "new-mode"}),
        ] {
            assert_eq!(
                State::from_reply(Operation::Read, Some(Ok(reply))),
                State::Invalid
            );
        }
        assert_eq!(State::from_reply(Operation::Read, None), State::Unavailable);
        assert_eq!(
            State::from_reply(
                Operation::Read,
                Some(Err(RpcError::Failed(json!({
                    "_tag": "EnvironmentAuthorizationError",
                    "message": "internal message"
                }))))
            ),
            State::Denied
        );
    }
}
