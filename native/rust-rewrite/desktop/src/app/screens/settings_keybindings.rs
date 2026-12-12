//! Search pinned defaults. Explicit scratch-owner sessions may edit inert
//! scratch overrides without involving the original config or key dispatcher.

mod scratch;

use crate::{
    app::{
        AppState, Screen,
        chat::style::{fonts, with_alpha},
        icons::{Icon, icon},
        theme::{self, METRICS, Theme},
        widgets,
    },
    composer::Composer,
    fixture_keybindings_data,
    rpc::Client,
};
use gpui::{
    AnyElement, Context, ElementId, Entity, FocusHandle, IntoElement, KeyDownEvent, Render, Window,
    div, prelude::*, px, rgba,
};
use scratch::{Catalog, Intent, Rule};
use serde_json::{Value, json};
use std::rc::Rc;

pub(crate) const GROUPS: [(&str, &[&str]); 8] = [
    (
        "Navigation",
        &[
            "navigation",
            "sidebar",
            "rightPanel",
            "commandPalette",
            "filePicker",
            "projectSearch",
            "editor",
        ],
    ),
    ("Threads", &["thread", "chat", "pullRequest"]),
    ("Composer", &["composer", "modelPicker"]),
    ("Terminal", &["terminal"]),
    ("Preview & diff", &["preview", "diff"]),
    ("Appearance", &["theme", "appearance", "themeEditor"]),
    ("Project scripts", &["script"]),
    ("Other", &[]),
];
const USAGE_ORDER: &[&str] = &[
    "usage.open",
    "usage.cost",
    "usage.tokens",
    "usage.limits",
    "usage.period.day",
    "usage.period.week",
    "usage.period.month",
    "usage.period.quarter",
];
struct Row {
    group: usize,
    title: String,
    key: &'static str,
    command: &'static str,
    when: &'static str,
    chord: String,
}

pub(crate) fn group(command: &str) -> usize {
    let prefix = command.split('.').next().unwrap_or_default();
    GROUPS
        .iter()
        .position(|(_, prefixes)| prefixes.contains(&prefix))
        .unwrap_or(GROUPS.len() - 1)
}
pub(crate) fn title(command: &str) -> String {
    if let Some((_, name)) = COMMAND_LABELS.iter().find(|(id, _)| *id == command) {
        return (*name).to_owned();
    }
    for (prefix, title) in [
        ("thread.jump.", "Thread"),
        ("modelPicker.jump.", "Model Picker"),
    ] {
        if let Some(index) = command.strip_prefix(prefix) {
            return format!("{title}: Jump: {index}");
        }
    }
    command.to_owned()
}
pub(crate) fn chord(key: &str, mac: bool) -> String {
    let (mut rest, mut flags) = (key, [false; 4]);
    while let Some((modifier, tail)) = rest.split_once('+') {
        let i = match modifier {
            "mod" => {
                if mac {
                    3
                } else {
                    0
                }
            }
            "ctrl" => 0,
            "alt" => 1,
            "shift" => 2,
            "meta" | "cmd" => 3,
            _ => break,
        };
        flags[i] = true;
        rest = tail;
    }
    let label = match rest {
        "arrowup" => "Up".into(),
        "arrowdown" => "Down".into(),
        "arrowleft" => "Left".into(),
        "arrowright" => "Right".into(),
        "esc" | "escape" => "Esc".into(),
        "space" => "Space".into(),
        other => {
            let mut chars = other.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_ascii_uppercase().to_string() + chars.as_str()
            })
        }
    };
    let names = if mac {
        ["⌃", "⌥", "⇧", "⌘"]
    } else {
        ["Ctrl", "Alt", "Shift", "Meta"]
    };
    flags
        .into_iter()
        .zip(names)
        .filter_map(|(show, name)| show.then_some(name))
        .chain([label.as_str()])
        .collect::<Vec<_>>()
        .join(if mac { "" } else { "+" })
}
fn rows() -> Result<Vec<Row>, &'static str> {
    let mut rows: Vec<_> = fixture_keybindings_data::rows()?
        .iter()
        .map(|r| Row {
            group: group(r.command),
            title: title(r.command),
            key: r.key,
            command: r.command,
            when: r.when.unwrap_or(""),
            chord: chord(r.key, cfg!(target_os = "macos")),
        })
        .collect();
    rows.sort_by(|a, b| {
        let left = USAGE_ORDER.iter().position(|id| *id == a.command);
        let right = USAGE_ORDER.iter().position(|id| *id == b.command);
        let commands = match (left, right) {
            (Some(l), Some(r)) => l.cmp(&r),
            _ => left
                .map_or(a.command, |_| "usage.cost")
                .cmp(right.map_or(b.command, |_| "usage.cost")),
        };
        a.group.cmp(&b.group).then(commands).then(a.key.cmp(b.key))
    });
    Ok(rows)
}
impl Row {
    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || [
                self.command,
                &self.title,
                self.key,
                &self.chord,
                self.when,
                "Default",
            ]
            .iter()
            .any(|line| line.to_lowercase().contains(query))
    }
    fn render(&self, theme: Theme) -> AnyElement {
        binding_row(theme, &self.title, self.when, keycaps(theme, &self.chord)).into_any_element()
    }
}

pub(crate) fn keycaps(theme: Theme, chord: &str) -> impl IntoElement {
    let mut keys: Vec<_> = chord.split('+').filter(|part| !part.is_empty()).collect();
    if chord.ends_with('+') { keys.push("+"); }
    div().flex().items_center().gap_1().children(keys.into_iter().map(|key| {
        div().h(px(20.)).min_w(px(20.)).px_1().rounded_sm().text_center()
            .text_xs().line_height(px(20.)).text_color(rgba(theme.muted_foreground))
            .bg(rgba(with_alpha(theme.foreground, 0.07))).child(key.to_owned())
    }))
}

/// Keep the label visible for unconditional shortcuts too. Both the read-only
/// catalog and the live shortcut recorder display the same rule expressions.
#[derive(IntoElement)]
struct WhenClause {
    theme: Theme,
    expression: String,
}

impl gpui::RenderOnce for WhenClause {
    fn render(self, _: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        let muted = self.theme.muted_foreground;
        let always = self.expression.is_empty();
        div().flex().items_center().gap_3().text_xs().h(px(24.))
            .child(div().flex_shrink_0().text_color(rgba(with_alpha(muted, 0.7))).child("When"))
            .child(div().min_w_0().truncate()
                .text_size(px(11.)).font_family(fonts(cx).mono)
                .text_color(rgba(if always { muted } else { self.theme.foreground }))
                .child(if always { "Always".to_owned() } else { self.expression }))
    }
}

pub(crate) fn binding_row(theme: Theme, title: &str, when: &str, controls: impl IntoElement) -> impl IntoElement {
    div().flex().items_center().px_4().py_3().gap_3().min_h(px(72.))
        .child(div().flex_1().min_w_0().flex().flex_col().gap_1()
            .child(div().text_sm().line_height(px(20.)).child(title.to_owned()))
            .child(WhenClause { theme, expression: when.to_owned() }))
        .child(controls)
}

pub(crate) fn search_box(theme: Theme, input: Entity<Composer>) -> impl IntoElement {
    div().flex().flex_1().min_w_0().items_center().px_2().gap_1().h(px(34.))
        .rounded(px(METRICS.radius_lg)).border_1().border_color(rgba(theme.input))
        .bg(rgba(theme.muted)).child(icon(Icon::Search, 14., theme.icon_muted))
        .child(div().flex_1().min_w_0().child(input))
}

pub(crate) struct View {
    input: Entity<Composer>,
    rows: Result<Vec<Row>, &'static str>,
    query: String,
    scratch_client: Option<Client>,
    scratch: Catalog,
    command: Entity<Composer>,
    chord_edit: Entity<Composer>,
    when_edit: Entity<Composer>,
    editing: Option<Rule>,
    row_focus: Vec<FocusHandle>,
    reload_focus: FocusHandle,
    save_focus: FocusHandle,
    cancel_focus: FocusHandle,
    remove_focus: FocusHandle,
    live_editor: Option<Entity<crate::app::keybinding_editor::KeybindingEditor>>,
}
impl Screen for View {
    const ID: &'static str = "settings-keybindings";
    const TITLE: &'static str = "Keybindings";
    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Composer::search("Search keybindings", cx));
        cx.observe(&input, |view, field, cx| {
            let input = field.read(cx);
            if !input.is_composing() {
                view.query = input.draft().trim().to_lowercase();
                cx.notify();
            }
        })
        .detach();
        let scratch_client = app
            .client
            .as_ref()
            .filter(|client| {
                app.native_keybindings_scratch
                    && !app.fixture_preview
                    && client.scopes().holds("orchestration:read")
                    && client.scopes().holds("settings:write")
            })
            .cloned();
        let mut view = Self {
            input,
            rows: rows(),
            query: String::new(),
            scratch_client,
            scratch: Catalog::default(),
            command: cx
                .new(|cx| Composer::with_placeholder("Command ID, e.g. sidebar.toggle", true, cx)),
            chord_edit: cx.new(|cx| Composer::with_placeholder("Chord, e.g. mod+k", true, cx)),
            when_edit: cx.new(|cx| Composer::with_placeholder("Optional when-clause", true, cx)),
            editing: None,
            row_focus: Vec::new(),
            reload_focus: cx.focus_handle(),
            save_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            remove_focus: cx.focus_handle(),
            live_editor: app.live.clone().map(|store| {
                cx.new(|cx| crate::app::keybinding_editor::KeybindingEditor::new(store, cx))
            }),
        };
        view.request(Intent::Read, json!({}), cx);
        view
    }
}

impl View {
    fn request(&mut self, intent: Intent, payload: Value, cx: &mut Context<Self>) {
        let Some(client) = self.scratch_client.as_ref() else {
            return;
        };
        let Some(generation) = self.scratch.begin(intent) else {
            return;
        };
        let call = client.request(intent.tag(), payload);
        cx.spawn(async move |view, cx| {
            let reply = call.recv().await.ok().and_then(scratch::decode);
            let _ = view.update(cx, |view, cx| {
                if view.scratch.finish(generation, reply) {
                    view.clear_editor(cx);
                }
                if let Some(rules) = &view.scratch.rules {
                    view.row_focus = (0..rules.len()).map(|_| cx.focus_handle()).collect();
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn clear_editor(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        for field in [&self.command, &self.chord_edit, &self.when_edit] {
            field.update(cx, |field, cx| field.set_draft("", cx));
        }
    }

    fn select_rule(&mut self, rule: &Rule, window: &mut Window, cx: &mut Context<Self>) {
        if self.scratch.active.is_some()
            || !self
                .scratch
                .rules
                .as_ref()
                .is_some_and(|rows| rows.contains(rule))
        {
            return;
        }
        self.editing = Some(rule.clone());
        self.command
            .update(cx, |field, cx| field.set_draft(&rule.command, cx));
        self.chord_edit
            .update(cx, |field, cx| field.set_draft(&rule.key, cx));
        self.when_edit.update(cx, |field, cx| {
            field.set_draft(rule.when.as_deref().unwrap_or_default(), cx)
        });
        self.chord_edit.read(cx).focus(window);
        self.scratch.notice = None;
        self.scratch.error = false;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let command = self.command.read(cx);
        let key = self.chord_edit.read(cx);
        let when = self.when_edit.read(cx);
        let idle = !command.is_composing() && !key.is_composing() && !when.is_composing();
        let payload = idle
            .then(|| {
                Rule::from_editor(command.draft(), key.draft(), when.draft()).and_then(|rule| {
                    let known = self.editing.is_some()
                        || self.rows.as_ref().is_ok_and(|defaults| {
                            defaults.iter().any(|entry| entry.command == rule.command)
                        });
                    known.then(|| rule.upsert(self.editing.as_ref())).flatten()
                })
            })
            .flatten();
        if let Some(payload) = payload {
            self.request(Intent::Save, payload, cx);
        } else if idle {
            self.scratch.notice =
                Some("Enter a command ID from the default list and a valid chord.");
            self.scratch.error = true;
            cx.notify();
        }
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        if let Some(rule) = &self.editing
            && self
                .scratch
                .rules
                .as_ref()
                .is_some_and(|rows| rows.contains(rule))
        {
            self.request(Intent::Remove, json!(rule), cx);
        }
    }

    fn scratch_editor(&self, theme: Theme, window: &Window, cx: &Context<Self>) -> AnyElement {
        let idle = self.scratch.active.is_none();
        let mut pieces = Vec::new();
        let description = match self.scratch.active.map(|(_, intent)| intent) {
            Some(Intent::Read) => "Reading scratch keybindings…",
            Some(Intent::Save) => "Saving the scratch chord…",
            Some(Intent::Remove) => "Removing the scratch chord…",
            None => "These saved chords are inactive and never change the normal keybindings file.",
        };
        let reload = idle.then(|| {
            action(
                "scratch-keybindings-reload",
                "Reload",
                &self.reload_focus,
                theme,
                window,
                cx,
                |view, _, cx| view.request(Intent::Read, json!({}), cx),
            )
        });
        pieces.push(widgets::settings_row(
            theme,
            "Scratch overrides",
            description,
            div().children(reload),
        ));
        if let Some(message) = self.scratch.notice {
            let color = if self.scratch.error {
                theme.error_foreground
            } else {
                theme.success_foreground
            };
            pieces.push(
                div()
                    .px_4()
                    .py_2()
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(color))
                    .child(message)
                    .into_any_element(),
            );
        }
        if let Some(rules) = &self.scratch.rules {
            let editor_title = self
                .editing
                .as_ref()
                .map(|row| format!("Edit {}", title(&row.command)))
                .unwrap_or_else(|| "Add a scratch chord".to_owned());
            let save = idle.then(|| {
                action(
                    "scratch-keybindings-save",
                    "Save chord",
                    &self.save_focus,
                    theme,
                    window,
                    cx,
                    |view, _, cx| view.save(cx),
                )
            });
            let remove = (idle
                && self
                    .editing
                    .as_ref()
                    .is_some_and(|rule| rules.contains(rule)))
            .then(|| {
                action(
                    "scratch-keybindings-remove",
                    "Remove saved chord",
                    &self.remove_focus,
                    theme,
                    window,
                    cx,
                    |view, _, cx| view.remove(cx),
                )
            });
            let cancel = (idle && self.editing.is_some()).then(|| {
                action(
                    "scratch-keybindings-cancel",
                    "Cancel edit",
                    &self.cancel_focus,
                    theme,
                    window,
                    cx,
                    |view, window, cx| {
                        view.clear_editor(cx);
                        view.command.read(cx).focus(window);
                        cx.notify();
                    },
                )
            });
            pieces.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .child(div().text_size(px(METRICS.text_sm)).child(editor_title))
                    .children(self.editing.is_none().then(|| self.command.clone()))
                    .child(self.chord_edit.clone())
                    .child(self.when_edit.clone())
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .children(save)
                            .children(remove)
                            .children(cancel),
                    )
                    .into_any_element(),
            );
            for (index, (rule, focus)) in rules.iter().zip(&self.row_focus).enumerate() {
                let summary = match rule.when.as_deref() {
                    Some(when) => format!("{} · When {when} · Inactive", rule.key),
                    None => format!("{} · Inactive", rule.key),
                };
                let rule = rule.clone();
                let edit = idle.then(|| {
                    action(
                        ("scratch-keybindings-edit", index),
                        "Edit",
                        focus,
                        theme,
                        window,
                        cx,
                        move |view, window, cx| view.select_rule(&rule, window, cx),
                    )
                });
                pieces.push(widgets::settings_row(
                    theme,
                    &title(&rules[index].command),
                    &summary,
                    div().children(edit),
                ));
            }
            if rules.is_empty() {
                pieces.push(
                    div()
                        .px_4()
                        .py_2()
                        .text_size(px(METRICS.text_sm))
                        .text_color(rgba(theme.muted_foreground))
                        .child("No scratch chords saved. Bundled defaults are listed below.")
                        .into_any_element(),
                );
            }
        }
        widgets::settings_section(theme, "Scratch keybindings", pieces).into_any_element()
    }
}

fn action(
    id: impl Into<ElementId>,
    label: &str,
    focus: &FocusHandle,
    theme: Theme,
    window: &Window,
    cx: &Context<View>,
    activate: impl Fn(&mut View, &mut Window, &mut Context<View>) + 'static,
) -> AnyElement {
    let activate = Rc::new(activate);
    let click = activate.clone();
    let click_focus = focus.clone();
    div()
        .id(id)
        .track_focus(focus)
        .tab_stop(true)
        .px_2()
        .py_1()
        .rounded(px(METRICS.radius_md))
        .border_1()
        .border_color(rgba(if focus.is_focused(window) {
            theme.ring
        } else {
            theme.border
        }))
        .text_size(px(METRICS.text_sm))
        .cursor_pointer()
        .hover(|style| style.bg(rgba(theme.accent)))
        .child(label.to_owned())
        .on_click(cx.listener(move |view, _, window, cx| {
            click_focus.focus(window);
            click(view, window, cx);
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if !event.is_held
                && event.keystroke.modifiers.number_of_modifiers() == 0
                && matches!(event.keystroke.key.as_str(), "space" | "enter")
            {
                activate(view, window, cx);
                cx.stop_propagation();
            }
        }))
        .into_any_element()
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(editor) = &self.live_editor {
            return editor.clone().into_any_element();
        }
        let theme = theme::current(cx);
        let toolbar = div().flex().flex_wrap().items_center().gap_2().px_4().py_3()
            .child(div().flex().min_w_0()
                .map(|slot| if window.viewport_size().width < px(640.) {
                    slot.w_full()
                } else {
                    slot.flex_1()
                })
                .child(search_box(theme, self.input.clone())))
            .child(div().flex().items_center().gap_2().px(px(10.)).h(px(32.)).opacity(0.6)
                .bg(rgba(theme.card))
                .rounded_md().border_1().border_color(rgba(theme.border)).text_sm()
                .child(icon(Icon::Plus, 14., theme.icon_muted)).child("Add keybinding"))
            .child(div().flex().items_center().justify_center().size(px(32.)).opacity(0.6)
                .bg(rgba(theme.card)).rounded_md().border_1().border_color(rgba(theme.border))
                .child(icon(Icon::FileText, 14., theme.icon_muted)))
            .into_any_element();
        let mut sections = vec![
            widgets::device_scope(theme),
            widgets::settings_section(theme, "Keybindings", vec![toolbar]).into_any_element(),
            div().text_xs().line_height(px(16.)).text_color(rgba(theme.muted_foreground))
                .child("Connect an environment to change keybindings.").into_any_element(),
        ];
        let initial_count = sections.len();
        if let Ok(rows) = &self.rows {
            for (group, (title, _)) in GROUPS.iter().enumerate() {
                let visible: Vec<_> = rows
                    .iter()
                    .filter(|row| row.group == group && row.matches(&self.query))
                    .map(|row| row.render(theme))
                    .collect();
                if !visible.is_empty() {
                    sections
                        .push(widgets::settings_section(theme, title, visible).into_any_element());
                }
            }
        }
        if sections.len() == initial_count {
            let message = if self.rows.is_ok() {
                "No keybindings match your search."
            } else {
                "The bundled keybindings are unavailable."
            };
            sections.push(
                div()
                    .px_4()
                    .py_3()
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(theme.muted_foreground))
                    .child(message)
                    .into_any_element(),
            );
        }
        if self.scratch_client.is_some() {
            sections.insert(0, self.scratch_editor(theme, window, cx));
        }
        widgets::settings_page(theme, sections).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pinned_defaults_have_original_groups_labels_and_search() {
        let rs = rows().unwrap();
        assert_eq!(rs.len(), 93);
        assert!(rs.windows(2).all(|w| w[0].group <= w[1].group));
        let r = rs.iter().find(|r| r.command == "chat.find").unwrap();
        assert_eq!(r.title, "Chat: Find");
        assert_eq!(GROUPS[r.group].0, "Threads");
        assert!(r.matches("chat: find"));
        assert!(r.matches("mod+f"));
        assert!(r.matches("previewfocus"));
        assert!(r.matches("default"));
        assert!(!r.matches("unrelated"));
        assert_eq!(title("thread.jump.9"), "Thread: Jump: 9");
        assert_eq!(title("modelPicker.jump.3"), "Model Picker: Jump: 3");
        assert!(rs.iter().all(|r| r.title != r.command));
    }
    #[test]
    fn shortcut_display_preserves_the_plus_key() {
        assert_eq!(chord("mod++", false), "Ctrl++");
        assert_eq!(chord("mod++", true), "⌘+");
        assert_eq!(chord("cmd+shift+[", true), "⇧⌘[");
        assert_eq!(chord("alt+arrowup", false), "Alt+Up");
    }
}

// Original command-label literals, pinned at 02d727552763.
const COMMAND_LABELS: &[(&str, &str)] = &[
    ("appearance.cycle", "Appearance: Cycle"),
    ("chat.find", "Chat: Find"),
    ("chat.new", "Chat: New"),
    ("chat.newLocal", "Chat: New Local"),
    ("chat.newWithoutProject", "Chat: New Without Project"),
    ("commandPalette.toggle", "Command Palette: Toggle"),
    ("composer.branch", "Composer: Branch"),
    ("composer.dictation", "Composer: Start or Finish Dictation"),
    ("composer.effort", "Composer: Effort"),
    ("composer.host", "Composer: Host"),
    ("composer.mode", "Composer: Mode"),
    ("composer.previousWorktree", "Composer: Previous Worktree"),
    (
        "composer.sendAlternate",
        "Composer: Opposite Queue or Steer Action",
    ),
    (
        "composer.sendAndNewThread",
        "Composer: Send and Start New Thread",
    ),
    ("composer.sendBackground", "Composer: Start in Background"),
    ("composer.stash", "Composer: Stash"),
    ("composer.workspace", "Composer: Workspace"),
    ("diff.toggle", "Diff: Toggle"),
    ("editor.openFavorite", "Editor: Open Favorite"),
    ("filePicker.toggle", "File Picker: Toggle"),
    ("modelPicker.nextProvider", "Model Picker: Next Provider"),
    (
        "modelPicker.previousProvider",
        "Model Picker: Previous Provider",
    ),
    ("modelPicker.toggle", "Model Picker: Toggle"),
    ("navigation.back", "Navigation: Back"),
    ("navigation.forward", "Navigation: Forward"),
    ("preview.find", "Preview: Find on Page"),
    ("preview.focusUrl", "Preview: Focus URL"),
    ("preview.refresh", "Preview: Refresh"),
    ("preview.resetZoom", "Preview: Reset Zoom"),
    ("preview.toggle", "Preview: Toggle"),
    ("preview.zoomIn", "Preview: Zoom In"),
    ("preview.zoomOut", "Preview: Zoom Out"),
    ("projectSearch.toggle", "Project Search: Toggle"),
    ("pullRequest.copyNumber", "Pull Request: Copy Number"),
    ("rightPanel.close", "Right Panel: Close"),
    ("rightPanel.new", "Right Panel: New"),
    ("rightPanel.toggle", "Right Panel: Toggle"),
    (
        "rightPanel.toggleMaximized",
        "Right Panel: Toggle Maximized",
    ),
    ("sidebar.toggle", "Sidebar: Toggle"),
    ("terminal.close", "Terminal: Close"),
    ("terminal.new", "Terminal: New"),
    ("terminal.next", "Terminal: Next"),
    ("terminal.previous", "Terminal: Previous"),
    ("terminal.split", "Terminal: Split"),
    ("terminal.splitVertical", "Terminal: Split Vertical"),
    ("terminal.toggle", "Terminal: Toggle"),
    ("theme.select", "Theme: Select"),
    ("themeEditor.toggle", "Theme Editor: Toggle"),
    ("thread.copyReference", "Pull Request: Copy Link or Thread"),
    (
        "thread.editQueuedMessage",
        "Queue: Edit Last Queued Message",
    ),
    ("thread.next", "Thread: Next"),
    ("thread.pin", "Thread: Pin"),
    ("thread.previous", "Thread: Previous"),
    ("thread.settle", "Thread: Settle"),
    (
        "thread.steerQueuedMessage",
        "Queue: Send First Queued Message",
    ),
    ("thread.undo", "Thread: Undo"),
    ("threadPanel.toggle", "Thread Panel: Toggle"),
    ("usage.cost", "Usage: Cost"),
    ("usage.limits", "Usage: Limits"),
    ("usage.open", "Usage: Toggle"),
    ("usage.period.day", "Usage: Period: Past 24h"),
    ("usage.period.month", "Usage: Period: 30 days"),
    ("usage.period.quarter", "Usage: Period: 90 days"),
    ("usage.period.week", "Usage: Period: 7 days"),
    ("usage.tokens", "Usage: Tokens"),
    ("view.reopenClosed", "Reopen Closed Tab"),
    ("workspace.focusNext", "Focus Next Workspace Area"),
    ("workspace.focusPrevious", "Focus Previous Workspace Area"),
];
