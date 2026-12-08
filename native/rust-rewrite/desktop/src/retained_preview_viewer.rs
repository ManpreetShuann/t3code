//! Private handoff for an offline, inert synthetic transcript excerpt.
//! The desktop does not open an artifact path or use a network credential.

use t3_native_protocol::{RetainedPreviewTranscript, RetainedPreviewTranscriptV2};

pub(crate) enum PreviewRecord {
    V1(RetainedPreviewTranscript),
    V2(RetainedPreviewTranscriptV2),
}

impl PreviewRecord {
    pub(crate) fn title(&self) -> &str {
        match self {
            Self::V1(transcript) => transcript.title(),
            Self::V2(transcript) => transcript.title(),
        }
    }
}

#[cfg(any(
    test,
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
use t3_native_protocol::RETAINED_PREVIEW_MAX_JSON_BYTES;

#[cfg(any(
    test,
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
const INVALID_RECORD: &str = "The saved synthetic preview record is invalid.";

#[cfg(any(
    test,
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
fn parse_record(input: &[u8]) -> Result<PreviewRecord, &'static str> {
    if input.len() > RETAINED_PREVIEW_MAX_JSON_BYTES {
        return Err(INVALID_RECORD);
    }
    // Each version parses the original bytes as its own strict typed map.
    // Do not use Value to select a version: it erases duplicate field names.
    if let Ok(record) = serde_json::from_slice::<RetainedPreviewTranscript>(input)
        && record.validate().is_ok()
    {
        return Ok(PreviewRecord::V1(record));
    }
    RetainedPreviewTranscriptV2::decode(input, |bytes| serde_json::from_slice(bytes))
        .map(PreviewRecord::V2)
        .map_err(|_| INVALID_RECORD)
}

// Use the same Linux anonymous-pipe identity and deadline checks as the
// retained ACP handoff. A named FIFO, regular file, or socket is not accepted.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(crate) fn load_stdin() -> Result<PreviewRecord, &'static str> {
    use std::{
        fs::{self, OpenOptions},
        io::{ErrorKind, Read},
        os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        thread,
        time::{Duration, Instant},
    };

    const FD: &str = "/proc/self/fd/0";
    const O_NONBLOCK: i32 = 0o4000;
    const PIPE_REQUIRED: &str = "The saved synthetic preview requires an anonymous stdin pipe.";
    const HANDOFF_TIMEOUT: &str = "The saved synthetic preview pipe did not finish in time.";

    let deadline = Instant::now() + Duration::from_secs(2);
    let link = fs::read_link(FD).map_err(|_| PIPE_REQUIRED)?;
    let inode = link
        .to_str()
        .and_then(|name| name.strip_prefix("pipe:["))
        .and_then(|name| name.strip_suffix(']'))
        .and_then(|digits| digits.parse::<u64>().ok())
        .ok_or(PIPE_REQUIRED)?;
    let mut pipe = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(FD)
        .map_err(|_| PIPE_REQUIRED)?;
    let metadata = pipe.metadata().map_err(|_| PIPE_REQUIRED)?;
    if !metadata.file_type().is_fifo() || metadata.ino() != inode {
        return Err(PIPE_REQUIRED);
    }

    let mut input = vec![0; RETAINED_PREVIEW_MAX_JSON_BYTES + 1];
    let mut length = 0;
    let result = loop {
        if Instant::now() >= deadline {
            break Err(HANDOFF_TIMEOUT);
        }
        match pipe.read(&mut input[length..]) {
            Ok(0) => break parse_record(&input[..length]),
            Ok(count) => {
                length += count;
                if length > RETAINED_PREVIEW_MAX_JSON_BYTES {
                    break Err(INVALID_RECORD);
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(
                Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
            ),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => break Err(INVALID_RECORD),
        }
    };
    input.fill(0);
    result
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub(crate) fn load_stdin() -> Result<PreviewRecord, &'static str> {
    Err("Anonymous saved synthetic preview launch is unavailable on this platform.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_validated_preview_literal_only() {
        let record = parse_record(
            br#"{
            "formatVersion":1,"title":"Titled preview","prompt":"<user>",
            "reply":"**literal**","completedAt":"2026-12-08T04:00:00.000Z"
        }"#,
        )
        .unwrap();
        let PreviewRecord::V1(record) = record else {
            panic!("expected an unchanged v1 record");
        };
        assert_eq!(record.title(), "Titled preview");
        assert_eq!(record.prompt(), "<user>");
        assert_eq!(record.reply(), "**literal**");
    }

    #[test]
    fn accepts_exact_two_turn_record_in_literal_order() {
        let PreviewRecord::V2(record) = parse_record(
            br#"{
                "formatVersion":2,"title":"Two turns",
                "turns":[
                    {"prompt":"<first>","reply":"**first reply**","completedAt":"2026-12-08T04:00:00.000Z"},
                    {"prompt":"<second>","reply":"**second reply**","completedAt":"2026-12-08T04:01:00.000Z"}
                ]
            }"#,
        )
        .unwrap() else {
            panic!("expected an exact v2 record");
        };
        let [first, second] = record.turns();
        assert_eq!(
            [
                first.prompt(),
                first.reply(),
                second.prompt(),
                second.reply()
            ],
            ["<first>", "**first reply**", "<second>", "**second reply**"]
        );
    }

    #[test]
    fn rejects_wrong_mixed_duplicate_and_incomplete_versions() {
        let turn =
            r#"{"prompt":"prompt","reply":"reply","completedAt":"2026-12-08T04:00:00.000Z"}"#;
        for input in [
            format!(r#"{{"formatVersion":1,"title":"Archive","turns":[{turn},{turn}]}}"#),
            format!(r#"{{"formatVersion":2,"title":"Archive","turns":[{turn}]}}"#),
            format!(
                r#"{{"formatVersion":2,"title":"Archive","prompt":"not allowed","turns":[{turn},{turn}]}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"formatVersion":2,"title":"Archive","turns":[{turn},{turn}]}}"#
            ),
            format!(r#"{{"formatVersion":3,"title":"Archive","turns":[{turn},{turn}]}}"#),
        ] {
            assert!(parse_record(input.as_bytes()).is_err());
        }
    }

    #[test]
    fn refuses_oversize_unknown_and_trailing_records() {
        assert!(parse_record(&vec![b' '; RETAINED_PREVIEW_MAX_JSON_BYTES + 1]).is_err());
        assert!(
            parse_record(
                br#"{
            "formatVersion":1,"title":"Preview","prompt":"Hi","reply":"Hello",
            "completedAt":"2026-12-08T04:00:00.000Z","token":"not allowed"
        }"#
            )
            .is_err()
        );
        assert!(
            parse_record(
                br#"{
            "formatVersion":1,"title":"Preview","prompt":"Hi","reply":"Hello",
            "completedAt":"2026-12-08T04:00:00.000Z"
        }{}"#
            )
            .is_err()
        );
    }
}
