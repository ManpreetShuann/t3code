//! Read-only, pure keybinding config compiler for the pinned T3 rewrite.
//! Wire and precedence follow contracts/keybindings.ts, shared/keybindings.ts,
//! and apps/server/src/keybindings.ts. No files, actions or input hooks are used.
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;

const MAX_INPUT_BYTES: usize = 1 << 20;
const MAX_RULES: usize = 256;
const MAX_WHEN_DEPTH: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeybindingsState {
    pub keybindings: Vec<ResolvedRule>,
    pub issues: Vec<Issue>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind")]
pub enum Issue {
    #[serde(rename = "keybindings.malformed-config")]
    MalformedConfig { message: &'static str },
    #[serde(rename = "keybindings.invalid-entry")]
    InvalidEntry { index: usize, message: &'static str },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRule {
    pub command: String,
    pub shortcut: Shortcut,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when_ast: Option<WhenNode>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Shortcut {
    pub key: String,
    pub meta_key: bool,
    pub ctrl_key: bool,
    pub shift_key: bool,
    pub alt_key: bool,
    pub mod_key: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum WhenNode {
    Identifier { name: String },
    Not { node: Box<Self> },
    And { left: Box<Self>, right: Box<Self> },
    Or { left: Box<Self>, right: Box<Self> },
}

/// Resolve supplied config text, or the pinned defaults when absent. Defaults
/// for a command disappear only when that command has a valid custom binding.
pub fn resolve_keybindings(input: Option<&str>) -> KeybindingsState {
    let mut custom = Vec::new();
    let mut issues = Vec::new();
    match input.map(parse_config) {
        None => {}
        Some(Ok(entries)) => {
            for (index, value) in entries.iter().enumerate() {
                match compile_entry(value) {
                    Ok(binding) => custom.push(binding),
                    Err(message) => issues.push(Issue::InvalidEntry { index, message }),
                }
            }
        }
        Some(Err(message)) => issues.push(Issue::MalformedConfig { message }),
    }
    retain_tail(&mut custom);
    let overridden: HashSet<_> = custom.iter().map(|rule| rule.command.as_str()).collect();
    let mut rules: Vec<_> = DEFAULTS
        .iter()
        .filter(|(_, command, _)| !overridden.contains(command))
        .filter_map(|(key, command, when)| compile_rule(key, command, *when).ok())
        .collect();
    rules.extend(custom);
    retain_tail(&mut rules);
    KeybindingsState {
        keybindings: rules,
        issues,
    }
}

fn retain_tail<T>(rules: &mut Vec<T>) {
    if rules.len() > MAX_RULES {
        rules.drain(..rules.len() - MAX_RULES);
    }
}

fn js_whitespace(c: char) -> bool {
    matches!(c, '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
        '\u{205f}' | '\u{3000}' | '\u{feff}')
}

fn parse_config(text: &str) -> Result<Vec<Value>, &'static str> {
    if text.len() > MAX_INPUT_BYTES {
        return Err("Keybindings configuration exceeds the preview input limit.");
    }
    let text = strip_comments(text);
    let text = strip_trailing_commas(&text);
    serde_json::from_slice(&text).map_err(|_| "Expected a JSON array of keybinding rules.")
}

fn quoted_end(bytes: &[u8], mut index: usize) -> usize {
    index += 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index = (index + 2).min(bytes.len()),
            b'"' => return index + 1,
            _ => index += 1,
        }
    }
    index
}

fn strip_comments(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match &bytes[i..] {
            [b'"', ..] => {
                let end = quoted_end(bytes, i);
                out.extend_from_slice(&bytes[i..end]);
                i = end;
            }
            [b'/', b'/', rest @ ..] => {
                i += 2 + rest
                    .iter()
                    .position(|b| matches!(b, b'\r' | b'\n'))
                    .unwrap_or(rest.len());
                out.push(b' ');
            }
            [b'/', b'*', rest @ ..] => {
                if let Some(end) = rest.windows(2).position(|pair| pair == b"*/") {
                    i += end + 4;
                    out.push(b' ');
                } else {
                    out.extend_from_slice(&bytes[i..]);
                    break;
                }
            }
            [start, ..] => {
                out.push(*start);
                i += 1;
            }
            [] => break,
        }
    }
    out
}

fn strip_trailing_commas(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut prev = None;
    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'"' {
            let end = quoted_end(bytes, i);
            out.extend_from_slice(&bytes[i..end]);
            i = end;
            prev = Some(b'"');
            continue;
        }
        // Do not "fix" a leading comma for an empty array/object.
        let trailing = ch == b','
            && !matches!(prev, Some(b'[' | b'{'))
            && matches!(
                bytes[i + 1..].iter().find(|b| !b.is_ascii_whitespace()),
                Some(b']' | b'}')
            );
        if !trailing {
            out.push(ch);
        }
        if !ch.is_ascii_whitespace() {
            prev = Some(ch);
        }
        i += 1;
    }
    out
}

fn valid_command(command: &str) -> bool {
    if STATIC_COMMANDS.contains(&command) {
        return true;
    }
    let Some(script) = command
        .strip_prefix("script.")
        .and_then(|id| id.strip_suffix(".run"))
    else {
        return false;
    };
    let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=24).contains(&script.len())
        && script.as_bytes().first().copied().is_some_and(valid)
        && script.bytes().all(|b| valid(b) || b == b'-')
}

fn compile_entry(entry: &Value) -> Result<ResolvedRule, &'static str> {
    let object = entry.as_object().ok_or("Expected an object.")?;
    let key = object
        .get("key")
        .and_then(Value::as_str)
        .ok_or("Expected a shortcut string.")?;
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .filter(|c| valid_command(c))
        .ok_or("Unknown keybinding command.")?;
    let when = object
        .get("when")
        .map(|when| when.as_str().ok_or("Expected a when-expression string."))
        .transpose()?;
    compile_rule(key, command, when)
}

fn compile_rule(
    key: &str,
    command: &str,
    when: Option<&str>,
) -> Result<ResolvedRule, &'static str> {
    let key = key.trim_matches(js_whitespace);
    if !(1..=64).contains(&key.encode_utf16().count()) {
        return Err("Shortcut must contain 1 to 64 characters.");
    }
    let shortcut = parse_shortcut(key).ok_or("Invalid shortcut.")?;
    let when_ast = when
        .map(|when| {
            let when = when.trim_matches(js_whitespace);
            if !(1..=256).contains(&when.encode_utf16().count()) {
                return Err("When-expression must contain 1 to 256 characters.");
            }
            parse_when(when).ok_or("Invalid when-expression.")
        })
        .transpose()?;
    Ok(ResolvedRule {
        command: command.into(),
        shortcut,
        when_ast,
    })
}

fn parse_shortcut(key: &str) -> Option<Shortcut> {
    let lower = key.to_lowercase();
    let mut tokens: Vec<_> = lower
        .split('+')
        .map(|token| token.trim_matches(js_whitespace))
        .collect();
    let mut empty = 0;
    while tokens.last() == Some(&"") {
        tokens.pop();
        empty += 1;
    }
    match empty {
        0 => {}
        2 => tokens.push("+"),
        _ => return None,
    }
    let mut shortcut = Shortcut::default();
    for token in tokens {
        match token {
            "cmd" | "meta" => shortcut.meta_key = true,
            "ctrl" | "control" => shortcut.ctrl_key = true,
            "shift" => shortcut.shift_key = true,
            "alt" | "option" => shortcut.alt_key = true,
            "mod" => shortcut.mod_key = true,
            k if !k.is_empty() && shortcut.key.is_empty() && !k.chars().any(js_whitespace) => {
                shortcut.key = match k {
                    "space" => " ",
                    "esc" => "escape",
                    k => k,
                }
                .into();
            }
            _ => return None,
        }
    }
    (!shortcut.key.is_empty()).then_some(shortcut)
}

#[derive(Clone, Copy, PartialEq)]
enum Token<'a> {
    Identifier(&'a str),
    Not,
    And,
    Or,
    Left,
    Right,
}

fn parse_when(mut expression: &str) -> Option<WhenNode> {
    // Enforce the original 256-UTF-16-unit wire bound even when called
    // directly. This bounds temporary data before AST validation.
    if expression.encode_utf16().take(257).count() > 256 {
        return None;
    }
    let mut tokens = Vec::new();
    while !expression.is_empty() {
        expression = expression.trim_start_matches(js_whitespace);
        if expression.is_empty() {
            break;
        }
        let (token, consumed) = match expression.as_bytes() {
            [b'&', b'&', ..] => (Token::And, 2),
            [b'|', b'|', ..] => (Token::Or, 2),
            [b'!', ..] => (Token::Not, 1),
            [b'(', ..] => (Token::Left, 1),
            [b')', ..] => (Token::Right, 1),
            [head, rest @ ..] if head.is_ascii_alphabetic() || *head == b'_' => {
                let len = 1 + rest
                    .iter()
                    .take_while(|ch| ch.is_ascii_alphanumeric() || b"_.-".contains(ch))
                    .count();
                (Token::Identifier(&expression[..len]), len)
            }
            _ => return None,
        };
        tokens.push(token);
        expression = &expression[consumed..];
    }
    let mut parser = WhenParser {
        tokens: &tokens,
        index: 0,
    };
    let ast = parser.or(0)?;
    if parser.index != tokens.len() || !bounded_ast(&ast) {
        return None;
    }
    Some(ast)
}

// Preview safety limit: the original caps parsed parenthesis/negation depth,
// but not the emitted AST after left-associative folding. Apply the same
// numerical limit to the whole wire AST as a stricter contract here.
fn bounded_ast(ast: &WhenNode) -> bool {
    let mut stack = vec![(ast, 0)];
    while let Some((node, depth)) = stack.pop() {
        if depth > MAX_WHEN_DEPTH {
            return false;
        }
        match node {
            WhenNode::Identifier { .. } => {}
            WhenNode::Not { node } => stack.push((node, depth + 1)),
            WhenNode::And { left, right } | WhenNode::Or { left, right } => {
                stack.push((left, depth + 1));
                stack.push((right, depth + 1));
            }
        }
    }
    true
}

struct WhenParser<'a> {
    tokens: &'a [Token<'a>],
    index: usize,
}

impl WhenParser<'_> {
    fn eat(&mut self, token: Token<'_>) -> bool {
        if self.tokens.get(self.index) == Some(&token) {
            self.index += 1;
            true
        } else {
            false
        }
    }

    fn or(&mut self, depth: usize) -> Option<WhenNode> {
        let mut left = self.and(depth)?;
        while self.eat(Token::Or) {
            left = WhenNode::Or {
                left: Box::new(left),
                right: Box::new(self.and(depth)?),
            };
        }
        Some(left)
    }

    fn and(&mut self, depth: usize) -> Option<WhenNode> {
        let mut left = self.unary(depth)?;
        while self.eat(Token::And) {
            left = WhenNode::And {
                left: Box::new(left),
                right: Box::new(self.unary(depth)?),
            };
        }
        Some(left)
    }

    fn unary(&mut self, depth: usize) -> Option<WhenNode> {
        if depth > MAX_WHEN_DEPTH {
            return None;
        }
        let mut negations = 0;
        while self.eat(Token::Not) {
            negations += 1;
            if negations > MAX_WHEN_DEPTH {
                return None;
            }
        }
        let mut node = match self.tokens.get(self.index).copied()? {
            Token::Identifier(name) => {
                self.index += 1;
                WhenNode::Identifier { name: name.into() }
            }
            Token::Left => {
                self.index += 1;
                let node = self.or(depth + 1)?;
                if !self.eat(Token::Right) {
                    return None;
                }
                node
            }
            _ => return None,
        };
        for _ in 0..negations {
            node = WhenNode::Not {
                node: Box::new(node),
            };
        }
        Some(node)
    }
}
// Pinned STATIC_KEYBINDING_COMMANDS after expanding imported jump arrays.
const STATIC_COMMANDS: &[&str] = &[
    "thread.jump.1",
    "thread.jump.2",
    "thread.jump.3",
    "thread.jump.4",
    "thread.jump.5",
    "thread.jump.6",
    "thread.jump.7",
    "thread.jump.8",
    "thread.jump.9",
    "modelPicker.jump.1",
    "modelPicker.jump.2",
    "modelPicker.jump.3",
    "modelPicker.jump.4",
    "modelPicker.jump.5",
    "modelPicker.jump.6",
    "modelPicker.jump.7",
    "modelPicker.jump.8",
    "modelPicker.jump.9",
    "thread.stop",
    "thread.steerQueuedMessage",
    "thread.editQueuedMessage",
    "thread.previous",
    "thread.next",
    "thread.copyReference",
    "thread.settle",
    "thread.pin",
    "thread.regenerateTitle",
    "thread.undo",
    "modelPicker.toggle",
    "modelPicker.previousProvider",
    "modelPicker.nextProvider",
    "workspace.focusNext",
    "workspace.focusPrevious",
    "sidebar.toggle",
    "navigation.back",
    "navigation.forward",
    "terminal.toggle",
    "terminal.split",
    "terminal.splitVertical",
    "terminal.new",
    "terminal.close",
    "terminal.previous",
    "terminal.next",
    "rightPanel.toggle",
    "rightPanel.new",
    "threadPanel.toggle",
    "rightPanel.toggleMaximized",
    "rightPanel.close",
    "view.reopenClosed",
    "pullRequest.copyNumber",
    "diff.toggle",
    "preview.toggle",
    "preview.refresh",
    "preview.focusUrl",
    "preview.zoomIn",
    "preview.zoomOut",
    "preview.resetZoom",
    "preview.find",
    "commandPalette.toggle",
    "filePicker.toggle",
    "projectSearch.toggle",
    "usage.open",
    "theme.select",
    "appearance.cycle",
    "themeEditor.toggle",
    "composer.stash",
    "composer.sendAlternate",
    "composer.sendBackground",
    "composer.sendAndNewThread",
    "composer.dictation",
    "composer.host",
    "composer.cycleHost",
    "composer.effort",
    "composer.increaseEffort",
    "composer.decreaseEffort",
    "composer.mode",
    "composer.workspace",
    "composer.previousWorktree",
    "composer.branch",
    "chat.new",
    "chat.newLocal",
    "chat.newWithoutProject",
    "chat.find",
    "editor.openFavorite",
    "usage.cost",
    "usage.tokens",
    "usage.limits",
    "usage.period.day",
    "usage.period.week",
    "usage.period.month",
    "usage.period.quarter",
];

// Pinned DEFAULT_KEYBINDINGS in evaluation order, with jump entries expanded.
const DEFAULTS: &[(&str, &str, Option<&str>)] = &[
    ("mod+b", "sidebar.toggle", None),
    ("f6", "workspace.focusNext", None),
    ("shift+f6", "workspace.focusPrevious", None),
    ("mod+f6", "workspace.focusNext", None),
    ("mod+shift+f6", "workspace.focusPrevious", None),
    ("mod+[", "navigation.back", Some("!terminalFocus")),
    ("mod+]", "navigation.forward", Some("!terminalFocus")),
    ("mod+j", "terminal.toggle", None),
    ("mod+alt+b", "rightPanel.toggle", None),
    ("mod+alt+e", "rightPanel.toggleMaximized", None),
    ("mod+shift+b", "threadPanel.toggle", Some("!terminalFocus")),
    (
        "mod+t",
        "rightPanel.new",
        Some("rightPanelOpen && !terminalFocus"),
    ),
    ("mod+d", "terminal.split", Some("terminalFocus")),
    (
        "mod+shift+d",
        "terminal.splitVertical",
        Some("terminalFocus"),
    ),
    ("mod+shift+d", "composer.dictation", Some("!terminalFocus")),
    ("mod+n", "terminal.new", Some("terminalFocus")),
    ("mod+w", "terminal.close", Some("terminalFocus")),
    (
        "ctrl+alt+[",
        "terminal.previous",
        Some("terminalFocus && !isMac"),
    ),
    (
        "ctrl+alt+]",
        "terminal.next",
        Some("terminalFocus && !isMac"),
    ),
    ("mod+w", "rightPanel.close", Some("!terminalFocus")),
    ("mod+shift+t", "view.reopenClosed", None),
    ("mod+d", "diff.toggle", Some("!terminalFocus")),
    ("mod+shift+j", "preview.toggle", None),
    ("mod+r", "preview.refresh", Some("previewFocus")),
    ("mod+l", "preview.focusUrl", Some("previewFocus")),
    ("mod+=", "preview.zoomIn", Some("previewFocus")),
    ("mod++", "preview.zoomIn", Some("previewFocus")),
    ("mod+-", "preview.zoomOut", Some("previewFocus")),
    ("mod+0", "preview.resetZoom", Some("previewFocus")),
    ("mod+f", "preview.find", Some("previewFocus")),
    ("mod+k", "commandPalette.toggle", Some("!terminalFocus")),
    ("mod+p", "filePicker.toggle", Some("!terminalFocus")),
    (
        "mod+shift+f",
        "projectSearch.toggle",
        Some("!terminalFocus"),
    ),
    ("mod+u", "usage.open", Some("!terminalFocus")),
    ("mod+alt+a", "theme.select", Some("!terminalFocus")),
    (
        "mod+alt+shift+a",
        "appearance.cycle",
        Some("!terminalFocus"),
    ),
    ("mod+alt+shift+t", "themeEditor.toggle", None),
    ("mod+s", "composer.stash", Some("!terminalFocus")),
    (
        "mod+shift+enter",
        "thread.steerQueuedMessage",
        Some("!terminalFocus"),
    ),
    (
        "alt+arrowup",
        "thread.editQueuedMessage",
        Some("composerFocus"),
    ),
    (
        "mod+enter",
        "composer.sendAlternate",
        Some("composerFocus && turnRunning"),
    ),
    (
        "mod+enter",
        "composer.sendBackground",
        Some("composerFocus && draftThreadRoute"),
    ),
    (
        "mod+alt+enter",
        "composer.sendBackground",
        Some("composerFocus && draftThreadRoute"),
    ),
    (
        "mod+alt+enter",
        "composer.sendAndNewThread",
        Some("composerFocus && !draftThreadRoute"),
    ),
    ("mod+n", "chat.new", Some("!terminalFocus")),
    ("mod+shift+o", "chat.new", Some("!terminalFocus")),
    ("mod+shift+n", "chat.newLocal", Some("!terminalFocus")),
    (
        "mod+alt+n",
        "chat.newWithoutProject",
        Some("!terminalFocus"),
    ),
    (
        "mod+f",
        "chat.find",
        Some("!terminalFocus && !previewFocus"),
    ),
    ("mod+shift+m", "modelPicker.toggle", Some("!terminalFocus")),
    ("mod+shift+h", "composer.host", Some("!terminalFocus")),
    ("mod+shift+e", "composer.effort", Some("!terminalFocus")),
    ("mod+shift+a", "composer.mode", Some("!terminalFocus")),
    ("mod+shift+x", "composer.workspace", Some("!terminalFocus")),
    ("mod+shift+g", "composer.branch", Some("!terminalFocus")),
    (
        "mod+shift+l",
        "composer.previousWorktree",
        Some("!terminalFocus"),
    ),
    (
        "mod+shift+k",
        "pullRequest.copyNumber",
        Some("!terminalFocus"),
    ),
    (
        "mod+shift+arrowup",
        "modelPicker.previousProvider",
        Some("modelPickerOpen"),
    ),
    (
        "mod+shift+arrowdown",
        "modelPicker.nextProvider",
        Some("modelPickerOpen"),
    ),
    ("mod+o", "editor.openFavorite", None),
    ("mod+shift+[", "thread.previous", None),
    ("mod+shift+]", "thread.next", None),
    (
        "cmd+shift+[",
        "terminal.previous",
        Some("terminalFocus && isMac"),
    ),
    (
        "cmd+shift+]",
        "terminal.next",
        Some("terminalFocus && isMac"),
    ),
    (
        "mod+shift+c",
        "thread.copyReference",
        Some("!terminalFocus"),
    ),
    ("mod+shift+s", "thread.settle", Some("!terminalFocus")),
    ("mod+shift+p", "thread.pin", Some("!terminalFocus")),
    (
        "mod+z",
        "thread.undo",
        Some("!terminalFocus && !editableFocus"),
    ),
    (
        "mod+1",
        "thread.jump.1",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+2",
        "thread.jump.2",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+3",
        "thread.jump.3",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+4",
        "thread.jump.4",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+5",
        "thread.jump.5",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+6",
        "thread.jump.6",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+7",
        "thread.jump.7",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+8",
        "thread.jump.8",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+9",
        "thread.jump.9",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+1",
        "modelPicker.jump.1",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+2",
        "modelPicker.jump.2",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+3",
        "modelPicker.jump.3",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+4",
        "modelPicker.jump.4",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+5",
        "modelPicker.jump.5",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+6",
        "modelPicker.jump.6",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+7",
        "modelPicker.jump.7",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+8",
        "modelPicker.jump.8",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+9",
        "modelPicker.jump.9",
        Some("modelPickerOpen && isDesktop"),
    ),
    ("c", "usage.cost", Some("usagePageOpen")),
    ("t", "usage.tokens", Some("usagePageOpen")),
    ("l", "usage.limits", Some("usagePageOpen")),
    ("mod+shift+1", "usage.period.day", Some("usagePageOpen")),
    ("mod+shift+2", "usage.period.week", Some("usagePageOpen")),
    ("mod+shift+3", "usage.period.month", Some("usagePageOpen")),
    ("mod+shift+4", "usage.period.quarter", Some("usagePageOpen")),
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sha2::{Digest, Sha256};

    #[test]
    fn exact_default_sequence_matches_pinned_typescript_compiler() {
        // SHA-256 of original DEFAULT_RESOLVED_KEYBINDINGS after recursive
        // JSON key sorting; original shared module executed at the fork ref.
        let state = resolve_keybindings(None);
        assert!(state.issues.is_empty());
        assert_eq!(state.keybindings.len(), 93);
        let canonical =
            serde_json::to_vec(&serde_json::to_value(state.keybindings).unwrap()).unwrap();
        assert_eq!(
            hex::encode(Sha256::digest(canonical)),
            "242b6e5845cbfb0ba5b3ab94383d499c827b7cc84e3dbc6cb85b6024de469d59"
        );
    }

    #[test]
    fn original_style_comments_aliases_precedence_and_invalid_entry_indexes() {
        let state = resolve_keybindings(Some(
            r#"[
          /* keep the two comment syntaxes inside quoted values */
          {"key":" Cmd + SPACE ", "command":"sidebar.toggle", "when":"left || right && !blocked",},
          {"key":"ctrl+x+y", "command":"chat.new"},
          {"key":"mod++", "command":"script.quick-build.run"},
          {"key":"alt+esc", "command":"thread.stop", "when":"a & b"},
          {"key":"ctrl+;", "command":"script.Not-A-Slug.run"},
          {"key":"//", "command":"thread.next"},
        ]"#,
        ));
        assert_eq!(
            state
                .issues
                .iter()
                .map(|issue| match issue {
                    Issue::InvalidEntry { index, .. } => *index,
                    Issue::MalformedConfig { .. } => unreachable!(),
                })
                .collect::<Vec<_>>(),
            vec![1, 3, 4]
        );
        assert!(
            !state
                .keybindings
                .iter()
                .any(|r| r.command == "sidebar.toggle" && r.shortcut.mod_key)
        );
        let tail = &state.keybindings[state.keybindings.len() - 3..];
        assert_eq!(tail[0].command, "sidebar.toggle");
        assert!(tail[0].shortcut.meta_key);
        assert_eq!(tail[0].shortcut.key, " ");
        assert_eq!(
            serde_json::to_value(&tail[0].when_ast).unwrap(),
            json!({
                "type":"or", "left":{"type":"identifier","name":"left"},
                "right":{"type":"and", "left":{"type":"identifier","name":"right"},
                "right":{"type":"not","node":{"type":"identifier","name":"blocked"}}},
            })
        );
        assert_eq!(tail[1].shortcut.key, "+");
        assert_eq!(tail[2].shortcut.key, "//");
    }

    #[test]
    fn malformed_or_overlarge_config_falls_back_and_valid_tail_stays_bounded() {
        let defaults = resolve_keybindings(None).keybindings;
        for broken in ["[ , ]", "{}", "/*", "[] []", "[1,,]"] {
            let state = resolve_keybindings(Some(broken));
            assert_eq!(state.keybindings, defaults);
            assert!(matches!(
                state.issues.as_slice(),
                [Issue::MalformedConfig { .. }]
            ));
        }
        let rows: Vec<_> = (0..270)
            .map(|n| json!({"key": format!("mod+k{n}"),"command":"thread.stop"}))
            .collect();
        let raw = serde_json::to_string(&rows).unwrap();
        let state = resolve_keybindings(Some(&raw));
        assert!(state.issues.is_empty());
        assert_eq!(state.keybindings.len(), 256);
        assert_eq!(state.keybindings[0].shortcut.key, "k14");
        assert_eq!(state.keybindings[255].shortcut.key, "k269");
        let large = " ".repeat(MAX_INPUT_BYTES + 1);
        assert!(matches!(
            resolve_keybindings(Some(&large)).issues.as_slice(),
            [Issue::MalformedConfig { .. }]
        ));
    }

    #[test]
    fn when_parser_respects_original_limits() {
        assert!(parse_when(&format!("{}a{}", "(".repeat(64), ")".repeat(64))).is_some());
        assert!(parse_when(&format!("{}a{}", "(".repeat(65), ")".repeat(65))).is_none());
        assert!(parse_when(&format!("{}a", "!".repeat(64))).is_some());
        assert!(parse_when(&format!("{}a", "!".repeat(65))).is_none());
        // A flat chain can stay within the source length yet exceed final AST depth.
        assert!(parse_when(&format!("{}a", "a||".repeat(64))).is_some());
        assert!(parse_when(&format!("{}a", "a||".repeat(65))).is_none());
        assert!(parse_when(&format!("{}a", "a||".repeat(100_000))).is_none());
    }
}
