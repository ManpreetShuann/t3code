//! `POST /api/attachments/upload/*`, as apps/server/src/http.ts
//! `layerAttachmentUploadRoute` and
//! apps/server/src/assets/AttachmentUpload.ts `validateAttachmentUploadToken`
//! and `storeAttachmentUpload` serve it. The signed claim in the path is the
//! whole authorization, as in the original, and it also fixes the stored id,
//! the file name, the type and the exact byte count.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use axum::{
    body::{Body, to_bytes},
    extract::{Path as RoutePath, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::HttpRoutes;
use crate::services::server_misc::{attachments, signer};

struct Claims {
    kind: String,
    attachment_id: String,
    name: String,
    mime_type: String,
    size_bytes: u64,
}

/// `AttachmentUploadClaims`, whose `type` defaults to `image`.
fn decode(payload: &[u8], now_ms: i64) -> Option<Claims> {
    let claims: Value = serde_json::from_slice(payload).ok()?;
    let fields = claims.as_object()?;
    if fields.get("version") != Some(&Value::from(1))
        || fields.get("kind") != Some(&Value::from("attachment-upload"))
    {
        return None;
    }
    let kind = match fields.get("type") {
        None | Some(Value::Null) => "image".to_owned(),
        Some(Value::String(text)) if text == "image" || text == "file" => text.clone(),
        Some(_) => return None,
    };
    let text = |key: &str| match fields.get(key) {
        Some(Value::String(value)) => Some(value.clone()),
        _ => None,
    };
    let size_bytes = fields.get("sizeBytes")?.as_u64()?;
    if fields.get("expiresAt")?.as_i64()? <= now_ms {
        return None;
    }
    Some(Claims {
        kind,
        attachment_id: text("attachmentId")?,
        name: text("name")?,
        mime_type: text("mimeType")?,
        size_bytes,
    })
}

/// `validateAttachmentUploadToken`: two segments exactly, a valid signature,
/// and a claim that has not expired.
fn validate(state_dir: &Path, token: &str, now_ms: i64) -> Option<Claims> {
    let mut segments = token.split('.');
    let encoded = segments.next()?;
    let signature = segments.next()?;
    if encoded.is_empty() || signature.is_empty() || segments.next().is_some() {
        return None;
    }
    if !signer::verify(state_dir, encoded, signature).ok()? {
        return None;
    }
    decode(&signer::base64_url_decode(encoded)?, now_ms)
}

enum Stored {
    Ok,
    Refused { status: StatusCode, detail: String },
}

/// `storeAttachmentUpload`: write a private part file, then publish it by hard
/// link so an upload and its cached text stay immutable.
fn store(state_dir: &Path, claims: &Claims, body: &[u8]) -> Stored {
    let refused = |status: StatusCode, detail: String| Stored::Refused { status, detail };
    if body.len() as u64 != claims.size_bytes {
        return refused(
            StatusCode::BAD_REQUEST,
            format!(
                "Body was {} bytes, expected {}.",
                body.len(),
                claims.size_bytes
            ),
        );
    }
    let extension = if claims.kind == "file" {
        attachments::file_extension(&claims.name)
    } else {
        attachments::infer_image_extension(&claims.mime_type, Some(&claims.name))
    };
    let relative_path = format!("{}{extension}", claims.attachment_id);
    let dir = attachments::attachments_dir(state_dir);
    let part_relative = format!("{relative_path}.{}.part", uuid::Uuid::new_v4());
    let (Some(final_path), Some(part_path)) = (
        attachments::resolve_relative_path(&dir, &relative_path),
        attachments::resolve_relative_path(&dir, &part_relative),
    ) else {
        return refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to resolve attachment path.".to_owned(),
        );
    };
    let outcome = write_and_publish(&final_path, &part_path, body);
    let _ = fs::remove_file(&part_path);
    outcome
}

fn write_and_publish(final_path: &Path, part_path: &Path, body: &[u8]) -> Stored {
    let failed = || Stored::Refused {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        detail: "Failed to persist upload.".to_owned(),
    };
    let Some(parent) = final_path.parent() else {
        return failed();
    };
    if fs::create_dir_all(parent).is_err() {
        return failed();
    }
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(part_path)?;
        file.write_all(body)?;
        file.sync_all()
    })();
    if written.is_err() {
        return failed();
    }
    match fs::hard_link(part_path, final_path) {
        Ok(()) => Stored::Ok,
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => failed(),
        // Published already: the same bytes are the same upload, anything else
        // is a collision the client must hear about.
        Err(_) => {
            let already_uploaded = Stored::Refused {
                status: StatusCode::CONFLICT,
                detail: "Attachment already uploaded.".to_owned(),
            };
            match fs::read(final_path) {
                Err(_) => failed(),
                Ok(existing) if existing.len() != body.len() => already_uploaded,
                Ok(existing) if Sha256::digest(&existing) != Sha256::digest(body) => {
                    already_uploaded
                }
                Ok(_) => Stored::Ok,
            }
        }
    }
}

/// `Number.isInteger(Number(header))`, which also refuses a header that is not
/// a number at all.
fn content_length_matches(header: Option<&str>, size_bytes: u64) -> bool {
    match header {
        None => true,
        Some(value) => value
            .trim()
            .parse::<f64>()
            .is_ok_and(|parsed| parsed.fract() == 0.0 && parsed == size_bytes as f64),
    }
}

pub async fn post(
    State(state): State<HttpRoutes>,
    RoutePath(token): RoutePath<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let not_found = || {
        (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain")],
            "Not Found",
        )
            .into_response()
    };
    if token.is_empty() {
        return not_found();
    }
    let state_dir: PathBuf = state.state_dir.clone();
    let probe = state_dir.clone();
    let claims = tokio::task::spawn_blocking(move || validate(&probe, &token, super::now_millis()))
        .await
        .ok()
        .flatten();
    let Some(claims) = claims else {
        return not_found();
    };
    if !content_length_matches(
        headers
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok()),
        claims.size_bytes,
    ) {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain")],
            "Content-Length must match the upload size.",
        )
            .into_response();
    }
    // The claim's own byte count caps the read, as the original's
    // `Stream.takeWhile` caps its write.
    let Ok(bytes) = to_bytes(body, claims.size_bytes as usize + 1).await else {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain")],
            format!(
                "Body was more than {} bytes, expected {}.",
                claims.size_bytes, claims.size_bytes
            ),
        )
            .into_response();
    };
    let stored = tokio::task::spawn_blocking(move || store(&state_dir, &claims, &bytes)).await;
    match stored {
        Ok(Stored::Ok) => StatusCode::NO_CONTENT.into_response(),
        Ok(Stored::Refused { status, detail }) => {
            (status, [(header::CONTENT_TYPE, "text/plain")], detail).into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "text/plain")],
            "Failed to persist upload.",
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::content_length_matches;

    #[test]
    fn a_content_length_header_must_be_the_claimed_size() {
        assert!(content_length_matches(None, 7));
        assert!(content_length_matches(Some("7"), 7));
        assert!(!content_length_matches(Some("8"), 7));
        assert!(!content_length_matches(Some("abc"), 7));
        assert!(!content_length_matches(Some("7.5"), 7));
        assert!(!content_length_matches(Some(""), 7));
    }
}
