//! `providerInstanceMutation` of `server.updateSettings`: decoding
//! `ProviderInstanceMutation` (`packages/contracts/src/providerInstance.ts`) and
//! applying it as `applyProviderInstanceMutation` does
//! (`apps/server/src/serverSettings.ts`).

use serde_json::{Map, Value};

use super::store::SettingsError;

pub enum Mutation {
    Create { id: String, instance: Value },
    Upsert { id: String, instance: Value },
    Remove { id: String },
}

impl Mutation {
    fn id(&self) -> &str {
        match self {
            Self::Create { id, .. } | Self::Upsert { id, .. } | Self::Remove { id } => id,
        }
    }
}

fn trimmed(value: &Value, what: &str) -> Result<String, String> {
    let text = value
        .as_str()
        .ok_or_else(|| format!("Expected a string at {what}"))?
        .trim();
    if text.is_empty() {
        return Err(format!("Expected a non-empty string at {what}"));
    }
    Ok(text.to_owned())
}

/// `ProviderInstanceId` and `ProviderDriverKind`: a trimmed slug of at most 64.
fn slug(value: &Value, what: &str) -> Result<String, String> {
    let text = trimmed(value, what)?;
    let mut chars = text.chars();
    let valid = text.chars().count() <= 64
        && chars.next().is_some_and(|ch| ch.is_ascii_alphabetic())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    if valid {
        Ok(text)
    } else {
        Err(format!("Expected a provider slug at {what}"))
    }
}

fn environment(value: &Value) -> Result<Value, String> {
    let variables = value
        .as_array()
        .ok_or("Expected an array at [\"instance\"][\"environment\"]")?;
    variables
        .iter()
        .enumerate()
        .map(|(index, variable)| {
            let at = |field: &str| format!("[\"instance\"][\"environment\"][{index}][\"{field}\"]");
            let fields = variable
                .as_object()
                .ok_or_else(|| format!("Expected an object at {}", at("")))?;
            let name = trimmed(fields.get("name").unwrap_or(&Value::Null), &at("name"))?;
            let mut chars = name.chars();
            let valid = name.chars().count() <= 128
                && chars
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
                && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
            if !valid {
                return Err(format!(
                    "Expected an environment variable name at {}",
                    at("name")
                ));
            }
            let text = |field: &str, default: Value| match fields.get(field) {
                None => Ok(default),
                Some(Value::String(text)) if field == "value" => Ok(Value::String(text.clone())),
                Some(Value::Bool(flag)) if field != "value" => Ok(Value::Bool(*flag)),
                Some(_) => Err(format!("Unexpected value at {}", at(field))),
            };
            let mut stored = Map::new();
            stored.insert("name".into(), name.into());
            stored.insert("value".into(), text("value", "".into())?);
            stored.insert("sensitive".into(), text("sensitive", false.into())?);
            if fields.contains_key("valueRedacted") {
                stored.insert("valueRedacted".into(), text("valueRedacted", false.into())?);
            }
            match fields.get("secret") {
                None => {}
                Some(secret) if secret.is_object() => {
                    stored.insert("secret".into(), secret.clone());
                }
                Some(_) => return Err(format!("Expected an object at {}", at("secret"))),
            }
            Ok(Value::Object(stored))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

/// `ProviderInstanceConfig`: unknown keys are dropped, as a struct decode does.
fn instance(value: &Value) -> Result<Value, String> {
    let fields = value
        .as_object()
        .ok_or("Expected an object at [\"instance\"]")?;
    let mut stored = Map::new();
    stored.insert(
        "driver".into(),
        slug(
            fields.get("driver").unwrap_or(&Value::Null),
            "[\"instance\"][\"driver\"]",
        )?
        .into(),
    );
    for key in ["displayName", "accentColor"] {
        if let Some(text) = fields.get(key) {
            stored.insert(
                key.into(),
                trimmed(text, &format!("[\"instance\"][\"{key}\"]"))?.into(),
            );
        }
    }
    if let Some(variables) = fields.get("environment") {
        stored.insert("environment".into(), environment(variables)?);
    }
    match fields.get("enabled") {
        None => {}
        Some(Value::Bool(enabled)) => {
            stored.insert("enabled".into(), (*enabled).into());
        }
        Some(_) => return Err("Expected a boolean at [\"instance\"][\"enabled\"]".into()),
    }
    match fields.get("usageAccess") {
        None => {}
        Some(access) if matches!(access.as_str(), Some("allowed" | "denied")) => {
            stored.insert("usageAccess".into(), access.clone());
        }
        Some(_) => {
            return Err(
                "Expected \"allowed\" or \"denied\" at [\"instance\"][\"usageAccess\"]".into(),
            );
        }
    }
    if let Some(config) = fields.get("config") {
        stored.insert("config".into(), config.clone());
    }
    Ok(Value::Object(stored))
}

/// `Schema.optionalKey(ProviderInstanceMutation)`: absent is `None`.
pub fn decode(payload: &Value) -> Result<Option<Mutation>, String> {
    let Some(mutation) = payload.get("providerInstanceMutation") else {
        return Ok(None);
    };
    let fields = mutation
        .as_object()
        .ok_or("providerInstanceMutation: expected a provider instance mutation")?;
    let id = || {
        slug(
            fields.get("instanceId").unwrap_or(&Value::Null),
            "[\"providerInstanceMutation\"][\"instanceId\"]",
        )
    };
    let instance = || instance(fields.get("instance").unwrap_or(&Value::Null));
    match fields.get("operation").and_then(Value::as_str) {
        Some("create") => Ok(Some(Mutation::Create {
            id: id()?,
            instance: instance()?,
        })),
        Some("upsert") => Ok(Some(Mutation::Upsert {
            id: id()?,
            instance: instance()?,
        })),
        Some("remove") => Ok(Some(Mutation::Remove { id: id()? })),
        _ => Err(
            "providerInstanceMutation: expected \"create\", \"upsert\" or \"remove\" at [\"operation\"]"
                .into(),
        ),
    }
}

/// `ensureProviderInstanceMutationAllowed`: a create over an existing id.
pub fn ensure_allowed(
    settings: &Map<String, Value>,
    mutation: &Mutation,
) -> Result<(), SettingsError> {
    let taken = settings
        .get("providerInstances")
        .and_then(Value::as_object)
        .is_some_and(|instances| instances.contains_key(mutation.id()));
    if matches!(mutation, Mutation::Create { .. }) && taken {
        let mut error = SettingsError::new("create-provider-instance", "");
        error.cause = None;
        error.provider_instance_id = Some(mutation.id().to_owned());
        return Err(error);
    }
    Ok(())
}

/// `applyProviderInstanceMutation`.
pub fn apply(settings: &mut Map<String, Value>, mutation: &Mutation) {
    let mut instances = settings
        .get("providerInstances")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let id = match mutation {
        Mutation::Create { id, instance } | Mutation::Upsert { id, instance } => {
            instances.insert(id.clone(), instance.clone());
            settings.insert("providerInstances".into(), Value::Object(instances));
            return;
        }
        Mutation::Remove { id } => id,
    };
    let driver = instances.remove(id).and_then(|removed| {
        removed
            .get("driver")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    settings.insert("providerInstances".into(), Value::Object(instances));
    // Resetting a built-in default keeps its per-project switches; a custom id may be reused.
    if driver.is_none_or(|driver| driver == *id) {
        return;
    }
    let Some(Value::Object(overrides)) = settings.get_mut("projectSettingsOverrides") else {
        return;
    };
    for entry in overrides.values_mut() {
        if let Some(Value::Object(instances)) = entry.get_mut("providerInstances") {
            instances.remove(id);
        }
    }
}
