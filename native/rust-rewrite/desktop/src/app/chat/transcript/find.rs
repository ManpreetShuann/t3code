//! Server-backed search scoped to the selected transcript.
use super::*;

#[derive(Default)]
pub(super) struct Find {
    thread: Option<String>,
    query: String,
    anchor: Option<String>,
    offset: i64,
    total: Option<usize>,
    entry: Option<String>,
    pending_jump: bool,
    failed: bool,
    task: Option<Task<()>>,
}

impl Transcript {
    pub(crate) fn show_match(
        &mut self,
        thread: &str,
        entry: &str,
        query: &str,
        cx: &mut Context<Self>,
    ) {
        self.find = Find {
            thread: Some(thread.to_owned()),
            query: query.to_owned(),
            entry: Some(entry.to_owned()),
            anchor: Some(entry.to_owned()),
            pending_jump: true,
            total: None,
            ..Default::default()
        };
        self.find_input
            .update(cx, |input, cx| input.set_draft(query, cx));
        cx.notify();
    }

    pub(crate) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.store.read(cx).selected.clone();
        if selected.is_none() {
            return;
        }
        if self.find.thread != selected {
            self.find = Find {
                thread: selected,
                ..Default::default()
            };
            self.find_input
                .update(cx, |input, cx| input.set_draft("", cx));
        }
        self.find_input.read(cx).focus(window);
        cx.notify();
    }

    pub(crate) fn close_find(&mut self, cx: &mut Context<Self>) -> bool {
        if self.find.thread.is_none() {
            return false;
        }
        self.find = Find::default();
        cx.notify();
        true
    }

    pub(super) fn follow_find(&mut self, cx: &mut Context<Self>) {
        if self.find.thread != self.store.read(cx).selected {
            self.close_find(cx);
        }
    }

    pub(super) fn find_step(&mut self, step: i64, cx: &mut Context<Self>) {
        let Some(thread) = self.find.thread.clone() else {
            return;
        };
        let query = self.find_input.read(cx).draft().trim().to_owned();
        let changed = query != self.find.query;
        if !changed && step == 0 {
            return;
        }
        if changed {
            self.find.anchor = None;
        }
        self.find.task = None;
        self.find.offset = if changed || self.find.failed {
            0
        } else {
            self.find.offset + step
        };
        self.find.query = query.clone();
        self.find.failed = false;
        self.find.entry = None;
        cx.notify();
        if query.is_empty() {
            return;
        }
        let Some(client) = self.store.read(cx).client() else {
            self.find.failed = true;
            return;
        };
        let offset = self.find.offset;
        let mut payload = serde_json::json!({"threadId":thread, "query":query, "offset":offset});
        if let Some(entry) = &self.find.anchor {
            payload["start"] = serde_json::json!({"entryId": entry, "occurrence": 0});
        }
        self.find.task = Some(cx.spawn(async move |this, cx| {
            if changed {
                cx.background_executor()
                    .timer(Duration::from_millis(160))
                    .await;
            }
            let reply = client
                .request("orchestration.searchThread", payload)
                .recv()
                .await;
            let _ = this.update(cx, |view, cx| {
                let find = &mut view.find;
                if find.thread.as_ref() != Some(&thread)
                    || find.query != query
                    || find.offset != offset
                {
                    return;
                }
                find.task = None;
                match reply {
                    Ok(result) => {
                        find.anchor = None;
                        find.total = result["totalMatches"].as_u64().map(|value| value as usize);
                        find.offset = result["activeIndex"].as_i64().unwrap_or_default();
                        find.entry = result["match"]["entryId"].as_str().map(str::to_owned);
                        find.pending_jump = true;
                    }
                    Err(_) => find.failed = true,
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn find_target(
        &mut self,
        rows: &[Row],
        has_more: bool,
        cx: &Context<Self>,
    ) -> Option<usize> {
        let entry = self.find.entry.as_deref()?;
        let thread = self.store.read(cx).thread.as_ref()?;
        if Some(&thread.thread_id) != self.find.thread.as_ref() {
            return None;
        }
        let item = thread.ordered_items().into_iter().find(|item| {
            item["messageId"].as_str().or_else(|| item["id"].as_str()) == Some(entry)
        })?;
        let id = item["id"].as_str()?;
        let index = rows.iter().position(|row| {
            row.id() == id
                || matches!(row,
            Row::Work(group) if group.entries.iter().any(|e| e.id == id))
        })?;
        if std::mem::take(&mut self.find.pending_jump) {
            self.scroll
                .scroll_to_top_of_item(index + usize::from(has_more));
        }
        Some(index)
    }

    pub(super) fn find_bar(
        &self,
        missing: bool,
        has_more: bool,
        theme: Theme,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        self.find.thread.as_ref()?;
        let label = if self.find.failed {
            "Search failed".to_owned()
        } else if self.find.task.is_some() {
            "Searching…".to_owned()
        } else if self.find.query.is_empty() {
            String::new()
        } else if self.find.total == Some(0) {
            "No matches".to_owned()
        } else {
            self.find.total.map_or_else(
                || "Message".to_owned(),
                |count| format!("{} of {}", self.find.offset + 1, count),
            )
        };
        let outside = missing && self.find.entry.is_some();
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgba(theme.border))
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .child(icon(Icon::Search, 15., theme.icon_muted))
                .child(div().flex_1().min_w_0().child(self.find_input.clone()))
                .child(label)
                .when(outside && has_more, |bar| {
                    bar.child(
                        widgets::ghost("find-older", "Load older", theme)
                            .on_click(cx.listener(|view, _, _, cx| view.load_older(cx))),
                    )
                })
                .when(outside && !has_more, |bar| bar.child("Hidden row"))
                .child(
                    widgets::ghost("find-previous", "Previous", theme)
                        .on_click(cx.listener(|view, _, _, cx| view.find_step(-1, cx))),
                )
                .child(
                    widgets::ghost("find-next", "Next", theme)
                        .on_click(cx.listener(|view, _, _, cx| view.find_step(1, cx))),
                )
                .child(
                    widgets::ghost("find-close", "Done", theme).on_click(cx.listener(
                        |view, _, _, cx| {
                            view.close_find(cx);
                        },
                    )),
                )
                .into_any_element(),
        )
    }
}
