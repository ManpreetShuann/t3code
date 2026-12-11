//! The attachment store, as apps/server/src/attachmentStore.ts,
//! attachmentPaths.ts and assets/AttachmentUpload.ts keep it: ids that carry
//! their thread segment and file extension, paths that cannot leave the
//! attachments directory, signed upload URLs, and the stale-upload sweep.

use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{signer, wire};

pub const UPLOAD_ROUTE_PREFIX: &str = "/api/attachments/upload";
/// `ATTACHMENT_UPLOAD_URL_TTL_MS` in packages/contracts/src/assets.ts.
const UPLOAD_URL_TTL_MS: i64 = 10 * 60_000;
const PENDING_SEGMENT: &str = "pending";
const PENDING_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
const PARTIAL_UPLOAD_MAX_AGE_MS: i64 = 60 * 60 * 1000;
const SWEEP_INTERVAL_MS: i64 = 15 * 60_000;
const ID_THREAD_SEGMENT_MAX_CHARS: usize = 80;

/// `SAFE_IMAGE_FILE_EXTENSIONS` plus `.bin`, in the original's order.
const FILENAME_EXTENSIONS: [&str; 13] = [
    ".avif", ".bmp", ".gif", ".heic", ".heif", ".ico", ".jpeg", ".jpg", ".png", ".svg", ".tiff",
    ".webp", ".bin",
];

const SAFE_IMAGE_EXTENSIONS: [&str; 12] = [
    ".avif", ".bmp", ".gif", ".heic", ".heif", ".ico", ".jpeg", ".jpg", ".png", ".svg", ".tiff",
    ".webp",
];

/// `IMAGE_EXTENSION_BY_MIME_TYPE`, with the two icon types `effect/http/Mime`
/// resolves to the one safe extension the table omits.
const IMAGE_EXTENSION_BY_MIME_TYPE: [(&str, &str); 13] = [
    ("image/avif", ".avif"),
    ("image/bmp", ".bmp"),
    ("image/gif", ".gif"),
    ("image/heic", ".heic"),
    ("image/heif", ".heif"),
    ("image/jpeg", ".jpg"),
    ("image/jpg", ".jpg"),
    ("image/png", ".png"),
    ("image/svg+xml", ".svg"),
    ("image/tiff", ".tiff"),
    ("image/webp", ".webp"),
    ("image/vnd.microsoft.icon", ".ico"),
    ("image/x-icon", ".ico"),
];

pub fn attachments_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("attachments")
}

/// `NodePath.normalize`, then the original's leading-separator strip.
fn normalize_lexically(raw: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for segment in raw.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                if matches!(parts.last(), Some(&last) if last != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    // A path that climbs out keeps its `..` prefix, which the caller refuses.
    if parts.is_empty() {
        return if raw.starts_with(['/', '\\']) {
            String::new()
        } else {
            ".".to_owned()
        };
    }
    parts.join("/")
}

pub fn normalize_relative_path(raw: &str) -> Option<String> {
    let normalized = normalize_lexically(raw);
    if normalized.is_empty()
        || normalized == "."
        || normalized.starts_with("..")
        || normalized.contains('\0')
    {
        return None;
    }
    Some(normalized)
}

pub fn resolve_relative_path(dir: &Path, relative_path: &str) -> Option<PathBuf> {
    let normalized = normalize_relative_path(relative_path)?;
    let root = absolute(dir);
    let candidate = absolute(&root.join(&normalized));
    if candidate.starts_with(&root) && candidate != root {
        Some(candidate)
    } else {
        None
    }
}

/// `NodePath.resolve` without touching the filesystem.
fn absolute(path: &Path) -> PathBuf {
    let base = if path.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().unwrap_or_default()
    };
    let mut out = base;
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_id_extension(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 10
        && text
            .chars()
            .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit())
}

/// `ATTACHMENT_ID_PATTERN`, case-insensitive: thread segment, UUID, optional
/// file extension.
struct ParsedId {
    segment: String,
    extension: Option<String>,
}

fn parse_id(attachment_id: &str) -> Option<ParsedId> {
    let normalized = normalize_relative_path(attachment_id)?;
    if normalized.contains('/') || normalized.contains('.') {
        return None;
    }
    let lowered = normalized.to_ascii_lowercase();
    let parts: Vec<&str> = lowered.split('-').collect();
    // The UUID holds four hyphens, so the segment ends five groups from the end,
    // or six when an extension follows it.
    for extension_groups in [0_usize, 1] {
        if parts.len() < 5 + extension_groups + 1 {
            continue;
        }
        let uuid_start = parts.len() - 5 - extension_groups;
        if uuid_start == 0 {
            continue;
        }
        let uuid = parts[uuid_start..uuid_start + 5].join("-");
        if !is_uuid(&uuid) {
            continue;
        }
        let segment = parts[..uuid_start].join("-");
        if !is_thread_segment(&segment) {
            continue;
        }
        let extension = if extension_groups == 1 {
            let candidate = parts[parts.len() - 1];
            if !is_id_extension(candidate) {
                continue;
            }
            Some(candidate.to_owned())
        } else {
            None
        };
        return Some(ParsedId { segment, extension });
    }
    None
}

fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    let lengths = [8_usize, 4, 4, 4, 12];
    groups.len() == 5
        && groups.iter().zip(lengths).all(|(group, length)| {
            group.len() == length && group.chars().all(|c| c.is_ascii_hexdigit())
        })
}

/// `ATTACHMENT_ID_THREAD_SEGMENT_PATTERN`: `[a-z0-9_]+(-[a-z0-9_]+)*`.
fn is_thread_segment(text: &str) -> bool {
    !text.is_empty()
        && text.split('-').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

pub fn parse_thread_segment(attachment_id: &str) -> Option<String> {
    parse_id(attachment_id).map(|parsed| parsed.segment)
}

pub fn parse_file_extension(attachment_id: &str) -> Option<String> {
    parse_id(attachment_id).and_then(|parsed| parsed.extension)
}

pub fn to_safe_thread_segment(thread_id: &str) -> Option<String> {
    let lowered = thread_id.trim().to_lowercase();
    let mut replaced = String::new();
    let mut previous_dash = false;
    for character in lowered.chars() {
        let keep = character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || character == '_'
            || character == '-';
        if keep && character != '-' {
            replaced.push(character);
            previous_dash = false;
        } else if !previous_dash {
            replaced.push('-');
            previous_dash = true;
        }
    }
    let trimmed = replaced
        .trim_start_matches(['-', '_'])
        .trim_end_matches(['-', '_']);
    let clipped: String = trimmed.chars().take(ID_THREAD_SEGMENT_MAX_CHARS).collect();
    let segment = clipped.trim_end_matches(['-', '_']).to_owned();
    if segment.is_empty() {
        return None;
    }
    Some(if segment == PENDING_SEGMENT {
        "_pending".to_owned()
    } else {
        segment
    })
}

/// `NodePath.extname`, lowercased, with `.part` and anything unusual folded to
/// `.bin` so a stored file never looks like a partial upload.
pub fn file_extension(file_name: &str) -> String {
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    let extension = match base.rfind('.') {
        Some(index) if index > 0 => base[index..].to_ascii_lowercase(),
        _ => String::new(),
    };
    let body = extension.strip_prefix('.').unwrap_or("");
    if extension == ".part" || !is_id_extension(body) {
        ".bin".to_owned()
    } else {
        extension
    }
}

fn id_extension_suffix(extension: Option<&str>) -> String {
    match extension {
        None => String::new(),
        Some(extension) => {
            let normalized = extension.trim_start_matches('.').to_ascii_lowercase();
            if is_id_extension(&normalized) {
                format!("-{normalized}")
            } else {
                "-bin".to_owned()
            }
        }
    }
}

pub fn create_pending_id(extension: Option<&str>) -> String {
    format!(
        "{PENDING_SEGMENT}-{}{}",
        uuid::Uuid::new_v4(),
        id_extension_suffix(extension)
    )
}

/// `createAttachmentId`: a fresh id in the thread's folder.
pub fn create_id(thread_id: &str, extension: Option<&str>) -> Option<String> {
    let segment = to_safe_thread_segment(thread_id)?;
    Some(format!(
        "{segment}-{}{}",
        uuid::Uuid::new_v4(),
        id_extension_suffix(extension)
    ))
}

pub fn create_deterministic_id(thread_id: &str, stable_key: &str) -> Option<String> {
    let segment = to_safe_thread_segment(thread_id)?;
    // `JSON.stringify([threadId, stableKey])`, which only needs quote escaping
    // for the ids this reaches.
    let encoded = format!("[{},{}]", json_string(thread_id), json_string(stable_key));
    let digest = hex::encode(Sha256::digest(encoded.as_bytes()));
    let hash = &digest[..32];
    Some(format!(
        "{segment}-{}-{}-{}-{}-{}",
        &hash[0..8],
        &hash[8..12],
        &hash[12..16],
        &hash[16..20],
        &hash[20..32]
    ))
}

fn json_string(value: &str) -> String {
    Value::String(value.to_owned()).to_string()
}

pub fn chat_attachment_stable_key(message_id: &str, index: usize, bytes: &[u8]) -> String {
    format!(
        "{message_id}:{index}:{}",
        hex::encode(Sha256::digest(bytes))
    )
}

pub fn infer_image_extension(mime_type: &str, file_name: Option<&str>) -> String {
    let key = mime_type.to_ascii_lowercase();
    if let Some((_, extension)) = IMAGE_EXTENSION_BY_MIME_TYPE
        .iter()
        .find(|(candidate, _)| *candidate == key)
    {
        return (*extension).to_owned();
    }
    let name = file_name.unwrap_or("").trim();
    if let Some(index) = name.rfind('.') {
        let candidate = name[index..].to_ascii_lowercase();
        let body = candidate.strip_prefix('.').unwrap_or("");
        if !body.is_empty()
            && body.len() <= 8
            && body.chars().all(|c| c.is_ascii_alphanumeric())
            && SAFE_IMAGE_EXTENSIONS.contains(&candidate.as_str())
        {
            return candidate;
        }
    }
    ".bin".to_owned()
}

/// An image attachment's file name, as `attachmentRelativePath` builds it.
pub fn image_relative_path(attachment_id: &str, mime_type: &str, name: &str) -> String {
    format!(
        "{attachment_id}{}",
        infer_image_extension(mime_type, Some(name))
    )
}

/// The stored file for an id, trying the id's own extension first and then
/// every safe one, like the original's existence probe.
pub fn resolve_path_by_id(dir: &Path, attachment_id: &str) -> Option<PathBuf> {
    resolve_by_id(dir, attachment_id, Path::is_file)
}

/// `resolveAttachmentPathById` with its `existsSync` probe, which also finds
/// a directory, for a caller that removes what it finds.
pub fn probe_path_by_id(dir: &Path, attachment_id: &str) -> Option<PathBuf> {
    resolve_by_id(dir, attachment_id, Path::exists)
}

fn resolve_by_id(dir: &Path, attachment_id: &str, present: fn(&Path) -> bool) -> Option<PathBuf> {
    let normalized = normalize_relative_path(attachment_id)?;
    if normalized.contains('/') || normalized.contains('.') {
        return None;
    }
    if let Some(extension) = parse_file_extension(&normalized) {
        let path = resolve_relative_path(dir, &format!("{normalized}.{extension}"))?;
        return present(&path).then_some(path);
    }
    FILENAME_EXTENSIONS.iter().find_map(|extension| {
        let path = resolve_relative_path(dir, &format!("{normalized}{extension}"))?;
        present(&path).then_some(path)
    })
}

static LAST_SWEEP: LazyLock<Mutex<HashMap<PathBuf, i64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn due_for_sweep(dir: &Path, now_ms: i64) -> bool {
    let mut last = LAST_SWEEP.lock().expect("sweep clock");
    match last.get(dir) {
        Some(previous) if now_ms - previous < SWEEP_INTERVAL_MS => false,
        _ => {
            last.insert(dir.to_path_buf(), now_ms);
            true
        }
    }
}

/// Deletes pending uploads older than a day and `.part` files older than an
/// hour; a stored thread attachment is never swept.
pub fn sweep_stale_pending(dir: &Path, now_ms: i64) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut deleted = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_partial = name.ends_with(".part");
        if !is_partial {
            let base = match name.strip_suffix(".txt") {
                Some(stripped) if stripped.contains('.') => stripped.to_owned(),
                _ => name.clone(),
            };
            let Some(attachment_id) = parse_id_from_relative_path(&base) else {
                continue;
            };
            if parse_thread_segment(&attachment_id).as_deref() != Some(PENDING_SEGMENT) {
                continue;
            }
        }
        let Some(resolved) = resolve_relative_path(dir, &name) else {
            continue;
        };
        let max_age = if is_partial {
            PARTIAL_UPLOAD_MAX_AGE_MS
        } else {
            PENDING_MAX_AGE_MS
        };
        let Some(modified) = std::fs::metadata(&resolved)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        else {
            continue;
        };
        if now_ms - modified.as_millis() as i64 > max_age && std::fs::remove_file(&resolved).is_ok()
        {
            deleted += 1;
        }
    }
    deleted
}

fn parse_id_from_relative_path(relative_path: &str) -> Option<String> {
    let normalized = normalize_relative_path(relative_path)?;
    if normalized.contains('/') {
        return None;
    }
    let index = normalized.rfind('.')?;
    if index == 0 {
        return None;
    }
    let id = &normalized[..index];
    (!id.is_empty() && !id.contains('.')).then(|| id.to_owned())
}

pub struct UploadRequest {
    pub kind: &'static str,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: i64,
}

/// `PROVIDER_SEND_TURN_SUPPORTED_IMAGE_MIME_TYPES` and the two size ceilings.
const SUPPORTED_IMAGE_MIME_TYPES: [&str; 4] =
    ["image/gif", "image/jpeg", "image/png", "image/webp"];
const MAX_IMAGE_BYTES: i64 = 10 * 1024 * 1024;
const MAX_FILE_BYTES: i64 = 50 * 1024 * 1024;

pub fn decode_upload_request(payload: &Value) -> Result<UploadRequest, String> {
    let fields = wire::object(payload, "payload")?;
    let kind = match fields.get("type") {
        None | Some(Value::Null) => "image",
        Some(Value::String(text)) if text == "image" => "image",
        Some(Value::String(text)) if text == "file" => "file",
        Some(_) => return Err("type must be \"image\" or \"file\"".to_owned()),
    };
    let name = wire::trimmed_non_empty(fields.get("name"), "name")?;
    wire::max_length(&name, 255, "name")?;
    let mime_type = wire::trimmed_non_empty(fields.get("mimeType"), "mimeType")?;
    let size_bytes = wire::non_negative_int(fields.get("sizeBytes"), "sizeBytes")?;
    if kind == "image" {
        if !SUPPORTED_IMAGE_MIME_TYPES.contains(&mime_type.as_str()) {
            return Err("mimeType must be a supported image type".to_owned());
        }
        if !(1..=MAX_IMAGE_BYTES).contains(&size_bytes) {
            return Err(format!("sizeBytes must be between 1 and {MAX_IMAGE_BYTES}"));
        }
    } else {
        wire::max_length(&mime_type, 100, "mimeType")?;
        if !(1..=MAX_FILE_BYTES).contains(&size_bytes) {
            return Err(format!("sizeBytes must be between 1 and {MAX_FILE_BYTES}"));
        }
    }
    Ok(UploadRequest {
        kind,
        name,
        mime_type,
        size_bytes,
    })
}

/// `isSvgAttachment`: a file upload whose type or name says SVG.
fn is_svg_attachment(request: &UploadRequest) -> bool {
    let mime = request
        .mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    mime == "image/svg+xml" || request.name.to_ascii_lowercase().ends_with(".svg")
}

pub fn issue_upload_url(state_dir: &Path, request: &UploadRequest) -> Result<Value, String> {
    let dir = attachments_dir(state_dir);
    let now_ms = wire::now_millis();
    if due_for_sweep(&dir, now_ms) {
        sweep_stale_pending(&dir, now_ms);
    }
    let name = if request.kind == "file"
        && is_svg_attachment(request)
        && !request.name.to_ascii_lowercase().ends_with(".svg")
    {
        format!("{}.svg", request.name)
    } else {
        request.name.clone()
    };
    let attachment_id = create_pending_id(
        if request.kind == "file" {
            Some(file_extension(&name))
        } else {
            None
        }
        .as_deref(),
    );
    let expires_at = now_ms + UPLOAD_URL_TTL_MS;
    let claims = json!({
        "version": 1,
        "kind": "attachment-upload",
        "type": request.kind,
        "attachmentId": attachment_id,
        "name": name,
        "mimeType": request.mime_type,
        "sizeBytes": request.size_bytes,
        "expiresAt": expires_at,
    });
    let encoded = signer::base64_url_encode(claims.to_string().as_bytes());
    let signature = signer::sign(state_dir, &encoded)?;
    Ok(json!({
        "attachmentId": attachment_id,
        "relativeUrl": format!("{UPLOAD_ROUTE_PREFIX}/{encoded}.{signature}"),
        "expiresAt": expires_at,
    }))
}

/// Only a pending upload is deletable; a stored thread attachment is not.
pub fn delete_pending(state_dir: &Path, attachment_id: &str) {
    if parse_thread_segment(attachment_id).as_deref() != Some(PENDING_SEGMENT) {
        return;
    }
    let dir = attachments_dir(state_dir);
    let Some(path) = resolve_path_by_id(&dir, attachment_id) else {
        return;
    };
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension(format!(
        "{}.txt",
        path.extension().unwrap_or_default().to_string_lossy()
    )));
}

pub struct UploadChatAttachment {
    pub name: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub data_url: String,
}

pub struct PersistRequest {
    pub thread_id: String,
    pub message_id: String,
    pub attachments: Vec<UploadChatAttachment>,
}

const MAX_IMAGE_DATA_URL_CHARS: usize = 14_000_000;

pub fn decode_persist_request(payload: &Value) -> Result<PersistRequest, String> {
    let fields = wire::object(payload, "payload")?;
    let thread_id = wire::id(fields.get("threadId"), "threadId")?;
    let message_id = wire::id(fields.get("messageId"), "messageId")?;
    let mut attachments = Vec::new();
    for (index, entry) in wire::array(fields.get("attachments"), "attachments")?
        .iter()
        .enumerate()
    {
        let fields = wire::object(entry, &format!("attachments[{index}]"))?;
        if wire::literal(fields.get("type"), &["image"], "type")? != "image" {
            return Err("type must be \"image\"".to_owned());
        }
        let name = wire::trimmed_non_empty(fields.get("name"), "name")?;
        wire::max_length(&name, 255, "name")?;
        let mime_type = wire::trimmed_non_empty(fields.get("mimeType"), "mimeType")?;
        wire::max_length(&mime_type, 100, "mimeType")?;
        if !mime_type.to_ascii_lowercase().starts_with("image/") {
            return Err("mimeType must name an image type".to_owned());
        }
        let size_bytes = wire::non_negative_int(fields.get("sizeBytes"), "sizeBytes")?;
        if size_bytes > MAX_IMAGE_BYTES {
            return Err(format!("sizeBytes must be at most {MAX_IMAGE_BYTES}"));
        }
        let data_url = wire::trimmed_non_empty(fields.get("dataUrl"), "dataUrl")?;
        wire::max_length(&data_url, MAX_IMAGE_DATA_URL_CHARS, "dataUrl")?;
        attachments.push(UploadChatAttachment {
            name,
            mime_type,
            size_bytes,
            data_url,
        });
    }
    Ok(PersistRequest {
        thread_id,
        message_id,
        attachments,
    })
}

/// `parseBase64DataUrl`: the MIME type and payload of a base64 data URL.
pub fn parse_base64_data_url(data_url: &str) -> Option<(String, String)> {
    let trimmed = data_url.trim();
    if trimmed.len() < 5 || !trimmed[..5].eq_ignore_ascii_case("data:") {
        return None;
    }
    let comma = trimmed.find(',')?;
    let header = &trimmed[5..comma];
    if header.is_empty() {
        return None;
    }
    let parts: Vec<&str> = header
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() < 2 || !parts.last()?.eq_ignore_ascii_case("base64") {
        return None;
    }
    let mime_type = parts.first()?.to_ascii_lowercase();
    if mime_type.is_empty() {
        return None;
    }
    let payload = &trimmed[comma + 1..];
    let mut base64 = String::with_capacity(payload.len());
    for character in payload.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=') {
            base64.push(character);
        } else if !matches!(character, '\t' | '\n' | '\u{c}' | '\r' | ' ') {
            return None;
        }
    }
    if base64.is_empty() || !base64.len().is_multiple_of(4) {
        return None;
    }
    if let Some(first_pad) = base64.find('=')
        && (base64.len() - first_pad > 2 || base64[first_pad..].chars().any(|c| c != '='))
    {
        return None;
    }
    Some((mime_type, base64))
}

pub enum PersistOutcome {
    Persisted(Vec<Value>),
    Failed(String),
}

pub fn persist_chat_attachments(state_dir: &Path, request: &PersistRequest) -> PersistOutcome {
    let dir = attachments_dir(state_dir);
    let mut persisted = Vec::new();
    for (index, attachment) in request.attachments.iter().enumerate() {
        let Some((mime_type, base64)) = parse_base64_data_url(&attachment.data_url) else {
            return PersistOutcome::Failed(format!(
                "Attachment {} has an invalid image payload.",
                attachment.name
            ));
        };
        if mime_type != attachment.mime_type.to_lowercase() {
            return PersistOutcome::Failed(format!(
                "Attachment {} has an invalid image payload.",
                attachment.name
            ));
        }
        let Ok(bytes) = STANDARD.decode(&base64) else {
            return PersistOutcome::Failed(format!(
                "Attachment {} is not valid base64.",
                attachment.name
            ));
        };
        if bytes.len() as i64 != attachment.size_bytes {
            return PersistOutcome::Failed(format!(
                "Attachment {} size does not match its payload.",
                attachment.name
            ));
        }
        let Some(id) = create_deterministic_id(
            &request.thread_id,
            &chat_attachment_stable_key(&request.message_id, index, &bytes),
        ) else {
            return PersistOutcome::Failed(
                "Could not allocate an attachment identifier.".to_owned(),
            );
        };
        let relative = image_relative_path(&id, &attachment.mime_type, &attachment.name);
        let written = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(dir.join(&relative), &bytes));
        if written.is_err() {
            return PersistOutcome::Failed(format!(
                "Could not persist attachment {}.",
                attachment.name
            ));
        }
        persisted.push(json!({
            "type": "image",
            "id": id,
            "name": attachment.name,
            "mimeType": attachment.mime_type,
            "sizeBytes": attachment.size_bytes,
        }));
    }
    PersistOutcome::Persisted(persisted)
}

/// A pending upload's age, for the sweep's tests.
pub fn set_modified(path: &Path, age: Duration) {
    let at = SystemTime::now() - age;
    let _ = std::fs::File::open(path).map(|file| file.set_modified(at));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pinned packages/contracts/src/assets.ts keeps the visible name and
    /// upload kind separate, and attachmentStore.ts keys retries by bytes.
    /// This uses only synthetic JSON and opaque in-memory bytes. It never
    /// mints an upload URL, resolves a path, or touches the attachment store.
    #[test]
    fn attachment_metadata_preserves_visible_name_and_stable_key_without_io() {
        let implicit_image = json!({
            "name": "Résumé Cover.PNG",
            "mimeType": "image/png",
            "sizeBytes": MAX_IMAGE_BYTES
        });
        let image = decode_upload_request(&implicit_image).unwrap();
        assert_eq!(
            (
                image.kind,
                image.name.as_str(),
                image.mime_type.as_str(),
                image.size_bytes
            ),
            ("image", "Résumé Cover.PNG", "image/png", MAX_IMAGE_BYTES)
        );
        let mut untrimmed = implicit_image.clone();
        untrimmed["name"] = json!("  Résumé Cover.PNG  ");
        assert!(decode_upload_request(&untrimmed).is_err());
        let mut oversized_image = implicit_image;
        oversized_image["sizeBytes"] = json!(MAX_IMAGE_BYTES + 1);
        assert!(decode_upload_request(&oversized_image).is_err());

        let full_name = format!("{}.txt", "a".repeat(251));
        let mut file_meta = json!({
            "type": "file",
            "name": full_name,
            "mimeType": "text/plain",
            "sizeBytes": MAX_FILE_BYTES
        });
        let file = decode_upload_request(&file_meta).unwrap();
        assert_eq!(
            (file.kind, file.name.as_str(), file.size_bytes),
            ("file", full_name.as_str(), MAX_FILE_BYTES)
        );
        file_meta["name"] = json!(format!("a{full_name}"));
        assert!(decode_upload_request(&file_meta).is_err());
        file_meta["name"] = json!(full_name);
        file_meta["sizeBytes"] = json!(MAX_FILE_BYTES + 1);
        assert!(decode_upload_request(&file_meta).is_err());

        let bytes = b"synthetic caption bytes";
        let key = chat_attachment_stable_key("message-1", 0, bytes);
        assert_eq!(
            key,
            "message-1:0:213f90f12062e28c761c8f33207fbca8a32f6fac3925c5a5cea03848b2ff0d70"
        );
        let id = |key: &str| create_deterministic_id("Preview Thread", key).unwrap();
        assert_eq!(
            id(&key),
            "preview-thread-e4d1a8ad-2179-9bd5-185b-23fdd0cc5b72"
        );
        assert_eq!(
            id(&key),
            id(&chat_attachment_stable_key("message-1", 0, bytes))
        );
        assert_ne!(
            id(&key),
            id(&chat_attachment_stable_key("message-1", 1, bytes))
        );
        assert_ne!(
            id(&key),
            id(&chat_attachment_stable_key("message-1", 0, b"other bytes"))
        );
    }
}
