//! ORCH-CORE's checks: the closed sets, the keying, the fold, the write path's
//! idempotency, and the proof that the scaffold answers nothing yet.
//!
//! Stage A of `tasks/RUST-ORCH-PLAN.md` ships types and seams, so what there is
//! to verify is that the types match the original's closed sets exactly, that
//! each one refuses what the original's schema refuses, and that the server
//! behaves as it did before this family existed. The `#[test]`s below are in
//! that order, and the last one pins `server/fixtures/orch-core-wire.json` for
//! `tools/verify-orch-core.mjs` to decode with the original schemas.
//!
//! What a test here cannot prove is parity of a decider, because Stage A ships
//! none. Each Stage-B slice brings its own test file and its own fixture.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use t3_native_server::services::orch_engine::store::Store;
use t3_native_server::services::orch_engine::{
    self, command, commit, decider, dispatch, effect, errors, event, fake, ids, plan, projector,
    provider, provider_registry, state, store, turn_item,
};
use t3_native_server::services::{Dispatch, Lane};

const THREAD: &str = "thread-1";
const NOW: &str = "2026-03-01T12:00:00.000Z";

/// `OrchestrationV2ThreadOpens`, the record a visit carries. It is a struct
/// rather than a count, and the client's own schema reads it leniently
/// (`LenientThreadOpens` turns a shape it cannot read into null rather than
/// failing the thread), so a wrong shape here would pass a decode and lose the
/// data. `tools/verify-orch-core.mjs` re-encodes the pinned sample, which is
/// what catches that.
macro_rules! opens {
    () => {
        json!({"openedAt": 1772000000000_i64, "score": 2, "picks": []})
    };
}

// ---------------------------------------------------------------- the catalogs

/// The counts `tasks/RUST-ORCH-PLAN.md` section 0 measured from the contracts.
/// `tools/orch-core-capture-catalog.mjs` regenerates the TSVs these read, and
/// `tools/verify-orch-core.mjs` asserts the committed TSVs still match the
/// original schemas, so a contract that grows a variant fails there and then
/// here.
#[test]
fn the_catalogs_hold_the_contract_surface() {
    let client = command::catalog()
        .variants()
        .filter(|variant| variant.origin == command::Origin::Client)
        .count();
    let internal = command::catalog()
        .variants()
        .filter(|variant| variant.origin == command::Origin::Internal)
        .count();
    assert_eq!(client, 60, "client commands");
    assert_eq!(internal, 22, "server-only commands");
    assert_eq!(command::catalog().len(), 82, "commands in all");
    assert_eq!(event::kinds().len(), 50, "domain event types");
    assert_eq!(effect::kinds().len(), 18, "effect requests");
    assert_eq!(turn_item::kinds().len(), 27, "turn item types");
    // 18 union members over 17 type strings: `turn.terminal` has a success
    // member and a failure member.
    assert_eq!(provider::kinds().len(), 17, "adapter event types");

    for kinds in [
        event::kinds()
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>(),
        effect::kinds().iter().map(|kind| kind.as_str()).collect(),
        turn_item::kinds()
            .iter()
            .map(|kind| kind.as_str())
            .collect(),
        provider::kinds().iter().map(|kind| kind.as_str()).collect(),
        command::catalog().tags().collect(),
    ] {
        let unique: BTreeSet<&str> = kinds.iter().copied().collect();
        assert_eq!(unique.len(), kinds.len(), "a catalog repeats a type string");
    }
}

/// `REPLAY_SAFE_EFFECT_TYPES_AFTER_PROCESS_LOSS` has 11 members and
/// `PROCESS_BOUND_EFFECT_TYPES` has 7. A restart re-enqueues the first group
/// and cancels the second, so a kind in the wrong group would either strand
/// work or restart something whose process is gone.
#[test]
fn the_effect_split_is_eleven_and_seven() {
    let replay_safe = effect::kinds()
        .iter()
        .filter(|kind| kind.replay_safe())
        .count();
    assert_eq!(replay_safe, 11, "replay-safe effects");
    assert_eq!(
        effect::kinds().len() - replay_safe,
        7,
        "process-bound effects"
    );
    assert!(
        effect::EffectKind::parse("provider-turn.start").is_some_and(|kind| !kind.replay_safe())
    );
    assert!(effect::EffectKind::parse("checkpoint.capture").is_some_and(|kind| kind.replay_safe()));
}

/// Every one of the 50 event types names a record target and a freshness rule.
/// `EventKind::record` ends in an `unreachable!`, so this is what says no
/// declared event reaches it.
#[test]
fn every_event_type_names_a_record_target() {
    for kind in event::kinds() {
        let target = kind.record();
        let freshness = kind.freshness();
        if kind.patch_field().is_some() {
            assert_eq!(target, event::RecordTarget::RunPatch, "{}", kind.as_str());
        }
        // Only a thread event may leave the activity timestamp alone.
        if freshness != event::Freshness::Event {
            assert!(
                kind.as_str().starts_with("thread."),
                "{} is not a thread event but moves no timestamp",
                kind.as_str()
            );
        }
    }
}

// ----------------------------------------------------------- command decoding

/// A payload for `tag` with every field the catalog declares, or with the
/// required ones alone. The ids are real strings because the decode parses
/// them; the rest are placeholders, which is all the envelope reads.
fn payload_for(variant: &command::Variant, all_fields: bool) -> Value {
    let mut payload = Map::new();
    payload.insert("type".to_owned(), json!(variant.tag));
    for (name, optional) in &variant.fields {
        if *optional && !all_fields {
            continue;
        }
        let value = match *name {
            "commandId" => json!("command-1"),
            name if name.ends_with("ThreadId") || name == "threadId" => json!(THREAD),
            _ => json!("x"),
        };
        payload.insert((*name).to_owned(), value);
    }
    Value::Object(payload)
}

#[test]
fn every_command_variant_decodes_strictly() {
    for variant in command::catalog().variants() {
        for all_fields in [true, false] {
            let payload = payload_for(variant, all_fields);
            let decoded = match variant.origin {
                command::Origin::Client => command::ServerCommand::decode_client(&payload),
                command::Origin::Internal => command::ServerCommand::decode_internal(&payload),
            }
            .unwrap_or_else(|error| panic!("{} did not decode: {}", variant.tag, error.0));
            assert_eq!(decoded.type_tag(), variant.tag);
            assert_eq!(decoded.command_id().as_str(), "command-1");
            assert_eq!(decoded.thread_id().as_str(), THREAD);
            assert_eq!(decoded.origin(), variant.origin);
            // The receipt and the log hold the payload again, `type` included.
            assert_eq!(decoded.to_payload(), payload);
        }

        // An unknown field is the refusal `onExcessProperty: "error"` makes.
        let mut extra = payload_for(variant, true);
        extra["surprise"] = json!(true);
        let refused = command::ServerCommand::decode_internal(&extra)
            .expect_err("an unknown field is refused");
        assert!(
            refused.0.contains("has no field `surprise`"),
            "{}: {}",
            variant.tag,
            refused.0
        );

        // Each required field is required.
        for (name, optional) in &variant.fields {
            if *optional {
                continue;
            }
            let mut missing = payload_for(variant, true);
            missing.as_object_mut().expect("an object").remove(*name);
            let refused = command::ServerCommand::decode_internal(&missing)
                .expect_err("a missing required field is refused");
            assert!(
                refused.0.contains(name),
                "{}: dropping `{name}` said {}",
                variant.tag,
                refused.0
            );
        }
    }
}

#[test]
fn an_unknown_or_server_only_command_is_refused() {
    let unknown = json!({"type": "thread.explode", "commandId": "c", "threadId": THREAD});
    let refused = command::ServerCommand::decode_client(&unknown).expect_err("refused");
    assert!(
        refused.0.contains("unknown orchestration command type"),
        "{}",
        refused.0
    );

    // `OrchestrationV2InternalCommand` is not in the client union, so a client
    // may not send one even though the engine issues it.
    let internal = command::catalog()
        .variants()
        .find(|variant| variant.origin == command::Origin::Internal)
        .expect("a server-only command");
    let payload = payload_for(internal, true);
    let refused = command::ServerCommand::decode_client(&payload).expect_err("refused");
    assert!(refused.0.contains("server-only"), "{}", refused.0);
    assert!(command::ServerCommand::decode_internal(&payload).is_ok());

    for bad in [json!("thread.stop"), json!([]), json!({"commandId": "c"})] {
        assert!(
            command::ServerCommand::decode_client(&bad).is_err(),
            "{bad}"
        );
    }
    // An id that is present but empty is not an id: `TrimmedNonEmptyString`.
    let empty = json!({"type": "thread.unpin", "commandId": "", "threadId": THREAD});
    assert!(command::ServerCommand::decode_client(&empty).is_err());
}

/// `Orchestrator.ts::commandThreadId` (line 683) keys eight commands on
/// `parentThreadId` and two on `targetThreadId`. Both of those groups also
/// carry another thread id the original does not key on, so a wrong answer
/// would commit to the wrong aggregate and corrupt the projection, silently.
/// This pins all three groups against that switch.
#[test]
fn the_aggregate_keying_matches_the_original_switch() {
    const PARENT: &[&str] = &[
        "delegated_task.completion-delivery.acknowledge",
        "delegated_task.completion-delivery.dispose",
        "delegated_task.remote.complete",
        "delegated_task.remote.request",
        "delegated_task.remote.start",
        "delegated_task.remote.stop",
        "delegated_task.request",
        "delegated_task.wake-policy",
        "thread.created.record",
    ];
    const TARGET: &[&str] = &["thread.fork", "thread.merge_back"];

    let mut parent = Vec::new();
    let mut target = Vec::new();
    for variant in command::catalog().variants() {
        match variant.thread_id_field() {
            "parentThreadId" => parent.push(variant.tag),
            "targetThreadId" => target.push(variant.tag),
            "threadId" => {}
            other => panic!("{} keys on `{other}`", variant.tag),
        }
    }
    assert_eq!(parent, PARENT);
    assert_eq!(target, TARGET);

    // `thread.created.record` carries a `targetThreadId` too, and the original
    // keys on the parent. `thread.fork` carries a `sourceThreadId`, and the
    // original keys on the target.
    let record = json!({
        "type": "thread.created.record",
        "commandId": "command-1",
        "parentThreadId": "parent-1",
        "parentRunId": "run-1",
        "parentNodeId": "node-1",
        "targetThreadId": "child-1",
        "targetRunId": "run-2",
    });
    let decoded = command::ServerCommand::decode_internal(&record).expect("decodes");
    assert_eq!(decoded.thread_id().as_str(), "parent-1");

    let fork = json!({
        "type": "thread.fork",
        "commandId": "command-2",
        "createdBy": "user",
        "creationSource": "app",
        "sourceThreadId": "source-1",
        "targetThreadId": "target-1",
        "sourcePoint": {},
    });
    let decoded = command::ServerCommand::decode_client(&fork).expect("decodes");
    assert_eq!(decoded.thread_id().as_str(), "target-1");
}

#[test]
fn the_typed_accessors_report_the_field_they_refuse() {
    let payload = json!({
        "type": "run.interrupt",
        "commandId": "command-1",
        "threadId": THREAD,
        "runId": "run-1",
        "holdQueue": "yes",
    });
    let decoded = command::ServerCommand::decode_client(&payload).expect("decodes");
    assert_eq!(decoded.str_field("runId").expect("a string"), "run-1");
    let run: ids::RunId = decoded.id_field("runId").expect("an id");
    assert_eq!(run.as_str(), "run-1");
    assert_eq!(decoded.opt_str_field("reason").expect("absent"), None);
    let refused = decoded
        .opt_bool_field("holdQueue")
        .expect_err("not a boolean");
    assert!(refused.0.contains("holdQueue"), "{}", refused.0);
}

// ------------------------------------------------------------- event decoding

fn wire_event(kind: &str, payload: Value) -> Value {
    json!({
        "id": format!("event-{kind}"),
        "threadId": THREAD,
        "occurredAt": NOW,
        "type": kind,
        "payload": payload,
    })
}

#[test]
fn every_event_type_decodes_and_round_trips() {
    for kind in event::kinds() {
        let wire = wire_event(kind.as_str(), json!({"id": "record-1"}));
        let decoded = event::DomainEvent::decode(&wire)
            .unwrap_or_else(|error| panic!("{} did not decode: {}", kind.as_str(), error.0));
        assert_eq!(decoded.kind, *kind);
        assert_eq!(decoded.thread_id().as_str(), THREAD);
        assert_eq!(decoded.to_wire(), wire, "{}", kind.as_str());
        // An absent optional base field is left out rather than written null,
        // which is what `Schema.optional` wants.
        assert!(decoded.base.run_id.is_none());
    }
}

#[test]
fn an_event_the_log_cannot_fold_is_refused() {
    let unknown = wire_event("thread.exploded", json!({}));
    let refused = event::DomainEvent::decode(&unknown).expect_err("refused");
    assert!(
        refused.0.contains("unknown orchestration event type"),
        "{}",
        refused.0
    );

    for field in ["id", "threadId", "occurredAt", "payload"] {
        let mut wire = wire_event("thread.archived", json!({"id": "t"}));
        wire.as_object_mut().expect("an object").remove(field);
        let refused = event::DomainEvent::decode(&wire).expect_err("refused");
        assert!(
            refused.0.contains(field),
            "dropping `{field}` said {}",
            refused.0
        );
    }
}

/// `OrchestrationV2StoredEvent.commandId` is `Schema.NullOr`, not
/// `Schema.optional`: a provider-raised event carries an explicit null.
#[test]
fn a_stored_event_always_carries_a_command_id() {
    let event = event::DomainEvent::decode(&wire_event("node.updated", json!({"id": "node-1"})))
        .expect("decodes");
    let provider_raised = event::StoredEvent {
        sequence: 7,
        command_id: None,
        event: event.clone(),
    };
    assert_eq!(provider_raised.to_wire()["commandId"], Value::Null);
    let commanded = event::StoredEvent {
        sequence: 8,
        command_id: Some(ids::CommandId::new("command-1")),
        event,
    };
    assert_eq!(commanded.to_wire()["commandId"], json!("command-1"));
}

// --------------------------------------------- effects, turn items, adapters

#[test]
fn every_effect_request_decodes_strictly() {
    for kind in effect::kinds() {
        let wire = json!({"type": kind.as_str(), "runId": "run-1"});
        let decoded = effect::EffectRequest::decode(&wire)
            .unwrap_or_else(|error| panic!("{} did not decode: {}", kind.as_str(), error.0));
        assert_eq!(decoded.kind, *kind);
        assert_eq!(decoded.to_wire(), wire);
    }
    let refused = effect::EffectRequest::decode(&json!({"type": "provider-turn.explode"}))
        .expect_err("refused");
    assert!(
        refused.0.contains("unknown orchestration effect type"),
        "{}",
        refused.0
    );
    assert!(effect::EffectRequest::decode(&json!({"runId": "run-1"})).is_err());
}

/// The original builds an effect's id from the command id and the effect type,
/// which is what makes a replayed command converge on one outbox row.
#[test]
fn an_effects_id_is_the_commands_id_and_its_type() {
    let kind = effect::EffectKind::parse("thread-title.generate").expect("a kind");
    let pending = effect::PendingEffect::deterministic(
        ids::CommandId::new("command-1"),
        ids::ThreadId::new(THREAD),
        effect::EffectRequest::new(kind, Map::new()),
    );
    assert_eq!(
        pending.id.as_str(),
        "effect:command-1:thread-title.generate"
    );
    assert_eq!(pending.available_at, None);
    let later = pending.clone().at(ids::Timestamp::new(NOW));
    assert_eq!(
        later.available_at.as_ref().map(ids::Timestamp::as_str),
        Some(NOW)
    );
    assert_eq!(later.id, pending.id, "a delay does not change the row");
}

#[test]
fn every_turn_item_type_decodes_strictly() {
    for kind in turn_item::kinds() {
        let mut body = Map::new();
        body.insert("type".to_owned(), json!(kind.as_str()));
        for (name, _) in kind.fields() {
            let value = match name {
                "id" => json!("item-1"),
                "threadId" => json!(THREAD),
                "runId" => json!("run-1"),
                "nodeId" => json!("node-1"),
                _ => json!("x"),
            };
            body.insert(name.to_owned(), value);
        }
        let wire = Value::Object(body);
        let decoded = turn_item::TurnItem::decode(&wire)
            .unwrap_or_else(|error| panic!("{} did not decode: {}", kind.as_str(), error.0));
        assert_eq!(decoded.kind, *kind);
        assert_eq!(decoded.id.as_str(), "item-1");
        assert_eq!(decoded.run_id.as_str(), "run-1");
        assert_eq!(decoded.to_wire(), wire);

        let mut extra = wire.clone();
        extra["surprise"] = json!(1);
        assert!(
            turn_item::TurnItem::decode(&extra).is_err(),
            "{}",
            kind.as_str()
        );
    }
    assert!(turn_item::TurnItem::decode(&json!({"type": "mystery"})).is_err());
}

#[test]
fn every_adapter_event_decodes_strictly() {
    for kind in provider::kinds() {
        let wire = json!({"type": kind.as_str(), "driver": "claude"});
        let decoded = provider::AdapterEvent::decode(&wire)
            .unwrap_or_else(|error| panic!("{} did not decode: {}", kind.as_str(), error.0));
        assert_eq!(decoded.kind, *kind);
        assert_eq!(decoded.str_field("driver"), Some("claude"));
        assert_eq!(decoded.field("absent"), None);
    }
    let refused =
        provider::AdapterEvent::decode(&json!({"type": "turn.exploded"})).expect_err("refused");
    assert!(
        refused.0.contains("unknown provider adapter event"),
        "{}",
        refused.0
    );
}

// ----------------------------------------------------------------- the fold

/// Builds an event for the fold, with the base fields a test wants to set.
fn folded(
    sequence: u64,
    kind: &str,
    occurred_at: &str,
    payload: Value,
    run_id: Option<&str>,
) -> event::StoredEvent {
    let mut base = event::EventBase::server(
        ids::EventId::new(format!("event-{sequence}")),
        ids::ThreadId::new(THREAD),
        ids::Timestamp::new(occurred_at),
    );
    if let Some(run_id) = run_id {
        base = base.with_run(ids::RunId::new(run_id));
    }
    let kind = event::EventKind::parse(kind).unwrap_or_else(|| panic!("no event type `{kind}`"));
    event::StoredEvent {
        sequence,
        command_id: Some(ids::CommandId::new("command-1")),
        event: event::DomainEvent::new(base, kind, payload),
    }
}

fn thread_record(updated_at: &str) -> Value {
    json!({
        "id": THREAD,
        "title": "Demo",
        "updatedAt": updated_at,
        "pullRequests": [
            {"host": "github.com", "repository": "acme/app", "number": 1, "url": "https://x/1"},
            {"host": "github.com", "repository": "acme/app", "number": 2, "url": "https://x/2"},
        ],
    })
}

/// The 30-event history both fold tests replay, in the order a real thread
/// would produce it: the records first, then the two thread events that merge
/// into the row rather than replacing it.
fn history() -> Vec<event::StoredEvent> {
    let history = vec![
        folded(
            1,
            "thread.created",
            "2026-03-01T00:00:01Z",
            thread_record("2026-03-01T00:00:01Z"),
            None,
        ),
        folded(
            2,
            "run.created",
            "2026-03-01T00:00:02Z",
            json!({"id": "run-1", "ordinal": 1, "status": "running"}),
            None,
        ),
        folded(
            3,
            "run-attempt.created",
            "2026-03-01T00:00:03Z",
            json!({"id": "attempt-1", "runId": "run-1"}),
            None,
        ),
        folded(
            4,
            "node.updated",
            "2026-03-01T00:00:04Z",
            json!({"id": "node-1", "status": "running"}),
            None,
        ),
        folded(
            5,
            "node.updated",
            "2026-03-01T00:00:05Z",
            json!({"id": "node-1", "status": "completed"}),
            None,
        ),
        folded(
            6,
            "message.updated",
            "2026-03-01T00:00:06Z",
            json!({"id": "message-1", "text": "hi"}),
            None,
        ),
        folded(
            7,
            "turn-item.updated",
            "2026-03-01T00:00:07Z",
            json!({"id": "item-1", "ordinal": 1}),
            None,
        ),
        folded(
            8,
            "turn-item.updated",
            "2026-03-01T00:00:08Z",
            json!({"id": "item-2", "ordinal": 2}),
            None,
        ),
        folded(
            9,
            "plan.updated",
            "2026-03-01T00:00:09Z",
            json!({"id": "plan-1"}),
            None,
        ),
        folded(
            10,
            "subagent.updated",
            "2026-03-01T00:00:10Z",
            json!({"id": "subagent-1", "completionDelivery": {"state": "pending"}}),
            None,
        ),
        // A later write of the same subagent leaves the delivery out, and
        // `preserveCompletionDelivery` keeps it.
        folded(
            11,
            "subagent.updated",
            "2026-03-01T00:00:11Z",
            json!({"id": "subagent-1", "status": "completed"}),
            None,
        ),
        folded(
            12,
            "provider-session.attached",
            "2026-03-01T00:00:12Z",
            json!({"id": "session-1"}),
            None,
        ),
        folded(
            13,
            "provider-session.attached",
            "2026-03-01T00:00:13Z",
            json!({"id": "session-2"}),
            None,
        ),
        folded(
            14,
            "provider-session.detached",
            "2026-03-01T00:00:14Z",
            json!({"providerSessionId": "session-1", "detachedAt": "2026-03-01T00:00:14Z"}),
            None,
        ),
        // A queued placeholder must not become the active provider thread.
        folded(
            15,
            "provider-thread.updated",
            "2026-03-01T00:00:15Z",
            json!({"id": "pthread-0", "appThreadId": THREAD, "status": "not_loaded"}),
            None,
        ),
        folded(
            16,
            "provider-thread.updated",
            "2026-03-01T00:00:16Z",
            json!({"id": "pthread-1", "appThreadId": THREAD, "status": "ready", "pendingBackgroundTasks": [{"taskId": "task-1"}]}),
            Some("run-1"),
        ),
        // The adapter resends the roster with no run ids; task-1 keeps run-1
        // and task-2 takes the event's run.
        folded(
            17,
            "provider-thread.updated",
            "2026-03-01T00:00:17Z",
            json!({"id": "pthread-1", "appThreadId": THREAD, "status": "ready", "pendingBackgroundTasks": [{"taskId": "task-1"}, {"taskId": "task-2"}]}),
            Some("run-2"),
        ),
        folded(
            18,
            "provider-turn.updated",
            "2026-03-01T00:00:18Z",
            json!({"id": "turn-1", "tokenUsage": {"input": 10}}),
            None,
        ),
        folded(
            19,
            "provider-turn.updated",
            "2026-03-01T00:00:19Z",
            json!({"id": "turn-1", "status": "completed"}),
            None,
        ),
        folded(
            20,
            "runtime-request.updated",
            "2026-03-01T00:00:20Z",
            json!({"id": "request-1", "status": "pending"}),
            None,
        ),
        folded(
            21,
            "checkpoint-scope.created",
            "2026-03-01T00:00:21Z",
            json!({"id": "scope-1"}),
            None,
        ),
        folded(
            22,
            "checkpoint.captured",
            "2026-03-01T00:00:22Z",
            json!({"id": "checkpoint-1", "scopeId": "scope-1"}),
            None,
        ),
        // The rollback request lives in the outbox, so the fold adds no record.
        folded(
            23,
            "checkpoint.rollback-requested",
            "2026-03-01T00:00:23Z",
            json!({"scopeId": "scope-1", "checkpointId": "checkpoint-1", "requestedAt": "2026-03-01T00:00:23Z"}),
            None,
        ),
        folded(
            24,
            "context-handoff.updated",
            "2026-03-01T00:00:24Z",
            json!({"id": "handoff-1"}),
            None,
        ),
        folded(
            25,
            "context-transfer.created",
            "2026-03-01T00:00:25Z",
            json!({"id": "transfer-1"}),
            None,
        ),
        // `run.output-submitted` patches one field of one run.
        folded(
            26,
            "run.output-submitted",
            "2026-03-01T00:00:26Z",
            json!({"runId": "run-1", "output": {"value": 42, "submittedAt": "2026-03-01T00:00:26Z"}}),
            None,
        ),
        // A lifecycle write of the same run leaves `output` out, and
        // `preserveRunRecordedFields` keeps it.
        folded(
            27,
            "run.updated",
            "2026-03-01T00:00:27Z",
            json!({"id": "run-1", "ordinal": 1, "status": "completed"}),
            None,
        ),
        // A reorder keeps the orchestrator's own activity time, which the
        // payload carries rather than the event.
        folded(
            28,
            "thread.active-reordered",
            "2026-03-01T00:00:28Z",
            thread_record("2026-02-28T00:00:00Z"),
            None,
        ),
        folded(
            29,
            "thread.pull-request-link-updated",
            "2026-03-01T00:00:29Z",
            json!({"host": "GitHub.com", "repository": "acme/app", "number": 2, "url": "https://x/2", "state": "merged"}),
            None,
        ),
        folded(
            30,
            "thread.visit-recorded",
            "2026-03-01T00:00:30Z",
            json!({"lastVisitedAt": "2026-03-01T00:00:30Z", "opens": opens!()}),
            None,
        ),
    ];
    assert_eq!(history.len(), 30);
    history
}

/// A hand-written history through `projector::fold`, covering every arm of
/// `applyToProjection` that is not a plain upsert: the three freshness groups,
/// the two run patches, the session removal, the preserved fields, the visit
/// merge and the pull-request link replacement.
#[test]
fn the_fold_replays_a_history_the_way_the_original_does() {
    let replayed = projector::fold(history());

    assert_eq!(replayed.runs.len(), 1);
    assert_eq!(replayed.attempts.len(), 1);
    assert_eq!(replayed.nodes.len(), 1, "a node upserts by id");
    assert_eq!(
        state::field(&replayed.nodes[0], "status"),
        Some("completed")
    );
    assert_eq!(replayed.turn_items.len(), 2);
    assert_eq!(replayed.messages.len(), 1);
    assert_eq!(replayed.plans.len(), 1);
    assert_eq!(replayed.checkpoint_scopes.len(), 1);
    assert_eq!(replayed.checkpoints.len(), 1);
    assert_eq!(replayed.context_handoffs.len(), 1);
    assert_eq!(replayed.context_transfers.len(), 1);
    assert_eq!(replayed.runtime_requests.len(), 1);

    // The detach removed one session and left the other.
    let sessions: Vec<&str> = replayed
        .provider_sessions
        .iter()
        .filter_map(state::record_id)
        .collect();
    assert_eq!(sessions, vec!["session-2"]);

    // `output` survived the lifecycle write, and the run's status moved.
    let run = replayed.run(&ids::RunId::new("run-1")).expect("the run");
    assert_eq!(run["output"]["value"], json!(42));
    assert_eq!(state::field(run, "status"), Some("completed"));

    let subagent = &replayed.subagents[0];
    assert_eq!(subagent["completionDelivery"], json!({"state": "pending"}));
    assert_eq!(state::field(subagent, "status"), Some("completed"));

    // A turn update with no usage keeps the usage it had.
    assert_eq!(
        replayed.provider_turns[0]["tokenUsage"],
        json!({"input": 10})
    );

    let thread = replayed.thread.as_ref().expect("the thread");
    assert_eq!(
        state::field(thread, "lastVisitedAt"),
        Some("2026-03-01T00:00:30Z")
    );
    assert_eq!(thread["opens"], opens!());

    let tasks = replayed
        .provider_threads
        .iter()
        .find(|record| state::record_id(record) == Some("pthread-1"))
        .and_then(|record| record["pendingBackgroundTasks"].as_array())
        .expect("the roster");
    assert_eq!(
        tasks[0]["runId"],
        json!("run-1"),
        "a known task keeps its run"
    );
    assert_eq!(
        tasks[1]["runId"],
        json!("run-2"),
        "a new task takes the event's run"
    );

    // The link whose key matched was replaced; the other was left alone.
    let links = thread["pullRequests"].as_array().expect("the links");
    assert_eq!(links.len(), 2);
    assert_eq!(links[0]["state"], Value::Null);
    assert_eq!(links[1]["state"], json!("merged"));

    // The reorder took the payload's time, and the two events after it are in
    // the group that moves no timestamp, so it is still the aggregate's.
    assert_eq!(replayed.updated_at.as_str(), "2026-02-28T00:00:00Z");
    assert!(!replayed.is_empty());
    assert!(!replayed.deleted());
    // Every run settled, but `request-1` is still pending.
    assert!(replayed.has_active_work());
}

/// `provider-thread.updated` points the thread row at the provider thread it
/// names, unless the row is a queued placeholder no adapter has opened. A
/// later `thread.*` event replaces the whole row, pointer included, which is
/// what the original does and why its producers write the row as it stands.
#[test]
fn the_active_provider_thread_follows_the_latest_opened_row() {
    let through_provider_threads = projector::fold(history().into_iter().take(17));
    let thread = through_provider_threads
        .thread
        .as_ref()
        .expect("the thread");
    assert_eq!(
        state::field(thread, "activeProviderThreadId"),
        Some("pthread-1"),
        "a queued placeholder is not the active provider thread"
    );

    let whole = projector::fold(history());
    let thread = whole.thread.as_ref().expect("the thread");
    assert_eq!(
        thread.get("activeProviderThreadId").and_then(Value::as_str),
        None,
        "the reorder replaced the row with a payload that carries no pointer"
    );
}

/// `thread.visited` and `thread.marked-unread` move no timestamp, and
/// `thread.deleted` leaves a foldable thread row with a `deletedAt` rather
/// than clearing the aggregate, which is what the original does and what a
/// purge effect needs.
#[test]
fn read_state_and_deletion_follow_the_original() {
    let mut deleted = thread_record("2026-03-01T00:00:01Z");
    deleted["deletedAt"] = json!("2026-03-01T00:00:09Z");
    let replayed = projector::fold(vec![
        folded(
            1,
            "thread.created",
            "2026-03-01T00:00:01Z",
            thread_record("2026-03-01T00:00:01Z"),
            None,
        ),
        folded(
            2,
            "run.created",
            "2026-03-01T00:00:02Z",
            json!({"id": "run-1", "ordinal": 1, "status": "running"}),
            None,
        ),
        folded(
            3,
            "thread.visited",
            "2026-03-01T00:00:08Z",
            thread_record("2026-03-01T00:00:01Z"),
            None,
        ),
    ]);
    assert_eq!(
        replayed.updated_at.as_str(),
        "2026-03-01T00:00:02Z",
        "a visit moves nothing"
    );
    assert!(replayed.has_active_work(), "run-1 is still running");
    assert!(replayed.latest_run().is_some());

    let replayed = projector::fold(vec![folded(
        1,
        "thread.deleted",
        "2026-03-01T00:00:09Z",
        deleted,
        None,
    )]);
    assert!(replayed.deleted());
    assert!(!replayed.is_empty(), "the row is still there to purge");
    assert_eq!(
        replayed.thread_id().as_ref().map(ids::ThreadId::as_str),
        Some(THREAD)
    );
}

// ------------------------------------------------------------- the write path

fn seeded_command(tag: &str, command_id: &str) -> command::ServerCommand {
    let variant = command::catalog().get(tag).expect("a declared command");
    let mut payload = payload_for(variant, false);
    payload["commandId"] = json!(command_id);
    command::ServerCommand::decode_internal(&payload).expect("decodes")
}

fn plan_with_one_event(now: &str) -> plan::Plan {
    let mut ids = ids::IdAllocator::seeded(["event-1"]);
    let base = event::EventBase::server(
        ids.next_event_id(),
        ids::ThreadId::new(THREAD),
        ids::Timestamp::new(now),
    );
    let kind = event::EventKind::parse("thread.archived").expect("a kind");
    plan::Plan::accepted().with_event(event::DomainEvent::new(
        base,
        kind,
        json!({"id": THREAD, "archivedAt": now}),
    ))
}

/// A client retries a dispatch after a dropped socket. The receipt is the
/// idempotency key, so the second dispatch of one command id must answer the
/// first's sequence and append nothing: a second turn would be a user-visible
/// bug and an unrecoverable one.
#[tokio::test]
async fn one_command_id_commits_once_and_then_replays() {
    let store = fake::MemoryStore::new();
    let command = seeded_command("thread.archive", "command-1");

    assert!(
        commit::replay(&store, &command)
            .await
            .expect("no error")
            .is_none(),
        "an unseen command id has no receipt"
    );

    let first = commit::commit_command(&store, &command, plan_with_one_event(NOW))
        .await
        .expect("commits");
    assert_eq!(first.sequence, 1);
    assert!(!first.replayed);
    assert_eq!(first.stored_events.len(), 1);
    assert_eq!(store.events().len(), 1);

    let again = commit::commit_command(&store, &command, plan_with_one_event(NOW))
        .await
        .expect("replays");
    assert!(again.replayed, "the second dispatch replayed the receipt");
    assert_eq!(again.sequence, first.sequence);
    assert_eq!(
        again.stored_events.len(),
        1,
        "read back from the log, not appended"
    );
    assert_eq!(store.events().len(), 1, "nothing was appended");

    let replayed = commit::replay(&store, &command).await.expect("no error");
    assert_eq!(replayed.expect("a receipt").sequence, 1);
}

/// A command the original accepts without writing anything still records a
/// receipt, at the log's current sequence. Without it, a replayed Stop would
/// settle work that appeared since.
#[tokio::test]
async fn a_command_that_writes_nothing_still_records_a_receipt() {
    let store = fake::MemoryStore::new();
    let first = seeded_command("thread.archive", "command-1");
    commit::commit_command(&store, &first, plan_with_one_event(NOW))
        .await
        .expect("commits");

    let settle = seeded_command("thread.settle", "command-2");
    let accepted = plan::Plan::accepted();
    assert!(accepted.is_receipt_only());
    let result = commit::commit_command(&store, &settle, accepted)
        .await
        .expect("commits");
    assert_eq!(result.sequence, 1, "the log's current sequence");
    assert!(result.stored_events.is_empty());
    assert_eq!(store.events().len(), 1);

    let replayed = commit::replay(&store, &settle)
        .await
        .expect("no error")
        .expect("a receipt");
    assert!(replayed.replayed);
    assert_eq!(replayed.sequence, 1);
    assert!(replayed.stored_events.is_empty());
}

#[tokio::test]
async fn a_rejected_command_id_is_rejected_the_same_way_again() {
    let store = fake::MemoryStore::new();
    let command = seeded_command("thread.archive", "command-1");
    let rejection = errors::Rejection::ThreadAlreadyExists {
        command_id: command.command_id().clone(),
        thread_id: ids::ThreadId::new(THREAD),
    };
    commit::record_rejection(&store, &command, &rejection)
        .await
        .expect("records");

    let refused = commit::replay(&store, &command).await.expect_err("refused");
    match &refused {
        errors::Rejection::CommandPreviouslyRejected { detail, .. } => {
            assert_eq!(detail, &rejection.message());
        }
        other => panic!("expected a previous rejection, got {other:?}"),
    }
    assert_eq!(refused.tag(), "OrchestratorCommandPreviouslyRejectedError");
}

/// A receipt proves execution for the thread it was recorded against, so the
/// same command id on another aggregate is a conflict rather than a replay.
#[tokio::test]
async fn a_command_id_reused_on_another_thread_is_a_conflict() {
    let store = fake::MemoryStore::new();
    let first = seeded_command("thread.archive", "command-1");
    commit::commit_command(&store, &first, plan_with_one_event(NOW))
        .await
        .expect("commits");

    let mut payload = first.to_payload();
    payload["threadId"] = json!("thread-2");
    let elsewhere = command::ServerCommand::decode_internal(&payload).expect("decodes");
    let refused = commit::replay(&store, &elsewhere)
        .await
        .expect_err("refused");
    match refused {
        errors::Rejection::CommandIdConflict {
            receipt_thread_id,
            command_thread_id,
            ..
        } => {
            assert_eq!(receipt_thread_id.as_str(), THREAD);
            assert_eq!(command_thread_id.as_str(), "thread-2");
        }
        other => panic!("expected a conflict, got {other:?}"),
    }
}

/// An effect carries the original's deterministic id, so a replayed command
/// converges on one outbox row, and a plan's `cancel_unsettled` reaches the
/// store with the kinds it names.
#[tokio::test]
async fn a_commit_enqueues_effects_once_and_cancels_what_the_plan_names() {
    let store = fake::MemoryStore::new();
    let kind = effect::EffectKind::parse("checkpoint.capture").expect("a kind");
    let command = seeded_command("thread.archive", "command-1");
    let pending = effect::PendingEffect::deterministic(
        command.command_id().clone(),
        ids::ThreadId::new(THREAD),
        effect::EffectRequest::new(kind, Map::new()),
    );
    let queued = plan_with_one_event(NOW).with_effect(pending.clone());
    commit::commit_command(&store, &command, queued)
        .await
        .expect("commits");
    assert_eq!(store.enqueued().len(), 1);
    assert_eq!(store.enqueued()[0].id, pending.id);

    let interrupt = effect::EffectKind::parse("provider-turn.interrupt").expect("a kind");
    let stop = seeded_command("thread.stop", "command-2");
    let mut cancelling = plan_with_one_event("2026-03-01T13:00:00.000Z");
    cancelling.cancel_unsettled = Some(effect::CancelUnsettled {
        effect_kinds: vec![kind, interrupt],
        reason: "the thread stopped".to_owned(),
    });
    commit::commit_command(&store, &stop, cancelling)
        .await
        .expect("commits");
    assert_eq!(
        store.cancellations(),
        vec![
            (ids::ThreadId::new(THREAD), "checkpoint.capture".to_owned()),
            (
                ids::ThreadId::new(THREAD),
                "provider-turn.interrupt".to_owned()
            ),
        ]
    );
    assert!(store.enqueued().is_empty(), "the capture was cancelled");
}

/// `acceptedAt` is the last event's own time, so a replay reads the instant the
/// events carry rather than the moment of the retry.
#[tokio::test]
async fn the_receipt_takes_the_last_events_time() {
    let store = fake::MemoryStore::new();
    let command = seeded_command("thread.archive", "command-1");
    commit::commit_command(&store, &command, plan_with_one_event(NOW))
        .await
        .expect("commits");
    let receipt = store
        .receipt(command.command_id())
        .await
        .expect("no error")
        .expect("a receipt");
    assert_eq!(receipt.accepted_at.as_str(), NOW);
    assert_eq!(receipt.status, store::ReceiptStatus::Accepted);
    assert_eq!(receipt.command_type, "thread.archive");
}

#[tokio::test]
async fn the_store_answers_a_seeded_aggregate_and_its_committed_events() {
    let store = fake::MemoryStore::new();
    let mut subscriber = store.subscribe_committed();
    store.seed(&[
        folded(1, "thread.created", NOW, thread_record(NOW), None).event,
        folded(
            2,
            "run.created",
            NOW,
            json!({"id": "run-1", "ordinal": 1, "status": "running"}),
            None,
        )
        .event,
    ]);
    let loaded = store
        .load_state(&ids::ThreadId::new(THREAD), &state::StateFilter::default())
        .await
        .expect("loads");
    assert_eq!(loaded.runs.len(), 1);
    assert!(loaded.has_active_work());
    assert_eq!(store.latest_sequence(None).await.expect("reads"), 2);

    let elsewhere = store
        .load_state(
            &ids::ThreadId::new("thread-2"),
            &state::StateFilter::default(),
        )
        .await
        .expect("loads");
    assert!(elsewhere.is_empty(), "another thread's aggregate is empty");

    let command = seeded_command("thread.archive", "command-1");
    commit::commit_command(&store, &command, plan_with_one_event(NOW))
        .await
        .expect("commits");
    let published = subscriber.try_recv().expect("a committed event");
    assert_eq!(published.sequence, 3);
    assert_eq!(published.event.kind.as_str(), "thread.archived");

    let by_command = store
        .read_events(&event::EventQuery {
            command_id: Some(command.command_id().clone()),
            ..event::EventQuery::default()
        })
        .await
        .expect("reads");
    assert_eq!(by_command.len(), 1);
}

// -------------------------------------------------------------- the scaffold

/// Every declared command is routed to exactly one slice, and every routed
/// command is declared. A command added to the contracts fails here, by name,
/// rather than falling through a default arm into silence.
#[test]
fn the_routing_table_covers_the_command_catalog_exactly() {
    let routed: BTreeSet<&str> = dispatch::ROUTING.iter().map(|(tag, _)| *tag).collect();
    assert_eq!(
        routed.len(),
        dispatch::ROUTING.len(),
        "a command is routed twice"
    );
    let declared: BTreeSet<&str> = command::catalog().tags().collect();
    assert_eq!(
        routed.difference(&declared).collect::<Vec<_>>(),
        Vec::<&&str>::new(),
        "routed but not declared"
    );
    assert_eq!(
        declared.difference(&routed).collect::<Vec<_>>(),
        Vec::<&&str>::new(),
        "declared but not routed"
    );
    for tag in declared {
        assert!(dispatch::owner(tag).is_some(), "{tag} has no slice");
    }
    assert_eq!(dispatch::owner("thread.explode"), None);
}

/// The engine owns `orchestration.dispatchCommand` outright: a command whose
/// slice is not ported is refused with `Unsupported` instead of falling
/// through to a lane that never answers. The other slice tags stay unclaimed
/// until their slice lands.
#[tokio::test]
async fn dispatch_command_is_owned_and_unported_commands_are_refused() {
    assert!(orch_engine::owns(orch_engine::DISPATCH_COMMAND));
    for tag in [
        "orchestration.launchThread",
        "orchestration.forceStopThread",
        "orchestration.stopWorkflow",
        "orchestration.subscribeThread",
        "orchestration.subscribeShell",
        "orchestration.subscribeCommandOutput",
        "orchestration.subscribePromptSuggestion",
        "orchestration.searchThreadStream",
        "workflows.answer",
        "threadHandoff.options",
        "orchestration.getThreadProjection",
    ] {
        assert!(!orch_engine::owns(tag), "{tag} is claimed");
    }

    let dir = tempfile::tempdir().unwrap();
    let context = Lane {
        state_dir: dir.path().to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate", "orchestration:read"]);
    let payload = json!({"type": "thread.archive", "commandId": "c", "threadId": THREAD});
    assert!(
        orch_engine::dispatch(&context, "orchestration.launchThread", &payload)
            .await
            .is_none()
    );
    let Some(Dispatch::Failure(error)) =
        orch_engine::dispatch(&context, orch_engine::DISPATCH_COMMAND, &payload).await
    else {
        panic!("dispatchCommand must answer");
    };
    assert_eq!(error["_tag"], "OrchestrationV2DispatchCommandError");
    assert_eq!(error["commandType"], "thread.archive");

    // The not-yet-implemented slices remain inert. Implemented pure decisions
    // are tested separately; their presence must not activate the RPC above.
    for variant in command::catalog().variants().filter(|variant| {
        matches!(
            dispatch::owner(variant.tag),
            Some(
                dispatch::Slice::Checkpoint
                    | dispatch::Slice::Handoff
                    | dispatch::Slice::Delegate
                    | dispatch::Slice::Fork
                    | dispatch::Slice::Guest
            )
        ) && !orch_engine::handoff::OWNED_COMMANDS.contains(&variant.tag)
    }) {
        let command = seeded_command(variant.tag, "command-1");
        let mut allocator = ids::IdAllocator::random();
        let empty = state::ThreadState::default();
        let policy = decider::RuntimePolicy::default();
        let decided = dispatch::decide(decider::DecideInput {
            state: &empty,
            command: &command,
            now: ids::Timestamp::new(NOW),
            ids: &mut allocator,
            policy: &policy,
        });
        assert!(decided.is_none(), "{} decided", variant.tag);
    }
}

/// An id allocator is how a decider stays pure, and a seeded one is how a
/// slice's test pins a full event sequence.
#[test]
fn a_seeded_allocator_hands_out_the_ids_a_test_pinned() {
    let mut allocator = ids::IdAllocator::seeded(["event-1", "run-1"]);
    assert_eq!(allocator.next_event_id().as_str(), "event-1");
    assert_eq!(allocator.next_run_id().as_str(), "run-1");
    // Past the end it falls back to a uuid, so a test that under-seeded fails
    // on the id it did not pin rather than panicking elsewhere.
    let fresh = allocator.next_node_id();
    assert_eq!(fresh.as_str().len(), 36);
    assert_eq!(allocator.issued(), 3);
    assert!(ids::Timestamp::now().as_str().ends_with('Z'));
}

/// Until Dot registers an adapter the registry is empty, and a provider-bound
/// command refuses with the original's lookup error rather than panicking.
#[tokio::test]
async fn the_provider_registry_is_empty_until_an_adapter_registers() {
    let registry = provider_registry::ProviderRegistry::new();
    let instance = ids::ProviderInstanceId::new("claude");
    let missing = registry.get(&instance).err().expect("nothing registered");
    assert_eq!(
        missing.to_wire()["_tag"],
        json!("ProviderAdapterRegistryLookupError")
    );
    assert!(missing.message().contains("claude"));
    assert!(registry.list().is_empty());
    let retired = provider_registry::ProviderRegistry::new()
        .get(&ids::ProviderInstanceId::new("grok"))
        .err()
        .expect("nothing registered");
    assert!(
        retired.message().contains("retired"),
        "the retired Grok integration has its own message"
    );

    let adapter = Arc::new(
        fake::FakeAdapter::new("claude", "claude-code")
            .with_capabilities(Map::from_iter([("steer".to_owned(), json!(true))]))
            .with_script(vec![fake::event(
                "turn.terminal",
                json!({"driver": "claude-code", "status": "completed"}),
            )]),
    );
    let calls = adapter.calls();
    registry.register(adapter);
    let adapter = registry.get(&instance).expect("registered");
    assert_eq!(adapter.driver(), "claude-code");
    assert!(!adapter.checks_version_at_handshake());
    assert_eq!(
        adapter.capabilities().await.expect("capabilities")["steer"],
        json!(true)
    );

    let session = adapter
        .open_session(provider::OpenSessionInput {
            thread_id: ids::ThreadId::new(THREAD),
            provider_session_id: ids::ProviderSessionId::new("session-1"),
            model_selection: Map::new(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .expect("opens");
    let mut events = session.subscribe();
    session
        .start_turn(turn_input())
        .await
        .expect("the turn starts");
    let published = events.try_recv().expect("the script played");
    assert_eq!(published.kind.as_str(), "turn.terminal");
    assert!(session.can_resume_after_restart());
    assert!(!session.background_tasks_end_with_process());
    // An optional member the fake does not implement stays `None`, which is
    // how the engine reads "the capability is not advertised".
    assert!(
        session
            .inject_history(provider::HistoryInput {
                provider_thread: json!({}),
                messages: Vec::new(),
                context: String::new(),
            })
            .is_none()
    );
    assert_eq!(calls.names(), vec!["open_session", "start_turn"]);

    registry.retire(&instance);
    assert!(registry.get(&instance).is_err());
}

/// A reactor turns a committed event into a follow-up command. The trait ships
/// this wave and the six reactors do not, which is a recorded refusal.
#[test]
fn no_reactor_runs_this_wave() {
    assert!(t3_native_server::services::orch_engine::reactor::reactors().is_empty());
}

// ----------------------------------------------------------------- the wire

/// `ws.ts` line 2020 answers `{ sequence }` and nothing else, and wraps every
/// failure in `OrchestrationV2DispatchCommandError` rather than putting an
/// `OrchestratorV2Error` on the wire.
#[test]
fn the_dispatch_reply_is_a_sequence_or_a_wrapped_failure() {
    let command = seeded_command("thread.archive", "command-1");
    let success = orch_engine::command_reply(
        &command,
        Ok(commit::DispatchResult {
            sequence: 42,
            stored_events: Vec::new(),
            replayed: false,
        }),
    );
    match success {
        Dispatch::Success(value) => assert_eq!(value, json!({"sequence": 42})),
        _ => panic!("expected a success"),
    }

    let failure = orch_engine::command_reply(
        &command,
        Err(errors::Rejection::SubagentThreadReadOnly {
            command_id: command.command_id().clone(),
            thread_id: ids::ThreadId::new(THREAD),
        }),
    );
    match failure {
        Dispatch::Failure(error) => {
            assert_eq!(error["_tag"], json!("OrchestrationV2DispatchCommandError"));
            assert_eq!(error["commandId"], json!("command-1"));
            assert_eq!(error["commandType"], json!("thread.archive"));
            assert!(
                error["message"]
                    .as_str()
                    .expect("a message")
                    .contains("subagent")
            );
            assert_eq!(error["detail"], error["message"]);
            assert!(error.get("cause").is_none(), "a Defect is not on the wire");
        }
        _ => panic!("expected a failure"),
    }
}

/// `userFacingDispatchErrorMessage` drops a message that starts with one of
/// its generic dispatch prefixes, so those two rejections carry no detail and
/// the reply falls back to `ws.ts`'s own message.
#[test]
fn a_generic_rejection_carries_no_detail() {
    let command = seeded_command("thread.archive", "command-1");
    for rejection in [
        errors::Rejection::Dispatch {
            command_id: command.command_id().clone(),
            command_type: command.type_tag().to_owned(),
        },
        errors::Rejection::ProviderAdapter {
            command_id: command.command_id().clone(),
            provider_instance_id: ids::ProviderInstanceId::new("claude"),
        },
    ] {
        assert_eq!(rejection.user_facing_detail(), None, "{}", rejection.tag());
        let error = rejection.to_dispatch_error(command.command_id(), command.type_tag());
        assert_eq!(error["message"], json!(errors::DISPATCH_FALLBACK_MESSAGE));
        assert!(error.get("detail").is_none());
    }
}

/// `RUNTIME_MODE_RANK` least privileged first, so `Ord` answers
/// `isRuntimeModeAbove`, which is what the ceiling refusal turns on.
#[test]
fn the_runtime_mode_ceiling_ranks_the_modes_as_the_original_does() {
    use errors::RuntimeMode::{ApprovalRequired, Auto, AutoAcceptEdits, FullAccess};
    assert!(ApprovalRequired < AutoAcceptEdits && AutoAcceptEdits < Auto && Auto < FullAccess);
    assert!(FullAccess.is_above(Some(Auto)));
    assert!(!Auto.is_above(Some(Auto)));
    assert!(!FullAccess.is_above(None), "no ceiling allows every mode");
    assert_eq!(errors::DEFAULT_RUNTIME_MODE, FullAccess);
    for mode in [ApprovalRequired, AutoAcceptEdits, Auto, FullAccess] {
        assert_eq!(errors::RuntimeMode::parse(mode.as_str()), Some(mode));
    }
    assert_eq!(errors::RuntimeMode::parse("yolo"), None);
    assert_eq!(
        errors::InteractionMode::parse("plan"),
        Some(errors::InteractionMode::Plan)
    );
}

/// The payloads and replies `tools/verify-orch-core.mjs` decodes with the
/// original schemas. Set `T3_UPDATE_FIXTURES=1` to rewrite the file after an
/// intended change.
const FIXTURE_FILE: &str = "orch-core-wire.json";

/// Commands whose every field this test can fill with a value the original
/// schema accepts, so the pinned payload is decodable by
/// `OrchestrationV2Command` itself rather than only by this port's envelope.
/// The deep ones (`thread.create`, `message.dispatch`) belong to the slice
/// that implements them, with its own fixture.
fn pinned_command_payloads() -> Vec<(&'static str, Value)> {
    vec![
        (
            "thread.archive",
            json!({"commandId": "command-1", "threadId": THREAD}),
        ),
        (
            "thread.unarchive",
            json!({"commandId": "command-2", "threadId": THREAD}),
        ),
        (
            "thread.delete",
            json!({"commandId": "command-3", "threadId": THREAD, "onlyIfUnused": true}),
        ),
        (
            "thread.stop",
            json!({"commandId": "command-4", "threadId": THREAD, "reason": "the user asked", "stopDelegatedTasks": true}),
        ),
        (
            "thread.snooze",
            json!({"commandId": "command-5", "threadId": THREAD, "snoozedUntil": "2026-03-02T12:00:00.000Z"}),
        ),
        // `reason` here is a closed literal, not free text.
        (
            "thread.unsnooze",
            json!({"commandId": "command-6", "threadId": THREAD, "reason": "user"}),
        ),
        (
            "thread.pin",
            json!({"commandId": "command-7", "threadId": THREAD, "orderKey": "a0"}),
        ),
        (
            "thread.unpin",
            json!({"commandId": "command-8", "threadId": THREAD}),
        ),
        (
            "thread.auto-settle.set",
            json!({"commandId": "command-9", "threadId": THREAD, "enabled": false}),
        ),
        (
            "thread.tag.set",
            json!({"commandId": "command-10", "threadId": THREAD, "tag": "review", "tagged": true}),
        ),
        (
            "thread.mark-unread",
            json!({"commandId": "command-11", "threadId": THREAD}),
        ),
        (
            "thread.runtime-mode.set",
            json!({"commandId": "command-12", "threadId": THREAD, "runtimeMode": "approval-required"}),
        ),
        (
            "thread.interaction-mode.set",
            json!({"commandId": "command-13", "threadId": THREAD, "interactionMode": "plan"}),
        ),
        (
            "run.interrupt",
            json!({"commandId": "command-14", "threadId": THREAD, "runId": "run-1", "reason": "the user asked", "holdQueue": true}),
        ),
        (
            "queued-run.cancel",
            json!({"commandId": "command-15", "threadId": THREAD, "runId": "run-1"}),
        ),
        (
            "queue.resume",
            json!({"commandId": "command-16", "threadId": THREAD}),
        ),
        (
            "subagent.stop",
            json!({"commandId": "command-17", "threadId": THREAD, "runId": "run-1", "subagentId": "subagent-1"}),
        ),
        (
            "checkpoint.rollback",
            json!({"commandId": "command-18", "threadId": THREAD, "scopeId": "scope-1", "checkpointId": "checkpoint-1", "restoreFiles": true}),
        ),
        (
            "provider-session.detach",
            json!({"commandId": "command-19", "threadId": THREAD, "providerSessionId": "session-1", "reason": "handed off"}),
        ),
        (
            "thread.user-input.dismiss",
            json!({"commandId": "command-20", "threadId": THREAD, "requestId": "request-1"}),
        ),
    ]
}

/// Stored events whose payload is small enough to pin whole, so the file is
/// decodable by `OrchestrationV2StoredEvent`. The records behind the other 46
/// event types are each a slice's to pin with the decider that writes them.
fn pinned_stored_events() -> Vec<event::StoredEvent> {
    vec![
        folded(
            1,
            "thread.visit-recorded",
            NOW,
            json!({"lastVisitedAt": NOW, "opens": opens!()}),
            None,
        ),
        folded(
            2,
            "provider-session.detached",
            NOW,
            json!({"providerSessionId": "session-1", "detachedAt": NOW, "reason": "handed off"}),
            None,
        ),
        folded(
            3,
            "checkpoint.rollback-requested",
            NOW,
            json!({"scopeId": "scope-1", "checkpointId": "checkpoint-1", "requestedAt": NOW}),
            None,
        ),
        event::StoredEvent {
            // A provider-raised event carries no command id and an explicit
            // null on the wire.
            command_id: None,
            ..folded(
                4,
                "run.output-submitted",
                NOW,
                json!({"runId": "run-1", "output": {"value": {"ok": true}, "submittedAt": NOW}}),
                Some("run-1"),
            )
        },
    ]
}

#[test]
fn the_pinned_wire_samples_are_up_to_date() {
    let mut samples = Map::new();

    // Every pinned payload is one this port's envelope accepts too, keyed on
    // the aggregate the original's switch names.
    for (tag, body) in pinned_command_payloads() {
        let mut payload = body.as_object().cloned().expect("an object");
        payload.insert("type".to_owned(), json!(tag));
        let payload = Value::Object(payload);
        let decoded = command::ServerCommand::decode_client(&payload)
            .unwrap_or_else(|error| panic!("{tag}: {}", error.0));
        assert_eq!(decoded.type_tag(), tag);
        assert_eq!(decoded.to_payload(), payload);
        samples.insert(
            format!("dispatchCommand.payload.{tag}"),
            json!({
                "method": "orchestration.dispatchCommand",
                "kind": "payload",
                "reply": payload,
            }),
        );
    }

    let command = seeded_command("thread.archive", "command-1");
    let success = orch_engine::command_reply(
        &command,
        Ok(commit::DispatchResult {
            sequence: 7,
            stored_events: Vec::new(),
            replayed: false,
        }),
    );
    let Dispatch::Success(success) = success else {
        panic!("expected a success");
    };
    samples.insert(
        "dispatchCommand.success".to_owned(),
        json!({
            "method": "orchestration.dispatchCommand",
            "kind": "success",
            "reply": success,
        }),
    );

    // One wrapped failure that carries a detail, and one that does not.
    for (name, rejection) in [
        (
            "readOnly",
            errors::Rejection::SubagentThreadReadOnly {
                command_id: command.command_id().clone(),
                thread_id: ids::ThreadId::new(THREAD),
            },
        ),
        (
            "generic",
            errors::Rejection::Dispatch {
                command_id: command.command_id().clone(),
                command_type: command.type_tag().to_owned(),
            },
        ),
    ] {
        let Dispatch::Failure(error) = orch_engine::command_reply(&command, Err(rejection)) else {
            panic!("expected a failure");
        };
        samples.insert(
            format!("dispatchCommand.error.{name}"),
            json!({
                "method": "orchestration.dispatchCommand",
                "kind": "error",
                "reply": error,
            }),
        );
    }

    // The engine's own rejection shapes, which reach a client only wrapped,
    // and the stored events, which reach one through a subscription. Neither
    // is a `WsRpcGroup` reply, so the node check decodes each against the
    // schema that owns it.
    samples.insert(
        "orchestratorErrors".to_owned(),
        json!({
            "schema": "OrchestratorV2Error",
            "kind": "errors",
            "reply": rejection_samples(command.command_id()),
        }),
    );
    samples.insert(
        "storedEvents".to_owned(),
        json!({
            "schema": "OrchestrationV2StoredEvent",
            "kind": "events",
            "reply": pinned_stored_events()
                .iter()
                .map(event::StoredEvent::to_wire)
                .collect::<Vec<_>>(),
        }),
    );

    let pinned = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(samples)).expect("pretty JSON")
    );
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(FIXTURE_FILE);
    if std::env::var("T3_UPDATE_FIXTURES").is_ok() {
        std::fs::write(&path, &pinned).expect("the fixture");
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        committed, pinned,
        "fixtures/{FIXTURE_FILE} is out of date; rerun with T3_UPDATE_FIXTURES=1"
    );
}

/// One wire sample per `OrchestratorV2Error` member, so the node check can hold
/// each `_tag` and field list against the original's declarations.
fn rejection_samples(command_id: &ids::CommandId) -> Vec<Value> {
    let thread_id = ids::ThreadId::new(THREAD);
    let command_type = "thread.archive".to_owned();
    let rejections = vec![
        errors::Rejection::Dispatch {
            command_id: command_id.clone(),
            command_type: command_type.clone(),
        },
        errors::Rejection::ThreadAlreadyExists {
            command_id: command_id.clone(),
            thread_id: thread_id.clone(),
        },
        errors::Rejection::CommandRejected {
            command_id: command_id.clone(),
            command_type: command_type.clone(),
        },
        errors::Rejection::Projection {
            thread_id: thread_id.clone(),
        },
        errors::Rejection::DomainEventStream,
        errors::Rejection::ProviderAdapter {
            command_id: command_id.clone(),
            provider_instance_id: ids::ProviderInstanceId::new("claude"),
        },
        errors::Rejection::CommandPreviouslyRejected {
            command_id: command_id.clone(),
            command_type: command_type.clone(),
            detail: "Thread thread-1 already exists. Use a new thread id.".to_owned(),
        },
        errors::Rejection::CommandIdConflict {
            command_id: command_id.clone(),
            command_type: command_type.clone(),
            receipt_thread_id: thread_id.clone(),
            command_thread_id: ids::ThreadId::new("thread-2"),
        },
        errors::Rejection::SubagentThreadReadOnly {
            command_id: command_id.clone(),
            thread_id: thread_id.clone(),
        },
        errors::Rejection::ThreadMoved {
            command_id: command_id.clone(),
            thread_id: thread_id.clone(),
            label: "the laptop".to_owned(),
            state: errors::MovedState::Departed,
        },
        errors::Rejection::ThreadAboveModeLimit {
            command_id: command_id.clone(),
            thread_id: thread_id.clone(),
            mode: errors::ModeKind::Runtime,
            runtime_mode: errors::RuntimeMode::FullAccess,
            interaction_mode: errors::InteractionMode::Default,
        },
        errors::Rejection::ProviderSelectionBusy {
            command_id: command_id.clone(),
            thread_id: thread_id.clone(),
        },
        errors::Rejection::RuntimeModeAboveCeiling {
            command_id: command_id.clone(),
            thread_id,
            refused: errors::CeilingRefusal::Turn,
            runtime_mode: errors::RuntimeMode::FullAccess,
            max_runtime_mode: errors::RuntimeMode::Auto,
            organization: "Acme".to_owned(),
        },
    ];
    // 13 `Schema.TaggedError` classes, each sampled once.
    let tags: BTreeSet<&str> = rejections.iter().map(errors::Rejection::tag).collect();
    assert_eq!(tags.len(), 13, "one sample per OrchestratorV2Error member");
    rejections
        .iter()
        .map(|rejection| {
            let wire = rejection.to_wire();
            assert!(!rejection.message().is_empty(), "{}", rejection.tag());
            wire
        })
        .collect()
}

/// The least a fake session needs to start a turn.
fn turn_input() -> provider::TurnInput {
    provider::TurnInput {
        thread_id: ids::ThreadId::new(THREAD),
        run_id: ids::RunId::new("run-1"),
        run_ordinal: 1,
        provider_turn_ordinal: 1,
        attempt_id: ids::RunAttemptId::new("attempt-1"),
        root_node_id: ids::NodeId::new("node-1"),
        app_thread: json!({"id": THREAD}),
        provider_thread: json!({"id": "pthread-1"}),
        message: json!({"id": "message-1", "text": "hi"}),
        model_selection: Map::new(),
        runtime_policy: Map::new(),
        rest: Map::new(),
    }
}
