//! The settings family: server settings, keybindings, host and process
//! diagnostics, database storage and storage cleanup, as the original
//! apps/server/src/ws.ts handlers serve them.
//!
//! Requests the original rejects while decoding the payload come back as a
//! `Failure` tagged `RpcInvalidPayload`; the integrator maps it onto the RPC
//! layer's own rejection.

mod background;
mod host;
mod instance_mutation;
mod json_schema;
mod keybindings;
pub(crate) use keybindings::{
    ScratchStore, native_dispatch as scratch_keybindings_dispatch,
    owns_native as owns_scratch_keybindings,
};
mod patch;
mod processes;
mod runtime_limits;
mod storage;
pub(crate) mod store;
mod update;

use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};

const ORCHESTRATION_READ: &str = "orchestration:read";
const DIAGNOSTICS_READ: &str = "diagnostics:read";
const ENVIRONMENT_MAINTAIN: &str = "environment:maintain";

pub use store::SECRET_REDACTED;
pub(crate) use store::read_cloud_voice_key_flags;

/// `ServerSettingsService.updateSettings({ cloudSpeechCredentials: { [field]: value } })`,
/// as `CloudSpeech.setKey` saves a key: a typed key goes to the secret store,
/// `""` removes it, and a reference stays in the file.
pub(crate) async fn set_cloud_speech_credential(
    state_dir: &std::path::Path,
    field: &str,
    value: Value,
) -> Result<(), store::SettingsError> {
    let mut credentials = serde_json::Map::new();
    credentials.insert(field.to_owned(), value);
    let mut patch = serde_json::Map::new();
    patch.insert("cloudSpeechCredentials".into(), Value::Object(credentials));
    update::update(
        state_dir,
        &update::Request {
            patch,
            mutation: None,
        },
    )
    .await
    .map(|_| ())
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    let dispatch = match tag {
        "server.getSettings" => get_settings(ctx, payload),
        "server.updateSettings" => update_settings(ctx, payload).await,
        "server.upsertKeybinding" | "server.removeKeybinding" => {
            keybinding(ctx, tag, payload).await
        }
        "server.getHostResources" => match checked(ctx, tag, payload, ORCHESTRATION_READ) {
            Ok(()) => Dispatch::Success(host::read_snapshot(&ctx.state_dir).await),
            Err(rejected) => rejected,
        },
        "server.getProcessDiagnostics" => match checked(ctx, tag, payload, DIAGNOSTICS_READ) {
            Ok(()) => Dispatch::Success(processes::read().await),
            Err(rejected) => rejected,
        },
        "server.signalProcess" => match processes::decode_signal(payload) {
            Err(message) => invalid_payload(tag, message),
            Ok(input) => match require(ctx, ENVIRONMENT_MAINTAIN) {
                Ok(()) => Dispatch::Success(processes::signal(&input)),
                Err(rejected) => rejected,
            },
        },
        "server.getDatabaseStorage" => match checked(ctx, tag, payload, ORCHESTRATION_READ) {
            Ok(()) => {
                let (initial, updates) = storage::database_stream(&ctx.state_dir);
                Dispatch::Stream { initial, updates }
            }
            Err(rejected) => rejected,
        },
        "server.getStorageCleanupReport" => match checked(ctx, tag, payload, ORCHESTRATION_READ) {
            Ok(()) => {
                let (initial, updates) = storage::report_stream(&ctx.state_dir);
                Dispatch::Stream { initial, updates }
            }
            Err(rejected) => rejected,
        },
        "server.runStorageCleanup" => match checked(ctx, tag, payload, update::SETTINGS_WRITE) {
            Ok(()) => match storage::run_now(&ctx.state_dir).await {
                Ok(report) => Dispatch::Success(report),
                Err(error) => {
                    Dispatch::Failure(error.to_wire(&store::settings_path(&ctx.state_dir)))
                }
            },
            Err(rejected) => rejected,
        },
        "server.getProviderRuntimeModeLimits" => match runtime_limits::decode(payload) {
            Err(message) => invalid_payload(tag, message),
            Ok(input) => match require(ctx, ORCHESTRATION_READ) {
                Ok(()) => Dispatch::Success(runtime_limits::limits(
                    &ctx.state_dir,
                    &ctx.workspace_root,
                    &input,
                )),
                Err(rejected) => rejected,
            },
        },
        _ => return None,
    };
    Some(dispatch)
}

pub fn invalid_payload(tag: &str, message: impl Into<String>) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "RpcInvalidPayload",
        "reason": "InvalidPayload",
        "method": tag,
        "message": message.into(),
    }))
}

/// `Schema.Struct({})`: any object, extra keys ignored.
fn expect_empty_struct(tag: &str, payload: &Value) -> Result<(), Dispatch> {
    if payload.is_object() {
        Ok(())
    } else {
        Err(invalid_payload(tag, "Expected an object"))
    }
}

fn require(ctx: &ServiceContext, scope: &str) -> Result<(), Dispatch> {
    if ctx.has_scope(scope) {
        Ok(())
    } else {
        Err(missing_scope(scope))
    }
}

/// An empty payload and one scope.
fn checked(ctx: &ServiceContext, tag: &str, payload: &Value, scope: &str) -> Result<(), Dispatch> {
    expect_empty_struct(tag, payload).and_then(|()| require(ctx, scope))
}

pub(crate) fn get_settings(ctx: &ServiceContext, payload: &Value) -> Dispatch {
    if let Err(rejected) = checked(ctx, "server.getSettings", payload, ORCHESTRATION_READ) {
        return rejected;
    }
    match store::load(&ctx.state_dir) {
        Ok(loaded) => Dispatch::Success(store::redact_for_client(&ctx.state_dir, &loaded.settings)),
        Err(error) => Dispatch::Failure(error.to_wire(&store::settings_path(&ctx.state_dir))),
    }
}

async fn update_settings(ctx: &ServiceContext, payload: &Value) -> Dispatch {
    let request = match update::decode(payload) {
        Ok(request) => request,
        Err(message) => return invalid_payload("server.updateSettings", message),
    };
    for scope in update::required_scopes_for_request(&request) {
        if let Err(rejected) = require(ctx, scope) {
            return rejected;
        }
    }
    match update::update(&ctx.state_dir, &request).await {
        Ok(settings) => Dispatch::Success(store::redact_for_client(&ctx.state_dir, &settings)),
        Err(error) => Dispatch::Failure(error.to_wire(&store::settings_path(&ctx.state_dir))),
    }
}

async fn keybinding(ctx: &ServiceContext, tag: &str, payload: &Value) -> Dispatch {
    let path = keybindings::config_path(&ctx.state_dir);
    let result = if tag == "server.upsertKeybinding" {
        let input = match keybindings::decode_upsert(payload) {
            Ok(input) => input,
            Err(message) => return invalid_payload(tag, message),
        };
        if let Err(rejected) = require(ctx, update::SETTINGS_WRITE) {
            return rejected;
        }
        keybindings::upsert(&ctx.state_dir, &input).await
    } else {
        let target = match keybindings::decode_remove(payload) {
            Ok(target) => target,
            Err(message) => return invalid_payload(tag, message),
        };
        if let Err(rejected) = require(ctx, update::SETTINGS_WRITE) {
            return rejected;
        }
        keybindings::remove(&ctx.state_dir, &target).await
    };
    match result {
        Ok(state) => Dispatch::Success(state),
        Err(error) => Dispatch::Failure(error.to_wire(&path)),
    }
}
