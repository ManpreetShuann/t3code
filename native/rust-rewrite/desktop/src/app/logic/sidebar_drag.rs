//! What dropping one thread row on another does, after `planSidebarThreadDrop`'s Pinned cases in
//! `Sidebar.logic.ts` for a project's list: a drop on a pinned row pins the thread (or moves it
//! within the pinned block), a pinned thread dropped on an unpinned row is unpinned. Settled,
//! snoozed and Active ordering are the original's sections, which this list does not have.

use std::collections::HashMap;

use super::pin_order::plan_pinned_reorder;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Member<'a> {
    pub(crate) id: &'a str,
    pub(crate) pinned: bool,
    pub(crate) key: Option<&'a str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Step {
    Pin { id: String, key: Option<String> },
    Unpin { id: String },
    Reorder { id: String, key: String },
}

impl Step {
    /// The `orchestration.dispatchCommand` payload.
    pub(crate) fn command(&self, command_id: &str) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::Pin { id, key } => {
                let mut command = json!({"type": "thread.pin", "commandId": command_id, "threadId": id});
                if let Some(key) = key {
                    command["orderKey"] = json!(key);
                }
                command
            }
            Self::Unpin { id } => json!({"type": "thread.unpin", "commandId": command_id, "threadId": id}),
            Self::Reorder { id, key } => json!({
                "type": "thread.pin.reorder", "commandId": command_id, "threadId": id, "orderKey": key,
            }),
        }
    }
}

/// The writes for dropping `active` on `target`, among one project's `rows` as listed (pinned first).
pub(crate) fn plan_drop(rows: &[Member<'_>], active: &str, target: &str) -> Vec<Step> {
    let (Some(from), Some(to)) = (
        rows.iter().find(|row| row.id == active),
        rows.iter().find(|row| row.id == target),
    ) else {
        return Vec::new();
    };
    if active == target {
        return Vec::new();
    }
    if !to.pinned {
        return if from.pinned {
            vec![Step::Unpin { id: active.to_owned() }]
        } else {
            Vec::new()
        };
    }
    let mut order: Vec<String> = rows
        .iter()
        .filter(|row| row.pinned && row.id != active)
        .map(|row| row.id.to_owned())
        .collect();
    let slot = order.iter().position(|id| id == target).unwrap_or(order.len());
    let unchanged = from.pinned && {
        let before: Vec<&str> = rows.iter().filter(|row| row.pinned).map(|row| row.id).collect();
        // Landing on the row's own slot (the target shifts by one when moving down).
        let down = before.iter().position(|id| *id == active) < before.iter().position(|id| *id == target);
        order.insert(if down { slot + 1 } else { slot }, active.to_owned());
        order.iter().map(String::as_str).eq(before.iter().copied())
    };
    if unchanged {
        return Vec::new();
    }
    if !from.pinned {
        order.insert(slot, active.to_owned());
    }
    let keys: HashMap<String, Option<String>> = rows
        .iter()
        .map(|row| (row.id.to_owned(), row.key.map(str::to_owned)))
        .collect();
    let writes = plan_pinned_reorder(&order, &keys, active, None);
    let mut steps: Vec<Step> = writes
        .into_iter()
        .map(|(id, key)| {
            if id == active && !from.pinned {
                Step::Pin { id, key: Some(key) }
            } else {
                Step::Reorder { id, key }
            }
        })
        .collect();
    if !from.pinned && !steps.iter().any(|step| matches!(step, Step::Pin { .. })) {
        steps.insert(0, Step::Pin { id: active.to_owned(), key: None });
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<Member<'static>> {
        vec![
            Member { id: "a", pinned: true, key: Some("c") },
            Member { id: "b", pinned: true, key: Some("m") },
            Member { id: "c", pinned: true, key: Some("t") },
            Member { id: "x", pinned: false, key: None },
            Member { id: "y", pinned: false, key: None },
        ]
    }

    fn key(step: &Step) -> &str {
        match step {
            Step::Reorder { key, .. } => key,
            Step::Pin { key, .. } => key.as_deref().unwrap(),
            Step::Unpin { .. } => panic!("no key"),
        }
    }

    #[test]
    fn moving_a_pin_down_lands_after_the_target() {
        let steps = plan_drop(&rows(), "a", "b");
        assert_eq!(steps.len(), 1);
        assert!(matches!(&steps[0], Step::Reorder { id, .. } if id == "a"));
        assert!(key(&steps[0]) > "m" && key(&steps[0]) < "t", "{steps:?}");
    }

    #[test]
    fn moving_a_pin_up_lands_before_the_target() {
        let steps = plan_drop(&rows(), "c", "b");
        assert!(key(&steps[0]) > "c" && key(&steps[0]) < "m", "{steps:?}");
    }

    #[test]
    fn dropping_a_pin_on_its_neighbor_in_place_or_on_itself_writes_nothing() {
        assert!(plan_drop(&rows(), "a", "a").is_empty());
        assert!(plan_drop(&rows(), "x", "y").is_empty());
        assert!(plan_drop(&rows(), "zzz", "a").is_empty());
    }

    #[test]
    fn an_unpinned_thread_dropped_on_a_pin_is_pinned_in_that_slot() {
        let steps = plan_drop(&rows(), "x", "b");
        assert_eq!(steps.len(), 1);
        assert!(matches!(&steps[0], Step::Pin { id, key: Some(_) } if id == "x"));
        assert!(key(&steps[0]) > "c" && key(&steps[0]) < "m", "{steps:?}");
    }

    #[test]
    fn a_pin_dropped_on_an_unpinned_row_is_unpinned() {
        assert_eq!(plan_drop(&rows(), "b", "y"), vec![Step::Unpin { id: "b".into() }]);
    }

    #[test]
    fn commands_carry_the_original_shapes() {
        use serde_json::json;
        assert_eq!(
            Step::Pin { id: "t".into(), key: Some("k".into()) }.command("c"),
            json!({"type": "thread.pin", "commandId": "c", "threadId": "t", "orderKey": "k"})
        );
        assert_eq!(
            Step::Pin { id: "t".into(), key: None }.command("c"),
            json!({"type": "thread.pin", "commandId": "c", "threadId": "t"})
        );
        assert_eq!(
            Step::Reorder { id: "t".into(), key: "k".into() }.command("c")["type"],
            "thread.pin.reorder"
        );
    }
}
