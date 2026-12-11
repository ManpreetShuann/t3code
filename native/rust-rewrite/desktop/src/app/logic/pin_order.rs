//! Fractional order keys for pinned threads, after `packages/shared/src/pinOrderKey.ts` and the
//! pinned helpers of `packages/client-runtime/src/state/threadSort.ts`. Keys are lowercase letters
//! compared as plain strings; a smaller key sorts higher. Not ported: the tie split that
//! `planPinnedReorder` runs for rows on offline machines (`writableIds`).

use std::collections::{HashMap, HashSet};

const DIGITS: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
const LEADING_TIER: &str = "0";
const IMPLIED_KEY_WIDTH: usize = 10;

fn is_valid(key: &str) -> bool {
    let key = key.strip_prefix(LEADING_TIER).unwrap_or(key);
    !key.is_empty()
        && key.bytes().all(|byte| DIGITS.contains(&byte))
        && key.bytes().last() != Some(DIGITS[0])
}

fn digit_index(text: &[u8], at: usize) -> usize {
    text.get(at)
        .and_then(|byte| DIGITS.iter().position(|digit| digit == byte))
        .unwrap_or(0)
}

/// Midpoint of two digit strings read as fractions; an empty `b` is the open upper bound.
fn midpoint(a: &[u8], b: &[u8]) -> Vec<u8> {
    if !b.is_empty() {
        let mut shared = 0;
        while a.get(shared).copied().unwrap_or(DIGITS[0]) == b.get(shared).copied().unwrap_or(0) {
            shared += 1;
        }
        if shared > 0 {
            let mut out = b[..shared].to_vec();
            out.extend(midpoint(a.get(shared..).unwrap_or(&[]), &b[shared..]));
            return out;
        }
    }
    let digit_a = if a.is_empty() { 0 } else { digit_index(a, 0) };
    let digit_b = if b.is_empty() { DIGITS.len() } else { digit_index(b, 0) };
    if digit_b - digit_a > 1 {
        return vec![DIGITS[(digit_a + digit_b + 1) / 2]];
    }
    if b.len() > 1 {
        return vec![b[0]];
    }
    let mut out = vec![DIGITS[digit_a]];
    out.extend(midpoint(a.get(1..).unwrap_or(&[]), &[]));
    out
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_default()
}

/// `pinOrderKeyBetween`: a key strictly between two neighbors, `None` when either is corrupt or
/// they are out of order.
pub(crate) fn pin_order_key_between(before: Option<&str>, after: Option<&str>) -> Option<String> {
    let a = before.unwrap_or("");
    let b = after.unwrap_or("");
    if (!a.is_empty() && !is_valid(a)) || (!b.is_empty() && !is_valid(b)) {
        return None;
    }
    if !b.is_empty() && a >= b {
        return None;
    }
    let key = if let Some(rest) = b.strip_prefix(LEADING_TIER) {
        let lower = a.strip_prefix(LEADING_TIER).unwrap_or(a);
        format!("{LEADING_TIER}{}", text(midpoint(lower.as_bytes(), rest.as_bytes())))
    } else if let Some(lower) = a.strip_prefix(LEADING_TIER) {
        format!("{LEADING_TIER}{}", text(midpoint(lower.as_bytes(), b"")))
    } else {
        text(midpoint(a.as_bytes(), b.as_bytes()))
    };
    Some(key)
}

/// `topOfPinnedRunOrderKey`: a key above every existing one.
pub(crate) fn top_of_pinned_run_order_key<'a>(
    existing: impl IntoIterator<Item = Option<&'a str>>,
) -> Option<String> {
    let first = existing.into_iter().flatten().min();
    pin_order_key_between(None, first)
}

/// `generateSpreadPinOrderKeys`.
pub(crate) fn generate_spread_pin_order_keys(count: usize) -> Vec<String> {
    let base = DIGITS.len() as f64;
    let mut width = 2;
    let mut space = base.powi(width);
    while space <= ((count + 1) * 2) as f64 {
        width += 1;
        space *= base;
    }
    let step = space / (count + 1) as f64;
    (0..count)
        .map(|index| {
            let mut value = (step * (index + 1) as f64).round() as u64;
            if value % DIGITS.len() as u64 == 0 {
                value += 1;
            }
            let mut key = Vec::new();
            for _ in 0..width {
                key.push(DIGITS[(value % DIGITS.len() as u64) as usize]);
                value /= DIGITS.len() as u64;
            }
            key.reverse();
            text(key)
        })
        .collect()
}

/// `activeOrderKeyAt`: the implied Active key of a thread anchored at `timestamp_ms`.
pub(crate) fn active_order_key_at(timestamp_ms: i64) -> String {
    let max = 26_i64.pow(IMPLIED_KEY_WIDTH as u32) - 1;
    let mut value = max - timestamp_ms.clamp(0, max);
    let mut digits = Vec::new();
    for _ in 0..IMPLIED_KEY_WIDTH {
        digits.push(b'a' + (value % 26) as u8);
        value /= 26;
    }
    digits.reverse();
    format!("{LEADING_TIER}{}n", text(digits))
}

/// `planPinnedReorder`: the keys to write so `moved` keeps the place it has in `ordered`.
/// `keys` may hold retained keys of rows that are not shown; only `ordered` rows get writes.
pub(crate) fn plan_pinned_reorder(
    ordered: &[String],
    keys: &HashMap<String, Option<String>>,
    moved: &str,
    top_key: Option<&str>,
) -> Vec<(String, String)> {
    let visible: HashSet<&str> = ordered.iter().map(String::as_str).collect();
    let reserved: HashSet<&str> = keys
        .iter()
        .filter(|(id, _)| !visible.contains(id.as_str()))
        .filter_map(|(_, key)| key.as_deref())
        .collect();
    let Some(index) = ordered.iter().position(|id| id == moved) else {
        return Vec::new();
    };
    let key_of = |id: &String| keys.get(id).and_then(|key| key.as_deref());
    let before = index.checked_sub(1).map(|at| &ordered[at]);
    let after = ordered.get(index + 1);
    let before_key = before.and_then(key_of);
    let after_key = after.and_then(key_of);
    let usable = (before.is_none() || before_key.is_some()) && (after.is_none() || after_key.is_some());
    if usable {
        let lower = match (before_key, top_key) {
            (None, Some(top)) if after_key.is_none_or(|after| top < after) => Some(top),
            (lower, _) => lower,
        };
        let mut key = pin_order_key_between(lower, after_key);
        while let Some(current) = &key {
            if !reserved.contains(current.as_str()) {
                break;
            }
            key = pin_order_key_between(Some(current), after_key);
        }
        if let Some(key) = key {
            return vec![(moved.to_owned(), key)];
        }
    }
    let spread = generate_spread_pin_order_keys(ordered.len() + reserved.len());
    spread
        .into_iter()
        .filter(|key| !reserved.contains(key.as_str()))
        .take(ordered.len())
        .zip(ordered)
        .filter(|(key, id)| key_of(id) != Some(key.as_str()))
        .map(|(key, id)| (id.clone(), key))
        .collect()
}

/// What `sortPinnedThreadsByOrderKey` reads of a thread.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Pinned {
    pub(crate) id: String,
    pub(crate) created_at_ms: i64,
    pub(crate) key: Option<String>,
}

/// `sortPinnedThreadsByOrderKey`: keyed threads by key, then keyless ones newest first.
pub(crate) fn sort_pinned(threads: &mut [Pinned]) {
    threads.sort_by(|left, right| match (&left.key, &right.key) {
        (Some(a), Some(b)) => a.cmp(b).then_with(|| left.id.cmp(&right.id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => right
            .created_at_ms
            .cmp(&left.created_at_ms)
            .then_with(|| left.id.cmp(&right.id)),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const FIXTURE: &str = include_str!("fixtures/pin_order.json");

    fn fixture() -> Value {
        serde_json::from_str(FIXTURE).unwrap()
    }

    fn opt(value: &Value) -> Option<&str> {
        value.as_str()
    }

    #[test]
    fn keys_between_neighbors_match_the_original() {
        let fixture = fixture();
        let cases = fixture["between"].as_array().unwrap();
        for case in cases {
            let got = pin_order_key_between(opt(&case["before"]), opt(&case["after"]));
            assert_eq!(got.as_deref(), opt(&case["key"]), "{case}");
        }
        assert!(cases.iter().filter(|case| !case["key"].is_null()).count() > 40);
    }

    #[test]
    fn spread_and_implied_keys_match_the_original() {
        let fixture = fixture();
        for case in fixture["spread"].as_array().unwrap() {
            let count = case["count"].as_u64().unwrap() as usize;
            let want: Vec<&str> = case["keys"].as_array().unwrap().iter().map(|k| k.as_str().unwrap()).collect();
            assert_eq!(generate_spread_pin_order_keys(count), want, "count {count}");
        }
        for case in fixture["active"].as_array().unwrap() {
            let timestamp = case["timestamp"].as_f64().unwrap() as i64;
            assert_eq!(active_order_key_at(timestamp), case["key"].as_str().unwrap());
        }
    }

    #[test]
    fn reorder_plans_match_the_original() {
        let fixture = fixture();
        let cases = fixture["reorders"].as_array().unwrap();
        for case in cases {
            let ordered: Vec<String> = case["ordered"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap().to_owned())
                .collect();
            let keys: HashMap<String, Option<String>> = case["keys"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(id, key)| (id.clone(), key.as_str().map(str::to_owned)))
                .collect();
            let got = plan_pinned_reorder(&ordered, &keys, case["moved"].as_str().unwrap(), opt(&case["topKey"]));
            let want: Vec<(String, String)> = case["assignments"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| (a["id"].as_str().unwrap().to_owned(), a["orderKey"].as_str().unwrap().to_owned()))
                .collect();
            assert_eq!(got, want, "{case}");
        }
        assert_eq!(cases.len(), 42);
    }

    #[test]
    fn pinned_threads_sort_keyed_first_then_newest() {
        let fixture = fixture();
        let mut threads: Vec<Pinned> = fixture["threads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|thread| Pinned {
                id: thread["id"].as_str().unwrap().to_owned(),
                created_at_ms: crate::app::logic::snooze::parse_iso(thread["createdAt"].as_str().unwrap()).unwrap(),
                key: thread["pinOrderKey"].as_str().map(str::to_owned),
            })
            .collect();
        sort_pinned(&mut threads);
        let got: Vec<&str> = threads.iter().map(|thread| thread.id.as_str()).collect();
        let want: Vec<&str> = fixture["sorted"].as_array().unwrap().iter().map(|id| id.as_str().unwrap()).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn a_pin_goes_above_the_first_key() {
        assert_eq!(top_of_pinned_run_order_key([Some("n"), None, Some("c")]).as_deref(), pin_order_key_between(None, Some("c")).as_deref());
        assert!(top_of_pinned_run_order_key([None, None]).is_some());
    }
}
