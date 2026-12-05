//! Bounded, data-only subset of the pinned ClientServerSettingsPatch.
//! Unsupported fields are rejected rather than silently losing user intent.
//! This module cannot read settings, authorize a request, or apply a patch.

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

pub const MAX_SETTINGS_PATCH_BYTES: usize = 4096;
pub const SETTINGS_WRITE_SCOPE: &str = "settings:write";

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum PatchError {
    TooLarge,
    InvalidOrUnsupported,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientSettingsPatch {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub response_streaming_mode: Option<ResponseStreamingMode>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub agent_feedback: Option<AgentFeedback>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub default_thread_env_mode: Option<Option<ThreadEnvMode>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub sidebar_auto_settle_after_days: Option<Option<SidebarSettleDays>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub sidebar_auto_settle_keep_pull_requests: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub sidebar_auto_settle_on_merge: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub hide_tagged_threads: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub prompt_suggestions_enabled: Option<bool>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_cleanup: Option<Option<WorktreeCleanup>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub storage_cleanup: Option<StorageCleanup>,
}

impl ClientSettingsPatch {
    pub fn decode(input: &[u8]) -> Result<Self, PatchError> {
        if input.len() > MAX_SETTINGS_PATCH_BYTES {
            return Err(PatchError::TooLarge);
        }
        // Derived serde structs also accept positional arrays. The pinned wire
        // contract only accepts JSON objects. Shape-check first, then parse the
        // original bytes into typed structs so duplicate keys are still rejected.
        let value: serde_json::Value =
            serde_json::from_slice(input).map_err(|_| PatchError::InvalidOrUnsupported)?;
        let object = value.as_object().ok_or(PatchError::InvalidOrUnsupported)?;
        if object.get("agentFeedback").is_some_and(|v| !v.is_object())
            || object.get("storageCleanup").is_some_and(|v| !v.is_object())
            || object
                .get("worktreeCleanup")
                .is_some_and(|v| match v.as_object() {
                    None => !v.is_null(),
                    Some(cleanup)
                        if cleanup.get("mode").and_then(|mode| mode.as_str()) == Some("off") =>
                    {
                        cleanup.len() != 1
                    }
                    Some(cleanup) => cleanup.get("rules").is_some_and(|rules| !rules.is_object()),
                })
        {
            return Err(PatchError::InvalidOrUnsupported);
        }
        serde_json::from_slice(input).map_err(|_| PatchError::InvalidOrUnsupported)
    }

    /// Scope required by the original for every operation in this subset,
    /// including an empty patch. This is not an authorization decision.
    pub const fn required_scope(&self) -> &'static str {
        SETTINGS_WRITE_SCOPE
    }
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ResponseStreamingMode {
    Turn,
    Paragraph,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentFeedback {
    pub mode: AgentFeedbackMode,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AgentFeedbackMode {
    Off,
    OnRequest,
    Auto,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ThreadEnvMode {
    Local,
    Worktree,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(try_from = "f64")]
pub struct SidebarSettleDays(f64);

impl SidebarSettleDays {
    pub const fn value(&self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for SidebarSettleDays {
    type Error = &'static str;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        (1.0..=90.0)
            .contains(&value)
            .then_some(Self(value))
            .ok_or("sidebar retention must be in 1..=90 days")
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct RetentionDays<const MIN: u16>(u16);

impl<const MIN: u16> RetentionDays<MIN> {
    pub const fn value(&self) -> u16 {
        self.0
    }
}

impl<'de, const MIN: u16> Deserialize<'de> for RetentionDays<MIN> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Effect's Int checks the JS Number, so 10.0 and 1e1 are legal as well.
        let value = f64::deserialize(deserializer)?;
        if !(f64::from(MIN)..=3650.0).contains(&value) || value.fract() != 0.0 {
            return Err(D::Error::custom(
                "storage retention is outside the allowed integer range",
            ));
        }
        Ok(Self(value as u16))
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum WorktreeKeepWhen {
    AnyLocalFiles,
    UncommittedChanges,
    TrackedChanges,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub enum WorktreeCleanup {
    Off,
    Custom { rules: WorktreeCleanupPatch },
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorktreeCleanupPatch {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_keep_when: Option<WorktreeKeepWhen>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_after_days: Option<Option<RetentionDays<1>>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_settled_after_days: Option<Option<RetentionDays<0>>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_on_merge: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_on_delete: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_unchanged: Option<bool>,
}

// Serde flatten and deny_unknown_fields do not combine reliably. Keep the flat
// wire shape explicit so a mistyped destructive cleanup option is rejected.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StorageCleanup {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_keep_when: Option<WorktreeKeepWhen>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_after_days: Option<Option<RetentionDays<1>>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_settled_after_days: Option<Option<RetentionDays<0>>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_on_merge: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_on_delete: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_unchanged: Option<bool>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub browser_artifacts_after_days: Option<Option<RetentionDays<1>>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub logs_after_days: Option<Option<RetentionDays<1>>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn roundtrip(input: &str, expected: Value) -> ClientSettingsPatch {
        let patch = ClientSettingsPatch::decode(input.as_bytes()).unwrap();
        assert_eq!(serde_json::to_value(&patch).unwrap(), expected);
        assert_eq!(patch.required_scope(), "settings:write");
        patch
    }

    #[test]
    fn empty_and_nullable_fields_keep_distinct_wire_meanings() {
        let omitted = roundtrip("{}", json!({}));
        let cleared = roundtrip(
            r#"{"defaultThreadEnvMode":null,"sidebarAutoSettleAfterDays":null,"worktreeCleanup":null}"#,
            json!({
                "defaultThreadEnvMode": null,
                "sidebarAutoSettleAfterDays": null,
                "worktreeCleanup": null
            }),
        );
        assert_eq!(omitted.default_thread_env_mode, None);
        assert_eq!(cleared.default_thread_env_mode, Some(None));
        assert_eq!(cleared.sidebar_auto_settle_after_days, Some(None));
        assert_eq!(cleared.worktree_cleanup, Some(None));
    }

    #[test]
    fn streaming_feedback_and_thread_prefs_keep_pinned_literals() {
        roundtrip(
            r#"{"responseStreamingMode":"paragraph","agentFeedback":{"mode":"on-request"},"defaultThreadEnvMode":"worktree","hideTaggedThreads":false,"promptSuggestionsEnabled":true,"sidebarAutoSettleAfterDays":4.5,"sidebarAutoSettleKeepPullRequests":true,"sidebarAutoSettleOnMerge":false}"#,
            json!({
                "responseStreamingMode":"paragraph", "agentFeedback":{"mode":"on-request"},
                "defaultThreadEnvMode":"worktree", "hideTaggedThreads":false,
                "promptSuggestionsEnabled":true, "sidebarAutoSettleAfterDays":4.5,
                "sidebarAutoSettleKeepPullRequests":true, "sidebarAutoSettleOnMerge":false,
            }),
        );
    }

    #[test]
    fn retention_has_distinct_lower_bounds_and_explicit_null() {
        let patch = roundtrip(
            r#"{"storageCleanup":{"worktreeKeepWhen":"tracked-changes","worktreeAfterDays":1e1,"worktreeSettledAfterDays":0,"browserArtifactsAfterDays":null,"logsAfterDays":3650},"worktreeCleanup":{"mode":"custom","rules":{"worktreeOnMerge":false,"worktreeAfterDays":null}}}"#,
            json!({
                "storageCleanup":{"worktreeKeepWhen":"tracked-changes","worktreeAfterDays":10,
                "worktreeSettledAfterDays":0, "browserArtifactsAfterDays":null,"logsAfterDays":3650},
                "worktreeCleanup":{"mode":"custom","rules":{"worktreeOnMerge":false,"worktreeAfterDays":null}}
            }),
        );
        assert_eq!(
            patch
                .storage_cleanup
                .unwrap()
                .worktree_settled_after_days
                .unwrap()
                .unwrap()
                .value(),
            0
        );
    }

    #[test]
    fn off_and_custom_preserve_presence_of_rules() {
        roundtrip(
            r#"{"worktreeCleanup":{"mode":"off"}}"#,
            json!({"worktreeCleanup":{"mode":"off"}}),
        );
        roundtrip(
            r#"{"worktreeCleanup":{"mode":"custom","rules":{}}}"#,
            json!({"worktreeCleanup":{"mode":"custom","rules":{}}}),
        );
    }

    #[test]
    fn rejects_invalid_or_out_of_scope_fields_without_echoing_input() {
        for invalid in [
            "null",
            "[]",
            r#"{"responseStreamingMode":"chunk"}"#,
            r#"{"responseStreamingMode":null}"#,
            r#"{"agentFeedback":{"mode":"onRequest"}}"#,
            r#"{"agentFeedback":[]}"#,
            r#"{"agentFeedback":["auto"]}"#,
            r#"{"agentFeedback":{"mode":"auto","unknown":true}}"#,
            r#"{"sidebarAutoSettleAfterDays":90.1}"#,
            r#"{"storageCleanup":null}"#,
            r#"{"storageCleanup":{"logsAfterDays":0}}"#,
            r#"{"storageCleanup":{"logsAfterDays":1.5}}"#,
            r#"{"storageCleanup":{"worktreeAfterDays":3651}}"#,
            r#"{"storageCleanup":{"worktreeSettledAfterDays":-1}}"#,
            r#"{"storageCleanup":{"worktreeKeepWhen":"unknown"}}"#,
            r#"{"worktreeCleanup":{"mode":"custom"}}"#,
            r#"{"worktreeCleanup":{"mode":"custom","rules":[]}}"#,
            r#"{"storageCleanup":[]}"#,
            r#"{"worktreeCleanup":{"mode":"off","rules":{}}}"#,
            r#"{"hideTaggedThreads":true,"hideTaggedThreads":false}"#,
            r#"{"defaultTheme":"dark"}"#,
            r#"{"providerInstances":{}}"#,
        ] {
            assert_eq!(
                ClientSettingsPatch::decode(invalid.as_bytes()),
                Err(PatchError::InvalidOrUnsupported),
                "{invalid}"
            );
        }
    }

    #[test]
    fn checks_size_before_deserialization() {
        let cap = MAX_SETTINGS_PATCH_BYTES;
        let mut input = b"{}".to_vec();
        input.resize(cap, b' ');
        assert!(ClientSettingsPatch::decode(&input).is_ok());
        input.push(b' ');
        assert_eq!(
            ClientSettingsPatch::decode(&input),
            Err(PatchError::TooLarge)
        );
    }
}
