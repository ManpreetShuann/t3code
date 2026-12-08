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
}
