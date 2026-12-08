//! Produce one offline metadata/text bundle from one approved readonly
//! SQLite snapshot. No file path, routes, mutation, or provider involved.

use std::collections::HashSet;

use rusqlite::Connection;
use serde::Serialize;
use t3_native_protocol::{
    copied_bundle::{self, MAX_BUNDLE_BYTES, MAX_BUNDLE_TRANSCRIPTS},
    persisted_navigation::{PERSISTED_NAVIGATION_MAX_WIRE_BYTES, PersistedNavigationCatalog},
};

use super::{
    db::{StoreError, Stored},
    project_threads_catalog::read_project_threads_in_snapshot,
    thread_text_transcript::{SavedThreadTextTranscript, read_thread_text_in_snapshot},
};

const MAX_TEXT_FRAME_BYTES: usize = 4 * 1024 * 1024 + 4096;
const FRAME_HEADER_BYTES: usize = 5;
const RECORD_LENGTH_BYTES: usize = 4;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ThreadEnvelope<'a> {
    project_id: &'a str,
    transcript: SavedThreadTextTranscript,
}

/// The caller independently approves the project and exact thread roster.
/// Verify catalog membership/title, then produce the given roster order
/// without publishing a partial answer on any refusal.
pub fn read_persisted_copied_project_bundle(
    sql: &Connection,
    project_id: &str,
    thread_ids: &[String],
) -> Stored<Vec<u8>> {
    if !(1..=MAX_BUNDLE_TRANSCRIPTS).contains(&thread_ids.len())
        || !sql.is_readonly("main").map_err(|_| invalid())?
    {
        return Err(invalid());
    }
    let unique: HashSet<&str> = thread_ids.iter().map(String::as_str).collect();
    if unique.len() != thread_ids.len() {
        return Err(invalid());
    }
    let tx = sql.unchecked_transaction().map_err(|_| invalid())?;
    let catalog = read_project_threads_in_snapshot(&tx, project_id)?;
    if thread_ids
        .iter()
        .any(|id| !catalog.threads.iter().any(|row| row.id == *id))
    {
        return Err(invalid());
    }
    let catalog_wire = json_bytes(&catalog, PERSISTED_NAVIGATION_MAX_WIRE_BYTES)?;
    let mut decoder = serde_json::Deserializer::from_slice(&catalog_wire);
    PersistedNavigationCatalog::decode_for_project(&mut decoder, catalog_wire.len(), project_id)
        .map_err(|_| invalid())?;
    decoder.end().map_err(|_| invalid())?;

    let mut budget = MAX_BUNDLE_BYTES
        .checked_sub(FRAME_HEADER_BYTES + RECORD_LENGTH_BYTES + catalog_wire.len())
        .ok_or_else(invalid)?;
    let mut transcripts = Vec::with_capacity(thread_ids.len());
    for id in thread_ids {
        let transcript = read_thread_text_in_snapshot(&tx, project_id, id)?;
        if !catalog.threads.iter().any(|row| {
            row.id == transcript.thread_id
                && row.project_id == project_id
                && row.title == transcript.title
        }) || transcript.thread_id != *id
        {
            return Err(invalid());
        }
        let remaining = budget
            .checked_sub(RECORD_LENGTH_BYTES)
            .ok_or_else(invalid)?;
        let wire = json_bytes(
            &ThreadEnvelope {
                project_id,
                transcript,
            },
            remaining.min(MAX_TEXT_FRAME_BYTES),
        )?;
        budget = remaining - wire.len();
        transcripts.push(wire);
    }
    tx.commit().map_err(|_| invalid())?;
    let frames: Vec<&[u8]> = transcripts.iter().map(Vec::as_slice).collect();
    copied_bundle::encode(&catalog_wire, &frames).map_err(|_| invalid())
}

fn json_bytes(value: &impl Serialize, cap: usize) -> Stored<Vec<u8>> {
    struct Capped {
        cap: usize,
        bytes: Vec<u8>,
    }
    impl std::io::Write for Capped {
        fn write(&mut self, chunk: &[u8]) -> std::io::Result<usize> {
            if chunk.len() > self.cap - self.bytes.len() {
                return Err(std::io::Error::other("bundle limit"));
            }
            self.bytes.extend_from_slice(chunk);
            Ok(chunk.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut out = Capped {
        cap,
        bytes: Vec::new(),
    };
    serde_json::to_writer(&mut out, value).map_err(|_| invalid())?;
    Ok(out.bytes)
}

fn invalid() -> StoreError {
    StoreError("saved copied project bundle unavailable".into())
}
