//! View-state fences for the app-owned thread pin list (not drag reordering).
use std::collections::HashSet;

use crate::{
    project_data::{Receipt, Snapshot, Thread},
    thread::{ThreadPinCommand, ThreadPinSnapshot},
};

const STALE: &str = "Pin status is out of date. Reload saved pins.";
const UNCONFIRMED: &str = "The pin change was not confirmed. Reload saved pins.";

#[derive(Default)]
pub(super) struct ThreadPinsView {
    catalog_sequence: u64,
    highest_sequence: u64,
    generation: u64,
    active: Option<Pending>,
    confirmed: Option<ThreadPinSnapshot>,
    error: Option<&'static str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Pending {
    Read(PinRead),
    Mutation(PinMutation),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PinRead {
    generation: u64,
    catalog_sequence: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PinAction {
    pub(super) thread_id: String,
    project_id: String,
    catalog_sequence: u64,
    observed_pin_sequence: u64,
    change: Change,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MoveDirection {
    Up,
    Down,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Change {
    Set(bool),
    Move {
        direction: MoveDirection,
        neighbor: String,
        expected_order: Vec<String>,
    },
}

impl PinAction {
    pub(super) fn label(&self) -> &'static str {
        match &self.change {
            Change::Set(true) => "Pin thread",
            Change::Set(false) => "Unpin thread",
            Change::Move {
                direction: MoveDirection::Up,
                ..
            } => "Move up",
            Change::Move {
                direction: MoveDirection::Down,
                ..
            } => "Move down",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PinMutation {
    generation: u64,
    command_id: String,
    action: PinAction,
}

impl PinMutation {
    pub(super) fn command(&self) -> ThreadPinCommand {
        match &self.action.change {
            Change::Set(true) => ThreadPinCommand::Pin {
                command_id: self.command_id.clone(),
                thread_id: self.action.thread_id.clone(),
                order_key: None,
            },
            Change::Set(false) => ThreadPinCommand::Unpin {
                command_id: self.command_id.clone(),
                thread_id: self.action.thread_id.clone(),
            },
            Change::Move { neighbor, .. } => ThreadPinCommand::Move {
                command_id: self.command_id.clone(),
                project_id: self.action.project_id.clone(),
                thread_id: self.action.thread_id.clone(),
                neighbor_thread_id: neighbor.clone(),
                expected_sequence: self.action.observed_pin_sequence,
            },
        }
    }
}

impl ThreadPinsView {
    fn next_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    pub(super) fn busy(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn error(&self) -> Option<&'static str> {
        self.error
    }

    pub(super) fn clear(&mut self) {
        self.next_generation();
        self.active = None;
        self.confirmed = None;
        self.error = None;
    }

    pub(super) fn catalog_changed(&mut self, sequence: u64) {
        if self.catalog_sequence == sequence {
            return;
        }
        if sequence < self.catalog_sequence
            || self
                .confirmed
                .as_ref()
                .is_some_and(|pins| pins.sequence < sequence)
        {
            self.clear();
            self.error = Some(STALE);
        } else {
            self.next_generation();
            self.active = None;
        }
        self.catalog_sequence = sequence;
        self.highest_sequence = self.highest_sequence.max(sequence);
    }

    pub(super) fn begin_read(&mut self, catalog_sequence: u64) -> Option<PinRead> {
        if self.busy() || catalog_sequence != self.catalog_sequence {
            return None;
        }
        let read = PinRead {
            generation: self.next_generation(),
            catalog_sequence,
        };
        self.active = Some(Pending::Read(read.clone()));
        self.error = None;
        Some(read)
    }

    fn install(
        &mut self,
        catalog: &Snapshot,
        result: Result<ThreadPinSnapshot, &'static str>,
    ) -> bool {
        match result {
            Ok(pins)
                if pins.sequence >= self.highest_sequence && pins_match_catalog(catalog, &pins) =>
            {
                self.highest_sequence = pins.sequence;
                self.confirmed = Some(pins);
                true
            }
            result => {
                self.confirmed = None;
                self.error = Some(result.err().unwrap_or(STALE));
                false
            }
        }
    }

    pub(super) fn finish_read(
        &mut self,
        request: &PinRead,
        catalog: &Snapshot,
        result: Result<ThreadPinSnapshot, &'static str>,
    ) -> bool {
        if self.active.as_ref() != Some(&Pending::Read(request.clone()))
            || self.generation != request.generation
            || self.catalog_sequence != catalog.sequence
            || request.catalog_sequence != catalog.sequence
        {
            return false;
        }
        self.active = None;
        self.install(catalog, result);
        true
    }

    fn checked_snapshot(&self, catalog: &Snapshot) -> Option<&ThreadPinSnapshot> {
        self.confirmed.as_ref().filter(|pins| {
            self.catalog_sequence == catalog.sequence
                && pins.sequence >= self.highest_sequence
                && pins_match_catalog(catalog, pins)
        })
    }

    /// Unknown is distinct from a verified absence. Never offer an action
    /// based on a stale or missing response.
    pub(super) fn is_pinned(&self, catalog: &Snapshot, thread_id: &str) -> Option<bool> {
        if !catalog.threads.iter().any(|thread| thread.id == thread_id) {
            return None;
        }
        self.checked_snapshot(catalog)
            .map(|pins| pins.pins.iter().any(|row| row.thread_id == thread_id))
    }

    pub(super) fn action(&self, catalog: &Snapshot, thread: &Thread) -> Option<PinAction> {
        if self.busy()
            || thread.archived_sequence.is_some()
            || !catalog.threads.iter().any(|known| known == thread)
        {
            return None;
        }
        let confirmed = self.checked_snapshot(catalog)?;
        Some(PinAction {
            thread_id: thread.id.clone(),
            project_id: thread.project_id.clone(),
            catalog_sequence: catalog.sequence,
            observed_pin_sequence: confirmed.sequence,
            change: Change::Set(!confirmed.pins.iter().any(|row| row.thread_id == thread.id)),
        })
    }

    /// Only one proved adjacent active sibling in the exact same project can
    /// move. The full expected resulting order is local readback evidence.
    pub(super) fn move_action(
        &self,
        catalog: &Snapshot,
        thread: &Thread,
        direction: MoveDirection,
    ) -> Option<PinAction> {
        let mut action = self.action(catalog, thread)?;
        if action.observed_pin_sequence != catalog.sequence {
            return None;
        }
        let groups = self.groups(catalog, &thread.project_id);
        let mut expected_order: Vec<_> = groups.active.iter().map(|row| row.id.clone()).collect();
        let index = expected_order.iter().position(|id| id == &thread.id)?;
        let adjacent = match direction {
            MoveDirection::Up => index.checked_sub(1)?,
            MoveDirection::Down => index.checked_add(1)?,
        };
        let neighbor = expected_order.get(adjacent)?.clone();
        expected_order.swap(index, adjacent);
        action.change = Change::Move {
            direction,
            neighbor,
            expected_order,
        };
        Some(action)
    }

    pub(super) fn begin_mutation(
        &mut self,
        catalog: &Snapshot,
        expected: &PinAction,
        command_id: String,
    ) -> Option<PinMutation> {
        let selected = catalog.threads.iter().find(|thread| {
            thread.id == expected.thread_id && thread.project_id == expected.project_id
        })?;
        let action = match &expected.change {
            Change::Set(_) => self.action(catalog, selected),
            Change::Move { direction, .. } => self.move_action(catalog, selected, *direction),
        };
        if action.as_ref() != Some(expected) {
            return None;
        }
        let mutation = PinMutation {
            generation: self.next_generation(),
            command_id,
            action: expected.clone(),
        };
        self.active = Some(Pending::Mutation(mutation.clone()));
        self.error = None;
        Some(mutation)
    }

    /// Reconcile against a freshly validated catalog without calling
    /// catalog_changed first. The refreshed pin list must be of the exact
    /// same sequence; mixing snapshots across concurrent changes is unsafe.
    pub(super) fn finish_mutation(
        &mut self,
        request: &PinMutation,
        catalog: &Snapshot,
        outcome: Result<Receipt, &'static str>,
        read: Result<ThreadPinSnapshot, &'static str>,
    ) -> bool {
        if self.active.as_ref() != Some(&Pending::Mutation(request.clone()))
            || self.generation != request.generation
            || self.catalog_sequence != request.action.catalog_sequence
            || catalog.sequence < self.catalog_sequence
        {
            return false;
        }
        self.active = None;
        self.catalog_sequence = catalog.sequence;
        self.highest_sequence = self.highest_sequence.max(catalog.sequence);
        let read = read.and_then(|pins| {
            (pins.sequence == catalog.sequence)
                .then_some(pins)
                .ok_or(STALE)
        });
        if let Change::Move { expected_order, .. } = &request.action.change {
            match outcome {
                Ok(receipt) => {
                    self.highest_sequence = self.highest_sequence.max(receipt.sequence);
                    let exact = request.action.observed_pin_sequence.checked_add(1)
                        == Some(receipt.sequence)
                        && catalog.sequence == receipt.sequence
                        && read.as_ref().is_ok_and(|pins| {
                            ordered_pins(catalog, pins, &request.action.project_id)
                                .active
                                .iter()
                                .map(|row| row.id.as_str())
                                .eq(expected_order.iter().map(String::as_str))
                        });
                    if !exact || !self.install(catalog, read) {
                        self.confirmed = None;
                        self.error = Some(UNCONFIRMED);
                    }
                }
                Err(error) => {
                    self.confirmed = None;
                    self.error = Some(error);
                }
            }
            return true;
        }
        let Change::Set(should_pin) = &request.action.change else {
            unreachable!("move reconciliation returned")
        };
        match outcome {
            Ok(receipt)
                if receipt.sequence > request.action.observed_pin_sequence
                    && catalog.sequence >= receipt.sequence =>
            {
                if self.install(catalog, read)
                    && self.is_pinned(catalog, &request.action.thread_id) != Some(*should_pin)
                {
                    self.error = Some(UNCONFIRMED);
                }
            }
            Ok(receipt) => {
                self.highest_sequence = self.highest_sequence.max(receipt.sequence);
                self.confirmed = None;
                self.error = Some(UNCONFIRMED);
            }
            Err(error) => {
                // A read can reveal actual state when the receipt was lost,
                // but never substitute a successful write acknowledgment.
                self.install(catalog, read);
                self.error = Some(error);
            }
        }
        true
    }

    pub(super) fn groups<'a>(&self, catalog: &'a Snapshot, project_id: &str) -> PinnedGroups<'a> {
        self.checked_snapshot(catalog)
            .map_or_else(PinnedGroups::default, |pins| {
                ordered_pins(catalog, pins, project_id)
            })
    }
}

#[derive(Default)]
pub(super) struct PinnedGroups<'a> {
    pub(super) active: Vec<&'a Thread>,
    pub(super) archived: Vec<&'a Thread>,
}

fn pins_match_catalog(catalog: &Snapshot, pins: &ThreadPinSnapshot) -> bool {
    if pins.sequence < catalog.sequence {
        return false;
    }
    let mut seen = HashSet::with_capacity(pins.pins.len());
    pins.pins.iter().all(|pin| {
        seen.insert(pin.thread_id.as_str())
            && catalog.threads.iter().any(|thread| {
                thread.id == pin.thread_id && thread.archived_sequence.is_some() == pin.archived
            })
    })
}

/// Prefer explicit ordering keys. The server's validated snapshot order is
/// the deterministic fallback and tie-breaker (receipt order, not wall time).
/// No missing/unknown pins are fabricated or moved into the active group.
pub(super) fn ordered_pins<'a>(
    catalog: &'a Snapshot,
    pins: &ThreadPinSnapshot,
    project_id: &str,
) -> PinnedGroups<'a> {
    let mut groups = PinnedGroups::default();
    if !pins_match_catalog(catalog, pins) {
        return groups;
    }
    let mut ranked: Vec<_> = pins.pins.iter().enumerate().collect();
    ranked.sort_by(|(left_index, left), (right_index, right)| {
        left.order_key
            .is_none()
            .cmp(&right.order_key.is_none())
            .then_with(|| left.order_key.cmp(&right.order_key))
            .then_with(|| left_index.cmp(right_index))
    });
    for (_, pin) in ranked {
        if let Some(thread) = catalog
            .threads
            .iter()
            .find(|thread| thread.id == pin.thread_id && thread.project_id == project_id)
        {
            if pin.archived {
                groups.archived.push(thread);
            } else {
                groups.active.push(thread);
            }
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::ThreadPinRow;

    fn catalog(sequence: u64) -> Snapshot {
        Snapshot {
            sequence,
            projects: vec![],
            threads: [
                ("b", None),
                ("x", Some(2)),
                ("a", None),
                ("c", None),
                ("d", None),
                ("z", None),
            ]
            .into_iter()
            .map(|(id, archived_sequence)| Thread {
                id: id.into(),
                project_id: if id == "z" { "other" } else { "project" }.into(),
                title: "Same title".into(),
                archived_sequence,
            })
            .collect(),
        }
    }

    fn saved(sequence: u64, rows: &[(&str, Option<&str>, bool)]) -> ThreadPinSnapshot {
        ThreadPinSnapshot {
            sequence,
            pins: rows
                .iter()
                .map(|(thread, rank, archived)| ThreadPinRow {
                    thread_id: (*thread).into(),
                    pinned_at: "2026-12-06T00:00:00Z".into(),
                    order_key: rank.map(str::to_owned),
                    archived: *archived,
                })
                .collect(),
        }
    }

    #[test]
    fn groups_keep_explicit_keys_archive_split_and_known_project() {
        let catalog = catalog(10);
        let pins = saved(
            11,
            &[
                ("b", None, false),
                ("c", None, false),
                ("a", Some("a"), false),
                ("d", Some("B"), false),
                ("x", Some("a"), true),
                ("z", None, false),
            ],
        );
        let group = ordered_pins(&catalog, &pins, "project");
        assert_eq!(
            group
                .active
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            vec!["d", "a", "b", "c"],
        );
        assert_eq!(
            group
                .archived
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            vec!["x"],
        );
        assert!(
            ordered_pins(&catalog, &saved(11, &[("x", None, false)]), "project")
                .active
                .is_empty()
        );
    }

    #[test]
    fn move_uses_a_confirmed_active_adjacent_sibling_and_exact_swap_readback() {
        let initial = catalog(10);
        let mut view = ThreadPinsView::default();
        view.catalog_changed(10);
        let rows = [
            ("a", Some("a"), false),
            ("z", Some("b"), false), // another project, not a neighbor
            ("b", Some("c"), false),
            ("c", Some("d"), false),
            ("x", Some("e"), true),
        ];
        let read = view.begin_read(10).unwrap();
        assert!(view.finish_read(&read, &initial, Ok(saved(10, &rows))));
        let b = &initial.threads[0];
        let x = &initial.threads[1];
        let a = &initial.threads[2];
        let c = &initial.threads[3];
        assert!(view.move_action(&initial, a, MoveDirection::Up).is_none());
        assert!(view.move_action(&initial, c, MoveDirection::Down).is_none());
        assert!(view.move_action(&initial, x, MoveDirection::Down).is_none());
        let move_up = view.move_action(&initial, b, MoveDirection::Up).unwrap();
        let attempt = view
            .begin_mutation(&initial, &move_up, "move".into())
            .unwrap();
        assert_eq!(
            attempt.command(),
            ThreadPinCommand::Move {
                command_id: "move".into(),
                project_id: "project".into(),
                thread_id: "b".into(),
                neighbor_thread_id: "a".into(),
                expected_sequence: 10,
            }
        );
        assert_eq!(view.groups(&initial, "project").active, [a, b, c]);
        assert!(view.move_action(&initial, b, MoveDirection::Down).is_none());
        let fresh = catalog(11);
        assert!(view.finish_mutation(
            &attempt,
            &fresh,
            Ok(Receipt { sequence: 11 }),
            Ok(saved(
                11,
                &[
                    ("b", Some("a"), false),
                    ("z", Some("b"), false),
                    ("a", Some("c"), false),
                    ("c", Some("d"), false),
                    ("x", Some("e"), true),
                ]
            ))
        ));
        let group = view.groups(&fresh, "project");
        assert_eq!(
            group
                .active
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["b", "a", "c"]
        );
        assert!(
            view.begin_mutation(&fresh, &move_up, "stale".into())
                .is_none()
        );
        assert!(view.error().is_none());
    }

    #[test]
    fn move_neither_guesses_a_stale_sequence_nor_accepts_unswapped_readback() {
        let initial = catalog(10);
        let fresh = catalog(11);
        let b = &initial.threads[0];
        let mut view = ThreadPinsView::default();
        view.catalog_changed(10);
        let rows = [("a", None, false), ("b", None, false)];
        let read = view.begin_read(10).unwrap();
        assert!(view.finish_read(&read, &initial, Ok(saved(11, &rows))));
        assert!(view.move_action(&initial, b, MoveDirection::Up).is_none());
        let read = view.begin_read(11);
        assert!(read.is_none());
        view.catalog_changed(11);
        let action = view.move_action(&fresh, b, MoveDirection::Up).unwrap();
        let attempt = view.begin_mutation(&fresh, &action, "move".into()).unwrap();
        let after = catalog(12);
        assert!(view.finish_mutation(
            &attempt,
            &after,
            Ok(Receipt { sequence: 12 }),
            Ok(saved(12, &rows)),
        ));
        assert_eq!(view.error(), Some(UNCONFIRMED));
        assert!(view.groups(&after, "project").active.is_empty());
        assert!(view.move_action(&after, b, MoveDirection::Up).is_none());
    }

    #[test]
    fn active_only_actions_require_confirmed_snapshot_and_exact_receipt_reload() {
        let initial = catalog(10);
        let mut view = ThreadPinsView::default();
        view.catalog_changed(initial.sequence);
        assert!(view.action(&initial, &initial.threads[0]).is_none());
        let read = view.begin_read(initial.sequence).unwrap();
        assert!(view.finish_read(&read, &initial, Ok(saved(11, &[("x", None, true)]))));
        assert!(view.action(&initial, &initial.threads[1]).is_none());
        assert_eq!(view.is_pinned(&initial, "x"), Some(true)); // archive is retained
        let action = view.action(&initial, &initial.threads[0]).unwrap();
        assert_eq!(action.label(), "Pin thread");
        let write = view
            .begin_mutation(&initial, &action, "command".into())
            .unwrap();
        assert!(
            view.begin_mutation(&initial, &action, "duplicate".into())
                .is_none()
        );
        assert!(matches!(
            write.command(),
            ThreadPinCommand::Pin {
                order_key: None,
                ..
            }
        ));
        let refreshed = catalog(12);
        assert!(view.finish_mutation(
            &write,
            &refreshed,
            Ok(Receipt { sequence: 12 }),
            Ok(saved(12, &[("b", None, false), ("x", None, true)])),
        ));
        assert_eq!(
            view.action(&refreshed, &refreshed.threads[0])
                .unwrap()
                .label(),
            "Unpin thread"
        );
        assert!(
            view.begin_mutation(&refreshed, &action, "stale".into())
                .is_none()
        );
    }

    #[test]
    fn mutation_reconciliation_rejects_different_fresh_catalog_and_pin_sequences() {
        let initial = catalog(10);
        let fresh = catalog(11);
        let mut view = ThreadPinsView::default();
        view.catalog_changed(10);
        let read = view.begin_read(10).unwrap();
        assert!(view.finish_read(&read, &initial, Ok(saved(10, &[]))));
        let action = view.action(&initial, &initial.threads[0]).unwrap();
        let attempt = view
            .begin_mutation(&initial, &action, "cmd".into())
            .unwrap();
        assert!(view.finish_mutation(
            &attempt,
            &fresh,
            Ok(Receipt { sequence: 11 }),
            Ok(saved(12, &[("b", None, false)])),
        ));
        view.catalog_changed(11); // installing that already-accepted catalog must not reset status
        assert_eq!(view.is_pinned(&fresh, "b"), None);
        assert_eq!(view.error(), Some(STALE));
    }

    #[test]
    fn stale_or_failed_reads_erase_known_state_without_issuing_retries() {
        let current = catalog(10);
        let newer = catalog(12);
        let mut view = ThreadPinsView::default();
        view.catalog_changed(10);
        let baseline = view.begin_read(10).unwrap();
        assert!(view.finish_read(&baseline, &current, Ok(saved(10, &[("b", None, false)]))));
        assert_eq!(view.is_pinned(&current, "b"), Some(true));
        let old = view.begin_read(10).unwrap();
        view.catalog_changed(12);
        assert!(!view.finish_read(&old, &newer, Ok(saved(12, &[]))));
        assert_eq!(view.is_pinned(&newer, "b"), None);
        let bad = view.begin_read(12).unwrap();
        assert!(view.finish_read(&bad, &newer, Ok(saved(11, &[]))));
        assert_eq!(view.error(), Some(STALE));
        assert_eq!(view.is_pinned(&newer, "b"), None);
        let reopening = view.begin_read(12).unwrap();
        view.clear();
        assert!(!view.finish_read(&reopening, &newer, Ok(saved(12, &[]))));
        assert!(view.groups(&newer, "project").active.is_empty());
    }
}
