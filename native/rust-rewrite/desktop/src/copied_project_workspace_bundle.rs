//! Explicitly scoped input assembly for the copied-project example.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};

use t3_native_desktop::{persisted_navigation::Navigation, persisted_transcript::SavedTranscript};
use t3_native_protocol::copied_bundle::{MAX_BUNDLE_BYTES, decode};

pub(super) const MAX_APPROVED_THREADS: usize = 4;
const INVALID: &str = "The copied project bundle did not match its approved roster.";

pub(super) type Transcripts = BTreeMap<String, SavedTranscript>;

pub(super) fn read_bundle(
    reader: impl Read,
    project: &str,
    roster: &[String],
) -> Result<(Navigation, Transcripts), &'static str> {
    if !(1..=MAX_APPROVED_THREADS).contains(&roster.len())
        || roster.iter().collect::<BTreeSet<_>>().len() != roster.len()
    {
        return Err(INVALID);
    }
    let mut bytes = Vec::new();
    reader
        .take(MAX_BUNDLE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| INVALID)?;
    let (catalog, frames) = decode(&bytes, roster.len())?;
    let navigation = Navigation::from_frame(catalog, project)?;
    let mut transcripts = BTreeMap::new();
    for (id, frame) in roster.iter().zip(frames) {
        let row = navigation
            .threads()
            .iter()
            .find(|thread| thread.id() == id)
            .ok_or(INVALID)?;
        let transcript = SavedTranscript::from_frame(frame, project, id)?;
        if row.title() != transcript.title() {
            return Err(INVALID);
        }
        transcripts.insert(id.clone(), transcript);
    }
    if transcripts.len() != roster.len() {
        return Err(INVALID);
    }
    Ok((navigation, transcripts))
}

pub(super) fn selected_transcript<'a>(
    model: &Navigation,
    transcripts: &'a Transcripts,
) -> Option<&'a SavedTranscript> {
    transcripts.get(model.selected_thread()?.id())
}

pub(super) fn check_bundle(
    model: &mut Navigation,
    transcripts: &Transcripts,
) -> Result<(), &'static str> {
    let mut targets = transcripts.keys().cloned().collect::<Vec<_>>();
    if let Some(title_only) = model
        .threads()
        .iter()
        .find(|thread| !transcripts.contains_key(thread.id()))
    {
        targets.push(title_only.id().into());
    }
    let present = |model: &Navigation, id: &str| {
        model.selected_thread().is_some_and(|row| row.id() == id)
            && selected_transcript(model, transcripts).map(SavedTranscript::thread_id)
                == transcripts.get(id).map(SavedTranscript::thread_id)
    };
    if targets.is_empty() || selected_transcript(model, transcripts).is_some() {
        return Err(INVALID);
    }
    for id in &targets {
        if !model.select_thread(id) || !present(model, id) {
            return Err(INVALID);
        }
    }
    for id in targets.iter().rev().skip(1) {
        if !model.back() || !present(model, id) {
            return Err(INVALID);
        }
    }
    if !model.back() || model.selected_thread().is_some() {
        return Err(INVALID);
    }
    for id in &targets {
        if !model.forward() || !present(model, id) {
            return Err(INVALID);
        }
    }
    if !model.select_project() || selected_transcript(model, transcripts).is_some() {
        return Err(INVALID);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn packet(frames: &[Value]) -> Vec<u8> {
        let mut output = b"T3CB\x01".to_vec();
        for frame in frames {
            let bytes = serde_json::to_vec(frame).unwrap();
            output.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            output.extend(bytes);
        }
        output
    }

    fn catalog() -> Value {
        json!({"project":{"id":"p","title":"Approved"},"threads":[
            {"id":"a","projectId":"p","title":"Same"},
            {"id":"b","projectId":"p","title":"Same"},
            {"id":"titles-only","projectId":"p","title":"Same"}
        ]})
    }

    fn transcript(id: &str, text: &str) -> Value {
        json!({"projectId":"p","transcript":{
            "threadId":id,"title":"Same","updatedAt":"2026-12-08T10:00:00Z",
            "items":[{"itemId":"item","messageId":"message","ordinal":0,"role":"user","text":text}]
        }})
    }

    #[test]
    fn selected_text_is_exact_through_scope_navigation_and_never_reuses_a_prior_pane() {
        let data = packet(&[
            catalog(),
            transcript("a", "first literal"),
            transcript("b", "second literal"),
        ]);
        let (mut model, texts) = read_bundle(&data[..], "p", &["a".into(), "b".into()]).unwrap();
        assert!(check_bundle(&mut model, &texts).is_ok());
        assert!(model.select_thread("b"));
        assert_eq!(
            selected_transcript(&model, &texts).unwrap().items()[0].text(),
            "second literal"
        );
        assert!(model.select_thread("a"));
        assert_eq!(
            selected_transcript(&model, &texts).unwrap().items()[0].text(),
            "first literal"
        );
        assert!(model.select_thread("titles-only"));
        assert!(selected_transcript(&model, &texts).is_none());
        assert!(model.back());
        assert_eq!(
            selected_transcript(&model, &texts).unwrap().thread_id(),
            "a"
        );
        assert!(model.forward());
        assert!(selected_transcript(&model, &texts).is_none());
    }

    #[test]
    fn roster_does_not_follow_frame_order_or_names_and_rejects_uncataloged_text() {
        let valid = packet(&[catalog(), transcript("a", "text"), transcript("b", "text")]);
        for roster in [
            vec!["b".into(), "a".into()],
            vec!["a".into(), "a".into()],
            vec![],
            vec!["a".into()],
        ] {
            assert!(read_bundle(&valid[..], "p", &roster).is_err());
        }
        let foreign = packet(&[catalog(), transcript("out-of-catalog", "text")]);
        assert!(read_bundle(&foreign[..], "p", &["out-of-catalog".into()]).is_err());
        assert!(read_bundle(&valid[..], "another-project", &["a".into(), "b".into()]).is_err());
    }
}
