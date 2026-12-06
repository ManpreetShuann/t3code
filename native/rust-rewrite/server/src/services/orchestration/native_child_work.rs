//! `orchestration.getNativeChildWork`: what a provider-native subagent's own
//! children did.
//!
//! The whole of `NativeChildWorkQuery.getNativeChildWork`'s gate is here,
//! check for check, and every check the original answers `{children: []}` for
//! is answered the same way — which is the answer for every thread but an
//! Antigravity provider-native subagent whose parent's records prove which
//! session it ran in.
//!
//! The last step, `readAntigravityChildWork`, is not ported. It is a
//! 1700-line reader of the Antigravity CLI's own trajectory files, a format
//! belonging to a provider this port does not yet drive at all, and it would
//! be the slice's whole budget on its own. Where the gate passes and that
//! reader would run, this answers
//! `OrchestrationV2GetNativeChildWorkError` rather than an empty list,
//! because an empty list is the original's word that the provider's records
//! prove nothing, and the client draws it as "no child work". A typed error
//! says instead that this server cannot read it. The gap is recorded in
//! `tasks/RUST-SWARM-ORCH-READ2.md`.
//!
//! The profile directory is still derived, so the one thing the unported
//! reader would need is in hand and the derivation itself is covered by a
//! test: `resolveAntigravityInstanceDirectories`'s
//! `<stateDir>/providers/antigravity/<hex(sha256(instanceId))>`.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::db::Stored;

/// What the method answers.
pub enum ChildWork {
    /// `NO_CHILDREN`: the provider's records do not prove which children the
    /// subagent launched.
    None,
    /// The gate passed; reading the provider's trajectory is the gap.
    Unreadable { profile: PathBuf, session: String },
}

/// `NO_CHILDREN` on the wire.
pub fn no_children() -> Value {
    json!({ "children": [] })
}

/// `resolveAntigravityInstanceDirectories(...).profile`.
pub fn antigravity_profile(state_dir: &Path, instance_id: &str) -> PathBuf {
    let key = hex::encode(Sha256::digest(instance_id.as_bytes()));
    state_dir.join("providers").join("antigravity").join(key)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

/// `isProviderNativeSubagentThread`.
fn provider_native_subagent(thread: &Value) -> bool {
    thread
        .get("lineage")
        .and_then(|lineage| text(lineage, "relationshipToParent"))
        == Some("subagent")
        && text(thread, "creationSource") == Some("provider")
}

/// `getNativeChildWork`, up to the provider read.
pub fn get_native_child_work(
    sql: &Connection,
    state_dir: &Path,
    thread_id: &str,
) -> Stored<Option<ChildWork>> {
    let Some(thread) = row(
        sql,
        "SELECT payload_json FROM orchestration_v2_projection_threads
         WHERE thread_id = ?1 LIMIT 1",
        thread_id,
    )?
    else {
        // `getThreadRecords` fails for a thread that is not there, and the
        // method's own error carries that failure.
        return Ok(None);
    };

    let parent_thread_id = thread
        .get("lineage")
        .and_then(|lineage| lineage.get("parentThreadId"))
        .and_then(Value::as_str);
    let forked_from = thread.get("forkedFrom");
    let node_fork = forked_from.is_some_and(|forked| text(forked, "type") == Some("node"));
    let (Some(parent_thread_id), true, true) = (
        parent_thread_id,
        provider_native_subagent(&thread),
        node_fork,
    ) else {
        return Ok(Some(ChildWork::None));
    };
    let Some(subagent_id) = forked_from.and_then(|forked| text(forked, "nodeId")) else {
        return Ok(Some(ChildWork::None));
    };
    let own_id = text(&thread, "id").unwrap_or(thread_id);

    let subagents = rows(
        sql,
        "SELECT payload_json FROM orchestration_v2_projection_subagents
         WHERE thread_id = ?1 ORDER BY COALESCE(started_at, ''), subagent_id ASC",
        parent_thread_id,
    )?;
    let Some(subagent) = subagents.iter().find(|candidate| {
        text(candidate, "id") == Some(subagent_id)
            && text(candidate, "childThreadId") == Some(own_id)
    }) else {
        return Ok(Some(ChildWork::None));
    };
    let native_task_id = subagent
        .get("nativeTaskRef")
        .and_then(|reference| text(reference, "nativeId"))
        .filter(|id| !id.is_empty());
    let run_id = subagent.get("runId").and_then(Value::as_str);
    let instance_id = text(subagent, "providerInstanceId");
    if text(subagent, "driver") != Some("antigravity")
        || text(subagent, "origin") != Some("provider_native")
        || run_id.is_none()
        || native_task_id.is_none()
    {
        return Ok(Some(ChildWork::None));
    }

    let runs = rows(
        sql,
        "SELECT payload_json FROM orchestration_v2_projection_runs
         WHERE thread_id = ?1 ORDER BY ordinal ASC",
        parent_thread_id,
    )?;
    let attempts = rows(
        sql,
        "SELECT payload_json FROM orchestration_v2_projection_run_attempts
         WHERE thread_id = ?1 ORDER BY run_id ASC, attempt_ordinal ASC",
        parent_thread_id,
    )?;
    let provider_threads = rows(
        sql,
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
        parent_thread_id,
    )?;

    let run_of = |run_id: Option<&str>| -> Option<&Value> {
        let run_id = run_id?;
        runs.iter().find(|run| text(run, "id") == Some(run_id))
    };
    let provider_thread_of = |run_id: Option<&str>| -> Option<&Value> {
        let provider_thread_id = run_of(run_id)?.get("providerThreadId")?.as_str()?;
        provider_threads
            .iter()
            .find(|candidate| text(candidate, "id") == Some(provider_thread_id))
    };
    // Rollback moves the provider thread to a fresh session; a batch's
    // records stay where it ran.
    let session_of = |run_id: Option<&str>| -> Option<String> {
        let attempt_id = run_of(run_id).and_then(|run| run.get("activeAttemptId")?.as_str());
        let from_attempt = attempt_id.and_then(|attempt_id| {
            attempts
                .iter()
                .find(|attempt| text(attempt, "id") == Some(attempt_id))
                .and_then(|attempt| attempt.get("nativeThreadId")?.as_str())
        });
        from_attempt
            .or_else(|| {
                provider_thread_of(run_id)
                    .and_then(|provider| provider.get("nativeThreadRef")?.get("nativeId")?.as_str())
            })
            .map(str::to_owned)
    };

    let provider_thread = provider_thread_of(run_id);
    let root_session_id = session_of(run_id).filter(|session| !session.is_empty());
    let Some(root_session_id) = root_session_id else {
        return Ok(Some(ChildWork::None));
    };
    if provider_thread.and_then(|provider| text(provider, "providerInstanceId")) != instance_id {
        return Ok(Some(ChildWork::None));
    }
    let Some(instance_id) = instance_id else {
        return Ok(Some(ChildWork::None));
    };

    Ok(Some(ChildWork::Unreadable {
        profile: antigravity_profile(state_dir, instance_id),
        session: root_session_id,
    }))
}

fn row(sql: &Connection, statement: &str, parameter: &str) -> Stored<Option<Value>> {
    Ok(rows(sql, statement, parameter)?.into_iter().next())
}

fn rows(sql: &Connection, statement: &str, parameter: &str) -> Stored<Vec<Value>> {
    let mut prepared = sql.prepare(statement)?;
    let found = prepared.query_map([parameter], |row| row.get::<_, String>(0))?;
    let mut payloads = Vec::new();
    for payload in found {
        if let Ok(value) = serde_json::from_str::<Value>(&payload?) {
            payloads.push(value);
        }
    }
    Ok(payloads)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_directory_is_the_instance_ids_digest() {
        let profile = antigravity_profile(Path::new("/state"), "instance-1");
        // sha256("instance-1"), as the original's `Hex.encode(digest)` writes it.
        let expected = hex::encode(Sha256::digest(b"instance-1"));
        assert_eq!(
            profile,
            Path::new("/state")
                .join("providers/antigravity")
                .join(&expected)
        );
        assert_eq!(expected.len(), 64);
    }

    #[test]
    fn only_a_provider_made_subagent_thread_passes_the_first_check() {
        let thread = |relationship: &str, source: &str| json!({ "lineage": { "relationshipToParent": relationship }, "creationSource": source });
        assert!(provider_native_subagent(&thread("subagent", "provider")));
        assert!(!provider_native_subagent(&thread("subagent", "user")));
        assert!(!provider_native_subagent(&thread("fork", "provider")));
        assert!(!provider_native_subagent(&json!({})));
    }
}
