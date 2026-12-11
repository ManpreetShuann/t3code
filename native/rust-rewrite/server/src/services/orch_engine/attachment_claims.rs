//! `AttachmentClaims.claimPendingAttachments` for `message.dispatch`
//! (apps/server/src/orchestration-v2/AttachmentClaims.ts and
//! `ThreadMessageIntake.dispatchCommand`).
//!
//! A client uploads a file to the pending folder, then sends a message that
//! names it. The send copies each pending file into the thread's folder under
//! a fresh id and goes on with the new ids, so the pending source stays for a
//! retry. The copies are removed again when the command is refused, or when
//! the send replayed an earlier one that kept its own.
//!
//! The limits and the duplicate-id rule are checked by [`message_intake`]
//! before it reaches a pending id, so this runs on the refusal it gives there.
//! A document's extracted-text sidecar is copied when the upload has one, but
//! `DocumentText.ensure`, which would extract it, is not ported.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value, json};

use super::{
    command::ServerCommand, commit::DispatchResult, decide_message, errors::Rejection,
    sqlite_store::SqliteEngineStore, store::Store,
};
use crate::services::server_misc::attachments as store_files;

/// The copies a send made in the thread's folder.
#[derive(Default)]
pub(super) struct Claims {
    paths: Vec<PathBuf>,
    replayed: bool,
}

impl Claims {
    /// `releaseUnusedClaims` and `dispatchWasNotAccepted`: the copies go when the
    /// command is refused before it commits, or replays one that kept its own.
    /// A failure that may follow a commit keeps them.
    pub(super) fn settle(self, outcome: &Result<DispatchResult, Rejection>) {
        let release = match outcome {
            Ok(_) => self.replayed,
            Err(Rejection::Dispatch { .. }) => false,
            Err(Rejection::Caused { rejection, .. }) => {
                !matches!(**rejection, Rejection::Dispatch { .. })
            }
            Err(_) => true,
        };
        if release {
            release_all(&self.paths);
        }
    }
}

/// `releaseClaimedAttachments`.
fn release_all(paths: &[PathBuf]) {
    for path in paths {
        let _ = fs::remove_file(path);
        let mut sidecar = path.clone().into_os_string();
        sidecar.push(".txt");
        let _ = fs::remove_file(PathBuf::from(sidecar));
    }
}

fn is_pending(attachment: &Value) -> bool {
    attachment
        .get("id")
        .and_then(Value::as_str)
        .and_then(store_files::parse_thread_segment)
        .as_deref()
        == Some("pending")
}

fn attachments_of(command: &ServerCommand) -> &[Value] {
    command
        .field("attachments")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// `ThreadMessageIntake.dispatchCommand`'s attachment claim around [`decide_message::message_intake`].
pub(super) async fn intake(
    state_dir: &Path,
    store: &SqliteEngineStore,
    command: &ServerCommand,
) -> Result<(ServerCommand, Option<String>, Claims), Rejection> {
    let checked = decide_message::message_intake(state_dir, store, command).await;
    let needs_claim = matches!(checked, Err(Rejection::Unsupported { .. }))
        && command.type_tag() == "message.dispatch"
        && command.field("guestMessageId").is_none()
        && attachments_of(command).iter().any(is_pending);
    if !needs_claim {
        return checked.map(|(command, root)| (command, root, Claims::default()));
    }
    let (claimed, paths) = claim(state_dir, command)?;
    let replayed = store
        .receipt(command.command_id())
        .await
        .is_ok_and(|receipt| receipt.is_some());
    match decide_message::message_intake(state_dir, store, &claimed).await {
        Ok((command, root)) => Ok((command, root, Claims { paths, replayed })),
        Err(rejection) => {
            release_all(&paths);
            Err(rejection)
        }
    }
}

fn text<'a>(attachment: &'a Value, key: &str) -> &'a str {
    attachment
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// `isSvgAttachment`.
fn is_svg(name: &str, mime_type: &str) -> bool {
    let mime = mime_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let generic = matches!(
        mime.as_str(),
        "" | "application/octet-stream"
            | "binary/octet-stream"
            | "application/unknown"
            | "video/mp2t"
            | "video/vnd.dlna.mpeg-tts"
    );
    mime == "image/svg+xml" || (generic && name.to_ascii_lowercase().ends_with(".svg"))
}

/// `attachmentRelativePath`.
fn relative_path(attachment: &Value) -> Option<String> {
    let (id, name) = (text(attachment, "id"), text(attachment, "name"));
    match text(attachment, "type") {
        "image" => Some(store_files::image_relative_path(
            id,
            text(attachment, "mimeType"),
            name,
        )),
        "file" => Some(format!("{id}{}", store_files::file_extension(name))),
        _ => None,
    }
}

/// `claimPendingAttachments`: the command with each pending file claimed, and
/// the paths of the copies. The first failure removes the copies made so far.
fn claim(
    state_dir: &Path,
    command: &ServerCommand,
) -> Result<(ServerCommand, Vec<PathBuf>), Rejection> {
    let directory = store_files::attachments_dir(state_dir);
    let thread_id = command.thread_id().as_str();
    let mut claimed_paths = Vec::new();
    let before = attachments_of(command);
    let mut after = Vec::with_capacity(before.len());
    for attachment in before {
        if !is_pending(attachment) {
            after.push(attachment.clone());
            continue;
        }
        match claim_one(&directory, thread_id, attachment, &mut claimed_paths) {
            Ok(normalized) => after.push(normalized),
            Err(message) => {
                release_all(&claimed_paths);
                return Err(Rejection::Dispatch {
                    command_id: command.command_id().clone(),
                    command_type: command.type_tag().to_owned(),
                }
                .caused(message));
            }
        }
    }
    let mut payload = command.to_payload();
    if let Some(context) = command.field("context") {
        payload["context"] = remap_context(context, before, &after);
    }
    payload["attachments"] = Value::Array(after);
    let claimed = ServerCommand::decode_client(&payload).map_err(|_| Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    });
    match claimed {
        Ok(claimed) => Ok((claimed, claimed_paths)),
        Err(rejection) => {
            release_all(&claimed_paths);
            Err(rejection)
        }
    }
}

fn claim_one(
    directory: &Path,
    thread_id: &str,
    attachment: &Value,
    claimed_paths: &mut Vec<PathBuf>,
) -> Result<Value, String> {
    let name = text(attachment, "name");
    let cannot = |reason: &str| format!("Attachment '{name}' cannot be sent: {reason}.");
    let id = text(attachment, "id");
    // `planAttachmentClaim`.
    if store_files::parse_thread_segment(id).is_none() {
        return Err(cannot("invalid attachment id"));
    }
    if store_files::to_safe_thread_segment(thread_id).is_none() {
        return Err(cannot("invalid thread id"));
    }
    let current = store_files::resolve_path_by_id(directory, id)
        .ok_or_else(|| cannot("attachment not found (removed or expired)"))?;
    let final_id =
        store_files::create_id(thread_id, store_files::parse_file_extension(id).as_deref())
            .ok_or_else(|| cannot("failed to create attachment id"))?;
    let extension = current
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    let final_path =
        store_files::resolve_relative_path(directory, &format!("{final_id}{extension}"))
            .ok_or_else(|| cannot("failed to resolve attachment path"))?;
    let info = fs::metadata(&current).map_err(|_| cannot("attachment not found"))?;
    let size = attachment.get("sizeBytes").and_then(Value::as_f64);
    if size != Some(info.len() as f64) {
        return Err(cannot("stored size does not match"));
    }
    let mime_type = text(attachment, "mimeType");
    let mut normalized: Map<String, Value> = attachment.as_object().cloned().unwrap_or_default();
    normalized.insert("id".into(), json!(final_id));
    if text(attachment, "type") == "file"
        && is_svg(name, mime_type)
        && !name.to_ascii_lowercase().ends_with(".svg")
    {
        normalized.insert("name".into(), json!(format!("{name}.svg")));
    }
    normalized.insert("mimeType".into(), json!(mime_type.to_lowercase()));
    let normalized = Value::Object(normalized);
    let expected = relative_path(&normalized)
        .and_then(|relative| store_files::resolve_relative_path(directory, &relative));
    if expected.as_deref() != Some(final_path.as_path()) {
        return Err(cannot("attachment type does not match the upload"));
    }
    fs::copy(&current, &final_path)
        .map_err(|_| format!("Failed to claim attachment '{name}' for this thread."))?;
    claimed_paths.push(final_path.clone());
    let mut sidecar = current.into_os_string();
    sidecar.push(".txt");
    let sidecar = PathBuf::from(sidecar);
    if sidecar.exists() {
        let mut target = final_path.into_os_string();
        target.push(".txt");
        let target = PathBuf::from(target);
        if fs::copy(&sidecar, &target).is_ok() {
            claimed_paths.push(target);
        }
    }
    Ok(normalized)
}

/// `remapComposerContextAttachments`.
fn remap_context(context: &Value, before: &[Value], after: &[Value]) -> Value {
    let ids: Vec<(&str, &str)> = before
        .iter()
        .zip(after)
        .filter_map(|(old, new)| Some((old.get("id")?.as_str()?, new.get("id")?.as_str()?)))
        .collect();
    let mut context = context.clone();
    if let Some(records) = context.get_mut("records").and_then(Value::as_array_mut) {
        for record in records {
            let is_file = matches!(
                record.get("kind").and_then(Value::as_str),
                Some("image" | "file")
            );
            let target = record
                .get("attachmentId")
                .and_then(Value::as_str)
                .and_then(|current| ids.iter().find(|(old, _)| *old == current))
                .map(|(_, new)| (*new).to_owned());
            if let (true, Some(target)) = (is_file, target) {
                record["attachmentId"] = json!(target);
            }
        }
    }
    context
}
