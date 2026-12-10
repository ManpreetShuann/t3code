//! The original's keybinding system: shortcut and `when` parsing, the compiled
//! defaults, event matching, and the labels shown beside commands.
//!
//! Ported from `packages/shared/src/keybindings.ts`, `keybindingMatching.ts`
//! and `apps/web/src/keybindings.ts`. The keyboard layout map the original
//! reads from the browser has no GPUI counterpart, so event keys resolve the
//! way the original resolves them without one.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

pub(crate) const MAX_KEYBINDINGS_COUNT: usize = 256;
pub(crate) const MAX_WHEN_EXPRESSION_DEPTH: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shortcut {
    pub(crate) key: String,
    pub(crate) meta: bool,
    pub(crate) ctrl: bool,
    pub(crate) shift: bool,
    pub(crate) alt: bool,
    pub(crate) modifier: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum When {
    Identifier(String),
    Not(Box<When>),
    And(Box<When>, Box<When>),
    Or(Box<When>, Box<When>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rule {
    pub(crate) command: String,
    pub(crate) shortcut: Shortcut,
    pub(crate) when: Option<When>,
}

/// A rule as written in `keybindings.json`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RawRule {
    pub(crate) key: &'static str,
    pub(crate) command: &'static str,
    pub(crate) when: Option<&'static str>,
}

const fn rule(key: &'static str, command: &'static str, when: Option<&'static str>) -> RawRule {
    RawRule { key, command, when }
}

pub(crate) const THREAD_JUMP_COMMANDS: [&str; 9] = [
    "thread.jump.1",
    "thread.jump.2",
    "thread.jump.3",
    "thread.jump.4",
    "thread.jump.5",
    "thread.jump.6",
    "thread.jump.7",
    "thread.jump.8",
    "thread.jump.9",
];

pub(crate) const MODEL_PICKER_JUMP_COMMANDS: [&str; 9] = [
    "modelPicker.jump.1",
    "modelPicker.jump.2",
    "modelPicker.jump.3",
    "modelPicker.jump.4",
    "modelPicker.jump.5",
    "modelPicker.jump.6",
    "modelPicker.jump.7",
    "modelPicker.jump.8",
    "modelPicker.jump.9",
];

const JUMP_KEYS: [&str; 9] = [
    "mod+1", "mod+2", "mod+3", "mod+4", "mod+5", "mod+6", "mod+7", "mod+8", "mod+9",
];

const STATIC_DEFAULTS: &[RawRule] = &[
    rule("mod+b", "sidebar.toggle", None),
    rule("f6", "workspace.focusNext", None),
    rule("shift+f6", "workspace.focusPrevious", None),
    rule("mod+f6", "workspace.focusNext", None),
    rule("mod+shift+f6", "workspace.focusPrevious", None),
    rule("mod+[", "navigation.back", Some("!terminalFocus")),
    rule("mod+]", "navigation.forward", Some("!terminalFocus")),
    rule("mod+j", "terminal.toggle", None),
    rule("mod+alt+b", "rightPanel.toggle", None),
    rule("mod+alt+e", "rightPanel.toggleMaximized", None),
    rule("mod+shift+b", "threadPanel.toggle", Some("!terminalFocus")),
    rule("mod+t", "rightPanel.new", Some("rightPanelOpen && !terminalFocus")),
    rule("mod+d", "terminal.split", Some("terminalFocus")),
    rule("mod+shift+d", "terminal.splitVertical", Some("terminalFocus")),
    rule("mod+shift+d", "composer.dictation", Some("!terminalFocus")),
    rule("mod+n", "terminal.new", Some("terminalFocus")),
    rule("mod+w", "terminal.close", Some("terminalFocus")),
    rule("ctrl+alt+[", "terminal.previous", Some("terminalFocus && !isMac")),
    rule("ctrl+alt+]", "terminal.next", Some("terminalFocus && !isMac")),
    rule("mod+w", "rightPanel.close", Some("!terminalFocus")),
    rule("mod+shift+t", "view.reopenClosed", None),
    rule("mod+d", "diff.toggle", Some("!terminalFocus")),
    rule("mod+shift+j", "preview.toggle", None),
    rule("mod+r", "preview.refresh", Some("previewFocus")),
    rule("mod+l", "preview.focusUrl", Some("previewFocus")),
    rule("mod+=", "preview.zoomIn", Some("previewFocus")),
    rule("mod++", "preview.zoomIn", Some("previewFocus")),
    rule("mod+-", "preview.zoomOut", Some("previewFocus")),
    rule("mod+0", "preview.resetZoom", Some("previewFocus")),
    rule("mod+f", "preview.find", Some("previewFocus")),
    rule("mod+k", "commandPalette.toggle", Some("!terminalFocus")),
    rule("mod+p", "filePicker.toggle", Some("!terminalFocus")),
    rule("mod+shift+f", "projectSearch.toggle", Some("!terminalFocus")),
    rule("mod+u", "usage.open", Some("!terminalFocus")),
    rule("mod+alt+a", "theme.select", Some("!terminalFocus")),
    rule("mod+alt+shift+a", "appearance.cycle", Some("!terminalFocus")),
    rule("mod+alt+shift+t", "themeEditor.toggle", None),
    rule("mod+s", "composer.stash", Some("!terminalFocus")),
    rule("mod+shift+enter", "thread.steerQueuedMessage", Some("!terminalFocus")),
    rule("alt+arrowup", "thread.editQueuedMessage", Some("composerFocus")),
    rule("mod+enter", "composer.sendAlternate", Some("composerFocus && turnRunning")),
    rule("mod+enter", "composer.sendBackground", Some("composerFocus && draftThreadRoute")),
    rule("mod+alt+enter", "composer.sendBackground", Some("composerFocus && draftThreadRoute")),
    rule("mod+alt+enter", "composer.sendAndNewThread", Some("composerFocus && !draftThreadRoute")),
    rule(
        "mod+enter",
        "composer.sendAndNextThread",
        Some("composerFocus && !draftThreadRoute && !turnRunning"),
    ),
    rule(
        "ctrl+enter",
        "thread.steerQueuedMessage",
        Some(
            "!terminalFocus && (!editableFocus || composerFocus) && (isMac || !composerFocus || composerEmpty)",
        ),
    ),
    rule("mod+n", "chat.new", Some("!terminalFocus")),
    rule("mod+shift+o", "chat.new", Some("!terminalFocus")),
    rule("mod+shift+n", "chat.newLocal", Some("!terminalFocus")),
    rule("mod+alt+n", "chat.newWithoutProject", Some("!terminalFocus")),
    rule("mod+f", "chat.find", Some("!terminalFocus && !previewFocus")),
    rule("mod+shift+m", "modelPicker.toggle", Some("!terminalFocus")),
    rule("mod+shift+h", "composer.host", Some("!terminalFocus")),
    rule("mod+shift+e", "composer.effort", Some("!terminalFocus")),
    rule("mod+shift+a", "composer.mode", Some("!terminalFocus")),
    rule("mod+shift+x", "composer.workspace", Some("!terminalFocus")),
    rule("mod+shift+g", "composer.branch", Some("!terminalFocus")),
    rule("mod+shift+l", "composer.previousWorktree", Some("!terminalFocus")),
    rule("mod+shift+k", "pullRequest.copyNumber", Some("!terminalFocus")),
    rule("mod+shift+arrowup", "modelPicker.previousProvider", Some("modelPickerOpen")),
    rule("mod+shift+arrowdown", "modelPicker.nextProvider", Some("modelPickerOpen")),
    rule("mod+o", "editor.openFavorite", None),
    rule("mod+shift+[", "thread.previous", None),
    rule("mod+shift+]", "thread.next", None),
    rule("cmd+shift+[", "terminal.previous", Some("terminalFocus && isMac")),
    rule("cmd+shift+]", "terminal.next", Some("terminalFocus && isMac")),
    rule("mod+shift+c", "thread.copyReference", Some("!terminalFocus")),
    rule("mod+shift+s", "thread.settle", Some("!terminalFocus")),
    rule("mod+shift+p", "thread.pin", Some("!terminalFocus")),
    rule("mod+z", "thread.undo", Some("!terminalFocus && !editableFocus")),
];

const USAGE_DEFAULTS: &[RawRule] = &[
    rule("c", "usage.cost", Some("usagePageOpen")),
    rule("t", "usage.tokens", Some("usagePageOpen")),
    rule("l", "usage.limits", Some("usagePageOpen")),
    rule("mod+shift+1", "usage.period.day", Some("usagePageOpen")),
    rule("mod+shift+2", "usage.period.week", Some("usagePageOpen")),
    rule("mod+shift+3", "usage.period.month", Some("usagePageOpen")),
    rule("mod+shift+4", "usage.period.quarter", Some("usagePageOpen")),
];

/// `DEFAULT_KEYBINDINGS`, in the original's order: the static rules, the
/// thread jumps, the model picker jumps, then the usage page rules.
pub(crate) fn default_raw_rules() -> Vec<RawRule> {
    let mut rules = STATIC_DEFAULTS.to_vec();
    rules.extend(
        THREAD_JUMP_COMMANDS
            .iter()
            .zip(JUMP_KEYS)
            .map(|(command, key)| rule(key, command, Some("!modelPickerOpen && isDesktop"))),
    );
    rules.extend(
        MODEL_PICKER_JUMP_COMMANDS
            .iter()
            .zip(JUMP_KEYS)
            .map(|(command, key)| rule(key, command, Some("modelPickerOpen && isDesktop"))),
    );
    rules.extend_from_slice(USAGE_DEFAULTS);
    rules
}

fn normalize_key_token(token: &str) -> String {
    match token {
        "space" => " ".to_owned(),
        "esc" => "escape".to_owned(),
        other => other.to_owned(),
    }
}

pub(crate) fn parse_shortcut(value: &str) -> Option<Shortcut> {
    let lowered = value.to_lowercase();
    let mut tokens: Vec<&str> = lowered.split('+').map(str::trim).collect();
    let mut trailing_empty = 0;
    while tokens.last() == Some(&"") {
        trailing_empty += 1;
        tokens.pop();
    }
    match trailing_empty {
        0 => {}
        2 => tokens.push("+"),
        _ => return None,
    }
    if tokens.is_empty() || tokens.iter().any(|token| token.is_empty()) {
        return None;
    }
    let mut key: Option<String> = None;
    let mut shortcut = Shortcut {
        key: String::new(),
        meta: false,
        ctrl: false,
        shift: false,
        alt: false,
        modifier: false,
    };
    for token in tokens {
        match token {
            "cmd" | "meta" => shortcut.meta = true,
            "ctrl" | "control" => shortcut.ctrl = true,
            "shift" => shortcut.shift = true,
            "alt" | "option" => shortcut.alt = true,
            "mod" => shortcut.modifier = true,
            other => {
                if key.is_some() || other.chars().any(char::is_whitespace) {
                    return None;
                }
                key = Some(normalize_key_token(other));
            }
        }
    }
    shortcut.key = key?;
    Some(shortcut)
}

#[derive(Debug, PartialEq, Eq)]
enum WhenToken {
    Identifier(String),
    Not,
    And,
    Or,
    LParen,
    RParen,
}

fn tokenize_when(expression: &str) -> Option<Vec<WhenToken>> {
    let chars: Vec<char> = expression.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let current = chars[index];
        if current.is_whitespace() {
            index += 1;
        } else if current == '&' && chars.get(index + 1) == Some(&'&') {
            tokens.push(WhenToken::And);
            index += 2;
        } else if current == '|' && chars.get(index + 1) == Some(&'|') {
            tokens.push(WhenToken::Or);
            index += 2;
        } else if current == '!' {
            tokens.push(WhenToken::Not);
            index += 1;
        } else if current == '(' {
            tokens.push(WhenToken::LParen);
            index += 1;
        } else if current == ')' {
            tokens.push(WhenToken::RParen);
            index += 1;
        } else if current.is_ascii_alphabetic() || current == '_' {
            let start = index;
            while index < chars.len()
                && (chars[index].is_ascii_alphanumeric() || matches!(chars[index], '_' | '.' | '-'))
            {
                index += 1;
            }
            tokens.push(WhenToken::Identifier(chars[start..index].iter().collect()));
        } else {
            return None;
        }
    }
    Some(tokens)
}

struct WhenParser {
    tokens: Vec<WhenToken>,
    index: usize,
}

impl WhenParser {
    fn primary(&mut self, depth: usize) -> Option<When> {
        if depth > MAX_WHEN_EXPRESSION_DEPTH {
            return None;
        }
        match self.tokens.get(self.index)? {
            WhenToken::Identifier(name) => {
                let node = When::Identifier(name.clone());
                self.index += 1;
                Some(node)
            }
            WhenToken::LParen => {
                self.index += 1;
                let inner = self.or(depth + 1)?;
                if self.tokens.get(self.index) != Some(&WhenToken::RParen) {
                    return None;
                }
                self.index += 1;
                Some(inner)
            }
            _ => None,
        }
    }

    fn unary(&mut self, depth: usize) -> Option<When> {
        let mut nots = 0;
        while self.tokens.get(self.index) == Some(&WhenToken::Not) {
            self.index += 1;
            nots += 1;
            if nots > MAX_WHEN_EXPRESSION_DEPTH {
                return None;
            }
        }
        let mut node = self.primary(depth)?;
        for _ in 0..nots {
            node = When::Not(Box::new(node));
        }
        Some(node)
    }

    fn and(&mut self, depth: usize) -> Option<When> {
        let mut left = self.unary(depth)?;
        while self.tokens.get(self.index) == Some(&WhenToken::And) {
            self.index += 1;
            let right = self.unary(depth)?;
            left = When::And(Box::new(left), Box::new(right));
        }
        Some(left)
    }

    fn or(&mut self, depth: usize) -> Option<When> {
        let mut left = self.and(depth)?;
        while self.tokens.get(self.index) == Some(&WhenToken::Or) {
            self.index += 1;
            let right = self.and(depth)?;
            left = When::Or(Box::new(left), Box::new(right));
        }
        Some(left)
    }
}

pub(crate) fn parse_when(expression: &str) -> Option<When> {
    let tokens = tokenize_when(expression)?;
    if tokens.is_empty() {
        return None;
    }
    let mut parser = WhenParser { tokens, index: 0 };
    let ast = parser.or(0)?;
    (parser.index == parser.tokens.len()).then_some(ast)
}

pub(crate) fn compile_rule(key: &str, command: &str, when: Option<&str>) -> Option<Rule> {
    let shortcut = parse_shortcut(key)?;
    let when = match when {
        Some(expression) => Some(parse_when(expression)?),
        None => None,
    };
    Some(Rule {
        command: command.to_owned(),
        shortcut,
        when,
    })
}

pub(crate) fn compile_config(rules: &[(String, String, Option<String>)]) -> Vec<Rule> {
    let compiled: Vec<Rule> = rules
        .iter()
        .filter_map(|(key, command, when)| compile_rule(key, command, when.as_deref()))
        .collect();
    let skip = compiled.len().saturating_sub(MAX_KEYBINDINGS_COUNT);
    compiled.into_iter().skip(skip).collect()
}

pub(crate) fn default_rules() -> Vec<Rule> {
    default_raw_rules()
        .into_iter()
        .filter_map(|raw| compile_rule(raw.key, raw.command, raw.when))
        .collect()
}

fn when_from_json(value: &Value) -> Option<When> {
    match value.get("type")?.as_str()? {
        "identifier" => Some(When::Identifier(value.get("name")?.as_str()?.to_owned())),
        "not" => Some(When::Not(Box::new(when_from_json(value.get("node")?)?))),
        "and" => Some(When::And(
            Box::new(when_from_json(value.get("left")?)?),
            Box::new(when_from_json(value.get("right")?)?),
        )),
        "or" => Some(When::Or(
            Box::new(when_from_json(value.get("left")?)?),
            Box::new(when_from_json(value.get("right")?)?),
        )),
        _ => None,
    }
}

/// The `keybindings` array of `server.getConfig`. Rules that do not decode
/// are dropped, as the original's forward-compatible array does.
pub(crate) fn rules_from_config(keybindings: &Value) -> Vec<Rule> {
    let Some(items) = keybindings.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let shortcut = item.get("shortcut")?;
            let flag = |name: &str| shortcut.get(name).and_then(Value::as_bool);
            let when = match item.get("whenAst") {
                Some(ast) => Some(when_from_json(ast)?),
                None => None,
            };
            Some(Rule {
                command: item.get("command")?.as_str()?.to_owned(),
                shortcut: Shortcut {
                    key: shortcut.get("key")?.as_str()?.to_owned(),
                    meta: flag("metaKey")?,
                    ctrl: flag("ctrlKey")?,
                    shift: flag("shiftKey")?,
                    alt: flag("altKey")?,
                    modifier: flag("modKey")?,
                },
                when,
            })
        })
        .collect()
}

pub(crate) fn merge_with_defaults(custom: Vec<Rule>) -> Vec<Rule> {
    let defaults = default_rules();
    if custom.is_empty() {
        return defaults;
    }
    let overridden: HashSet<&str> = custom.iter().map(|rule| rule.command.as_str()).collect();
    let mut merged: Vec<Rule> = defaults
        .into_iter()
        .filter(|rule| !overridden.contains(rule.command.as_str()))
        .collect();
    merged.extend(custom);
    let skip = merged.len().saturating_sub(MAX_KEYBINDINGS_COUNT);
    merged.into_iter().skip(skip).collect()
}

pub(crate) fn is_mac_platform(platform: &str) -> bool {
    let lowered = platform.to_lowercase();
    ["mac", "iphone", "ipad", "ipod"]
        .iter()
        .any(|name| lowered.contains(name))
}

/// The composer's `Mod+Enter` is persisted once and resolved against the send
/// preference: when the composer needs a modifier to send, the alternate send
/// commands move to `Mod+Shift+Enter`.
pub(crate) fn shortcut_for_composer_modifier(
    rule: &Rule,
    composer_requires_modifier: bool,
) -> Shortcut {
    let shortcut = &rule.shortcut;
    if composer_requires_modifier
        && matches!(
            rule.command.as_str(),
            "composer.sendAlternate" | "composer.sendBackground" | "composer.sendAndNextThread"
        )
        && shortcut.key == "enter"
        && shortcut.modifier
        && !shortcut.meta
        && !shortcut.ctrl
        && !shortcut.alt
        && !shortcut.shift
    {
        return Shortcut {
            shift: true,
            ..shortcut.clone()
        };
    }
    shortcut.clone()
}

/// A key event, the way `ShortcutEventLike` carries one.
#[derive(Clone, Debug, Default)]
pub(crate) struct KeyEvent {
    pub(crate) key: String,
    pub(crate) code: String,
    pub(crate) meta: bool,
    pub(crate) ctrl: bool,
    pub(crate) shift: bool,
    pub(crate) alt: bool,
    pub(crate) repeat: bool,
    pub(crate) is_composing: bool,
    pub(crate) key_code: u32,
}

impl KeyEvent {
    /// The event for a key press, `key` as the browser names it (`Enter`, `a`).
    pub(crate) fn new(key: &str) -> Self {
        let code = match key {
            "Enter" => "Enter".to_owned(),
            other if other.chars().count() == 1 => {
                let ch = other.chars().next().unwrap_or(' ');
                if ch.is_ascii_alphabetic() {
                    format!("Key{}", ch.to_ascii_uppercase())
                } else {
                    String::new()
                }
            }
            other => other.to_owned(),
        };
        Self {
            key: key.to_owned(),
            code,
            ..Self::default()
        }
    }
}

fn event_code_key(code: &str) -> Option<&'static str> {
    Some(match code {
        "Backquote" => "`",
        "Backslash" => "\\",
        "BracketLeft" => "[",
        "BracketRight" => "]",
        "Comma" => ",",
        "Digit0" => "0",
        "Digit1" => "1",
        "Digit2" => "2",
        "Digit3" => "3",
        "Digit4" => "4",
        "Digit5" => "5",
        "Digit6" => "6",
        "Digit7" => "7",
        "Digit8" => "8",
        "Digit9" => "9",
        "Equal" => "=",
        "Minus" => "-",
        "Period" => ".",
        "Quote" => "'",
        "Semicolon" => ";",
        "Slash" => "/",
        _ => return None,
    })
}

fn us_mac_option_letter(glyph: &str) -> Option<char> {
    Some(match glyph {
        "å" => 'a',
        "∫" => 'b',
        "ç" => 'c',
        "∂" => 'd',
        "ƒ" => 'f',
        "©" => 'g',
        "˙" => 'h',
        "∆" => 'j',
        "˚" => 'k',
        "¬" => 'l',
        "µ" => 'm',
        "ø" => 'o',
        "π" => 'p',
        "œ" => 'q',
        "®" => 'r',
        "ß" => 's',
        "†" => 't',
        "√" => 'v',
        "∑" => 'w',
        "≈" => 'x',
        "¥" => 'y',
        "Ω" => 'z',
        _ => return None,
    })
}

pub(crate) fn normalize_event_key(key: &str) -> String {
    let lowered = key.to_lowercase();
    if lowered == "esc" {
        "escape".to_owned()
    } else {
        lowered
    }
}

fn is_single_letter(key: &str) -> bool {
    let mut chars = key.chars();
    matches!((chars.next(), chars.next()), (Some(ch), None) if ch.is_ascii_lowercase())
}

pub(crate) fn shortcut_key_from_event(event: &KeyEvent) -> String {
    let layout_key = normalize_event_key(&event.key);
    if is_single_letter(&layout_key) {
        return layout_key;
    }
    if event.alt
        && let Some(letter) = us_mac_option_letter(&event.key)
        && event.code == format!("Key{}", letter.to_ascii_uppercase())
    {
        return letter.to_string();
    }
    let zoom_plus = layout_key == "+" && !event.shift && !event.alt;
    if zoom_plus && !event.code.starts_with("Digit") {
        return layout_key;
    }
    event_code_key(&event.code)
        .map(str::to_owned)
        .unwrap_or(layout_key)
}

pub(crate) fn resolve_event_keys(event: &KeyEvent, allow_dotted_i: bool) -> HashSet<String> {
    let layout_key = normalize_event_key(&event.key);
    let mut keys = HashSet::new();
    keys.insert(layout_key.clone());
    if allow_dotted_i && layout_key == "i\u{307}" {
        keys.insert("i".to_owned());
    }
    let types_character = event.key.chars().count() == 1 || event.key == "Dead";
    let letter_code = types_character
        .then(|| {
            event
                .code
                .strip_prefix("Key")
                .filter(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_uppercase())
                .map(|rest| rest.to_lowercase())
        })
        .flatten();
    let shortcut_key = shortcut_key_from_event(event);
    if let Some(letter) = letter_code
        && !is_single_letter(&shortcut_key)
    {
        keys.insert(letter);
    }
    keys.insert(shortcut_key);
    keys
}

fn matches_event(
    event: &KeyEvent,
    keys: &HashSet<String>,
    shortcut: &Shortcut,
    is_mac: bool,
) -> bool {
    keys.contains(&shortcut.key)
        && event.meta == (shortcut.meta || (shortcut.modifier && is_mac))
        && event.ctrl == (shortcut.ctrl || (shortcut.modifier && !is_mac))
        && event.shift == shortcut.shift
        && event.alt == shortcut.alt
}

/// The when-clause variables, as `ShortcutMatchContext`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Context {
    flags: HashMap<String, bool>,
}

impl Context {
    pub(crate) fn new(is_mac: bool, is_desktop: bool) -> Self {
        let mut context = Self::default();
        for name in [
            "terminalFocus",
            "terminalOpen",
            "previewFocus",
            "previewOpen",
            "editableFocus",
        ] {
            context.flags.insert(name.to_owned(), false);
        }
        context.flags.insert("isWeb".to_owned(), !is_desktop);
        context.flags.insert("isDesktop".to_owned(), is_desktop);
        context.flags.insert("isMac".to_owned(), is_mac);
        context
    }

    pub(crate) fn with(mut self, name: &str, value: bool) -> Self {
        self.flags.insert(name.to_owned(), value);
        self
    }

    pub(crate) fn get(&self, name: &str) -> bool {
        self.flags.get(name).copied().unwrap_or(false)
    }
}

fn evaluate(node: &When, context: &Context) -> bool {
    match node {
        When::Identifier(name) => match name.as_str() {
            "true" => true,
            "false" => false,
            other => context.get(other),
        },
        When::Not(inner) => !evaluate(inner, context),
        When::And(left, right) => evaluate(left, context) && evaluate(right, context),
        When::Or(left, right) => evaluate(left, context) || evaluate(right, context),
    }
}

fn matches_when(when: Option<&When>, context: &Context) -> bool {
    when.is_none_or(|node| evaluate(node, context))
}

pub(crate) fn shortcut_conflict_key(shortcut: &Shortcut, platform: &str) -> String {
    let mac = is_mac_platform(platform);
    let meta = shortcut.meta || (shortcut.modifier && mac);
    let ctrl = shortcut.ctrl || (shortcut.modifier && !mac);
    format!(
        "{}|{}|{}|{}|{}",
        shortcut.key,
        if meta { "meta" } else { "" },
        if ctrl { "ctrl" } else { "" },
        if shortcut.shift { "shift" } else { "" },
        if shortcut.alt { "alt" } else { "" },
    )
}

/// The shortcuts that currently trigger `command`, after later rules claim
/// the chords they share.
pub(crate) fn effective_shortcuts(
    rules: &[Rule],
    command: &str,
    platform: &str,
    context: &Context,
) -> Vec<Shortcut> {
    let Some(first) = rules.iter().position(|rule| rule.command == command) else {
        return Vec::new();
    };
    let keys: HashSet<&str> = rules
        .iter()
        .filter(|rule| rule.command == command)
        .map(|rule| rule.shortcut.key.as_str())
        .collect();
    let requires_modifier = context.get("composerRequiresModifier");
    let mut claimed = HashSet::new();
    let mut effective = Vec::new();
    for rule in rules[first..].iter().rev() {
        if !keys.contains(rule.shortcut.key.as_str()) || !matches_when(rule.when.as_ref(), context)
        {
            continue;
        }
        let shortcut = shortcut_for_composer_modifier(rule, requires_modifier);
        if !claimed.insert(shortcut_conflict_key(&shortcut, platform)) {
            continue;
        }
        if rule.command == command {
            effective.push(shortcut);
        }
    }
    effective
}

/// The first command whose shortcut and `when` clause the event satisfies.
/// `matches_command` limits which commands count, as the original's
/// `matchCommand` does; `None` accepts all of them.
pub(crate) fn resolve_command(
    event: &KeyEvent,
    rules: &[Rule],
    platform: &str,
    context: &Context,
    matches_command: Option<&dyn Fn(&str) -> bool>,
) -> Option<String> {
    let is_dotted_i = event.key.to_lowercase() == "i\u{307}";
    let attempt = |fallback: bool, filter: bool| {
        match_command(
            event,
            rules,
            platform,
            context,
            fallback,
            filter,
            matches_command,
        )
    };
    attempt(false, !is_dotted_i).or_else(|| is_dotted_i.then(|| attempt(true, true)).flatten())
}

fn match_command(
    event: &KeyEvent,
    rules: &[Rule],
    platform: &str,
    context: &Context,
    allow_dotted_i: bool,
    filter: bool,
    matches_command: Option<&dyn Fn(&str) -> bool>,
) -> Option<String> {
    let mac = is_mac_platform(platform);
    let keys = resolve_event_keys(event, allow_dotted_i);
    let candidates: Vec<&Rule> = rules
        .iter()
        .rev()
        .filter(|rule| keys.contains(&rule.shortcut.key))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let matches_key = |rule: &Rule| {
        let modified = shortcut_for_composer_modifier(rule, true);
        matches_event(event, &keys, &rule.shortcut, mac)
            || (modified != rule.shortcut && matches_event(event, &keys, &modified, mac))
    };
    if filter
        && let Some(accept) = matches_command
        && !candidates
            .iter()
            .any(|rule| accept(&rule.command) && matches_key(rule))
    {
        return None;
    }
    let requires_modifier = context.get("composerRequiresModifier");
    for rule in candidates {
        if !matches_key(rule) {
            continue;
        }
        let context_dependent = shortcut_for_composer_modifier(rule, true) != rule.shortcut;
        if context_dependent {
            let shortcut = shortcut_for_composer_modifier(rule, requires_modifier);
            if !matches_event(event, &keys, &shortcut, mac) {
                continue;
            }
        }
        if !matches_when(rule.when.as_ref(), context) {
            continue;
        }
        return Some(rule.command.clone());
    }
    None
}

pub(crate) fn format_key_label(key: &str) -> String {
    match key {
        " " => "Space".to_owned(),
        "escape" => "Esc".to_owned(),
        "arrowup" => "Up".to_owned(),
        "arrowdown" => "Down".to_owned(),
        "arrowleft" => "Left".to_owned(),
        "arrowright" => "Right".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        other if other.chars().count() == 1 => other.to_uppercase(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

pub(crate) fn format_key_parts(shortcut: &Shortcut, platform: &str) -> Vec<String> {
    let mac = is_mac_platform(platform);
    let mut parts = Vec::new();
    if shortcut.ctrl || (shortcut.modifier && !mac) {
        parts.push(if mac { "\u{2303}" } else { "Ctrl" }.to_owned());
    }
    if shortcut.alt {
        parts.push(if mac { "\u{2325}" } else { "Alt" }.to_owned());
    }
    if shortcut.shift {
        parts.push(if mac { "\u{21e7}" } else { "Shift" }.to_owned());
    }
    if shortcut.meta || (shortcut.modifier && mac) {
        parts.push(if mac { "\u{2318}" } else { "Meta" }.to_owned());
    }
    parts.push(format_key_label(&shortcut.key));
    parts
}

pub(crate) fn format_shortcut_label(shortcut: &Shortcut, platform: &str) -> String {
    let parts = format_key_parts(shortcut, platform);
    parts.join(if is_mac_platform(platform) { "" } else { "+" })
}

pub(crate) fn shortcut_label_for_command(
    rules: &[Rule],
    command: &str,
    platform: &str,
    context: &Context,
) -> Option<String> {
    effective_shortcuts(rules, command, platform, context)
        .first()
        .map(|shortcut| format_shortcut_label(shortcut, platform))
}

pub(crate) fn thread_jump_index(command: &str) -> Option<usize> {
    THREAD_JUMP_COMMANDS.iter().position(|name| *name == command)
}

pub(crate) fn model_picker_jump_index(command: &str) -> Option<usize> {
    MODEL_PICKER_JUMP_COMMANDS
        .iter()
        .position(|name| *name == command)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Traversal {
    Previous,
    Next,
}

pub(crate) fn thread_traversal(command: Option<&str>) -> Option<Traversal> {
    match command? {
        "thread.previous" => Some(Traversal::Previous),
        "thread.next" => Some(Traversal::Next),
        _ => None,
    }
}

/// Whether holding these modifiers (meta, ctrl, shift, alt) should reveal the
/// thread jump hints.
pub(crate) fn should_show_thread_jump_hints(
    modifiers: (bool, bool, bool, bool),
    rules: &[Rule],
    platform: &str,
    context: &Context,
) -> bool {
    if context.get("terminalFocus") {
        return false;
    }
    let mac = is_mac_platform(platform);
    let (meta, ctrl, shift, alt) = modifiers;
    THREAD_JUMP_COMMANDS.iter().any(|command| {
        effective_shortcuts(rules, command, platform, context)
            .first()
            .is_some_and(|shortcut| {
                meta == (shortcut.meta || (shortcut.modifier && mac))
                    && ctrl == (shortcut.ctrl || (shortcut.modifier && !mac))
                    && shift == shortcut.shift
                    && alt == shortcut.alt
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linux_context() -> Context {
        Context::new(false, true)
    }

    fn pressed(key: &str, modifiers: &str) -> KeyEvent {
        let mut event = KeyEvent::new(key);
        event.meta = modifiers.contains('m');
        event.ctrl = modifiers.contains('c');
        event.shift = modifiers.contains('s');
        event.alt = modifiers.contains('a');
        event
    }

    #[test]
    fn parses_shortcuts_like_the_original() {
        let shortcut = parse_shortcut("mod+shift+K").unwrap();
        assert_eq!(shortcut.key, "k");
        assert!(shortcut.modifier && shortcut.shift && !shortcut.alt);
        assert_eq!(parse_shortcut("mod++").unwrap().key, "+");
        assert_eq!(parse_shortcut("ctrl+space").unwrap().key, " ");
        assert_eq!(parse_shortcut("esc").unwrap().key, "escape");
        assert_eq!(
            parse_shortcut("cmd+option+x").map(|s| (s.meta, s.alt)),
            Some((true, true))
        );
        for invalid in ["", "mod+", "a+b", "mod+shift", "mod+++"] {
            assert!(parse_shortcut(invalid).is_none(), "{invalid:?}");
        }
    }

    #[test]
    fn parses_when_expressions_with_precedence_and_depth_limit() {
        assert_eq!(
            parse_when("a || b && !c"),
            Some(When::Or(
                Box::new(When::Identifier("a".into())),
                Box::new(When::And(
                    Box::new(When::Identifier("b".into())),
                    Box::new(When::Not(Box::new(When::Identifier("c".into())))),
                )),
            ))
        );
        assert!(parse_when("(a && b").is_none());
        assert!(parse_when("a &&").is_none());
        assert!(parse_when("").is_none());
        assert!(parse_when("a $ b").is_none());
        let deep = format!("{}a{}", "(".repeat(70), ")".repeat(70));
        assert!(parse_when(&deep).is_none());
        let shallow = format!("{}a{}", "(".repeat(10), ")".repeat(10));
        assert!(parse_when(&shallow).is_some());
    }

    #[test]
    fn every_default_rule_compiles() {
        let raw = default_raw_rules();
        assert_eq!(default_rules().len(), raw.len());
        assert!(raw.len() <= MAX_KEYBINDINGS_COUNT);
    }

    #[test]
    fn defaults_resolve_for_the_command_palette_and_sidebar() {
        let rules = default_rules();
        let context = linux_context();
        let k = pressed("k", "c");
        assert_eq!(
            resolve_command(&k, &rules, "Linux", &context, None).as_deref(),
            Some("commandPalette.toggle")
        );
        let b = pressed("b", "c");
        assert_eq!(
            resolve_command(&b, &rules, "Linux", &context, None).as_deref(),
            Some("sidebar.toggle")
        );
        let mac = Context::new(true, true);
        let cmd_k = pressed("k", "m");
        assert_eq!(
            resolve_command(&cmd_k, &rules, "MacIntel", &mac, None).as_deref(),
            Some("commandPalette.toggle")
        );
        assert_eq!(resolve_command(&k, &rules, "MacIntel", &mac, None), None);
    }

    #[test]
    fn when_clauses_gate_the_same_chord() {
        let rules = default_rules();
        let d = pressed("d", "c");
        let free = linux_context();
        assert_eq!(
            resolve_command(&d, &rules, "Linux", &free, None).as_deref(),
            Some("diff.toggle")
        );
        let terminal = linux_context().with("terminalFocus", true);
        assert_eq!(
            resolve_command(&d, &rules, "Linux", &terminal, None).as_deref(),
            Some("terminal.split")
        );
    }

    #[test]
    fn thread_jump_and_model_picker_jump_share_a_chord_by_context() {
        let rules = default_rules();
        let one = pressed("1", "c");
        let chat = linux_context();
        assert_eq!(
            resolve_command(&one, &rules, "Linux", &chat, None).as_deref(),
            Some("thread.jump.1")
        );
        let picker = linux_context().with("modelPickerOpen", true);
        assert_eq!(
            resolve_command(&one, &rules, "Linux", &picker, None).as_deref(),
            Some("modelPicker.jump.1")
        );
        let web = Context::new(false, false);
        assert_eq!(resolve_command(&one, &rules, "Linux", &web, None), None);
    }

    #[test]
    fn later_rules_override_earlier_ones_and_custom_commands_replace_defaults() {
        let custom = compile_config(&[(
            "alt+q".to_owned(),
            "composer.sendAlternate".to_owned(),
            Some("composerFocus && turnRunning".to_owned()),
        )]);
        let rules = merge_with_defaults(custom);
        let context = linux_context()
            .with("composerFocus", true)
            .with("turnRunning", true);
        let q = pressed("q", "a");
        assert_eq!(
            resolve_command(&q, &rules, "Linux", &context, None).as_deref(),
            Some("composer.sendAlternate")
        );
        let enter = pressed("Enter", "c");
        assert_ne!(
            resolve_command(&enter, &rules, "Linux", &context, None).as_deref(),
            Some("composer.sendAlternate")
        );
    }

    #[test]
    fn mod_enter_moves_to_shift_when_the_composer_requires_a_modifier() {
        let rules = default_rules();
        let enter = pressed("Enter", "c");
        let context = linux_context()
            .with("composerFocus", true)
            .with("turnRunning", true)
            .with("composerRequiresModifier", true);
        assert_ne!(
            resolve_command(&enter, &rules, "Linux", &context, None).as_deref(),
            Some("composer.sendAlternate")
        );
        let shifted = pressed("Enter", "cs");
        assert_eq!(
            resolve_command(&shifted, &rules, "Linux", &context, None).as_deref(),
            Some("composer.sendAlternate")
        );
    }

    #[test]
    fn match_command_filter_ignores_unhandled_chords() {
        let rules = default_rules();
        let k = pressed("k", "c");
        let only_diff = |command: &str| command == "diff.toggle";
        assert_eq!(
            resolve_command(&k, &rules, "Linux", &linux_context(), Some(&only_diff)),
            None
        );
    }

    #[test]
    fn physical_punctuation_keys_resolve_by_code() {
        let mut event = pressed("[", "c");
        event.code = "BracketLeft".to_owned();
        assert_eq!(
            resolve_command(&event, &default_rules(), "Linux", &linux_context(), None).as_deref(),
            Some("navigation.back")
        );
        let mut shifted = pressed("{", "cs");
        shifted.code = "BracketLeft".to_owned();
        assert_eq!(
            resolve_command(&shifted, &default_rules(), "Linux", &linux_context(), None)
                .as_deref(),
            Some("thread.previous")
        );
    }

    #[test]
    fn labels_follow_the_platform() {
        let rules = default_rules();
        let context = linux_context();
        assert_eq!(
            shortcut_label_for_command(&rules, "commandPalette.toggle", "Linux", &context)
                .as_deref(),
            Some("Ctrl+K")
        );
        let mac = Context::new(true, true);
        assert_eq!(
            shortcut_label_for_command(&rules, "commandPalette.toggle", "MacIntel", &mac)
                .as_deref(),
            Some("\u{2318}K")
        );
        assert_eq!(
            shortcut_label_for_command(&rules, "modelPicker.toggle", "Linux", &context)
                .as_deref(),
            Some("Ctrl+Shift+M")
        );
        assert_eq!(
            shortcut_label_for_command(
                &rules,
                "thread.editQueuedMessage",
                "Linux",
                &linux_context().with("composerFocus", true)
            ),
            Some("Alt+Up".to_owned())
        );
        assert_eq!(
            shortcut_label_for_command(&rules, "nope", "Linux", &context),
            None
        );
    }

    #[test]
    fn effective_shortcuts_skip_chords_claimed_by_later_rules() {
        let custom = compile_config(&[("mod+k".to_owned(), "chat.find".to_owned(), None)]);
        let rules = merge_with_defaults(custom);
        let context = linux_context();
        assert!(effective_shortcuts(&rules, "commandPalette.toggle", "Linux", &context).is_empty());
        assert_eq!(
            effective_shortcuts(&rules, "chat.find", "Linux", &context).len(),
            1
        );
    }

    #[test]
    fn config_rules_decode_and_drop_malformed_entries() {
        let value = serde_json::json!([
            {"command": "sidebar.toggle", "shortcut": {"key": "b", "metaKey": false, "ctrlKey": false, "shiftKey": false, "altKey": false, "modKey": true}},
            {"command": "diff.toggle", "shortcut": {"key": "d", "metaKey": false, "ctrlKey": false, "shiftKey": false, "altKey": false, "modKey": true},
             "whenAst": {"type": "not", "node": {"type": "identifier", "name": "terminalFocus"}}},
            {"command": "broken"}
        ]);
        let rules = rules_from_config(&value);
        assert_eq!(rules.len(), 2);
        assert_eq!(
            rules[1].when,
            Some(When::Not(Box::new(When::Identifier("terminalFocus".into()))))
        );
    }

    #[test]
    fn thread_jump_hints_show_for_the_jump_modifier_outside_terminals() {
        let rules = default_rules();
        let context = linux_context();
        assert!(should_show_thread_jump_hints(
            (false, true, false, false),
            &rules,
            "Linux",
            &context
        ));
        assert!(!should_show_thread_jump_hints(
            (false, true, true, false),
            &rules,
            "Linux",
            &context
        ));
        let terminal = linux_context().with("terminalFocus", true);
        assert!(!should_show_thread_jump_hints(
            (false, true, false, false),
            &rules,
            "Linux",
            &terminal
        ));
        assert_eq!(thread_jump_index("thread.jump.3"), Some(2));
        assert_eq!(model_picker_jump_index("modelPicker.jump.9"), Some(8));
        assert_eq!(thread_traversal(Some("thread.next")), Some(Traversal::Next));
    }
}
