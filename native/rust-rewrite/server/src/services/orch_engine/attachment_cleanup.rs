//! The `attachment.cleanup` effect: the `EffectWorker` case and
//! `ResourceCleanupService.cleanupAttachments`.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::Value;

use crate::services::orchestration::db::Stored;
use crate::services::server_misc::attachments;

/// The `attachment.cleanup` case of `OrchestrationEffectExecutorV2.execute`:
/// with `skipReferenced`, a file `referenced` still lists stays.
pub fn run(
    attachments_dir: &Path,
    arguments: &serde_json::Map<String, Value>,
    referenced: impl FnOnce(&[&str]) -> Result<HashSet<String>, String>,
) -> Result<(), String> {
    let ids: Vec<&str> = arguments
        .get("attachmentIds")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let referenced = if arguments.get("skipReferenced") == Some(&Value::Bool(true)) {
        referenced(&ids)?
    } else {
        HashSet::new()
    };
    let kept: Vec<&str> = ids
        .into_iter()
        .filter(|id| !referenced.contains(*id))
        .collect();
    cleanup_attachments(attachments_dir, &kept)
}

/// `ResourceCleanupService.cleanupAttachments`: the stored file and its
/// `.txt` sidecar, each removed with `force`, so a missing one is not an
/// error.
pub fn cleanup_attachments(dir: &Path, attachment_ids: &[&str]) -> Result<(), String> {
    for attachment_id in attachment_ids {
        let Some(path) = attachments::resolve_path_by_id(dir, attachment_id).or_else(|| {
            attachments::parse_file_extension(attachment_id).and_then(|extension| {
                attachments::resolve_relative_path(dir, &format!("{attachment_id}.{extension}"))
            })
        }) else {
            continue;
        };
        let mut sidecar = path.clone().into_os_string();
        sidecar.push(".txt");
        remove_forced(&path)
            .and_then(|()| remove_forced(&PathBuf::from(sidecar)))
            .map_err(|error| format!("attachment {attachment_id}: {error}"))?;
    }
    Ok(())
}

/// `FileSystem.remove(path, { force: true })`, which is `rm` without
/// `recursive`: a directory is still an error.
fn remove_forced(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// `ProjectionStore.getThreadAttachmentIds(threadId, { includeShownByLiveFork:
/// true })`, the set `skipReferenced` keeps. With that option the original
/// reads every run of the thread and no fork source, so this is its messages',
/// answers', rendered pages' and waiting guest messages' files.
///
/// Rendered pages are matched by the id appearing in the item, not through
/// the original's tool-output reader: that keeps a superset, so a file the
/// reader would drop as oversized or failed is kept rather than deleted.
pub fn thread_attachment_ids(
    sql: &Connection,
    thread_id: &str,
    candidates: &[&str],
) -> Stored<HashSet<String>> {
    let mut ids = HashSet::new();
    let mut collect = |query: &str| -> Stored<()> {
        let mut statement = sql.prepare(query)?;
        let rows = statement.query_map([thread_id], |row| row.get::<_, Option<String>>(0))?;
        for id in rows {
            ids.extend(id?);
        }
        Ok(())
    };
    collect(
        "SELECT DISTINCT json_extract(attachment.value, '$.id') AS id
         FROM orchestration_v2_projection_messages AS message,
           json_each(message.payload_json, '$.attachments') AS attachment
         WHERE message.thread_id = ?1",
    )?;
    collect(
        "SELECT DISTINCT json_extract(attachment.value, '$.id') AS id
         FROM orchestration_v2_projection_turn_items AS item,
           json_each(item.payload_json, '$.questionAnswer.attachmentsByQuestionId') AS question,
           json_each(question.value) AS attachment
         WHERE item.thread_id = ?1
           AND item.type = 'user_input_request'",
    )?;
    collect(
        "SELECT DISTINCT json_extract(attachment.value, '$.id') AS id
         FROM orchestration_v2_projection_threads AS thread,
           json_each(thread.payload_json, '$.guestShare.messages') AS message,
           json_each(message.value, '$.attachments') AS attachment
         WHERE thread.thread_id = ?1
           AND json_extract(message.value, '$.status') = 'pending'",
    )?;
    if let Some(segment) = attachments::to_safe_thread_segment(thread_id) {
        let mut statement = sql.prepare(
            "SELECT item.payload_json
             FROM orchestration_v2_projection_turn_items AS item
             WHERE item.thread_id = ?1
               AND item.type = 'dynamic_tool'
               AND (item.payload_json LIKE '%htmlRender%'
                 OR item.payload_json LIKE '%t3McpApp%'
                 OR item.payload_json LIKE '%preview_recording_stop%')",
        )?;
        let renders = statement
            .query_map([thread_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for id in candidates {
            if attachments::parse_thread_segment(id).as_deref() == Some(segment.as_str())
                && renders.iter().any(|payload| payload.contains(id))
            {
                ids.insert((*id).to_owned());
            }
        }
    }
    Ok(ids)
}
