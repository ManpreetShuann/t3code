use serde_json::json;

use t3_native_server::services::orch_engine::{
    checkpoint_intent::checkpoint_capture_effect,
    effect::{PendingEffect, Recovery},
    errors::Decoded,
    ids::{CheckpointScopeId, CommandId, EffectId, RunId, ThreadId},
    run_completion::CheckpointCaptureIntent,
};

fn intent() -> CheckpointCaptureIntent {
    CheckpointCaptureIntent {
        id: EffectId::new("effect:checkpoint.capture:run-1"),
        command_id: CommandId::new("command:effect:checkpoint.capture:run-1"),
        thread_id: ThreadId::new("thread-1"),
        request: json!({"type":"checkpoint.capture", "runId":"run-1", "scopeId":"scope-1"}),
    }
}

fn convert(intent: &CheckpointCaptureIntent) -> Decoded<PendingEffect> {
    checkpoint_capture_effect(
        intent,
        &ThreadId::new("thread-1"),
        &RunId::new("run-1"),
        &CheckpointScopeId::new("scope-1"),
    )
}

#[test]
fn builds_pinned_immediate_replay_safe_checkpoint_effect() {
    let intent = intent();
    let effect = convert(&intent).unwrap();
    assert_eq!(effect.id, intent.id);
    assert_eq!(effect.command_id, intent.command_id);
    assert_eq!(effect.thread_id, intent.thread_id);
    assert_eq!(effect.request.to_wire(), intent.request);
    assert_eq!(effect.request.kind.recovery(), Recovery::ReplaySafe);
    assert_eq!(effect.available_at, None);
    assert_eq!(convert(&intent).unwrap(), effect);
}

#[test]
fn rejects_mismatched_ids_and_noncanonical_request_shape() {
    let mut invalid = vec![];
    let new_id = EffectId::new("effect:command:effect:checkpoint.capture:run-1:checkpoint.capture");
    invalid.push(CheckpointCaptureIntent {
        id: new_id,
        ..intent()
    });
    invalid.push(CheckpointCaptureIntent {
        command_id: CommandId::new("enclosing-command"),
        ..intent()
    });
    invalid.push(CheckpointCaptureIntent {
        thread_id: ThreadId::new("thread-other"),
        ..intent()
    });
    for request in [
        json!(null),
        json!({"type":"checkpoint.capture", "runId":"run-1"}),
        json!({"type":"checkpoint.capture", "runId":"run-1", "scopeId":"scope-other"}),
        json!({"type":"checkpoint.capture", "runId":"run-other", "scopeId":"scope-1"}),
        json!({"type":"checkpoint.capture", "runId":1, "scopeId":"scope-1"}),
        json!({"type":"checkpoint.capture", "runId":"run-1", "scopeId":"scope-1", "availableAt":null}),
        json!({"type":"checkpoint.rollback", "runId":"run-1", "scopeId":"scope-1"}),
    ] {
        invalid.push(CheckpointCaptureIntent {
            request,
            ..intent()
        });
    }
    for bad in invalid {
        assert!(convert(&bad).is_err(), "{bad:?}");
    }
}

#[test]
fn caller_binding_is_independent_of_the_intent_and_must_contain_canonical_ids() {
    for (thread, run, scope) in [
        ("thread-2", "run-1", "scope-1"),
        ("thread-1", "run-2", "scope-1"),
        ("thread-1", "run-1", "scope-2"),
    ] {
        assert!(
            checkpoint_capture_effect(
                &intent(),
                &ThreadId::new(thread),
                &RunId::new(run),
                &CheckpointScopeId::new(scope),
            )
            .is_err()
        );
    }

    for run in ["", " run", "run\u{feff}", "run\0x"] {
        let internally_consistent = CheckpointCaptureIntent {
            id: EffectId::new(format!("effect:checkpoint.capture:{run}")),
            command_id: CommandId::new(format!("command:effect:checkpoint.capture:{run}")),
            request: json!({"type":"checkpoint.capture", "runId":run, "scopeId":"scope-1"}),
            ..intent()
        };
        assert!(
            checkpoint_capture_effect(
                &internally_consistent,
                &ThreadId::new("thread-1"),
                &RunId::new(run),
                &CheckpointScopeId::new("scope-1"),
            )
            .is_err()
        );
    }
}
