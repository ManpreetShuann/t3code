//! Headless verification of the bundled attachment display rows.
//! This reads metadata values only; there is no path, URL, file reader or opener.

use crate::sample_attachment_data::{self, Availability};

pub(crate) fn check() -> Result<(), &'static str> {
    const EXPECTED: &[(&str, &str, &str, u32, &str, Availability, &str)] = &[
        (
            "layout-preview.png",
            "image/png",
            "Image",
            49_152,
            "48 KB",
            Availability::MetadataOnly,
            "Metadata only",
        ),
        (
            "release-notes.txt",
            "text/plain",
            "Text",
            1_770,
            "2 KB",
            Availability::MetadataOnly,
            "Metadata only",
        ),
        (
            "build-summary.pdf",
            "application/pdf",
            "Document",
            1_258_291,
            "1.2 MB",
            Availability::Unavailable,
            "Unavailable",
        ),
    ];
    let rows = sample_attachment_data::rows();
    if rows.len() != EXPECTED.len()
        || !rows.iter().zip(EXPECTED).all(
            |(row, &(name, mime, kind, size_bytes, size, availability, label))| {
                row.name == name
                    && row.family.mime_type() == mime
                    && row.family.label() == kind
                    && row.size_bytes == size_bytes
                    && row.size_label() == size
                    && row.availability == availability
                    && row.availability.label() == label
            },
        )
    {
        return Err("The bundled attachment rows did not retain their ordered display metadata.");
    }
    if rows.iter().enumerate().any(|(index, row)| {
        row.id.is_empty() || rows[..index].iter().any(|prior| prior.id == row.id)
    }) {
        return Err("The bundled attachment rows do not have unique display identities.");
    }
    if !rows
        .iter()
        .map(|row| row.id)
        .eq(sample_attachment_data::rows().iter().map(|row| row.id))
    {
        return Err("Reopening the sample changed its immutable attachment metadata.");
    }
    Ok(())
}
