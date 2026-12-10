//! The provider plan `thread.model-selection.set` and `provider.switch` share.
//!
//! Ported from the `providerSwitchPlan` block of `dispatchThreadMutation`
//! (`orchestration-v2/Orchestrator.ts` line 5192), `ProviderSwitchServiceV2.plan`
//! (`ProviderSwitchService.ts`) and `decideProviderSessionTransition`
//! (`ProviderSessionTransitionPolicy.ts`). The registry is the one settings
//! decide (`services/provider_instances.rs`), so the adapter lookup and its
//! metadata are answered without a running driver.
//!
//! This server hosts no provider runtime, so what needs one is refused as not
//! yet available: an adapter's `planSelectionTransition`, detaching a live
//! session (its background-work probe), applying a selection to a running
//! turn, and an instance whose availability waits on a secret.

use serde_json::{Map, Value, json};

use super::super::orchestration::decode::js_trim;
use super::super::provider_instances::{Availability, ProviderInstance, ProviderInstances};
use super::command::ServerCommand;
use super::errors::Rejection;
use super::ids::ProviderInstanceId;
use super::provider_registry::LookupError;
use super::state::{ThreadState, field, record_id};

/// `ProviderSessionTransition`, without `reject`, which is returned as the
/// error the original raises.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Transition {
    Reuse,
    SwitchModelInSession,
    RestartAndResume,
    CreateWithHandoff,
}

/// The adapter lookup, the plan and the busy check, then the parts of the
/// mutation that would reach a live session.
pub fn plan(
    command: &ServerCommand,
    state: &ThreadState,
    thread: &Map<String, Value>,
    target: &Value,
    instances: &ProviderInstances,
) -> Result<(), Rejection> {
    let unported = || Rejection::unported(command.command_id(), command.type_tag());
    let rejected = |reason: &str| {
        Rejection::Dispatch {
            command_id: command.command_id().clone(),
            command_type: command.type_tag().to_owned(),
        }
        .caused(reason)
    };
    let target_id = field(target, "instanceId").unwrap_or_default();
    // `providerAdapters.get`: only a live instance has an adapter.
    let target_instance = match instances.get(target_id) {
        Some(
            instance @ ProviderInstance {
                availability: Availability::Live { .. },
                ..
            },
        ) => instance,
        Some(ProviderInstance {
            availability: Availability::NeedsSecrets,
            ..
        }) => return Err(unported()),
        _ => {
            let instance_id = ProviderInstanceId::new(target_id);
            return Err(Rejection::ProviderAdapter {
                command_id: command.command_id().clone(),
                provider_instance_id: instance_id.clone(),
            }
            .caused(LookupError { instance_id }.message()));
        }
    };
    let current = thread.get("modelSelection").unwrap_or(&Value::Null);
    let current_id = field(current, "instanceId").unwrap_or_default();
    let instance_changed = current_id != target_id;
    // `getMetadata`, under `Effect.option`.
    let current_instance = match instances.get(current_id) {
        Some(
            instance @ ProviderInstance {
                availability: Availability::Live { .. },
                ..
            },
        ) => Some(instance),
        Some(ProviderInstance {
            availability: Availability::NeedsSecrets,
            ..
        }) => return Err(unported()),
        _ => None,
    };

    let mut current_sessions: Vec<&Value> = state
        .provider_sessions
        .iter()
        .filter(|session| field(session, "providerInstanceId") == Some(current_id))
        .collect();
    current_sessions.sort_by_key(|session| std::cmp::Reverse(epoch_millis(session, "updatedAt")));
    let current_session = current_sessions.iter().copied().find(|s| is_live(s));
    let negotiated_capabilities = current_session
        .or(current_sessions.first().copied())
        .and_then(|session| session.get("capabilities"));
    let active_provider_thread = thread.get("activeProviderThreadId").and_then(Value::as_str);
    let current_provider_thread = state.provider_threads.iter().find(|provider_thread| {
        active_provider_thread.is_some_and(|active| record_id(provider_thread) == Some(active))
            && field(provider_thread, "providerInstanceId") == Some(current_id)
            && provider_thread.get("nativeThreadRef") != Some(&Value::Null)
    });
    let has_current = current_session.is_some() || current_provider_thread.is_some();
    let selection_changed = !model_selections_equal(current, target);
    // `selectionTransition`: with no session record left, the next session
    // starts with the selection; otherwise the adapter classifies it.
    let apply_on_next_turn =
        if !instance_changed && selection_changed && current_instance.is_some() && has_current {
            if negotiated_capabilities.is_some() {
                return Err(unported());
            }
            Some(())
        } else {
            None
        };

    let Availability::Live {
        enabled,
        continuation: target_continuation,
    } = &target_instance.availability
    else {
        unreachable!("the target was matched live above");
    };
    // `decideProviderSessionTransition`. Runtime and workspace are read from
    // the thread on both sides, so neither changes.
    let transition = if !enabled {
        return Err(rejected("The target provider instance is unavailable."));
    } else {
        match current_instance.filter(|_| has_current) {
            None => Transition::CreateWithHandoff,
            Some(current_instance) => {
                let Availability::Live { continuation, .. } = &current_instance.availability else {
                    unreachable!("the current instance was matched live above");
                };
                if continuation != target_continuation
                    || current_instance.driver != target_instance.driver
                {
                    Transition::CreateWithHandoff
                } else {
                    if selection_changed && !instance_changed && apply_on_next_turn.is_none() {
                        return Err(rejected(
                            "The provider adapter did not classify the selection change.",
                        ));
                    }
                    if instance_changed {
                        Transition::RestartAndResume
                    } else if selection_changed {
                        Transition::SwitchModelInSession
                    } else {
                        Transition::Reuse
                    }
                }
            }
        }
    };
    let current_session_id = current_session.and_then(record_id);
    let releases = state.provider_sessions.iter().any(|session| {
        is_live(session)
            && match transition {
                // Only the replaced session; peers can serve pooled or delegated bindings.
                Transition::RestartAndResume => {
                    current_session_id.is_some_and(|id| record_id(session) == Some(id))
                }
                Transition::CreateWithHandoff => {
                    field(session, "providerInstanceId") != Some(target_id)
                }
                Transition::Reuse | Transition::SwitchModelInSession => false,
            }
    });
    if (instance_changed || releases) && state.runs.iter().any(is_active_run) {
        return Err(Rejection::ProviderSelectionBusy {
            command_id: command.command_id().clone(),
            thread_id: command.thread_id().clone(),
        });
    }
    // Every released session is live, so it would be detached after the
    // background-work probe, which needs the session's runtime.
    if releases {
        return Err(unported());
    }
    // `getRunningTurnContext`: a running turn gets the selection through its
    // session's `applyModelSelection`, if the runtime offers one.
    if command.type_tag() == "thread.model-selection.set"
        && !instance_changed
        && running_turn_session(state).is_some()
    {
        return Err(unported());
    }
    Ok(())
}

/// `ModelSelection`'s decode of a command's selection: a legacy `provider`
/// names the instance and legacy option objects become the list. `None` for
/// a selection the original's schema refuses.
pub fn decode_selection(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    let instance = match map.get("instanceId") {
        Some(instance) => instance.as_str()?,
        None => map.get("provider")?.as_str()?,
    };
    let instance = js_trim(instance);
    let slug = instance.encode_utf16().count() <= 64
        && instance.starts_with(|c: char| c.is_ascii_alphabetic())
        && instance
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let model = nonempty(map.get("model")?)?;
    if !slug {
        return None;
    }
    let mut selection = json!({"instanceId": instance, "model": model});
    match map.get("options") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            let options = items
                .iter()
                .map(|item| {
                    let value = match item.get("value")? {
                        Value::Bool(flag) => Value::Bool(*flag),
                        value => Value::String(nonempty(value)?.to_owned()),
                    };
                    Some(json!({"id": nonempty(item.get("id")?)?, "value": value}))
                })
                .collect::<Option<Vec<_>>>()?;
            selection["options"] = Value::Array(options);
        }
        Some(Value::Object(record)) => {
            let options = record
                .iter()
                .filter_map(|(key, value)| {
                    let id = js_trim(key);
                    let value = match value {
                        Value::String(text) => Value::String(js_trim(text).to_owned()),
                        Value::Bool(flag) => Value::Bool(*flag),
                        _ => return None,
                    };
                    let kept = !id.is_empty() && value != Value::String(String::new());
                    kept.then(|| json!({"id": id, "value": value}))
                })
                .collect();
            selection["options"] = Value::Array(options);
        }
        Some(_) => return None,
    }
    Some(selection)
}

fn nonempty(value: &Value) -> Option<&str> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty()).then_some(text)
}

/// `modelSelectionsEqual` (`packages/shared/src/model.ts`).
pub(crate) fn model_selections_equal(left: &Value, right: &Value) -> bool {
    let options = |selection: &Value| {
        let mut options: Vec<(String, Value)> = selection
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|option| {
                (
                    field(option, "id").unwrap_or_default().to_owned(),
                    option.get("value").cloned().unwrap_or(Value::Null),
                )
            })
            .collect();
        // Stable, so same-id order survives.
        options.sort_by(|(left, _), (right, _)| left.cmp(right));
        options
    };
    field(left, "instanceId") == field(right, "instanceId")
        && left.get("model") == right.get("model")
        && options(left) == options(right)
}

fn is_live(session: &Value) -> bool {
    !matches!(field(session, "status"), Some("stopped" | "error"))
}

/// `isActiveRun` (`CommandPolicy.ts` line 148).
fn is_active_run(run: &Value) -> bool {
    matches!(
        field(run, "status"),
        Some("preparing" | "starting" | "running" | "waiting")
    )
}

/// `getRunningTurnContext`'s provider session: the first running run's
/// provider thread, when its root node has a running provider turn.
fn running_turn_session(state: &ThreadState) -> Option<&str> {
    let run = state
        .runs
        .iter()
        .filter(|run| field(run, "status") == Some("running"))
        .min_by_key(|run| {
            run.get("ordinal")
                .and_then(Value::as_i64)
                .unwrap_or(i64::MAX)
        })?;
    let provider_thread_id = field(run, "providerThreadId")?;
    let attempt = field(run, "activeAttemptId")?;
    let node = field(run, "rootNodeId")?;
    let provider_thread = state
        .provider_threads
        .iter()
        .find(|thread| record_id(thread) == Some(provider_thread_id))?;
    state.provider_turns.iter().find(|turn| {
        field(turn, "providerThreadId") == Some(provider_thread_id)
            && field(turn, "runAttemptId") == Some(attempt)
            && field(turn, "nodeId") == Some(node)
            && field(turn, "status") == Some("running")
    })?;
    field(provider_thread, "providerSessionId").filter(|id| !id.is_empty())
}

fn epoch_millis(record: &Value, key: &str) -> i64 {
    field(record, key)
        .and_then(|text| text.parse::<jiff::Timestamp>().ok())
        .map_or(0, |time| time.as_millisecond())
}
