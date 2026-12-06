//! The 27 turn-item types a transcript holds.
//!
//! Ported from `OrchestrationV2TurnItem` (`packages/contracts/src/
//! orchestrationV2.ts` line 2014): 23 union members over 27 `type` strings, so
//! the plan's count of 23 is the member count rather than the type count.
//!
//! A turn item reaches the engine two ways and neither belongs to one slice.
//! ORCH-TURN's ingestor decodes `turn_item.updated` off a provider session and
//! commits it as a `turn-item.updated` event; ORCH-SUBS replays those events to
//! a subscriber. So the closed list lives here with the other four, generated
//! by the same `tools/orch-core-capture-catalog.mjs` run, rather than twice in
//! two slices that may not edit each other's files.
//!
//! As with a command, an event and an effect, the body stays the original's own
//! record: the fields are pass-through data whose schema lives in TypeScript,
//! and the engine reads a named field when it needs one. What this adds is the
//! closed set and the refusal of a `type` the contracts do not declare.

use std::sync::LazyLock;

use serde_json::{Map, Value};

use super::errors::{Decoded, Invalid};
use super::ids::{NodeId, RunId, ThreadId, TurnItemId};

const TURN_ITEM_CATALOG: &str = include_str!("turn-items.tsv");

/// One declared turn-item `type`, with the fields that come with it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TurnItemKind {
    tag: &'static str,
    columns: &'static str,
}

impl TurnItemKind {
    pub fn parse(tag: &str) -> Option<Self> {
        kinds().iter().find(|kind| kind.tag == tag).copied()
    }

    pub fn as_str(self) -> &'static str {
        self.tag
    }

    /// Every field but `type`, with `true` for an optional one.
    pub fn fields(self) -> impl Iterator<Item = (&'static str, bool)> {
        self.columns
            .split(',')
            .filter(|column| !column.is_empty())
            .filter_map(|column| {
                let (name, flag) = column.split_once(':')?;
                Some((name, flag == "opt"))
            })
    }

    fn optional(self, name: &str) -> Option<bool> {
        self.fields()
            .find(|(field, _)| *field == name)
            .map(|(_, optional)| optional)
    }
}

/// Every declared turn-item type, in the original's order.
pub fn kinds() -> &'static [TurnItemKind] {
    static KINDS: LazyLock<Vec<TurnItemKind>> = LazyLock::new(|| {
        TURN_ITEM_CATALOG
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let (tag, columns) = line.split_once('\t').unwrap_or((line, ""));
                TurnItemKind { tag, columns }
            })
            .collect()
    });
    &KINDS
}

/// One turn item: its kind, the ids the engine routes on, and the body.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TurnItem {
    pub kind: TurnItemKind,
    pub id: TurnItemId,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub node_id: NodeId,
    pub body: Map<String, Value>,
}

impl TurnItem {
    /// Strict: an unknown `type`, a field the member does not declare and a
    /// missing required field are each refused, the same three refusals the
    /// original's schema makes.
    pub fn decode(value: &Value) -> Decoded<Self> {
        let Some(object) = value.as_object() else {
            return Err(Invalid("a turn item is an object".to_owned()));
        };
        let tag = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| Invalid("a turn item has a string `type`".to_owned()))?;
        let kind = TurnItemKind::parse(tag)
            .ok_or_else(|| Invalid(format!("unknown orchestration turn item type `{tag}`")))?;
        for name in object.keys() {
            if name != "type" && kind.optional(name).is_none() {
                return Err(Invalid(format!("`{tag}` has no field `{name}`")));
            }
        }
        for (name, optional) in kind.fields() {
            if !optional && !object.contains_key(name) {
                return Err(Invalid(format!("`{tag}` is missing `{name}`")));
            }
        }
        let text = |name: &str| {
            object
                .get(name)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| Invalid(format!("`{tag}` wants a non-empty `{name}`")))
        };
        let item = Self {
            kind,
            id: TurnItemId::new(text("id")?),
            thread_id: ThreadId::new(text("threadId")?),
            run_id: RunId::new(text("runId")?),
            node_id: NodeId::new(text("nodeId")?),
            body: object.clone(),
        };
        Ok(item)
    }

    /// The item as the transcript carries it, which is what an event payload
    /// holds and what a subscriber receives.
    pub fn to_wire(&self) -> Value {
        Value::Object(self.body.clone())
    }
}
