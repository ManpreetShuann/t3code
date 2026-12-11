//! Which checkpoint a user message can rewind the thread to.
//!
//! Ports session-logic.ts `deriveRevertTurnCountByUserMessageId`, keyed by
//! checkpoint instead of turn count since the rollback command names a
//! scope and checkpoint: rewinding to a message restores the state at the end
//! of the run before it, or the thread's starting checkpoint for the first run.

use std::collections::HashMap;

use serde_json::Value;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Target {
    pub(crate) scope_id: String,
    pub(crate) checkpoint_id: String,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn target_of(checkpoint: &Value) -> Option<Target> {
    Some(Target {
        scope_id: text(checkpoint, "scopeId")?,
        checkpoint_id: text(checkpoint, "id")?,
    })
}

/// Item ids of user messages mapped to the checkpoint that undoes them.
pub(crate) fn targets(
    items: &[&Value],
    checkpoints: &[&Value],
    unsettled_run: Option<&str>,
) -> HashMap<String, Target> {
    let rewindable = |checkpoint: &&&Value| text(checkpoint, "status").as_deref() != Some("stale");
    let by_run: HashMap<String, Target> = checkpoints
        .iter()
        .filter(rewindable)
        .filter_map(|checkpoint| Some((text(checkpoint, "runId")?, target_of(checkpoint)?)))
        .collect();
    let start = checkpoints
        .iter()
        .filter(rewindable)
        .filter(|checkpoint| {
            checkpoint.get("runId").is_none_or(Value::is_null)
                && checkpoint.get("ordinalWithinScope").and_then(Value::as_u64) == Some(0)
        })
        .find_map(|checkpoint| target_of(checkpoint));
    let mut target_by_run: HashMap<String, Option<Target>> = HashMap::new();
    let mut previous: Option<String> = None;
    let mut out = HashMap::new();
    for item in items {
        let Some(run) = text(item, "runId") else {
            continue;
        };
        if !target_by_run.contains_key(&run) {
            let target = match &previous {
                None => start.clone(),
                Some(previous) => by_run.get(previous).cloned(),
            };
            target_by_run.insert(run.clone(), target);
            previous = Some(run.clone());
        }
        if text(item, "type").as_deref() != Some("user_message") || unsettled_run == Some(run.as_str()) {
            continue;
        }
        if let Some(intent) = text(item, "inputIntent")
            && !matches!(intent.as_str(), "turn_start" | "queued_turn")
        {
            continue;
        }
        if let (Some(id), Some(Some(target))) = (text(item, "id"), target_by_run.get(&run)) {
            out.insert(id, target.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn refs(values: &[Value]) -> Vec<&Value> {
        values.iter().collect()
    }

    #[test]
    fn a_message_rewinds_to_the_end_of_the_run_before_it() {
        let items = [
            json!({"id": "u1", "type": "user_message", "runId": "r1", "inputIntent": "turn_start"}),
            json!({"id": "a1", "type": "assistant_message", "runId": "r1"}),
            json!({"id": "u2", "type": "user_message", "runId": "r2", "inputIntent": "turn_start"}),
            json!({"id": "u3", "type": "user_message", "runId": "r3", "inputIntent": "queued_turn"}),
        ];
        let checkpoints = [
            json!({"id": "c0", "scopeId": "s", "runId": null, "ordinalWithinScope": 0, "status": "ready"}),
            json!({"id": "c1", "scopeId": "s", "runId": "r1", "ordinalWithinScope": 1, "status": "ready"}),
            json!({"id": "c2", "scopeId": "s", "runId": "r2", "ordinalWithinScope": 2, "status": "missing"}),
        ];
        let found = targets(&refs(&items), &refs(&checkpoints), None);
        assert_eq!(found["u1"].checkpoint_id, "c0");
        assert_eq!(found["u2"].checkpoint_id, "c1");
        assert_eq!(found["u3"].checkpoint_id, "c2");
    }

    #[test]
    fn stale_checkpoints_the_unsettled_run_and_other_intents_offer_no_rewind() {
        let items = [
            json!({"id": "u1", "type": "user_message", "runId": "r1", "inputIntent": "turn_start"}),
            json!({"id": "u2", "type": "user_message", "runId": "r2", "inputIntent": "turn_start"}),
            json!({"id": "n", "type": "user_message", "runId": "r2", "inputIntent": "steer"}),
        ];
        let checkpoints = [
            json!({"id": "c1", "scopeId": "s", "runId": "r1", "ordinalWithinScope": 1, "status": "stale"}),
        ];
        let found = targets(&refs(&items), &refs(&checkpoints), Some("r2"));
        assert!(found.is_empty());
    }
}
