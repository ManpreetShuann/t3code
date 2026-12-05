//! Data-only ACP creation draft corresponding to the original provider wizard.
//! Produces an inert create envelope, never installs, launches or persists an
//! instance. Environment variables, secrets, icons and auth handoff are not
//! part of this slice.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::acp_registry_settings::{AcpDistribution, AcpSource, DRIVER};

const DRIVER_LABEL: &str = "ACP Registry";
const DEFAULT_ID: &str = "acpRegistry_custom";

/// Separate draft input to prevent arbitrary provider settings or mutations
/// entering the preview. The final payload uses the original wire keys.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcpInstanceDraft {
    pub selection: DraftSelection,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub accent_color: String,
    pub instance_id_override: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(
    tag = "source",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum DraftSelection {
    Registry {
        agent_id: String,
        #[serde(default)]
        command_path: String,
        #[serde(default)]
        auth_method_id: String,
    },
    Local {
        command_path: String,
        #[serde(default)]
        command_args: Vec<String>,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub enum DraftError {
    MissingRegistryAgent,
    InvalidRegistryAgent,
    MissingExecutable,
    MissingInstanceId,
    InstanceIdTooLong,
    InvalidInstanceId,
    InstanceIdExists,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAcpInstance {
    operation: &'static str,
    pub instance_id: String,
    instance: AcpInstance,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AcpInstance {
    driver: &'static str,
    enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accent_color: Option<String>,
    config: AcpConfig,
}

#[derive(Debug, Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
enum AcpConfig {
    Registry {
        agent_id: String,
        distribution: AcpDistribution,
        #[serde(skip_serializing_if = "Option::is_none")]
        command_path: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        auth_method_id: Option<String>,
    },
    Local {
        source: AcpSource,
        command_path: String,
        command_args: Vec<String>,
    },
}

impl AcpInstanceDraft {
    pub fn prepare(self, existing: &HashSet<String>) -> Result<CreateAcpInstance, DraftError> {
        let instance_id = self.instance_id_override.unwrap_or_else(|| {
            let base = derive_id(&self.label);
            available_id(base, existing)
        });
        validate_id(&instance_id, existing)?;
        let config = match self.selection {
            DraftSelection::Registry {
                agent_id,
                command_path,
                auth_method_id,
            } => {
                let agent_id =
                    optional_trimmed(&agent_id).ok_or(DraftError::MissingRegistryAgent)?;
                // The original search/prepare wire contract accepts only these registry IDs.
                if !valid_registry_agent(&agent_id) {
                    return Err(DraftError::InvalidRegistryAgent);
                }
                AcpConfig::Registry {
                    agent_id,
                    distribution: AcpDistribution::Auto,
                    command_path: optional_trimmed(&command_path),
                    auth_method_id: optional_trimmed(&auth_method_id),
                }
            }
            DraftSelection::Local {
                command_path,
                command_args,
            } => AcpConfig::Local {
                source: AcpSource::Local,
                command_path: optional_trimmed(&command_path)
                    .ok_or(DraftError::MissingExecutable)?,
                command_args,
            },
        };
        Ok(CreateAcpInstance {
            operation: "create",
            instance_id,
            instance: AcpInstance {
                driver: DRIVER,
                enabled: true,
                display_name: optional_trimmed(&self.label),
                accent_color: optional_trimmed(&self.accent_color).filter(|color| {
                    color.len() == 7
                        && color.starts_with('#')
                        && color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
                }),
                config,
            },
        })
    }
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(|ch| {
        matches!(ch,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
        '\u{205f}' | '\u{3000}' | '\u{feff}')
    })
}

fn optional_trimmed(value: &str) -> Option<String> {
    let value = js_trim(value);
    (!value.is_empty()).then(|| value.to_owned())
}

fn derive_id(label: &str) -> String {
    // AddProviderInstanceDialog.tsx uses the custom fallback for the exact
    // default driver label and empty/non-ASCII slugs.
    if label == DRIVER_LABEL {
        return DEFAULT_ID.into();
    }
    let lowered = js_trim(label).to_lowercase();
    let tokens = lowered
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if tokens.is_empty() {
        DEFAULT_ID.into()
    } else {
        format!("{DRIVER}_{}", &tokens[..tokens.len().min(48)])
    }
}

fn available_id(base: String, existing: &HashSet<String>) -> String {
    if !existing.contains(&base) {
        return base;
    }
    for suffix in 2..=existing.len().saturating_add(1) {
        let suffix = format!("_{suffix}");
        let candidate = format!("{}{suffix}", &base[..base.len().min(64 - suffix.len())]);
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!("a finite set cannot exhaust instance IDs")
}

fn validate_id(id: &str, existing: &HashSet<String>) -> Result<(), DraftError> {
    if id.is_empty() {
        return Err(DraftError::MissingInstanceId);
    }
    if id.encode_utf16().take(65).count() > 64 {
        return Err(DraftError::InstanceIdTooLong);
    }
    if !id.as_bytes()[0].is_ascii_alphabetic()
        || !id.as_bytes()[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(DraftError::InvalidInstanceId);
    }
    if existing.contains(id) {
        return Err(DraftError::InstanceIdExists);
    }
    Ok(())
}

fn valid_registry_agent(id: &str) -> bool {
    let mut bytes = id.bytes();
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    id.len() <= 128
        && bytes.next().is_some_and(alnum)
        && bytes.all(|b| alnum(b) || matches!(b, b'_' | b'-' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, from_value, json, to_value};

    fn draft(input: Value) -> AcpInstanceDraft {
        from_value(input).unwrap()
    }

    #[test]
    fn local_matches_original_mutation_and_preserves_verbatim_argv() {
        // Based on the pinned local wizard test, omitting its environment fields.
        let args = ["--profile", "acp", " literal $(value) ; ", ""];
        let prepared = draft(json!({
            "label": "  Deepseek Harness  ",
            "selection": {"source": "local", "commandPath": " dsh ", "commandArgs": args}
        }))
        .prepare(&HashSet::new())
        .unwrap();
        assert_eq!(
            to_value(prepared).unwrap(),
            json!({
                "operation": "create", "instanceId": "acpRegistry_deepseek_harness",
                "instance": {"driver": "acpRegistry", "enabled": true, "displayName": "Deepseek Harness",
                  "config": {"source": "local", "commandPath": "dsh", "commandArgs": args}}
            })
        );
    }

    #[test]
    fn registry_defaults_overrides_and_collision_rules() {
        let prepared = draft(json!({
            "label":"ACP Registry", "accentColor":" #aF990B ",
            "selection":{"source":"registry","agentId":" atlas ","authMethodId":" url ","commandPath":" "}
        })).prepare(&HashSet::from([DEFAULT_ID.into(), "acpRegistry_custom_2".into()])).unwrap();
        assert_eq!(
            to_value(prepared).unwrap(),
            json!({
                "operation": "create", "instanceId":"acpRegistry_custom_3",
                "instance":{"driver":"acpRegistry","enabled":true,"displayName":"ACP Registry",
                   "accentColor":"#aF990B","config":{"agentId":"atlas","distribution":"auto","authMethodId":"url"}}
            })
        );
        let id = derive_id(&format!("{} z", "a".repeat(47)));
        assert!(id.ends_with('_'));
        assert_eq!(id.len(), DRIVER.len() + 1 + 48);
        assert_eq!(derive_id("!!!"), DEFAULT_ID);
    }

    #[test]
    fn identity_and_prerequisite_errors() {
        let valid = |id: &str| {
            draft(json!({
                "instanceIdOverride": id, "selection": {"source":"registry","agentId":"atlas"}
            }))
        };
        for (id, error) in [
            ("", DraftError::MissingInstanceId),
            ("  valid ", DraftError::InvalidInstanceId),
            ("invalid/path", DraftError::InvalidInstanceId),
            ("duplicate", DraftError::InstanceIdExists),
        ] {
            assert_eq!(
                valid(id)
                    .prepare(&HashSet::from(["duplicate".into()]))
                    .unwrap_err(),
                error
            );
        }
        assert_eq!(
            valid(&"a".repeat(65)).prepare(&HashSet::new()).unwrap_err(),
            DraftError::InstanceIdTooLong
        );
        for (selection, error) in [
            (
                json!({"source":"local","commandPath":" \u{feff}"}),
                DraftError::MissingExecutable,
            ),
            (
                json!({"source":"registry","agentId":" "}),
                DraftError::MissingRegistryAgent,
            ),
            (
                json!({"source":"registry","agentId":"../atlas"}),
                DraftError::InvalidRegistryAgent,
            ),
        ] {
            assert_eq!(
                draft(json!({"selection": selection}))
                    .prepare(&HashSet::new())
                    .unwrap_err(),
                error
            );
        }
    }

    #[test]
    fn rejects_input_that_could_change_mutation_or_inject_unsupported_settings() {
        for input in [
            json!({"operation":"remove","selection":{"source":"registry","agentId":"atlas"}}),
            json!({"environment":[],"selection":{"source":"local","commandPath":"dsh"}}),
            json!({"selection":{"source":"registry","agentId":"atlas","commandArgs":["ignored"]}}),
            json!({"selection":{"source":"local","commandPath":"dsh","agentId":"atlas"}}),
            json!({"selection":{"source":"local","commandPath":"dsh","commandArgs":[1]}}),
            json!({"selection":{"source":"other","commandPath":"dsh"}}),
        ] {
            assert!(from_value::<AcpInstanceDraft>(input).is_err());
        }
        let prepared = draft(json!({
            "label": " \u{feff} ", "accentColor": "#fff",
            "selection": {"source":"local","commandPath":"dsh"}
        }))
        .prepare(&HashSet::new())
        .unwrap();
        let value = to_value(prepared).unwrap();
        assert!(value["instance"].get("displayName").is_none());
        assert!(value["instance"].get("accentColor").is_none());
        assert_eq!(value["instance"]["config"]["commandArgs"], json!([]));
    }
}
