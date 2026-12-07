//! Strict subset of the pinned original `threadHistoryPaging.ts` v1 codec.
//! Decoding proves syntax only. The local reader must separately prove the
//! owned scope, timeline watermark, and exact visible anchor in one snapshot.
//! This module neither reads the store nor registers a history route.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Deserializer, Serialize};

use super::ids::{ThreadId, TurnItemId};

const MAX_CURSOR_BYTES: usize = 4_096;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct BoundAcpOriginalCursor {
    pub snapshot_sequence: u64,
    pub source_thread: ThreadId,
    pub source_item: TurnItemId,
    pub position: u64,
    pub ordinal: Option<u64>,
    pub inclusive: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct InvalidHistoryCursor;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WireCursor {
    v: u8,
    seq: u64,
    st: ThreadId,
    si: TurnItemId,
    p: u64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    o: Option<u64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    inclusive: Option<bool>,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    decoder: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(decoder).map(Some)
}

impl BoundAcpOriginalCursor {
    /// Accept the pinned encoder's raw base64url format only. In particular,
    /// do not inherit Node Buffer's permissive padding/whitespace decoding,
    /// precision loss, replacement UTF-8, or unknown/duplicate JSON keys.
    pub(super) fn decode(raw: &str) -> Result<Self, InvalidHistoryCursor> {
        if raw.is_empty() || raw.len() > MAX_CURSOR_BYTES {
            return Err(InvalidHistoryCursor);
        }
        let decoded = URL_SAFE_NO_PAD
            .decode(raw)
            .map_err(|_| InvalidHistoryCursor)?;
        let wire: WireCursor =
            serde_json::from_slice(&decoded).map_err(|_| InvalidHistoryCursor)?;
        if wire.v != 1 {
            return Err(InvalidHistoryCursor);
        }
        let cursor = Self {
            snapshot_sequence: wire.seq,
            source_thread: wire.st,
            source_item: wire.si,
            position: wire.p,
            ordinal: wire.o,
            inclusive: wire.inclusive.unwrap_or(false),
        };
        cursor.validate()?;
        Ok(cursor)
    }

    #[cfg(test)]
    pub(super) fn encode(&self) -> Result<String, InvalidHistoryCursor> {
        self.validate()?;
        // Serde writes struct fields in declaration order, matching the
        // original JSON.stringify insertion order and optional omissions.
        let wire = WireCursor {
            v: 1,
            seq: self.snapshot_sequence,
            st: self.source_thread.clone(),
            si: self.source_item.clone(),
            p: self.position,
            o: self.ordinal,
            inclusive: self.inclusive.then_some(true),
        };
        let bytes = serde_json::to_vec(&wire).map_err(|_| InvalidHistoryCursor)?;
        let encoded = URL_SAFE_NO_PAD.encode(bytes);
        if encoded.len() > MAX_CURSOR_BYTES {
            return Err(InvalidHistoryCursor);
        }
        Ok(encoded)
    }

    /// No identity-miss positional fallback in the bounded local subset.
    /// Derive the expected value independently from verified store rows in
    /// the same transaction, never from the supplied cursor.
    pub(super) fn require_exact_local(&self, expected: &Self) -> Result<(), InvalidHistoryCursor> {
        self.validate()?;
        if self == expected {
            Ok(())
        } else {
            Err(InvalidHistoryCursor)
        }
    }

    fn validate(&self) -> Result<(), InvalidHistoryCursor> {
        if self.snapshot_sequence > MAX_SAFE_INTEGER
            || self.position > MAX_SAFE_INTEGER
            || self.ordinal.is_some_and(|value| value > MAX_SAFE_INTEGER)
            || !counterpart(self.source_thread.as_str())
            || !counterpart(self.source_item.as_str())
        {
            return Err(InvalidHistoryCursor);
        }
        Ok(())
    }
}

fn counterpart(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_CURSOR_BYTES
        && id.trim() == id
        && !id.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ProjectionStore.test.ts:4713–4718, passed through the exact pinned
    // encodeThreadHistoryCursor JSON.stringify and Buffer base64url steps.
    const ORIGINAL_SQL_HISTORY_ANCHOR: &str = concat!(
        "eyJ2IjoxLCJzZXEiOjAsInN0IjoidGhyZWFkOmJvdW5kZWQtc3FsLWhpc3Rvcnki",
        "LCJzaSI6InR1cm4taXRlbTpib3VuZGVkLXNxbC1oaXN0b3J5OjcxIiwicCI6NzB9"
    );

    #[test]
    fn accepts_exact_pinned_cursor_and_matches_same_snapshot_only() {
        let decoded = BoundAcpOriginalCursor::decode(ORIGINAL_SQL_HISTORY_ANCHOR).unwrap();
        let mut proof = BoundAcpOriginalCursor {
            snapshot_sequence: 0,
            source_thread: ThreadId::new("thread:bounded-sql-history"),
            source_item: TurnItemId::new("turn-item:bounded-sql-history:71"),
            position: 70,
            ordinal: None,
            inclusive: false,
        };
        assert_eq!(decoded.require_exact_local(&proof), Ok(()));
        assert_eq!(proof.encode().unwrap(), ORIGINAL_SQL_HISTORY_ANCHOR);
        proof.snapshot_sequence = 1;
        assert_eq!(
            decoded.require_exact_local(&proof),
            Err(InvalidHistoryCursor)
        );
        proof.snapshot_sequence = 0;
        proof.position = 71;
        assert_eq!(
            decoded.require_exact_local(&proof),
            Err(InvalidHistoryCursor)
        );
    }

    #[test]
    fn rejects_malformed_or_out_of_bounds_without_positional_fallback() {
        assert!(BoundAcpOriginalCursor::decode("").is_err());
        assert!(BoundAcpOriginalCursor::decode(&"A".repeat(MAX_CURSOR_BYTES + 1)).is_err());
        assert!(
            BoundAcpOriginalCursor::decode(&format!("{ORIGINAL_SQL_HISTORY_ANCHOR}=")).is_err()
        );
        for json in [
            r#"{"v":2,"seq":0,"st":"thread","si":"item","p":5}"#,
            r#"{"v":1,"seq":9007199254740992,"st":"thread","si":"item","p":5}"#,
            r#"{"v":1,"seq":0,"st":"thread","si":"item","p":5,"o":null}"#,
            r#"{"v":1,"seq":0,"st":"thread","si":"item","p":5,"inclusive":null}"#,
            r#"{"v":1,"seq":0,"st":"thread","si":"item","p":5,"p":4}"#,
            r#"{"v":1,"seq":0,"st":"thread","si":"item","p":5,"other":0}"#,
            r#"{"v":1,"seq":0,"st":" thread","si":"item","p":5}"#,
            r#"{"v":1,"seq":0,"st":"thread","si":"item","p":-1}"#,
        ] {
            assert!(BoundAcpOriginalCursor::decode(&URL_SAFE_NO_PAD.encode(json)).is_err());
        }
    }
}
