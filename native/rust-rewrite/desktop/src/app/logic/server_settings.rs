//! The server-backed rows of the original Settings pages, as data.
//!
//! Titles and descriptions come from `fixtures/settings_catalog.json`, which
//! `tools/gen-settings-catalog.mjs` extracts from components/settings; the
//! keys, defaults and ranges come from `ServerSettings` in
//! packages/contracts/src/settings.ts. Rows whose description is JSX in the
//! original carry the flattened text here.

use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Debug, Deserialize)]
pub(crate) struct Row {
    pub(crate) id: String,
    pub(crate) title: String,
    #[allow(dead_code)]
    pub(crate) to: String,
    pub(crate) description: Option<String>,
}

pub(crate) fn row(id: &str) -> Option<&'static Row> {
    static ROWS: OnceLock<Vec<Row>> = OnceLock::new();
    ROWS.get_or_init(|| serde_json::from_str(include_str!("fixtures/settings_catalog.json")).unwrap_or_default())
        .iter()
        .find(|row| row.id == id)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    Switch(bool),
    /// An integer in `0..=max` with its default.
    Number { max: u32, default: u32 },
    /// A boolean shown as two named options: `(true label, false label)`.
    Flag { yes: &'static str, no: &'static str, default: bool },
    /// `(value, label, description)` options and the default value.
    Choice { options: &'static [(&'static str, &'static str, &'static str)], default: &'static str },
    /// A [`Kind::Choice`] whose values are saved as JSON numbers.
    NumberChoice { options: &'static [(&'static str, &'static str, &'static str)], default: &'static str },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Field {
    pub(crate) id: &'static str,
    /// The path into the settings object.
    pub(crate) path: &'static [&'static str],
    pub(crate) kind: Kind,
    /// Replaces the catalog description where the original's is JSX.
    pub(crate) description: Option<&'static str>,
    /// Kept in the device's client settings rather than on the server.
    pub(crate) local: bool,
}

impl Field {
    pub(crate) fn title(&self) -> String {
        if let Some((_, title)) = EXTRA_TITLES.iter().find(|(id, _)| *id == self.id) {
            return (*title).to_owned();
        }
        row(self.id).map_or_else(|| self.id.to_owned(), |row| row.title.clone())
    }

    fn choice(&self) -> Option<(&'static [(&'static str, &'static str, &'static str)], &'static str, bool)> {
        match self.kind {
            Kind::Choice { options, default } => Some((options, default, false)),
            Kind::NumberChoice { options, default } => Some((options, default, true)),
            _ => None,
        }
    }

    /// The saved value for choosing `value`: a number for [`Kind::NumberChoice`].
    pub(crate) fn choice_value(&self, value: &str) -> Value {
        match (self.choice(), value.parse::<f64>()) {
            (Some((_, _, true)), Ok(number)) => json!(number),
            _ => json!(value),
        }
    }

    pub(crate) fn description(&self, settings: &Value) -> String {
        if let Some((options, ..)) = self.choice() {
            let current = self.text(settings);
            if let Some((_, _, text)) = options.iter().find(|(value, ..)| *value == current)
                && !text.is_empty()
            {
                return (*text).to_owned();
            }
        }
        self.description
            .map(str::to_owned)
            .or_else(|| row(self.id).and_then(|row| row.description.clone()))
            .unwrap_or_default()
    }

    fn lookup<'a>(&self, settings: &'a Value) -> Option<&'a Value> {
        self.path.iter().try_fold(settings, |value, key| value.get(*key))
    }

    pub(crate) fn on(&self, settings: &Value) -> bool {
        match (self.lookup(settings).and_then(Value::as_bool), self.kind) {
            (Some(value), _) => value,
            (None, Kind::Switch(default) | Kind::Flag { default, .. }) => default,
            _ => false,
        }
    }

    pub(crate) fn number(&self, settings: &Value) -> u32 {
        match self.kind {
            Kind::Number { max, default } => self
                .lookup(settings)
                .and_then(Value::as_u64)
                .map_or(default, |value| value.min(u64::from(max)) as u32),
            _ => 0,
        }
    }

    pub(crate) fn text(&self, settings: &Value) -> String {
        let default = self.choice().map_or("", |(_, default, _)| default);
        match self.kind {
            Kind::NumberChoice { .. } => self.lookup(settings).and_then(Value::as_f64).map_or_else(|| default.to_owned(), |number| number.to_string()),
            _ => self.lookup(settings).and_then(Value::as_str).unwrap_or(default).to_owned(),
        }
    }

    pub(crate) fn label(&self, settings: &Value) -> String {
        if let Kind::Flag { yes, no, .. } = self.kind {
            return (if self.on(settings) { yes } else { no }).to_owned();
        }
        if let Some((options, ..)) = self.choice() {
            let current = self.text(settings);
            return options.iter().find(|(value, ..)| *value == current).map_or(current, |(_, label, _)| (*label).to_owned());
        }
        String::new()
    }

    pub(crate) fn is_default(&self, settings: &Value) -> bool {
        match self.kind {
            Kind::Switch(default) | Kind::Flag { default, .. } => self.on(settings) == default,
            Kind::Number { default, .. } => self.number(settings) == default,
            Kind::Choice { default, .. } | Kind::NumberChoice { default, .. } => self.text(settings) == default,
        }
    }

    pub(crate) fn reset_patch(&self) -> Value {
        match self.kind {
            Kind::Switch(default) | Kind::Flag { default, .. } => self.patch(json!(default)),
            Kind::Number { default, .. } => self.patch(json!(default)),
            Kind::Choice { default, .. } => self.patch(json!(default)),
            Kind::NumberChoice { default, .. } => self.patch(self.choice_value(default)),
        }
    }

    /// The `server.updateSettings` patch that sets this field.
    pub(crate) fn patch(&self, value: Value) -> Value {
        let mut nested = value;
        for key in self.path.iter().rev() {
            let mut map = Map::new();
            map.insert((*key).to_owned(), nested);
            nested = Value::Object(map);
        }
        nested
    }

    /// The next option after the current one, wrapping.
    pub(crate) fn next_choice(&self, settings: &Value) -> Option<&'static str> {
        let (options, ..) = self.choice()?;
        let current = self.text(settings);
        let index = options.iter().position(|(value, ..)| *value == current).map_or(0, |index| index + 1);
        options.get(index % options.len()).map(|(value, ..)| *value)
    }

    pub(crate) fn clamp(&self, value: u32) -> u32 {
        match self.kind {
            Kind::Number { max, .. } => value.min(max),
            _ => value,
        }
    }
}

pub(crate) fn update_request(patch: Value) -> (&'static str, Value) {
    ("server.updateSettings", json!({ "patch": patch }))
}

/// `requiredScopesForServerSettingsPatch` for the keys these rows touch.
pub(crate) fn required_scope(patch: &Value) -> &'static str {
    let access = patch
        .as_object()
        .is_some_and(|map| map.keys().any(|key| key == "requireConnectDeviceApproval" || key == "enablePreviewTunnel"));
    if access { "access:write" } else { "settings:write" }
}

pub(crate) struct Section {
    pub(crate) title: &'static str,
    pub(crate) fields: &'static [Field],
}

pub(crate) struct Page {
    /// The original route segment after `/settings/`.
    pub(crate) route: &'static str,
    pub(crate) title: &'static str,
    pub(crate) sections: &'static [Section],
}

const fn switch(id: &'static str, key: &'static [&'static str], default: bool) -> Field {
    Field { id, path: key, kind: Kind::Switch(default), description: None, local: false }
}

const fn local_switch(id: &'static str, key: &'static [&'static str], default: bool) -> Field {
    Field { id, path: key, kind: Kind::Switch(default), description: None, local: true }
}

const fn local_choice(
    id: &'static str,
    key: &'static [&'static str],
    options: &'static [(&'static str, &'static str, &'static str)],
    default: &'static str,
) -> Field {
    Field { id, path: key, kind: Kind::Choice { options, default }, description: None, local: true }
}

const fn local_number_choice(
    id: &'static str,
    key: &'static [&'static str],
    options: &'static [(&'static str, &'static str, &'static str)],
    default: &'static str,
) -> Field {
    Field { id, path: key, kind: Kind::NumberChoice { options, default }, description: None, local: true }
}

const LINK_TARGETS: &[(&str, &str, &str)] = &[("system", "Your default browser", ""), ("app", "T3 Code", "")];

const SEARCH_ENGINES: &[(&str, &str, &str)] = &[
    ("duckduckgo", "DuckDuckGo", ""),
    ("google", "Google", ""),
    ("bing", "Bing", ""),
    ("brave", "Brave Search", ""),
    ("kagi", "Kagi", ""),
    ("ecosia", "Ecosia", ""),
];

const ZOOM_LEVELS: &[(&str, &str, &str)] = &[
    ("0.25", "25%", ""),
    ("0.33", "33%", ""),
    ("0.5", "50%", ""),
    ("0.67", "67%", ""),
    ("0.75", "75%", ""),
    ("0.8", "80%", ""),
    ("0.9", "90%", ""),
    ("1", "100%", ""),
    ("1.1", "110%", ""),
    ("1.25", "125%", ""),
    ("1.5", "150%", ""),
    ("1.75", "175%", ""),
    ("2", "200%", ""),
    ("2.5", "250%", ""),
    ("3", "300%", ""),
    ("4", "400%", ""),
    ("5", "500%", ""),
];

const BROWSER_APPEARANCES: &[(&str, &str, &str)] = &[("system", "System", ""), ("light", "Light", ""), ("dark", "Dark", "")];

const RECORDING_FRAME_RATES: &[(&str, &str, &str)] = &[("30", "30 fps", ""), ("60", "60 fps", "")];

#[cfg(target_os = "macos")]
const SEND_SHORTCUTS: &[(&str, &str, &str)] = &[
    ("enter", "Enter", ""),
    ("mod-enter-multiline", "\u{2318} + Enter for multiline prompts", ""),
    ("mod-enter", "\u{2318} + Enter always", ""),
];
#[cfg(not(target_os = "macos"))]
const SEND_SHORTCUTS: &[(&str, &str, &str)] = &[
    ("enter", "Enter", ""),
    ("mod-enter-multiline", "Ctrl + Enter for multiline prompts", ""),
    ("mod-enter", "Ctrl + Enter always", ""),
];

const FOLLOW_UPS: &[(&str, &str, &str)] = &[("queue", "Queue", ""), ("steer", "Steer", "")];
const SIDE_THREADS: &[(&str, &str, &str)] = &[("panel", "Side panel", ""), ("main", "Main view", "")];
const TOOL_CALLS: &[(&str, &str, &str)] = &[
    ("showAll", "Show all", ""),
    ("hideSuccessful", "Hide successful", ""),
    ("hideAll", "Hide all", ""),
    ("zen", "Zen", ""),
];
const ANNOUNCEMENTS: &[(&str, &str, &str)] =
    &[("status", "Status only", ""), ("messages", "Status and messages", ""), ("everything", "Everything", "")];
const DIFF_COLORS: &[(&str, &str, &str)] = &[("red-green", "Red & green", ""), ("blue-orange", "Blue & orange", "")];
const DIFF_LAYOUTS: &[(&str, &str, &str)] = &[("stacked", "Stacked", ""), ("split", "Split", "")];

const fn described(field: Field, text: &'static str) -> Field {
    Field { description: Some(text), ..field }
}


/// Rows the original has no search entry for, so the catalog lacks them.
const EXTRA_TITLES: &[(&str, &str)] = &[("translate-to-english", "Translate to English")];

const SHORTCUT_MODES: &[(&str, &str, &str)] = &[
    ("auto", "Auto", "Tap to toggle, hold to talk."),
    ("hold", "Hold", "Record while held."),
    ("toggle", "Toggle", "Tap to start, tap to stop."),
];

const FEEDBACK: &[(&str, &str, &str)] = &[
    ("off", "Off", "Agents send no feedback to the T3 team."),
    ("on-request", "When I ask", "When you ask, agents show you a short report about T3 Code and send it to the T3 team if you approve."),
    ("auto", "Automatic", "Agents also report T3 Code problems they hit on their own, such as a T3 tool that failed."),
];

const STREAMING: &[(&str, &str, &str)] = &[
    ("turn", "Wait for the full response", "Text appears once the agent finishes its turn."),
    ("paragraph", "Show finished paragraphs", "Each paragraph or code block appears as soon as it is complete."),
];

const MAX_SKIPPED_RUNS: u32 = 10_000;

pub(crate) const PAGES: &[Page] = &[
    Page {
        route: "chat",
        title: "Chat",
        sections: &[
            Section {
                title: "Composer",
                fields: &[
                    local_switch("composer-rich-text", &["composerRichTextEnabled"], true),
                    local_choice("send-shortcut", &["sendShortcut"], SEND_SHORTCUTS, "enter"),
                    described(
                        local_switch("skills-in-slash-menu", &["showSkillsInSlashMenu"], true),
                        "Also include skills in the / command menu. Skills always appear when you type $.",
                    ),
                ],
            },
            Section {
                title: "Follow-ups",
                fields: &[described(
                    local_choice("follow-up-behavior", &["followUpBehavior"], FOLLOW_UPS, "steer"),
                    if cfg!(target_os = "macos") {
                        "Queue follow-ups while the agent runs or steer the current run. Press \u{2318} + Enter to do the opposite for one message."
                    } else {
                        "Queue follow-ups while the agent runs or steer the current run. Press Ctrl + Enter to do the opposite for one message."
                    },
                )],
            },
            Section {
                title: "Subagents and side chats",
                fields: &[described(
                    local_choice("side-thread-open-target", &["sideThreadOpenTarget"], SIDE_THREADS, "panel"),
                    if cfg!(target_os = "macos") {
                        "Where a click opens a subagent, a side chat, or a thread on a linked environment. \u{2318}-click or middle-click opens it in the main view instead."
                    } else {
                        "Where a click opens a subagent, a side chat, or a thread on a linked environment. Ctrl-click or middle-click opens it in the main view instead."
                    },
                )],
            },
            Section {
                title: "Activity",
                fields: &[local_choice("tool-call-visibility", &["toolCallVisibility"], TOOL_CALLS, "showAll")],
            },
            Section {
                title: "Screen reader",
                fields: &[
                    local_choice("screen-reader-announcements", &["screenReaderAnnouncements"], ANNOUNCEMENTS, "status"),
                    local_switch("screen-reader-window-title", &["screenReaderWindowTitle"], false),
                ],
            },
        ],
    },
    Page {
        route: "diffs",
        title: "Diffs",
        sections: &[
            Section {
                title: "Diffs",
                fields: &[
                    local_choice("diff-color-scheme", &["diffColorScheme"], DIFF_COLORS, "red-green"),
                    local_choice("diff-layout", &["diffLayout"], DIFF_LAYOUTS, "stacked"),
                    local_switch("hide-whitespace-changes", &["diffIgnoreWhitespace"], true),
                    Field {
                        id: "default-diff-file-state",
                        path: &["diffFilesCollapsed"],
                        kind: Kind::Flag { yes: "Collapsed", no: "Expanded", default: true },
                        description: None,
                        local: true,
                    },
                ],
            },
            Section {
                title: "Pull requests",
                fields: &[local_switch("proactive-panels", &["proactivePanelsEnabled"], false)],
            },
        ],
    },
    Page {
        route: "voice",
        title: "Voice",
        sections: &[Section {
            title: "Dictation",
            fields: &[
                local_choice("dictation-shortcut-mode", &["voiceShortcutMode"], SHORTCUT_MODES, "auto"),
                described(local_switch("translate-to-english", &["speechTranslateToEnglish"], false), "Speak any language and get English text."),
                described(local_switch("speech-silence-filtering", &["speechSilenceFiltering"], true), "Skip silence and background noise before transcribing."),
                described(local_switch("remove-filler-words", &["speechRemoveFillerWords"], true), "Drop \u{201c}um\u{201d} and \u{201c}uh\u{201d} from transcripts."),
                described(
                    local_switch("speech-streaming", &["speechStreaming"], true),
                    "Transcribe while recording. Turn off to transcribe after stopping, which may help when live transcription falls behind.",
                ),
            ],
        }],
    },
    Page {
        route: "threads",
        title: "Threads",
        sections: &[
            Section {
                title: "Usage limits",
                fields: &[
                    switch("auto-resume-limited-threads", &["autoResumeLimitedThreads"], false),
                    switch("snooze-limited-threads", &["snoozeLimitedThreads"], false),
                ],
            },
            Section {
                title: "Auto-settle",
                fields: &[switch("auto-settle-merged-threads", &["sidebarAutoSettleOnMerge"], true)],
            },
            Section {
                title: "Text generation",
                fields: &[Field {
                    id: "response-streaming",
                    path: &["responseStreamingMode"],
                    kind: Kind::Choice { options: STREAMING, default: "paragraph" },
                    description: None,
                    local: false,
                }],
            },
        ],
    },
    Page {
        route: "browser",
        title: "Browser",
        sections: &[
            Section {
                title: "Agent access",
                fields: &[Field {
                    description: Some("Allow agents to use the shared browser. Projects can override it."),
                    ..switch("agent-browser-access", &["enableAgentBrowserAccess"], true)
                }],
            },
            Section {
                title: "Browsing",
                fields: &[
                    local_choice("browser-link-target", &["browserLinkTarget"], LINK_TARGETS, "system"),
                    local_switch("browser-auto-show-floating-preview", &["browserAutoShowFloatingPreview"], true),
                    local_choice("browser-search-engine", &["browserSearchEngine"], SEARCH_ENGINES, "duckduckgo"),
                    local_number_choice("browser-default-zoom", &["browserDefaultZoomFactor"], ZOOM_LEVELS, "1"),
                    local_choice("browser-default-appearance", &["browserDefaultAppearance"], BROWSER_APPEARANCES, "system"),
                ],
            },
            Section {
                title: "Recordings",
                fields: &[
                    local_number_choice("browser-recording-frame-rate", &["browserRecordingFrameRate"], RECORDING_FRAME_RATES, "30"),
                    local_switch("browser-recording-key-presses", &["browserRecordingShowKeyPresses"], false),
                    local_switch("browser-recording-mouse-presses", &["browserRecordingShowMousePresses"], false),
                ],
            },
        ],
    },
    Page {
        route: "maintenance",
        title: "Maintenance",
        sections: &[
            Section {
                title: "Updates",
                fields: &[
                    switch("provider-update-checks", &["enableProviderUpdateChecks"], true),
                    switch("continue-threads-after-server-update", &["continueThreadsAfterServerUpdate"], true),
                ],
            },
            Section {
                title: "Background activity",
                fields: &[switch("keep-awake-while-agents-work", &["keepAwakeWhileAgentsWork"], true)],
            },
        ],
    },
    Page {
        route: "labs",
        title: "Labs",
        sections: &[Section {
            title: "Beta",
            fields: &[
                switch("thread-groups", &["threadGroupsEnabled"], false),
                switch("guest-links", &["guestSharingEnabled"], false),
                Field {
                    description: Some(
                        "Let agents here work on your other machines, and theirs here. Turn it on for each machine, then link them in Connections. While off, nothing new starts over a link; running tasks finish.",
                    ),
                    ..switch("linked-environments-beta", &["linkedEnvironmentsEnabled"], false)
                },
                switch("workflows-beta", &["workflowsEnabled"], false),
                Field {
                    id: "workflow-skipped-runs",
                    path: &["workflowSkippedRunsKept"],
                    kind: Kind::Number { max: MAX_SKIPPED_RUNS, default: 500 },
                    description: None,
                    local: false,
                },
                switch("prompt-suggestions-beta", &["promptSuggestionsEnabled"], false),
                switch("mcp-gateway-beta", &["mcpGatewayEnabled"], false),
                switch("worktree-fast-checkout", &["fastWorktreeCheckout"], false),
                Field {
                    id: "agent-feedback",
                    path: &["agentFeedback", "mode"],
                    kind: Kind::Choice { options: FEEDBACK, default: "off" },
                    description: None,
                    local: false,
                },
            ],
        }],
    },
];

pub(crate) fn page(route: &str) -> Option<&'static Page> {
    PAGES.iter().find(|page| page.route == route)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> impl Iterator<Item = &'static Field> {
        PAGES.iter().flat_map(|page| page.sections.iter().flat_map(|section| section.fields.iter()))
    }

    #[test]
    fn every_row_has_a_pinned_title_and_a_description() {
        let missing: Vec<&str> = all()
            .filter(|field| (row(field.id).is_none() && !EXTRA_TITLES.iter().any(|(id, _)| *id == field.id)) || field.description(&json!({})).is_empty())
            .map(|field| field.id)
            .collect();
        assert!(missing.is_empty(), "no catalog row or description: {missing:?}");
    }

    #[test]
    fn copy_matches_the_original() {
        let workflows = all().find(|field| field.id == "workflows-beta").unwrap();
        assert_eq!(workflows.title(), "Workflows");
        assert!(workflows.description(&json!({})).starts_with("Run multi-step workflows from files"));
        let streaming = all().find(|field| field.id == "response-streaming").unwrap();
        assert_eq!(streaming.label(&json!({})), "Show finished paragraphs");
        assert_eq!(streaming.description(&json!({"responseStreamingMode": "turn"})), "Text appears once the agent finishes its turn.");
    }

    #[test]
    fn missing_keys_read_as_the_contract_defaults() {
        let empty = json!({});
        let by = |id: &str| all().find(|field| field.id == id).unwrap();
        assert!(by("auto-settle-merged-threads").on(&empty));
        assert!(!by("workflows-beta").on(&empty));
        assert!(by("agent-browser-access").on(&empty));
        assert_eq!(by("workflow-skipped-runs").number(&empty), 500);
        assert_eq!(by("agent-feedback").text(&empty), "off");
        assert!(by("agent-feedback").is_default(&empty));
    }

    #[test]
    fn nested_paths_read_and_patch() {
        let feedback = all().find(|field| field.id == "agent-feedback").unwrap();
        let settings = json!({"agentFeedback": {"mode": "auto"}});
        assert_eq!(feedback.label(&settings), "Automatic");
        assert_eq!(feedback.patch(json!("on-request")), json!({"agentFeedback": {"mode": "on-request"}}));
        assert_eq!(feedback.next_choice(&settings), Some("off"));
        assert_eq!(feedback.next_choice(&json!({})), Some("on-request"));
        assert_eq!(feedback.reset_patch(), json!({"agentFeedback": {"mode": "off"}}));
    }

    #[test]
    fn local_rows_patch_and_read_the_client_settings_keys() {
        let by = |id: &str| all().find(|field| field.id == id).unwrap();
        let send = by("send-shortcut");
        assert!(send.local);
        assert_eq!(send.text(&json!({})), "enter");
        assert_eq!(send.patch(json!("mod-enter")), json!({"sendShortcut": "mod-enter"}));
        let files = by("default-diff-file-state");
        assert_eq!(files.label(&json!({})), "Collapsed");
        assert_eq!(files.label(&json!({"diffFilesCollapsed": false})), "Expanded");
        assert!(by("hide-whitespace-changes").on(&json!({})));
        assert_eq!(by("follow-up-behavior").text(&json!({})), "steer");
    }

    #[test]
    fn numbers_clamp_to_the_contract_range() {
        let kept = all().find(|field| field.id == "workflow-skipped-runs").unwrap();
        assert_eq!(kept.clamp(20_000), 10_000);
        assert_eq!(kept.number(&json!({"workflowSkippedRunsKept": 99_999})), 10_000);
        assert_eq!(kept.number(&json!({"workflowSkippedRunsKept": 12})), 12);
    }

    #[test]
    fn update_requests_carry_the_patch_and_scope() {
        let (tag, payload) = update_request(json!({"fastWorktreeCheckout": true}));
        assert_eq!(tag, "server.updateSettings");
        assert_eq!(payload, json!({"patch": {"fastWorktreeCheckout": true}}));
        assert_eq!(required_scope(&payload["patch"]), "settings:write");
        assert_eq!(required_scope(&json!({"enablePreviewTunnel": false})), "access:write");
    }

    #[test]
    fn number_choices_read_and_save_json_numbers() {
        let zoom = page("browser").unwrap().sections[1].fields.iter().find(|field| field.id == "browser-default-zoom").unwrap();
        assert!(zoom.local && zoom.is_default(&json!({})));
        assert_eq!(zoom.label(&json!({})), "100%");
        let saved = json!({"browserDefaultZoomFactor": 0.67});
        assert_eq!(zoom.text(&saved), "0.67");
        assert_eq!(zoom.label(&saved), "67%");
        assert!(!zoom.is_default(&saved));
        assert_eq!(zoom.patch(zoom.choice_value("1.25")), json!({"browserDefaultZoomFactor": 1.25}));
        assert_eq!(zoom.reset_patch(), json!({"browserDefaultZoomFactor": 1.0}));
        assert_eq!(zoom.next_choice(&saved), Some("0.75"));
        assert_eq!(zoom.label(&json!({"browserDefaultZoomFactor": 5})), "500%");
    }

    #[test]
    fn the_browser_page_lists_the_original_sections_in_order() {
        let browser = page("browser").unwrap();
        let titles: Vec<_> = browser.sections.iter().map(|section| section.title).collect();
        assert_eq!(titles, ["Agent access", "Browsing", "Recordings"]);
        let ids: Vec<_> = browser.sections.iter().flat_map(|section| section.fields.iter().map(|field| field.id)).collect();
        assert_eq!(&ids[1..], [
            "browser-link-target", "browser-auto-show-floating-preview", "browser-search-engine", "browser-default-zoom",
            "browser-default-appearance", "browser-recording-frame-rate", "browser-recording-key-presses", "browser-recording-mouse-presses",
        ]);
    }
}
