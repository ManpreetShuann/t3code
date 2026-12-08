//! Inert display text from an independently scoped copied-project transcript.
//! This module cannot open a file, database, network connection or session.
//! Consumers must treat all titles and message bodies as literal text, never
//! markup, link targets, executable code, or a prompt to a provider.

use std::{collections::HashSet, fmt, io::Read, marker::PhantomData};

use serde::{
    Deserialize, Deserializer,
    de::{Error, IgnoredAny, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer},
};

const MAX_ITEMS: usize = 512;
const MAX_ID: usize = 256;
const MAX_TITLE: usize = 1024;
const MAX_UPDATED_AT: usize = 64;
const MAX_TEXT: usize = 64 * 1024;
const MAX_ORDINAL: u64 = 9_007_199_254_740_991;
// Allow bounded room for the envelope beyond the emitter's 4 MiB item budget.
pub const MAX_TRANSCRIPT_FRAME_BYTES: usize = 4 * 1024 * 1024 + 16 * 1024;
const INVALID: &str = "The scoped saved transcript frame was invalid.";
const UNREADABLE: &str = "Could not read the scoped saved transcript frame.";

const JS_TRIM: &str = "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\
    \u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

pub struct SavedTranscript {
    project_id: String,
    thread_id: String,
    title: String,
    updated_at: String,
    items: Vec<TextItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FrameFields {
    project_id: String,
    #[serde(deserialize_with = "named")]
    transcript: Transcript,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Transcript {
    thread_id: String,
    title: String,
    updated_at: String,
    #[serde(deserialize_with = "bounded_items")]
    items: Vec<ItemWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ItemFields {
    item_id: String,
    message_id: String,
    ordinal: u64,
    role: TextRole,
    text: String,
}

pub struct TextItem(ItemFields);

struct ItemWire(ItemFields);

impl<'de> Deserialize<'de> for ItemWire {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        named(deserializer).map(Self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextRole {
    User,
    Assistant,
}

impl SavedTranscript {
    /// Read exactly one full caller-provided frame. Neither scope value may
    /// be inferred from the incoming payload, and both are compared exactly.
    pub fn from_frame(
        frame: &[u8],
        approved_project_id: &str,
        approved_thread_id: &str,
    ) -> Result<Self, &'static str> {
        if !(1..=MAX_TRANSCRIPT_FRAME_BYTES).contains(&frame.len())
            || !label(approved_project_id, MAX_ID)
            || !label(approved_thread_id, MAX_ID)
        {
            return Err(INVALID);
        }
        let mut decoder = serde_json::Deserializer::from_slice(frame);
        let wire: FrameFields = named(&mut decoder).map_err(|_| INVALID)?;
        decoder.end().map_err(|_| INVALID)?;
        if wire.project_id != approved_project_id
            || wire.transcript.thread_id != approved_thread_id
            || !label(&wire.transcript.title, MAX_TITLE)
            || !label(&wire.transcript.updated_at, MAX_UPDATED_AT)
        {
            return Err(INVALID);
        }
        let mut seen = HashSet::with_capacity(wire.transcript.items.len());
        let mut previous = None;
        for item in &wire.transcript.items {
            let row = &item.0;
            let order = (row.ordinal, row.item_id.as_str());
            if !label(&row.item_id, MAX_ID)
                || !label(&row.message_id, MAX_ID)
                || row.ordinal > MAX_ORDINAL
                || row.text.is_empty()
                || row.text.len() > MAX_TEXT
                || row
                    .text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
                || previous.is_some_and(|prev| prev >= order)
                || !seen.insert(row.item_id.as_str())
            {
                return Err(INVALID);
            }
            previous = Some(order);
        }
        drop(seen);
        Ok(Self {
            project_id: wire.project_id,
            thread_id: wire.transcript.thread_id,
            title: wire.transcript.title,
            updated_at: wire.transcript.updated_at,
            items: wire
                .transcript
                .items
                .into_iter()
                .map(|item| TextItem(item.0))
                .collect(),
        })
    }

    /// Read from a caller-owned stream that ends at this frame; the caller
    /// owns any required deadline. Only one byte beyond the cap is consumed.
    pub fn read_frame(
        reader: impl Read,
        approved_project_id: &str,
        approved_thread_id: &str,
    ) -> Result<Self, &'static str> {
        let mut frame = Vec::new();
        reader
            .take(MAX_TRANSCRIPT_FRAME_BYTES as u64 + 1)
            .read_to_end(&mut frame)
            .map_err(|_| UNREADABLE)?;
        Self::from_frame(&frame, approved_project_id, approved_thread_id)
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }
    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }
    pub fn title(&self) -> &str {
        &self.title
    }
    /// Opaque bounded timestamp label from the saved frame; not a clock,
    /// navigation cursor, ordering input or liveness assertion.
    pub fn updated_at(&self) -> &str {
        &self.updated_at
    }
    pub fn items(&self) -> &[TextItem] {
        &self.items
    }
}

impl TextItem {
    pub fn item_id(&self) -> &str {
        &self.0.item_id
    }
    pub fn message_id(&self) -> &str {
        &self.0.message_id
    }
    pub fn ordinal(&self) -> u64 {
        self.0.ordinal
    }
    pub fn role(&self) -> TextRole {
        self.0.role
    }
    /// Exact authored text; retain whitespace, Markdown syntax and link-like
    /// strings verbatim. No desktop action is implied by this string.
    pub fn text(&self) -> &str {
        &self.0.text
    }
}

fn label(value: &str, cap: usize) -> bool {
    !value.is_empty()
        && value.len() <= cap
        && value.trim_matches(|c| JS_TRIM.contains(c)) == value
        && !value.chars().any(char::is_control)
}

fn named<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Object<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a saved transcript object")
        }
        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_map(Object(PhantomData))
}

fn bounded_items<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<ItemWire>, D::Error> {
    struct Items;
    impl<'de> Visitor<'de> for Items {
        type Value = Vec<ItemWire>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded saved transcript array")
        }
        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
            let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(MAX_ITEMS));
            while items.len() < MAX_ITEMS {
                match seq.next_element()? {
                    Some(item) => items.push(item),
                    None => return Ok(items),
                }
            }
            if seq.next_element::<IgnoredAny>()?.is_some() {
                return Err(S::Error::custom(INVALID));
            }
            Ok(items)
        }
    }
    deserializer.deserialize_seq(Items)
}

#[cfg(test)]
mod tests {
    use std::io::{self, Cursor};

    use serde_json::{Value, json};

    use super::*;

    const PROJECT: &str = "copied-project";
    const THREAD: &str = "thread/2026";
    const LITERAL: &str = "  [link](https://example.invalid/)\r\n<em>literal</em>\t**text**  ";

    fn frame(items: Vec<Value>) -> Value {
        json!({
            "projectId": PROJECT,
            "transcript": {
                "threadId": THREAD, "title": "Display-only title",
                "updatedAt": "2026-12-08T10:00:00.000Z", "items": items,
            }
        })
    }

    fn item(id: &str, ordinal: u64, role: &str) -> Value {
        json!({"itemId": id, "messageId": "stored-message", "ordinal": ordinal, "role": role, "text": LITERAL})
    }

    fn decode(value: Value) -> Result<SavedTranscript, &'static str> {
        SavedTranscript::from_frame(&serde_json::to_vec(&value).unwrap(), PROJECT, THREAD)
    }

    #[test]
    fn preserves_literal_content_and_exact_saved_fields_without_reordering() {
        let frame = frame(vec![
            item("a", 0, "user"),
            item("b", 0, "assistant"),
            item("A", 1, "user"),
        ]);
        let transcript = SavedTranscript::read_frame(
            Cursor::new(serde_json::to_vec(&frame).unwrap()),
            PROJECT,
            THREAD,
        )
        .unwrap();
        assert_eq!(transcript.project_id(), PROJECT);
        assert_eq!(transcript.thread_id(), THREAD);
        assert_eq!(transcript.title(), "Display-only title");
        assert_eq!(transcript.updated_at(), "2026-12-08T10:00:00.000Z");
        assert_eq!(
            transcript
                .items()
                .iter()
                .map(TextItem::item_id)
                .collect::<Vec<_>>(),
            ["a", "b", "A"]
        );
        let read = &transcript.items()[1];
        assert_eq!(read.message_id(), "stored-message");
        assert_eq!(read.ordinal(), 0);
        assert_eq!(read.role(), TextRole::Assistant);
        assert_eq!(read.text().as_bytes(), LITERAL.as_bytes());
    }

    #[test]
    fn rejects_array_forms_unknown_or_repeated_fields_and_unapproved_scope() {
        let original = frame(vec![item("a", 0, "user")]);
        let bytes = serde_json::to_vec(&original).unwrap();
        assert!(SavedTranscript::from_frame(&bytes, "other", THREAD).is_err());
        assert!(SavedTranscript::from_frame(&bytes, PROJECT, "thread/2026 ").is_err());
        assert!(
            SavedTranscript::from_frame(&[bytes.as_slice(), b"{}"].concat(), PROJECT, THREAD)
                .is_err()
        );
        assert!(
            SavedTranscript::from_frame(&[bytes.as_slice(), b" \r\n"].concat(), PROJECT, THREAD)
                .is_ok()
        );

        for value in [
            json!([PROJECT, original["transcript"].clone()]),
            json!({"projectId":PROJECT,"transcript":[THREAD,"Title","2026-12-08T10:00:00Z",[]]}),
            frame(vec![json!(["a", "b", 0, "user", "literal"])]),
            frame(vec![
                json!({"itemId":"a","messageId":"b","ordinal":0,"role":"user","text":"literal","href":"file:///tmp/unapproved"}),
            ]),
            json!({"projectId":PROJECT,"transcript":{"threadId":THREAD,"title":"Title","updatedAt":"now","items":[],"path":"/tmp/unapproved"}}),
        ] {
            assert!(decode(value).is_err());
        }
        let duplicate = format!(
            r#"{{"projectId":"{PROJECT}","projectId":"{PROJECT}","transcript":{}}}"#,
            original["transcript"]
        );
        assert!(SavedTranscript::from_frame(duplicate.as_bytes(), PROJECT, THREAD).is_err());
    }

    #[test]
    fn bounds_rows_text_labels_and_ordinal_and_rejects_unsorted_or_duplicate_items() {
        for items in [
            vec![item("b", 0, "user"), item("a", 0, "assistant")],
            vec![item("a", 1, "user"), item("b", 0, "assistant")],
            vec![item("a", 0, "user"), item("a", 2, "assistant")],
            vec![item("a", MAX_ORDINAL + 1, "user")],
            vec![item("a", 0, "system")],
            vec![item(" a", 0, "user")],
            vec![item(&"a".repeat(MAX_ID + 1), 0, "user")],
            (0..=MAX_ITEMS)
                .map(|i| item(&format!("id-{i}"), i as u64, "user"))
                .collect(),
        ] {
            assert!(decode(frame(items)).is_err());
        }
        let mut row = item("a", 0, "user");
        row["text"] = json!("é".repeat(MAX_TEXT / 2 + 1));
        assert!(decode(frame(vec![row.clone()])).is_err());
        row["text"] = json!("no\u{1b}");
        assert!(decode(frame(vec![row])).is_err());
        assert!(
            decode(frame(
                (0..MAX_ITEMS)
                    .map(|i| item(&format!("id-{i}"), i as u64, "user"))
                    .collect()
            ))
            .is_ok()
        );
    }

    #[test]
    fn streamed_input_never_reads_past_one_byte_beyond_the_limit() {
        let mut reader = io::repeat(b' ').take(MAX_TRANSCRIPT_FRAME_BYTES as u64 + 10);
        assert!(SavedTranscript::read_frame(&mut reader, PROJECT, THREAD).is_err());
        assert_eq!(reader.limit(), 9);
        let original = frame(Vec::new());
        let mut bytes = serde_json::to_vec(&original).unwrap();
        bytes.resize(MAX_TRANSCRIPT_FRAME_BYTES, b' ');
        assert!(SavedTranscript::from_frame(&bytes, PROJECT, THREAD).is_ok());
        bytes.push(b' ');
        assert!(SavedTranscript::from_frame(&bytes, PROJECT, THREAD).is_err());
    }
}
