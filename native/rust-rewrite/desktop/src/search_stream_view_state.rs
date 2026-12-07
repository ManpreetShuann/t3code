//! Bounded view state for the dedicated synthetic Find fixture only.
use serde::{Deserialize, Deserializer};

pub(crate) const MAX_HITS: usize = 256;
const MAX_SEQ: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Hit {
    pub(crate) entry_id: String,
    pub(crate) run_id: String,
    pub(crate) occurrence: usize,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Navigation {
    pub(crate) entry_id: String,
    pub(crate) run_id: String,
    pub(crate) count: usize,
    pub(crate) start_index: usize,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Snapshot {
    #[serde(default, deserialize_with = "non_null")]
    pub(crate) complete: Option<bool>,
    pub(crate) snapshot_sequence: u64,
    pub(crate) total_matches: usize,
    pub(crate) active_index: usize,
    #[serde(rename = "match", deserialize_with = "nullable_hit")]
    pub(crate) hit: Option<Hit>,
    #[serde(default, deserialize_with = "non_null")]
    pub(crate) navigation: Option<Vec<Navigation>>,
}
fn non_null<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
fn nullable_hit<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Hit>, D::Error> {
    Option::<Hit>::deserialize(d)
}
fn id_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
impl Snapshot {
    fn into_results(self) -> Option<Results> {
        let navigation = self.navigation?;
        if self.complete.is_some() || self.total_matches > MAX_HITS || navigation.len() > 2 {
            return None;
        }
        let mut hits: Vec<Hit> = Vec::new();
        for row in navigation {
            if !id_ok(&row.entry_id)
                || !id_ok(&row.run_id)
                || row.start_index != hits.len()
                || row.count == 0
                || row.count > MAX_HITS - hits.len()
                || hits.iter().any(|hit| hit.entry_id == row.entry_id)
            {
                return None;
            }
            hits.extend((0..row.count).map(|occurrence| Hit {
                entry_id: row.entry_id.clone(),
                run_id: row.run_id.clone(),
                occurrence,
            }));
        }
        if hits.len() != self.total_matches
            || (hits.is_empty() && self.active_index != 0)
            || (!hits.is_empty() && self.active_index >= hits.len())
            || hits.get(self.active_index) != self.hit.as_ref()
        {
            return None;
        }
        Some(Results {
            index: self.active_index,
            hits,
        })
    }
}
struct Results {
    index: usize,
    hits: Vec<Hit>,
}
#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    InvalidQuery,
    Pending {
        provisional: Option<(u64, Hit)>,
        final_candidate: Option<Results>,
    },
    Done(Results),
    Failed,
}
#[derive(Default)]
pub(crate) struct SearchState {
    generation: u64,
    stage: Stage,
}
impl SearchState {
    pub(crate) fn cancel(&mut self) -> Option<u64> {
        let cancelled = self.is_pending().then_some(self.generation);
        self.stage = Stage::Idle;
        cancelled
    }
    pub(crate) fn begin(&mut self, query: &str) -> (Option<u64>, Option<u64>) {
        let cancelled = self.cancel();
        if query.is_empty() {
            return (cancelled, None);
        }
        if crate::search_fixture_diagnostic::checked_query(query).is_err() {
            if !query.trim().is_empty() || query.chars().any(char::is_control) {
                self.stage = Stage::InvalidQuery;
            }
            return (cancelled, None);
        }
        let Some(next) = self.generation.checked_add(1) else {
            self.stage = Stage::Failed;
            return (cancelled, None);
        };
        self.generation = next;
        self.stage = Stage::Pending {
            provisional: None,
            final_candidate: None,
        };
        (cancelled, Some(next))
    }
    pub(crate) fn receive(&mut self, generation: u64, snapshot: Snapshot) -> bool {
        if generation != self.generation || snapshot.snapshot_sequence > MAX_SEQ {
            return false;
        }
        let Stage::Pending {
            provisional,
            final_candidate,
        } = &mut self.stage
        else {
            return false;
        };
        if final_candidate.is_some() {
            return false;
        }
        if snapshot.complete == Some(false) {
            if provisional.is_some()
                || snapshot.total_matches != 1
                || snapshot.active_index != 0
                || snapshot.navigation.is_some()
            {
                return false;
            }
            let Some(hit) = snapshot
                .hit
                .filter(|h| id_ok(&h.entry_id) && id_ok(&h.run_id) && h.occurrence < MAX_HITS)
            else {
                return false;
            };
            *provisional = Some((snapshot.snapshot_sequence, hit));
            return true;
        }
        if let Some((sequence, anchor)) = provisional.as_ref()
            && (*sequence != snapshot.snapshot_sequence || Some(anchor) != snapshot.hit.as_ref())
        {
            return false;
        }
        let Some(results) = snapshot.into_results() else {
            return false;
        };
        *final_candidate = Some(results);
        true
    }
    pub(crate) fn complete(&mut self, generation: u64, success: bool) -> bool {
        if generation != self.generation || !self.is_pending() {
            return false;
        }
        let stage = std::mem::replace(&mut self.stage, Stage::Failed);
        if let (
            true,
            Stage::Pending {
                final_candidate: Some(results),
                ..
            },
        ) = (success, stage)
        {
            self.stage = Stage::Done(results);
            return true;
        }
        false
    }
    pub(crate) fn current(&self) -> Option<&Hit> {
        match &self.stage {
            Stage::Pending {
                provisional: Some((_, hit)),
                ..
            } => Some(hit),
            Stage::Done(results) => results.hits.get(results.index),
            _ => None,
        }
    }
    pub(crate) fn is_pending(&self) -> bool {
        matches!(self.stage, Stage::Pending { .. })
    }
    pub(crate) fn can_step(&self) -> bool {
        matches!(&self.stage, Stage::Done(r) if r.hits.len() > 1)
    }
    pub(crate) fn step(&mut self, backwards: bool) -> bool {
        if !self.can_step() {
            return false;
        }
        let Stage::Done(results) = &mut self.stage else {
            return false;
        };
        results.index = if backwards {
            results
                .index
                .checked_sub(1)
                .unwrap_or(results.hits.len() - 1)
        } else {
            (results.index + 1) % results.hits.len()
        };
        true
    }
    pub(crate) fn label(&self) -> String {
        match &self.stage {
            Stage::Idle => "".into(),
            Stage::InvalidQuery => "Use one line, up to 200 characters.".into(),
            Stage::Pending {
                provisional: Some(_),
                ..
            } => "Match found; counting…".into(),
            Stage::Pending { .. } => "Searching…".into(),
            Stage::Failed => "Search unavailable.".into(),
            Stage::Done(r) if r.hits.is_empty() => "0/0".into(),
            Stage::Done(r) => format!("{}/{}", r.index + 1, r.hits.len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn provisional(sequence: u64) -> Value {
        json!({"complete":false,"snapshotSequence":sequence,"totalMatches":1,"activeIndex":0,
            "match":{"entryId":"b","runId":"r","occurrence":1}})
    }
    fn final_chunk(sequence: u64) -> Value {
        json!({"snapshotSequence":sequence,"totalMatches":3,"activeIndex":2,
        "match":{"entryId":"b","runId":"r","occurrence":1},"navigation":[
            {"entryId":"a","runId":"r","startIndex":0,"count":1},
            {"entryId":"b","runId":"r","startIndex":1,"count":2}
        ]})
    }
    fn snap(value: Value) -> Snapshot {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn count_fences_sequence_and_navigation_until_successful_exit() {
        let mut s = SearchState::default();
        let generation = s.begin("résumé").1.unwrap();
        assert_eq!(s.label(), "Searching…");
        assert!(s.receive(generation, snap(provisional(7))));
        assert_eq!(s.current().unwrap().occurrence, 1);
        assert_eq!(s.label(), "Match found; counting…");
        assert!(!s.can_step());
        assert!(!s.receive(generation, snap(provisional(7))));
        assert!(!s.receive(generation, snap(final_chunk(8))));
        let mut bad = final_chunk(7);
        bad["navigation"][1]["startIndex"] = json!(0);
        assert!(!s.receive(generation, snap(bad)));
        assert!(s.receive(generation, snap(final_chunk(7))));
        assert!(!s.step(false));
        assert!(s.complete(generation, true));
        assert_eq!(s.label(), "3/3");
        assert!(s.step(false));
        assert_eq!(s.label(), "1/3");
        assert_eq!(s.current().unwrap().entry_id, "a");
        assert!(s.step(true));
        assert_eq!(s.label(), "3/3");
    }

    #[test]
    fn replacement_interrupt_and_final_empty_are_distinct() {
        let mut s = SearchState::default();
        let old = s.begin("résumé").1.unwrap();
        assert!(s.receive(old, snap(provisional(7))));
        let (cancelled, next) = s.begin("nothing");
        let next = next.unwrap();
        assert_eq!(cancelled, Some(old));
        assert!(s.current().is_none());
        assert!(!s.receive(old, snap(final_chunk(7))));
        assert!(!s.complete(old, true));
        assert!(s.receive(next, snap(final_chunk(7))));
        assert!(!s.complete(next, false));
        assert_eq!(s.label(), "Search unavailable.");
        assert!(s.current().is_none());
        let empty = s.begin("nothing").1.unwrap();
        assert!(s.receive(empty, snap(json!({"snapshotSequence":7,"totalMatches":0,"activeIndex":0,"match":null,"navigation":[]}))));
        assert!(s.complete(empty, true));
        assert_eq!(s.label(), "0/0");
        let pending = s.begin("another").1.unwrap();
        assert_eq!(s.begin(&"🦀".repeat(101)), (Some(pending), None));
        assert!(s.label().contains("200"));
        assert!(!s.receive(pending, snap(provisional(7))));
        assert_eq!(s.begin(" "), (None, None));
        assert_eq!(s.label(), "");
    }
}
