//! Display-only exchange for an explicitly saved synthetic preview.
//! The record contains no authority and grants no workspace or session access.

use serde::{Deserialize, Serialize};

pub const RETAINED_PREVIEW_MAX_JSON_BYTES: usize = 128 * 1024;
const INVALID: &str = "The saved preview transcript is invalid.";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetainedPreviewTranscript {
    format_version: u8,
    title: String,
    prompt: String,
    reply: String,
    completed_at: String,
}

impl RetainedPreviewTranscript {
    pub fn new(
        title: String,
        prompt: String,
        reply: String,
        completed_at: String,
    ) -> Result<Self, &'static str> {
        let record = Self {
            format_version: 1,
            title,
            prompt,
            reply,
            completed_at,
        };
        record.validate()?;
        Ok(record)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.format_version != 1
            || self.title.trim() != self.title
            || !text(&self.title, 160, false)
            || !text(&self.prompt, 4 * 1024, true)
            || !text(&self.reply, 16 * 1024, true)
            || !timestamp(&self.completed_at)
        {
            return Err(INVALID);
        }
        Ok(())
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn reply(&self) -> &str {
        &self.reply
    }

    pub fn completed_at(&self) -> &str {
        &self.completed_at
    }
}

/// An inert prompt/reply pair in the two-turn archive format.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetainedPreviewTurn {
    prompt: String,
    reply: String,
    completed_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TurnWire {
    prompt: String,
    reply: String,
    completed_at: String,
}

impl<'de> Deserialize<'de> for RetainedPreviewTurn {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire: TurnWire = deserialize_object(deserializer)?;
        Self::new(wire.prompt, wire.reply, wire.completed_at).map_err(serde::de::Error::custom)
    }
}

impl RetainedPreviewTurn {
    pub fn new(prompt: String, reply: String, completed_at: String) -> Result<Self, &'static str> {
        let turn = Self {
            prompt,
            reply,
            completed_at,
        };
        if !turn.is_valid() {
            return Err(INVALID);
        }
        Ok(turn)
    }

    fn is_valid(&self) -> bool {
        text(&self.prompt, 4 * 1024, true)
            && text(&self.reply, 16 * 1024, true)
            && timestamp(&self.completed_at)
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn reply(&self) -> &str {
        &self.reply
    }

    pub fn completed_at(&self) -> &str {
        &self.completed_at
    }
}

/// Distinct, display-only two-turn format. Version 1 stays independently encoded.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetainedPreviewTranscriptV2 {
    format_version: u8,
    title: String,
    turns: [RetainedPreviewTurn; 2],
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TranscriptV2Wire {
    format_version: u8,
    title: String,
    turns: [RetainedPreviewTurn; 2],
}

impl<'de> Deserialize<'de> for RetainedPreviewTranscriptV2 {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = deserialize_object(deserializer)?;
        Self::from_wire(wire).map_err(serde::de::Error::custom)
    }
}

// A derived struct decoder can accept a positional sequence as an alternative
// representation. Both archive levels must instead be named JSON objects.
fn deserialize_object<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a saved preview object")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }

    deserializer.deserialize_map(Object(std::marker::PhantomData))
}

impl RetainedPreviewTranscriptV2 {
    pub fn new(title: String, turns: [RetainedPreviewTurn; 2]) -> Result<Self, &'static str> {
        Self::from_wire(TranscriptV2Wire {
            format_version: 2,
            title,
            turns,
        })
    }

    fn from_wire(wire: TranscriptV2Wire) -> Result<Self, &'static str> {
        let transcript = Self {
            format_version: wire.format_version,
            title: wire.title,
            turns: wire.turns,
        };
        transcript.validate()?;
        Ok(transcript)
    }

    /// Bound the original bytes before calling the consumer's exact JSON parser
    /// (normally `serde_json::from_slice`). The protocol crate uses only serde.
    /// Do not parse through a generic JSON value: duplicate fields must be rejected.
    pub fn decode<E>(
        bytes: &[u8],
        parse: impl FnOnce(&[u8]) -> Result<Self, E>,
    ) -> Result<Self, &'static str> {
        if bytes.is_empty() || bytes.len() > RETAINED_PREVIEW_MAX_JSON_BYTES {
            return Err(INVALID);
        }
        let transcript = parse(bytes).map_err(|_| INVALID)?;
        transcript.validate()?;
        Ok(transcript)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.format_version != 2
            || self.title.trim() != self.title
            || !text(&self.title, 160, false)
            || !self.turns.iter().all(RetainedPreviewTurn::is_valid)
            // The validator only accepts fixed-width millisecond UTC. With
            // those offsets and widths verified, lexical and UTC order agree.
            || self.turns[0].completed_at > self.turns[1].completed_at
        {
            return Err(INVALID);
        }
        Ok(())
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn turns(&self) -> &[RetainedPreviewTurn; 2] {
        &self.turns
    }
}

fn text(text: &str, limit: usize, multiline: bool) -> bool {
    text.len() <= limit
        && !text.trim().is_empty()
        && text.chars().all(|c| {
            (!c.is_control() || (multiline && matches!(c, '\n' | '\t')))
                && !matches!(
                    c,
                    '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
}

fn timestamp(value: &str) -> bool {
    let b = value.as_bytes();
    if b.len() != 24
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'.'
        || b[23] != b'Z'
        || !b
            .iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 4 | 7 | 10 | 13 | 16 | 19 | 23) || c.is_ascii_digit())
    {
        return false;
    }

    let pair = |i: usize| u16::from(b[i] - b'0') * 10 + u16::from(b[i + 1] - b'0');
    let year = pair(0) * 100 + pair(2);
    let last_day = match pair(5) {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(400) || (year.is_multiple_of(4) && !year.is_multiple_of(100)) => {
            29
        }
        2 => 28,
        _ => return false,
    };
    (1..=last_day).contains(&pair(8)) && pair(11) < 24 && pair(14) < 60 && pair(17) < 60
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_preview_accepts_only_bounded_literal_fields_and_iso_time() {
        let create = |title: &str, prompt: &str, reply: &str, stamp: &str| {
            RetainedPreviewTranscript::new(title.into(), prompt.into(), reply.into(), stamp.into())
        };
        let stamp = "2028-02-29T00:00:00.000Z";
        let record = create(
            "Native preview",
            " preserve text \n ",
            "literal <tag>",
            stamp,
        )
        .unwrap();
        assert_eq!(record.prompt(), " preserve text \n ");
        assert_eq!(record.reply(), "literal <tag>");
        assert!(create("Header\ntext", "a", "b", stamp).is_err());
        assert!(create("Preview", "a", "\u{202e}b", stamp).is_err());
        assert!(create("Preview", "a", &"x".repeat(16 * 1024 + 1), stamp).is_err());
        assert!(create("Preview", "a", "b", "2026-02-29T00:00:00.000Z").is_err());
    }

    const EARLY: &str = "2028-02-29T12:59:59.999Z";
    const LATE: &str = "2028-02-29T13:00:00.000Z";

    fn turn(prompt: &str, reply: &str, time: &str) -> RetainedPreviewTurn {
        RetainedPreviewTurn::new(prompt.into(), reply.into(), time.into()).unwrap()
    }

    fn two_times(first: &str, second: &str) -> [RetainedPreviewTurn; 2] {
        [
            turn(" first \n", "answer <1>", first),
            turn("second\t", " answer 2 ", second),
        ]
    }

    #[test]
    fn two_turn_archive_keeps_literal_order_and_demands_canonical_times() {
        let archive =
            RetainedPreviewTranscriptV2::new("Archive".into(), two_times(EARLY, LATE)).unwrap();
        assert_eq!(archive.title(), "Archive");
        assert_eq!(archive.turns()[0].prompt(), " first \n");
        assert_eq!(archive.turns()[0].reply(), "answer <1>");
        assert_eq!(archive.turns()[1].prompt(), "second\t");
        assert_eq!(archive.turns()[1].reply(), " answer 2 ");
        assert_eq!(archive.turns()[1].completed_at(), LATE);
        assert!(
            RetainedPreviewTranscriptV2::new("Archive".into(), two_times(EARLY, EARLY)).is_ok()
        );
        assert!(
            RetainedPreviewTranscriptV2::new("Archive".into(), two_times(LATE, EARLY)).is_err()
        );
        assert!(
            RetainedPreviewTranscriptV2::new(" Archive".into(), two_times(EARLY, LATE)).is_err()
        );
        assert!(
            RetainedPreviewTurn::new("ok".into(), "ok".into(), "2028-02-29T13:00:00Z".into())
                .is_err()
        );
        assert!(
            RetainedPreviewTurn::new("ok".into(), "\u{202e}spoof".into(), LATE.into()).is_err()
        );
        assert!(
            RetainedPreviewTurn::new("ok".into(), "x".repeat(16 * 1024 + 1), LATE.into()).is_err()
        );
    }

    #[test]
    fn two_turn_archive_rejects_legacy_versions_and_oversized_raw_input() {
        assert!(
            RetainedPreviewTranscriptV2::from_wire(TranscriptV2Wire {
                format_version: 1,
                title: "Archive".into(),
                turns: two_times(EARLY, LATE),
            })
            .is_err()
        );
        let too_large = vec![b' '; RETAINED_PREVIEW_MAX_JSON_BYTES + 1];
        for bytes in [too_large.as_slice(), b""] {
            assert!(
                RetainedPreviewTranscriptV2::decode(bytes, |_| -> Result<_, ()> {
                    panic!("invalid byte length must not reach the parser");
                })
                .is_err()
            );
        }
        assert!(RetainedPreviewTranscriptV2::decode(b"invalid", |_| Err(())).is_err());
    }
}
