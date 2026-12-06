//! `server.listTextGeneratorModels`, as
//! apps/server/src/textGeneration/TextGenerators.ts serves it: resolve the
//! saved generator, merge an unsaved config the caller sent, then ask that
//! API for its models.
//!
//! The listing itself is a live call to the provider's own endpoint, which
//! belongs to the provider lane, so this family stops at the connection and
//! answers with the original's own `TextGeneratorError` for a generator it
//! could not reach. Everything before that is the original's: the generator
//! lookup, the redacted-key rule, the label, and the refusal for a key that is
//! still a secret reference.

use serde_json::{Value, json};

use super::{ServiceContext, settings_read, wire};

/// `SECRET_REDACTED`, the placeholder a client gets in place of a saved key.
const SECRET_REDACTED: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

pub struct Input {
    pub id: String,
    pub config: Option<Value>,
}

/// `ListTextGeneratorModelsInput`.
pub fn decode(payload: &Value) -> Result<Input, String> {
    let fields = wire::object(payload, "payload")?;
    let id = wire::provider_slug(fields.get("id"), "id")?;
    let config = match fields.get("config") {
        None | Some(Value::Null) => None,
        Some(value) => Some(decode_config(value)?),
    };
    wire::optional_boolean(fields.get("refresh"), "refresh")?;
    wire::optional_boolean(fields.get("test"), "test")?;
    wire::optional_trimmed_non_empty(fields.get("model"), "model")?;
    Ok(Input { id, config })
}

/// `TextGeneratorConfig`. `apiKey` is a `SettingsSecretValue`: a literal, or a
/// `{ provider, reference }` pair naming a secret.
fn decode_config(value: &Value) -> Result<Value, String> {
    let fields = wire::object(value, "config")?;
    let kind = wire::literal(
        fields.get("kind"),
        &["openaiCompatible", "anthropic"],
        "config.kind",
    )?;
    wire::optional_trimmed_non_empty(fields.get("label"), "config.label")?;
    let base_url = wire::trimmed_non_empty(fields.get("baseUrl"), "config.baseUrl")?;
    wire::max_length(&base_url, 2048, "config.baseUrl")?;
    // `TextGeneratorBaseUrl`: an http(s) URL with no credential, query or fragment.
    let parsed =
        url::Url::parse(&base_url).map_err(|_| "config.baseUrl must be a URL".to_owned())?;
    let usable = matches!(parsed.scheme(), "http" | "https")
        && parsed.username().is_empty()
        && parsed.password().is_none()
        // The original's check reads `url.search` and `url.hash`, which a
        // trailing empty `?` or `#` leaves empty, so either still passes.
        && parsed.query().is_none_or(str::is_empty)
        && parsed.fragment().is_none_or(str::is_empty);
    if !usable {
        return Err(
            "config.baseUrl must be an http(s) URL with no credential, query or fragment"
                .to_owned(),
        );
    }
    let api_key = match fields.get("apiKey") {
        None | Some(Value::Null) => Value::String(String::new()),
        Some(Value::Object(reference)) => {
            let provider =
                wire::trimmed_non_empty(reference.get("provider"), "config.apiKey.provider")?;
            let path =
                wire::trimmed_non_empty(reference.get("reference"), "config.apiKey.reference")?;
            json!({ "provider": provider, "reference": path })
        }
        Some(key) => Value::String(wire::trimmed(Some(key), "config.apiKey")?),
    };
    let enabled = match fields.get("enabled") {
        None | Some(Value::Null) => true,
        value => wire::boolean(value, "config.enabled")?,
    };
    Ok(json!({
        "kind": kind,
        "label": fields.get("label").cloned().unwrap_or(Value::Null),
        "baseUrl": base_url,
        "apiKey": api_key,
        "enabled": enabled,
    }))
}

pub async fn list_models(ctx: &ServiceContext, input: &Input) -> Result<Value, Value> {
    let settings = settings_read::load(&ctx.state_dir)
        .map_err(|_| error("Couldn't read this environment's settings."))?;
    let saved = settings.text_generator(&input.id);
    let config = match input.config.clone() {
        None => saved.clone(),
        Some(sent) => Some(merge_redacted_key(sent, saved.as_ref())),
    };
    let Some(config) = config else {
        return Err(error("That text generator no longer exists."));
    };
    let label = generator_label(&config);
    // `requireSettingsSecretLiteral`: a reference still in place could not be
    // read, and never passes for a missing token.
    if config
        .get("apiKey")
        .is_some_and(|key| key.get("provider").is_some())
    {
        let provider = config
            .get("apiKey")
            .and_then(|key| key.get("provider"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        return Err(error(&format!(
            "Could not read the credential from the secret provider \"{provider}\". \
Unlock or fix it in Settings, then try again."
        )));
    }
    Err(error(&format!(
        "Couldn't reach {label}. Check the base URL and your connection."
    )))
}

/// The saved key goes only to the endpoint it was saved for.
fn merge_redacted_key(mut sent: Value, saved: Option<&Value>) -> Value {
    if sent.get("apiKey").and_then(Value::as_str) != Some(SECRET_REDACTED) {
        return sent;
    }
    let same_endpoint = saved
        .and_then(|saved| saved.get("baseUrl"))
        .is_some_and(|url| Some(url) == sent.get("baseUrl"));
    let key = match (same_endpoint, saved.and_then(|saved| saved.get("apiKey"))) {
        (true, Some(key)) => key.clone(),
        _ => Value::String(String::new()),
    };
    sent["apiKey"] = key;
    sent
}

/// `generatorLabel`: its label, else the host it reaches.
fn generator_label(config: &Value) -> String {
    if let Some(label) = config
        .get("label")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|label| !label.is_empty())
    {
        return label;
    }
    config
        .get("baseUrl")
        .and_then(Value::as_str)
        .and_then(|url| url::Url::parse(url).ok())
        .and_then(|url| {
            url.port().map_or_else(
                || url.host_str().map(str::to_owned),
                |port| url.host_str().map(|host| format!("{host}:{port}")),
            )
        })
        .unwrap_or_else(|| "The model API".to_owned())
}

fn error(detail: &str) -> Value {
    json!({ "_tag": "TextGeneratorError", "detail": detail })
}
