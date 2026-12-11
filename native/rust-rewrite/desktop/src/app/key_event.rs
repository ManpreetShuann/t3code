//! GPUI key events as the keybinding resolver reads them: the names the
//! browser gives `KeyboardEvent.key`, and the platform string the original
//! passes to `matchesCommand`.

use gpui::KeyDownEvent;

use super::logic::keybindings::{Context, KeyEvent};

pub(crate) fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "MacIntel"
    } else if cfg!(target_os = "windows") {
        "Win32"
    } else {
        "Linux"
    }
}

/// The desktop's context before the app adds what has focus.
pub(crate) fn base_context() -> Context {
    Context::new(cfg!(target_os = "macos"), true)
}

fn browser_key(key: &str) -> String {
    match key {
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "enter" => "Enter",
        "escape" => "Escape",
        "tab" => "Tab",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "space" => " ",
        other => other,
    }
    .to_owned()
}

pub(crate) fn from_gpui(event: &KeyDownEvent) -> KeyEvent {
    let stroke = &event.keystroke;
    let mut key = KeyEvent::new(&browser_key(&stroke.key));
    key.meta = stroke.modifiers.platform;
    key.ctrl = stroke.modifiers.control;
    key.shift = stroke.modifiers.shift;
    key.alt = stroke.modifiers.alt;
    key.repeat = event.is_held;
    key
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::logic::keybindings::{default_rules, resolve_command};

    fn press(input: &str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: gpui::Keystroke::parse(input).unwrap(),
            is_held: false,
        }
    }

    #[test]
    fn the_platform_modifier_opens_the_palette() {
        let rules = default_rules();
        let chord = if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-k" };
        assert_eq!(
            resolve_command(
                &from_gpui(&press(chord)),
                &rules,
                platform(),
                &base_context(),
                None
            )
            .as_deref(),
            Some("commandPalette.toggle")
        );
        assert_eq!(
            resolve_command(&from_gpui(&press("k")), &rules, platform(), &base_context(), None),
            None
        );
    }

    #[test]
    fn named_keys_use_the_browser_names() {
        assert_eq!(from_gpui(&press("up")).key, "ArrowUp");
        assert_eq!(from_gpui(&press("escape")).key, "Escape");
        assert!(from_gpui(&press("shift-enter")).shift);
    }
}
