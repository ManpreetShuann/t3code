//! The Appearance page's Interface rows, from `AppearanceSettingsPanel.tsx` and the
//! `ClientSettingsSchema` defaults and ranges in `packages/contracts/src/settings.ts`.

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Row {
    Contrast,
    GlassOpacity,
    ChatWidth,
    HtmlPreviewWidth,
    EffortDisplay,
    RenderMath,
    PanelAnimation,
    FontSizeInterface,
    FontSizePrompt,
    FontSizeCode,
    FontSizeTerminal,
}

impl Row {
    pub(crate) const ALL: [Row; 7] = [
        Row::Contrast,
        Row::GlassOpacity,
        Row::ChatWidth,
        Row::HtmlPreviewWidth,
        Row::EffortDisplay,
        Row::RenderMath,
        Row::PanelAnimation,
    ];

    /// The Typography section's size rows.
    pub(crate) const TYPOGRAPHY: [Row; 4] = [Row::FontSizeInterface, Row::FontSizePrompt, Row::FontSizeCode, Row::FontSizeTerminal];

    pub(crate) fn is_numeric(self) -> bool {
        self.range().is_some()
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Row::Contrast => "appearance-contrast",
            Row::GlassOpacity => "appearance-glass-opacity",
            Row::ChatWidth => "appearance-chat-width",
            Row::HtmlPreviewWidth => "appearance-html-preview-width",
            Row::EffortDisplay => "appearance-effort-display",
            Row::RenderMath => "appearance-render-math",
            Row::PanelAnimation => "appearance-panel-animations",
            Row::FontSizeInterface => "appearance-font-size-interface",
            Row::FontSizePrompt => "appearance-font-size-prompt",
            Row::FontSizeCode => "appearance-font-size-code",
            Row::FontSizeTerminal => "appearance-font-size-terminal",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Row::Contrast => "Contrast",
            Row::GlassOpacity => "Glass opacity",
            Row::ChatWidth => "Chat width",
            Row::HtmlPreviewWidth => "HTML preview width",
            Row::EffortDisplay => "Effort display",
            Row::RenderMath => "Render math",
            Row::PanelAnimation => "Panel animations",
            Row::FontSizeInterface => "Interface font size",
            Row::FontSizePrompt => "Prompt font size",
            Row::FontSizeCode => "Code font size",
            Row::FontSizeTerminal => "Terminal font size",
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Row::Contrast => "Adjust the contrast of colors and borders across the interface.",
            Row::GlassOpacity => "Higher values make menus, dialogs, and the composer more solid.",
            Row::ChatWidth => "Set how wide messages and the composer can grow on large screens.",
            Row::HtmlPreviewWidth => "Let HTML previews in a chat grow wider than its messages, which stay centered.",
            Row::EffortDisplay => "Show reasoning effort in the composer as its name, such as High, or as bars.",
            Row::RenderMath => "Typeset LaTeX math, such as $x^2$ or \\[x^2\\], in messages and Markdown previews. The composer keeps TeX source editable.",
            Row::PanelAnimation => "Set how fast panels open and close.",
            Row::FontSizeInterface => "Everything outside code blocks and the terminal.",
            Row::FontSizePrompt => "Only the box you write prompts in. Mono works well here.",
            Row::FontSizeCode => "Code blocks, diffs, and file previews.",
            Row::FontSizeTerminal => "Terminal output, independent from code blocks and diffs.",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Row::Contrast => "appearanceContrast",
            Row::GlassOpacity => "glassOpacity",
            Row::ChatWidth => "chatWidth",
            Row::HtmlPreviewWidth => "htmlPreviewWidth",
            Row::EffortDisplay => "effortDisplay",
            Row::RenderMath => "mathRenderingEnabled",
            Row::PanelAnimation => "panelAnimationDurationMs",
            Row::FontSizeInterface => "fontSizeInterface",
            Row::FontSizePrompt => "fontSizePrompt",
            Row::FontSizeCode => "fontSizeCode",
            Row::FontSizeTerminal => "fontSizeTerminal",
        }
    }

    /// Numeric rows: (min, max, step, default).
    fn range(self) -> Option<(i64, i64, i64, i64)> {
        match self {
            Row::Contrast => Some((50, 200, 5, 100)),
            Row::GlassOpacity => Some((40, 100, 5, 80)),
            Row::PanelAnimation => Some((0, 400, 25, 0)),
            Row::FontSizeInterface => Some((12, 20, 1, 16)),
            Row::FontSizePrompt => Some((12, 20, 1, 14)),
            Row::FontSizeCode => Some((10, 18, 1, 13)),
            Row::FontSizeTerminal => Some((8, 20, 1, 12)),
            _ => None,
        }
    }

    /// Choice rows: (stored value, label), first is the default.
    fn choices(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Row::ChatWidth => &[("comfortable", "Comfortable (default)"), ("wide", "Wide"), ("full", "Full")],
            Row::HtmlPreviewWidth => &[("chat", "Match chat (default)"), ("wide", "Wide"), ("full", "Full")],
            Row::EffortDisplay => &[("label", "Word (default)"), ("bars", "Bars")],
            _ => &[],
        }
    }

    fn default_value(self) -> Value {
        match (self.range(), self.choices().first()) {
            (Some((_, _, _, default)), _) => json!(default),
            (None, Some((value, _))) => json!(value),
            _ => json!(false),
        }
    }

    /// The saved value when it is valid, else the contract's decoding default.
    pub(crate) fn value(self, saved: &Value) -> Value {
        let stored = saved.get(self.key());
        if let Some((min, max, _, _)) = self.range() {
            return match stored.and_then(Value::as_i64) {
                Some(number) if (min..=max).contains(&number) => json!(number),
                _ => self.default_value(),
            };
        }
        if self == Row::RenderMath {
            return json!(stored.and_then(Value::as_bool).unwrap_or(false));
        }
        match stored.and_then(Value::as_str) {
            Some(text) if self.choices().iter().any(|(value, _)| *value == text) => json!(text),
            _ => self.default_value(),
        }
    }

    pub(crate) fn is_default(self, saved: &Value) -> bool {
        self.value(saved) == self.default_value()
    }

    /// What the control shows: a percentage, milliseconds, a choice label, or on/off.
    pub(crate) fn label(self, saved: &Value) -> String {
        let value = self.value(saved);
        match self {
            Row::Contrast | Row::GlassOpacity => format!("{}%", value),
            Row::PanelAnimation => format!("{} ms", value),
            Row::FontSizeInterface | Row::FontSizePrompt | Row::FontSizeCode | Row::FontSizeTerminal => format!("{value}px"),
            Row::RenderMath => (if value == json!(true) { "On" } else { "Off" }).to_owned(),
            _ => self
                .choices()
                .iter()
                .find(|(stored, _)| json!(stored) == value)
                .map(|(_, label)| (*label).to_owned())
                .unwrap_or_default(),
        }
    }

    /// The patch for one step: numbers move by their step and clamp, choices cycle, math flips.
    pub(crate) fn step(self, saved: &Value, forward: bool) -> Value {
        let current = self.value(saved);
        let next = if let Some((min, max, step, _)) = self.range() {
            let number = current.as_i64().unwrap_or(min);
            json!((if forward { number + step } else { number - step }).clamp(min, max))
        } else if self == Row::RenderMath {
            json!(current != json!(true))
        } else {
            let choices = self.choices();
            let at = choices.iter().position(|(value, _)| json!(value) == current).unwrap_or(0);
            let len = choices.len();
            json!(choices[if forward { (at + 1) % len } else { (at + len - 1) % len }].0)
        };
        json!({ self.key(): next })
    }

    pub(crate) fn reset(self) -> Value {
        json!({ self.key(): self.default_value() })
    }
}

/// `--chat-content-max-width` for the chat width setting: 46rem, 72rem or unbounded.
pub(crate) fn chat_lane_max(saved: &Value) -> Option<f32> {
    match Row::ChatWidth.value(saved).as_str() {
        Some("wide") => Some(1152.0),
        Some("full") => None,
        _ => Some(736.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_or_invalid_values_decode_to_the_contract_defaults() {
        let saved = json!({"appearanceContrast": 300, "chatWidth": "huge", "glassOpacity": "x"});
        assert_eq!(Row::Contrast.label(&saved), "100%");
        assert_eq!(Row::GlassOpacity.label(&saved), "80%");
        assert_eq!(Row::ChatWidth.label(&saved), "Comfortable (default)");
        assert_eq!(Row::HtmlPreviewWidth.label(&json!({})), "Match chat (default)");
        assert_eq!(Row::EffortDisplay.label(&json!({})), "Word (default)");
        assert_eq!(Row::PanelAnimation.label(&json!({})), "0 ms");
        assert_eq!(Row::RenderMath.label(&json!({})), "Off");
        assert!(Row::ALL.iter().all(|row| row.is_default(&json!({}))));
    }

    #[test]
    fn steps_clamp_at_the_contract_ranges_and_choices_cycle() {
        let at_max = json!({"appearanceContrast": 200});
        assert_eq!(Row::Contrast.step(&at_max, true), json!({"appearanceContrast": 200}));
        assert_eq!(Row::Contrast.step(&json!({}), false), json!({"appearanceContrast": 95}));
        assert_eq!(Row::GlassOpacity.step(&json!({"glassOpacity": 40}), false), json!({"glassOpacity": 40}));
        assert_eq!(Row::PanelAnimation.step(&json!({}), true), json!({"panelAnimationDurationMs": 25}));
        assert_eq!(Row::PanelAnimation.step(&json!({}), false), json!({"panelAnimationDurationMs": 0}));
        assert_eq!(Row::ChatWidth.step(&json!({"chatWidth": "full"}), true), json!({"chatWidth": "comfortable"}));
        assert_eq!(Row::ChatWidth.step(&json!({}), false), json!({"chatWidth": "full"}));
        assert_eq!(Row::RenderMath.step(&json!({}), true), json!({"mathRenderingEnabled": true}));
    }

    #[test]
    fn chat_width_maps_to_the_stylesheet_widths() {
        assert_eq!(chat_lane_max(&json!({})), Some(736.0));
        assert_eq!(chat_lane_max(&json!({"chatWidth": "wide"})), Some(1152.0));
        assert_eq!(chat_lane_max(&json!({"chatWidth": "full"})), None);
        assert_eq!(chat_lane_max(&json!({"chatWidth": "bogus"})), Some(736.0));
    }

    #[test]
    fn font_sizes_use_the_contract_ranges() {
        let defaults: Vec<String> = Row::TYPOGRAPHY.iter().map(|row| row.label(&json!({}))).collect();
        assert_eq!(defaults, ["16px", "14px", "13px", "12px"]);
        assert_eq!(Row::FontSizeCode.step(&json!({"fontSizeCode": 18}), true), json!({"fontSizeCode": 18}));
        assert_eq!(Row::FontSizeTerminal.step(&json!({}), false), json!({"fontSizeTerminal": 11}));
        assert_eq!(Row::FontSizeInterface.label(&json!({"fontSizeInterface": 30})), "16px");
        assert!(Row::FontSizePrompt.is_numeric() && !Row::ChatWidth.is_numeric());
    }

    #[test]
    fn a_reset_writes_the_default_and_a_changed_row_is_not_default() {
        assert_eq!(Row::GlassOpacity.reset(), json!({"glassOpacity": 80}));
        assert!(!Row::EffortDisplay.is_default(&json!({"effortDisplay": "bars"})));
        assert_eq!(Row::EffortDisplay.label(&json!({"effortDisplay": "bars"})), "Bars");
    }
}
