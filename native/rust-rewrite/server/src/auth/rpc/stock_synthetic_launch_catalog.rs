//! Pinned config shape for the one explicitly running synthetic launch model.
//! This helper neither discovers nor provisions a provider and grants no authority.

use serde_json::{Value, json};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

const INSTANCE: &str = "dormant-shell-scratch";
const MODEL: &str = "inert-dormant-model";
const DRIVER: &str = "acpRegistry";
const RUNTIME: &str = "approval-required";

pub(in crate::auth) struct SyntheticLaunchCatalog {
    pub(in crate::auth) providers: Value,
    pub(in crate::auth) settings: Value,
}

impl SyntheticLaunchCatalog {
    pub(super) fn supports_scope(instance: &str, model: &str, runtime: &str) -> bool {
        instance == INSTANCE && model == MODEL && runtime == RUNTIME
    }

    /// Accept only the binding of an already-running, opt-in in-process
    /// fixture. A dormant reserved scope, environment descriptor, arbitrary
    /// client fields, or future runtime selection is not evidence that a
    /// runnable fixture exists. The trusted fixture owner must prove that
    /// prerequisite before calling. A mismatch is a refusal, not a fallback.
    pub(in crate::auth) fn for_running_fixture(
        instance: &str,
        model: &str,
        runtime: &str,
        checked_at: OffsetDateTime,
    ) -> Option<Self> {
        if !Self::supports_scope(instance, model, runtime) {
            return None;
        }
        let checked_at = checked_at
            .checked_to_offset(UtcOffset::UTC)?
            .format(&Rfc3339)
            .ok()?;
        Some(Self {
            providers: json!([{
                "instanceId": INSTANCE,
                "driver": DRIVER,
                "displayName": "Synthetic ACP (developer fixture)",
                "enabled": true,
                // The in-process driver is already available to the fixture.
                // No external CLI installation, version or account is claimed.
                // Stock routing and mobile selection require installed=true.
                "installed": true,
                "version": null,
                "status": "ready",
                "auth": {"status": "unknown"},
                "checkedAt": checked_at,
                "message": "In-process test model only. No external provider installation or account.",
                "availability": "available",
                "supportedRuntimeModes": [RUNTIME],
                "supportsTextGeneration": false,
                "supportsConversationRollback": false,
                "setup": {"canAuthenticate": false, "canInstall": false},
                "nativeSessions": {"canList": false, "canLoad": false, "canResume": false, "canDelete": false},
                "configurableProviders": false,
                "models": [{
                    "slug": MODEL,
                    "name": "Synthetic ACP test model",
                    "isCustom": true,
                    "isDefault": true,
                    "supportsTextGeneration": false,
                    "capabilities": null,
                }],
                "slashCommands": [],
                "skills": [],
            }]),
            settings: json!({
                "providerInstances": {(INSTANCE): {"driver": DRIVER, "enabled": true}},
                "defaultModelSelection": {"instanceId": INSTANCE, "model": MODEL},
                "defaultRuntimeMode": RUNTIME,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked_at() -> OffsetDateTime {
        OffsetDateTime::parse("2026-12-09T04:05:06+05:30", &Rfc3339).unwrap()
    }

    #[test]
    fn stock_config_identifies_only_the_actual_developer_model_and_runtime() {
        let config =
            SyntheticLaunchCatalog::for_running_fixture(INSTANCE, MODEL, RUNTIME, checked_at())
                .unwrap();
        assert_eq!(
            config.providers,
            json!([{
                "instanceId":"dormant-shell-scratch",
                "driver":"acpRegistry",
                "displayName":"Synthetic ACP (developer fixture)",
                "enabled":true,"installed":true,"version":null,
                "status":"ready","auth":{"status":"unknown"},"checkedAt":"2026-12-08T22:35:06Z",
                "message":"In-process test model only. No external provider installation or account.",
                "availability":"available","supportedRuntimeModes":["approval-required"],
                "supportsTextGeneration":false,"supportsConversationRollback":false,
                "setup":{"canAuthenticate":false,"canInstall":false},
                "nativeSessions":{"canList":false,"canLoad":false,"canResume":false,"canDelete":false},
                "configurableProviders":false,
                "models":[{"slug":"inert-dormant-model","name":"Synthetic ACP test model",
                    "isCustom":true,"isDefault":true,"supportsTextGeneration":false,"capabilities":null}],
                "slashCommands":[],"skills":[],
            }])
        );
        assert_eq!(
            config.settings,
            json!({
                "providerInstances":{"dormant-shell-scratch":{"driver":"acpRegistry","enabled":true}},
                "defaultModelSelection":{"instanceId":"dormant-shell-scratch","model":"inert-dormant-model"},
                "defaultRuntimeMode":"approval-required",
            }),
        );
    }

    #[test]
    fn no_unknown_alias_empty_or_unapproved_binding_can_publish_a_catalog() {
        for (instance, model, runtime) in [
            ("", MODEL, RUNTIME),
            ("acpRegistry", MODEL, RUNTIME),
            ("another-fixture", MODEL, RUNTIME),
            ("dormant-shell-scratch ", MODEL, RUNTIME),
            (INSTANCE, "", RUNTIME),
            (INSTANCE, "some-other-model", RUNTIME),
            (INSTANCE, "inert-dormant-model\n", RUNTIME),
            (INSTANCE, MODEL, ""),
            (INSTANCE, MODEL, "full-access"),
            (INSTANCE, MODEL, "read-only"),
        ] {
            assert!(
                SyntheticLaunchCatalog::for_running_fixture(instance, model, runtime, checked_at())
                    .is_none(),
                "{instance:?}/{model:?}/{runtime:?}"
            );
        }
    }
}
