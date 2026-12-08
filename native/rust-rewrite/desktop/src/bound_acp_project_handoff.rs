//! Read one trusted launch record from an explicitly selected anonymous stdin
//! pipe. No automatic discovery, command-line credential or environment fallback.

use super::bound_acp_project_client::BoundAcpProjectClient;

pub(crate) struct BoundAcpProjectHandoff {
    pub(crate) project: String,
    pub(crate) thread: String,
    pub(crate) command: String,
    pub(crate) second_command: Option<String>,
    pub(crate) allow_second_stop: bool,
    pub(crate) client: BoundAcpProjectClient,
}

impl BoundAcpProjectHandoff {
    pub(crate) fn load_stdin() -> Result<Self, &'static str> {
        load_pipe()
    }
}

#[cfg(any(
    test,
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
mod record {
    use super::{super::bound_acp_project_wire::valid_command_id, BoundAcpProjectHandoff};

    pub(super) const MAX_BYTES: usize = 2048;
    pub(super) const INVALID: &str = "The bound ACP launch record is invalid.";

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Record<'a> {
        address: &'a str,
        bearer: &'a str,
        project_id: &'a str,
        thread_id: &'a str,
        command_id: &'a str,
        #[serde(default, borrow, deserialize_with = "present_second_command")]
        second_command_id: Option<&'a str>,
        #[serde(default, deserialize_with = "present_stop_permission")]
        allow_second_stop: bool,
    }

    fn present_second_command<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<&'de str>, D::Error> {
        <&str as serde::Deserialize>::deserialize(deserializer).map(Some)
    }

    fn present_stop_permission<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<bool, D::Error> {
        if <bool as serde::Deserialize>::deserialize(deserializer)? {
            Ok(true)
        } else {
            Err(serde::de::Error::custom(
                "expected an explicit positive Stop permission",
            ))
        }
    }

    pub(super) fn parse(input: &[u8]) -> Result<BoundAcpProjectHandoff, &'static str> {
        if input.len() > MAX_BYTES {
            return Err(INVALID);
        }
        let record: Record<'_> = serde_json::from_slice(input).map_err(|_| INVALID)?;
        if ![record.project_id, record.thread_id, record.command_id]
            .into_iter()
            .all(valid_command_id)
            || record.second_command_id.is_some_and(|second| {
                !valid_command_id(second)
                    || [record.command_id, record.project_id, record.thread_id].contains(&second)
            })
            || (record.allow_second_stop && record.second_command_id.is_none())
        {
            return Err(INVALID);
        }
        let address = record.address.parse().map_err(|_| INVALID)?;
        let mut client =
            super::BoundAcpProjectClient::new(address, record.bearer).map_err(|_| INVALID)?;
        if record.allow_second_stop {
            client = client
                .with_second_stop_command(record.second_command_id.ok_or(INVALID)?)
                .map_err(|_| INVALID)?;
        }
        Ok(BoundAcpProjectHandoff {
            project: record.project_id.to_owned(),
            thread: record.thread_id.to_owned(),
            command: record.command_id.to_owned(),
            second_command: record.second_command_id.map(str::to_owned),
            allow_second_stop: record.allow_second_stop,
            client,
        })
    }
}

// Linux uses the same O_NONBLOCK value on the supported x86_64 and aarch64
// architectures. Reopening the pipe this way leaves the inherited descriptor
// untouched and makes the deadline independent of whether the writer closes.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn load_pipe() -> Result<BoundAcpProjectHandoff, &'static str> {
    use record::{INVALID, MAX_BYTES, parse};
    use std::{
        fs::{self, OpenOptions},
        io::{ErrorKind, Read},
        os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        thread,
        time::{Duration, Instant},
    };

    const STDIN_FD: &str = "/proc/self/fd/0";
    const O_NONBLOCK: i32 = 0o4000;
    const PIPE_REQUIRED: &str = "The bound ACP launch requires an anonymous stdin pipe.";
    const TIME_LIMIT: &str = "The bound ACP launch pipe did not finish in time.";

    let deadline = Instant::now() + Duration::from_secs(2);
    let link = fs::read_link(STDIN_FD).map_err(|_| PIPE_REQUIRED)?;
    let inode = link
        .to_str()
        .and_then(|name| name.strip_prefix("pipe:["))
        .and_then(|name| name.strip_suffix(']'))
        .and_then(|digits| digits.parse::<u64>().ok())
        .ok_or(PIPE_REQUIRED)?;
    let mut pipe = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(STDIN_FD)
        .map_err(|_| PIPE_REQUIRED)?;
    let metadata = pipe.metadata().map_err(|_| PIPE_REQUIRED)?;
    if !metadata.file_type().is_fifo() || metadata.ino() != inode {
        return Err(PIPE_REQUIRED);
    }

    // Require EOF even if a partial record appears valid, so a second
    // record or a stalled writer can never launch the bound mode.
    let mut input = [0; MAX_BYTES + 1];
    let mut length = 0;
    let outcome = loop {
        if Instant::now() >= deadline {
            break Err(TIME_LIMIT);
        }
        match pipe.read(&mut input[length..]) {
            Ok(0) => break parse(&input[..length]),
            Ok(count) => {
                length += count;
                if length > MAX_BYTES {
                    break Err(INVALID);
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(
                    Duration::from_millis(5)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => break Err(INVALID),
        }
    };
    input.fill(0);
    outcome
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn load_pipe() -> Result<BoundAcpProjectHandoff, &'static str> {
    Err("Anonymous bound ACP launch handoff is unavailable on this platform.")
}

#[cfg(test)]
mod tests {
    use super::record::{INVALID, MAX_BYTES, parse};

    const PROJECT: &str = "417195bb-38c8-4659-8380-60f06db746a9";
    const THREAD: &str = "194036bb-978c-4895-a932-ee9114492e83";
    const COMMAND: &str = "453550d6-bb6c-4fae-bf98-959c1dfb36ff";
    const SECOND: &str = "953550d6-bb6c-4fae-bf98-959c1dfb36ef";
    const TOKEN: &str = "abcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcd";

    fn record() -> serde_json::Value {
        serde_json::json!({
            "address":"127.0.0.1:4010",
            "bearer":TOKEN,
            "projectId":PROJECT,
            "threadId":THREAD,
            "commandId":COMMAND,
        })
    }

    #[test]
    fn strict_one_record_constructs_only_the_opt_in_client() {
        let mut bytes = record().to_string().into_bytes();
        bytes.push(b'\n');
        let handoff = parse(&bytes).unwrap();
        assert_eq!(
            (
                handoff.project.as_str(),
                handoff.thread.as_str(),
                handoff.command.as_str()
            ),
            (PROJECT, THREAD, COMMAND)
        );
        assert!(parse(&[bytes.clone(), bytes].concat()).is_err());
        assert!(parse(&vec![b' '; MAX_BYTES + 1]).is_err());
        let duplicate = record().to_string().replace(
            "\"projectId\":",
            &format!("\"projectId\":\"{PROJECT}\",\"projectId\":"),
        );
        assert!(parse(duplicate.as_bytes()).is_err());
    }

    #[test]
    fn rejects_untrusted_or_incompatible_fields_without_echo() {
        for (key, value) in [
            ("address", "example.test:4010".to_owned()),
            ("address", "192.0.2.1:4010".to_owned()),
            ("address", "127.0.0.1:0".to_owned()),
            ("bearer", "DO NOT ECHO THIS".to_owned()),
            ("projectId", PROJECT.to_uppercase()),
            (
                "threadId",
                "194036bb-978c-5895-a932-ee9114492e83".to_owned(),
            ),
            ("commandId", "irrelevant".to_owned()),
            ("profile", "synthetic".to_owned()),
        ] {
            let mut malformed = record();
            malformed[key] = serde_json::Value::String(value);
            assert_eq!(parse(malformed.to_string().as_bytes()).err(), Some(INVALID));
        }
    }

    #[test]
    fn only_a_distinct_canonical_preissued_second_command_is_accepted() {
        let decode = |value: &serde_json::Value| parse(value.to_string().as_bytes());
        let mut value = record();
        assert!(decode(&value).unwrap().second_command.is_none());
        value["secondCommandId"] = serde_json::json!(SECOND);
        assert_eq!(
            decode(&value).unwrap().second_command.as_deref(),
            Some(SECOND)
        );
        for invalid in [
            serde_json::Value::Null,
            serde_json::json!(4),
            serde_json::json!(COMMAND),
            serde_json::json!(PROJECT),
            serde_json::json!(THREAD),
            serde_json::json!(SECOND.to_uppercase()),
        ] {
            value["secondCommandId"] = invalid;
            assert_eq!(decode(&value).err(), Some(INVALID));
        }
        value["secondCommandId"] = serde_json::json!(SECOND);
        let duplicate = value.to_string().replace(
            "\"secondCommandId\":",
            &format!("\"secondCommandId\":\"{SECOND}\",\"secondCommandId\":"),
        );
        assert_eq!(parse(duplicate.as_bytes()).err(), Some(INVALID));
    }

    #[test]
    fn second_stop_permission_requires_exact_positive_flag_and_second_id() {
        let decode = |value: &serde_json::Value| parse(value.to_string().as_bytes());
        let mut value = record();
        value["allowSecondStop"] = serde_json::json!(true);
        assert_eq!(decode(&value).err(), Some(INVALID));
        value["secondCommandId"] = serde_json::json!(SECOND);
        let handoff = decode(&value).unwrap();
        assert!(handoff.allow_second_stop);
        assert!(handoff.client.can_stop_second(SECOND));
        assert!(!handoff.client.can_stop_second(COMMAND));
        for invalid in [
            serde_json::json!(false),
            serde_json::json!("true"),
            serde_json::Value::Null,
        ] {
            value["allowSecondStop"] = invalid;
            assert_eq!(decode(&value).err(), Some(INVALID));
        }
        value.as_object_mut().unwrap().remove("allowSecondStop");
        let legacy = decode(&value).unwrap();
        assert!(!legacy.allow_second_stop);
        assert!(!legacy.client.can_stop_second(SECOND));
        let duplicate = value.to_string().replacen(
            '{',
            r#"{"allowSecondStop":true,"allowSecondStop":true,"#,
            1,
        );
        assert_eq!(parse(duplicate.as_bytes()).err(), Some(INVALID));
    }
}
