//! Inert attachment metadata for a bundled transcript. There is no payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MimeFamily {
    Image,
    Text,
    Document,
}
impl MimeFamily {
    pub(crate) const fn mime_type(self) -> &'static str {
        match self {
            Self::Image => "image/png",
            Self::Text => "text/plain",
            Self::Document => "application/pdf",
        }
    }
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Image => "Image",
            Self::Text => "Text",
            Self::Document => "Document",
        }
    }
    const fn extension(self) -> &'static str {
        match self {
            Self::Image => "png",
            Self::Text => "txt",
            Self::Document => "pdf",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Availability {
    MetadataOnly,
    Unavailable,
}
impl Availability {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::MetadataOnly => "Metadata only",
            Self::Unavailable => "Unavailable",
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AttachmentRow {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    pub(crate) family: MimeFamily,
    pub(crate) size_bytes: u32,
    pub(crate) availability: Availability,
}
impl AttachmentRow {
    pub(crate) fn size_label(&self) -> String {
        size_label(self.size_bytes)
    }
}
const MAX_ROWS: usize = 3;
const MAX_LABEL_BYTES: usize = 64;
const KIB: u64 = 1024;
const MIB: u64 = KIB * KIB;
const MAX_FILE_BYTES: u32 = 16 * 1024 * 1024;
const SAMPLE: [AttachmentRow; 3] = [
    AttachmentRow {
        id: "sample-image",
        name: "layout-preview.png",
        family: MimeFamily::Image,
        size_bytes: 49_152,
        availability: Availability::MetadataOnly,
    },
    AttachmentRow {
        id: "sample-text",
        name: "release-notes.txt",
        family: MimeFamily::Text,
        size_bytes: 1_770,
        availability: Availability::MetadataOnly,
    },
    AttachmentRow {
        id: "sample-document",
        name: "build-summary.pdf",
        family: MimeFamily::Document,
        size_bytes: 1_258_291,
        availability: Availability::Unavailable,
    },
];

pub(crate) fn rows() -> &'static [AttachmentRow] {
    if valid_rows(&SAMPLE) { &SAMPLE } else { &[] }
}
fn valid_rows(rows: &[AttachmentRow]) -> bool {
    !rows.is_empty()
        && rows.len() <= MAX_ROWS
        && rows.iter().enumerate().all(|(index, row)| {
            !row.id.is_empty()
                && row.id.len() <= MAX_LABEL_BYTES
                && row
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !rows[..index].iter().any(|earlier| earlier.id == row.id)
                && row.name.len() <= MAX_LABEL_BYTES
                && row.name.rsplit_once('.').is_some_and(|(stem, extension)| {
                    !stem.is_empty()
                        && extension == row.family.extension()
                        && stem
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                })
                && (1..=MAX_FILE_BYTES).contains(&row.size_bytes)
        })
}
fn size_label(size_bytes: u32) -> String {
    let bytes = u64::from(size_bytes);
    if bytes == 0 {
        return "0 bytes".into();
    }
    let kb = bytes.div_ceil(KIB);
    if kb < KIB {
        return format!("{kb} KB");
    }
    let tenths = (bytes * 10 + MIB / 2) / MIB;
    format!("{}.{} MB", tenths / 10, tenths % 10)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_names_size_bounds_and_type_without_opening_anything() {
        assert_eq!(rows().len(), 3);
        for name in [
            "../preview.png",
            "C:\\preview.png",
            "https://example.invalid/a.png",
            "p\u{202e}ng.png",
            "preview.pdf",
            " preview.png",
        ] {
            assert!(
                !valid_rows(&[AttachmentRow { name, ..SAMPLE[0] }]),
                "{name}"
            );
        }
        assert!(!valid_rows(&[SAMPLE[0], SAMPLE[0]]));
        assert!(!valid_rows(&[AttachmentRow {
            size_bytes: MAX_FILE_BYTES + 1,
            ..SAMPLE[0]
        }]));
    }

    #[test]
    fn matches_original_size_rounding_transition() {
        assert_eq!(size_label(0), "0 bytes");
        assert_eq!(size_label(1), "1 KB");
        assert_eq!(size_label(1023 * 1024), "1023 KB");
        assert_eq!(size_label(1023 * 1024 + 1), "1.0 MB");
        assert_eq!(size_label(5 * 1024 * 1024 / 4), "1.3 MB");
    }
}
