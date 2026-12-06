//! `assets.createUrl`, as apps/server/src/assets/AssetAccess.ts mints it: a
//! signed claim over the asset, with the file name on the end of the path.
//!
//! The attachment resource is this family's own, so it is minted here. Every
//! other resource of the union needs a workspace, an orchestration turn item,
//! a project checkout, a theme or a source-control credential, none of which
//! this lane serves; each answers with the original's typed error for an
//! unresolvable asset of that kind.

use std::path::Path;

use serde_json::{Value, json};

use super::{attachments, signer, wire};

pub const ASSET_ROUTE_PREFIX: &str = "/api/assets";
const ASSET_TOKEN_TTL_MS: i64 = 60 * 60 * 1000;
const HTML_ATTACHMENT_TOKEN_BUCKET_MS: i64 = 30 * 60 * 1000;
const PATH_MAX_LENGTH: usize = 1024;
/// `IMAGE_DIMENSIONS_HEADER_BYTES`.
const IMAGE_HEADER_BYTES: usize = 256 * 1024;

/// `INLINE_PREVIEW_MIME_TYPES`, by the server-assigned attachment extension.
const INLINE_PREVIEW_MIME_TYPES: [(&str, &str); 4] = [
    ("svg", "image/svg+xml"),
    ("pdf", "application/pdf"),
    ("html", "text/html"),
    ("htm", "text/html"),
];

pub struct Request {
    /// The resource's `_tag`, which also decides the required scope.
    pub tag: String,
    pub resource: Value,
}

pub fn decode(payload: &Value) -> Result<Request, String> {
    let fields = wire::object(payload, "payload")?;
    let resource = fields
        .get("resource")
        .cloned()
        .ok_or_else(|| "resource is required".to_owned())?;
    let entries = wire::object(&resource, "resource")?;
    let tag = wire::literal(
        entries.get("_tag"),
        &[
            "workspace-file",
            "media-file",
            "draft-workspace-file",
            "attachment",
            "tool-output-image",
            "project-favicon",
            "native-app-icon",
            "environment-theme-background",
            "github-media",
        ],
        "resource._tag",
    )?;
    match tag.as_str() {
        "attachment" => {
            let attachment_id =
                wire::trimmed_non_empty(entries.get("attachmentId"), "resource.attachmentId")?;
            wire::max_length(&attachment_id, 256, "resource.attachmentId")?;
            if let Some(file_name) =
                wire::optional_trimmed_non_empty(entries.get("fileName"), "resource.fileName")?
            {
                wire::max_length(&file_name, 255, "resource.fileName")?;
            }
            if let Some(mime_type) =
                wire::optional_trimmed_non_empty(entries.get("mimeType"), "resource.mimeType")?
            {
                wire::max_length(&mime_type, 100, "resource.mimeType")?;
            }
            if let Some(disposition) = entries.get("disposition").filter(|v| !v.is_null()) {
                wire::literal(
                    Some(disposition),
                    &["inline", "attachment"],
                    "resource.disposition",
                )?;
            }
            if let Some(intent) = entries.get("renderIntent").filter(|v| !v.is_null()) {
                wire::literal(Some(intent), &["mcp-app"], "resource.renderIntent")?;
            }
        }
        "workspace-file" | "media-file" => {
            wire::id(entries.get("threadId"), "resource.threadId")?;
            let path = wire::trimmed_non_empty(entries.get("path"), "resource.path")?;
            wire::max_length(&path, PATH_MAX_LENGTH, "resource.path")?;
        }
        "draft-workspace-file" => {
            let cwd = wire::trimmed_non_empty(entries.get("cwd"), "resource.cwd")?;
            wire::max_length(&cwd, PATH_MAX_LENGTH, "resource.cwd")?;
            let path = wire::trimmed_non_empty(entries.get("path"), "resource.path")?;
            wire::max_length(&path, PATH_MAX_LENGTH, "resource.path")?;
        }
        "tool-output-image" => {
            wire::id(entries.get("threadId"), "resource.threadId")?;
            wire::id(entries.get("itemId"), "resource.itemId")?;
            wire::non_negative_int(entries.get("index"), "resource.index")?;
        }
        "project-favicon" => {
            let cwd = wire::trimmed_non_empty(entries.get("cwd"), "resource.cwd")?;
            wire::max_length(&cwd, PATH_MAX_LENGTH, "resource.cwd")?;
        }
        "native-app-icon" => {
            let app = wire::object(entries.get("app").unwrap_or(&Value::Null), "resource.app")?;
            wire::trimmed_non_empty(app.get("_tag"), "resource.app._tag")?;
        }
        "environment-theme-background" => {
            wire::trimmed_non_empty(entries.get("themeId"), "resource.themeId")?;
        }
        _ => {
            let cwd = wire::trimmed_non_empty(entries.get("cwd"), "resource.cwd")?;
            wire::max_length(&cwd, PATH_MAX_LENGTH, "resource.cwd")?;
            let url = wire::trimmed_non_empty(entries.get("url"), "resource.url")?;
            wire::max_length(&url, 2048, "resource.url")?;
        }
    }
    Ok(Request { tag, resource })
}

/// `requiredScopesForRpcCall`: reading a file off the host needs the
/// filesystem scope; everything else is an orchestration read.
pub fn required_scope(request: &Request) -> &'static str {
    let app_path = request.tag == "native-app-icon"
        && request.resource["app"]["_tag"].as_str() == Some("app-path");
    if matches!(
        request.tag.as_str(),
        "workspace-file" | "media-file" | "draft-workspace-file"
    ) || app_path
    {
        "filesystem:read"
    } else {
        "orchestration:read"
    }
}

fn error(tag: &str, resource: &Value) -> Value {
    json!({ "_tag": tag, "resource": resource })
}

pub fn create_url(state_dir: &Path, request: &Request) -> Result<Value, Value> {
    match request.tag.as_str() {
        "attachment" => attachment_url(state_dir, &request.resource),
        // A thread's workspace, and a draft's cwd, are the workspace family's.
        "workspace-file" | "media-file" | "draft-workspace-file" | "github-media" => Err(error(
            "AssetWorkspaceContextNotFoundError",
            &request.resource,
        )),
        // A turn item's images belong to an orchestration turn.
        "tool-output-image" | "native-app-icon" | "environment-theme-background" => {
            Err(error("AssetWorkspaceAssetNotFoundError", &request.resource))
        }
        _ => Err(error("AssetProjectFaviconNotFoundError", &request.resource)),
    }
}

fn inline_preview_mime_type(extension: &str) -> Option<&'static str> {
    INLINE_PREVIEW_MIME_TYPES
        .iter()
        .find(|(candidate, _)| *candidate == extension)
        .map(|(_, mime)| *mime)
}

/// `^video\/[\w!#$&^.+-]+$`.
fn is_video_mime_type(mime_type: &str) -> bool {
    let Some(subtype) = mime_type
        .to_ascii_lowercase()
        .strip_prefix("video/")
        .map(str::to_owned)
    else {
        return false;
    };
    !subtype.is_empty()
        && subtype.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '!' | '#' | '$' | '&' | '^' | '.' | '+' | '-')
        })
}

fn attachment_url(state_dir: &Path, resource: &Value) -> Result<Value, Value> {
    let attachment_id = resource["attachmentId"].as_str().unwrap_or_default();
    let dir = attachments::attachments_dir(state_dir);
    let Some(path) = attachments::resolve_path_by_id(&dir, attachment_id) else {
        return Err(error("AssetAttachmentNotFoundError", resource));
    };
    let extension = attachments::parse_file_extension(attachment_id);
    let is_generic_file = extension.is_some();
    let client_mime_type = resource["mimeType"].as_str().map(str::to_owned);
    let video_mime_type = client_mime_type
        .as_deref()
        .and_then(|mime| mime.split(';').next())
        .map(|mime| mime.trim().to_owned())
        .unwrap_or_default();
    let is_video = is_video_mime_type(&video_mime_type);
    let inline_preview = match (&extension, resource["disposition"].as_str()) {
        (Some(extension), Some("inline")) => inline_preview_mime_type(extension),
        _ => None,
    };
    let image_dimensions = (!is_generic_file)
        .then(|| read_image_dimensions(&path))
        .flatten();
    let download = is_generic_file && !is_video && inline_preview.is_none();
    let mime_type: Option<String> = match inline_preview {
        Some(mime) => Some(mime.to_owned()),
        None if is_video => Some(video_mime_type),
        None if download => client_mime_type,
        None => None,
    };
    let render_intent =
        resource["renderIntent"].as_str() == Some("mcp-app") && inline_preview == Some("text/html");

    let mut expires_at = wire::now_millis() + ASSET_TOKEN_TTL_MS;
    if mime_type.as_deref() == Some("text/html") {
        // Stable URLs let immutable HTML reloads hit the cache.
        expires_at = expires_at.div_euclid(HTML_ATTACHMENT_TOKEN_BUCKET_MS)
            * HTML_ATTACHMENT_TOKEN_BUCKET_MS
            + if expires_at.rem_euclid(HTML_ATTACHMENT_TOKEN_BUCKET_MS) == 0 {
                0
            } else {
                HTML_ATTACHMENT_TOKEN_BUCKET_MS
            };
    }
    let file_name = resource["fileName"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        });

    // Written field by field, in the claim schema's own order, so the payload
    // the server signs is the one the original would have signed.
    let mut claims = String::from("{\"version\":1,\"kind\":\"attachment\",\"attachmentId\":");
    claims.push_str(&Value::String(attachment_id.to_owned()).to_string());
    if download {
        claims.push_str(",\"download\":true");
    }
    if let Some(name) = resource["fileName"].as_str() {
        claims.push_str(",\"fileName\":");
        claims.push_str(&Value::String(name.to_owned()).to_string());
    }
    if let Some(mime_type) = &mime_type {
        claims.push_str(",\"mimeType\":");
        claims.push_str(&Value::String(mime_type.clone()).to_string());
    }
    if render_intent {
        claims.push_str(",\"renderIntent\":\"mcp-app\"");
    }
    claims.push_str(&format!(",\"expiresAt\":{expires_at}}}"));

    let encoded = signer::base64_url_encode(claims.as_bytes());
    let signature = match signer::sign(state_dir, &encoded) {
        Ok(signature) => signature,
        Err(_) => return Err(error("AssetSigningKeyLoadError", resource)),
    };
    let mut result = json!({
        "relativeUrl": format!(
            "{ASSET_ROUTE_PREFIX}/{encoded}.{signature}/{}",
            encode_uri_component(&file_name)
        ),
        "expiresAt": expires_at,
    });
    if let Some((width, height)) = image_dimensions {
        result["imageDimensions"] = json!({ "width": width, "height": height });
    }
    Ok(result)
}

/// `encodeURIComponent`: everything but the unreserved set and `!'()*-._~`.
fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.as_bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

// ── Image dimensions ─────────────────────────────────────────────────

fn read_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(IMAGE_HEADER_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let dimensions = read_png(&bytes)
        .or_else(|| read_gif(&bytes))
        .or_else(|| read_webp(&bytes))
        .or_else(|| read_jpeg(&bytes))?;
    (dimensions.0 > 0 && dimensions.1 > 0).then_some(dimensions)
}

fn be16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(*bytes.get(at)?) << 8 | u32::from(*bytes.get(at + 1)?))
}

fn le16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(*bytes.get(at)?) | u32::from(*bytes.get(at + 1)?) << 8)
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(be16(bytes, at)? << 16 | be16(bytes, at + 2)?)
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(le16(bytes, at)? | le16(bytes, at + 2)? << 16)
}

fn read_png(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[0..4] != b"\x89PNG" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    Some((be32(bytes, 16)?, be32(bytes, 20)?))
}

fn read_gif(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10 || &bytes[0..4] != b"GIF8" {
        return None;
    }
    Some((le16(bytes, 6)?, le16(bytes, 8)?))
}

fn read_webp(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 16 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    match &bytes[12..16] {
        b"VP8 " if bytes.len() >= 30 => {
            Some((le16(bytes, 26)? & 0x3fff, le16(bytes, 28)? & 0x3fff))
        }
        b"VP8L" if bytes.len() >= 25 => {
            let packed = le32(bytes, 21)?;
            Some(((packed & 0x3fff) + 1, ((packed >> 14) & 0x3fff) + 1))
        }
        b"VP8X" if bytes.len() >= 30 => Some((
            (u32::from(bytes[24]) | u32::from(bytes[25]) << 8 | u32::from(bytes[26]) << 16) + 1,
            (u32::from(bytes[27]) | u32::from(bytes[28]) << 8 | u32::from(bytes[29]) << 16) + 1,
        )),
        _ => None,
    }
}

fn read_jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut offset = 2_usize;
    let mut rotated = false;
    let mut frame: Option<(u32, u32)> = None;
    while offset + 9 <= bytes.len() {
        if bytes[offset] != 0xff {
            break;
        }
        let marker = bytes[offset + 1];
        if marker == 0xff {
            offset += 1;
            continue;
        }
        // Arithmetic-coding and Huffman-table markers are not frame headers.
        if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            let height = be16(bytes, offset + 5)?;
            let width = be16(bytes, offset + 7)?;
            frame = frame.or(Some((width, height)));
        }
        if marker == 0xd9 || marker == 0xda {
            break;
        }
        // TEM and the restart markers stand alone, with no length field.
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            offset += 2;
            continue;
        }
        let length = be16(bytes, offset + 2)? as usize;
        if marker == 0xe1 && !rotated {
            rotated = exif_orientation_swaps_axes(bytes, offset + 4, offset + 2 + length);
        }
        if let Some((width, height)) = frame
            && rotated
        {
            return Some((height, width));
        }
        if length < 2 {
            break;
        }
        offset += 2 + length;
    }
    frame
}

fn exif_orientation_swaps_axes(bytes: &[u8], start: usize, end: usize) -> bool {
    let end = end.min(bytes.len());
    if end < start + 14 || bytes.get(start..start + 4) != Some(b"Exif") {
        return false;
    }
    let tiff = start + 6;
    let little_endian = bytes.get(tiff..tiff + 2) == Some(b"II");
    if !little_endian && bytes.get(tiff..tiff + 2) != Some(b"MM") {
        return false;
    }
    let read16 = |at: usize| {
        if little_endian {
            le16(bytes, at)
        } else {
            be16(bytes, at)
        }
    };
    let read32 = |at: usize| {
        if little_endian {
            le32(bytes, at)
        } else {
            be32(bytes, at)
        }
    };
    let Some(offset) = read32(tiff + 4) else {
        return false;
    };
    let ifd = tiff + offset as usize;
    if ifd + 2 > end {
        return false;
    }
    let Some(entries) = read16(ifd) else {
        return false;
    };
    for index in 0..entries as usize {
        let entry = ifd + 2 + index * 12;
        if entry + 12 > end {
            return false;
        }
        if read16(entry) == Some(0x0112) {
            return matches!(read16(entry + 8), Some(5..=8));
        }
    }
    false
}
