//! Which sidebar section a thread belongs to and how each section orders, from
//! `packages/client-runtime/src/state/threadList.ts` and `threadSort.ts` (the list without the
//! working shelf or thread groups). Ties use plain id order; the original's `localeCompare` for
//! active threads agrees for lowercase ids. A thread only ever has one environment here, so the
//! multi-environment tiebreak (id, then environment id) is the id alone.

use serde_json::Value;

use super::{pin_order::active_order_key_at, snooze::parse_iso};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Section {
    Pinned,
    Active,
    Snoozed,
    Settled,
}

/// `resolveThreadListSection` without the working shelf.
pub(crate) fn section(snoozed: bool, settled: bool, pinned: bool) -> Section {
    if snoozed {
        Section::Snoozed
    } else if settled {
        Section::Settled
    } else if pinned {
        Section::Pinned
    } else {
        Section::Active
    }
}

fn text<'a>(thread: &'a Value, key: &str) -> Option<&'a str> {
    thread.get(key).and_then(Value::as_str)
}

fn ms(value: Option<&str>) -> Option<i64> {
    value.and_then(parse_iso)
}

fn id(thread: &Value) -> &str {
    text(thread, "id").unwrap_or_default()
}

/// `activeThreadSortKey`: the arranged key, else an implied one from the newer of creation and
/// the last unsettle, newest first.
fn active_key(thread: &Value) -> String {
    if let Some(key) = text(thread, "activeOrderKey") {
        return key.to_owned();
    }
    let anchor = ms(text(thread, "createdAt")).unwrap_or(0).max(ms(text(thread, "unsettledAt")).unwrap_or(0));
    active_order_key_at(anchor)
}

pub(crate) fn sort_active<'a>(threads: &mut [&'a Value]) {
    threads.sort_by(|a, b| active_key(a).cmp(&active_key(b)).then_with(|| id(a).cmp(id(b))));
}

/// `resolveThreadActivityTimestamp`: the latest of the user's last message and the run times,
/// else `updatedAt`.
fn activity(thread: &Value) -> Option<i64> {
    let run = thread.get("latestRun");
    let run_time = |key: &str| ms(run.and_then(|run| text(run, key)));
    [ms(text(thread, "latestUserMessageAt")), run_time("requestedAt"), run_time("startedAt"), run_time("completedAt")]
        .into_iter()
        .flatten()
        .max()
        .or_else(|| ms(text(thread, "updatedAt")))
}

/// `sortSettledThreads`: newest settle (or activity) first.
pub(crate) fn sort_settled<'a>(threads: &mut [&'a Value]) {
    let stamp = |thread: &Value| ms(text(thread, "settledAt")).or_else(|| activity(thread)).unwrap_or(0);
    threads.sort_by(|a, b| stamp(b).cmp(&stamp(a)).then_with(|| id(a).cmp(id(b))));
}

/// `sortSnoozedThreads`: the soonest wake first, stable.
pub(crate) fn sort_snoozed<'a>(threads: &mut [&'a Value]) {
    threads.sort_by_key(|thread| ms(text(thread, "snoozedUntil")).unwrap_or(0));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("fixtures/thread_sort.json")).unwrap()
    }

    fn order(scenario: &Value, sort: fn(&mut [&Value])) -> Vec<String> {
        let threads = scenario["threads"].as_array().unwrap();
        let mut refs: Vec<&Value> = threads.iter().collect();
        sort(&mut refs);
        refs.iter().map(|thread| id(thread).to_owned()).collect()
    }

    #[test]
    fn active_and_settled_orders_match_the_original() {
        let fixture = fixture();
        for scenario in fixture["active"].as_array().unwrap() {
            let expected: Vec<&str> = scenario["order"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
            assert_eq!(order(scenario, sort_active), expected, "{}", scenario["name"]);
        }
        for scenario in fixture["settled"].as_array().unwrap() {
            let expected: Vec<&str> = scenario["order"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
            assert_eq!(order(scenario, sort_settled), expected, "{}", scenario["name"]);
        }
    }

    #[test]
    fn a_snoozed_or_settled_thread_leaves_the_pinned_and_active_sections() {
        assert_eq!(section(false, false, true), Section::Pinned);
        assert_eq!(section(false, false, false), Section::Active);
        assert_eq!(section(false, true, true), Section::Settled);
        assert_eq!(section(true, true, true), Section::Snoozed);
    }

    #[test]
    fn snoozed_threads_wake_soonest_first() {
        let a = json!({"id": "a", "snoozedUntil": "2026-03-01T00:00:00.000Z"});
        let b = json!({"id": "b", "snoozedUntil": "2026-02-01T00:00:00.000Z"});
        let mut refs = vec![&a, &b];
        sort_snoozed(&mut refs);
        assert_eq!(refs.iter().map(|thread| id(thread)).collect::<Vec<_>>(), ["b", "a"]);
    }
}
