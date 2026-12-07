//! Bounded data-only plan conversion for the staged wire fixture.
use serde_json::{Value, json};

use crate::acp_transport::{PlanContent, PlanIdentity, PlanStepStatus, PlanUpdate};

const MAX_INPUT_ENTRIES: usize = 128;
const MAX_VISIBLE_ENTRIES: usize = 8;
const MAX_STEP_BYTES: usize = 256;
const MAX_STEPS_BYTES: usize = 1024;
const MAX_WIRE_REVISION: u64 = 9_007_199_254_740_991;

#[derive(Debug, PartialEq)]
pub(super) enum PlanView {
    Ignore,
    Clear,
    Replace(Value),
}

pub(super) fn convert(update: PlanUpdate, expected_id: &str, revision: u64) -> PlanView {
    if expected_id.is_empty()
        || !matches!(update.identity, PlanIdentity::Native(ref id) if id == expected_id)
    {
        return PlanView::Ignore;
    }
    if !(1..=MAX_WIRE_REVISION).contains(&revision) {
        return PlanView::Clear;
    }
    let PlanContent::Items(entries) = update.content else {
        return PlanView::Clear;
    };
    if entries.len() > MAX_INPUT_ENTRIES {
        return PlanView::Clear;
    }
    let mut steps = Vec::with_capacity(entries.len().min(MAX_VISIBLE_ENTRIES));
    let mut bytes = 0;
    for entry in entries {
        let status = match entry.status {
            PlanStepStatus::Pending => "pending",
            PlanStepStatus::InProgress => "running",
            PlanStepStatus::Completed => "completed",
            PlanStepStatus::Cancelled => continue,
        };
        let text = entry.step;
        if steps.len() == MAX_VISIBLE_ENTRIES || !valid_step(&text) {
            return PlanView::Clear;
        }
        bytes += text.len();
        if bytes > MAX_STEPS_BYTES {
            return PlanView::Clear;
        }
        steps.push(json!({"text":text,"status":status}));
    }
    if steps.is_empty() {
        return PlanView::Clear;
    }
    PlanView::Replace(json!({"revision":revision,"steps":steps}))
}

fn valid_step(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_STEP_BYTES
        && text.trim() == text
        && !text.chars().any(|ch| {
            ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_transport::PlanEntry;
    use PlanStepStatus::{Cancelled, Completed, InProgress, Pending};

    const EXACT: &str = "fixture-plan-1";

    fn native(id: &str, content: PlanContent) -> PlanUpdate {
        PlanUpdate {
            identity: PlanIdentity::Native(id.into()),
            content,
        }
    }

    fn items(entries: &[(&str, PlanStepStatus)]) -> PlanContent {
        PlanContent::Items(
            entries
                .iter()
                .map(|(step, status)| PlanEntry {
                    step: (*step).into(),
                    status: *status,
                })
                .collect(),
        )
    }

    #[test]
    fn keeps_order_and_status_only_on_the_exact_plan() {
        assert_eq!(
            convert(
                native(
                    EXACT,
                    items(&[
                        ("first", InProgress),
                        ("skip", Cancelled),
                        ("next", Pending),
                        ("done", Completed)
                    ])
                ),
                EXACT,
                2
            ),
            PlanView::Replace(json!({"revision":2,"steps":[
                {"text":"first","status":"running"}, {"text":"next","status":"pending"},
                {"text":"done","status":"completed"}
            ]}))
        );
        assert_eq!(
            convert(native("sibling", PlanContent::Removed), EXACT, 3),
            PlanView::Ignore
        );
        assert_eq!(
            convert(
                PlanUpdate {
                    identity: PlanIdentity::Legacy,
                    content: items(&[("wrong", Pending)])
                },
                EXACT,
                3
            ),
            PlanView::Ignore
        );
    }

    #[test]
    fn clears_exact_plan_on_removal_or_non_renderable_snapshot() {
        for content in [
            PlanContent::Removed,
            PlanContent::FileUri("file:///opaque".into()),
            items(&[("cancelled", Cancelled)]),
            items(&[("unsafe\u{202e}", Pending)]),
            items(&[("line\nbreak", Pending)]),
            items(&[("step", Pending); 9]),
        ] {
            assert_eq!(convert(native(EXACT, content), EXACT, 3), PlanView::Clear);
        }
        let large = "é".repeat(128);
        assert_eq!(
            convert(native(EXACT, items(&[(large.as_str(), Pending); 5])), EXACT, 4),
            PlanView::Clear
        );
        assert_eq!(
            convert(native(EXACT, items(&[("valid", Pending)])), EXACT, 0),
            PlanView::Clear
        );
    }
}
