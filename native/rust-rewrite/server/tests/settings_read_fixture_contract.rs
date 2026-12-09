use serde_json::{Value, json};
use t3_native_server::settings_read_fixture::read_only_server_settings_fixture;

#[test]
fn read_only_settings_projection_matches_pinned_wire_fixture() {
    let expected: Value =
        serde_json::from_str(include_str!("../fixtures/read-only-server-settings.json")).unwrap();
    let value = serde_json::to_value(read_only_server_settings_fixture()).unwrap();
    assert_eq!(value, expected);

    for key in [
        "enableAgentBrowserAccess",
        "enableAgentDeviceAccess",
        "enablePreviewTunnel",
        "enableProviderUpdateChecks",
        "continueThreadsAfterServerUpdate",
        "keepAwakeWhileAgentsWork",
        "guestSharingEnabled",
        "linkedEnvironmentsEnabled",
        "workflowsEnabled",
    ] {
        assert_eq!(value[key], false, "{key} must be disabled");
    }
    assert_eq!(value["defaultRuntimeMode"], "approval-required");
    assert!(value.get("defaultThreadEnvMode").is_none());
    assert_eq!(
        value["cloudSpeechCredentials"],
        json!({"openai": "", "xai": "", "openrouter": "", "elevenlabs": ""})
    );
    for key in [
        "providerInstances",
        "mcpServers",
        "secretProviders",
        "sourceControlHosts",
    ] {
        assert_eq!(
            value[key],
            json!({}),
            "{key} must not hold preview configuration"
        );
    }
}
