//! `GET /api/assets/*`, as apps/server/src/http.ts `layerAssetRoute` and
//! apps/server/src/assets/AssetAccess.ts `resolveAsset` serve it: the signed
//! claim in the path is the whole authorization, so there is no session check
//! here, exactly as in the original.
//!
//! `assets.createUrl` on the services lane mints only the attachment resource
//! (server_misc/assets.rs); every other resource of the union needs a
//! workspace, an orchestration turn, a theme or a source-control credential,
//! and is refused at mint time. A claim of one of those kinds therefore cannot
//! be signed by this server, and this route answers it as an unresolvable
//! asset: `404 Not Found`.

use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use axum::{
    body::Body,
    extract::{Path as RoutePath, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::Value;

use super::{
    HttpRoutes, mcp_app_html,
    mime::{self, Serve},
};
use crate::services::server_misc::{attachments, signer};

/// `JavaScript`'s `Number.MAX_SAFE_INTEGER`, which bounds a byte range.
const MAX_SAFE_INTEGER: u128 = 9_007_199_254_740_991;

pub struct Claims {
    pub attachment_id: String,
    pub download: bool,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub mcp_app: bool,
}

/// The claim kinds `AssetClaimsSchema` accepts. Only `attachment` resolves
/// here; the rest are refused at mint time by this server.
const CLAIM_KINDS: [&str; 10] = [
    "workspace-file",
    "workspace-file-exact",
    "media-file-exact",
    "attachment",
    "project-favicon",
    "project-favicon-external",
    "native-app-icon",
    "environment-theme-background",
    "tool-output-image",
    "source-control-media",
];

fn string(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) => Some(text.clone()),
        _ => None,
    }
}

/// `decodeClaims` for the attachment member, with the union's expiry check.
/// `None` covers an unparsable payload, a claim of another kind and an expired
/// one, all of which the original turns into the same `404`.
fn decode(payload: &[u8], now_ms: i64) -> Option<Claims> {
    let claims: Value = serde_json::from_slice(payload).ok()?;
    let fields = claims.as_object()?;
    if fields.get("version") != Some(&Value::from(1)) {
        return None;
    }
    let kind = string(fields.get("kind"))?;
    if !CLAIM_KINDS.contains(&kind.as_str()) {
        return None;
    }
    let expires_at = fields.get("expiresAt")?.as_i64()?;
    if expires_at <= now_ms {
        return None;
    }
    if kind != "attachment" {
        return None;
    }
    let download = match fields.get("download") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return None,
    };
    let render_intent = match fields.get("renderIntent") {
        None => None,
        Some(Value::String(text)) if text == "mcp-app" => Some(text.clone()),
        Some(_) => return None,
    };
    Some(Claims {
        attachment_id: string(fields.get("attachmentId"))?,
        download,
        file_name: string(fields.get("fileName")),
        mime_type: string(fields.get("mimeType")),
        mcp_app: render_intent.is_some(),
    })
}

/// `resolveAsset`: the signature, then the claim, then the file itself.
fn resolve(state_dir: &Path, token: &str, now_ms: i64) -> Option<(Claims, PathBuf)> {
    // `token.split(".")`: the asset route reads the first two segments and,
    // unlike the upload route, does not refuse a third.
    let (encoded, signature) = token.split_once('.')?;
    if encoded.is_empty() || signature.is_empty() {
        return None;
    }
    if !signer::verify(state_dir, encoded, signature).ok()? {
        return None;
    }
    let claims = decode(&signer::base64_url_decode(encoded)?, now_ms)?;
    let dir = attachments::attachments_dir(state_dir);
    let path = attachments::resolve_path_by_id(&dir, &claims.attachment_id)?;
    // `fileSystem.stat(...).type === "File"`.
    if !fs::metadata(&path).ok()?.is_file() {
        return None;
    }
    Some((claims, path))
}

enum Range {
    Unsatisfiable,
    Satisfiable {
        offset: u64,
        bytes_to_read: u64,
        content_range: String,
    },
}

/// `assetByteRange`.
fn byte_range(header: &str, size: u64) -> Option<Range> {
    let digits = header.trim().strip_prefix("bytes=").or_else(|| {
        let trimmed = header.trim();
        trimmed
            .get(..6)
            .filter(|prefix| prefix.eq_ignore_ascii_case("bytes="))
            .map(|_| &trimmed[6..])
    })?;
    let (first_text, last_text) = digits.split_once('-')?;
    let numeric = |text: &str| text.chars().all(|c| c.is_ascii_digit());
    if !numeric(first_text) || !numeric(last_text) {
        return None;
    }
    if first_text.is_empty() && last_text.is_empty() {
        return None;
    }
    // `BigInt` parses any run of digits; an overflowing one fails the safe
    // integer check below, which the original also applies.
    let parse = |text: &str| text.parse::<u128>().unwrap_or(u128::MAX);
    let first = (!first_text.is_empty()).then(|| parse(first_text));
    let last = (!last_text.is_empty()).then(|| parse(last_text));
    if let (Some(first), Some(last)) = (first, last)
        && last < first
    {
        return None;
    }
    let size_wide = u128::from(size);
    if size == 0
        || first.is_some_and(|first| first >= size_wide)
        || (first.is_none() && last == Some(0))
    {
        return Some(Range::Unsatisfiable);
    }
    let start = match first {
        Some(first) => first,
        None => {
            let last = last.expect("one bound is present");
            size_wide.saturating_sub(last)
        }
    };
    let end = match (first, last) {
        (None, _) | (_, None) => size_wide - 1,
        (Some(_), Some(last)) if last >= size_wide => size_wide - 1,
        (Some(_), Some(last)) => last,
    };
    if start > MAX_SAFE_INTEGER || end > MAX_SAFE_INTEGER {
        return Some(Range::Unsatisfiable);
    }
    Some(Range::Satisfiable {
        offset: start as u64,
        bytes_to_read: (end - start + 1) as u64,
        content_range: format!("bytes {start}-{end}/{size}"),
    })
}

fn text(status: StatusCode, body: &'static str) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain")], body).into_response()
}

fn with_headers(status: StatusCode, headers: Vec<(&'static str, String)>, body: Body) -> Response {
    let mut response = Response::builder().status(status);
    for (name, value) in headers {
        response = response.header(name, value);
    }
    response
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn set(headers: &mut Vec<(&'static str, String)>, name: &'static str, value: String) {
    match headers.iter_mut().find(|(existing, _)| *existing == name) {
        Some(entry) => entry.1 = value,
        None => headers.push((name, value)),
    }
}

/// `assetFileResponse` for a resolved attachment file.
fn serve_file(claims: &Claims, path: &Path, method: &Method, request: &HeaderMap) -> Response {
    let file_path = path.to_string_lossy().into_owned();
    let mut headers = mime::asset_response_headers(&Serve {
        file_path: &file_path,
        download: claims.download,
        file_name: claims.file_name.as_deref(),
        mime_type: claims.mime_type.as_deref(),
    });
    let html = headers
        .iter()
        .any(|(name, value)| *name == "content-type" && value == "text/html; charset=utf-8");
    if claims.mcp_app && !claims.download && html {
        let Some(bytes) = read_bounded(path, mcp_app_html::MAX_HTML_BYTES) else {
            return text(
                StatusCode::PAYLOAD_TOO_LARGE,
                "MCP app is too large to preview.",
            );
        };
        let body = mcp_app_html::with_bootstraps(&String::from_utf8_lossy(&bytes));
        set(&mut headers, "content-length", body.len().to_string());
        return with_headers(
            StatusCode::OK,
            headers,
            if method == Method::HEAD {
                Body::empty()
            } else {
                Body::from(body)
            },
        );
    }

    set(&mut headers, "accept-ranges", "bytes".to_owned());
    let mut status = StatusCode::OK;
    let mut offset = 0_u64;
    let mut bytes_to_read = None;
    let range_header = request
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    // `If-Range` needs a validator this response has none of, so a full
    // response is the safe answer.
    if method == Method::GET
        && let Some(range_header) = range_header
        && !request.contains_key("if-range")
    {
        let Ok(size) = fs::metadata(path).map(|info| info.len()) else {
            return text(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error");
        };
        match byte_range(range_header, size) {
            Some(Range::Unsatisfiable) => {
                set(&mut headers, "content-range", format!("bytes */{size}"));
                return with_headers(StatusCode::RANGE_NOT_SATISFIABLE, headers, Body::empty());
            }
            Some(Range::Satisfiable {
                offset: start,
                bytes_to_read: length,
                content_range,
            }) => {
                status = StatusCode::PARTIAL_CONTENT;
                offset = start;
                bytes_to_read = Some(length);
                set(&mut headers, "content-range", content_range);
            }
            None => {}
        }
    }
    if claims
        .mime_type
        .as_deref()
        .is_some_and(mime::is_media_mime_type)
    {
        // Without file identity a validator cannot promise byte equality, and
        // an attachment expires with its URL.
        set(
            &mut headers,
            "cache-control",
            "private, no-store".to_owned(),
        );
    }

    let Some(bytes) = read_slice(path, offset, bytes_to_read) else {
        return text(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error");
    };
    set(&mut headers, "content-length", bytes.len().to_string());
    with_headers(
        status,
        headers,
        if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(bytes)
        },
    )
}

/// `readMcpAppHtml`: `None` once the file is past the limit.
fn read_bounded(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let mut file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

/// The original streams the file; an attachment is capped at 50 MiB by the
/// upload claim, so the served range is read into memory instead.
fn read_slice(path: &Path, offset: u64, bytes_to_read: Option<u64>) -> Option<Vec<u8>> {
    let mut file = fs::File::open(path).ok()?;
    if offset > 0 {
        file.seek(SeekFrom::Start(offset)).ok()?;
    }
    let mut bytes = Vec::new();
    match bytes_to_read {
        Some(length) => {
            file.take(length).read_to_end(&mut bytes).ok()?;
        }
        None => {
            file.read_to_end(&mut bytes).ok()?;
        }
    }
    Some(bytes)
}

pub async fn get(
    State(state): State<HttpRoutes>,
    RoutePath(suffix): RoutePath<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    // `pathname.slice(prefix.length)`, then the first `/`: the claim, then the
    // file name the URL carries for the client's benefit.
    let Some(separator) = suffix.find('/').filter(|index| *index > 0) else {
        return text(StatusCode::NOT_FOUND, "Not Found");
    };
    let token = suffix[..separator].to_owned();
    let state_dir = state.state_dir.clone();
    let resolved =
        tokio::task::spawn_blocking(move || resolve(&state_dir, &token, super::now_millis())).await;
    let Ok(Some((claims, path))) = resolved else {
        return text(StatusCode::NOT_FOUND, "Not Found");
    };
    tokio::task::spawn_blocking(move || serve_file(&claims, &path, &method, &headers))
        .await
        .unwrap_or_else(|_| text(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_ranges_follow_the_originals_arithmetic() {
        let satisfiable = |header: &str, size: u64| match byte_range(header, size) {
            Some(Range::Satisfiable {
                offset,
                bytes_to_read,
                content_range,
            }) => format!("{offset}:{bytes_to_read}:{content_range}"),
            Some(Range::Unsatisfiable) => "unsatisfiable".to_owned(),
            None => "ignored".to_owned(),
        };
        assert_eq!(satisfiable("bytes=0-", 10), "0:10:bytes 0-9/10");
        assert_eq!(satisfiable("bytes=2-5", 10), "2:4:bytes 2-5/10");
        assert_eq!(satisfiable("bytes=-3", 10), "7:3:bytes 7-9/10");
        assert_eq!(satisfiable("bytes=-30", 10), "0:10:bytes 0-9/10");
        assert_eq!(satisfiable("bytes=5-99", 10), "5:5:bytes 5-9/10");
        assert_eq!(satisfiable("bytes=10-", 10), "unsatisfiable");
        assert_eq!(satisfiable("bytes=-0", 10), "unsatisfiable");
        assert_eq!(satisfiable("bytes=0-0", 0), "unsatisfiable");
        assert_eq!(satisfiable("bytes=5-2", 10), "ignored");
        assert_eq!(satisfiable("bytes=-", 10), "ignored");
        assert_eq!(satisfiable("items=0-1", 10), "ignored");
        assert_eq!(satisfiable("bytes=0-1, 4-5", 10), "ignored");
        assert_eq!(
            satisfiable("bytes=99999999999999999999-", 10),
            "unsatisfiable"
        );
    }
}
