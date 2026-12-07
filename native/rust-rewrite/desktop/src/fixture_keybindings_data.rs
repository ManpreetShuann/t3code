//! Pinned keybinding defaults as display-only literal text.
use serde::{Deserialize, Deserializer};
use std::sync::OnceLock;

const SOURCE: &str = include_str!("../../server/src/services/settings/default-keybindings.json");
const COUNT: usize = 93;
const MAX_BYTES: usize = 8 * 1024;
const BAD: &str = "The pinned keybinding defaults are unavailable.";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct DefaultRow<'a> {
    pub(crate) key: &'a str,
    pub(crate) command: &'a str,
    #[serde(borrow, default, deserialize_with = "some_condition")]
    pub(crate) when: Option<&'a str>,
}
fn some_condition<'de: 'a, 'a, D: Deserializer<'de>>(d: D) -> Result<Option<&'a str>, D::Error> {
    <&str>::deserialize(d).map(Some)
}
pub(crate) fn rows() -> Result<&'static [DefaultRow<'static>], &'static str> {
    static ROWS: OnceLock<Result<Vec<DefaultRow<'static>>, &'static str>> = OnceLock::new();
    ROWS.get_or_init(|| decode(SOURCE))
        .as_deref()
        .map_err(|error| *error)
}
fn decode(source: &str) -> Result<Vec<DefaultRow<'_>>, &'static str> {
    if source.len() > MAX_BYTES {
        return Err(BAD);
    }
    let rows: Vec<DefaultRow<'_>> = serde_json::from_str(source).map_err(|_| BAD)?;
    if rows.len() != COUNT || rows.iter().any(|row| !valid(row)) {
        return Err(BAD);
    }
    Ok(rows)
}
fn valid(row: &DefaultRow<'_>) -> bool {
    (1..=64).contains(&row.key.len())
        && row
            .key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+-=[]".contains(&b))
        && (1..=64).contains(&row.command.len())
        && row
            .command
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
        && row.when.is_none_or(|when| {
            (1..=256).contains(&when.len())
                && when.trim() == when
                && when
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" !&|()._-".contains(&b))
        })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pinned_order_and_contexts_are_literal() {
        let rows = rows().unwrap();
        assert_eq!(
            rows[0],
            DefaultRow {
                key: "mod+b",
                command: "sidebar.toggle",
                when: None
            }
        );
        assert_eq!(rows[26].key, "mod++");
        assert_eq!(rows[26].command, "preview.zoomIn");
        assert_eq!(rows[62].key, "cmd+shift+[");
        assert_eq!(rows[62].when, Some("terminalFocus && isMac"));
        assert_eq!(rows[92].command, "usage.period.quarter");
        assert_eq!(decode("[]"), Err(BAD));
        assert!(
            serde_json::from_str::<DefaultRow<'_>>(
                r#"{"key":"a","command":"one.two","when":null}"#
            )
            .is_err()
        );
    }
}
