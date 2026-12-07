//! One ephemeral hint on the exact bound ACP route. This type cannot append
//! history, settle a run, or turn a preview into a provider message.

use super::{
    ids::ProviderTurnId,
    provider::{AdapterEvent, AdapterEventKind},
};

// The bound worker emits one prefix with these same bounds. Unlike the
// producer's sanitizer, this reader rejects unsafe text rather than editing it.
const PREFIX_TARGET_BYTES: usize = 48;
const PREFIX_LIMIT_BYTES: usize = 512;
const TURN_ID_LIMIT_BYTES: usize = 4096;
const MAX_SAFE_ORDINAL: u64 = (1 << 53) - 1;

/// Read-owned evidence from the current actor. Pass None instead while
/// stopping, after settlement, or whenever live ownership is uncertain.
#[derive(Clone, Copy)]
pub struct BoundAcpProgressScope<'a> {
    pub provider_turn: &'a ProviderTurnId,
    pub ordinal: u64,
}

/// Won't reactivate after retirement; a new owned turn gets a new view.
pub struct BoundAcpProgressView {
    provider_turn: ProviderTurnId,
    ordinal: u64,
    text: Option<String>,
    retired: bool,
}

impl BoundAcpProgressView {
    pub fn new(running: BoundAcpProgressScope<'_>) -> Option<Self> {
        let id = running.provider_turn.as_str();
        if id.is_empty()
            || id.len() > TURN_ID_LIMIT_BYTES
            || id.trim() != id
            || id.chars().any(char::is_control)
            || !(1..=MAX_SAFE_ORDINAL).contains(&running.ordinal)
        {
            return None;
        }
        Some(Self {
            provider_turn: running.provider_turn.clone(),
            ordinal: running.ordinal,
            text: None,
            retired: false,
        })
    }

    pub fn observe(
        &mut self,
        running: Option<BoundAcpProgressScope<'_>>,
        event: &AdapterEvent,
    ) -> bool {
        if !self.still_running(running)
            || self.text.is_some()
            || event.kind != AdapterEventKind::BOUND_ACP_PREVIEW_PREFIX
            || event.body.len() != 3
            || event.str_field("providerTurnId") != Some(self.provider_turn.as_str())
            || event.field("providerTurnOrdinal").and_then(|v| v.as_u64()) != Some(self.ordinal)
        {
            return false;
        }
        let Some(text) = event.str_field("text").filter(|text| valid_prefix(text)) else {
            return false;
        };
        self.text = Some(text.to_owned());
        true
    }

    /// Check ownership when reading too, even if no new event has arrived.
    pub fn visible(&mut self, running: Option<BoundAcpProgressScope<'_>>) -> Option<&str> {
        if self.still_running(running) {
            self.text.as_deref()
        } else {
            None
        }
    }

    /// Call on Stop, terminal, or a lost subscription before publishing status.
    pub fn retire(&mut self) {
        self.text = None;
        self.retired = true;
    }

    fn still_running(&mut self, running: Option<BoundAcpProgressScope<'_>>) -> bool {
        if self.retired {
            return false;
        }
        if !running.is_some_and(|scope| {
            scope.provider_turn == &self.provider_turn && scope.ordinal == self.ordinal
        }) {
            self.retire();
            return false;
        }
        true
    }
}

fn valid_prefix(text: &str) -> bool {
    text.len() <= PREFIX_LIMIT_BYTES
        && (text.len() >= PREFIX_TARGET_BYTES || text.contains('\n'))
        && !text.trim().is_empty()
        && text.chars().all(|ch| {
            (!ch.is_control() || matches!(ch, '\n' | '\t'))
                && !matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hint(turn: &str, ordinal: u64, text: &str) -> AdapterEvent {
        AdapterEvent::new(
            AdapterEventKind::BOUND_ACP_PREVIEW_PREFIX,
            json!({"providerTurnId":turn,"providerTurnOrdinal":ordinal,"text":text})
                .as_object()
                .unwrap()
                .clone(),
        )
    }

    #[test]
    fn displays_one_hint_only_for_the_exact_owned_running_turn() {
        let turn = ProviderTurnId::new("turn");
        let running = BoundAcpProgressScope {
            provider_turn: &turn,
            ordinal: 1,
        };
        let mut view = BoundAcpProgressView::new(running).unwrap();
        assert!(!view.observe(Some(running), &hint("other", 1, "Wrong turn\n")));
        assert!(!view.observe(Some(running), &hint("turn", 2, "Wrong ordinal\n")));
        assert!(view.observe(Some(running), &hint("turn", 1, "Visible 🦀\n")));
        assert!(!view.observe(Some(running), &hint("turn", 1, "Duplicate\n")));
        assert_eq!(view.visible(Some(running)), Some("Visible 🦀\n"));
        assert_eq!(view.visible(None), None);
        assert!(!view.observe(Some(running), &hint("turn", 1, "Late\n")));
        assert_eq!(view.visible(Some(running)), None);
    }

    #[test]
    fn refuses_malformed_oversize_and_nonlocal_events_and_retires_on_new_turn() {
        let turn = ProviderTurnId::new("turn");
        let next = ProviderTurnId::new("next");
        let running = BoundAcpProgressScope {
            provider_turn: &turn,
            ordinal: 1,
        };
        let mut view = BoundAcpProgressView::new(running).unwrap();
        let mut extra = hint("turn", 1, "Unexpected field\n");
        extra.body.insert("extra".into(), json!(true));
        let mut wrong_kind = hint("turn", 1, "Other event\n");
        wrong_kind.kind = AdapterEventKind::parse("turn.terminal").unwrap();
        for invalid in [
            extra,
            wrong_kind,
            hint("turn", 1, "Too short"),
            hint("turn", 1, "Unsafe \u{202e}\n"),
            hint("turn", 1, "Unsafe \x1b\n"),
            hint("turn", 1, &"🦀".repeat(129)),
        ] {
            assert!(!view.observe(Some(running), &invalid));
        }
        assert!(view.observe(Some(running), &hint("turn", 1, &"🦀".repeat(128))));
        assert_eq!(
            view.visible(Some(BoundAcpProgressScope {
                provider_turn: &next,
                ordinal: 1,
            })),
            None
        );
        view.retire();
        assert_eq!(view.visible(Some(running)), None);
    }
}
