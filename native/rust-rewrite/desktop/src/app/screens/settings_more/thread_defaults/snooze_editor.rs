//! Threads → Snooze. Keep a local draft while server acknowledgements are in flight.
use super::*;
use crate::app::logic::snooze::{
    self, DEFAULT_PRESETS, Day, MAX_PRESET_MINUTES, MAX_PRESETS, PresetSetting as Preset, WEEKDAYS,
};
use crate::composer::{Composer, SendRequested};
use std::collections::HashSet;

const WHEN: [&str; MAX_PRESETS] = [
    "when0", "when1", "when2", "when3", "when4", "when5", "when6", "when7",
];
const UNIT: [&str; MAX_PRESETS] = [
    "unit0", "unit1", "unit2", "unit3", "unit4", "unit5", "unit6", "unit7",
];

struct Row {
    preset: Preset,
    minutes: i64,
    unit: i64,
    time: (u8, u8),
    input: Entity<Composer>,
    _subscription: gpui::Subscription,
}

pub(in super::super) struct SnoozeEditor {
    rows: Vec<Row>,
    saving: bool,
}

fn day_name(day: Day) -> &'static str {
    match day {
        Day::Today => "Today",
        Day::Tomorrow => "Tomorrow",
        Day::Weekday(i) => WEEKDAYS[i as usize],
    }
}

fn patch(values: &[Preset]) -> Value {
    let entries = values.iter().map(|item| match *item {
        Preset::After {minutes} => json!({"kind":"after", "minutes":minutes}),
        Preset::At {day,hour,minute} => json!({"kind":"at","day":day_name(day).to_lowercase(),"time":format!("{hour:02}:{minute:02}")}),
    }).collect::<Vec<_>>();
    json!({"snoozePresets":entries})
}

fn next_candidate(values: &[Preset]) -> Option<Preset> {
    DEFAULT_PRESETS
        .into_iter()
        .chain([
            Preset::After { minutes: 30 },
            Preset::At {
                day: Day::Weekday(6),
                hour: 9,
                minute: 0,
            },
            Preset::After { minutes: 1440 },
        ])
        .find(|p| !values.contains(p))
}

fn is_default(values: &[Preset]) -> bool {
    values.len() == DEFAULT_PRESETS.len() && DEFAULT_PRESETS.iter().all(|p| values.contains(p))
}

fn units(unit: i64, amount: i64) -> String {
    let name = match unit {
        1440 => "day",
        60 => "hour",
        _ => "minute",
    };
    format!("{name}{}", if amount == 1 { "" } else { "s" })
}

impl Row {
    fn new(preset: Preset, cx: &mut Context<View>) -> Self {
        let (minutes, time) = match preset {
            Preset::After { minutes } => (minutes, (9, 0)),
            Preset::At { hour, minute, .. } => (60, (hour, minute)),
        };
        let unit = if minutes % 1440 == 0 {
            1440
        } else if minutes % 60 == 0 {
            60
        } else {
            1
        };
        let input = cx.new(|cx| Composer::search("", cx));
        let subscription = cx.subscribe(&input, |view, field, _: &SendRequested, cx| {
            view.commit_snooze(&field, 0, cx);
        });
        let row = Self {
            preset,
            minutes,
            time,
            unit,
            input,
            _subscription: subscription,
        };
        row.refresh(cx);
        row
    }

    fn text(&self) -> String {
        match self.preset {
            Preset::After { .. } => (self.minutes / self.unit).to_string(),
            Preset::At { hour, minute, .. } => format!("{hour:02}:{minute:02}"),
        }
    }

    fn refresh(&self, cx: &mut Context<View>) {
        let text = self.text();
        if self.input.read(cx).draft() != text {
            self.input
                .update(cx, |field, cx| field.set_draft(&text, cx));
        }
    }

    fn commit(&mut self, step: i64, cx: &mut Context<View>) {
        let draft = self.input.read(cx).draft().trim();
        match self.preset {
            Preset::After { .. } => {
                let amount = draft.parse::<i64>().unwrap_or(self.minutes / self.unit);
                self.minutes = amount
                    .saturating_add(step)
                    .clamp(1, MAX_PRESET_MINUTES / self.unit)
                    * self.unit;
                self.preset = Preset::After {
                    minutes: self.minutes,
                };
            }
            Preset::At { day, .. } => {
                if let Some((h, m)) = snooze::parse_time(draft).filter(|&(h, m)| h < 24 && m < 60) {
                    self.time = (h as u8, m as u8);
                    self.preset = Preset::At {
                        day,
                        hour: self.time.0,
                        minute: self.time.1,
                    };
                }
            }
        }
        self.refresh(cx);
    }
}

impl SnoozeEditor {
    fn new(mut values: Vec<Preset>, cx: &mut Context<View>) -> Self {
        let clock = snooze::system_clock();
        values.sort_by_key(|p| {
            snooze::resolve_preset(*p, clock).map_or(i64::MAX, |v| v.snoozed_until)
        });
        Self {
            rows: values.into_iter().map(|p| Row::new(p, cx)).collect(),
            saving: false,
        }
    }

    fn values(&self) -> Vec<Preset> {
        self.rows.iter().map(|r| r.preset).collect()
    }
}

impl View {
    fn commit_snooze(&mut self, field: &Entity<Composer>, step: i64, cx: &mut Context<Self>) {
        let Some(row) = self
            .snooze_editor
            .as_mut()
            .and_then(|e| e.rows.iter_mut().find(|r| &r.input == field))
        else {
            return;
        };
        let before = row.preset;
        row.commit(step, cx);
        if before != row.preset {
            self.save_snooze(cx);
        }
    }

    // Coalesce steps into one pending draft. A slow first RPC must never revert a second edit.
    fn save_snooze(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(editor) = self.snooze_editor.as_mut() else {
            return;
        };
        if editor.saving {
            return;
        }
        let values = editor.values();
        let patch = patch(&values);
        if !self.can_write(&patch) {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.problem = None;
        self.snooze_editor.as_mut().unwrap().saving = true;
        let (tag, body) = server_settings::update_request(patch);
        let call = client.request(tag, body);
        self.work.push(cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                match answer {
                    Ok(saved) => {
                        view.settings = saved;
                        if let Some(editor) = view.snooze_editor.as_mut() {
                            editor.saving = false;
                            if editor.values() != values {
                                view.save_snooze(cx);
                            }
                        }
                    }
                    Err(error) => {
                        view.snooze_editor = None;
                        view.problem = Some(error.message());
                    }
                }
                cx.notify();
            });
        }));
    }

    fn snooze_select(
        &self,
        index: usize,
        unit: bool,
        theme: Theme,
        writable: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let row = &self.snooze_editor.as_ref().unwrap().rows[index];
        let amount = row.minutes / row.unit;
        let (id, width, options, label) = if unit {
            (
                UNIT[index],
                112.,
                [1, 60, 1440]
                    .into_iter()
                    .map(|n| (units(n, amount), json!(n)))
                    .collect::<Vec<_>>(),
                units(row.unit, amount),
            )
        } else {
            let options = std::iter::once("After")
                .chain(["Today", "Tomorrow"])
                .chain(WEEKDAYS)
                .map(|day| (day.to_owned(), json!(day)))
                .collect();
            (
                WHEN[index],
                128.,
                options,
                match row.preset {
                    Preset::After { .. } => "After",
                    Preset::At { day, .. } => day_name(day),
                }
                .to_owned(),
            )
        };
        choice_menu(
            id,
            options,
            label,
            width,
            writable,
            theme,
            self.dropdown,
            |view: &mut View| &mut view.dropdown,
            move |view, choice, cx| {
                let Some(row) = view
                    .snooze_editor
                    .as_mut()
                    .and_then(|editor| editor.rows.get_mut(index))
                else {
                    return;
                };
                if let Some(unit) = choice.as_i64() {
                    row.minutes = (row.minutes / row.unit * unit).min(MAX_PRESET_MINUTES);
                    row.unit = unit;
                    row.preset = Preset::After {
                        minutes: row.minutes,
                    };
                } else {
                    let day = match choice.as_str() {
                        Some("After") => None,
                        Some("Today") => Some(Day::Today),
                        Some("Tomorrow") => Some(Day::Tomorrow),
                        Some(day) => WEEKDAYS
                            .iter()
                            .position(|&d| d == day)
                            .map(|n| Day::Weekday(n as u8)),
                        _ => return,
                    };
                    row.preset = day.map_or(
                        Preset::After {
                            minutes: row.minutes,
                        },
                        |day| Preset::At {
                            day,
                            hour: row.time.0,
                            minute: row.time.1,
                        },
                    );
                }
                row.refresh(cx);
                view.save_snooze(cx);
            },
            cx,
        )
    }

    pub(super) fn snooze_section(&mut self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.snooze_editor.is_none() {
            self.snooze_editor = Some(SnoozeEditor::new(
                snooze::presets_from_settings(&self.settings),
                cx,
            ));
        }
        let editor = self.snooze_editor.as_ref().unwrap();
        let values = editor.values();
        let writable = self.can_write(&patch(&values));
        let clock = snooze::system_clock();
        let mut ids = HashSet::new();
        let mut wakes = HashSet::new();
        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px_4()
            .pb_4()
            .text_xs()
            .text_color(rgba(theme.muted_foreground));
        for (i, row) in editor.rows.iter().enumerate() {
            let preview = match snooze::resolve_preset(row.preset, clock) {
                None => "Passed for today".to_owned(),
                Some(item) if !ids.insert(item.id.clone()) => {
                    "Duplicate of an option above".to_owned()
                }
                Some(item) if !wakes.insert(item.snoozed_until / 60000) => {
                    "Same time as an option above".to_owned()
                }
                Some(item) => format!("{}   {}", item.label, item.when_label),
            };
            let step = |delta: i64| {
                let input = row.input.clone();
                div()
                    .id((
                        if delta < 0 {
                            "less-snooze"
                        } else {
                            "more-snooze"
                        },
                        i,
                    ))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .rounded_md()
                    .when(writable, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.bg(rgba(theme.accent)))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.commit_snooze(&input, delta, cx)
                            }))
                    })
                    .child(if delta < 0 { "−" } else { "+" })
            };
            let after = matches!(row.preset, Preset::After { .. });
            let input = row.input.clone();
            let field = div()
                .id(("snooze-field", i))
                .flex()
                .items_center()
                .h(px(28.))
                .w(px(if after { 112. } else { 128. }))
                .border_1()
                .border_color(rgba(theme.input))
                .rounded_md()
                .text_color(rgba(theme.foreground))
                .when(after, |f| f.child(step(-1)))
                .when(writable, |f| {
                    f.child(div().px_1().min_w_0().flex_1().child(input.clone()))
                        .on_mouse_down_out(
                            cx.listener(move |view, _, _, cx| view.commit_snooze(&input, 0, cx)),
                        )
                        .on_key_down(cx.listener({
                            let input = row.input.clone();
                            move |view, event: &gpui::KeyDownEvent, _, cx| {
                                if event.keystroke.key == "tab" {
                                    view.commit_snooze(&input, 0, cx);
                                }
                            }
                        }))
                })
                .when(!writable, |f| {
                    f.child(div().flex_1().text_center().child(row.text()))
                })
                .when(after, |f| f.child(step(1)));
            list = list.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(self.snooze_select(i, false, theme, writable, cx))
                    .when(!after, |el| el.child("at"))
                    .child(field)
                    .when(after, |el| {
                        el.child(self.snooze_select(i, true, theme, writable, cx))
                    })
                    .child(div().flex_1().min_w(px(112.)).text_right().child(preview))
                    .child(
                        div()
                            .id(("remove-snooze", i))
                            .size(px(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .when(writable, |el| {
                                el.cursor_pointer()
                                    .hover(|s| s.bg(rgba(theme.accent)))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if let Some(editor) = view.snooze_editor.as_mut() {
                                            editor.rows.remove(i);
                                            view.dropdown = None;
                                            view.save_snooze(cx);
                                        }
                                    }))
                            })
                            .child(icon(Icon::X, 14., theme.icon_muted)),
                    ),
            );
        }
        let menu = snooze::resolve_presets(&values, clock)
            .into_iter()
            .filter(|p| p.id != "indefinite")
            .map(|p| p.label)
            .collect::<Vec<_>>();
        list = list.child(if menu.is_empty() {
            "Menus offer only Custom…".to_owned()
        } else {
            format!("Menu now: {}", menu.join(" · "))
        });
        let full = values.len() >= MAX_PRESETS;
        list = list.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("add-snooze")
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .h(px(26.))
                        .rounded_md()
                        .when(!full && writable, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(rgba(theme.accent)))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Some(editor) = view.snooze_editor.as_mut()
                                        && editor.rows.len() < MAX_PRESETS
                                        && let Some(preset) = next_candidate(&editor.values())
                                    {
                                        editor.rows.push(Row::new(preset, cx));
                                        view.save_snooze(cx);
                                    }
                                }))
                        })
                        .when(full || !writable, |el| el.opacity(0.5))
                        .child(icon(Icon::Plus, 14., theme.icon_muted))
                        .child("Add option"),
                )
                .when(full, |el| el.child("Up to 8 options")),
        );
        let reset = div().when(writable && !is_default(&values), |el| {
            el.child(
                div()
                    .id("reset-snooze")
                    .size(px(28.))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .hover(|s| s.bg(rgba(theme.accent)))
                    .child(icon(Icon::RotateCcw, 14., theme.icon_muted))
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(editor) = view.snooze_editor.as_mut() {
                            editor.rows = SnoozeEditor::new(DEFAULT_PRESETS.to_vec(), cx).rows;
                            view.dropdown = None;
                            view.save_snooze(cx);
                        }
                    })),
            )
        });
        let header = widgets::settings_row(
            theme,
            "Snooze options",
            "Choices in every snooze menu, listed soonest first. Weekdays mean the next one after today.",
            reset,
        );
        widgets::settings_section(
            theme,
            "Snooze",
            vec![
                div()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(list.id("snooze-list").on_mouse_down_out(cx.listener(
                        |view, _, _, cx| {
                            // Choice popups are portaled. Settling during a menu click could
                            // redirect the pending choice to the row that took its place.
                            if view.dropdown.is_some() {
                                return;
                            }
                            let Some(editor) = view.snooze_editor.as_mut() else {
                                return;
                            };
                            let before = editor.values();
                            let clock = snooze::system_clock();
                            editor.rows.sort_by_key(|row| {
                                snooze::resolve_preset(row.preset, clock)
                                    .map_or(i64::MAX, |item| item.snoozed_until)
                            });
                            if editor.values() != before {
                                cx.notify();
                            }
                        },
                    )))
                    .into_any_element(),
            ],
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn candidates_and_patch_match_the_thread_menu() {
        let mut values = Vec::new();
        for _ in 0..MAX_PRESETS {
            let next = next_candidate(&values).unwrap();
            values.push(next);
            assert_eq!(snooze::presets_from_settings(&patch(&values)), values);
        }
        assert_eq!(&values[..5], &DEFAULT_PRESETS);
        assert_eq!(next_candidate(&values), None);
        assert_eq!(snooze::presets_from_settings(&patch(&[])), Vec::new());
    }
    #[test]
    fn reset_ignores_display_sort_but_checks_duplicates() {
        let mut values = DEFAULT_PRESETS;
        values.reverse();
        assert!(is_default(&values));
        values[0] = values[1];
        assert!(!is_default(&values));
    }
}
