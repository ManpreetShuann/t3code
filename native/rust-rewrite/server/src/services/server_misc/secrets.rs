//! `server.checkSecretSource`, as apps/server/src/secrets/SecretCheck.ts does
//! it: read the one secret the caller names, fresh, and answer only whether it
//! was readable. The value is never returned, logged or stored.
//!
//! Only the 1Password driver of
//! packages/secret-provider-onepassword/src/server/driver.ts is ported, which
//! is the kind this build's settings can hold.

use std::{path::Path, time::Duration};

use serde_json::{Value, json};

use super::wire;

const READ_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_REFERENCE_LENGTH: usize = 1024;

pub struct Reference {
    pub provider: String,
    pub reference: String,
}

pub fn decode(payload: &Value) -> Result<Reference, String> {
    let fields = wire::object(payload, "payload")?;
    let source = wire::object(fields.get("source").unwrap_or(&Value::Null), "source")?;
    let provider = wire::trimmed_non_empty(source.get("provider"), "source.provider")?;
    wire::max_length(&provider, 64, "source.provider")?;
    if !is_provider_slug(&provider) {
        return Err("source.provider must be a provider slug".to_owned());
    }
    let reference = wire::trimmed_non_empty(source.get("reference"), "source.reference")?;
    wire::max_length(&reference, MAX_REFERENCE_LENGTH, "source.reference")?;
    if reference.contains('\r') || reference.contains('\n') {
        return Err("source.reference must be one line".to_owned());
    }
    Ok(Reference {
        provider,
        reference,
    })
}

/// `SecretProviderSlug`: `^[a-zA-Z0-9][a-zA-Z0-9_-]*$`.
fn is_provider_slug(text: &str) -> bool {
    let mut characters = text.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `op://NAME(/NAME){2,3}(?\?[a-z-]+=[A-Za-z0-9_-]+)?`, where a NAME may hold
/// inner spaces but neither start nor end with one.
fn is_one_password_reference(reference: &str) -> bool {
    if reference.len() > MAX_REFERENCE_LENGTH {
        return false;
    }
    let Some(rest) = reference.strip_prefix("op://") else {
        return false;
    };
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    let names: Vec<&str> = path.split('/').collect();
    if !(3..=4).contains(&names.len()) || !names.iter().all(|name| is_name(name)) {
        return false;
    }
    match query {
        None => true,
        Some(query) => match query.split_once('=') {
            Some((key, value)) => {
                !key.is_empty()
                    && key.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                    && !value.is_empty()
                    && value
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            }
            None => false,
        },
    }
}

fn is_name(name: &str) -> bool {
    let inner = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !inner(first) {
        return false;
    }
    let rest: Vec<char> = characters.collect();
    match rest.split_last() {
        None => true,
        Some((last, middle)) => inner(*last) && middle.iter().all(|c| inner(*c) || *c == ' '),
    }
}

struct Provider {
    kind: String,
    label: String,
    account: Option<String>,
}

fn configured(state_dir: &Path, slug: &str) -> Option<Provider> {
    let text = std::fs::read_to_string(state_dir.join("settings.json")).ok()?;
    let settings: Value = serde_json::from_str(&text).ok()?;
    let entry = settings.get("secretProviders")?.get(slug)?;
    Some(Provider {
        kind: entry.get("kind")?.as_str()?.to_owned(),
        label: entry
            .get("label")
            .and_then(Value::as_str)
            .map(|label| label.trim().to_owned())
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| slug.to_owned()),
        account: entry
            .get("config")
            .and_then(|config| config.get("account"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn failed(label: &str) -> Value {
    json!({
        "_tag": "Failed",
        "detail": format!(
            "Could not read this secret from \"{label}\". Check the provider's settings and that its store is unlocked."
        ),
    })
}

pub async fn check(state_dir: &Path, input: &Reference) -> Value {
    let Some(provider) = configured(state_dir, &input.provider) else {
        return failed(&input.provider);
    };
    if provider.kind != "one_password" || !is_one_password_reference(&input.reference) {
        return failed(&provider.label);
    }
    let Some(account) = provider.account else {
        return failed(&provider.label);
    };
    match read_one_password(&account, &input.reference).await {
        Some(_) => json!({ "_tag": "Resolved" }),
        None => failed(&provider.label),
    }
}

/// `--cache=false` skips `op daemon`, which hangs on a prompt a background
/// server cannot show. The value is returned only so the caller can see that
/// it was non-blank, and is dropped immediately.
async fn read_one_password(account: &str, reference: &str) -> Option<()> {
    let run = tokio::process::Command::new("op")
        .arg("--cache=false")
        .arg("read")
        .arg(format!("--account={account}"))
        .arg("--no-newline")
        .arg(reference)
        .output();
    let output = tokio::time::timeout(READ_TIMEOUT, run).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    let readable = !String::from_utf8_lossy(&output.stdout).trim().is_empty();
    readable.then_some(())
}
