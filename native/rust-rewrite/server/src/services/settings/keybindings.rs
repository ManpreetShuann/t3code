//! `server.upsertKeybinding` and `server.removeKeybinding` over
//! `<state>/keybindings.json`, as `upsertKeybindingRule` and
//! `removeKeybindingRule` in apps/server/src/keybindings.ts write it. Rules are
//! compiled with the read-only `keybinding_config` compiler; the result is the
//! resolved state the file now gives.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use serde::Serialize;
use serde_json::{Value, json};

mod scratch_fs;
pub(crate) use scratch_fs::ScratchStore;

use super::store;
use crate::keybinding_config::{ResolvedRule, Shortcut, WhenNode, resolve_keybindings};

const MAX_KEYBINDINGS_COUNT: usize = 256;
const MAX_VALUE_LENGTH: usize = 64;
const MAX_WHEN_LENGTH: usize = 256;

/// A rule as the file stores it, fields in the original's order.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Rule {
    pub key: String,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

pub struct ConfigError {
    pub detail: String,
    pub cause: Option<String>,
}

impl ConfigError {
    fn new(detail: &str, cause: Option<String>) -> Self {
        Self {
            detail: detail.into(),
            cause,
        }
    }

    pub fn to_wire(&self, config_path: &Path) -> Value {
        let mut error = json!({
            "_tag": "KeybindingsConfigParseError",
            "configPath": config_path.to_string_lossy(),
            "detail": self.detail,
        });
        if let Some(cause) = &self.cause {
            error["cause"] = json!({"name": "Error", "message": cause});
        }
        error
    }
}

pub fn config_path(state_dir: &Path) -> PathBuf {
    state_dir.join("keybindings.json")
}

fn default_rules() -> &'static [Rule] {
    static DEFAULTS: OnceLock<Vec<Rule>> = OnceLock::new();
    DEFAULTS.get_or_init(|| {
        let values: Vec<Value> = serde_json::from_str(include_str!("default-keybindings.json"))
            .expect("pinned default keybindings are valid JSON");
        values.iter().filter_map(decode_rule).collect()
    })
}

fn js_whitespace(c: char) -> bool {
    matches!(c, '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
        '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// `TrimmedString` checked to 1..=max UTF-16 units.
fn trimmed(value: &Value, max: usize) -> Option<String> {
    let text = value.as_str()?.trim_matches(js_whitespace);
    (1..=max)
        .contains(&text.encode_utf16().count())
        .then(|| text.to_owned())
}

/// Compiles one rule alone. The custom rule is the last one the compiler returns.
fn compile(key: &str, command: &str, when: Option<&str>) -> Option<ResolvedRule> {
    let mut entry = json!({"key": key, "command": command});
    if let Some(when) = when {
        entry["when"] = when.into();
    }
    let state = resolve_keybindings(Some(&Value::Array(vec![entry]).to_string()));
    if state.issues.is_empty() {
        state.keybindings.last().cloned()
    } else {
        None
    }
}

fn valid_command(command: &str) -> bool {
    compile("a", command, None).is_some()
}

/// `KeybindingRule` decoding: trimmed key and when, a known command.
fn decode_rule(value: &Value) -> Option<Rule> {
    let key = trimmed(value.get("key")?, MAX_VALUE_LENGTH)?;
    let command = value
        .get("command")?
        .as_str()
        .filter(|c| valid_command(c))?
        .to_owned();
    let when = match value.get("when") {
        None => None,
        Some(when) => Some(trimmed(when, MAX_WHEN_LENGTH)?),
    };
    Some(Rule { key, command, when })
}

fn compile_rule(rule: &Rule) -> Option<ResolvedRule> {
    compile(&rule.key, &rule.command, rule.when.as_deref())
}

fn encode_shortcut(shortcut: &Shortcut) -> Option<String> {
    let mut parts = Vec::new();
    for (on, name) in [
        (shortcut.mod_key, "mod"),
        (shortcut.meta_key, "meta"),
        (shortcut.ctrl_key, "ctrl"),
        (shortcut.alt_key, "alt"),
        (shortcut.shift_key, "shift"),
    ] {
        if on {
            parts.push(name);
        }
    }
    if shortcut.key.is_empty() || (shortcut.key != "+" && shortcut.key.contains('+')) {
        return None;
    }
    parts.push(if shortcut.key == " " {
        "space"
    } else {
        &shortcut.key
    });
    Some(parts.join("+"))
}

fn encode_when(node: &WhenNode) -> String {
    match node {
        WhenNode::Identifier { name } => name.clone(),
        WhenNode::Not { node } => format!("!({})", encode_when(node)),
        WhenNode::And { left, right } => {
            format!("({} && {})", encode_when(left), encode_when(right))
        }
        WhenNode::Or { left, right } => {
            format!("({} || {})", encode_when(left), encode_when(right))
        }
    }
}

/// `keybindingRuleIdentity`: compares parsed forms, so "cmd+k" matches "meta+k".
fn identity(rule: &Rule) -> (String, String, Option<String>) {
    let key = compile(&rule.key, "sidebar.toggle", None)
        .and_then(|resolved| encode_shortcut(&resolved.shortcut))
        .unwrap_or_else(|| rule.key.clone());
    let when = rule.when.as_ref().map(|when| {
        compile("a", "sidebar.toggle", Some(when))
            .and_then(|resolved| resolved.when_ast)
            .map(|ast| encode_when(&ast))
            .unwrap_or_else(|| when.clone())
    });
    (rule.command.clone(), key, when)
}

struct Entry {
    value: Value,
    rule: Option<Rule>,
    identity: Option<(String, String, Option<String>)>,
}

fn read_text(path: &Path) -> Result<Option<String>, ConfigError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ConfigError::new(
            "failed to read keybindings config",
            Some(error.to_string()),
        )),
    }
}

/// `loadWritableCustomKeybindingsConfig`: entries this build cannot decode
/// are written back unchanged.
fn load_writable(path: &Path) -> Result<Vec<Entry>, ConfigError> {
    let Some(text) = read_text(path)? else {
        return Ok(Vec::new());
    };
    let Some(Value::Array(entries)) = store::lenient_json(&text) else {
        return Err(ConfigError::new("expected JSON array", None));
    };
    Ok(entries.into_iter().map(decode_entry).collect())
}

fn decode_entry(value: Value) -> Entry {
    match decode_rule(&value).filter(|rule| compile_rule(rule).is_some()) {
        Some(rule) => Entry {
            value: serde_json::to_value(&rule).unwrap_or_default(),
            identity: Some(identity(&rule)),
            rule: Some(rule),
        },
        None => Entry {
            value,
            rule: None,
            identity: None,
        },
    }
}

fn write(path: &Path, entries: &[Value]) -> Result<(), ConfigError> {
    let text = serialize_entries(entries);
    store::write_atomically(path, text.as_bytes(), None).map_err(|error| {
        ConfigError::new(
            "failed to write keybindings config",
            Some(error.to_string()),
        )
    })
}

/// Pretty JSON like `JSON.stringify(entries, null, 2)`; decoded rules keep
/// the original field order.
fn serialize_entries(entries: &[Value]) -> String {
    if entries.is_empty() {
        return "[]\n".into();
    }
    let body: Vec<String> = entries
        .iter()
        .map(|entry| {
            let text = match decode_rule(entry) {
                Some(rule) if serde_json::to_value(&rule).ok().as_ref() == Some(entry) => {
                    serde_json::to_string_pretty(&rule)
                }
                _ => serde_json::to_string_pretty(entry),
            }
            .unwrap_or_default();
            format!("  {}", text.replace('\n', "\n  "))
        })
        .collect();
    format!("[\n{}\n]\n", body.join(",\n"))
}

/// The resolved state after a write, the original's `reloadAndEmit`.
fn reload(path: &Path) -> Result<Value, ConfigError> {
    let text = read_text(path)?;
    serde_json::to_value(resolve_keybindings(text.as_deref())).map_err(|error| {
        ConfigError::new("failed to read keybindings config", Some(error.to_string()))
    })
}

pub struct UpsertInput {
    pub rule: Rule,
    pub replace: Option<Rule>,
}

fn decode_target(value: &Value) -> Result<Rule, String> {
    if !value.is_object() {
        return Err("Expected an object".into());
    }
    let key = value
        .get("key")
        .and_then(|key| trimmed(key, MAX_VALUE_LENGTH))
        .ok_or("key: expected a string of 1 to 64 characters")?;
    let command = value
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| valid_command(command))
        .ok_or("command: expected a keybinding command")?
        .to_owned();
    let when = match value.get("when") {
        None => None,
        Some(when) => Some(
            trimmed(when, MAX_WHEN_LENGTH)
                .ok_or("when: expected a string of 1 to 256 characters")?,
        ),
    };
    Ok(Rule { key, command, when })
}

pub fn decode_remove(payload: &Value) -> Result<Rule, String> {
    decode_target(payload)
}

pub fn decode_upsert(payload: &Value) -> Result<UpsertInput, String> {
    let rule = decode_target(payload)?;
    let replace = match payload.get("replace") {
        None => None,
        Some(target) => {
            Some(decode_target(target).map_err(|problem| format!("replace.{problem}"))?)
        }
    };
    Ok(UpsertInput { rule, replace })
}

pub async fn upsert(state_dir: &Path, input: &UpsertInput) -> Result<Value, ConfigError> {
    let path = config_path(state_dir);
    let lock = store::write_lock(&path);
    let _guard = lock.lock().await;
    let custom = load_writable(&path)?;
    let rule = &input.rule;
    let rule_identity = identity(rule);
    let replace_identity = input.replace.as_ref().map(identity);
    let defaults: Vec<(&Rule, _)> = default_rules()
        .iter()
        .map(|entry| (entry, identity(entry)))
        .collect();
    let is_replace = |id: &(String, String, Option<String>)| replace_identity.as_ref() == Some(id);

    // A saved rule overrides every inherited default for its command, so the
    // defaults still visible for it are saved alongside.
    let mut siblings = Vec::new();
    let replaces_default_or_nothing = match &input.replace {
        None => true,
        Some(target) => {
            target.command == rule.command && defaults.iter().any(|(_, id)| is_replace(id))
        }
    };
    if replaces_default_or_nothing
        && !custom.iter().any(|entry| {
            entry
                .rule
                .as_ref()
                .is_some_and(|saved| saved.command == rule.command)
        })
        && compile_rule(rule).is_some()
    {
        let custom_rules: Vec<&Rule> = custom
            .iter()
            .filter_map(|entry| entry.rule.as_ref())
            .collect();
        let visible: Vec<ResolvedRule> = resolve_keybindings(Some(
            &serde_json::to_string(&custom_rules).unwrap_or_default(),
        ))
        .keybindings
        .into_iter()
        .filter(|binding| binding.command == rule.command)
        .collect();
        siblings = defaults
            .iter()
            .filter(|(entry, id)| {
                entry.command == rule.command && !is_replace(id) && *id != rule_identity
            })
            .filter(|(entry, _)| {
                compile_rule(entry).is_some_and(|resolved| visible.contains(&resolved))
            })
            .map(|(entry, _)| (*entry).clone())
            .collect();
    }
    let retained: Vec<&Entry> = custom
        .iter()
        .filter(|entry| match &entry.identity {
            None => true,
            Some(id) => !is_replace(id) && *id != rule_identity,
        })
        .collect();
    let available = MAX_KEYBINDINGS_COUNT - 1;
    if !siblings.is_empty() && retained.len() + siblings.len() > available {
        return Err(ConfigError::new(
            "Not enough room to save this shortcut and its inherited shortcuts.",
            None,
        ));
    }
    let mut next: Vec<Value> = siblings
        .iter()
        .map(|sibling| serde_json::to_value(sibling).unwrap_or_default())
        .collect();
    let skip = retained.len().saturating_sub(available);
    next.extend(retained[skip..].iter().map(|entry| entry.value.clone()));
    next.push(serde_json::to_value(rule).unwrap_or_default());
    write(&path, &next)?;
    reload(&path)
}

pub async fn remove(state_dir: &Path, target: &Rule) -> Result<Value, ConfigError> {
    let path = config_path(state_dir);
    let lock = store::write_lock(&path);
    let _guard = lock.lock().await;
    let custom = load_writable(&path)?;
    let target = identity(target);
    let next: Vec<Value> = custom
        .into_iter()
        .filter(|entry| entry.identity.as_ref() != Some(&target))
        .map(|entry| entry.value)
        .collect();
    write(&path, &next)?;
    reload(&path)
}

fn safe_scratch_text(raw: &str) -> bool {
    !raw.chars().any(|ch| {
        ch.is_control()
            || matches!(
                ch,
                '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}' | '\u{feff}'
            )
    })
}

fn native_rule(rule: &Rule) -> bool {
    safe_scratch_text(&rule.key)
        && rule.when.as_deref().is_none_or(safe_scratch_text)
        && compile_rule(rule).is_some()
}

fn scratch_error() -> ConfigError {
    ConfigError::new("Native scratch keybindings are unavailable.", None)
}

fn load_scratch(store: &ScratchStore) -> Result<Vec<Entry>, ConfigError> {
    let Some(raw) = store.read().map_err(|_| scratch_error())? else {
        return Ok(Vec::new());
    };
    let entries: Vec<Value> = serde_json::from_str(&raw).map_err(|_| scratch_error())?;
    if entries.len() > MAX_KEYBINDINGS_COUNT {
        return Err(scratch_error());
    }
    let mut identities = std::collections::HashSet::new();
    entries
        .into_iter()
        .map(|value| {
            if !value.as_object().is_some_and(|fields| {
                fields
                    .keys()
                    .all(|key| matches!(key.as_str(), "command" | "key" | "when"))
            }) {
                return Err(scratch_error());
            }
            let entry = decode_entry(value);
            if entry.rule.as_ref().is_none_or(|rule| !native_rule(rule))
                || entry
                    .identity
                    .as_ref()
                    .is_none_or(|id| !identities.insert(id.clone()))
            {
                return Err(scratch_error());
            }
            Ok(entry)
        })
        .collect()
}

pub const NATIVE_LIST: &str = "native.settings.listScratchKeybindings";
pub const NATIVE_UPSERT: &str = "native.settings.upsertScratchKeybinding";
pub const NATIVE_REMOVE: &str = "native.settings.removeScratchKeybinding";

pub fn owns_native(tag: &str) -> bool {
    matches!(tag, NATIVE_LIST | NATIVE_UPSERT | NATIVE_REMOVE)
}

pub async fn native_dispatch(
    ctx: &crate::services::ServiceContext,
    store: &ScratchStore,
    tag: &str,
    payload: &Value,
) -> crate::services::Dispatch {
    use crate::services::{Dispatch, missing_scope};

    const SCOPE: &str = "settings:write";
    if !ctx.has_scope(SCOPE) {
        return missing_scope(SCOPE);
    }
    if !ctx.has_scope("orchestration:read") {
        return missing_scope("orchestration:read");
    }
    let invalid = || super::invalid_payload(tag, "Invalid scratch keybinding request.");
    let Some(fields) = payload.as_object() else {
        return invalid();
    };
    enum Change {
        Read,
        Set(UpsertInput),
        Remove(Rule),
    }
    let change = match tag {
        NATIVE_LIST if fields.is_empty() => Change::Read,
        NATIVE_REMOVE
            if fields
                .keys()
                .all(|key| matches!(key.as_str(), "command" | "key" | "when")) =>
        {
            match decode_remove(payload) {
                Ok(rule) if native_rule(&rule) => Change::Remove(rule),
                _ => return invalid(),
            }
        }
        NATIVE_UPSERT
            if fields
                .keys()
                .all(|key| matches!(key.as_str(), "command" | "key" | "when" | "replace"))
                && fields.get("replace").is_none_or(|replace| {
                    replace.as_object().is_some_and(|r| {
                        r.keys()
                            .all(|key| matches!(key.as_str(), "command" | "key" | "when"))
                    })
                }) =>
        {
            match decode_upsert(payload) {
                Ok(input)
                    if native_rule(&input.rule)
                        && input.replace.as_ref().is_none_or(|target| {
                            target.command == input.rule.command && native_rule(target)
                        }) =>
                {
                    Change::Set(input)
                }
                _ => return invalid(),
            }
        }
        _ => return invalid(),
    };
    let _guard = store.lock.lock().await;
    let failure = |reason| {
        Dispatch::Failure(json!({
            "_tag": "NativeScratchKeybindingsError",
            "message": reason,
        }))
    };
    let Ok(entries) = load_scratch(store) else {
        return failure("Native scratch keybindings are unavailable.");
    };
    // Mutations require the literal saved row identity. Normalization
    // only determines duplicate triggers, never what a request may remove.
    let owns = |rule: &Rule| {
        entries
            .iter()
            .any(|entry| entry.rule.as_ref() == Some(rule))
    };
    let next = match change {
        Change::Read => {
            return Dispatch::Success(json!({
                "rules": entries.into_iter().filter_map(|entry| entry.rule).collect::<Vec<_>>()
            }));
        }
        Change::Set(input) => {
            if input.replace.as_ref().is_some_and(|target| !owns(target)) {
                return failure("This saved shortcut changed. Reload and try again.");
            }
            // Never inherit or evict hidden rules in the scratch editor. The
            // original server RPC keeps its original whole-config semantics.
            let new_id = identity(&input.rule);
            let old_id = input.replace.as_ref().map(identity);
            if old_id.as_ref() != Some(&new_id)
                && entries
                    .iter()
                    .any(|entry| entry.identity.as_ref() == Some(&new_id))
            {
                return failure("This scratch shortcut is already saved.");
            }
            let mut values = entries
                .into_iter()
                .filter_map(|entry| {
                    (entry.rule.as_ref() != input.replace.as_ref()).then_some(entry.value)
                })
                .collect::<Vec<_>>();
            if values.len() == MAX_KEYBINDINGS_COUNT {
                return failure("The scratch keybinding list is full.");
            }
            values.push(serde_json::to_value(input.rule).expect("Rule serializes"));
            values
        }
        Change::Remove(rule) => {
            if !owns(&rule) {
                return failure("This saved shortcut changed. Reload and try again.");
            }
            entries
                .into_iter()
                .filter_map(|entry| (entry.rule.as_ref() != Some(&rule)).then_some(entry.value))
                .collect()
        }
    };
    match store.write(serialize_entries(&next).as_bytes()) {
        Ok(()) => Dispatch::Success(json!({"rules": next})),
        Err(_) => failure("The shortcut change could not be saved."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(key: &str, command: &str, when: Option<&str>) -> Rule {
        Rule {
            key: key.into(),
            command: command.into(),
            when: when.map(Into::into),
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn scratch_keybindings_require_both_scopes_before_observing_state() {
        use crate::services::{Dispatch, ServiceContext};
        let root = tempfile::tempdir().unwrap();
        let store = ScratchStore::open(root.path()).unwrap();
        let target = json!({"command":"sidebar.toggle","key":"mod+k"});
        for (granted, missing) in [
            (vec!["orchestration:read"], "settings:write"),
            (vec!["settings:write"], "orchestration:read"),
        ] {
            let ctx = ServiceContext {
                state_dir: root.path().to_path_buf(),
                workspace_root: root.path().to_path_buf(),
                granted_scopes: granted.into_iter().map(str::to_owned).collect(),
            };
            for (tag, body) in [
                (NATIVE_LIST, json!({})),
                (NATIVE_UPSERT, target.clone()),
                (NATIVE_REMOVE, target.clone()),
            ] {
                let Dispatch::Failure(error) = native_dispatch(&ctx, &store, tag, &body).await
                else {
                    panic!("Unscoped scratch operation was accepted");
                };
                assert_eq!(error["requiredPermission"], missing);
            }
        }
        assert!(!root.path().join("native-keybindings-scratch.json").exists());
        assert!(!config_path(root.path()).exists());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn scratch_keybindings_refuse_linked_config_and_keep_normal_bytes() {
        use crate::services::{Dispatch, ServiceContext};
        let root = tempfile::tempdir().unwrap();
        let ordinary = config_path(root.path());
        let store = ScratchStore::open(root.path()).unwrap();
        let scratch = root.path().join("native-keybindings-scratch.json");
        let body = br#"[{"command":"sidebar.toggle","key":"mod+y"}]"#;
        fs::write(&ordinary, body).unwrap();
        let ctx = ServiceContext {
            state_dir: root.path().to_path_buf(),
            workspace_root: root.path().to_path_buf(),
            granted_scopes: vec!["orchestration:read".into(), "settings:write".into()],
        };
        type CreateLink = fn(&Path, &Path) -> io::Result<()>;
        let links: [CreateLink; 2] = [
            |ordinary, scratch| std::os::unix::fs::symlink(ordinary, scratch),
            |ordinary, scratch| fs::hard_link(ordinary, scratch),
        ];
        for create_link in links {
            create_link(&ordinary, &scratch).unwrap();
            let target = json!({"command":"sidebar.toggle","key":"mod+k"});
            assert!(matches!(
                native_dispatch(&ctx, &store, NATIVE_LIST, &json!({})).await,
                Dispatch::Failure(_)
            ));
            assert!(matches!(
                native_dispatch(&ctx, &store, NATIVE_UPSERT, &target).await,
                Dispatch::Failure(_)
            ));
            assert_eq!(fs::read(&ordinary).unwrap(), body);
            fs::remove_file(&scratch).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn scratch_keybindings_reject_equivalent_but_stale_literal_mutation_targets() {
        use crate::services::{Dispatch, ServiceContext};
        let root = tempfile::tempdir().unwrap();
        let store = ScratchStore::open(root.path()).unwrap();
        let ctx = ServiceContext {
            state_dir: root.path().to_path_buf(),
            workspace_root: root.path().to_path_buf(),
            granted_scopes: vec!["orchestration:read".into(), "settings:write".into()],
        };
        let current = json!({"command":"sidebar.toggle","key":"cmd+K","when":"a&&!b"});
        let stale = json!({"command":"sidebar.toggle","key":"meta+k","when":"a && !b"});
        let change = json!({"command":"sidebar.toggle","key":"mod+q","replace":stale});
        assert!(matches!(
            native_dispatch(&ctx, &store, NATIVE_UPSERT, &current).await,
            Dispatch::Success(_)
        ));
        for (tag, body) in [
            (NATIVE_UPSERT, stale.clone()),
            (NATIVE_UPSERT, change),
            (NATIVE_REMOVE, stale),
        ] {
            assert!(matches!(
                native_dispatch(&ctx, &store, tag, &body).await,
                Dispatch::Failure(_)
            ));
        }
        let Dispatch::Success(still_saved) =
            native_dispatch(&ctx, &store, NATIVE_LIST, &json!({})).await
        else {
            panic!("Could not reload scratch state");
        };
        assert_eq!(still_saved, json!({"rules":[current]}));
        let Dispatch::Success(removed) =
            native_dispatch(&ctx, &store, NATIVE_REMOVE, &current).await
        else {
            panic!("The literal saved row was not removable");
        };
        assert_eq!(removed, json!({"rules":[]}));
    }

    #[test]
    fn identity_compares_parsed_forms() {
        assert_eq!(
            identity(&rule("cmd+K", "sidebar.toggle", Some("a&&!b"))),
            identity(&rule("meta+k", "sidebar.toggle", Some("a && !b")))
        );
        assert_ne!(
            identity(&rule("mod+k", "sidebar.toggle", None)),
            identity(&rule("mod+k", "sidebar.toggle", Some("a")))
        );
        assert_eq!(identity(&rule("a+b+c", "sidebar.toggle", None)).1, "a+b+c");
    }

    #[test]
    fn pinned_defaults_all_compile() {
        assert_eq!(default_rules().len(), 93);
        assert!(
            default_rules()
                .iter()
                .all(|entry| compile_rule(entry).is_some())
        );
    }

    #[test]
    fn entries_keep_the_original_field_order() {
        let text = serialize_entries(&[
            json!({"key": "mod+k", "command": "sidebar.toggle"}),
            json!({"x": 1}),
        ]);
        assert_eq!(
            text,
            "[\n  {\n    \"key\": \"mod+k\",\n    \"command\": \"sidebar.toggle\"\n  },\n  {\n    \"x\": 1\n  }\n]\n"
        );
    }
}
