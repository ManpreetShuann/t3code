//! The composer's text logic, ported from `composer-logic.ts`,
//! `@t3tools/shared/composerTrigger`, `components/chat/composerSlashCommandSearch.ts`
//! and `runtimeModeConfig.ts`.
//!
//! Offsets are byte offsets into the draft, which is how the native editor
//! addresses its text; the original's UTF-16 offsets differ only for text
//! outside the basic plane.

use super::{
    keybindings::{self, Context, KeyEvent, Rule},
    search_ranking::{self, QueryMatch, Ranked},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TriggerKind {
    Path,
    PullRequest,
    SlashCommand,
    Skill,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Trigger {
    pub(crate) kind: TriggerKind,
    pub(crate) query: String,
    pub(crate) range_start: usize,
    pub(crate) range_end: usize,
}

fn clamp_cursor(text: &str, cursor: usize) -> usize {
    let mut cursor = cursor.min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    cursor
}

fn is_currency_symbol(ch: char) -> bool {
    matches!(ch,
        '$' | '\u{a2}'..='\u{a5}' | '\u{58f}' | '\u{60b}' | '\u{9f2}' | '\u{9f3}' | '\u{9fb}'
        | '\u{af1}' | '\u{bf9}' | '\u{e3f}' | '\u{17db}' | '\u{20a0}'..='\u{20c0}'
        | '\u{fdfc}' | '\u{fe69}' | '\u{ff04}' | '\u{ffe0}' | '\u{ffe1}' | '\u{ffe5}' | '\u{ffe6}')
}

fn is_open_punctuation(ch: char) -> bool {
    matches!(ch, '(' | '[' | '{' | '\u{ff08}' | '\u{ff3b}' | '\u{ff5b}' | '\u{300c}' | '\u{300e}'
        | '\u{3010}' | '\u{3014}' | '\u{3008}' | '\u{300a}')
}

/// A second slash or backslash makes the whole word a path, even when the caret precedes it.
pub(crate) fn is_path_word(text: &str, word_start: usize, cursor: usize) -> bool {
    let mut word_end = cursor;
    for (offset, ch) in text[cursor..].char_indices() {
        if ch.is_whitespace() {
            break;
        }
        word_end = cursor + offset + ch.len_utf8();
    }
    let from = word_start + text[word_start..].chars().next().map_or(0, char::len_utf8);
    text.get(from..word_end)
        .is_some_and(|slice| slice.contains(['/', '\\']))
}

/// `$5`, `€9.99` and `$10k` are money, not skills.
pub(crate) fn is_currency_amount_query(query: &str) -> bool {
    let mut chars = query.chars().peekable();
    if chars.peek() == Some(&'.') {
        chars.next();
    }
    if !chars.next().is_some_and(|ch| ch.is_ascii_digit()) {
        return false;
    }
    while chars.peek().is_some_and(|ch| ch.is_ascii_digit() || matches!(ch, ',' | '.' | '_')) {
        chars.next();
    }
    if let Some(ch) = chars.peek().copied() {
        if matches!(ch, 'k' | 'K' | 'm' | 'M' | 'b' | 'B' | 't' | 'T') {
            chars.next();
        } else if matches!(ch, 'e' | 'E') {
            let mut ahead = chars.clone();
            ahead.next();
            if ahead.peek().is_some_and(char::is_ascii_digit) {
                chars.next();
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
            }
        }
    }
    chars.all(|ch| matches!(ch, '.' | ',' | ';' | ':' | '!' | '?' | ')'))
}

fn pull_request_trigger(token: &str, cursor: usize) -> Option<Trigger> {
    let first = token.chars().next()?;
    if first == '@' || is_currency_symbol(first) {
        return None;
    }
    let hash = token.rfind('#')?;
    let before = token[..hash].chars().next_back();
    if before.is_some_and(|ch| !is_open_punctuation(ch)) {
        return None;
    }
    let query = &token[hash + 1..];
    let mut chars = query.chars();
    if let Some(head) = chars.next() {
        let tail_ok = chars.all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '-' || is_combining(ch));
        if !head.is_alphanumeric() || !tail_ok {
            return None;
        }
    }
    Some(Trigger {
        kind: TriggerKind::PullRequest,
        query: query.to_owned(),
        range_start: cursor - query.len() - 1,
        range_end: cursor,
    })
}

fn is_combining(ch: char) -> bool {
    matches!(ch, '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}'
        | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
}

/// `detectComposerTrigger`: the `/`, `#`, `$` or `@` token ending at the cursor.
pub(crate) fn detect_trigger(text: &str, cursor: usize) -> Option<Trigger> {
    let cursor = clamp_cursor(text, cursor);
    let token_start = text[..cursor]
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
        .map_or(0, |(index, ch)| index + ch.len_utf8());
    let token = &text[token_start..cursor];
    if let Some(rest) = token.strip_prefix('/') {
        if is_path_word(text, token_start, cursor) {
            return None;
        }
        return Some(Trigger {
            kind: TriggerKind::SlashCommand,
            query: rest.to_owned(),
            range_start: token_start,
            range_end: cursor,
        });
    }
    if let Some(trigger) = pull_request_trigger(token, cursor) {
        return Some(trigger);
    }
    let first = token.chars().next()?;
    if is_currency_symbol(first) {
        let query = &token[first.len_utf8()..];
        if is_currency_amount_query(query) {
            return None;
        }
        return Some(Trigger {
            kind: TriggerKind::Skill,
            query: query.to_owned(),
            range_start: token_start,
            range_end: cursor,
        });
    }
    token.strip_prefix('@').map(|query| Trigger {
        kind: TriggerKind::Path,
        query: query.to_owned(),
        range_start: token_start,
        range_end: cursor,
    })
}

pub(crate) fn replace_text_range(
    text: &str,
    range_start: usize,
    range_end: usize,
    replacement: &str,
) -> (String, usize) {
    let start = clamp_cursor(text, range_start);
    let end = clamp_cursor(text, range_end).max(start);
    (
        format!("{}{replacement}{}", &text[..start], &text[end..]),
        start + replacement.len(),
    )
}

/// A replacement ending in a space swallows one space already after the range.
pub(crate) fn extend_replacement_range_for_trailing_space(
    text: &str,
    range_end: usize,
    replacement: &str,
) -> usize {
    if replacement.ends_with(' ') && text[range_end.min(text.len())..].starts_with(' ') {
        range_end + 1
    } else {
        range_end
    }
}

/// How many bytes of `pasted` extend an active `@path` query.
pub(crate) fn pasted_path_query_length(line_before: &str, pasted: &str, path_query_active: bool) -> usize {
    if !path_query_active {
        return 0;
    }
    match detect_trigger(line_before, line_before.len()) {
        Some(trigger) if trigger.kind == TriggerKind::Path => {
            pasted.find(char::is_whitespace).unwrap_or(pasted.len())
        }
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SendShortcutSetting {
    Enter,
    ModEnter,
    ModEnterMultiline,
}

impl SendShortcutSetting {
    pub(crate) fn from_setting(value: &str) -> Option<Self> {
        match value {
            "enter" => Some(Self::Enter),
            "mod-enter" => Some(Self::ModEnter),
            "mod-enter-multiline" => Some(Self::ModEnterMultiline),
            _ => None,
        }
    }
}

pub(crate) fn composer_requires_modifier(setting: Option<SendShortcutSetting>, prompt: &str) -> bool {
    match setting {
        Some(SendShortcutSetting::ModEnter) => true,
        Some(SendShortcutSetting::ModEnterMultiline) => prompt.contains(['\r', '\n']),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubmissionIntent {
    Foreground,
    Background,
    Next,
    Alternate,
}

pub(crate) struct SubmissionKey<'a> {
    pub(crate) event: &'a KeyEvent,
    pub(crate) rules: &'a [Rule],
    pub(crate) context: Context,
    pub(crate) platform: &'a str,
    pub(crate) is_software_keyboard_open: bool,
    pub(crate) is_draft_thread: bool,
    pub(crate) is_running: bool,
    pub(crate) send_shortcut: Option<SendShortcutSetting>,
    pub(crate) prompt: &'a str,
}

/// `composerSubmissionIntentForKey`.
pub(crate) fn submission_intent_for_key(input: SubmissionKey<'_>) -> Option<SubmissionIntent> {
    let event = input.event;
    if event.is_composing || event.key_code == 229 || event.repeat {
        return None;
    }
    let software_enter = input.is_software_keyboard_open || event.code.is_empty();
    if software_enter && event.key == "Enter" && !event.meta && !event.ctrl {
        return None;
    }
    let requires_modifier = composer_requires_modifier(input.send_shortcut, input.prompt);
    let context = input
        .context
        .with("composerFocus", true)
        .with("editableFocus", true)
        .with("draftThreadRoute", input.is_draft_thread)
        .with("turnRunning", input.is_running)
        .with("composerRequiresModifier", requires_modifier);
    let send_commands = |command: &str| {
        matches!(
            command,
            "composer.sendAlternate"
                | "composer.sendBackground"
                | "composer.sendAndNewThread"
                | "composer.sendAndNextThread"
        )
    };
    let command = keybindings::resolve_command(
        event,
        input.rules,
        input.platform,
        &context,
        (event.key != "Enter").then_some(&send_commands as &dyn Fn(&str) -> bool),
    );
    match command.as_deref() {
        Some("composer.sendAlternate") if input.is_running => {
            return Some(SubmissionIntent::Alternate);
        }
        Some("composer.sendBackground") if input.is_draft_thread => {
            return Some(SubmissionIntent::Background);
        }
        Some("composer.sendAndNewThread") if !input.is_draft_thread => {
            return Some(SubmissionIntent::Background);
        }
        Some("composer.sendAndNextThread") if !input.is_draft_thread => {
            return Some(SubmissionIntent::Next);
        }
        _ => {}
    }
    if matches!(command.as_deref(), Some(other) if other != "thread.steerQueuedMessage")
        || event.key != "Enter"
        || event.shift
        || event.alt
    {
        return None;
    }
    if requires_modifier && !event.meta && !event.ctrl {
        return None;
    }
    Some(SubmissionIntent::Foreground)
}

/// A message that only invokes a slash command, such as `/context all`.
pub(crate) fn is_slash_command(text: &str, attachment_count: usize) -> bool {
    if attachment_count != 0 {
        return false;
    }
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix('/') else {
        return false;
    };
    let name_len = rest
        .char_indices()
        .find(|(_, ch)| !(ch.is_alphanumeric() || matches!(ch, '_' | ':' | '-')))
        .map_or(rest.len(), |(index, _)| index);
    name_len > 0 && rest[name_len..].chars().next().is_none_or(char::is_whitespace)
}

/// `/clear` as the whole message arms a fresh session instead of sending.
pub(crate) fn is_clear_command(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case("/clear")
}

/// `/side [prompt]`, or its alias `/btw [prompt]`, as the whole message.
pub(crate) fn parse_side_chat_command(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    let lowered = rest.to_ascii_lowercase();
    let after = ["side", "btw"].iter().find_map(|name| {
        lowered
            .strip_prefix(name)
            .filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
            .map(|_| &rest[name.len()..])
    })?;
    let prompt = after.trim_start_matches(|ch: char| ch != '\n' && ch.is_whitespace());
    Some(prompt.trim().to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SlashKind {
    Builtin(&'static str),
    Provider { provider: String },
    Skill { provider: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SkillInfo {
    pub(crate) name: String,
    pub(crate) display_name: Option<String>,
    pub(crate) short_description: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) scope: Option<String>,
}

impl SkillInfo {
    pub(crate) fn label(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SlashItem {
    pub(crate) id: String,
    pub(crate) kind: SlashKind,
    pub(crate) label: String,
    pub(crate) description: String,
    pub(crate) skill: Option<SkillInfo>,
}

pub(crate) struct BuiltinAvailability {
    pub(crate) side_chat_available: bool,
    pub(crate) side_chat_disabled_reason: Option<String>,
    pub(crate) fresh_session_available: bool,
}

/// The built-in slash commands, in the order the original lists them.
pub(crate) fn builtin_slash_items(availability: &BuiltinAvailability) -> Vec<SlashItem> {
    let item = |command: &'static str, description: String| SlashItem {
        id: format!("slash:{command}"),
        kind: SlashKind::Builtin(command),
        label: format!("/{command}"),
        description,
        skill: None,
    };
    let mut items = vec![item("model", "Switch response model for this thread".to_owned())];
    if availability.side_chat_available {
        items.push(item(
            "side",
            availability
                .side_chat_disabled_reason
                .clone()
                .unwrap_or_else(|| "Ask a side question in a new side chat".to_owned()),
        ));
        items.push(item(
            "btw",
            availability
                .side_chat_disabled_reason
                .clone()
                .unwrap_or_else(|| "Same as /side".to_owned()),
        ));
    }
    if availability.fresh_session_available {
        items.push(item(
            "clear",
            "Start a fresh session; earlier messages stay visible".to_owned(),
        ));
    }
    items
}

/// Provider commands, `/side`, `/btw` and `/clear` work only at the message start.
pub(crate) fn slash_items_for_prompt_position(
    items: &[SlashItem],
    is_at_prompt_start: bool,
) -> Vec<SlashItem> {
    if is_at_prompt_start {
        return items.to_vec();
    }
    items
        .iter()
        .filter(|item| match &item.kind {
            SlashKind::Skill { .. } => true,
            SlashKind::Builtin(command) => !matches!(*command, "side" | "btw" | "clear"),
            SlashKind::Provider { .. } => false,
        })
        .cloned()
        .collect()
}

pub(crate) fn score_provider_skill(skill: &SkillInfo, query: &str) -> Option<i64> {
    let name = skill.name.to_lowercase();
    let label = skill.label().to_lowercase();
    let short = skill.short_description.as_deref().unwrap_or("").to_lowercase();
    let description = skill.description.as_deref().unwrap_or("").to_lowercase();
    let scope = skill.scope.as_deref().unwrap_or("").to_lowercase();
    let name_markers: &[&str] = &["-", "_", "/"];
    [
        search_ranking::score_query_match(&name, query, QueryMatch {
            exact_base: 0,
            prefix_base: Some(2),
            boundary_base: Some(4),
            includes_base: Some(6),
            fuzzy_base: Some(100),
            boundary_markers: Some(name_markers),
            ..QueryMatch::default()
        }),
        search_ranking::score_query_match(&label, query, QueryMatch {
            exact_base: 1,
            prefix_base: Some(3),
            boundary_base: Some(5),
            includes_base: Some(7),
            fuzzy_base: Some(110),
            ..QueryMatch::default()
        }),
        search_ranking::score_query_match(&short, query, QueryMatch {
            exact_base: 20,
            prefix_base: Some(22),
            boundary_base: Some(24),
            includes_base: Some(26),
            ..QueryMatch::default()
        }),
        search_ranking::score_query_match(&description, query, QueryMatch {
            exact_base: 30,
            prefix_base: Some(32),
            boundary_base: Some(34),
            includes_base: Some(36),
            ..QueryMatch::default()
        }),
        search_ranking::score_query_match(&scope, query, QueryMatch {
            exact_base: 40,
            prefix_base: Some(42),
            includes_base: Some(44),
            ..QueryMatch::default()
        }),
    ]
    .into_iter()
    .flatten()
    .min()
}

fn score_slash_item(item: &SlashItem, query: &str) -> Option<i64> {
    if let (SlashKind::Skill { .. }, Some(skill)) = (&item.kind, &item.skill) {
        if query == "skill" {
            return Some(0);
        }
        let skill_query = query.strip_prefix("skill:").unwrap_or(query);
        let score = if skill_query.is_empty() {
            Some(0)
        } else {
            score_provider_skill(skill, skill_query)
        };
        return score.or_else(|| "skill".starts_with(query).then_some(i64::MAX));
    }
    let primary = match &item.kind {
        SlashKind::Builtin(command) => command.to_lowercase(),
        _ => item.label.trim_start_matches('/').to_lowercase(),
    };
    let description = item.description.to_lowercase();
    let markers: &[&str] = &["-", "_", "/"];
    [
        search_ranking::score_query_match(&primary, query, QueryMatch {
            exact_base: 0,
            prefix_base: Some(2),
            boundary_base: Some(4),
            includes_base: Some(6),
            fuzzy_base: Some(100),
            boundary_markers: Some(markers),
            ..QueryMatch::default()
        }),
        search_ranking::score_query_match(&description, query, QueryMatch {
            exact_base: 20,
            prefix_base: Some(22),
            boundary_base: Some(24),
            includes_base: Some(26),
            ..QueryMatch::default()
        }),
    ]
    .into_iter()
    .flatten()
    .min()
}

pub(crate) fn search_slash_items(items: &[SlashItem], query: &str) -> Vec<SlashItem> {
    let normalized = search_ranking::normalize_search_query(query, Some(|ch| ch == '/'));
    if normalized.is_empty() {
        return items.to_vec();
    }
    let mut ranked: Vec<Ranked<SlashItem>> = Vec::new();
    for item in items {
        let Some(score) = score_slash_item(item, &normalized) else {
            continue;
        };
        let tie_breaker = match &item.kind {
            SlashKind::Builtin(command) => format!("0\0{command}"),
            SlashKind::Provider { provider } => format!("1\0{}\0{provider}", item.label),
            SlashKind::Skill { provider } => format!(
                "2\0{}\0{provider}",
                item.skill.as_ref().map_or("", |skill| skill.name.as_str())
            ),
        };
        search_ranking::insert_ranked(
            &mut ranked,
            Ranked {
                item: item.clone(),
                score,
                tie_breaker,
            },
            usize::MAX,
        );
    }
    ranked.into_iter().map(|entry| entry.item).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RuntimeMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

pub(crate) const RUNTIME_MODES: [RuntimeMode; 4] = [
    RuntimeMode::ApprovalRequired,
    RuntimeMode::AutoAcceptEdits,
    RuntimeMode::Auto,
    RuntimeMode::FullAccess,
];

impl RuntimeMode {
    pub(crate) fn wire(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "approval-required",
            Self::AutoAcceptEdits => "auto-accept-edits",
            Self::Auto => "auto",
            Self::FullAccess => "full-access",
        }
    }

    pub(crate) fn from_wire(value: &str) -> Option<Self> {
        RUNTIME_MODES.into_iter().find(|mode| mode.wire() == value)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "Supervised",
            Self::AutoAcceptEdits => "Auto-accept edits",
            Self::Auto => "Auto",
            Self::FullAccess => "Full access",
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "Ask before commands and file changes.",
            Self::AutoAcceptEdits => "Auto-approve edits, ask before other actions.",
            Self::Auto => "Supported providers approve routine actions; others still ask.",
            Self::FullAccess => "Allow commands and edits without prompts.",
        }
    }
}

/// The modes a provider supports (all when it reports none) and the mode a thread really runs in.
pub(crate) fn resolve_compatible_runtime_mode(
    mode: RuntimeMode,
    supported: Option<&[RuntimeMode]>,
) -> (Vec<RuntimeMode>, RuntimeMode) {
    let modes: Vec<RuntimeMode> = match supported {
        Some(list) if !list.is_empty() => RUNTIME_MODES
            .into_iter()
            .filter(|candidate| list.contains(candidate))
            .collect(),
        _ => RUNTIME_MODES.to_vec(),
    };
    let resolved = if modes.contains(&mode) {
        mode
    } else {
        modes.first().copied().unwrap_or(mode)
    };
    (modes, resolved)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InteractionMode {
    Default,
    Plan,
}

impl InteractionMode {
    pub(crate) fn wire(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Plan => "plan",
        }
    }

    pub(crate) fn toggled(self) -> Self {
        match self {
            Self::Default => Self::Plan,
            Self::Plan => Self::Default,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(text: &str) -> Option<Trigger> {
        detect_trigger(text, text.len())
    }

    #[test]
    fn detects_completion_after_unicode_space() {
        let prefix = "日本語\u{3000}";
        for (token, kind, query) in [
            ("@src", TriggerKind::Path, "src"),
            ("#123", TriggerKind::PullRequest, "123"),
            ("$review", TriggerKind::Skill, "review"),
            ("/model", TriggerKind::SlashCommand, "model"),
        ] {
            let text = format!("{prefix}{token}");
            assert_eq!(
                trigger(&text),
                Some(Trigger {
                    kind,
                    query: query.to_owned(),
                    range_start: prefix.len(),
                    range_end: text.len(),
                })
            );
        }
    }

    #[test]
    fn keeps_paths_out_of_the_slash_menu() {
        assert_eq!(trigger("Run /tmp/build.sh"), None);
        assert_eq!(trigger("/etc/hosts"), None);
    }

    #[test]
    fn detects_inline_slash_skills() {
        let text = "Use /skill:review later";
        let cursor = "Use /skill:review".len();
        assert_eq!(
            detect_trigger(text, cursor),
            Some(Trigger {
                kind: TriggerKind::SlashCommand,
                query: "skill:review".to_owned(),
                range_start: 4,
                range_end: cursor,
            })
        );
    }

    #[test]
    fn urls_and_finished_commands_do_not_trigger() {
        assert_eq!(trigger("https://example.com/review"), None);
        assert_eq!(trigger("Use /review "), None);
    }

    #[test]
    fn currency_amounts_are_not_skills() {
        assert_eq!(trigger("It costs $5"), None);
        assert_eq!(trigger("raise $10k"), None);
        assert!(is_currency_amount_query("10k."));
        assert!(is_currency_amount_query("1e9"));
        assert!(!is_currency_amount_query("5abc"));
        assert!(!is_currency_amount_query("review"));
    }

    #[test]
    fn detects_a_pull_request_number_at_a_token_boundary() {
        let text = "Compare this with #8737";
        assert_eq!(
            trigger(text),
            Some(Trigger {
                kind: TriggerKind::PullRequest,
                query: "8737".to_owned(),
                range_start: "Compare this with ".len(),
                range_end: text.len(),
            })
        );
        assert_eq!(trigger("(#12").map(|t| t.range_start), Some(1));
    }

    #[test]
    fn headings_and_embedded_hashes_do_not_complete_pull_requests() {
        assert_eq!(trigger("# Heading"), None);
        assert_eq!(trigger("issue#123"), None);
    }

    #[test]
    fn detects_a_path_trigger_in_the_middle_of_existing_text() {
        let text = "Please inspect @in this sentence";
        let cursor = "Please inspect @".len();
        assert_eq!(
            detect_trigger(text, cursor),
            Some(Trigger {
                kind: TriggerKind::Path,
                query: String::new(),
                range_start: "Please inspect ".len(),
                range_end: cursor,
            })
        );
    }

    #[test]
    fn cursor_inside_a_character_clamps_to_a_boundary() {
        assert_eq!(detect_trigger("é@a", 1), None);
        assert!(detect_trigger("@é", 2).is_some());
    }

    #[test]
    fn replaces_ranges_and_swallows_one_trailing_space() {
        let (text, cursor) = replace_text_range("see @sr now", 4, 7, "@src/a.ts ");
        assert_eq!(text, "see @src/a.ts  now");
        assert_eq!(cursor, "see @src/a.ts ".len());
        assert_eq!(extend_replacement_range_for_trailing_space("see @sr now", 7, "@src "), 8);
        assert_eq!(extend_replacement_range_for_trailing_space("see @sr now", 7, "@src"), 7);
        assert_eq!(replace_text_range("abc", 9, 2, "x").0, "abcx");
    }

    #[test]
    fn pasted_text_extends_only_an_active_path_query() {
        assert_eq!(pasted_path_query_length("open @sr", "c/main.rs and more", true), 9);
        assert_eq!(pasted_path_query_length("open @sr", "c/main.rs", false), 0);
        assert_eq!(pasted_path_query_length("open sr", "c/main.rs", true), 0);
    }

    fn intent(
        event: &KeyEvent,
        send_shortcut: Option<SendShortcutSetting>,
        prompt: &str,
        is_draft_thread: bool,
        is_running: bool,
    ) -> Option<SubmissionIntent> {
        let rules = keybindings::default_rules();
        submission_intent_for_key(SubmissionKey {
            event,
            rules: &rules,
            context: Context::new(false, true),
            platform: "Linux",
            is_software_keyboard_open: false,
            is_draft_thread,
            is_running,
            send_shortcut,
            prompt,
        })
    }

    fn enter(ctrl: bool) -> KeyEvent {
        let mut event = KeyEvent::new("Enter");
        event.ctrl = ctrl;
        event
    }

    #[test]
    fn honors_the_send_shortcut_setting() {
        use SendShortcutSetting::*;
        for (setting, prompt, ctrl, expected) in [
            (Enter, "one line", false, Some(SubmissionIntent::Foreground)),
            (Enter, "one line", true, Some(SubmissionIntent::Next)),
            (ModEnterMultiline, "one line", false, Some(SubmissionIntent::Foreground)),
            (ModEnterMultiline, "two\nlines", false, None),
            (ModEnterMultiline, "two\nlines", true, Some(SubmissionIntent::Foreground)),
            (ModEnter, "one line", false, None),
            (ModEnter, "one line", true, Some(SubmissionIntent::Foreground)),
        ] {
            assert_eq!(
                intent(&enter(ctrl), Some(setting), prompt, false, false),
                expected,
                "{setting:?} {prompt:?} ctrl={ctrl}"
            );
        }
    }

    #[test]
    fn mod_enter_starts_a_new_thread_in_the_foreground_and_alt_in_the_background() {
        let setting = Some(SendShortcutSetting::ModEnter);
        assert_eq!(
            intent(&enter(true), setting, "one line", true, false),
            Some(SubmissionIntent::Foreground)
        );
        let mut alt = enter(true);
        alt.alt = true;
        assert_eq!(
            intent(&alt, setting, "one line", true, false),
            Some(SubmissionIntent::Background)
        );
    }

    #[test]
    fn shift_chords_and_running_threads() {
        let setting = Some(SendShortcutSetting::Enter);
        assert_eq!(
            intent(&enter(true), setting, "x", false, true),
            Some(SubmissionIntent::Alternate)
        );
        let mut shifted = enter(true);
        shifted.shift = true;
        assert_eq!(intent(&shifted, setting, "x", true, false), None);
        assert_eq!(intent(&shifted, setting, "x", false, true), None);
    }

    #[test]
    fn composing_repeating_and_software_keyboard_enters_never_submit() {
        let mut composing = enter(false);
        composing.is_composing = true;
        let mut ime = enter(false);
        ime.key_code = 229;
        let mut repeating = enter(false);
        repeating.repeat = true;
        let mut software = enter(false);
        software.code = String::new();
        for event in [composing, ime, repeating, software] {
            assert_eq!(intent(&event, None, "x", false, false), None);
        }
        let rules = keybindings::default_rules();
        assert_eq!(
            submission_intent_for_key(SubmissionKey {
                event: &enter(false),
                rules: &rules,
                context: Context::new(false, true),
                platform: "Linux",
                is_software_keyboard_open: true,
                is_draft_thread: false,
                is_running: false,
                send_shortcut: None,
                prompt: "x",
            }),
            None
        );
    }

    #[test]
    fn custom_send_bindings_replace_the_defaults() {
        let custom = keybindings::compile_config(&[
            (
                "alt+q".into(),
                "composer.sendAlternate".into(),
                Some("composerFocus && turnRunning".into()),
            ),
            (
                "alt+b".into(),
                "composer.sendBackground".into(),
                Some("composerFocus && draftThreadRoute".into()),
            ),
        ]);
        let rules = keybindings::merge_with_defaults(custom);
        let run = |key: &str, draft: bool, running: bool| {
            let mut event = KeyEvent::new(key);
            event.alt = true;
            submission_intent_for_key(SubmissionKey {
                event: &event,
                rules: &rules,
                context: Context::new(false, true),
                platform: "Linux",
                is_software_keyboard_open: false,
                is_draft_thread: draft,
                is_running: running,
                send_shortcut: Some(SendShortcutSetting::Enter),
                prompt: "two\nlines",
            })
        };
        assert_eq!(run("q", false, true), Some(SubmissionIntent::Alternate));
        assert_eq!(run("b", true, false), Some(SubmissionIntent::Background));
        assert_eq!(run("b", false, false), None);
    }

    #[test]
    fn slash_command_messages_are_recognized() {
        assert!(is_slash_command("/context all", 0));
        assert!(is_slash_command("  /clear  ", 0));
        assert!(!is_slash_command("/src/a.ts", 0));
        assert!(!is_slash_command("/context", 1));
        assert!(!is_slash_command("hello /context", 0));
        assert!(is_clear_command(" /CLEAR \n"));
        assert!(!is_clear_command("/clear now"));
    }

    #[test]
    fn side_chat_commands_carry_their_prompt() {
        assert_eq!(parse_side_chat_command("/side"), Some(String::new()));
        assert_eq!(parse_side_chat_command("/btw what is x?"), Some("what is x?".into()));
        assert_eq!(parse_side_chat_command("/SIDE  hi"), Some("hi".into()));
        assert_eq!(parse_side_chat_command("/sidebar"), None);
        assert_eq!(parse_side_chat_command("side"), None);
    }

    fn items() -> Vec<SlashItem> {
        let mut items = builtin_slash_items(&BuiltinAvailability {
            side_chat_available: true,
            side_chat_disabled_reason: None,
            fresh_session_available: true,
        });
        items.push(SlashItem {
            id: "provider-slash-command:codex:review".into(),
            kind: SlashKind::Provider {
                provider: "codex".into(),
            },
            label: "/review".into(),
            description: "Review changes".into(),
            skill: None,
        });
        items.push(SlashItem {
            id: "skill:codex:deploy".into(),
            kind: SlashKind::Skill {
                provider: "codex".into(),
            },
            label: "/skill:deploy".into(),
            description: "Ship it".into(),
            skill: Some(SkillInfo {
                name: "deploy".into(),
                display_name: None,
                short_description: Some("Ship it".into()),
                description: None,
                scope: Some("repo".into()),
            }),
        });
        items
    }

    #[test]
    fn builtin_items_follow_availability() {
        let all = items();
        let labels: Vec<_> = all.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(&labels[..4], ["/model", "/side", "/btw", "/clear"]);
        let limited = builtin_slash_items(&BuiltinAvailability {
            side_chat_available: true,
            side_chat_disabled_reason: Some("Not while running".into()),
            fresh_session_available: false,
        });
        assert_eq!(limited.len(), 3);
        assert_eq!(limited[1].description, "Not while running");
    }

    #[test]
    fn start_only_commands_drop_out_mid_message() {
        let all = items();
        assert_eq!(slash_items_for_prompt_position(&all, true).len(), all.len());
        let labels: Vec<_> = slash_items_for_prompt_position(&all, false)
            .into_iter()
            .map(|item| item.label)
            .collect();
        assert_eq!(labels, ["/model", "/skill:deploy"]);
    }

    #[test]
    fn slash_search_ranks_names_before_descriptions() {
        let all = items();
        assert_eq!(search_slash_items(&all, "").len(), all.len());
        let hits: Vec<_> = search_slash_items(&all, "/mod")
            .into_iter()
            .map(|item| item.label)
            .collect();
        assert_eq!(hits.first().map(String::as_str), Some("/model"));
        let skill_hits: Vec<_> = search_slash_items(&all, "skill:dep")
            .into_iter()
            .map(|item| item.label)
            .collect();
        assert_eq!(skill_hits, ["/skill:deploy"]);
        assert!(search_slash_items(&all, "zzzz").is_empty());
        let bare = search_slash_items(&all, "skill");
        assert_eq!(bare.first().map(|item| item.label.as_str()), Some("/skill:deploy"));
    }

    #[test]
    fn runtime_modes_resolve_against_provider_support() {
        let (modes, mode) = resolve_compatible_runtime_mode(RuntimeMode::FullAccess, None);
        assert_eq!(modes.len(), 4);
        assert_eq!(mode, RuntimeMode::FullAccess);
        let supported = [RuntimeMode::ApprovalRequired, RuntimeMode::Auto];
        let (modes, mode) = resolve_compatible_runtime_mode(RuntimeMode::FullAccess, Some(&supported));
        assert_eq!(modes, [RuntimeMode::ApprovalRequired, RuntimeMode::Auto]);
        assert_eq!(mode, RuntimeMode::ApprovalRequired);
        assert_eq!(RuntimeMode::from_wire("auto-accept-edits"), Some(RuntimeMode::AutoAcceptEdits));
        assert_eq!(RuntimeMode::ApprovalRequired.label(), "Supervised");
        assert_eq!(InteractionMode::Default.toggled(), InteractionMode::Plan);
    }
}
