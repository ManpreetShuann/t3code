//! The served type and the headers that go with it, as apps/server/src/http.ts
//! decides them: `inlineAssetMimeType`, `assetResponseHeaders` and
//! `downloadContentDisposition`.

/// `DOWNLOAD_MIME_TYPE_PATTERN`: `^[\w!#$&^.+-]+/[\w!#$&^.+-]+$`.
pub fn is_mime_type_token(text: &str) -> bool {
    let token = |part: &str| {
        !part.is_empty()
            && part.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(c, '_' | '!' | '#' | '$' | '&' | '^' | '.' | '+' | '-')
            })
    };
    match text.split_once('/') {
        Some((kind, subtype)) => token(kind) && token(subtype) && !subtype.contains('/'),
        None => false,
    }
}

/// `XML_DOCUMENT_MIME_TYPE_PATTERN`: `(?:/xml(?:$|-)|\+xml$)`, case-insensitive.
pub fn is_xml_document_mime_type(mime_type: &str) -> bool {
    let lower = mime_type.to_ascii_lowercase();
    lower.ends_with("+xml")
        || lower.ends_with("/xml")
        || lower
            .split_once("/xml-")
            .is_some_and(|(prefix, _)| !prefix.is_empty())
}

/// `isSafeDownloadMimeType`: a well-formed type that no browser renders as a
/// document.
pub fn is_safe_download_mime_type(mime_type: &str) -> bool {
    let trimmed = mime_type.trim();
    is_mime_type_token(mime_type)
        && !trimmed.eq_ignore_ascii_case("text/html")
        && !is_xml_document_mime_type(trimmed)
}

/// `hostPreviewMimeTypeFromExtension`, for the extensions an attachment can
/// carry: the image table, then the browser table. Any other extension falls
/// through to the original's full MIME database, which no attachment claim can
/// reach, so it answers as the original's last resort does.
fn preview_mime_type(extension: &str) -> Option<&'static str> {
    const IMAGE: [(&str, &str); 13] = [
        (".avif", "image/avif"),
        (".bmp", "image/bmp"),
        (".heic", "image/heic"),
        (".heif", "image/heif"),
        (".gif", "image/gif"),
        (".ico", "image/x-icon"),
        (".jpeg", "image/jpeg"),
        (".jpg", "image/jpeg"),
        (".png", "image/png"),
        (".svg", "image/svg+xml"),
        (".tif", "image/tiff"),
        (".tiff", "image/tiff"),
        (".webp", "image/webp"),
    ];
    const BROWSER: [(&str, &str); 3] = [
        (".htm", "text/html"),
        (".html", "text/html"),
        (".pdf", "application/pdf"),
    ];
    // `^\.[a-z0-9-]+$`; the image table's own guard allows no hyphen.
    let valid = extension.len() > 1
        && extension.starts_with('.')
        && extension[1..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !valid {
        return None;
    }
    let lower = extension.to_ascii_lowercase();
    IMAGE
        .iter()
        .chain(BROWSER.iter())
        .find(|(candidate, _)| *candidate == lower)
        .map(|(_, mime)| *mime)
}

fn extension_of(file_path: &str) -> String {
    // `/\.[^./\\]+$/`: the last dot segment, with no separator after it.
    match file_path.rfind('.') {
        Some(index) if !file_path[index + 1..].contains(['.', '/', '\\']) => {
            file_path[index..].to_owned()
        }
        _ => String::new(),
    }
}

/// `inlineAssetMimeType`: the claim's type when it is well formed, else the
/// file's own extension.
pub fn inline_asset_mime_type(file_path: &str, claimed: Option<&str>) -> String {
    let claimed_type = claimed
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase());
    if let Some(claimed_type) = claimed_type.filter(|value| is_mime_type_token(value)) {
        return claimed_type;
    }
    preview_mime_type(&extension_of(file_path))
        .unwrap_or("application/octet-stream")
        .to_owned()
}

/// `downloadContentDisposition`.
pub fn download_content_disposition(file_name: Option<&str>) -> String {
    let Some(file_name) = file_name else {
        return "attachment".to_owned();
    };
    // `toWellFormed` first: an unpaired surrogate cannot survive a Rust `str`,
    // so the sanitize step is all that is left.
    let sanitized: String = file_name
        .chars()
        .map(|c| {
            if c.is_control() || c == '"' || c == '\\' {
                '_'
            } else {
                c
            }
        })
        .collect();
    let ascii_fallback: String = sanitized
        .chars()
        .map(|c| {
            if ('\u{20}'..='\u{7e}').contains(&c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut disposition = format!("attachment; filename=\"{ascii_fallback}\"");
    if ascii_fallback != sanitized {
        disposition.push_str(&format!(
            "; filename*=UTF-8''{}",
            encode_uri_component(&sanitized)
        ));
    }
    disposition
}

/// `encodeURIComponent`, then the original's extra escape of `'()*`.
fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.as_bytes() {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'!' | b'~');
        if keep {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub const HTML_CONTENT_SECURITY_POLICY: &str =
    "sandbox allow-scripts allow-forms allow-popups allow-downloads";
pub const SVG_CONTENT_SECURITY_POLICY: &str =
    "default-src 'none'; style-src 'unsafe-inline'; sandbox";
pub const DOWNLOAD_CONTENT_SECURITY_POLICY: &str = "default-src 'none'; sandbox";

pub struct Serve<'a> {
    pub file_path: &'a str,
    pub download: bool,
    pub file_name: Option<&'a str>,
    pub mime_type: Option<&'a str>,
}

/// `assetResponseHeaders`, in the original's own order.
pub fn asset_response_headers(asset: &Serve<'_>) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("cache-control", "private, max-age=3600".to_owned()),
        ("x-content-type-options", "nosniff".to_owned()),
    ];
    if asset.download {
        headers.push((
            "content-disposition",
            download_content_disposition(asset.file_name),
        ));
        headers.push((
            "content-security-policy",
            DOWNLOAD_CONTENT_SECURITY_POLICY.to_owned(),
        ));
        headers.push((
            "content-type",
            match asset.mime_type {
                Some(mime_type) if is_safe_download_mime_type(mime_type) => mime_type.to_owned(),
                _ => "application/octet-stream".to_owned(),
            },
        ));
        return headers;
    }
    let mime_type = inline_asset_mime_type(asset.file_path, asset.mime_type);
    if mime_type == "text/html" {
        headers.push(("content-type", "text/html; charset=utf-8".to_owned()));
        headers.push((
            "content-security-policy",
            HTML_CONTENT_SECURITY_POLICY.to_owned(),
        ));
        return headers;
    }
    let xml = is_xml_document_mime_type(&mime_type);
    headers.push(("content-type", mime_type));
    if xml {
        headers.push((
            "content-security-policy",
            SVG_CONTENT_SECURITY_POLICY.to_owned(),
        ));
    }
    headers
}

/// `^video\/[\w!#$&^.+-]+$`, on the claim's type with its parameters dropped.
pub fn is_video_mime_type(mime_type: &str) -> bool {
    let first = mime_type.split(';').next().unwrap_or("").trim();
    first.len() > "video/".len()
        && first[.."video/".len()].eq_ignore_ascii_case("video/")
        && is_mime_type_token(first)
}

/// `^(?:audio|video)\//i`, which decides whether the response may be cached.
pub fn is_media_mime_type(mime_type: &str) -> bool {
    let lower = mime_type.to_ascii_lowercase();
    lower.starts_with("audio/") || lower.starts_with("video/")
}
