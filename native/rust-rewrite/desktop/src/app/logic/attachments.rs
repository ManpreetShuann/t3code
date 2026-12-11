//! Composer attachments and follow-up delivery, after `useComposerAttachmentIntake.ts`,
//! `packages/client-runtime/src/textPaste.ts`, `chatAttachment.ts` and the dispatch modes of
//! `operations/commands.ts`.

use std::path::PathBuf;

use serde_json::{Value, json};

pub(crate) const MAX_ATTACHMENTS: usize = 100;
pub(crate) const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
pub(crate) const MAX_TOTAL_IMAGE_BYTES: u64 = 80 * 1024 * 1024;
pub(crate) const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
pub(crate) const PASTED_TEXT_THRESHOLD_BYTES: usize = 32 * 1024;
pub(crate) const MAX_INPUT_CHARS: usize = 120_000;
const SUPPORTED_IMAGE_TYPES: [&str; 4] = ["image/gif", "image/jpeg", "image/png", "image/webp"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    Image,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Path(PathBuf),
    Bytes(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Attachment {
    pub(crate) key: u64,
    pub(crate) name: String,
    pub(crate) mime: String,
    pub(crate) size: u64,
    pub(crate) kind: Kind,
    pub(crate) pasted_text: bool,
    pub(crate) source: Source,
}

pub(crate) fn mime_from_name(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase());
    match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("txt" | "log" | "md") => "text/plain",
        Some("json") => "application/json",
        Some("pdf") => "application/pdf",
        Some("csv") => "text/csv",
        Some("html") => "text/html",
        _ => "application/octet-stream",
    }
}

pub(crate) fn is_supported_image(mime: &str) -> bool {
    SUPPORTED_IMAGE_TYPES.contains(&mime.to_ascii_lowercase().as_str())
}

/// Adds `candidate` to the draft attachments, or says why it cannot be.
pub(crate) fn admit(existing: &[Attachment], candidate: Attachment) -> Result<Attachment, String> {
    if existing.len() >= MAX_ATTACHMENTS {
        return Err(format!("You can attach up to {MAX_ATTACHMENTS} files per message."));
    }
    if candidate.size == 0 {
        return Err(format!("{} is empty.", candidate.name));
    }
    match candidate.kind {
        Kind::Image => {
            if !is_supported_image(&candidate.mime) {
                return Err(format!("{} is not a supported image type.", candidate.name));
            }
            if candidate.size > MAX_IMAGE_BYTES {
                return Err(format!("{} is larger than 10 MB.", candidate.name));
            }
            let total: u64 = existing
                .iter()
                .filter(|a| a.kind == Kind::Image)
                .map(|a| a.size)
                .sum();
            if total + candidate.size > MAX_TOTAL_IMAGE_BYTES {
                return Err("The images in one message can total up to 80 MB.".to_owned());
            }
        }
        Kind::File => {
            if candidate.size > MAX_FILE_BYTES {
                return Err(format!("{} is larger than 50 MB.", candidate.name));
            }
        }
    }
    Ok(candidate)
}

/// An attachment from a file on disk: a supported image type is an image, anything else a file.
pub(crate) fn from_path(key: u64, path: PathBuf, size: u64) -> Attachment {
    let name = path
        .file_name()
        .map_or_else(|| "attachment".to_owned(), |n| n.to_string_lossy().into_owned());
    let mime = mime_from_name(&name).to_owned();
    let kind = if is_supported_image(&mime) { Kind::Image } else { Kind::File };
    Attachment { key, name, mime, size, kind, pasted_text: false, source: Source::Path(path) }
}

pub(crate) fn from_pasted_image(key: u64, mime: &str, bytes: Vec<u8>, existing: &[Attachment]) -> Attachment {
    let extension = mime.rsplit('/').next().unwrap_or("png");
    let extension = if extension == "jpeg" { "jpg" } else { extension };
    let mut name = format!("pasted-image.{extension}");
    let mut sequence = 2;
    while existing.iter().any(|a| a.name.eq_ignore_ascii_case(&name)) {
        name = format!("pasted-image-{sequence}.{extension}");
        sequence += 1;
    }
    Attachment {
        key,
        name,
        mime: mime.to_owned(),
        size: bytes.len() as u64,
        kind: Kind::Image,
        pasted_text: false,
        source: Source::Bytes(bytes),
    }
}

pub(crate) fn next_pasted_text_name(existing: &[&str]) -> String {
    let taken = |name: &str| existing.iter().any(|e| e.eq_ignore_ascii_case(name));
    if !taken("pasted-text.txt") {
        return "pasted-text.txt".to_owned();
    }
    (2..)
        .map(|n| format!("pasted-text-{n}.txt"))
        .find(|name| !taken(name))
        .expect("an unused name exists")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PasteDisposition {
    Attachment,
    Inline,
}

/// `pastedTextDisposition`: long text becomes a file instead of filling the editor.
pub(crate) fn pasted_text_disposition(
    text: &str,
    can_attach: bool,
    would_exceed_input_limit: bool,
) -> PasteDisposition {
    if !can_attach || text.is_empty() {
        return PasteDisposition::Inline;
    }
    if would_exceed_input_limit
        || text.chars().count() >= PASTED_TEXT_THRESHOLD_BYTES
        || text.len() >= PASTED_TEXT_THRESHOLD_BYTES
    {
        PasteDisposition::Attachment
    } else {
        PasteDisposition::Inline
    }
}

pub(crate) fn from_pasted_text(key: u64, text: String, existing: &[Attachment]) -> Attachment {
    let names: Vec<&str> = existing.iter().map(|a| a.name.as_str()).collect();
    Attachment {
        key,
        name: next_pasted_text_name(&names),
        mime: "text/plain".to_owned(),
        size: text.len() as u64,
        kind: Kind::File,
        pasted_text: true,
        source: Source::Bytes(text.into_bytes()),
    }
}

/// The `attachments.createUploadUrl` input.
pub(crate) fn upload_request(attachment: &Attachment) -> Value {
    match attachment.kind {
        Kind::Image => json!({
            "type": "image",
            "name": attachment.name,
            "mimeType": attachment.mime,
            "sizeBytes": attachment.size,
        }),
        Kind::File => json!({
            "type": "file",
            "name": attachment.name,
            "mimeType": attachment.mime,
            "sizeBytes": attachment.size,
        }),
    }
}

/// The `ChatAttachment` carried by `message.dispatch` once the bytes are uploaded.
pub(crate) fn message_attachment(attachment: &Attachment, attachment_id: &str) -> Value {
    let mut value = json!({
        "type": match attachment.kind { Kind::Image => "image", Kind::File => "file" },
        "id": attachment_id,
        "name": attachment.name,
        "mimeType": attachment.mime,
        "sizeBytes": attachment.size,
    });
    if attachment.pasted_text {
        value["source"] = json!({"_tag": "pasted-text"});
    }
    value
}

/// How a follow-up sent while a run is active is delivered.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Delivery {
    #[default]
    Auto,
    Queue,
    Steer,
}

impl Delivery {
    /// `dispatchMode` and the optional `deliveryIntent` of `message.dispatch`.
    pub(crate) fn wire(self) -> (Value, Option<&'static str>) {
        match self {
            Self::Auto => (json!({"type": "start_immediately"}), Some("auto")),
            Self::Queue => (json!({"type": "queue_after_active"}), None),
            Self::Steer => (json!({"type": "start_immediately"}), Some("steer")),
        }
    }
}

/// Enter while a run is active steers it, as the original's default follow-up behavior does.
pub(crate) fn delivery_for_enter(running: bool) -> Delivery {
    if running { Delivery::Steer } else { Delivery::Auto }
}

pub(crate) fn size_label(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < KB * KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{:.1} MB", value / (KB * KB))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(size: u64) -> Attachment {
        Attachment {
            key: 1,
            name: "a.png".into(),
            mime: "image/png".into(),
            size,
            kind: Kind::Image,
            pasted_text: false,
            source: Source::Bytes(vec![]),
        }
    }

    #[test]
    fn paths_classify_by_extension() {
        let png = from_path(1, "/x/shot.PNG".into(), 10);
        assert_eq!((png.kind, png.mime.as_str()), (Kind::Image, "image/png"));
        let svg = from_path(2, "/x/logo.svg".into(), 10);
        assert_eq!(svg.kind, Kind::File);
        assert_eq!(from_path(3, "/x/notes.txt".into(), 10).mime, "text/plain");
    }

    #[test]
    fn limits_follow_the_contract() {
        assert!(admit(&[], image(MAX_IMAGE_BYTES)).is_ok());
        assert!(admit(&[], image(MAX_IMAGE_BYTES + 1)).is_err());
        assert!(admit(&[], image(0)).is_err());
        let mut file = from_path(1, "/x/a.bin".into(), MAX_FILE_BYTES + 1);
        assert!(admit(&[], file.clone()).is_err());
        file.size = MAX_FILE_BYTES;
        assert!(admit(&[], file).is_ok());
        let many: Vec<_> = (0..MAX_ATTACHMENTS).map(|_| image(1)).collect();
        assert!(admit(&many, image(1)).is_err());
        let heavy: Vec<_> = (0..8).map(|_| image(MAX_IMAGE_BYTES)).collect();
        assert!(admit(&heavy, image(1)).is_err());
        let mut gif = image(5);
        gif.mime = "image/bmp".into();
        assert!(admit(&[], gif).is_err());
    }

    #[test]
    fn long_pastes_become_numbered_files() {
        let long = "x".repeat(PASTED_TEXT_THRESHOLD_BYTES);
        assert_eq!(pasted_text_disposition(&long, true, false), PasteDisposition::Attachment);
        assert_eq!(pasted_text_disposition("short", true, false), PasteDisposition::Inline);
        assert_eq!(pasted_text_disposition("short", true, true), PasteDisposition::Attachment);
        assert_eq!(pasted_text_disposition(&long, false, false), PasteDisposition::Inline);
        assert_eq!(pasted_text_disposition("", true, true), PasteDisposition::Inline);
        let first = from_pasted_text(1, long.clone(), &[]);
        assert_eq!(first.name, "pasted-text.txt");
        let second = from_pasted_text(2, long, &[first]);
        assert_eq!(second.name, "pasted-text-2.txt");
        assert!(second.pasted_text);
    }

    #[test]
    fn wire_shapes_match_the_contract() {
        let file = from_pasted_text(1, "hello".into(), &[]);
        assert_eq!(
            upload_request(&file),
            json!({"type": "file", "name": "pasted-text.txt", "mimeType": "text/plain", "sizeBytes": 5})
        );
        assert_eq!(
            message_attachment(&file, "abc"),
            json!({"type": "file", "id": "abc", "name": "pasted-text.txt", "mimeType": "text/plain", "sizeBytes": 5, "source": {"_tag": "pasted-text"}})
        );
        let png = from_pasted_image(2, "image/jpeg", vec![1, 2], &[]);
        assert_eq!(png.name, "pasted-image.jpg");
        assert_eq!(upload_request(&png)["type"], "image");
    }

    #[test]
    fn delivery_modes_map_to_the_dispatch_fields() {
        assert_eq!(Delivery::Auto.wire(), (json!({"type": "start_immediately"}), Some("auto")));
        assert_eq!(Delivery::Queue.wire(), (json!({"type": "queue_after_active"}), None));
        assert_eq!(Delivery::Steer.wire(), (json!({"type": "start_immediately"}), Some("steer")));
        assert_eq!(delivery_for_enter(true), Delivery::Steer);
        assert_eq!(delivery_for_enter(false), Delivery::Auto);
        assert_eq!(size_label(2048), "2 KB");
        assert_eq!(size_label(5 * 1024 * 1024), "5.0 MB");
    }
}
