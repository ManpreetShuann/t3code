//! One worker step for explicitly injected non-provider effect executors.
//! This increment does not start a worker or register production handlers.

use std::time::Duration;

use super::effect::{EffectKind, EffectStatus};
use super::errors::StoreError;
use super::outbox::{ClaimRequest, EffectRow, Outbox};
use super::store::{BoxFut, Stored};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionFailure {
    Retryable(String),
    Terminal(String),
}

/// A handler must not detach work from its future: the worker drops the
/// future on cancellation. No provider-process adapter is exposed here.
pub trait NonProviderExecutor: Send + Sync {
    fn supports(&self, kind: EffectKind) -> bool;
    fn execute<'a>(&'a self, row: &'a EffectRow) -> BoxFut<'a, Result<(), ExecutionFailure>>;
}

/// Original exponential retry for an already incremented claim attempt.
pub fn retry_delay_ms(attempt: u32) -> u64 {
    (100_u64 << attempt.saturating_sub(1).min(9)).min(30_000)
}

pub async fn run_once(
    outbox: &dyn Outbox,
    executor: &dyn NonProviderExecutor,
    max_running_title_generations: Option<u32>,
    max_attempts: u32,
) -> Stored<bool> {
    run_once_for(
        outbox,
        executor,
        max_running_title_generations,
        max_attempts,
        None,
    )
    .await
}

/// [`run_once`] claiming only `only_kinds`, so effects this worker has no
/// handler for stay pending for one that does.
pub async fn run_once_for(
    outbox: &dyn Outbox,
    executor: &dyn NonProviderExecutor,
    max_running_title_generations: Option<u32>,
    max_attempts: u32,
    only_kinds: Option<Vec<EffectKind>>,
) -> Stored<bool> {
    // A unique lease per claim also fences a stale completion after a retry
    // by this same loop. Do not recycle it on any later claim.
    let worker_id = uuid::Uuid::new_v4().to_string();
    let Some(row) = outbox
        .claim_next(&ClaimRequest {
            worker_id: worker_id.clone(),
            exclude_restart_continuations: true,
            max_running_title_generations,
            only_kinds,
        })
        .await?
    else {
        return Ok(false);
    };
    let kind = row.request.kind;
    let tag = kind.as_str();
    let execution = async {
        if !kind.replay_safe()
            || tag.starts_with("provider-")
            || tag.starts_with("runtime-request.")
            || !executor.supports(kind)
        {
            return Err(ExecutionFailure::Terminal(
                "No supported non-provider handler for this orchestration effect.".into(),
            ));
        }
        if tag == "delegated-tasks.stop" {
            return tokio::time::timeout(Duration::from_secs(30), executor.execute(&row))
                .await
                .unwrap_or_else(|_| {
                    Err(ExecutionFailure::Retryable(
                        "Delegated task stop timed out after 30 seconds.".into(),
                    ))
                });
        }
        executor.execute(&row).await
    };
    let observed = outbox.get(&row.id).await?;
    if !observed.is_some_and(|r| {
        r.status == EffectStatus::Running && r.lease_owner.as_deref() == Some(worker_id.as_str())
    }) {
        outbox.clear_cancellation(&row.id).await;
        return Ok(true);
    }
    let output = tokio::select! {
        biased;
        () = outbox.await_cancellation(&row.id) => None,
        result = execution => Some(result),
    };
    outbox.clear_cancellation(&row.id).await;

    let updated = match output {
        None => {
            if outbox.get(&row.id).await?.is_some_and(|current| {
                current.status == EffectStatus::Running
                    && current.lease_owner.as_deref() == Some(worker_id.as_str())
            }) {
                return Err(StoreError(
                    "outbox cancellation was signalled before durable settlement".into(),
                ));
            }
            return Ok(true);
        }
        Some(Ok(())) => outbox.succeed(&row.id, &worker_id).await?,
        Some(Err(ExecutionFailure::Retryable(error))) if row.attempt_count < max_attempts => {
            outbox
                .retry(
                    &row.id,
                    &worker_id,
                    &error,
                    retry_delay_ms(row.attempt_count),
                )
                .await?
        }
        Some(Err(ExecutionFailure::Terminal(error) | ExecutionFailure::Retryable(error))) => {
            outbox.fail(&row.id, &worker_id, &error).await?
        }
    };
    if !updated
        && outbox
            .get(&row.id)
            .await?
            .is_some_and(|r| r.status != EffectStatus::Cancelled)
    {
        return Err(StoreError(
            "outbox worker no longer owns its effect lease".into(),
        ));
    }
    Ok(true)
}
