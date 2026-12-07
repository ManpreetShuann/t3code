//! Read-only Database slice of the original Settings → Maintenance page.
//! Reads one initial sample from the approved workspace service, then
//! closes the stream. No cleanup, paths, repair commands or error payloads
//! leave the transport, and the screen never opens a local database.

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
        theme::{self, METRICS},
        widgets,
    },
    rpc::{Client, RpcError, StreamEvent},
};

const METHOD: &str = "server.getDatabaseStorage";
const TIMEOUT: Duration = Duration::from_secs(4);
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const GIB: u64 = 1024 * 1024 * 1024;
const MAX_DISCARDED_TEXT: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Storage {
    database: u64,
    reclaimable: u64,
    incremental: bool,
}

impl Storage {
    fn recommend_compaction(self) -> bool {
        !self.incremental && self.reclaimable >= GIB
    }
}

/// Accept the pinned DatabaseStorageStatus and its genuine null sample.
/// The UI has no need for management fields, but validates their shape and
/// size rather than treating an arbitrary object as an authoritative sample.
fn decode_sample(value: &Value) -> Result<Option<Storage>, ()> {
    if value.is_null() {
        return Ok(None);
    }
    let fields = value.as_object().ok_or(())?;
    const KEYS: &[&str] = &[
        "databaseBytes",
        "reclaimableBytes",
        "incrementalVacuumEnabled",
        "compactCommand",
        "canReclaim",
        "reclaimFailure",
    ];
    if !fields.keys().all(|key| KEYS.contains(&key.as_str()))
        || !fields
            .get("compactCommand")
            .and_then(Value::as_str)
            .is_some_and(bounded_text)
        || fields
            .get("canReclaim")
            .is_some_and(|value| !value.is_boolean())
        || fields
            .get("reclaimFailure")
            .is_some_and(|value| !value.as_str().is_some_and(bounded_text))
    {
        return Err(());
    }
    let bytes = |key| {
        fields
            .get(key)
            .and_then(Value::as_u64)
            .filter(|bytes| *bytes <= MAX_SAFE_INTEGER)
            .ok_or(())
    };
    let database = bytes("databaseBytes")?;
    let reclaimable = bytes("reclaimableBytes")?;
    let incremental = fields
        .get("incrementalVacuumEnabled")
        .and_then(Value::as_bool)
        .ok_or(())?;
    if database < reclaimable {
        return Err(());
    }
    Ok(Some(Storage {
        database,
        reclaimable,
        incremental,
    }))
}

fn bounded_text(text: &str) -> bool {
    text.len() <= MAX_DISCARDED_TEXT && !text.contains('\0')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Loading,
    Disconnected,
    Denied,
    Unsupported,
    NoDatabase,
    Invalid,
    Unavailable,
    Ready(Storage),
}

fn sample_state(event: Option<StreamEvent>) -> State {
    match event {
        Some(StreamEvent::Chunk(value)) => match decode_sample(&value) {
            Ok(Some(storage)) => State::Ready(storage),
            Ok(None) => State::NoDatabase,
            Err(()) => State::Invalid,
        },
        Some(StreamEvent::End(Err(ref error)))
            if error.tag() == Some("EnvironmentAuthorizationError") =>
        {
            State::Denied
        }
        Some(StreamEvent::End(Err(RpcError::Died(ref reason))))
            if reason == concat!("Unsupported RPC method: ", "server.getDatabaseStorage") =>
        {
            State::Unsupported
        }
        _ => State::Unavailable,
    }
}

pub(crate) struct View {
    client: Option<Client>,
    state: State,
    refresh_focus: FocusHandle,
    _request: Option<Task<()>>,
}

impl Screen for View {
    const ID: &'static str = "settings-maintenance";
    const TITLE: &'static str = "Maintenance";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let (client, state) = match app.client.as_ref() {
            None => (None, State::Disconnected),
            Some(_) if app.fixture_preview => (None, State::Unsupported),
            Some(client) if client.scopes().holds("orchestration:read") => {
                (Some(client.clone()), State::Unavailable)
            }
            Some(_) => (None, State::Denied),
        };
        let mut view = Self {
            client,
            state,
            refresh_focus: cx.focus_handle(),
            _request: None,
        };
        view.refresh(cx);
        view
    }
}

impl View {
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        if self.state == State::Loading {
            return;
        }
        self.state = State::Loading;
        let stream = client.stream(METHOD, json!({}));
        let timer = cx.background_executor().timer(TIMEOUT);
        self._request = Some(cx.spawn(async move |view, cx| {
            let event = {
                let mut item = pin!(stream.next());
                let mut deadline = pin!(timer);
                poll_fn(|cx| match item.as_mut().poll(cx) {
                    Poll::Ready(event) => Poll::Ready(Some(event)),
                    Poll::Pending => deadline.as_mut().poll(cx).map(|_| None),
                })
                .await
            };
            // Retained settings screens do not leave a subscription running
            // after the first bounded sample, including a null sample.
            drop(stream);
            let _ = view.update(cx, |view, cx| {
                view.state = sample_state(event);
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let refreshable = self.client.is_some() && self.state != State::Loading;
        let refresh = refreshable.then(|| {
            let focus = self.refresh_focus.clone();
            let focus_border = if focus.is_focused(window) {
                theme.ring
            } else {
                theme.border
            };
            div()
                .id("settings-database-refresh")
                .track_focus(&focus)
                .tab_stop(true)
                .px_2()
                .py_1()
                .rounded(px(METRICS.radius_md))
                .border_1()
                .border_color(rgba(focus_border))
                .text_size(px(METRICS.text_sm))
                .cursor_pointer()
                .hover(|style| style.bg(rgba(theme.accent)))
                .child("Refresh")
                .on_click(cx.listener(move |view, _, window, cx| {
                    window.focus(&focus);
                    view.refresh(cx);
                }))
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                    if !event.is_held
                        && event.keystroke.modifiers.number_of_modifiers() == 0
                        && matches!(event.keystroke.key.as_str(), "space" | "enter")
                    {
                        view.refresh(cx);
                        cx.stop_propagation();
                    }
                }))
        });
        let summary = match self.state {
            State::Loading => "Reading database storage…",
            State::Disconnected => "No environment is connected.",
            State::Denied => "This session cannot read database storage.",
            State::Unsupported => "This environment does not provide database storage information.",
            State::NoDatabase => "This environment reported no database storage sample.",
            State::Invalid => "The environment returned invalid database storage information.",
            State::Unavailable => "Database storage could not be read. Refresh to try again.",
            State::Ready(_) => "Storage reported by the connected environment.",
        };
        let mut rows = vec![widgets::settings_row(
            theme,
            "Database storage",
            summary,
            div().children(refresh),
        )];
        if let State::Ready(storage) = self.state {
            let values = format!(
                "Database: {} · Freed pages: {}",
                format_bytes(storage.database),
                format_bytes(storage.reclaimable)
            );
            rows.push(widgets::settings_row(theme, "Space", &values, div()));
            if storage.recommend_compaction() {
                rows.push(widgets::settings_row(
                    theme, "Reclaim freed database space",
                    "The database holds space freed by history cleanup. The native app only reports this; it cannot compact or restart the environment.",
                    div(),
                ));
            }
        }
        widgets::settings_page(
            theme,
            vec![widgets::settings_section(theme, "Database", rows).into_any_element()],
        )
    }
}

fn format_bytes(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    match bytes {
        GIB.. => format!("{:.1} GiB", bytes as f64 / GIB as f64),
        MIB.. => format!("{:.1} MiB", bytes as f64 / MIB as f64),
        _ => format!("{bytes} bytes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "databaseBytes": GIB * 2, "reclaimableBytes":GIB,
            "incrementalVacuumEnabled":false,
            "compactCommand":"discarded, never shown or executed",
            "canReclaim":false
        })
    }

    #[test]
    fn exact_original_recommendation_boundary_and_null() {
        assert_eq!(
            sample_state(Some(StreamEvent::Chunk(Value::Null))),
            State::NoDatabase
        );
        assert!(
            decode_sample(&sample())
                .unwrap()
                .unwrap()
                .recommend_compaction()
        );
        let mut bytes = sample();
        bytes["reclaimableBytes"] = json!(GIB - 1);
        assert!(
            !decode_sample(&bytes)
                .unwrap()
                .unwrap()
                .recommend_compaction()
        );
        let mut incremental = sample();
        incremental["incrementalVacuumEnabled"] = json!(true);
        assert!(
            !decode_sample(&incremental)
                .unwrap()
                .unwrap()
                .recommend_compaction()
        );
    }

    #[test]
    fn rejects_unsafe_values_without_rendering_private_metadata() {
        for (field, value) in [
            ("databaseBytes", json!(MAX_SAFE_INTEGER + 1)),
            ("databaseBytes", json!(GIB - 1)),
            ("reclaimableBytes", json!(-1)),
            ("reclaimableBytes", json!(1.5)),
            ("incrementalVacuumEnabled", json!(null)),
            ("compactCommand", json!("x".repeat(MAX_DISCARDED_TEXT + 1))),
            ("canReclaim", json!("true")),
            ("reclaimFailure", json!(null)),
            ("unknown", json!(0)),
        ] {
            let mut input = sample();
            input[field] = value;
            assert_eq!(
                sample_state(Some(StreamEvent::Chunk(input))),
                State::Invalid,
                "{field}"
            );
        }
        let denied = RpcError::Failed(
            json!({"_tag":"EnvironmentAuthorizationError","message":"discard me"}),
        );
        assert_eq!(
            sample_state(Some(StreamEvent::End(Err(denied)))),
            State::Denied
        );
        assert_eq!(
            sample_state(Some(StreamEvent::End(Err(RpcError::Died(
                "Unsupported RPC method: server.getDatabaseStorage".into()
            ))))),
            State::Unsupported
        );
        assert_eq!(
            sample_state(Some(StreamEvent::End(Err(RpcError::Died(
                "discard me".into(),
            ))))),
            State::Unavailable
        );
        assert_eq!(sample_state(None), State::Unavailable);
    }
}
