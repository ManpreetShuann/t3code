//! The `providers` list `server.getConfig` carries, pinned to what the original's
//! own `buildCheckedAcpRegistrySnapshot` and `buildUnavailableProviderSnapshot`
//! put in a `ServerProvider` (`fixtures/acp-provider-snapshot-capture.json`).

use std::path::Path;

use serde_json::{Map, Value, json};
use t3_native_server::services::provider_snapshots::snapshots;

const CAPTURE: &str = include_str!("../fixtures/acp-provider-snapshot-capture.json");
const WIRE: &str = "fixtures/acp-provider-snapshot-wire.json";

fn write_settings(state_dir: &Path, instances: Value) {
    std::fs::create_dir_all(state_dir).unwrap();
    std::fs::write(
        state_dir.join("settings.json"),
        json!({"providerInstances": instances}).to_string(),
    )
    .unwrap();
}

fn acp_entry(case: &Value) -> Value {
    let mut entry = Map::new();
    entry.insert("driver".into(), "acpRegistry".into());
    for key in ["displayName", "accentColor"] {
        if let Some(value) = case.get(key) {
            entry.insert(key.into(), value.clone());
        }
    }
    entry.insert("config".into(), case["config"].clone());
    Value::Object(entry)
}

fn find<'a>(rows: &'a [Value], instance_id: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["instanceId"] == instance_id)
        .unwrap_or_else(|| panic!("no provider row for {instance_id}: {rows:?}"))
}

#[test]
fn acp_registry_instances_match_the_original_snapshot_fields() {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let cases = capture["live"].as_array().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let instances: Map<String, Value> = cases
        .iter()
        .map(|case| {
            (
                case["instanceId"].as_str().unwrap().to_owned(),
                acp_entry(case),
            )
        })
        .collect();
    write_settings(dir.path(), Value::Object(instances));
    let rows = snapshots(dir.path());
    assert_eq!(rows.len(), cases.len());
    for case in cases {
        let row = find(&rows, case["instanceId"].as_str().unwrap());
        for (key, expected) in case["expected"].as_object().unwrap() {
            assert_eq!(&row[key], expected, "{} / {key}", case["label"]);
        }
        for key in ["displayName", "accentColor", "iconUrl"] {
            assert_eq!(
                row.get(key).is_some(),
                case["expected"].get(key).is_some(),
                "{} / {key} presence",
                case["label"],
            );
        }
    }
}

#[test]
fn acp_registry_rows_wait_on_their_first_check() {
    let dir = tempfile::tempdir().unwrap();
    write_settings(
        dir.path(),
        json!({
            "on": {"driver": "acpRegistry", "config": {"agentId": "atlas"}},
            "off": {"driver": "acpRegistry", "enabled": false, "config": {"agentId": "atlas"}},
        }),
    );
    let rows = snapshots(dir.path());
    let on = find(&rows, "on");
    assert_eq!(
        (
            on["enabled"].clone(),
            on["status"].clone(),
            on["message"].clone()
        ),
        (
            json!(true),
            json!("warning"),
            json!("Checking ACP Registry agent readiness...")
        )
    );
    assert_eq!(
        (
            on["installed"].clone(),
            on["version"].clone(),
            on["auth"].clone()
        ),
        (
            json!(false),
            Value::Null,
            json!({"status": "unknown", "canLogout": false})
        )
    );
    assert_eq!(
        on["setup"],
        json!({"canInstall": false, "canAuthenticate": false})
    );
    let off = find(&rows, "off");
    assert_eq!(
        (
            off["enabled"].clone(),
            off["status"].clone(),
            off["message"].clone()
        ),
        (
            json!(false),
            json!("disabled"),
            json!("ACP Registry is disabled in T3 Code settings.")
        )
    );
}

#[test]
fn retired_and_unregistered_drivers_match_the_original_unavailable_snapshot() {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let cases = capture["unavailable"].as_array().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let instances: Map<String, Value> = cases
        .iter()
        .map(|case| {
            let mut entry = json!({"driver": case["driverKind"]});
            for key in ["displayName", "accentColor"] {
                // The default name of a retired driver is not stored.
                if case["instanceId"] == "grok" && key == "displayName" {
                    continue;
                }
                if let Some(value) = case.get(key) {
                    entry[key] = value.clone();
                }
            }
            (case["instanceId"].as_str().unwrap().to_owned(), entry)
        })
        .collect();
    write_settings(dir.path(), Value::Object(instances));
    let rows = snapshots(dir.path());
    assert_eq!(rows.len(), cases.len());
    for case in cases {
        let mut row = find(&rows, case["instanceId"].as_str().unwrap()).clone();
        assert!(row["checkedAt"].as_str().unwrap().ends_with('Z'));
        row["checkedAt"] = case["wire"]["checkedAt"].clone();
        assert_eq!(row, case["wire"], "{}", case["label"]);
    }
}

#[test]
fn drivers_this_server_cannot_describe_have_no_row() {
    let dir = tempfile::tempdir().unwrap();
    assert!(snapshots(dir.path()).is_empty(), "no settings file");
    write_settings(
        dir.path(),
        json!({
            "codex": {"driver": "codex"},
            "work": {"driver": "claudeAgent", "displayName": "Work"},
            "broken": {"driver": "acpRegistry", "config": {"customModels": [{"slug": " "}]}},
            "wrong": {"driver": "acpRegistry", "config": "text"},
            "acp": {"driver": "acpRegistry", "config": {"agentId": "atlas"}},
        }),
    );
    let ids: Vec<String> = snapshots(dir.path())
        .iter()
        .map(|row| row["instanceId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["acp"]);
}

#[test]
fn rows_follow_the_original_ordering() {
    let dir = tempfile::tempdir().unwrap();
    write_settings(
        dir.path(),
        json!({
            "z-acp": {"driver": "acpRegistry", "displayName": "Beta", "config": {}},
            "a-acp": {"driver": "acpRegistry", "displayName": "beta", "config": {}},
            "m-acp": {"driver": "acpRegistry", "displayName": "Alpha", "config": {}},
            "old": {"driver": "grok"},
            "what": {"driver": "aaa-unknown"},
        }),
    );
    let ids: Vec<String> = snapshots(dir.path())
        .iter()
        .map(|row| row["instanceId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["what", "m-acp", "a-acp", "z-acp", "old"]);
}

/// `T3_WRITE_PROVIDER_FIXTURE=1` regenerates the `ServerConfig` providers the
/// wire verifier decodes with the original contract.
#[test]
fn pinned_wire_fixture() {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut instances = Map::new();
    for case in capture["live"].as_array().unwrap() {
        instances.insert(
            case["instanceId"].as_str().unwrap().to_owned(),
            acp_entry(case),
        );
    }
    instances.insert(
        "old".into(),
        json!({"driver": "grok", "accentColor": "#112233"}),
    );
    instances.insert("mystery".into(), json!({"driver": "mystery"}));
    write_settings(dir.path(), Value::Object(instances));
    let mut rows = snapshots(dir.path());
    for row in &mut rows {
        row["checkedAt"] = "2026-01-01T00:00:00.000Z".into();
    }
    let text = format!("{}\n", serde_json::to_string_pretty(&rows).unwrap());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(WIRE);
    if std::env::var_os("T3_WRITE_PROVIDER_FIXTURE").is_some() {
        std::fs::write(&path, &text).unwrap();
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
}
