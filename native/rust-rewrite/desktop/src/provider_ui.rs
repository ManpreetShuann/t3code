//! Read-only slice of the original Providers settings layout.
use gpui::{Div, FontWeight, div, prelude::*, px, rgb, rgba};
use serde::Deserialize;
use serde_json::Value;

use crate::appearance::DARK;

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

pub fn group() -> Div {
    div()
        .border_1()
        .border_color(rgba(DARK.border_rgba))
        .rounded_lg()
        .overflow_hidden()
}

pub fn muted(label: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_sm()
        .text_color(rgb(DARK.muted))
        .child(label.into())
}

pub fn detail(provider: Option<&Provider>) -> Div {
    let base = div()
        .p(px(24.0))
        .min_w_0()
        .flex_1()
        .flex()
        .flex_col()
        .gap_2();
    let Some(provider) = provider else {
        return base.child(muted("No providers configured."));
    };
    let check = provider.state_label();
    base.child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .child(provider.name().to_owned()),
    )
    .child(muted(format!("Driver: {}", provider.driver)))
    .child(div().text_sm().child(check))
    .child(muted(format!(
        "Installed: {} · Enabled: {}",
        if provider.installed { "Yes" } else { "No" },
        if provider.enabled { "Yes" } else { "No" },
    )))
    .children(
        provider
            .version
            .as_ref()
            .map(|version| muted(format!("Version: {version}"))),
    )
    .child(muted(if check == "Unsupported runtime" {
        "This Rust preview only shows provider metadata. This entry cannot run a model."
    } else {
        "Provider setup, updates, and credentials are not available in this preview."
    }))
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
    fn rejects_non_metadata_rows_and_invalid_labels() {
        let row = json!({
            "instanceId": "id", "driver": "codex", "displayName": "A\nB",
            "enabled":false, "installed":false, "status":"disabled"
        });
        assert!(decode_config(&json!({"providers":[row]})).is_err());
    }
}
