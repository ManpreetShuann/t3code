//! `server.reportClientActivity`, as apps/server/src/background/BackgroundPolicy.ts
//! records it: one activity lease per client, expiring on its own TTL, with a
//! cap per connection that drops the least recently updated lease.
//!
//! The lease store is in memory, as the original's `Ref` is; no part of it
//! reaches the wire, since the method answers with nothing.

use std::sync::{LazyLock, Mutex};

use serde_json::Value;

use super::wire;

const DEFAULT_LEASE_TTL_MS: i64 = 45_000;
const MAX_LEASE_TTL_MS: i64 = 120_000;
const MAX_LEASES_PER_RPC_CLIENT: usize = 16;

pub struct Report {
    pub client_id: String,
    pub scopes: Vec<String>,
    pub ttl_ms: i64,
}

fn scope_key(scope: &Value) -> Result<String, String> {
    let fields = wire::object(scope, "scopes[]")?;
    let kind = wire::literal(
        fields.get("type"),
        &[
            "server-config",
            "provider-status",
            "vcs-status",
            "git-refs",
            "diagnostics",
            "thread",
        ],
        "scopes[].type",
    )?;
    Ok(match kind.as_str() {
        "provider-status" => match fields.get("instanceId") {
            Some(Value::String(id)) if !id.is_empty() => format!("{kind}:{id}"),
            _ => kind,
        },
        "vcs-status" | "git-refs" => {
            format!(
                "{kind}:{}",
                wire::string(fields.get("cwd"), "scopes[].cwd")?
            )
        }
        "thread" => format!(
            "{kind}:{}",
            wire::id(fields.get("threadId"), "scopes[].threadId")?
        ),
        _ => kind,
    })
}

pub fn decode(payload: &Value) -> Result<Report, String> {
    let fields = wire::object(payload, "payload")?;
    let client_id = wire::trimmed_non_empty(fields.get("clientId"), "clientId")?;
    wire::max_length(&client_id, 128, "clientId")?;
    wire::literal(
        fields.get("clientKind"),
        &["web", "desktop-renderer", "mobile", "unknown"],
        "clientKind",
    )?;
    wire::boolean(fields.get("visible"), "visible")?;
    wire::boolean(fields.get("focused"), "focused")?;
    wire::boolean(fields.get("recentlyInteracted"), "recentlyInteracted")?;
    if let Some(state) = fields.get("appState").filter(|value| !value.is_null()) {
        wire::literal(
            Some(state),
            &["active", "inactive", "background", "unknown"],
            "appState",
        )?;
    }
    if let Some(mode) = fields.get("lowPowerMode").filter(|value| !value.is_null()) {
        wire::literal(Some(mode), &["true", "false", "unknown"], "lowPowerMode")?;
    }
    if let Some(environment) = fields.get("environmentId").filter(|value| !value.is_null()) {
        wire::id(Some(environment), "environmentId")?;
    }
    let mut scopes = Vec::new();
    for scope in wire::array(fields.get("scopes"), "scopes")? {
        scopes.push(scope_key(scope)?);
    }
    let ttl_ms = match wire::optional_number(fields.get("ttlMs"), "ttlMs")? {
        Some(ttl) => ttl as i64,
        None => DEFAULT_LEASE_TTL_MS,
    };
    wire::trimmed_non_empty(fields.get("observedAt"), "observedAt")?;
    Ok(Report {
        client_id,
        scopes,
        ttl_ms,
    })
}

struct Lease {
    key: String,
    viewer: String,
    scopes: Vec<String>,
    updated_at_ms: i64,
    expires_at_ms: i64,
}

static LEASES: LazyLock<Mutex<Vec<Lease>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// `upsertClientActivityLease`. `viewer` stands for the original's session and
/// RPC-client pair, which identifies one connection.
pub fn report(viewer: &str, report: &Report) {
    let now_ms = wire::now_millis();
    let ttl_ms = report.ttl_ms.clamp(1_000, MAX_LEASE_TTL_MS);
    let key = format!("{viewer}\0{}", report.client_id);
    let mut leases = LEASES.lock().expect("activity leases");
    leases.retain(|lease| lease.expires_at_ms > now_ms);
    if !leases.iter().any(|lease| lease.key == key) {
        let mine: Vec<usize> = leases
            .iter()
            .enumerate()
            .filter(|(_, lease)| lease.viewer == viewer)
            .map(|(index, _)| index)
            .collect();
        if mine.len() >= MAX_LEASES_PER_RPC_CLIENT
            && let Some(oldest) = mine
                .iter()
                .copied()
                .min_by_key(|index| leases[*index].updated_at_ms)
        {
            leases.remove(oldest);
        }
    }
    leases.retain(|lease| lease.key != key);
    leases.push(Lease {
        key,
        viewer: viewer.to_owned(),
        scopes: report.scopes.clone(),
        updated_at_ms: now_ms,
        expires_at_ms: now_ms + ttl_ms,
    });
}

/// Whether any live lease asks for this scope, which is what the original's
/// `shouldRunScopeWork` reads the leases for.
pub fn scope_is_leased(scope_key: &str) -> bool {
    let now_ms = wire::now_millis();
    LEASES.lock().expect("activity leases").iter().any(|lease| {
        lease.expires_at_ms > now_ms && lease.scopes.iter().any(|held| held == scope_key)
    })
}
