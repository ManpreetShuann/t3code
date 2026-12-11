//! The cloud transcription key and model calls the Voice page makes over the
//! server's `/api/voice/cloud` routes (CloudVoiceConfiguration.tsx and
//! `setCloudSpeechKey` / `getCloudSpeechModels` in client-runtime).

use std::time::Duration;

use serde_json::{Value, json};

pub(crate) const DEFAULT_OPENROUTER_MODEL: &str = "openai/whisper-large-v3-turbo";

/// `CloudSpeechApiKey`: trimmed, 1 to 4096 printable ASCII characters, and not a URL.
pub(crate) fn api_key(draft: &str) -> Result<String, &'static str> {
    let key = draft.trim();
    let url_like = key.find("://").is_some_and(|at| {
        let scheme = &key[..at];
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    });
    if key.is_empty() || key.len() > 4096 || !key.bytes().all(|byte| (b'!'..=b'~').contains(&byte)) || url_like {
        return Err("Enter an API key, not a URL or secret reference.");
    }
    Ok(key.to_owned())
}

pub(crate) fn key_path(provider: &str) -> String {
    format!("/api/voice/cloud/{provider}/key")
}

pub(crate) const MODELS_PATH: &str = "/api/voice/cloud/openrouter/models";

/// A `null` key removes the saved one.
pub(crate) fn key_body(key: Option<&str>) -> Value {
    json!({ "key": key })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Model {
    pub(crate) id: String,
    pub(crate) name: String,
}

pub(crate) fn parse_models(reply: &Value) -> Vec<Model> {
    reply
        .get("models")
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(|model| {
                    let id = model.get("id")?.as_str()?;
                    let name = model.get("name").and_then(Value::as_str).unwrap_or(id);
                    Some(Model { id: id.to_owned(), name: name.to_owned() })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Models whose id or name contain every term of the query.
pub(crate) fn search<'a>(models: &'a [Model], query: &str) -> Vec<&'a Model> {
    let query = query.trim().to_lowercase();
    let terms: Vec<&str> = query.split_whitespace().collect();
    models
        .iter()
        .filter(|model| {
            let text = format!("{} {}", model.id, model.name).to_lowercase();
            terms.iter().all(|term| text.contains(term))
        })
        .collect()
}

/// The sentence for a failed key or model call.
pub(crate) fn failure_message(status: u16, body: &Value) -> String {
    let reason = body.get("reason").and_then(Value::as_str);
    match (status, reason) {
        (401 | 403, _) => "This session cannot change cloud transcription. It needs the settings:write scope.".into(),
        (404, _) => "This server does not offer cloud transcription.".into(),
        (400, _) => "The server rejected that key.".into(),
        (_, Some("unavailable")) => "OpenRouter could not be reached. Try again.".into(),
        (_, Some(reason)) => format!("The server answered {reason}."),
        (status, None) => format!("The server answered {status}."),
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).http_status_as_error(false).build().into()
}

/// Blocking; call from a background task.
pub(crate) fn send_key(origin: &str, bearer: &str, provider: &str, key: Option<&str>) -> Result<(), String> {
    let mut response = agent()
        .post(format!("{origin}{}", key_path(provider)))
        .header("Origin", origin)
        .header("Authorization", format!("Bearer {bearer}"))
        .send_json(key_body(key))
        .map_err(|error| format!("Could not reach the server: {error}"))?;
    match response.status().as_u16() {
        204 | 200 => Ok(()),
        status => Err(failure_message(status, &response.body_mut().read_json().unwrap_or(Value::Null))),
    }
}

/// Blocking; call from a background task.
pub(crate) fn fetch_models(origin: &str, bearer: &str) -> Result<Vec<Model>, String> {
    let mut response = agent()
        .get(format!("{origin}{MODELS_PATH}"))
        .header("Origin", origin)
        .header("Authorization", format!("Bearer {bearer}"))
        .call()
        .map_err(|error| format!("Could not reach the server: {error}"))?;
    let status = response.status().as_u16();
    let body: Value = response.body_mut().read_json().unwrap_or(Value::Null);
    if status == 200 { Ok(parse_models(&body)) } else { Err(failure_message(status, &body)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_follow_the_contract_pattern() {
        assert_eq!(api_key("  sk-abc123  "), Ok("sk-abc123".into()));
        for bad in ["", "   ", "has space", "https://example.com/key", "tab\tkey", "caf\u{e9}"] {
            assert!(api_key(bad).is_err(), "{bad:?}");
        }
        assert!(api_key(&"a".repeat(4097)).is_err());
        assert!(api_key(&"a".repeat(4096)).is_ok());
        assert!(api_key("op://vault/item").is_err());
        assert!(api_key("a:b").is_ok());
    }

    #[test]
    fn requests_name_the_provider_and_null_removes() {
        assert_eq!(key_path("xai"), "/api/voice/cloud/xai/key");
        assert_eq!(key_body(Some("k")), json!({"key": "k"}));
        assert_eq!(key_body(None), json!({"key": null}));
    }

    #[test]
    fn models_decode_and_search_by_every_term() {
        let reply = json!({"models": [
            {"id": "openai/whisper-large-v3-turbo", "name": "OpenAI: Whisper Large V3 Turbo"},
            {"id": "google/chirp-3", "name": "Google Chirp 3"},
            {"id": "broken"}, {"name": "no id"},
        ]});
        let models = parse_models(&reply);
        assert_eq!(models.len(), 3);
        assert_eq!(models[2].name, "broken");
        assert_eq!(search(&models, "whisper turbo").len(), 1);
        assert_eq!(search(&models, "").len(), 3);
        assert!(search(&models, "nothing").is_empty());
        assert_eq!(DEFAULT_OPENROUTER_MODEL, models[0].id);
    }

    #[test]
    fn failures_read_as_sentences() {
        assert!(failure_message(403, &Value::Null).contains("settings:write"));
        assert_eq!(failure_message(400, &Value::Null), "The server rejected that key.");
        assert_eq!(failure_message(502, &json!({"reason": "unavailable"})), "OpenRouter could not be reached. Try again.");
        assert_eq!(failure_message(500, &Value::Null), "The server answered 500.");
    }
}
