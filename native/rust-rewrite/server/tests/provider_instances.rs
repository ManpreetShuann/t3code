use serde_json::{Value, json};
use t3_native_server::services::provider_instances::{
    Availability, Host, from_settings_text, instance_order,
};

/// Each settings document through the real settings decode and the registry,
/// against what the original's registry built (tools/capture-provider-instances.mjs).
#[test]
fn registry_matches_the_original_for_each_settings_document() {
    let fixture: Value =
        serde_json::from_str(include_str!("../fixtures/provider-instances.json")).unwrap();
    let host = &fixture["host"];
    let host = Host {
        home: host["home"].as_str().unwrap().to_owned(),
        cwd: host["cwd"].as_str().unwrap().to_owned(),
        env: serde_json::from_value(host["env"].clone()).unwrap(),
    };
    for case in fixture["cases"].as_array().unwrap() {
        let label = case["label"].as_str().unwrap();
        let instances = from_settings_text(case["settings"].as_str().unwrap(), &host);
        let actual: Vec<Value> = instances
            .0
            .iter()
            .map(|instance| {
                let mut row = json!({
                    "id": instance.id,
                    "driver": instance.driver,
                    "displayName": instance.display_name,
                });
                match &instance.availability {
                    Availability::Live {
                        enabled,
                        continuation,
                    } => {
                        row["availability"] = json!("live");
                        row["enabled"] = json!(enabled);
                        row["continuation"] = json!({
                            "driverKind": continuation.driver_kind,
                            "continuationKey": continuation.continuation_key,
                        });
                    }
                    Availability::NeedsSecrets => row["availability"] = json!("needsSecrets"),
                    Availability::Unavailable(_) => row["availability"] = json!("unavailable"),
                }
                row
            })
            .collect();
        let expected: Vec<Value> = case["instances"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let mut row = row.clone();
                row.as_object_mut().unwrap().remove("reason");
                row
            })
            .collect();
        assert_eq!(actual, expected, "{label}");
    }
}

#[test]
fn instance_order_follows_the_file_and_tolerates_comments() {
    let text = r#"{
        // a comment
        "providerInstances": { "zeta": {"driver": "codex"}, "alpha": {"driver": "pi"}, },
        "other": [1, 2],
    }"#;
    assert_eq!(instance_order(text), ["zeta", "alpha"]);
    assert!(instance_order("not json").is_empty());
}
