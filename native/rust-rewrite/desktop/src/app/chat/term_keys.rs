//! Keystrokes as the bytes a terminal program expects.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Mods {
    pub(crate) control: bool,
    pub(crate) alt: bool,
    pub(crate) shift: bool,
    pub(crate) platform: bool,
}

impl Mods {
    fn parameter(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.control)
    }

    fn any(self) -> bool {
        self.shift || self.alt || self.control
    }
}

fn cursor_key(letter: char, mods: Mods, application: bool) -> String {
    if mods.any() {
        format!("\x1b[1;{}{letter}", mods.parameter())
    } else if application {
        format!("\x1bO{letter}")
    } else {
        format!("\x1b[{letter}")
    }
}

fn tilde_key(code: u8, mods: Mods) -> String {
    if mods.any() {
        format!("\x1b[{code};{}~", mods.parameter())
    } else {
        format!("\x1b[{code}~")
    }
}

/// `None` when the keystroke is not terminal input, which leaves it to the app's own shortcuts.
pub(crate) fn encode(key: &str, key_char: Option<&str>, mods: Mods, application_cursor: bool) -> Option<String> {
    if mods.platform {
        return None;
    }
    let named = match key {
        "enter" => Some("\r".to_owned()),
        "escape" => Some("\x1b".to_owned()),
        "backspace" => Some(if mods.alt { "\x1b\x7f" } else { "\x7f" }.to_owned()),
        "tab" => Some(if mods.shift { "\x1b[Z" } else { "\t" }.to_owned()),
        "space" if mods.control => Some("\0".to_owned()),
        "up" => Some(cursor_key('A', mods, application_cursor)),
        "down" => Some(cursor_key('B', mods, application_cursor)),
        "right" => Some(cursor_key('C', mods, application_cursor)),
        "left" => Some(cursor_key('D', mods, application_cursor)),
        "home" => Some(cursor_key('H', mods, application_cursor)),
        "end" => Some(cursor_key('F', mods, application_cursor)),
        "insert" => Some(tilde_key(2, mods)),
        "delete" => Some(tilde_key(3, mods)),
        "pageup" => Some(tilde_key(5, mods)),
        "pagedown" => Some(tilde_key(6, mods)),
        "f1" => Some("\x1bOP".to_owned()),
        "f2" => Some("\x1bOQ".to_owned()),
        "f3" => Some("\x1bOR".to_owned()),
        "f4" => Some("\x1bOS".to_owned()),
        "f5" => Some(tilde_key(15, mods)),
        "f6" => Some(tilde_key(17, mods)),
        "f7" => Some(tilde_key(18, mods)),
        "f8" => Some(tilde_key(19, mods)),
        "f9" => Some(tilde_key(20, mods)),
        "f10" => Some(tilde_key(21, mods)),
        "f11" => Some(tilde_key(23, mods)),
        "f12" => Some(tilde_key(24, mods)),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let mut chars = key.chars();
    let (Some(only), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if mods.control {
        let control = match only.to_ascii_lowercase() {
            letter @ 'a'..='z' => Some(letter as u8 - b'a' + 1),
            '[' => Some(0x1b),
            '\\' => Some(0x1c),
            ']' => Some(0x1d),
            '^' | '6' => Some(0x1e),
            '_' | '-' | '/' => Some(0x1f),
            '@' | '2' | ' ' => Some(0),
            _ => None,
        }?;
        let text = (control as char).to_string();
        return Some(if mods.alt { format!("\x1b{text}") } else { text });
    }
    let text = key_char.filter(|text| !text.is_empty()).map_or_else(|| only.to_string(), str::to_owned);
    Some(if mods.alt { format!("\x1b{text}") } else { text })
}

/// What a paste writes: bracketed when the program asked for it.
pub(crate) fn paste(text: &str, bracketed: bool) -> String {
    if bracketed {
        format!("\x1b[200~{text}\x1b[201~")
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods { control: false, alt: false, shift: false, platform: false };

    fn with(update: impl FnOnce(&mut Mods)) -> Mods {
        let mut mods = NONE;
        update(&mut mods);
        mods
    }

    #[test]
    fn text_passes_through_and_named_keys_send_their_sequences() {
        assert_eq!(encode("a", Some("a"), NONE, false).as_deref(), Some("a"));
        assert_eq!(encode("a", Some("A"), with(|m| m.shift = true), false).as_deref(), Some("A"));
        assert_eq!(encode("enter", None, NONE, false).as_deref(), Some("\r"));
        assert_eq!(encode("backspace", None, NONE, false).as_deref(), Some("\x7f"));
        assert_eq!(encode("tab", None, with(|m| m.shift = true), false).as_deref(), Some("\x1b[Z"));
        assert_eq!(encode("delete", None, NONE, false).as_deref(), Some("\x1b[3~"));
        assert_eq!(encode("pageup", None, NONE, false).as_deref(), Some("\x1b[5~"));
        assert_eq!(encode("f5", None, NONE, false).as_deref(), Some("\x1b[15~"));
        assert_eq!(encode("f1", None, NONE, false).as_deref(), Some("\x1bOP"));
    }

    #[test]
    fn arrows_follow_the_cursor_key_mode_and_carry_modifiers() {
        assert_eq!(encode("up", None, NONE, false).as_deref(), Some("\x1b[A"));
        assert_eq!(encode("up", None, NONE, true).as_deref(), Some("\x1bOA"));
        assert_eq!(encode("left", None, with(|m| m.control = true), true).as_deref(), Some("\x1b[1;5D"));
        assert_eq!(encode("right", None, with(|m| { m.shift = true; m.alt = true; }), false).as_deref(), Some("\x1b[1;4C"));
        assert_eq!(encode("delete", None, with(|m| m.control = true), false).as_deref(), Some("\x1b[3;5~"));
    }

    #[test]
    fn control_and_alt_make_control_characters_and_escape_prefixes() {
        let control = with(|m| m.control = true);
        assert_eq!(encode("c", Some("c"), control, false).as_deref(), Some("\x03"));
        assert_eq!(encode("d", None, control, false).as_deref(), Some("\x04"));
        assert_eq!(encode("[", None, control, false).as_deref(), Some("\x1b"));
        assert_eq!(encode("space", None, control, false).as_deref(), Some("\0"));
        assert_eq!(encode("1", None, control, false), None);
        let alt = with(|m| m.alt = true);
        assert_eq!(encode("b", Some("b"), alt, false).as_deref(), Some("\x1bb"));
        assert_eq!(encode("backspace", None, alt, false).as_deref(), Some("\x1b\x7f"));
    }

    #[test]
    fn app_shortcuts_and_unknown_keys_are_not_terminal_input() {
        assert_eq!(encode("c", Some("c"), with(|m| m.platform = true), false), None);
        assert_eq!(encode("capslock", None, NONE, false), None);
    }

    #[test]
    fn pasting_brackets_or_turns_newlines_into_returns() {
        assert_eq!(paste("a\nb", true), "\x1b[200~a\nb\x1b[201~");
        assert_eq!(paste("a\r\nb\nc", false), "a\rb\rc");
    }
}
