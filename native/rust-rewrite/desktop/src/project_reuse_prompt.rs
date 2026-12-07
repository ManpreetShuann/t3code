//! Keyboard recall for already loaded, committed synthetic user prompts.
//! This cursor changes only the editor draft; it cannot load or submit a turn.

use std::collections::HashSet;

use uuid::{Uuid, Variant, Version};

use crate::project_chat_data::{ChatTurn, MAX_ORDINAL, validate_text};

use super::MAX_SHOWN_TURNS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Older,
    Newer,
}

#[derive(Default)]
pub(super) struct PromptHistory {
    recalled: Option<Recalled>,
}

struct Recalled {
    thread_id: String,
    epoch: u64,
    command_id: String,
    ordinal: u64,
    text: String,
}

impl PromptHistory {
    /// Return a replacement only for an empty editor or a currently recalled
    /// exact row. In particular, a stale row is never reidentified by equal
    /// text. The editor owns the key, focus, visual edge, and IME gates.
    pub(super) fn step(
        &mut self,
        thread_id: &str,
        epoch: u64,
        turns: &[ChatTurn],
        current_draft: &str,
        direction: Direction,
    ) -> Option<String> {
        if !valid_id(thread_id) {
            self.recalled = None;
            return None;
        }
        let Some(entries) = entries(turns) else {
            self.recalled = None;
            return None;
        };
        let active = self.recalled.as_ref().and_then(|recalled| {
            if recalled.thread_id != thread_id
                || recalled.epoch != epoch
                || recalled.text != current_draft
            {
                return None;
            }
            entries.iter().position(|entry| {
                entry.ordinal == recalled.ordinal
                    && entry.command_id == recalled.command_id
                    && entry.text == recalled.text
            })
        });

        let next = match (direction, active) {
            (Direction::Older, Some(index)) => entries.get(index.checked_sub(1)?)?,
            (Direction::Newer, Some(index)) => {
                let Some(entry) = entries.get(index + 1) else {
                    self.recalled = None;
                    return Some(String::new());
                };
                entry
            }
            (Direction::Older, None) if current_draft.is_empty() => {
                self.recalled = None;
                entries.last()?
            }
            _ => {
                self.recalled = None;
                return None;
            }
        };
        self.recalled = Some(Recalled {
            thread_id: thread_id.to_owned(),
            epoch,
            ordinal: next.ordinal,
            command_id: next.command_id.clone(),
            text: next.text.clone(),
        });
        Some(next.text.clone())
    }
}

fn entries(turns: &[ChatTurn]) -> Option<Vec<&ChatTurn>> {
    if turns.len() > MAX_SHOWN_TURNS {
        return None;
    }
    let mut commands = HashSet::with_capacity(turns.len());
    let mut previous_ordinal = 0;
    let mut entries: Vec<&ChatTurn> = Vec::with_capacity(turns.len());

    for turn in turns {
        if turn.ordinal <= previous_ordinal
            || turn.ordinal > MAX_ORDINAL
            || !valid_id(&turn.command_id)
            || !commands.insert(turn.command_id.as_str())
            || validate_text(&turn.text).is_err()
        {
            return None;
        }
        previous_ordinal = turn.ordinal;
        if let Some(last) = entries.last_mut()
            && last.text == turn.text
        {
            // Consecutive identical prompts represent the newest occurrence.
            *last = turn;
        } else {
            entries.push(turn);
        }
    }

    Some(entries)
}

fn valid_id(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

#[cfg(test)]
#[path = "project_reuse_prompt/tests.rs"]
mod tests;
