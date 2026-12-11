//! What a provider's status line says in settings, after `providerStatus.ts`. It reads a
//! `ServerProvider` as `server.getConfig` sends it. Version advisories and compatibility notes
//! are not ported.

use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StatusKey {
    Disabled,
    Error,
    Neutral,
    Ready,
    Warning,
}

impl StatusKey {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "disabled" => Self::Disabled,
            "error" => Self::Error,
            "neutral" => Self::Neutral,
            "ready" => Self::Ready,
            "warning" => Self::Warning,
            _ => return None,
        })
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn auth_status(provider: &Value) -> Option<&str> {
    provider.get("auth").and_then(|auth| text(auth, "status"))
}

fn auth_type(provider: &Value) -> Option<&str> {
    provider.get("auth").and_then(|auth| text(auth, "type"))
}

/// `providerAuthLabel`.
fn auth_label(provider: &Value) -> Option<String> {
    let auth = provider.get("auth")?;
    if text(auth, "type") == Some("customEndpoint") {
        return Some("Custom API endpoint".to_owned());
    }
    text(auth, "label").or_else(|| text(auth, "type")).map(str::to_owned)
}

fn enabled(provider: &Value) -> bool {
    provider.get("enabled").and_then(Value::as_bool).unwrap_or(false)
}

fn installed(provider: &Value) -> bool {
    provider.get("installed").and_then(Value::as_bool).unwrap_or(false)
}

/// Antigravity's local check verifies installation, not Google sign-in.
fn is_antigravity_sign_in_unchecked(provider: &Value) -> bool {
    text(provider, "driver") == Some("antigravity")
        && installed(provider)
        && text(provider, "status") == Some("warning")
        && auth_status(provider) == Some("unknown")
        && matches!(auth_type(provider), None | Some("oauth-personal") | Some("oauth-business"))
}

/// `getProviderStatusKey`; `None` is a provider the server has not reported yet.
pub(crate) fn status_key(provider: Option<&Value>) -> StatusKey {
    let Some(provider) = provider else {
        return StatusKey::Warning;
    };
    if !enabled(provider) {
        return StatusKey::Disabled;
    }
    if is_antigravity_sign_in_unchecked(provider) {
        return StatusKey::Neutral;
    }
    text(provider, "status")
        .and_then(StatusKey::parse)
        .unwrap_or(StatusKey::Warning)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Summary {
    pub(crate) headline: String,
    pub(crate) detail: Option<String>,
}

fn summary(headline: impl Into<String>, detail: Option<String>) -> Summary {
    Summary { headline: headline.into(), detail }
}

/// `getProviderSummary`.
pub(crate) fn provider_summary(provider: Option<&Value>) -> Summary {
    let Some(provider) = provider else {
        return summary(
            "Checking provider status",
            Some("Waiting for the server to report installation and authentication details.".into()),
        );
    };
    let message = text(provider, "message").map(str::to_owned);
    let or = |fallback: &str| message.clone().unwrap_or_else(|| fallback.to_owned());
    if !enabled(provider) || text(provider, "status") == Some("disabled") {
        return summary(
            "Disabled",
            Some(or("This provider is installed but disabled for new sessions in T3 Code.")),
        );
    }
    if !installed(provider) {
        return summary("Not found", Some(or("CLI not detected on PATH.")));
    }
    if auth_status(provider) == Some("unauthenticated") {
        return summary(
            match auth_label(provider) {
                Some(label) => format!("Not authenticated · {label}"),
                None => "Not authenticated".to_owned(),
            },
            message,
        );
    }
    if is_antigravity_sign_in_unchecked(provider) {
        return summary("Installed · Sign-in not checked", message);
    }
    match text(provider, "status") {
        Some("warning") => {
            return summary(
                "Needs attention",
                Some(or("The provider is installed, but the server could not fully verify it.")),
            );
        }
        Some("error") => {
            return summary("Unavailable", Some(or("The provider failed its startup checks.")));
        }
        _ => {}
    }
    if auth_status(provider) == Some("authenticated") {
        return summary(
            match auth_label(provider) {
                Some(label) => format!("Authenticated · {label}"),
                None => "Authenticated".to_owned(),
            },
            message,
        );
    }
    summary("Available", message)
}

/// `getProviderVersionLabel`.
pub(crate) fn version_label(version: Option<&str>) -> Option<String> {
    let version = version.filter(|version| !version.is_empty())?;
    if let Some(rest) = version.strip_prefix("agy_acp_server_") {
        let mut parts = rest.splitn(2, '_');
        let date = parts.next().unwrap_or("");
        let tail = parts.next().unwrap_or("");
        let build_end = tail.find('_').unwrap_or(tail.len());
        let (build, candidate) = (&tail[..build_end], tail.get(build_end + 1..).unwrap_or(""));
        let has_candidate = build_end < tail.len();
        let candidate_ok = !has_candidate
            || (!candidate.is_empty() && candidate.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        if date.len() == 8
            && date.bytes().all(|b| b.is_ascii_digit())
            && !build.is_empty()
            && build.bytes().all(|b| b.is_ascii_digit())
            && candidate_ok
        {
            let (year, month, day) = (&date[..4], &date[4..6], &date[6..]);
            return Some(if candidate.is_empty() {
                format!("{year}-{month}-{day}")
            } else {
                format!("{year}-{month}-{day} {candidate}")
            });
        }
    }
    Some(if version.starts_with(|c: char| c.is_ascii_digit()) {
        format!("v{version}")
    } else {
        version.to_owned()
    })
}

/// The `server.updateSettings` payload that turns one provider instance on or off, keeping the
/// rest of the instance as the settings hold it (`persistProviderInstance` upsert).
pub(crate) fn enable_payload(settings: &Value, instance_id: &str, driver: &str, enabled: bool) -> Value {
    let mut instance = settings
        .get("providerInstances")
        .and_then(|instances| instances.get(instance_id))
        .filter(|instance| instance.is_object())
        .cloned()
        .unwrap_or_else(|| serde_json::json!({"driver": driver}));
    instance["enabled"] = Value::Bool(enabled);
    serde_json::json!({
        "patch": {},
        "providerInstanceMutation": {"operation": "upsert", "instanceId": instance_id, "instance": instance},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("fixtures/provider_status.json")).unwrap()
    }

    #[test]
    fn keys_and_summaries_match_the_original() {
        let fixture = fixture();
        let cases = fixture["providers"].as_array().unwrap();
        for case in cases {
            let provider = Some(&case["provider"]).filter(|value| !value.is_null());
            let key = match case["key"].as_str().unwrap() {
                "disabled" => StatusKey::Disabled,
                "error" => StatusKey::Error,
                "neutral" => StatusKey::Neutral,
                "ready" => StatusKey::Ready,
                _ => StatusKey::Warning,
            };
            assert_eq!(status_key(provider), key, "{case}");
            let got = provider_summary(provider);
            assert_eq!(got.headline, case["summary"]["headline"].as_str().unwrap(), "{case}");
            assert_eq!(got.detail.as_deref(), case["summary"]["detail"].as_str(), "{case}");
        }
        assert_eq!(cases.len(), 20);
    }

    #[test]
    fn enabling_keeps_the_rest_of_the_instance() {
        use serde_json::json;
        let settings = json!({"providerInstances": {"codex": {"driver": "codex", "displayName": "Work", "config": {"a": 1}}}});
        let payload = enable_payload(&settings, "codex", "codex", false);
        assert_eq!(
            payload["providerInstanceMutation"],
            json!({"operation": "upsert", "instanceId": "codex",
                   "instance": {"driver": "codex", "displayName": "Work", "config": {"a": 1}, "enabled": false}})
        );
        let fresh = enable_payload(&json!({}), "claude", "claudeAgent", true);
        assert_eq!(fresh["providerInstanceMutation"]["instance"], json!({"driver": "claudeAgent", "enabled": true}));
        assert_eq!(fresh["patch"], json!({}));
    }

    #[test]
    fn version_labels_match_the_original() {
        for case in fixture()["versions"].as_array().unwrap() {
            assert_eq!(
                version_label(case["version"].as_str()).as_deref(),
                case["label"].as_str(),
                "{case}"
            );
        }
    }
}
