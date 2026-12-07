//! Pure admission planning for another generated ACP turn on a reusable
//! root thread. A SQLite caller must prove the predecessor and allocate the
//! next ordinals in the same transaction that applies this plan.

use serde_json::{Map, Value, json};

use super::{
    errors::Invalid,
    first_send::{FIXTURE_CWD, FirstSendIds, FirstSendPlan, plan_first_send_in_cwd},
    ids::{IdAllocator, RunId, Timestamp},
    ordinary_text_dispatch::OrdinaryTextDispatch,
};

const MAX_ORDINAL: u64 = 9_007_199_254_740_991;

/// The exact prior run, existing idle provider binding and next item ordinal
/// supplied by the transaction. These inputs are not proof by themselves.
pub struct ContinuationPredecessor<'a> {
    pub run: &'a RunId,
    pub ordinal: u64,
    pub provider: &'a Value,
    pub item_ordinal: u64,
}

/// Reuse the established ordinary dispatch event shape and scoped Start
/// effect, while retaining the idle provider's existing native continuity.
/// The run and thread item ordinals advance independently; the new run's
/// first attempt and the root checkpoint scope start at one and zero.
pub fn plan_continuation(
    dispatch: &OrdinaryTextDispatch<'_>,
    target: FirstSendIds<'_>,
    predecessor: ContinuationPredecessor<'_>,
    model: &Map<String, Value>,
    now: &Timestamp,
    event_ids: &mut IdAllocator,
) -> Result<FirstSendPlan, Invalid> {
    plan_continuation_in_cwd(
        dispatch,
        target,
        predecessor,
        model,
        now,
        event_ids,
        FIXTURE_CWD,
    )
}

/// The exact canonical acquired working directory must come from a
/// previously verified bound predecessor, never the successor's input.
pub(super) fn plan_continuation_in_cwd(
    dispatch: &OrdinaryTextDispatch<'_>,
    target: FirstSendIds<'_>,
    predecessor: ContinuationPredecessor<'_>,
    model: &Map<String, Value>,
    now: &Timestamp,
    event_ids: &mut IdAllocator,
    cwd: &str,
) -> Result<FirstSendPlan, Invalid> {
    let ContinuationPredecessor {
        run,
        ordinal,
        provider,
        item_ordinal,
    } = predecessor;
    let next_ordinal = ordinal
        .checked_add(1)
        .filter(|next| (2..=MAX_ORDINAL).contains(next))
        .ok_or_else(refused)?;
    if !canonical_id(run.as_str())
        || run == target.run
        || !(next_ordinal..=MAX_ORDINAL).contains(&item_ordinal)
        || provider.get("firstRunOrdinal").and_then(Value::as_u64) != Some(1)
        || provider.get("lastRunOrdinal").and_then(Value::as_u64) != Some(ordinal)
        || !existing_provider(provider)
    {
        return Err(refused());
    }

    // First-send's pure constructor is reused only for the shared event
    // shapes and validation. Its fresh-provider payload is never persisted
    // for a continuation. Keep the original binding and creation time:
    // pinned ordinary dispatch updates the reused thread's last ordinal and
    // timestamp without resetting its native reference or idle state.
    let mut template = provider.clone();
    template["firstRunOrdinal"] = Value::Null;
    template["lastRunOrdinal"] = Value::Null;
    let mut plan = plan_first_send_in_cwd(dispatch, target, &template, model, now, event_ids, cwd)?;
    let mut next_provider = provider.clone();
    next_provider["lastRunOrdinal"] = json!(next_ordinal);
    next_provider["updatedAt"] = json!(now);
    plan.events[0].payload = next_provider;
    plan.events[1].payload["ordinal"] = json!(next_ordinal);
    plan.events[6].payload["ordinal"] = json!(item_ordinal);
    Ok(plan)
}

fn existing_provider(provider: &Value) -> bool {
    const FIELDS: &[&str] = &[
        "id",
        "driver",
        "providerInstanceId",
        "providerSessionId",
        "appThreadId",
        "ownerNodeId",
        "nativeThreadRef",
        "nativeConversationHeadRef",
        "status",
        "firstRunOrdinal",
        "lastRunOrdinal",
        "handoffIds",
        "forkedFrom",
        "pendingBackgroundTasks",
        "contextUsage",
        "nativeMetadata",
        "goal",
        "createdAt",
        "updatedAt",
    ];
    let Some(record) = provider.as_object() else {
        return false;
    };
    let read_time = |key| {
        record
            .get(key)?
            .as_str()
            .filter(|time| time.ends_with('Z') && time.len() <= 35)?
            .parse::<jiff::Timestamp>()
            .ok()
    };
    record.keys().all(|key| FIELDS.contains(&key.as_str()))
        && matches!((read_time("createdAt"), read_time("updatedAt")), (Some(created), Some(updated)) if created <= updated)
}

fn canonical_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
        && !value.chars().any(char::is_control)
}

fn refused() -> Invalid {
    Invalid("continuation is outside the ordinary ACP fixture scope".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::{
        command::ServerCommand,
        ids::{
            CheckpointScopeId, MessageId, NodeId, ProviderInstanceId, ProviderThreadId,
            RunAttemptId, ThreadId,
        },
        ordinary_text_dispatch::bind_ordinary_text_dispatch,
    };

    fn check_plan(
        provider: Value,
        prior_ordinal: u64,
        item_ordinal: u64,
        predecessor_run: &str,
        ids: &mut IdAllocator,
    ) -> Result<FirstSendPlan, Invalid> {
        let thread = ThreadId::new("thread");
        let message = MessageId::new("message:next");
        let command = ServerCommand::decode_client(&json!({
            "type":"message.dispatch", "commandId":"command:next", "threadId": thread,
            "messageId":message, "text":"Continue this thread", "createdBy":"user",
            "creationSource":"web","attachments":[],"dispatchMode":{"type":"start_immediately"}
        }))?;
        let dispatch = bind_ordinary_text_dispatch(&command, &thread, &message)?;
        let model = json!({"instanceId":"instance", "model":"fixture-model"});
        plan_continuation(
            &dispatch,
            FirstSendIds {
                run: &RunId::new("run:next"),
                attempt: &RunAttemptId::new("attempt:next"),
                root: &NodeId::new("root:next"),
                provider_thread: &ProviderThreadId::new("provider-thread"),
                checkpoint_scope: &CheckpointScopeId::new("scope:next"),
                instance: &ProviderInstanceId::new("instance"),
            },
            ContinuationPredecessor {
                run: &RunId::new(predecessor_run),
                ordinal: prior_ordinal,
                provider: &provider,
                item_ordinal,
            },
            model.as_object().unwrap(),
            &Timestamp::new("2026-12-07T03:30:02Z"),
            ids,
        )
    }

    fn idle_provider() -> Value {
        json!({
            "id":"provider-thread", "driver":"acp","providerInstanceId":"instance",
            "providerSessionId":"session","appThreadId":"thread","ownerNodeId":null,
            "nativeThreadRef":{"driver":"acp","nativeId":"native-thread","strength":"strong"},
            "nativeConversationHeadRef":null,"status":"idle","firstRunOrdinal":1,
            "lastRunOrdinal":2,"handoffIds":[],"forkedFrom":null,"pendingBackgroundTasks":[],
            "contextUsage":null,"createdAt":"2026-12-07T03:30:00Z","updatedAt":"2026-12-07T03:30:01Z"
        })
    }

    #[test]
    fn keeps_native_binding_and_allocates_only_new_turn_scope() {
        let mut ids = IdAllocator::seeded((1..=7).map(|i| format!("event:{i}")));
        let prior = idle_provider();
        let plan = check_plan(prior.clone(), 2, 9, "run:prior", &mut ids).unwrap();
        let kinds: Vec<_> = plan
            .events
            .iter()
            .map(|event| event.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            [
                "provider-thread.updated",
                "run.created",
                "run-attempt.created",
                "node.updated",
                "checkpoint-scope.created",
                "message.updated",
                "turn-item.updated",
            ]
        );
        assert_eq!(ids.issued(), 7);
        let mut expected = prior;
        expected["lastRunOrdinal"] = json!(3);
        expected["updatedAt"] = json!("2026-12-07T03:30:02Z");
        assert_eq!(plan.events[0].payload, expected);
        assert_eq!(plan.events[1].payload["ordinal"], 3);
        assert_eq!(plan.events[1].payload["status"], "starting");
        assert_eq!(plan.events[2].payload["attemptOrdinal"], 1);
        assert_eq!(plan.events[4].payload["ordinalWithinParent"], 0);
        assert_eq!(plan.events[6].payload["ordinal"], 9);
        assert_eq!(
            plan.events[6].payload["id"],
            "turn-item:message:message%3Anext"
        );
        assert_eq!(
            plan.effect.id.as_str(),
            "effect:command:next:provider-turn.start:run:next"
        );
        assert_eq!(plan.effect.thread_id.as_str(), "thread");
        assert_eq!(plan.effect.command_id.as_str(), "command:next");
    }

    #[test]
    fn refuses_nonreusable_or_misscoped_predecessor_without_consuming_ids() {
        let mut ids = IdAllocator::random();
        for (field, value) in [
            ("status", json!("active")),
            ("lastRunOrdinal", json!(1)),
            ("firstRunOrdinal", json!(2)),
            ("appThreadId", json!("foreign-thread")),
            ("providerSessionId", Value::Null),
            ("nativeThreadRef", Value::Null),
            ("updatedAt", json!("2026-12-07T03:30:03Z")),
            ("createdAt", json!("2026-12-07T03:30:02Z")),
            ("forkedFrom", json!("foreign-thread")),
            ("pendingBackgroundTasks", json!(["background-task"])),
        ] {
            let mut provider = idle_provider();
            provider[field] = value;
            assert!(
                check_plan(provider, 2, 9, "run:prior", &mut ids).is_err(),
                "{field}"
            );
        }
        for (ordinal, item, run) in [
            (2, 2, "run:prior"),
            (2, 9, "run:next"),
            (0, 9, "run:prior"),
            (MAX_ORDINAL, 9, "run:prior"),
            (2, MAX_ORDINAL + 1, "run:prior"),
        ] {
            let mut provider = idle_provider();
            provider["lastRunOrdinal"] = json!(ordinal);
            assert!(check_plan(provider, ordinal, item, run, &mut ids).is_err());
        }
        assert_eq!(ids.issued(), 0);
    }
}
