//! Payload decoding and tagged errors for the original `terminal.ts` schemas.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

pub const DEFAULT_TERMINAL_ID: &str = "term-1";
pub const WRITE_MAX_LENGTH: usize = 65_536;
pub const BRACKETED_PASTE_START: &str = "\u{1b}[200~";
pub const BRACKETED_PASTE_END: &str = "\u{1b}[201~";

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionKey {
    pub thread_id: String,
    pub terminal_id: String,
}

/// A launch's optional fields, shared by `terminal.open` and `terminal.attach`.
#[derive(Clone, Debug, Default)]
pub struct Launch {
    /// `None` when absent; `Some(None)` for an explicit `null`.
    pub worktree_path: Option<Option<String>>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub env: Option<BTreeMap<String, String>>,
    pub provider_instance_id: Option<String>,
    pub stop_on_settle: Option<bool>,
}

pub struct OpenInput {
    pub key: SessionKey,
    pub cwd: String,
    pub launch: Launch,
}

pub struct AttachInput {
    pub key: SessionKey,
    pub cwd: Option<String>,
    pub launch: Launch,
    pub restart_if_not_running: bool,
    pub resume: bool,
    pub max_history_bytes: Option<usize>,
    pub supports_sequence_state: bool,
}

pub struct ObserveInput {
    pub key: SessionKey,
    pub supports_sequence_state: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Start,
    Continue,
    End,
    Abort,
}

pub struct WriteInput {
    pub key: SessionKey,
    pub data: String,
    pub bracketed_paste: Option<Phase>,
    pub plain_write: Option<Phase>,
    pub binary: bool,
    pub reply: bool,
    pub expected_pid: Option<u32>,
}

pub struct ResizeInput {
    pub key: SessionKey,
    pub cols: u16,
    pub rows: u16,
}

pub struct CloseInput {
    pub thread_id: String,
    pub terminal_id: Option<String>,
    pub delete_history: bool,
}

type Decoded<T> = Result<T, String>;

fn object(payload: &Value) -> Decoded<&Map<String, Value>> {
    payload
        .as_object()
        .ok_or_else(|| "Expected an object".to_owned())
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// `undefined` and an absent key decode alike; JSON has no `undefined`.
fn optional<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    fields.get(key)
}

fn trimmed_non_empty(value: &Value, key: &str) -> Decoded<String> {
    let text = value
        .as_str()
        .ok_or_else(|| format!("Expected a string at [\"{key}\"]"))?;
    // `String.prototype.trim` removes the same Unicode whitespace as `char::is_whitespace`
    // plus U+FEFF.
    let trimmed = text.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
    if trimmed.is_empty() {
        return Err(format!("Expected a non-blank string at [\"{key}\"]"));
    }
    Ok(trimmed.to_owned())
}

fn required_trimmed(fields: &Map<String, Value>, key: &str) -> Decoded<String> {
    let value = fields
        .get(key)
        .ok_or_else(|| format!("Missing key at [\"{key}\"]"))?;
    trimmed_non_empty(value, key)
}

fn terminal_id(value: &Value) -> Decoded<String> {
    let id = trimmed_non_empty(value, "terminalId")?;
    if utf16_len(&id) > 128 {
        return Err("Expected a value with a length of at most 128 at [\"terminalId\"]".into());
    }
    Ok(id)
}

fn session_key(fields: &Map<String, Value>) -> Decoded<SessionKey> {
    Ok(SessionKey {
        thread_id: required_trimmed(fields, "threadId")?,
        terminal_id: terminal_id(
            fields
                .get("terminalId")
                .ok_or("Missing key at [\"terminalId\"]")?,
        )?,
    })
}

fn optional_bool(fields: &Map<String, Value>, key: &str) -> Decoded<Option<bool>> {
    optional(fields, key)
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| format!("Expected a boolean at [\"{key}\"]"))
        })
        .transpose()
}

fn bounded_int(value: &Value, key: &str, min: i64, max: i64) -> Decoded<i64> {
    let number = value
        .as_f64()
        .filter(|number| number.fract() == 0.0 && number.is_finite())
        .ok_or_else(|| format!("Expected an integer at [\"{key}\"]"))?;
    if number < min as f64 || number > max as f64 {
        return Err(format!(
            "Expected a value between {min} and {max} at [\"{key}\"]"
        ));
    }
    Ok(number as i64)
}

fn grid(value: &Value, key: &str, max: i64) -> Decoded<u16> {
    bounded_int(value, key, 1, max).map(|value| value as u16)
}

fn optional_grid(fields: &Map<String, Value>, key: &str, max: i64) -> Decoded<Option<u16>> {
    optional(fields, key)
        .map(|value| grid(value, key, max))
        .transpose()
}

/// `Schema.Record` skips entries whose key fails the key schema, then checks
/// the values and the entry count of what is left.
fn env(value: &Value) -> Decoded<BTreeMap<String, String>> {
    let fields = value.as_object().ok_or("Expected an object at [\"env\"]")?;
    let mut env = BTreeMap::new();
    for (key, value) in fields {
        let valid_key = utf16_len(key) <= 128
            && key
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && key
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
        if !valid_key {
            continue;
        }
        let value = value
            .as_str()
            .filter(|value| utf16_len(value) <= 8_192)
            .ok_or_else(|| format!("Invalid environment variable value at [\"env\"][\"{key}\"]"))?;
        env.insert(key.clone(), value.to_owned());
    }
    if env.len() > 128 {
        return Err("Expected a value with at most 128 entries at [\"env\"]".into());
    }
    Ok(env)
}

fn provider_instance_id(value: &Value) -> Decoded<String> {
    let id = trimmed_non_empty(value, "providerInstanceId")?;
    let valid = utf16_len(&id) <= 64
        && id
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    if !valid {
        return Err("Invalid provider instance id at [\"providerInstanceId\"]".into());
    }
    Ok(id)
}

fn launch(fields: &Map<String, Value>) -> Decoded<Launch> {
    Ok(Launch {
        worktree_path: optional(fields, "worktreePath")
            .map(|value| match value {
                Value::Null => Ok(None),
                value => trimmed_non_empty(value, "worktreePath").map(Some),
            })
            .transpose()?,
        cols: optional_grid(fields, "cols", 1000)?,
        rows: optional_grid(fields, "rows", 500)?,
        env: optional(fields, "env").map(env).transpose()?,
        provider_instance_id: optional(fields, "providerInstanceId")
            .map(provider_instance_id)
            .transpose()?,
        stop_on_settle: optional_bool(fields, "stopOnSettle")?,
    })
}

pub fn open(payload: &Value) -> Decoded<OpenInput> {
    let fields = object(payload)?;
    Ok(OpenInput {
        key: session_key(fields)?,
        cwd: required_trimmed(fields, "cwd")?,
        launch: launch(fields)?,
    })
}

pub fn attach(payload: &Value) -> Decoded<AttachInput> {
    let fields = object(payload)?;
    Ok(AttachInput {
        key: session_key(fields)?,
        cwd: optional(fields, "cwd")
            .map(|value| trimmed_non_empty(value, "cwd"))
            .transpose()?,
        launch: launch(fields)?,
        restart_if_not_running: optional_bool(fields, "restartIfNotRunning")?.unwrap_or(false),
        resume: optional_bool(fields, "resume")?.unwrap_or(false),
        max_history_bytes: optional(fields, "maxHistoryBytes")
            .map(|value| {
                bounded_int(value, "maxHistoryBytes", 0, i64::MAX)
                    .map(|bytes| usize::try_from(bytes).unwrap_or(usize::MAX))
            })
            .transpose()?,
        supports_sequence_state: optional_bool(fields, "supportsSnapshotSequenceState")?
            .unwrap_or(false),
    })
}

pub fn observe(payload: &Value) -> Decoded<ObserveInput> {
    let fields = object(payload)?;
    Ok(ObserveInput {
        key: session_key(fields)?,
        supports_sequence_state: optional_bool(fields, "supportsSnapshotSequenceState")?
            .unwrap_or(false),
    })
}

fn phase(fields: &Map<String, Value>, key: &str) -> Decoded<Option<Phase>> {
    optional(fields, key)
        .map(|value| match value.as_str() {
            Some("start") => Ok(Phase::Start),
            Some("continue") => Ok(Phase::Continue),
            Some("end") => Ok(Phase::End),
            Some("abort") => Ok(Phase::Abort),
            _ => Err(format!(
                "Expected \"start\" | \"continue\" | \"end\" | \"abort\" at [\"{key}\"]"
            )),
        })
        .transpose()
}

pub fn write(payload: &Value) -> Decoded<WriteInput> {
    let fields = object(payload)?;
    let key = session_key(fields)?;
    let data = fields
        .get("data")
        .and_then(Value::as_str)
        .ok_or("Expected a string at [\"data\"]")?;
    if utf16_len(data) > WRITE_MAX_LENGTH {
        return Err(format!(
            "Expected a value with a length of at most {WRITE_MAX_LENGTH} at [\"data\"]"
        ));
    }
    let plain_write = phase(fields, "plainWrite")?;
    if (plain_write == Some(Phase::Abort)) != data.is_empty() {
        return Err("Expected empty data exactly when plainWrite is \"abort\"".into());
    }
    let expected_pid = optional(fields, "expectedPid")
        .map(|value| {
            bounded_int(value, "expectedPid", 1, i64::from(u32::MAX)).map(|pid| pid as u32)
        })
        .transpose()?;
    Ok(WriteInput {
        key,
        data: data.to_owned(),
        bracketed_paste: phase(fields, "bracketedPaste")?,
        plain_write,
        binary: optional_bool(fields, "binary")?.unwrap_or(false),
        reply: optional_bool(fields, "reply")?.unwrap_or(false),
        expected_pid,
    })
}

pub fn resize(payload: &Value) -> Decoded<ResizeInput> {
    let fields = object(payload)?;
    Ok(ResizeInput {
        key: session_key(fields)?,
        cols: grid(
            fields.get("cols").ok_or("Missing key at [\"cols\"]")?,
            "cols",
            1000,
        )?,
        rows: grid(
            fields.get("rows").ok_or("Missing key at [\"rows\"]")?,
            "rows",
            500,
        )?,
    })
}

pub fn clear(payload: &Value) -> Decoded<SessionKey> {
    session_key(object(payload)?)
}

pub fn close(payload: &Value) -> Decoded<CloseInput> {
    let fields = object(payload)?;
    Ok(CloseInput {
        thread_id: required_trimmed(fields, "threadId")?,
        terminal_id: optional(fields, "terminalId")
            .map(terminal_id)
            .transpose()?,
        delete_history: optional_bool(fields, "deleteHistory")?.unwrap_or(false),
    })
}

/// `Schema.Struct({})` accepts any value but `null` and `undefined`.
pub fn subscribe_metadata(payload: &Value) -> Decoded<()> {
    if payload.is_null() {
        return Err("Expected object | array".into());
    }
    Ok(())
}

/// `Schema.Defect` encodes an `Error` as its name and message.
fn defect(message: impl Into<String>) -> Value {
    json!({ "name": "Error", "message": message.into() })
}

pub fn invalid_payload(method: &str, message: &str) -> Value {
    json!({
        "_tag": "InvalidPayload",
        "method": method,
        "message": message,
    })
}

pub fn cwd_not_found(cwd: &str) -> Value {
    json!({ "_tag": "TerminalCwdNotFoundError", "cwd": cwd })
}

pub fn cwd_not_directory(cwd: &str) -> Value {
    json!({ "_tag": "TerminalCwdNotDirectoryError", "cwd": cwd })
}

pub fn cwd_stat(cwd: &str, cause: &std::io::Error) -> Value {
    json!({ "_tag": "TerminalCwdStatError", "cwd": cwd, "cause": defect(cause.to_string()) })
}

pub fn history_error(operation: &str, key: &SessionKey, cause: &std::io::Error) -> Value {
    json!({
        "_tag": "TerminalHistoryError",
        "operation": operation,
        "threadId": key.thread_id,
        "terminalId": key.terminal_id,
        "cause": defect(cause.to_string()),
    })
}

pub fn session_lookup(key: &SessionKey) -> Value {
    json!({
        "_tag": "TerminalSessionLookupError",
        "threadId": key.thread_id,
        "terminalId": key.terminal_id,
    })
}

pub fn not_running(key: &SessionKey) -> Value {
    json!({
        "_tag": "TerminalNotRunningError",
        "threadId": key.thread_id,
        "terminalId": key.terminal_id,
    })
}

pub fn process_changed() -> Value {
    json!({ "_tag": "TerminalProcessChangedError" })
}

pub fn provider_instance_not_found(id: &str) -> Value {
    json!({ "_tag": "TerminalProviderInstanceNotFoundError", "providerInstanceId": id })
}

pub fn write_error(key: &SessionKey, pid: u32, cause: &str) -> Value {
    json!({
        "_tag": "TerminalWriteError",
        "threadId": key.thread_id,
        "terminalId": key.terminal_id,
        "terminalPid": pid,
        "cause": defect(cause),
    })
}

pub fn resize_error(key: &SessionKey, pid: u32, cols: u16, rows: u16, cause: &str) -> Value {
    json!({
        "_tag": "TerminalResizeError",
        "threadId": key.thread_id,
        "terminalId": key.terminal_id,
        "terminalPid": pid,
        "cols": cols,
        "rows": rows,
        "cause": defect(cause),
    })
}

fn is_uuid_suffix(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, length)| {
            group.len() == length && group.chars().all(|ch| ch.is_ascii_hexdigit())
        })
}

/// `terminalNumber`: the N of `term-N` or `terminal-N`, optionally followed by a UUID.
fn terminal_number(terminal_id: &str) -> Option<&str> {
    let lower = terminal_id.to_ascii_lowercase();
    let prefix = ["terminal-", "term-"]
        .into_iter()
        .find(|prefix| lower.starts_with(prefix))?;
    let rest = &terminal_id[prefix.len()..];
    let digits = rest.len()
        - rest
            .trim_start_matches(|ch: char| ch.is_ascii_digit())
            .len();
    let suffix = &rest[digits..];
    let valid =
        digits > 0 && (suffix.is_empty() || suffix.strip_prefix('-').is_some_and(is_uuid_suffix));
    valid.then(|| &rest[..digits])
}

/// `getTerminalLabel`: "Terminal N" for numbered ids, else the id itself.
pub fn terminal_label(terminal_id: &str) -> String {
    terminal_number(terminal_id).map_or_else(
        || terminal_id.to_owned(),
        |number| format!("Terminal {number}"),
    )
}

/// Cuts a label to 128 UTF-16 units without splitting a surrogate pair.
pub fn truncate_label(value: &str) -> String {
    let mut units = 0;
    let mut out = String::new();
    for ch in value.chars() {
        units += ch.len_utf16();
        if units > 128 {
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_skips_invalid_names_like_schema_record() {
        let base = json!({ "threadId": "t", "terminalId": "term-1", "cwd": "/" });
        let with_env = |env: Value| {
            let mut payload = base.clone();
            payload["env"] = env;
            open(&payload)
        };
        let decoded = with_env(json!({ "1BAD": 5, "a-b": "x", "GOOD": "y" })).unwrap();
        assert_eq!(
            decoded.launch.env,
            Some(BTreeMap::from([("GOOD".to_owned(), "y".to_owned())]))
        );
        assert!(with_env(json!({ "GOOD": 5 })).is_err());
        assert!(with_env(json!([])).is_err());
        let many: Map<String, Value> = (0..129)
            .map(|index| (format!("K{index}"), json!("v")))
            .collect();
        assert!(with_env(Value::Object(many)).is_err());
        assert!(subscribe_metadata(&json!([])).is_ok());
        assert!(subscribe_metadata(&Value::Null).is_err());
    }

    #[test]
    fn trims_ids_and_rejects_blank_ones() {
        let key = clear(&json!({"threadId": " t ", "terminalId": "term-1\n"})).unwrap();
        assert_eq!(
            (key.thread_id.as_str(), key.terminal_id.as_str()),
            ("t", "term-1")
        );
        assert!(clear(&json!({"threadId": "  ", "terminalId": "term-1"})).is_err());
        assert!(clear(&json!({"threadId": "t", "terminalId": "x".repeat(129)})).is_err());
    }

    #[test]
    fn labels_numbered_terminals() {
        assert_eq!(terminal_label("term-2"), "Terminal 2");
        assert_eq!(
            terminal_label("Terminal-3-0123abcd-0000-0000-0000-0123456789ab"),
            "Terminal 3"
        );
        assert_eq!(terminal_label("term-x"), "term-x");
        assert_eq!(terminal_label("build"), "build");
    }

    #[test]
    fn write_requires_empty_data_exactly_for_abort() {
        let base = json!({"threadId": "t", "terminalId": "term-1"});
        let with = |extra: Value| {
            let mut payload = base.clone();
            payload
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            write(&payload)
        };
        assert!(with(json!({"data": ""})).is_err());
        assert!(with(json!({"data": "", "plainWrite": "abort"})).is_ok());
        assert!(with(json!({"data": "x", "plainWrite": "abort"})).is_err());
        assert!(with(json!({"data": "x", "binary": null})).is_err());
    }
}
