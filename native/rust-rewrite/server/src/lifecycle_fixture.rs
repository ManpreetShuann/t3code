//! Initial welcome event for the isolated launch-check fixture.
//! Mirrors the pinned `ServerLifecycleStreamWelcomeEvent`; does not advertise
//! command readiness, updates, migrations, or a running production lifecycle.

use serde::Serialize;
use t3_native_protocol::EnvironmentDescriptor;

/// The single known welcome snapshot. The original lifecycle allocates
/// sequence 1 to its first published event.
pub fn launch_fixture_welcome(environment: &EnvironmentDescriptor) -> FixtureWelcome<'_> {
    FixtureWelcome {
        version: 1,
        sequence: 1,
        kind: "welcome",
        payload: WelcomePayload {
            environment,
            // These labels mirror the inert launch-check shell fixture. Nothing
            // reads, resolves, or creates this path.
            cwd: "/tmp/t3-launch-check-workspace",
            project_name: "Launch Check",
            bootstrap_project_id: "launch-check-project",
            bootstrap_thread_id: "launch-check-thread",
        },
    }
}

#[derive(Debug, Serialize)]
pub struct FixtureWelcome<'a> {
    version: u8,
    sequence: u8,
    #[serde(rename = "type")]
    kind: &'static str,
    payload: WelcomePayload<'a>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WelcomePayload<'a> {
    environment: &'a EnvironmentDescriptor,
    cwd: &'static str,
    project_name: &'static str,
    bootstrap_project_id: &'static str,
    bootstrap_thread_id: &'static str,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json, to_value};

    #[test]
    fn matches_original_welcome_event_fields_and_fixture_target() {
        // Deserialize to keep the test independent of optional descriptor
        // fields while the protocol crate ports fixture-only negotiation.
        let descriptor = from_value::<EnvironmentDescriptor>(json!({
            "environmentId": "test-fixture-environment",
            "label": "Launch Check Test",
            "platform": {"os": "linux", "arch": "x64"},
            "serverVersion": "0.0.0",
            "capabilities": {"repositoryIdentity": false}
        }))
        .unwrap();
        let welcome = to_value(launch_fixture_welcome(&descriptor)).unwrap();
        assert_eq!(
            welcome,
            json!({
                "version": 1,
                "sequence": 1,
                "type": "welcome",
                "payload": {
                    "environment": to_value(&descriptor).unwrap(),
                    "cwd": "/tmp/t3-launch-check-workspace",
                    "projectName": "Launch Check",
                    "bootstrapProjectId": "launch-check-project",
                    "bootstrapThreadId": "launch-check-thread"
                }
            })
        );

        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/launch-thread.json")).unwrap();
        assert_eq!(
            welcome["payload"]["bootstrapProjectId"],
            fixture["thread"]["projectId"]
        );
        assert_eq!(
            welcome["payload"]["bootstrapThreadId"],
            fixture["thread"]["id"]
        );
    }
}
