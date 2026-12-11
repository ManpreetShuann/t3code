//! Rows, key capture and the save payloads of the keybindings editor, after
//! `KeybindingsSettings.logic.ts` and the `server.upsertKeybinding` / `server.removeKeybinding`
//! inputs in `packages/contracts/src/server.ts`.

use serde_json::{Value, json};

use super::keybindings::{
    KeyEvent, Rule, Shortcut, When, default_rules, is_mac_platform, shortcut_key_from_event,
};

pub(crate) fn shortcut_to_input(shortcut: &Shortcut) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if shortcut.modifier {
        parts.push("mod");
    }
    if shortcut.meta {
        parts.push("meta");
    }
    if shortcut.ctrl {
        parts.push("ctrl");
    }
    if shortcut.alt {
        parts.push("alt");
    }
    if shortcut.shift {
        parts.push("shift");
    }
    parts.push(match shortcut.key.as_str() {
        " " => "space",
        "escape" => "esc",
        other => other,
    });
    parts.join("+")
}

fn wrap(node: &When) -> String {
    match node {
        When::Identifier(_) | When::Not(_) => when_to_expression(Some(node)),
        _ => format!("({})", when_to_expression(Some(node))),
    }
}

pub(crate) fn when_to_expression(node: Option<&When>) -> String {
    match node {
        None => String::new(),
        Some(When::Identifier(name)) => name.clone(),
        Some(When::Not(inner)) => format!("!{}", wrap(inner)),
        Some(When::And(left, right)) => format!("{} && {}", wrap(left), wrap(right)),
        Some(When::Or(left, right)) => format!("{} || {}", wrap(left), wrap(right)),
    }
}

fn key_token(key: &str) -> Option<String> {
    let lowered = key.to_lowercase();
    match lowered.as_str() {
        "meta" | "control" | "ctrl" | "shift" | "alt" | "option" => None,
        " " => Some("space".to_owned()),
        "escape" => Some("esc".to_owned()),
        _ if lowered.chars().count() == 1 => Some(lowered),
        "arrowup" | "arrowdown" | "arrowleft" | "arrowright" | "enter" | "tab" | "backspace"
        | "delete" | "home" | "end" | "pageup" | "pagedown" => Some(lowered),
        _ if lowered.len() <= 3
            && lowered.starts_with('f')
            && lowered[1..].chars().all(|c| c.is_ascii_digit())
            && lowered.len() > 1 =>
        {
            Some(lowered)
        }
        _ => None,
    }
}

/// `keybindingFromKeyboardEvent`: what the recorder writes for a key press, or `None` while only
/// modifiers are down.
pub(crate) fn keybinding_from_event(event: &KeyEvent, platform: &str) -> Option<String> {
    let token = key_token(&shortcut_key_from_event(event))?;
    let mut parts: Vec<&str> = Vec::new();
    if is_mac_platform(platform) {
        if event.meta {
            parts.push("mod");
        }
        if event.ctrl {
            parts.push("ctrl");
        }
    } else {
        if event.ctrl {
            parts.push("mod");
        }
        if event.meta {
            parts.push("meta");
        }
    }
    if event.alt {
        parts.push("alt");
    }
    if event.shift {
        parts.push("shift");
    }
    parts.push(&token);
    Some(parts.join("+"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Source {
    Default,
    Custom,
    Project,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub(crate) command: String,
    pub(crate) key: String,
    pub(crate) when: String,
    pub(crate) source: Source,
}

impl Row {
    fn of(rule: &Rule, defaults: &[Rule]) -> Self {
        let key = shortcut_to_input(&rule.shortcut);
        let when = when_to_expression(rule.when.as_ref());
        let source = if rule.command.starts_with("script.") {
            Source::Project
        } else if defaults.iter().any(|default| {
            default.command == rule.command
                && shortcut_to_input(&default.shortcut) == key
                && when_to_expression(default.when.as_ref()) == when
        }) {
            Source::Default
        } else {
            Source::Custom
        };
        Self {
            command: rule.command.clone(),
            key,
            when,
            source,
        }
    }
}

pub(crate) fn rows(rules: &[Rule]) -> Vec<Row> {
    let defaults = default_rules();
    rules.iter().map(|rule| Row::of(rule, &defaults)).collect()
}

/// A row matches a query by command or by the key it shows.
pub(crate) fn filter_rows<'a>(rows: &'a [Row], query: &str) -> Vec<&'a Row> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return rows.iter().collect();
    }
    let compact = query.replace(' ', "");
    rows.iter()
        .filter(|row| {
            row.command.to_lowercase().contains(&query)
                || row.key.contains(&compact)
                || row.when.to_lowercase().contains(&query)
        })
        .collect()
}

/// `rowKeybindingTarget`: the row as the server identifies it for `replace` and removal.
pub(crate) fn target(row: &Row) -> Value {
    let mut target = json!({"command": row.command, "key": row.key});
    if !row.when.trim().is_empty() {
        target["when"] = json!(row.when);
    }
    target
}

/// The `server.upsertKeybinding` payload; `replace` names the binding being edited.
pub(crate) fn upsert_payload(command: &str, key: &str, when: &str, replace: Option<&Row>) -> Value {
    let mut payload = json!({"command": command, "key": key.trim()});
    if !when.trim().is_empty() {
        payload["when"] = json!(when.trim());
    }
    if let Some(row) = replace {
        payload["replace"] = target(row);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::logic::keybindings::compile_rule;

    fn event(key: &str, code: &str, meta: bool, ctrl: bool, shift: bool) -> KeyEvent {
        KeyEvent {
            key: key.to_owned(),
            code: code.to_owned(),
            meta,
            ctrl,
            shift,
            alt: false,
            repeat: false,
            is_composing: false,
            key_code: 0,
        }
    }

    #[test]
    fn capture_writes_the_platform_mod() {
        assert_eq!(
            keybinding_from_event(&event("K", "KeyK", true, false, true), "MacIntel").as_deref(),
            Some("mod+shift+k")
        );
        assert_eq!(
            keybinding_from_event(&event("K", "KeyK", false, true, true), "Win32").as_deref(),
            Some("mod+shift+k")
        );
        assert_eq!(
            keybinding_from_event(&event("Control", "ControlLeft", false, true, false), "Linux x86_64"),
            None
        );
    }

    #[test]
    fn capture_uses_the_physical_key_for_shifted_digits() {
        assert_eq!(
            keybinding_from_event(&event("@", "Digit2", true, false, true), "MacIntel").as_deref(),
            Some("mod+shift+2")
        );
    }

    #[test]
    fn keys_round_trip_through_the_input_form() {
        for text in ["mod+k", "mod+shift+o", "ctrl+alt+space", "mod+esc", "f5", "mod+arrowup"] {
            let rule = compile_rule(text, "chat.new", None).unwrap();
            assert_eq!(shortcut_to_input(&rule.shortcut), text);
        }
    }

    #[test]
    fn when_expressions_keep_their_grouping() {
        let rule = compile_rule("mod+k", "x", Some("!(terminalFocus || previewOpen) && composerEmpty")).unwrap();
        assert_eq!(
            when_to_expression(rule.when.as_ref()),
            "!(terminalFocus || previewOpen) && composerEmpty"
        );
    }

    #[test]
    fn rows_know_their_source_and_filter_by_command_or_key() {
        let defaults = default_rules();
        let custom = compile_rule("mod+shift+9", "chat.new", None).unwrap();
        let mut rules = defaults.clone();
        rules.push(custom);
        let all = rows(&rules);
        assert!(all[..defaults.len()].iter().all(|row| row.source == Source::Default));
        assert_eq!(all.last().unwrap().source, Source::Custom);
        let found = filter_rows(&all, "shift+9");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].command, "chat.new");
        assert!(!filter_rows(&all, "commandpalette").is_empty());
    }

    #[test]
    fn save_payloads_match_the_contract_shape() {
        let row = Row {
            command: "chat.new".into(),
            key: "mod+shift+o".into(),
            when: "!terminalFocus".into(),
            source: Source::Default,
        };
        assert_eq!(
            target(&row),
            json!({"command": "chat.new", "key": "mod+shift+o", "when": "!terminalFocus"})
        );
        assert_eq!(
            upsert_payload("chat.new", " mod+9 ", "", Some(&row)),
            json!({"command": "chat.new", "key": "mod+9", "replace": target(&row)})
        );
        assert_eq!(
            upsert_payload("chat.new", "mod+9", "terminalFocus", None),
            json!({"command": "chat.new", "key": "mod+9", "when": "terminalFocus"})
        );
    }
}
