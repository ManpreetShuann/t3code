//! The timestamps a link carries. The original holds `DateTime.Utc` values
//! and writes them with `DateTime.formatIso`, so this port keeps ISO strings
//! with milliseconds and a `Z`, and compares them as instants rather than as
//! text: a peer may answer with another precision.

use jiff::{SignedDuration, Timestamp};

/// `DateTime.now` formatted as `DateTime.formatIso` writes it.
pub fn now() -> String {
    format(Timestamp::now())
}

pub fn format(instant: Timestamp) -> String {
    format!("{instant:.3}")
}

pub fn parse(iso: &str) -> Option<Timestamp> {
    iso.parse::<Timestamp>().ok()
}

/// `DateTime.add(now, { seconds })`, for the end a peer's token names.
pub fn plus_seconds(iso: &str, seconds: i64) -> String {
    parse(iso)
        .and_then(|instant| instant.checked_add(SignedDuration::from_secs(seconds)).ok())
        .map_or_else(|| iso.to_owned(), format)
}

/// `DateTime.isGreaterThan(left, right)`. Text order stands in for an instant
/// that cannot be parsed, which keeps a hand-edited file usable.
pub fn is_after(left: &str, right: &str) -> bool {
    match (parse(left), parse(right)) {
        (Some(left), Some(right)) => left > right,
        _ => left > right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_carries_milliseconds_and_a_zulu_suffix() {
        let stamp = now();
        assert!(stamp.ends_with('Z'), "{stamp}");
        assert_eq!(stamp.len(), "2026-01-01T00:00:00.000Z".len(), "{stamp}");
        assert!(parse(&stamp).is_some(), "{stamp}");
    }

    #[test]
    fn instants_compare_across_precisions() {
        assert!(is_after("2026-01-01T00:00:01Z", "2026-01-01T00:00:00.500Z"));
        assert!(!is_after(
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T00:00:00Z"
        ));
        assert!(is_after(
            "2026-01-01T01:00:00+00:00",
            "2026-01-01T00:30:00.000Z"
        ));
    }

    #[test]
    fn an_expiry_is_the_sign_in_plus_its_lifetime() {
        assert_eq!(
            plus_seconds("2026-01-01T00:00:00.000Z", 3600),
            "2026-01-01T01:00:00.000Z"
        );
    }
}
