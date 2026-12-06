//! A read-only view of the two checked-in synthetic launch-thread records.
//! This is not the regular thread route, a live subscription, or a composer.

use std::{
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
    time::Duration,
};

use gpui::{Context, FontWeight, IntoElement, Render, Task, Window, div, prelude::*, px, rgba};
use serde_json::{Value, json};

use crate::{
    app::{
        AppState, Screen,
        theme::{self, METRICS},
    },
    rpc::StreamEvent,
};

const FIXTURE_THREAD: &str = "launch-check-thread";
const FIXTURE: &str = include_str!("../../../../server/fixtures/launch-thread.json");
const INVALID_SAMPLE: &str = "The connection did not return the unmodified sample transcript.";

pub(crate) fn subscription_payload() -> Value {
    json!({
        "threadId": FIXTURE_THREAD,
        "acceptBoundedSnapshot": true,
        "acceptCompactTurnItems": true,
    })
}

/// Accept only the bounded compact snapshot of the checked-in disposable
/// fixture. Our RPC client's stream delivers each Chunk value separately.
pub(crate) fn parse_sample_snapshot(value: &Value) -> Result<[String; 2], &'static str> {
    let expected: Value = serde_json::from_str(FIXTURE).map_err(|_| INVALID_SAMPLE)?;
    let projection = value.get("projection").ok_or(INVALID_SAMPLE)?;
    let rows = projection
        .get("visibleTurnItems")
        .and_then(Value::as_array)
        .ok_or(INVALID_SAMPLE)?;
    let items = expected["turnItems"].as_array().ok_or(INVALID_SAMPLE)?;
    if value.get("kind").and_then(Value::as_str) != Some("snapshot")
        || value.get("snapshotSequence").and_then(Value::as_u64) != Some(2)
        || value.get("latestLocalTurnOrdinal").and_then(Value::as_u64) != Some(2)
        || value.get("hasMoreHistory").and_then(Value::as_bool) != Some(false)
        || value.get("historyCursor") != Some(&Value::Null)
        || value
            .get("turnItemsOmitLocalVisible")
            .and_then(Value::as_bool)
            != Some(true)
        || projection.get("thread") != expected.get("thread")
        || projection["thread"]["id"] != FIXTURE_THREAD
        || !projection["turnItems"]
            .as_array()
            .is_some_and(Vec::is_empty)
        || rows.len() != 2
        || items.len() != 2
    {
        return Err(INVALID_SAMPLE);
    }
    for (index, (row, item)) in rows.iter().zip(items).enumerate() {
        if row.get("position").and_then(Value::as_u64) != Some(index as u64)
            || row.get("visibility").and_then(Value::as_str) != Some("local")
            || row.get("sourceThreadId").and_then(Value::as_str) != Some(FIXTURE_THREAD)
            || row.get("sourceItemId") != item.get("id")
            || row.get("item") != Some(item)
        {
            return Err(INVALID_SAMPLE);
        }
    }
    let user = items[0]["text"].as_str().ok_or(INVALID_SAMPLE)?;
    let assistant = items[1]["text"].as_str().ok_or(INVALID_SAMPLE)?;
    Ok([user.to_owned(), assistant.to_owned()])
}

enum State {
    Loading,
    Ready([String; 2]),
    Unavailable(&'static str),
}

pub(crate) struct View {
    state: State,
    // When the view is destroyed, dropping the task interrupts its subscription.
    _request: Option<Task<()>>,
}

impl View {
    fn unavailable(reason: &'static str) -> Self {
        Self {
            state: State::Unavailable(reason),
            _request: None,
        }
    }
}

impl Screen for View {
    const ID: &'static str = "sample-thread";
    const TITLE: &'static str = "Sample thread";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        if !app.fixture_preview {
            return Self::unavailable(
                "Available only in the disposable read-only fixture preview.",
            );
        }
        let Some(client) = app.client.as_ref() else {
            return Self::unavailable("The disposable fixture server is not connected.");
        };
        if !client.scopes().is_read_only_orchestration() {
            return Self::unavailable("The sample requires an exact read-only session.");
        }
        let stream = client.stream("orchestration.subscribeThread", subscription_payload());
        let timer = cx.background_executor().timer(Duration::from_secs(4));
        let task = cx.spawn(async move |view, cx| {
            let first = {
                let mut item = pin!(stream.next());
                let mut deadline = pin!(timer);
                poll_fn(|cx| match item.as_mut().poll(cx) {
                    Poll::Ready(event) => Poll::Ready(Some(event)),
                    Poll::Pending => deadline.as_mut().poll(cx).map(|_| None),
                })
                .await
            };
            // Snapshots only. Never accept another update, even if the peer
            // sends more frames; this Drop tells the server to interrupt.
            drop(stream);
            let state = match first {
                Some(StreamEvent::Chunk(value)) => match parse_sample_snapshot(&value) {
                    Ok(lines) => State::Ready(lines),
                    Err(reason) => State::Unavailable(reason),
                },
                Some(StreamEvent::End(_)) => {
                    State::Unavailable("The disposable fixture did not provide a snapshot.")
                }
                None => State::Unavailable("The sample request timed out."),
            };
            let _ = view.update(cx, |view, cx| {
                view.state = state;
                cx.notify();
            });
        });
        Self {
            state: State::Loading,
            _request: Some(task),
        }
    }
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let content = match &self.state {
            State::Loading => div()
                .text_color(rgba(theme.muted_foreground))
                .child("Loading the sample transcript…"),
            State::Unavailable(reason) => div()
                .text_color(rgba(theme.muted_foreground))
                .child(*reason),
            State::Ready(lines) => div().flex().flex_col().gap_4().children(
                ["Sample user", "Sample assistant"]
                    .into_iter()
                    .zip(lines)
                    .map(|(speaker, text)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_4()
                            .rounded(px(METRICS.radius_lg))
                            .border_1()
                            .border_color(rgba(theme.border))
                            .bg(rgba(theme.message_surface))
                            .text_color(rgba(theme.message_foreground))
                            .child(
                                div()
                                    .text_size(px(METRICS.text_xs))
                                    .text_color(rgba(theme.muted_foreground))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(speaker),
                            )
                            .child(div().text_size(px(METRICS.text_base)).child(text.clone()))
                    }),
            ),
        };
        div()
            .id("sample-thread-scroll")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .bg(rgba(theme.background))
            .text_color(rgba(theme.foreground))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(768.))
                    .mx_auto()
                    .px_4()
                    .py_6()
                    .gap_4()
                    .child(
                        div()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child("Synthetic sample · Read only"),
                    )
                    .child(
                        div()
                            .text_size(px(METRICS.text_lg))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Release launch check"),
                    )
                    .child(content),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let rows = fixture["turnItems"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(position, item)| {
                json!({
                    "position":position, "visibility":"local", "sourceThreadId":FIXTURE_THREAD,
                    "sourceItemId":item["id"], "item":item,
                })
            })
            .collect::<Vec<_>>();
        json!({
            "kind":"snapshot","snapshotSequence":2,"latestLocalTurnOrdinal":2,
            "hasMoreHistory":false,"historyCursor":null,"turnItemsOmitLocalVisible":true,
            "projection":{"thread":fixture["thread"],"visibleTurnItems":rows,"turnItems":[]},
        })
    }

    #[test]
    fn matches_the_bounded_compact_seed_exactly() {
        assert_eq!(
            subscription_payload(),
            json!({"threadId":FIXTURE_THREAD,"acceptBoundedSnapshot":true,"acceptCompactTurnItems":true})
        );
        assert_eq!(
            parse_sample_snapshot(&sample()).unwrap(),
            [
                "Does the release open?",
                "The release opens and shows this thread."
            ]
        );
    }

    #[test]
    fn rejects_wrong_scope_mutated_lines_nonlocal_or_overlapping_items() {
        let mut value = sample();
        value["projection"]["thread"]["id"] = json!("not-the-fixture");
        assert!(parse_sample_snapshot(&value).is_err());
        let mut value = sample();
        value["projection"]["visibleTurnItems"][0]["item"]["text"] = json!("not seed text");
        assert!(parse_sample_snapshot(&value).is_err());
        let mut value = sample();
        value["projection"]["visibleTurnItems"][0]["visibility"] = json!("inherited");
        assert!(parse_sample_snapshot(&value).is_err());
        let mut value = sample();
        value["projection"]["visibleTurnItems"]
            .as_array_mut()
            .unwrap()
            .swap(0, 1);
        assert!(parse_sample_snapshot(&value).is_err());
        let mut value = sample();
        value["projection"]["turnItems"] = json!([{}]);
        assert!(parse_sample_snapshot(&value).is_err());
    }

    #[test]
    fn rejects_non_snapshot_unbounded_and_paginated_replies() {
        assert!(parse_sample_snapshot(&json!({"kind":"synchronized"})).is_err());
        let mut value = sample();
        value["turnItemsOmitLocalVisible"] = json!(false);
        assert!(parse_sample_snapshot(&value).is_err());
        let mut value = sample();
        value["snapshotSequence"] = json!(3);
        value["hasMoreHistory"] = json!(true);
        value["historyCursor"] = json!("future-page");
        assert!(parse_sample_snapshot(&value).is_err());
    }
}
