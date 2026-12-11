//! Data for the Secrets settings page: the environment's secret providers.
//!
//! Ported from SecretsSettings.logic.ts, SecretProviderDialog.logic.ts and
//! RedactedSensitiveText.tsx. Patches go out through `server.updateSettings`;
//! a `null` entry removes a provider.

use serde_json::{Map, Value, json};

const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
const ONE_PASSWORD: &str = "one_password";

/// A stable stand-in with the same shape as `value`, so a hidden account can't be read off it.
pub(crate) fn redacted_placeholder(value: &str) -> String {
    let mut state = 0x811c_9dc5_u32 as i32;
    for unit in value.encode_utf16() {
        state ^= i32::from(unit);
        state = state.wrapping_mul(0x0100_0193);
    }
    value
        .chars()
        .map(|c| {
            if matches!(c, '@' | '.' | '-' | '_') {
                return c;
            }
            state = (state ^ ((state as u32) >> 13) as i32).wrapping_mul(0x85eb_ca6b_u32 as i32);
            state = (state ^ ((state as u32) >> 16) as i32).wrapping_mul(0xc2b2_ae35_u32 as i32);
            ALPHABET[(i64::from(state).unsigned_abs() % ALPHABET.len() as u64) as usize] as char
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    OnePassword { account: String },
    Unsupported(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Provider {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) kind: Kind,
}

fn valid_account(account: &str) -> bool {
    let mut chars = account.chars();
    account.len() <= 253
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Unknown kinds and configs that no longer decode stay listed; removal stays available.
fn classify(entry: &Value) -> Kind {
    let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("");
    let account = entry.pointer("/config/account").and_then(Value::as_str);
    match (kind, account) {
        (ONE_PASSWORD, Some(account)) if valid_account(account) => Kind::OnePassword { account: account.to_owned() },
        _ => Kind::Unsupported(kind.to_owned()),
    }
}

/// The settings' `secretProviders` record, in id order.
pub(crate) fn providers(settings: &Value) -> Vec<Provider> {
    let mut found: Vec<Provider> = settings
        .get("secretProviders")
        .and_then(Value::as_object)
        .map(|record| {
            record
                .iter()
                .filter(|(_, entry)| !entry.is_null())
                .map(|(id, entry)| Provider {
                    id: id.clone(),
                    label: entry.get("label").and_then(Value::as_str).unwrap_or(id).to_owned(),
                    kind: classify(entry),
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

pub(crate) fn remove_patch(id: &str) -> Value {
    json!({"secretProviders": {id: null}})
}

pub(crate) fn unsupported_note(kind: &str) -> String {
    format!("Unsupported provider ({kind})")
}

/// Stable and readable in settings.json, so re-adding a provider under the same name restores its variables.
fn id_from_name(name: &str) -> Option<String> {
    let mut slug = String::new();
    let mut gap = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !slug.is_empty() {
                slug.push('-');
            }
            gap = false;
            slug.push(c);
        } else {
            gap = true;
        }
    }
    slug.truncate(64);
    let slug = slug.trim_end_matches('-').to_owned();
    (!slug.is_empty()).then_some(slug)
}

/// Names with no Latin letter or digit have no slug, so they take the first free generic id.
fn fallback_id(existing: &[String]) -> String {
    (1..)
        .map(|n| if n == 1 { "one-password".to_owned() } else { format!("one-password-{n}") })
        .find(|id| !existing.contains(id))
        .unwrap_or_default()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Issues {
    pub(crate) name: Option<String>,
    pub(crate) account: Option<String>,
}

/// `editing` is the id being edited; an add picks a fresh id from the name.
pub(crate) fn entry_from_draft(name: &str, account: &str, existing: &[String], editing: Option<&str>) -> Result<(String, Value), Issues> {
    let (name, account) = (name.trim(), account.trim());
    let mut issues = Issues::default();
    if name.is_empty() {
        issues.name = Some("Enter a name.".into());
    } else if name.chars().count() > 64 {
        issues.name = Some("Use 64 characters or fewer.".into());
    }
    if account.is_empty() {
        issues.account = Some("Enter the 1Password account.".into());
    } else if !valid_account(account) {
        issues.account = Some("1Password account must be a shorthand, sign-in address, or ID with no spaces.".into());
    }
    let id = match editing {
        Some(id) => id.to_owned(),
        None => {
            let id = id_from_name(name).unwrap_or_else(|| fallback_id(existing));
            if issues.name.is_none() && existing.contains(&id) {
                issues.name = Some("A secret provider with this name exists.".into());
            }
            id
        }
    };
    if issues != Issues::default() {
        return Err(issues);
    }
    Ok((id, json!({"kind": ONE_PASSWORD, "label": name, "config": {"account": account}})))
}

pub(crate) fn save_patch(id: &str, entry: Value) -> Value {
    json!({"secretProviders": {id: entry}})
}

fn is_reference_to(value: &Map<String, Value>, provider: &str) -> bool {
    value.get("provider").and_then(Value::as_str) == Some(provider) && value.get("reference").is_some_and(Value::is_string)
}

fn owner_name(settings: &Value, path: &[String]) -> String {
    let record = path.first().map_or("", String::as_str);
    let id = path.get(1).map_or("", String::as_str);
    let entry = settings.get(record).and_then(|value| value.get(id));
    entry
        .and_then(|entry| entry.get("displayName").or_else(|| entry.get("label")))
        .and_then(Value::as_str)
        .unwrap_or(id)
        .to_owned()
}

fn collect(settings: &Value, node: &Value, provider: &str, path: &mut Vec<String>, found: &mut Vec<String>) {
    match node {
        Value::Object(map) if is_reference_to(map, provider) => {
            let label = match path.first().map(String::as_str) {
                Some("cloudSpeechCredentials") => {
                    let key = path.get(1).map_or("", String::as_str);
                    let name = CLOUD_SPEECH.iter().find(|(id, _)| *id == key).map_or(key, |(_, label)| label);
                    format!("Voice \u{b7} {name}")
                }
                Some("providerInstances" | "usageLimitSources" | "textGenerators") if path.len() >= 3 => {
                    let field = path.last().map_or("", String::as_str);
                    let field = if field.chars().all(|c| c.is_ascii_digit()) { path.get(path.len().saturating_sub(2)).map_or(field, String::as_str) } else { field };
                    format!("{} \u{b7} {field}", owner_name(settings, path))
                }
                _ => path.join(" \u{b7} "),
            };
            found.push(label);
        }
        Value::Object(map) => {
            for (key, value) in map {
                if path.is_empty() && key == "secretProviders" {
                    continue;
                }
                path.push(key.clone());
                collect(settings, value, provider, path, found);
                path.pop();
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                path.push(index.to_string());
                collect(settings, value, provider, path, found);
                path.pop();
            }
        }
        _ => {}
    }
}

/// What reads from provider `id`, one readable name per field, in settings order.
pub(crate) fn uses(settings: &Value, id: &str) -> Vec<String> {
    let mut found = Vec::new();
    collect(settings, settings, id, &mut Vec::new(), &mut found);
    found
}

/// The confirmation text for removing a provider.
pub(crate) fn removal_description(label: &str, uses: &[String]) -> String {
    if uses.is_empty() {
        format!("Nothing reads from {label}. The secrets themselves are untouched.")
    } else {
        format!("These read from {label} and will be unset. The secrets themselves are untouched.")
    }
}

pub(crate) const CLOUD_SPEECH: [(&str, &str); 4] = [("openai", "OpenAI"), ("xai", "Grok Voice Transcribe"), ("openrouter", "OpenRouter"), ("elevenlabs", "ElevenLabs")];

/// What the settings hold for a cloud speech provider; the key itself never reaches clients.
pub(crate) fn cloud_credential_state(settings: &Value, provider: &str) -> &'static str {
    match settings.pointer(&format!("/cloudSpeechCredentials/{provider}")) {
        Some(Value::Object(_)) => "Reads from a secret provider",
        Some(Value::String(value)) if !value.is_empty() => "Key saved",
        _ => "No key saved",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_accounts_match_the_original_placeholders() {
        assert_eq!(redacted_placeholder("my.1password.com"), "9u.xknfjcab9.sde");
        assert_eq!(redacted_placeholder("team-a_b"), "ue9c-w_6");
        assert_eq!(redacted_placeholder("me@example.com"), "bm@wgxgqxd.gm8");
        assert_eq!(redacted_placeholder("x"), "5");
    }

    #[test]
    fn providers_list_by_id_and_keep_unsupported_ones() {
        let settings = json!({"secretProviders": {
            "work": {"kind": "one_password", "label": "Work", "config": {"account": "my.1password.com"}},
            "alien": {"kind": "vault", "label": "Alien", "config": {"x": 1}},
            "bad": {"kind": "one_password", "label": "Bad", "config": {"account": "has space"}},
        }});
        let found = providers(&settings);
        assert_eq!(found.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["alien", "bad", "work"]);
        assert_eq!(found[0].kind, Kind::Unsupported("vault".into()));
        assert_eq!(found[1].kind, Kind::Unsupported("one_password".into()));
        assert_eq!(found[2].kind, Kind::OnePassword { account: "my.1password.com".into() });
        assert_eq!(remove_patch("work"), json!({"secretProviders": {"work": null}}));
    }

    #[test]
    fn drafts_get_slug_ids_and_the_original_messages() {
        let existing = vec!["work".to_owned(), "one-password".to_owned()];
        let (id, entry) = entry_from_draft("  My Work -- Vault!  ", "me.1password.com", &existing, None).unwrap();
        assert_eq!(id, "my-work-vault");
        assert_eq!(entry, json!({"kind": "one_password", "label": "My Work -- Vault!", "config": {"account": "me.1password.com"}}));
        assert_eq!(entry_from_draft("Work", "a", &existing, None).unwrap_err().name.as_deref(), Some("A secret provider with this name exists."));
        assert_eq!(entry_from_draft("\u{4e2d}\u{6587}", "a", &existing, None).unwrap().0, "one-password-2");
        let issues = entry_from_draft("", "-bad", &existing, None).unwrap_err();
        assert_eq!(issues.name.as_deref(), Some("Enter a name."));
        assert_eq!(issues.account.as_deref(), Some("1Password account must be a shorthand, sign-in address, or ID with no spaces."));
        assert_eq!(entry_from_draft("x", "", &existing, None).unwrap_err().account.as_deref(), Some("Enter the 1Password account."));
        assert_eq!(entry_from_draft("Work", "a", &existing, Some("work")).unwrap().0, "work");
    }

    #[test]
    fn cloud_credentials_report_without_revealing_keys() {
        let settings = json!({"cloudSpeechCredentials": {"openai": "__redacted__", "xai": "", "openrouter": {"provider": "work", "reference": "op://v/i/f"}}});
        assert_eq!(cloud_credential_state(&settings, "openai"), "Key saved");
        assert_eq!(cloud_credential_state(&settings, "xai"), "No key saved");
        assert_eq!(cloud_credential_state(&settings, "elevenlabs"), "No key saved");
        assert_eq!(cloud_credential_state(&settings, "openrouter"), "Reads from a secret provider");
    }

    #[test]
    fn uses_name_each_field_that_reads_from_a_provider() {
        let reference = json!({"provider": "work", "reference": "op://v/i/f"});
        let settings = json!({
            "secretProviders": {"work": {"kind": "one_password", "label": "Work", "config": {"account": "a"}}},
            "providerInstances": {"codex_1": {"displayName": "Codex", "config": {"apiKey": reference}}},
            "cloudSpeechCredentials": {"xai": reference, "openai": "sk-literal"},
            "textGenerators": {"gen": {"label": "Gen", "apiKey": {"provider": "other", "reference": "op://v/i/f"}}},
        });
        assert_eq!(uses(&settings, "work"), ["Codex \u{b7} apiKey", "Voice \u{b7} Grok Voice Transcribe"]);
        assert!(uses(&settings, "none").is_empty());
        assert_eq!(removal_description("Work", &[]), "Nothing reads from Work. The secrets themselves are untouched.");
        assert_eq!(removal_description("Work", &["x".into()]), "These read from Work and will be unset. The secrets themselves are untouched.");
    }
}
