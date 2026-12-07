//! Search original pinned defaults. This screen cannot edit or run a shortcut.
use crate::{
    app::{
        AppState, Screen,
        theme::{self, METRICS, Theme},
        widgets,
    },
    composer::Composer,
    fixture_keybindings_data,
};
use gpui::{AnyElement, Context, Entity, IntoElement, Render, Window, div, prelude::*, px, rgba};

const GROUPS: [(&str, &[&str]); 8] = [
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

fn group(command: &str) -> usize {
    let prefix = command.split('.').next().unwrap_or_default();
    GROUPS
        .iter()
        .position(|(_, prefixes)| prefixes.contains(&prefix))
        .unwrap_or(GROUPS.len() - 1)
}
fn title(command: &str) -> String {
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
fn chord(key: &str, mac: bool) -> String {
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
        widgets::settings_row(
            theme,
            &self.title,
            self.command,
            div()
                .flex()
                .flex_col()
                .gap_1()
                .items_end()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded(px(METRICS.radius_md))
                        .border_1()
                        .border_color(rgba(theme.border))
                        .bg(rgba(theme.muted))
                        .text_size(px(METRICS.text_sm))
                        .child(self.chord.clone()),
                )
                .child(
                    div()
                        .max_w(px(244.))
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.muted_foreground))
                        .child(if self.when.is_empty() {
                            "Always".into()
                        } else {
                            format!("When {}", self.when)
                        }),
                ),
        )
    }
}
pub(crate) struct View {
    input: Entity<Composer>,
    rows: Result<Vec<Row>, &'static str>,
    query: String,
}
impl Screen for View {
    const ID: &'static str = "settings-keybindings";
    const TITLE: &'static str = "Keybindings";
    fn open(_: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Composer::with_placeholder("Search keybindings", true, cx));
        cx.observe(&input, |view, field, cx| {
            let input = field.read(cx);
            if !input.is_composing() {
                view.query = input.draft().trim().to_lowercase();
                cx.notify();
            }
        })
        .detach();
        Self {
            input,
            rows: rows(),
            query: String::new(),
        }
    }
}
impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let toolbar = div().flex().flex_col().gap_2().px_4().py_3()
            .child(self.input.clone())
            .child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("Read-only original defaults. The shortcuts shown may not be active in this preview."))
            .into_any_element();
        let mut sections =
            vec![widgets::settings_section(theme, "Keybindings", vec![toolbar]).into_any_element()];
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
        if sections.len() == 1 {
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
        widgets::settings_page(theme, sections)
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
