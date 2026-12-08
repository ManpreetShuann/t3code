//! Native Repositories section from the original Source Control settings route.
//! The only write is a scalar preference. This screen never runs Git, contacts a
//! source control host, or changes per-project settings or credentials.

use std::{
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
    time::Duration,
};

use gpui::{
    Context, FocusHandle, IntoElement, KeyDownEvent, Render, Task, Window, div, prelude::*, px,
    rgba,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MergeMethod {
    LastSelected,
    MergeCommit,
    Squash,
    Rebase,
    FastForward,
}

impl MergeMethod {
    const CHOICES: [Self; 4] = [
        Self::LastSelected,
        Self::MergeCommit,
        Self::Squash,
        Self::Rebase,
    ];

    fn decode(value: &Value) -> Option<Self> {
        Some(match value {
            Value::Null => Self::LastSelected,
            value => match value.as_str()? {
                "merge" => Self::MergeCommit,
                "squash" => Self::Squash,
                "rebase" => Self::Rebase,
                "fast-forward" => Self::FastForward,
                _ => return None,
            },
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::LastSelected => "Last selected",
            Self::MergeCommit => "Merge commit",
            Self::Squash => "Squash",
            Self::Rebase => "Rebase",
            Self::FastForward => "Fast-forward (set on server)",
        }
    }

    /// The original picker offers only these four options. A read can still
    /// report other valid server values without making them writable here.
    fn patch(self) -> Option<Value> {
        let value = match self {
            Self::LastSelected => Value::Null,
            Self::MergeCommit => json!("merge"),
            Self::Squash => json!("squash"),
            Self::Rebase => json!("rebase"),
            Self::FastForward => return None,
        };
        Some(json!({"patch": {"pullRequestMergeMethod": value}}))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Defaults {
    automatic_pull: bool,
    remove_agent_credit: bool,
    merge: MergeMethod,
}

impl Defaults {
    fn decode(value: &Value) -> Option<Self> {
        Some(Self {
            automatic_pull: value.get("defaultAutoPull")?.as_bool()?,
            remove_agent_credit: value.get("removeAgentCreditsOnMerge")?.as_bool()?,
            merge: MergeMethod::decode(value.get("pullRequestMergeMethod")?)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Read,
    Save(MergeMethod),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Disconnected,
    Denied,
    Busy(Operation),
    Ready(Defaults),
    ReadUnavailable,
    SaveUnconfirmed,
}

impl State {
    fn finished(operation: Operation, reply: Option<Result<Value, RpcError>>) -> Self {
        let defaults = reply
            .and_then(Result::ok)
            .as_ref()
            .and_then(Defaults::decode);
        match (operation, defaults) {
            (Operation::Read, Some(defaults)) => Self::Ready(defaults),
            (Operation::Save(expected), Some(defaults)) if expected == defaults.merge => {
                Self::Ready(defaults)
            }
            (Operation::Read, None) => Self::ReadUnavailable,
            (Operation::Save(_), _) => Self::SaveUnconfirmed,
        }
    }

    fn notice(self, writable: bool) -> &'static str {
        match self {
            Self::Disconnected => "Not connected to an environment.",
            Self::Denied => "This connection cannot read environment settings.",
            Self::Busy(Operation::Read) => "Reading repository defaults…",
            Self::Busy(Operation::Save(_)) => "Saving the default merge method…",
            Self::Ready(_) if writable => {
                "Environment defaults · Only the merge preference can be edited here."
            }
            Self::Ready(_) => "Environment defaults · This connection is read-only.",
            Self::ReadUnavailable => "Could not read repository defaults. Refresh to try again.",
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
    open_focus: FocusHandle,
    choice_focus: [FocusHandle; MergeMethod::CHOICES.len()],
    choosing: bool,
    _request: Option<Task<()>>,
}

impl Screen for View {
    const ID: &'static str = "settings-source-control";
    const TITLE: &'static str = "Source control";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let (client, state) = match &app.client {
            None => (None, State::Disconnected),
            Some(client) if client.scopes().holds("orchestration:read") => {
                (Some(client.clone()), State::ReadUnavailable)
            }
            Some(_) => (None, State::Denied),
        };
        let mut view = Self {
            client,
            state,
            refresh_focus: cx.focus_handle(),
            open_focus: cx.focus_handle(),
            choice_focus: std::array::from_fn(|_| cx.focus_handle()),
            choosing: false,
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

    fn begin(&mut self, operation: Operation, cx: &mut Context<Self>) {
        let Some(client) = &self.client else {
            return;
        };
        if matches!(self.state, State::Busy(_)) {
            return;
        }
        let (method, payload) = match operation {
            Operation::Read => (READ, json!({})),
            Operation::Save(selected) => {
                let State::Ready(defaults) = self.state else {
                    return;
                };
                if !self.writable() || selected == defaults.merge {
                    return;
                }
                let Some(payload) = selected.patch() else {
                    return;
                };
                (WRITE, payload)
            }
        };
        let call = client.request(method, payload);
        self.state = State::Busy(operation);
        self.choosing = false;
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
                view.state = State::finished(operation, reply);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.choosing {
            return;
        }
        let Some(method) = MergeMethod::CHOICES.get(index).copied() else {
            return;
        };
        self.choosing = false;
        self.begin(Operation::Save(method), cx);
        // The chooser is removed immediately. Move focus to the persistent
        // Refresh control while the new value is being confirmed.
        if matches!(self.state, State::Busy(_)) {
            window.focus(&self.refresh_focus);
        } else {
            window.focus(&self.open_focus);
        }
        cx.notify();
    }

    fn toggle_choices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Ready(_)) || !self.writable() {
            return;
        }
        self.choosing = !self.choosing;
        // Keep the trigger focused so Tab enters the list and Escape returns.
        window.focus(&self.open_focus);
        cx.notify();
    }
}

fn activate(event: &KeyDownEvent) -> bool {
    !event.is_held
        && event.keystroke.modifiers.number_of_modifiers() == 0
        && matches!(event.keystroke.key.as_str(), "enter" | "space")
}

fn cancel(event: &KeyDownEvent) -> bool {
    !event.is_held
        && event.keystroke.modifiers.number_of_modifiers() == 0
        && event.keystroke.key == "escape"
}

fn button(
    theme: Theme,
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    focus: &FocusHandle,
    window: &Window,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .track_focus(focus)
        .tab_stop(true)
        .rounded(px(METRICS.radius_md))
        .px_2()
        .py_1()
        .text_size(px(METRICS.text_sm))
        .border_1()
        .border_color(rgba(if focus.is_focused(window) {
            theme.ring
        } else {
            theme.border
        }))
        .cursor_pointer()
        .hover(|style| style.bg(rgba(theme.accent)))
        .child(label)
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let read_value = |label| div().text_size(px(METRICS.text_sm)).child(label);
        let refresh = self.client.is_some().then(|| {
            button(
                theme,
                "source-control-refresh",
                "Refresh",
                &self.refresh_focus,
                window,
            )
            .on_click(cx.listener(|view, _, window, cx| {
                window.focus(&view.refresh_focus);
                view.begin(Operation::Read, cx);
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if activate(event) {
                    view.begin(Operation::Read, cx);
                    cx.stop_propagation();
                }
            }))
        });
        let notice = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .px_4()
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(theme.muted_foreground))
            .child(self.state.notice(self.writable()))
            .children(refresh);
        let mut sections = vec![notice.into_any_element()];
        if let State::Ready(defaults) = self.state {
            let merge_control = if self.writable() {
                button(
                    theme,
                    "source-control-merge-picker",
                    defaults.merge.label(),
                    &self.open_focus,
                    window,
                )
                .on_click(cx.listener(|view, _, window, cx| view.toggle_choices(window, cx)))
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    if activate(event) || (view.choosing && cancel(event)) {
                        view.toggle_choices(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .into_any_element()
            } else {
                read_value(defaults.merge.label()).into_any_element()
            };
            let mut rows = vec![
                widgets::settings_row(
                    theme,
                    "Automatically pull",
                    "Keeps the default branch current when the checkout has no local changes or commits. Projects can override it.",
                    read_value(if defaults.automatic_pull { "On" } else { "Off" }),
                ),
                widgets::settings_row(
                    theme,
                    "Remove agent credits when merging",
                    "Remove recognized agent credit lines from merge and squash messages on hosts that support it, keeping human co-authors.",
                    read_value(if defaults.remove_agent_credit {
                        "On"
                    } else {
                        "Off"
                    }),
                ),
                widgets::settings_row(
                    theme,
                    "Default merge method",
                    "Choose which method pull requests start with. Changing the default does not merge a pull request.",
                    merge_control,
                ),
            ];
            if self.choosing && self.writable() {
                let options =
                    MergeMethod::CHOICES
                        .into_iter()
                        .enumerate()
                        .map(|(index, method)| {
                            button(
                                theme,
                                ("source-control-method", index),
                                method.label(),
                                &self.choice_focus[index],
                                window,
                            )
                            .when(method == defaults.merge, |option| {
                                option.bg(rgba(theme.accent))
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.choose(index, window, cx)
                            }))
                            .on_key_down(cx.listener(
                                move |view, event: &KeyDownEvent, window, cx| {
                                    if activate(event) {
                                        view.choose(index, window, cx);
                                    } else if cancel(event) {
                                        view.toggle_choices(window, cx);
                                    } else {
                                        return;
                                    }
                                    cx.stop_propagation();
                                },
                            ))
                        });
                rows.push(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap_2()
                        .px_4()
                        .py_3()
                        .children(options)
                        .into_any_element(),
                );
            }
            sections
                .push(widgets::settings_section(theme, "Repositories", rows).into_any_element());
        }
        widgets::settings_page(theme, sections)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(method: Value) -> Value {
        json!({
            "defaultAutoPull": true,
            "removeAgentCreditsOnMerge": false,
            "pullRequestMergeMethod": method,
            "sourceControlHosts": {"private": {"token": "not projected"}}
        })
    }

    #[test]
    fn source_control_draws_only_explicit_valid_server_values() {
        assert_eq!(
            Defaults::decode(&sample(json!("fast-forward"))),
            Some(Defaults {
                automatic_pull: true,
                remove_agent_credit: false,
                merge: MergeMethod::FastForward,
            })
        );
        assert_eq!(Defaults::decode(&sample(json!("other"))), None);
        assert_eq!(
            Defaults::decode(&json!({ "pullRequestMergeMethod": null })),
            None
        );
    }

    #[test]
    fn source_control_write_is_exactly_one_scalar_and_can_reset() {
        for (method, wire) in MergeMethod::CHOICES.into_iter().zip([
            Value::Null,
            json!("merge"),
            json!("squash"),
            json!("rebase"),
        ]) {
            assert_eq!(
                method.patch(),
                Some(json!({"patch": {"pullRequestMergeMethod":wire}}))
            );
        }
        assert_eq!(MergeMethod::FastForward.patch(), None);
    }

    #[test]
    fn source_control_save_is_only_confirmed_by_the_requested_server_value() {
        let save = Operation::Save(MergeMethod::Squash);
        assert_eq!(State::finished(save, None), State::SaveUnconfirmed);
        assert_eq!(
            State::finished(save, Some(Ok(sample(json!("merge"))))),
            State::SaveUnconfirmed
        );
        assert!(matches!(
            State::finished(save, Some(Ok(sample(json!("squash"))))),
            State::Ready(Defaults {
                merge: MergeMethod::Squash,
                ..
            })
        ));
    }
}
