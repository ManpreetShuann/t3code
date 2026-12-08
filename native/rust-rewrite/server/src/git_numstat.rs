//! Inert parser for the pinned working-tree `diff-index -M --numstat -z`
//! output. This consumes only supplied bytes; paths are never interpreted or
//! opened. Review-only `--raw` records and change classifications are out of
//! scope. Unlike the original reader, malformed/truncated input is rejected
//! as a whole rather than skipped, and counts must be exactly representable
//! on the original JSON wire.

use std::{error::Error, fmt};

/// Same input ceiling as the pinned driver's local numstat command.
pub const MAX_NUMSTAT_BYTES: usize = 16 * 1024 * 1024;
/// Same row ceiling as the native status projection.
pub const MAX_NUMSTAT_ENTRIES: usize = 16_384;
const MAX_SAFE_COUNT: u64 = (1 << 53) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumstatError {
    Limit,
    Malformed,
    CountOverflow,
}

impl fmt::Display for NumstatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Limit => "Git numstat exceeded the parser limits.",
            Self::Malformed => "Invalid or truncated Git numstat.",
            Self::CountOverflow => "Git numstat count exceeds the JSON integer limit.",
        })
    }
}

impl Error for NumstatError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumstatEntry<'a> {
    /// Destination for a rename, otherwise the working-tree path.
    pub path: &'a [u8],
    pub previous_path: Option<&'a [u8]>,
    pub insertions: u64,
    pub deletions: u64,
}

/// Preserve input order and duplicate paths; aggregation and wire/path
/// validation belong to the status projection. A binary marker contributes
/// zero on its side, as in the pinned driver's reader.
pub fn parse_numstat(mut input: &[u8]) -> Result<Vec<NumstatEntry<'_>>, NumstatError> {
    if input.len() > MAX_NUMSTAT_BYTES {
        return Err(NumstatError::Limit);
    }
    let mut entries = Vec::new();
    while !input.is_empty() {
        if entries.len() == MAX_NUMSTAT_ENTRIES {
            return Err(NumstatError::Limit);
        }
        let header = take_field(&mut input)?;
        let mut fields = header.splitn(3, |&b| b == b'\t');
        let insertions = parse_count(fields.next().ok_or(NumstatError::Malformed)?)?;
        let deletions = parse_count(fields.next().ok_or(NumstatError::Malformed)?)?;
        let path = fields.next().ok_or(NumstatError::Malformed)?;
        let (path, previous_path) = if path.is_empty() {
            let previous = take_field(&mut input)?;
            let current = take_field(&mut input)?;
            if previous.is_empty() || current.is_empty() {
                return Err(NumstatError::Malformed);
            }
            (current, Some(previous))
        } else {
            (path, None)
        };
        entries.push(NumstatEntry {
            path,
            previous_path,
            insertions,
            deletions,
        });
    }
    Ok(entries)
}

fn take_field<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8], NumstatError> {
    let end = bytes
        .iter()
        .position(|&b| b == 0)
        .ok_or(NumstatError::Malformed)?;
    let (field, tail) = bytes.split_at(end);
    *bytes = &tail[1..];
    Ok(field)
}

fn parse_count(bytes: &[u8]) -> Result<u64, NumstatError> {
    if bytes == b"-" {
        return Ok(0);
    }
    if bytes.is_empty() {
        return Err(NumstatError::Malformed);
    }
    let mut value = 0u64;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return Err(NumstatError::Malformed);
        }
        // The running value never exceeds MAX_SAFE_COUNT, so this addition
        // and multiplication cannot overflow u64.
        value = value * 10 + u64::from(b - b'0');
        if value > MAX_SAFE_COUNT {
            return Err(NumstatError::CountOverflow);
        }
    }
    Ok(value)
}
