//! Provider management: the ACP Registry and provider setup methods of the
//! original apps/server/src/ws.ts.
//!
//! This server hosts no live provider instance, ACP agent, installer or
//! sign-in flow. Each method answers only the steps the original takes
//! before it reaches one of those; a request that would reach one returns
//! `None`, so it stays an unsupported method rather than a made-up answer.

mod decode;
mod managed_binary;

use std::path::Path;

use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};

use super::orchestration::db::Store;
use super::settings::{invalid_payload, store as settings_store};
use super::{Dispatch, ServiceContext, missing_scope};
use decode::Decoded;

const ORCHESTRATION_READ: &str = "orchestration:read";
const ORCHESTRATION_OPERATE: &str = "orchestration:operate";
const PROVIDERS_MANAGE: &str = "providers:manage";

/// `BUILT_IN_DRIVERS` in apps/server/src/provider/builtInDrivers.ts.
const BUILT_IN_DRIVERS: &[&str] = &[
    "codex",
    "claudeAgent",
    "cursor",
    "fx",
    "opencode",
    "antigravity",
    "kiro",
    "pi",
    "muse",
    "acpRegistry",
];
/// The drivers whose `metadata.hasDefaultInstance` is not `false`.
const DEFAULT_INSTANCE_DRIVERS: &[&str] = &[
    "codex",
    "claudeAgent",
    "cursor",
    "fx",
    "opencode",
    "antigravity",
    "kiro",
    "pi",
    "muse",
];
/// `requireRoute` in apps/server/src/provider/providerInstallation.ts.
const INSTALLABLE_DRIVERS: &[&str] = &["antigravity", "codex", "claudeAgent"];

/// The scope `RPC_REQUIRED_SCOPES` (apps/server/src/auth/RpcAuthorization.ts)
/// names for each method this family owns.
const METHODS: &[(&str, &str)] = &[
    ("server.acceptAcpRegistryUrlAuth", PROVIDERS_MANAGE),
    ("server.uninstallAcpRegistryManagedBinary", PROVIDERS_MANAGE),
    ("server.listAcpRegistrySessions", ORCHESTRATION_READ),
    ("server.importAcpRegistrySession", ORCHESTRATION_OPERATE),
    ("server.deleteAcpRegistrySession", ORCHESTRATION_OPERATE),
    ("server.listAcpRegistryProviders", ORCHESTRATION_READ),
    ("server.setAcpRegistryProvider", PROVIDERS_MANAGE),
    ("server.disableAcpRegistryProvider", PROVIDERS_MANAGE),
    ("server.logoutAcpRegistry", PROVIDERS_MANAGE),
    ("provider.install.start", PROVIDERS_MANAGE),
    ("provider.install.cancel", PROVIDERS_MANAGE),
    ("provider.install.remove", PROVIDERS_MANAGE),
    ("provider.auth.start", PROVIDERS_MANAGE),
    ("provider.auth.complete", PROVIDERS_MANAGE),
    ("provider.auth.cancel", PROVIDERS_MANAGE),
    ("provider.auth.logout", PROVIDERS_MANAGE),
    ("provider.auth.removeMethod", PROVIDERS_MANAGE),
    ("provider.chatgpt.reconnect-profile", PROVIDERS_MANAGE),
    ("provider.consumeResetCredit", PROVIDERS_MANAGE),
    ("provider.uploadFeedback", ORCHESTRATION_OPERATE),
];

pub fn owns(tag: &str) -> bool {
    METHODS.iter().any(|(method, _)| *method == tag)
}

enum Input {
    UrlAuth,
    Uninstall {
        agent_id: String,
    },
    /// `AcpRegistrySessions.project` then `.sessionManager`.
    AcpProject {
        project_id: String,
        instance_id: String,
    },
    /// `AcpRegistrySessions.sessionManager` alone.
    AcpInstance {
        instance_id: String,
    },
    Install {
        instance_id: String,
        operation: &'static str,
    },
    Auth {
        instance_id: String,
        operation: &'static str,
    },
    ResetCredit {
        instance_id: String,
    },
    Feedback {
        thread_id: String,
    },
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    let (_, scope) = METHODS.iter().find(|(method, _)| *method == tag)?;
    let input = match decode_input(tag, payload) {
        Decoded::Ok(input) => input,
        Decoded::Invalid(message) => return Some(invalid_payload(tag, message)),
        Decoded::Unowned => return None,
    };
    if !ctx.has_scope(scope) {
        return Some(missing_scope(scope));
    }
    let state_dir = ctx.state_dir.clone();
    tokio::task::spawn_blocking(move || answer(&state_dir, input))
        .await
        .ok()
        .flatten()
}

fn decode_input(tag: &str, payload: &Value) -> Decoded<Input> {
    use decode::*;
    let fields = match object(payload) {
        Ok(fields) => fields,
        Err(message) => return Decoded::Invalid(message),
    };
    let input = (|| -> Result<Option<Input>, String> {
        Ok(Some(match tag {
            "server.acceptAcpRegistryUrlAuth" => {
                instance_id(fields, "instanceId")?;
                trimmed(fields, "elicitationId", 256)?;
                Input::UrlAuth
            }
            "server.uninstallAcpRegistryManagedBinary" => Input::Uninstall {
                agent_id: agent_id(fields, "agentId")?,
            },
            "server.listAcpRegistrySessions"
            | "server.importAcpRegistrySession"
            | "server.deleteAcpRegistrySession"
            | "server.listAcpRegistryProviders"
            | "server.setAcpRegistryProvider"
            | "server.disableAcpRegistryProvider" => {
                let instance_id = instance_id(fields, "instanceId")?;
                let project_id = trimmed(fields, "projectId", usize::MAX)?;
                acp_project_fields(tag, fields)?;
                Input::AcpProject {
                    project_id,
                    instance_id,
                }
            }
            "server.logoutAcpRegistry" => Input::AcpInstance {
                instance_id: instance_id(fields, "instanceId")?,
            },
            "provider.install.start" | "provider.install.cancel" | "provider.install.remove" => {
                let instance_id = instance_id(fields, "instanceId")?;
                let operation = match tag {
                    "provider.install.start" => "install",
                    "provider.install.cancel" => {
                        trimmed(fields, "operationId", 128)?;
                        "cancel-install"
                    }
                    _ => "remove-install",
                };
                Input::Install {
                    instance_id,
                    operation,
                }
            }
            "provider.auth.start" => {
                let instance_id = instance_id(fields, "instanceId")?;
                optional(fields, "methodId", |value| trimmed_value(value, 128))?;
                optional(fields, "returnUrl", plain_string)?;
                optional(fields, "callbackMode", |value| {
                    literal(value, &["server", "client"])
                })?;
                Input::Auth {
                    instance_id,
                    operation: "start",
                }
            }
            "provider.auth.complete" => {
                let instance_id = instance_id(fields, "instanceId")?;
                trimmed(fields, "flowId", 128)?;
                trimmed(fields, "callbackUrl", 16_384)?;
                Input::Auth {
                    instance_id,
                    operation: "complete",
                }
            }
            "provider.auth.cancel" => {
                let instance_id = instance_id(fields, "instanceId")?;
                trimmed(fields, "flowId", 128)?;
                Input::Auth {
                    instance_id,
                    operation: "cancel",
                }
            }
            "provider.auth.logout" => Input::Auth {
                instance_id: instance_id(fields, "instanceId")?,
                operation: "logout",
            },
            "provider.auth.removeMethod" => {
                let instance_id = instance_id(fields, "instanceId")?;
                trimmed(fields, "methodId", 128)?;
                Input::Auth {
                    instance_id,
                    operation: "removeMethod",
                }
            }
            "provider.chatgpt.reconnect-profile" => {
                let instance_id = instance_id(fields, "instanceId")?;
                required(fields, "methodId", plain_string)?;
                Input::Auth {
                    instance_id,
                    operation: "export",
                }
            }
            "provider.consumeResetCredit" => {
                // The union's usage-source member reaches a vendor account; it
                // is not decoded here.
                let Ok(instance_id) = instance_id(fields, "instanceId") else {
                    return Ok(None);
                };
                if optional(fields, "creditId", |value| trimmed_value(value, usize::MAX)).is_err() {
                    return Ok(None);
                }
                Input::ResetCredit { instance_id }
            }
            "provider.uploadFeedback" => {
                let thread_id = trimmed(fields, "threadId", usize::MAX)?;
                optional(fields, "reason", |value| trimmed_value(value, usize::MAX))?;
                Input::Feedback { thread_id }
            }
            _ => return Ok(None),
        }))
    })();
    match input {
        Ok(Some(input)) => Decoded::Ok(input),
        Ok(None) => Decoded::Unowned,
        Err(message) => Decoded::Invalid(message),
    }
}

/// The remaining fields of each project-bound ACP input in
/// packages/contracts/src/acpRegistry.ts.
fn acp_project_fields(tag: &str, fields: &Map<String, Value>) -> Result<(), String> {
    use decode::*;
    match tag {
        "server.listAcpRegistrySessions" => {
            optional(fields, "cursor", |value| string_max(value, 65_536))?;
        }
        "server.importAcpRegistrySession" => {
            trimmed(fields, "sessionId", 1_024)?;
            optional(fields, "title", |value| nullable(value, 1_024))?;
            optional(fields, "updatedAt", |value| nullable(value, 128))?;
        }
        "server.deleteAcpRegistrySession" => {
            trimmed(fields, "sessionId", 1_024)?;
        }
        "server.setAcpRegistryProvider" => {
            trimmed(fields, "providerId", 256)?;
            trimmed(fields, "apiType", 64)?;
            required(fields, "baseUrl", |value| string_max(value, 2_048))?;
            optional(fields, "headers", headers)?;
        }
        "server.disableAcpRegistryProvider" => {
            trimmed(fields, "providerId", 256)?;
        }
        _ => {}
    }
    Ok(())
}

/// How the original's `ProviderInstanceRegistry` would hold an instance id.
enum Instance {
    /// Not in `deriveProviderInstanceConfigMap`, or its driver is not built
    /// in: `getInstance` answers `undefined`.
    NotLive,
    /// A configured, built-in driver. Whether it is live depends on policy
    /// and secrets this server does not resolve.
    Configured { driver: String },
}

/// `deriveProviderInstanceConfigMap` (ProviderInstanceRegistryHydration.ts),
/// read for one id: saved instances, then each built-in default instance.
/// Project overrides only enable entries already in the map.
fn configured_instance(settings: &Map<String, Value>, instance_id: &str) -> Instance {
    let driver = match settings
        .get("providerInstances")
        .and_then(Value::as_object)
        .and_then(|instances| instances.get(instance_id))
    {
        Some(entry) => entry
            .get("driver")
            .and_then(Value::as_str)
            .map(str::to_owned),
        None => DEFAULT_INSTANCE_DRIVERS
            .contains(&instance_id)
            .then(|| instance_id.to_owned()),
    };
    match driver {
        Some(driver) if BUILT_IN_DRIVERS.contains(&driver.as_str()) => {
            Instance::Configured { driver }
        }
        _ => Instance::NotLive,
    }
}

fn load_settings(state_dir: &Path) -> Option<Map<String, Value>> {
    settings_store::load(state_dir)
        .ok()
        .map(|loaded| loaded.settings)
}

fn acp_error(reason: &str, message: String) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "AcpRegistryOperationError",
        "reason": reason,
        "message": message,
    }))
}

fn setup_error(instance_id: &str, operation: &str, detail: &str) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "ProviderSetupError",
        "instanceId": instance_id,
        "operation": operation,
        "detail": detail,
    }))
}

fn answer(state_dir: &Path, input: Input) -> Option<Dispatch> {
    match input {
        // `AcpRegistryRuntimeCoordinator.acceptUrlAuthentication`: no agent
        // runs here, so no URL sign-in is ever pending.
        Input::UrlAuth => Some(Dispatch::Success(json!({ "accepted": false }))),
        Input::Uninstall { agent_id } => Some(managed_binary::uninstall(state_dir, &agent_id)),
        Input::AcpProject {
            project_id,
            instance_id,
        } => {
            if !project_exists(state_dir, &project_id)? {
                return Some(acp_error(
                    "project_not_found",
                    format!("Project {project_id} was not found."),
                ));
            }
            acp_session_manager(state_dir, &instance_id)
        }
        Input::AcpInstance { instance_id } => acp_session_manager(state_dir, &instance_id),
        Input::Install {
            instance_id,
            operation,
        } => match configured_instance(&load_settings(state_dir)?, &instance_id) {
            Instance::Configured { driver } if INSTALLABLE_DRIVERS.contains(&driver.as_str()) => {
                None
            }
            _ => Some(setup_error(
                &instance_id,
                operation,
                "Installation is not available for this provider instance.",
            )),
        },
        Input::Auth {
            instance_id,
            operation,
        } => match configured_instance(&load_settings(state_dir)?, &instance_id) {
            Instance::Configured { .. } => None,
            Instance::NotLive => Some(setup_error(
                &instance_id,
                operation,
                "This provider instance is no longer available.",
            )),
        },
        Input::ResetCredit { instance_id } => {
            match configured_instance(&load_settings(state_dir)?, &instance_id) {
                Instance::Configured { .. } => None,
                Instance::NotLive => Some(setup_error(
                    &instance_id,
                    "consume-reset-credit",
                    "Provider instance not found.",
                )),
            }
        }
        Input::Feedback { thread_id } => upload_feedback(state_dir, &thread_id),
    }
}

/// `AcpRegistrySessions.sessionManager`: only the unknown-instance case is
/// decided without the live instance.
fn acp_session_manager(state_dir: &Path, instance_id: &str) -> Option<Dispatch> {
    match configured_instance(&load_settings(state_dir)?, instance_id) {
        Instance::Configured { .. } => None,
        Instance::NotLive => Some(acp_error(
            "instance_not_found",
            format!("Provider instance {instance_id} was not found."),
        )),
    }
}

/// `ProjectStoreV2.get` without deleted rows. `None` when the store cannot
/// be read, whose original error carries a cause not reproduced here.
fn project_exists(state_dir: &Path, project_id: &str) -> Option<bool> {
    let store = Store::open(state_dir).ok()?;
    store
        .connection()
        .query_row(
            "SELECT 1 FROM projection_projects
             WHERE deleted_at IS NULL AND project_id = ?1 LIMIT 1",
            [project_id],
            |_| Ok(()),
        )
        .optional()
        .ok()
        .map(|row| row.is_some())
}

fn feedback_error(thread_id: &str, cause: Value) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "ProviderUploadFeedbackError",
        "threadId": thread_id,
        "cause": cause,
    }))
}

/// The `provider.uploadFeedback` handler in ws.ts. The provider thread is the
/// active one, else the last; with no provider runtime hosted here, a session
/// that has run is never still running.
fn upload_feedback(state_dir: &Path, thread_id: &str) -> Option<Dispatch> {
    let store = Store::open(state_dir).ok()?;
    let sql = store.connection();
    let thread: Option<String> = sql
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_threads
             WHERE thread_id = ?1 LIMIT 1",
            [thread_id],
            |row| row.get(0),
        )
        .optional()
        .ok()?;
    let Some(thread) = thread else {
        // ProjectionStoreThreadNotFoundError inside OrchestratorProjectionError.
        return Some(feedback_error(
            thread_id,
            json!({
                "name": "OrchestratorProjectionError",
                "message": format!("Failed to load orchestration projection for thread {thread_id}."),
                "cause": {
                    "name": "ProjectionStoreThreadNotFoundError",
                    "message": format!("No orchestration projection exists for thread {thread_id}."),
                },
            }),
        ));
    };
    let thread: Value = serde_json::from_str(&thread).ok()?;
    let active = thread.get("activeProviderThreadId").and_then(Value::as_str);
    let mut statement = sql
        .prepare(
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads
             WHERE (thread_id = ?1
               OR owner_node_id IN (
                 SELECT node_id FROM orchestration_v2_projection_nodes WHERE thread_id = ?1
               )
               OR provider_thread_id IN (
                 SELECT provider_thread_id FROM orchestration_v2_projection_subagents
                 WHERE thread_id = ?1 AND provider_thread_id IS NOT NULL
               ))
             ORDER BY COALESCE(first_run_ordinal, 0), provider_thread_id ASC",
        )
        .ok()?;
    let provider_threads = statement
        .query_map([thread_id], |row| row.get::<_, String>(0))
        .ok()?
        .map(|row| {
            row.ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        })
        .collect::<Option<Vec<Value>>>()?;
    let provider_thread = provider_threads
        .iter()
        .find(|candidate| active.is_some() && candidate.get("id").and_then(Value::as_str) == active)
        .or(provider_threads.last());
    let has_session = provider_thread
        .and_then(|candidate| candidate.get("providerSessionId"))
        .is_some_and(|session| !session.is_null());
    let cause = if has_session {
        "The provider session is no longer running. Send a message first."
    } else {
        "No provider session has run in this thread yet."
    };
    Some(feedback_error(thread_id, json!(cause)))
}
