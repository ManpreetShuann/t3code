//! The `misc_ops` family: the local agent-session scan and import, guest
//! links, the relay client, answers to a thread's secret and feedback cards,
//! thread handoff, the server self-update, the text-generator model list and
//! the triage session, as apps/server/src/ws.ts wires each of them.
//!
//! Scopes follow apps/server/src/auth/RpcAuthorization.ts and
//! packages/contracts/src/clientRpcPermissions.ts: a method's scopes are
//! checked before its payload is decoded, except the two methods whose scopes
//! the payload itself decides (`secrets.answerRequest`, whose answer type adds
//! `providers:manage`, and `server.listTextGeneratorModels`, where a secret
//! reference in the payload does).

mod git_remote;
mod host;
mod paths;
mod projects_read;
mod relay;
mod sessions;
mod settings_read;
mod text_generators;
mod threads;
mod triage;
mod update;
mod wire;

use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};

pub fn invalid_payload(tag: &str, message: impl Into<String>) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "RpcInvalidPayload",
        "reason": "InvalidPayload",
        "method": tag,
        "message": message.into(),
    }))
}

/// The first missing scope is the one reported, as `requiredScopesForRpcCall`
/// returns them in order and the middleware checks that order.
fn require(ctx: &ServiceContext, scopes: &[&str]) -> Result<(), Dispatch> {
    match scopes.iter().find(|scope| !ctx.has_scope(scope)) {
        Some(scope) => Err(missing_scope(scope)),
        None => Ok(()),
    }
}

/// `containsSecretReference`: a `SecretReference` anywhere in the payload,
/// which has the server read a secret the caller named.
fn contains_secret_reference(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            is_secret_reference(fields) || fields.values().any(contains_secret_reference)
        }
        Value::Array(entries) => entries.iter().any(contains_secret_reference),
        _ => false,
    }
}

/// `isSecretReference`: `{ provider: SecretProviderId, reference:
/// SecretReferencePath }`, each with its own checks. A slug may start with a
/// digit, so a provider named `1Password` fits.
fn is_secret_reference(fields: &serde_json::Map<String, Value>) -> bool {
    let Some(provider) = fields.get("provider").and_then(Value::as_str) else {
        return false;
    };
    let Some(reference) = fields.get("reference").and_then(Value::as_str) else {
        return false;
    };
    let mut characters = provider.chars();
    let slug = provider.len() <= 64
        && characters
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        && characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    slug && !reference.is_empty()
        && reference.chars().count() <= 1024
        && !reference.contains(['\r', '\n'])
}

/// `<baseDir>` of a server whose state directory is `<baseDir>/userdata`.
fn base_dir(ctx: &ServiceContext) -> std::path::PathBuf {
    ctx.state_dir
        .parent()
        .unwrap_or(&ctx.state_dir)
        .to_path_buf()
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    macro_rules! guard {
        ($scopes:expr) => {
            if let Err(denied) = require(ctx, $scopes) {
                return Some(denied);
            }
        };
    }
    macro_rules! decoded {
        ($result:expr) => {
            match $result {
                Ok(value) => value,
                Err(message) => return Some(invalid_payload(tag, message)),
            }
        };
    }

    match tag {
        // ── Local agent sessions ─────────────────────────────────────
        "agentSessions.scan" => {
            guard!(&["orchestration:read"]);
            decoded!(wire::empty_struct(payload));
            Some(match sessions::scan(ctx).await {
                Ok(result) => Dispatch::Success(result),
                Err(error) => Dispatch::Failure(error),
            })
        }
        "agentSessions.import" => {
            guard!(&["orchestration:operate"]);
            let input = decoded!(sessions::decode_import(payload));
            Some(Dispatch::Failure(sessions::import(ctx, &input)))
        }

        // ── Guest links ──────────────────────────────────────────────
        "guestShare.create" => {
            // `clientRpcRequiredScopes`: handing out a link takes both, because
            // the guest reads the thread over it.
            guard!(&["access:write", "orchestration:read"]);
            decoded!(threads::decode_guest_share(payload));
            Some(Dispatch::Failure(threads::guest_share_refusal(ctx)))
        }

        // ── The relay client ─────────────────────────────────────────
        "cloud.getRelayClientStatus" => {
            guard!(&["relay:read"]);
            decoded!(wire::empty_struct(payload));
            Some(Dispatch::Success(
                relay::status(&base_dir(ctx)).await.to_wire(),
            ))
        }
        "cloud.installRelayClient" => {
            guard!(&["relay:write"]);
            decoded!(wire::empty_struct(payload));
            Some(relay::install(&base_dir(ctx)).await)
        }

        // ── Answers to a thread's cards ──────────────────────────────
        "secrets.answerRequest" => {
            // The original decides this method's scopes from the answer's type,
            // so the payload is decoded before the check.
            let input = decoded!(threads::decode_secret_answer(payload));
            if input.reference_answer {
                guard!(&["orchestration:operate", "providers:manage"]);
            } else {
                guard!(&["orchestration:operate"]);
            }
            Some(Dispatch::Failure(threads::secret_request_not_found()))
        }
        "agentFeedback.answerRequest" => {
            guard!(&["orchestration:operate"]);
            decoded!(threads::decode_feedback_answer(payload));
            Some(Dispatch::Failure(threads::feedback_request_not_found()))
        }

        // ── Moving a thread to a linked environment ──────────────────
        "threadHandoff.options" => {
            guard!(&["orchestration:read"]);
            decoded!(threads::decode_handoff_thread(payload));
            Some(Dispatch::Failure(threads::handoff_thread_not_found()))
        }
        "threadHandoff.start" => {
            guard!(&["orchestration:operate"]);
            decoded!(threads::decode_handoff_start(payload));
            Some(Dispatch::Failure(threads::handoff_thread_not_found()))
        }
        "threadHandoff.cancel" => {
            guard!(&["orchestration:operate"]);
            decoded!(threads::decode_handoff_cancel(payload));
            Some(Dispatch::Failure(threads::handoff_thread_not_found()))
        }
        "threadHandoff.adopt" => {
            guard!(&["orchestration:operate"]);
            decoded!(threads::decode_handoff_thread(payload));
            Some(Dispatch::Failure(threads::handoff_thread_not_found()))
        }

        // ── The server's own update ──────────────────────────────────
        "server.updateServer" | "server.updateServerWithProgress" => {
            guard!(&["environment:maintain"]);
            decoded!(update::decode_self_update(payload));
            Some(Dispatch::Failure(update::unmanaged_server()))
        }
        "server.commitDesktopUpdate" => {
            guard!(&["environment:maintain"]);
            decoded!(update::decode_commit(payload));
            Some(Dispatch::Failure(update::no_desktop_update()))
        }

        // ── Text generators ──────────────────────────────────────────
        "server.listTextGeneratorModels" => {
            // A reference in the payload has the server read a secret the
            // caller named, which the original charges to `providers:manage`.
            if contains_secret_reference(payload) {
                guard!(&["settings:write", "providers:manage"]);
            } else {
                guard!(&["settings:write"]);
            }
            let input = decoded!(text_generators::decode(payload));
            Some(match text_generators::list_models(ctx, &input).await {
                Ok(result) => Dispatch::Success(result),
                Err(error) => Dispatch::Failure(error),
            })
        }

        // ── Triage ───────────────────────────────────────────────────
        "server.prepareTriage" => {
            guard!(&["orchestration:operate"]);
            let input = decoded!(triage::decode(payload));
            Some(match triage::prepare(ctx, &input) {
                Ok(result) => Dispatch::Success(result),
                Err(error) => Dispatch::Failure(error),
            })
        }

        _ => None,
    }
}
