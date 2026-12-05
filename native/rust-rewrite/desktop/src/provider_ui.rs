//! Read-only metadata and inert drafts in the original Providers settings layout.
use gpui::{Div, FontWeight, div, prelude::*, px, rgb, rgba};
use serde::Deserialize;
use serde_json::Value;

use crate::appearance::Palette;

const MAX_PROVIDERS: usize = 24;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    instance_id: String,
    pub driver: String,
    display_name: Option<String>,
    pub enabled: bool,
    pub installed: bool,
    pub version: Option<String>,
    status: Status,
    availability: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Ready,
    Warning,
    Error,
    Disabled,
}

impl Provider {
    pub fn id(&self) -> &str {
        &self.instance_id
    }

    pub fn name(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.driver)
    }

    pub fn state_label(&self) -> &'static str {
        if self.availability.as_deref() == Some("unavailable") || !self.installed {
            return match self.enabled {
                true => "Unavailable",
                false => "Unsupported runtime",
            };
        }
        if !self.enabled {
            return "Disabled";
        }
        match self.status {
            Status::Ready => "Ready",
            Status::Warning => "Warning",
            Status::Error => "Error",
            Status::Disabled => "Disabled",
        }
    }
}

pub fn decode_config(config: &Value) -> Result<Vec<Provider>, &'static str> {
    let invalid = "The local server returned unsupported provider metadata.";
    let rows = config["providers"].as_array().ok_or(invalid)?;
    if rows.len() > MAX_PROVIDERS {
        return Err(invalid);
    }
    let mut providers: Vec<Provider> = Vec::with_capacity(rows.len());
    for item in rows {
        let provider = Provider::deserialize(item).map_err(|_| invalid)?;
        if !safe_id(&provider.instance_id)
            || !safe_id(&provider.driver)
            || !provider.display_name.as_deref().is_none_or(safe_label)
            || !provider.version.as_deref().is_none_or(safe_label)
            || providers
                .iter()
                .any(|row| row.instance_id == provider.instance_id)
        {
            return Err(invalid);
        }
        providers.push(provider);
    }
    Ok(providers)
}

fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

fn safe_label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 180 && !value.chars().any(char::is_control)
}

pub const REGISTRY_LIMIT: usize = 16;

#[derive(Deserialize)]
pub struct RegistryAgent {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
}

pub enum RegistryResults {
    Disabled,
    Available(Vec<RegistryAgent>),
}

pub fn query(input: &str) -> Result<&str, &'static str> {
    let input = input.trim();
    if input.encode_utf16().count() > 120 || input.chars().any(char::is_control) {
        return Err("Registry search accepts up to 120 characters on one line.");
    }
    Ok(input)
}

pub fn decode_registry(frame: &Value, request_id: &str) -> Result<RegistryResults, &'static str> {
    let malformed = "The local server returned invalid registry results.";
    if frame["_tag"] != "Exit" || frame["requestId"] != request_id {
        return Err(malformed);
    }
    match frame["exit"]["_tag"].as_str() {
        Some("Success") => {
            let rows = frame["exit"]["value"]["agents"]
                .as_array()
                .ok_or(malformed)?;
            if rows.len() > REGISTRY_LIMIT {
                return Err(malformed);
            }
            let agents = rows
                .iter()
                .map(|row| RegistryAgent::deserialize(row).map_err(|_| malformed))
                .collect::<Result<Vec<_>, _>>()?;
            checked_registry_agents(agents).map(RegistryResults::Available)
        }
        Some("Failure") => {
            let error = &frame["exit"]["cause"][0]["error"];
            if error["_tag"] == "AcpRegistryOperationError"
                && error["reason"] == "registry_unavailable"
            {
                Ok(RegistryResults::Disabled)
            } else if error["_tag"] == "EnvironmentAuthorizationError" {
                Err("The local session cannot read the test registry.")
            } else {
                Err("The local server could not search the test registry.")
            }
        }
        _ => Err(malformed),
    }
}

pub(crate) fn checked_registry_agents(
    agents: Vec<RegistryAgent>,
) -> Result<Vec<RegistryAgent>, &'static str> {
    let malformed = "The local server returned invalid registry results.";
    let mut seen = std::collections::HashSet::new();
    if agents.len() > REGISTRY_LIMIT
        || agents.iter().any(|agent| {
            let valid_id = !agent.id.is_empty()
                && agent.id.len() <= 128
                && agent.id.as_bytes()[0].is_ascii_alphanumeric()
                && agent.id.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_.".contains(&byte)
                });
            !valid_id
                || !seen.insert(agent.id.as_str())
                || !safe_label(&agent.name)
                || agent.name.len() > 160
                || !safe_label(&agent.version)
                || agent.version.len() > 128
                || agent.description.len() > 1024
                || agent.description.chars().any(char::is_control)
        })
    {
        return Err(malformed);
    }
    Ok(agents)
}

pub fn group(palette: Palette) -> Div {
    div()
        .border_1()
        .border_color(rgba(palette.border_rgba))
        .rounded_lg()
        .overflow_hidden()
}

pub fn muted(palette: Palette, label: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_sm()
        .text_color(rgb(palette.muted))
        .child(label.into())
}

pub fn review_local_command(palette: Palette, command: &crate::acp_draft::LocalCommand) -> Div {
    // JSON-escaped display distinguishes blank arguments and whitespace.
    // This is presentation only, never a shell command or launch preview.
    let quote = |text: &str| Value::String(text.to_owned()).to_string();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(muted(
            palette,
            format!("Executable: {}", quote(&command.executable)),
        ))
        .children(
            command.arguments.iter().enumerate().map(|(index, arg)| {
                muted(palette, format!("Argument {}: {}", index + 1, quote(arg)))
            }),
        )
}

pub fn saved_acp_drafts(
    palette: Palette,
    result: &Result<Vec<crate::thread::SavedAcpDraft>, &'static str>,
    mut action: impl FnMut(&crate::thread::SavedAcpDraft) -> Option<gpui::AnyElement>,
) -> Div {
    use crate::thread::AcpDraftSource;
    let body = group(palette).p_4().flex().flex_col().gap_2().child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .child("Temporary ACP drafts"),
    );
    match result {
        Ok(rows) if rows.is_empty() => body.child(muted(palette, "No temporary drafts saved.")),
        Ok(rows) => body.children(rows.iter().map(|row| {
            let source = match row.source {
                AcpDraftSource::Registry => "ACP Registry",
                AcpDraftSource::Local => "Local ACP",
            };
            div()
                .child(
                    row.display_name
                        .as_deref()
                        .unwrap_or(&row.instance_id)
                        .to_owned(),
                )
                .child(muted(
                    palette,
                    format!("{source} · Disabled · {}", row.instance_id),
                ))
                .children(action(row))
        })),
        Err(error) => body.child(muted(palette, *error)),
    }
}

pub fn detail(palette: Palette, provider: Option<&Provider>) -> Div {
    let base = div()
        .p(px(24.0))
        .min_w_0()
        .flex_1()
        .flex()
        .flex_col()
        .gap_2();
    let Some(provider) = provider else {
        return base.child(muted(palette, "No providers configured."));
    };
    let check = provider.state_label();
    base.child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .child(provider.name().to_owned()),
    )
    .child(muted(palette, format!("Driver: {}", provider.driver)))
    .child(div().text_sm().child(check))
    .child(muted(
        palette,
        format!(
            "Installed: {} · Enabled: {}",
            if provider.installed { "Yes" } else { "No" },
            if provider.enabled { "Yes" } else { "No" },
        ),
    ))
    .children(
        provider
            .version
            .as_ref()
            .map(|version| muted(palette, format!("Version: {version}"))),
    )
    .child(muted(
        palette,
        if check == "Unsupported runtime" {
            "This Rust preview only shows provider metadata. This entry cannot run a model."
        } else {
            "Provider setup, updates, and credentials are not available in this preview."
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn present_empty_and_unsupported_are_not_conflated() {
        assert!(decode_config(&json!({"providers": []})).unwrap().is_empty());
        assert!(decode_config(&json!({})).is_err());
        let providers = decode_config(&json!({"providers": [{
            "instanceId": "rust-fixture-codex", "driver": "codex",
            "displayName": "Codex (test fixture)", "enabled": false, "installed": false,
            "status": "disabled", "availability":"unavailable", "version": null,
            "config": {"ignored": "not exposed"}
        }]}))
        .unwrap();
        assert_eq!(providers[0].name(), "Codex (test fixture)");
        assert_eq!(providers[0].state_label(), "Unsupported runtime");
    }

    #[test]
    fn registry_validates_success_and_typed_disabled_separately() {
        let empty = json!({"_tag":"Exit","requestId":"registry","exit":{"_tag":"Success","value":{"agents":[]}}});
        assert!(
            matches!(decode_registry(&empty,"registry"), Ok(RegistryResults::Available(rows)) if rows.is_empty())
        );
        assert!(decode_registry(&empty, "other").is_err());
        let disabled = json!({"_tag":"Exit","requestId":"registry","exit":{"_tag":"Failure","cause":[{
             "error":{"_tag":"AcpRegistryOperationError","reason":"registry_unavailable"}
        }]}});
        assert!(matches!(
            decode_registry(&disabled, "registry"),
            Ok(RegistryResults::Disabled)
        ));
        let mut row = empty;
        row["exit"]["value"]["agents"] =
            json!([{"id":"../bad","name":"X","version":"v1","description":"Y"}]);
        assert!(decode_registry(&row, "registry").is_err());
        assert_eq!(query("  atlas  ").unwrap(), "atlas");
        assert!(query(&"🦀".repeat(61)).is_err());
    }

    #[test]
    fn rejects_non_metadata_rows_and_invalid_labels() {
        let row = json!({
            "instanceId": "id", "driver": "codex", "displayName": "A\nB",
            "enabled":false, "installed":false, "status":"disabled"
        });
        assert!(decode_config(&json!({"providers":[row]})).is_err());
    }
}
