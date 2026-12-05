//! Data-only port of the pinned provider-acp-registry settings schema.
//! Parsed commands, arguments and catalog identifiers stay inert. Nothing in
//! this module resolves an executable, fetches a registry or performs auth.

use serde::{Deserialize, Deserializer, Serialize};

pub const DRIVER: &str = "acpRegistry";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AcpSource {
    #[default]
    Registry,
    Local,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AcpDistribution {
    #[default]
    Auto,
    Binary,
    Npx,
    Uvx,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AcpRegistrySettings {
    pub source: AcpSource,
    pub enabled: bool,
    #[serde(
        deserialize_with = "deserialize_trimmed",
        serialize_with = "serialize_trimmed"
    )]
    pub agent_id: String,
    #[serde(
        deserialize_with = "deserialize_trimmed",
        serialize_with = "serialize_trimmed"
    )]
    pub command_path: String,
    pub command_args: Vec<String>,
    #[serde(
        deserialize_with = "deserialize_trimmed",
        serialize_with = "serialize_trimmed"
    )]
    pub auth_method_id: String,
    pub distribution: AcpDistribution,
    pub custom_models: Vec<CustomModel>,
}

impl Default for AcpRegistrySettings {
    fn default() -> Self {
        Self {
            source: AcpSource::Registry,
            enabled: true,
            agent_id: String::new(),
            command_path: String::new(),
            command_args: Vec::new(),
            auth_method_id: String::new(),
            distribution: AcpDistribution::Auto,
            custom_models: Vec::new(),
        }
    }
}

/// Configuration metadata only, not an installed/connected capability.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AcpConfigurationKind {
    Disabled,
    Unconfigured,
    Registry,
    Local,
}

impl AcpRegistrySettings {
    pub fn configuration_kind(&self) -> AcpConfigurationKind {
        if !self.enabled {
            return AcpConfigurationKind::Disabled;
        }
        match self.source {
            AcpSource::Registry if !js_trim(&self.agent_id).is_empty() => {
                AcpConfigurationKind::Registry
            }
            AcpSource::Local if !js_trim(&self.command_path).is_empty() => {
                AcpConfigurationKind::Local
            }
            _ => AcpConfigurationKind::Unconfigured,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum CustomModel {
    LegacySlug(String),
    Entry(CustomModelEntry),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CustomModelEntry {
    pub slug: NonBlank,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<NonBlank>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub capabilities: Option<ModelCapabilities>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub option_descriptors: Option<Vec<OptionDescriptor>>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum OptionDescriptor {
    Select {
        id: NonBlank,
        label: NonBlank,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        description: Option<NonBlank>,
        options: Vec<OptionChoice>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        current_value: Option<NonBlank>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        prompt_injected_values: Option<Vec<NonBlank>>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        role: Option<SelectRole>,
    },
    Boolean {
        id: NonBlank,
        label: NonBlank,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        description: Option<NonBlank>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        current_value: Option<bool>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        role: Option<BooleanRole>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SelectRole {
    Reasoning,
    Mode,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BooleanRole {
    Mode,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionChoice {
    pub id: NonBlank,
    pub label: NonBlank,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<NonBlank>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub is_default: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct NonBlank(String);

impl NonBlank {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for NonBlank {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let cleaned = js_trim(&raw);
        if cleaned.is_empty() {
            return Err(serde::de::Error::custom("expected a non-blank string"));
        }
        Ok(Self(cleaned.to_owned()))
    }
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

// ECMAScript String.trim uses this set, including BOM but not Unicode NEL.
fn js_trim(value: &str) -> &str {
    value.trim_matches(|ch| {
        matches!(ch,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
        '\u{205f}' | '\u{3000}' | '\u{feff}')
    })
}

fn deserialize_trimmed<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    String::deserialize(deserializer).map(|raw| js_trim(&raw).to_owned())
}

fn serialize_trimmed<S: serde::Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(js_trim(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, from_value, json, to_value};

    fn decode(input: Value) -> AcpRegistrySettings {
        from_value(input).unwrap()
    }

    #[test]
    fn matches_pinned_original_decoder_fixtures() {
        #[derive(Deserialize)]
        struct Case {
            input: Value,
            expected: Value,
        }
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../fixtures/acp-registry-settings.json")).unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let canonical = to_value(decode(case.input.clone())).unwrap();
            assert_eq!(
                canonical, case.expected,
                "original decoder disagreement for {}",
                case.input
            );
            assert_eq!(to_value(decode(canonical.clone())).unwrap(), canonical);
        }
    }

    #[test]
    fn original_defaults_and_source_specific_configuration() {
        let defaults = decode(json!({}));
        assert_eq!(
            defaults.configuration_kind(),
            AcpConfigurationKind::Unconfigured
        );
        assert_eq!(
            to_value(defaults).unwrap(),
            json!({
                "source":"registry", "enabled":true, "agentId":"", "commandPath":"",
                "commandArgs":[], "authMethodId":"", "distribution":"auto", "customModels":[],
            })
        );
        let registry = decode(json!({"agentId":"\u{feff} devin ", "distribution":"npx"}));
        assert_eq!(registry.agent_id, "devin");
        assert_eq!(
            registry.configuration_kind(),
            AcpConfigurationKind::Registry
        );
        let disabled = decode(json!({"enabled":false,"agentId":"devin"}));
        assert_eq!(
            disabled.configuration_kind(),
            AcpConfigurationKind::Disabled
        );
        assert_eq!(
            decode(json!({"source":"local","agentId":"devin"})).configuration_kind(),
            AcpConfigurationKind::Unconfigured
        );
        assert_eq!(decode(json!({"agentId":"\u{0085}"})).agent_id, "\u{0085}");
    }

    #[test]
    fn round_trips_the_local_argv_from_the_pinned_original_support_fixture() {
        // packages/provider-acp-registry/src/server/AcpRegistrySupport.test.ts
        let input = json!({
            "source":"local", "commandPath":"dsh",
            "commandArgs":["--profile","acp",""," spaced ","$(touch injected); $VALUE"],
        });
        let local = decode(input.clone());
        assert_eq!(local.configuration_kind(), AcpConfigurationKind::Local);
        let output = to_value(local).unwrap();
        assert_eq!(output["commandArgs"], input["commandArgs"]);
        assert_eq!(output["commandPath"], input["commandPath"]);
        assert_eq!(output["distribution"], "auto");
    }

    #[test]
    fn decodes_both_model_forms_and_typed_custom_controls() {
        let input = json!({
            "customModels":[" legacy slug ",{
                "slug":" example ", "name":" Example ",
                "capabilities":{"optionDescriptors":[
                    {"type":"select","id":" reasoning ","label":" Reasoning ","role":"reasoning",
                     "currentValue":" med ","options":[{"id":" med ","label":" Medium ","isDefault":true}]},
                    {"type":"boolean","id":"y","label":"Toggle","role":"mode","currentValue":false},
                ]},
            }],
        });
        let output = to_value(decode(input)).unwrap();
        assert_eq!(output["customModels"][0], " legacy slug ");
        assert_eq!(output["customModels"][1]["slug"], "example");
        assert_eq!(
            output["customModels"][1]["capabilities"]["optionDescriptors"][0]["options"][0]["id"],
            "med"
        );
        assert_eq!(
            output["customModels"][1]["capabilities"]["optionDescriptors"][1]["currentValue"],
            false
        );
        assert_eq!(to_value(decode(output.clone())).unwrap(), output);
    }

    #[test]
    fn malformed_shapes_fail_and_unrecognized_fields_are_ignored() {
        for bad in [
            json!({"distribution":"local"}),
            json!({"source":"unknown"}),
            json!({"enabled":null}),
            json!({"commandArgs":[false]}),
            json!({"commandPath":null}),
            json!({"customModels":[{"slug":"  "}]}),
            json!({"customModels":[{"slug":"x","name":null}]}),
            json!({"customModels":[{"slug":"x","capabilities":{"optionDescriptors":[
                {"type":"boolean","id":"x","label":"X","role":"reasoning"}
            ]}}]}),
        ] {
            assert!(
                from_value::<AcpRegistrySettings>(bad.clone()).is_err(),
                "accepted {bad}"
            );
        }
        let output = to_value(decode(json!({"unknownFutureField":"opaque"}))).unwrap();
        assert!(output.get("unknownFutureField").is_none());
    }
}
