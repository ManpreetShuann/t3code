use super::*;
use serde_json::json;

pub(super) struct Edit {
    pub(super) key: String,
    input: Entity<Composer>,
    _limit: Subscription,
    removed: HashSet<String>,
}

fn ordinary<'a>(
    runs: impl Iterator<Item = &'a Value>,
    messages: impl Iterator<Item = &'a Value>,
) -> Vec<(&'a str, &'a str)> {
    let mut queued: Vec<_> = runs.filter(|run| run["status"] == "queued").collect();
    if queued.is_empty() {
        return vec![];
    }
    queued.sort_by_key(|run| {
        let ordinal = run["ordinal"].as_u64().unwrap_or_default();
        (run["queuePosition"].as_u64().unwrap_or(ordinal), ordinal)
    });
    let by_id: HashMap<_, _> = messages
        .filter_map(|m| Some((m["id"].as_str()?, m)))
        .collect();
    queued
        .into_iter()
        .filter_map(|run| {
            let m = by_id.get(run["userMessageId"].as_str()?)?;
            if m["role"] != "user"
                || m.get("notification").is_some()
                || m.get("delegatedCompletion").is_some()
            {
                return None;
            }
            Some((run["id"].as_str()?, m["text"].as_str()?))
        })
        .collect()
}

use crate::live::thread::ThreadModel;

fn send_command(thread: &ThreadModel, id: &str) -> Option<Value> {
    if !thread.thread()["archivedAt"].is_null() || !thread.thread()["deletedAt"].is_null() {
        return None;
    }
    if thread.active_run_status().is_none() {
        Some(json!({"type":"queued-run.start", "threadId":thread.thread_id, "runId":id}))
    } else {
        let target = thread.queue_steer_target(id)?;
        Some(
            json!({"type":"queued-message.promote-to-steer", "threadId":thread.thread_id,
            "queuedRunId":id, "targetRunId":target}),
        )
    }
}

impl Transcript {
    pub(crate) fn send_next_queued(&mut self, repeat: bool, cx: &mut Context<Self>) -> bool {
        let Some(thread) = self.store.read(cx).thread.as_ref() else {
            return false;
        };
        let Some((id, _)) = ordinary(thread.runs(), thread.messages())
            .into_iter()
            .next()
        else {
            return false;
        };
        let Some(cmd) = send_command(thread, id) else {
            return false;
        };
        let key = format!("queue-{}-{id}", thread.thread_id);
        if !repeat {
            self.send_queued(key, cmd, cx);
        }
        true
    }

    fn send_queued(&mut self, key: String, mut command: Value, cx: &mut Context<Self>) {
        if self.queue_edit.as_ref().is_some_and(|edit| edit.key == key)
            || self
                .responding
                .iter()
                .any(|request| request.starts_with("queue-"))
        {
            return;
        }
        // Keep the row until the server projects the change, including on rejection.
        command["commandId"] = json!(crate::live::commands::new_id());
        self.dispatch(key, command, cx);
        cx.notify();
    }

    pub(crate) fn edit_last_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(thread) = self.store.read(cx).thread.as_ref() else {
            return false;
        };
        let Some((id, text)) = ordinary(thread.runs(), thread.messages()).pop() else {
            return false;
        };
        let key = format!("queue-{}-{id}", thread.thread_id);
        if self.queue_edit.is_some()
            || self.responding.contains(&key)
            || text.len() > crate::composer::FILE_EDIT_LIMIT
        {
            return false;
        }
        let text = text.to_owned();
        self.begin_edit(key, &text, window, cx);
        true
    }

    fn begin_edit(&mut self, key: String, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(Composer::file_editor);
        let text = if text == crate::live::compose::ATTACHMENT_ONLY_PROMPT {
            ""
        } else {
            text
        };
        input.update(cx, |editor, cx| editor.set_draft(text, cx));
        input.read(cx).focus(window);
        let limit = cx.subscribe(
            &input,
            |view, _, _: &crate::composer::FileEditRejected, cx| {
                view.notice = Some("Queued messages must be text up to 128 KiB.".into());
                cx.notify();
            },
        );
        self.queue_edit = Some(Edit {
            key: key.clone(),
            input,
            _limit: limit,
            removed: HashSet::new(),
        });
        cx.notify();
    }

    pub(super) fn queue_bar(&mut self, theme: Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let thread = self.store.read(cx).thread.as_ref()?;
        let items = ordinary(thread.runs(), thread.messages());
        if self.queue_edit.as_ref().is_some_and(|edit| {
            !items
                .iter()
                .any(|(id, _)| edit.key == format!("queue-{}-{id}", thread.thread_id))
        }) {
            self.queue_edit = None;
        }
        if items.is_empty() {
            return None;
        }
        let mut bar = div()
            .id("queued-messages")
            .flex_shrink_0()
            .max_h(px(160.))
            .overflow_y_scroll()
            .border_t_1()
            .border_color(rgba(theme.border))
            .px_3()
            .py_1()
            .text_xs()
            .text_color(rgba(theme.muted_foreground))
            .child(format!("Queued · {}", items.len()));
        for (i, &(id, text)) in items.iter().enumerate() {
            let key = format!("queue-{}-{id}", thread.thread_id);
            let busy = self.responding.contains(&key);
            let mut row = div()
                .flex()
                .items_center()
                .gap_1()
                .py_1()
                .text_color(rgba(theme.foreground));
            let action = |label: &'static str, kind: &'static str, extra: Value| {
                let key = key.clone();
                let mut cmd = json!({"type":kind,"threadId":thread.thread_id,"runId":id});
                if let Some(fields) = extra.as_object() {
                    cmd.as_object_mut().unwrap().extend(fields.clone());
                }
                widgets::ghost(format!("{key}-{label}"), label, theme).on_click(cx.listener(
                    move |view, _, _, cx| {
                        if view.responding.contains(&key) {
                            return;
                        }
                        let mut command = cmd.clone();
                        command["commandId"] = json!(crate::live::commands::new_id());
                        if kind == "queued-run.edit" {
                            let Some(edit) = view.queue_edit.as_ref().filter(|e| e.key == key)
                            else {
                                return;
                            };
                            let draft = edit.input.read(cx).draft();
                            let has_files = command["attachments"]
                                .as_array()
                                .is_some_and(|files| !files.is_empty());
                            if draft.trim().is_empty() && !has_files
                                || draft.trim_start().starts_with('/')
                            {
                                view.notice =
                                    Some("Enter a message without a slash command.".into());
                                cx.notify();
                                return;
                            }
                            command["text"] = if draft.trim().is_empty() {
                                json!(crate::live::compose::ATTACHMENT_ONLY_PROMPT)
                            } else {
                                json!(draft)
                            };
                        }
                        view.dispatch(key.clone(), command, cx);
                        cx.notify();
                    },
                ))
            };
            if busy {
                row = row.child("Updating…");
            } else if let Some(edit) = self.queue_edit.as_ref().filter(|e| e.key == key) {
                let mut editor = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(edit.input.clone());
                let mut kept = Vec::new();
                let message_id = thread
                    .runs()
                    .find(|run| run["id"] == id)
                    .and_then(|run| run["userMessageId"].as_str());
                let files = thread
                    .messages()
                    .find(|m| message_id.is_some() && m["id"].as_str() == message_id)
                    .and_then(|m| m["attachments"].as_array());
                for file in files.into_iter().flatten() {
                    let Some(file_id) = file["id"].as_str() else {
                        continue;
                    };
                    let removed = edit.removed.contains(file_id);
                    if !removed {
                        kept.push(file.clone());
                    }
                    let name = file["name"].as_str().unwrap_or("Attachment").to_owned();
                    let file_id = file_id.to_owned();
                    let target = key.clone();
                    editor = editor.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(rgba(if removed {
                                        theme.muted_foreground
                                    } else {
                                        theme.foreground
                                    }))
                                    .child(name),
                            )
                            .child(
                                widgets::ghost(
                                    format!("{key}-remove-{file_id}"),
                                    if removed { "Undo" } else { "Remove" },
                                    theme,
                                )
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        if let Some(edit) =
                                            view.queue_edit.as_mut().filter(|e| e.key == target)
                                        {
                                            if !edit.removed.remove(&file_id) {
                                                edit.removed.insert(file_id.clone());
                                            }
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                    );
                }
                let extra = if !edit.removed.is_empty() || !kept.is_empty() {
                    json!({"attachments":kept})
                } else {
                    Value::Null
                };
                row = row
                    .child(editor)
                    .child(action("Save", "queued-run.edit", extra))
                    .child(
                        widgets::ghost(format!("{key}-discard"), "Discard", theme).on_click(
                            cx.listener(|view, _, _, cx| {
                                view.queue_edit = None;
                                cx.notify();
                            }),
                        ),
                    );
            } else {
                let preview = if text.trim().is_empty()
                    || text == crate::live::compose::ATTACHMENT_ONLY_PROMPT
                {
                    "Attachment"
                } else {
                    text.trim()
                };
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(preview.to_owned()),
                );
                if let Some(command) = send_command(thread, id) {
                    let key = key.clone();
                    let label = if command.get("targetRunId").is_some() {
                        "Steer"
                    } else {
                        "Send now"
                    };
                    row = row.child(
                        widgets::ghost(format!("{key}-send"), label, theme).on_click(cx.listener(
                            move |view, _, _, cx| {
                                view.send_queued(key.clone(), command.clone(), cx)
                            },
                        )),
                    );
                }
                if i > 0 {
                    row = row.child(action(
                        "Up",
                        "queued-run.reorder",
                        json!({"beforeRunId":items[i-1].0}),
                    ));
                }
                if i + 1 < items.len() {
                    row = row.child(action(
                        "Down",
                        "queued-run.reorder",
                        json!({"beforeRunId":items.get(i+2).map(|item|item.0)}),
                    ));
                }
                if self.queue_edit.is_none() && text.len() <= crate::composer::FILE_EDIT_LIMIT {
                    let text = text.to_owned();
                    let key = key.clone();
                    row = row.child(
                        widgets::ghost(format!("{key}-edit"), "Edit", theme).on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.begin_edit(key.clone(), &text, window, cx);
                            },
                        )),
                    );
                }
                row = row.child(action("Cancel", "queued-run.cancel", Value::Null));
            }
            bar = bar.child(row);
        }
        Some(bar.into_any_element())
    }
}

#[test]
fn queue_order_skips_automatic_and_finished_messages() {
    let runs = [
        json!({"id":"a","ordinal":1,"queuePosition":3,"userMessageId":"1","status":"queued"}),
        json!({"id":"b","ordinal":2,"userMessageId":"2","status":"queued"}),
        json!({"id":"c","ordinal":3,"userMessageId":"3","status":"queued"}),
        json!({"id":"d","ordinal":4,"userMessageId":"1","status":"completed"}),
    ];
    let messages = [
        json!({"id":"1","text":"first","role":"user"}),
        json!({"id":"2","text":"second","role":"user"}),
        json!({"id":"3","text":"auto","role":"user","notification":{}}),
    ];
    assert_eq!(
        ordinary(runs.iter(), messages.iter()),
        [("b", "second"), ("a", "first")]
    );
}

#[test]
fn steering_is_bound_to_the_running_capable_session_and_stops_on_interrupt() {
    let mut thread = ThreadModel::new("t");
    thread.apply(&json!({"kind":"snapshot","projection":{
        "thread":{"id":"t","activeRunId":"r"},
        "runs":[{"id":"r","status":"running","activeAttemptId":"a","providerThreadId":"p","modelSelection":{"model":"model"}},
                {"id":"q","status":"queued","userMessageId":"m","modelSelection":{"model":"model"}}],
        "messages":[{"id":"m","role":"user","text":"please check","attachments":[]}],
        "providerThreads":[{"id":"p","providerSessionId":"s"}],
        "providerSessions":[{"id":"s","capabilities":{"turns":{"supportsActiveSteering":true}}}],
        "providerTurns":[{"id":"turn","providerThreadId":"p","runAttemptId":"a","status":"running"}]
    }}));
    assert_eq!(
        send_command(&thread, "q"),
        Some(
            json!({"type":"queued-message.promote-to-steer","threadId":"t","queuedRunId":"q","targetRunId":"r"})
        )
    );
    let mut event = |kind: &str, payload: Value| {
        thread.apply(&json!({"kind":"event","event":{"type":kind,"payload":payload}}));
        send_command(&thread, "q")
    };
    assert!(
        event(
            "turn-item.updated",
            json!({"id":"i","runId":"r","type":"run_interrupt_request","status":"pending"})
        )
        .is_none()
    );
    assert!(
        event(
            "turn-item.updated",
            json!({"id":"i","runId":"r","type":"run_interrupt_request","status":"cancelled"})
        )
        .is_some()
    );
    assert!(
        event(
            "provider-session.detached",
            json!({"providerSessionId":"s"})
        )
        .is_none()
    );
    assert!(
        event(
            "provider-session.attached",
            json!({"id":"s","capabilities":{"turns":{"supportsActiveSteering":false}}})
        )
        .is_none()
    );
    assert_eq!(
        event("run.updated", json!({"id":"r","status":"completed"})),
        Some(json!({"type":"queued-run.start","threadId":"t","runId":"q"}))
    );
}
