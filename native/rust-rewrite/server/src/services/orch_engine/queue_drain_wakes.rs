//! The pull request watch wakes the queue drain cancels and rewrites before it
//! starts anything: `isStalePullRequestWatchWake`, `currentPullRequestWatchWake`
//! and `queuedRunCancellationEvents` from `Orchestrator.ts`, with
//! `combinePullRequestWatchWakes` from `pullRequestWatch.ts`.

use serde_json::{Value, json};

use super::super::super::decide_run::run_state::{by_id, status};
use super::super::super::decider::RuntimePolicy;
use super::super::super::event::DomainEvent;
use super::super::super::ids::{IdAllocator, ThreadId, Timestamp};
use super::super::super::projector;
use super::super::super::state::{ThreadState, field, record_id};
use super::super::super::thread_pull_requests::snapshot_ends_watch;
use super::{Drained, Options, event, plan};
use crate::services::pull_request_keys::{KeySource, keys_equal};

const WATCHING_CLOSING: &str = "Look into each item and act on it as your task requires. This PR stays linked and watched, so do not link, watch, or list it again. End your turn when you are done, and T3 Code wakes you on the next change. When you hand the work back to the user, call unwatch_pull_request first so the thread returns to their inbox.";
const WATCHING_CLOSING_PLURAL: &str = "Look into each item and act on it as your task requires. Each PR T3 Code still watches stays linked and watched, so do not link, watch, or list them again. End your turn when you are done, and T3 Code wakes you on the next change. When you hand the work back to the user, call unwatch_pull_request for each first so the thread returns to their inbox.";

/// `monitorPullRequestStamps`.
fn stamps_of(message: &Value) -> Vec<&Value> {
    let Some(source) = message
        .get("notification")
        .and_then(|notice| notice.get("source"))
    else {
        return Vec::new();
    };
    if field(source, "kind") != Some("monitor") {
        return Vec::new();
    }
    let Some(first) = source.get("pullRequest").filter(|stamp| !stamp.is_null()) else {
        return Vec::new();
    };
    let others = source
        .get("otherPullRequests")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    std::iter::once(first).chain(others).collect()
}

fn link_key(link: &Value) -> KeySource<'_> {
    KeySource {
        host: field(link, "host").unwrap_or_default(),
        repository: field(link, "repository").unwrap_or_default(),
        number: link
            .get("number")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
        authority: field(link, "authority"),
        url: field(link, "url"),
    }
}

fn stamp_key(stamp: &Value) -> KeySource<'_> {
    KeySource {
        host: field(stamp, "host").unwrap_or_default(),
        repository: field(stamp, "repository").unwrap_or_default(),
        number: stamp
            .get("number")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
        authority: None,
        url: None,
    }
}

fn started_at(watch: Option<&Value>) -> Option<&str> {
    watch.and_then(|watch| field(watch, "startedAt"))
}

fn present<'a>(record: &'a Value, key: &str) -> Option<&'a Value> {
    record.get(key).filter(|value| !value.is_null())
}

struct Wakes<'a> {
    state: &'a ThreadState,
    links: &'a [Value],
}

impl<'a> Wakes<'a> {
    /// `threadPullRequestsOf`, for a thread that carries its links. One that
    /// only has the legacy single link is not read here.
    fn new(state: &'a ThreadState) -> Option<Self> {
        let thread = state.thread.as_ref()?;
        match thread.get("pullRequests").and_then(Value::as_array) {
            Some(links) => Some(Self { state, links }),
            None if present(thread, "linkedPullRequest").is_none() => {
                Some(Self { state, links: &[] })
            }
            None => None,
        }
    }

    /// `isStalePullRequestWatchStamp`.
    fn is_stale_stamp(&self, stamp: &Value) -> bool {
        let Some(link) = self.links.iter().find(|candidate| {
            field(candidate, "source") != Some("stack-dismissed")
                && keys_equal(link_key(candidate), stamp_key(stamp))
        }) else {
            return true;
        };
        let started = field(stamp, "watchStartedAt");
        let watch = present(link, "watch");
        let ended_watch = present(link, "endedWatch");
        if stamp.get("watchEnded") == Some(&Value::Bool(true)) {
            // The final notice outlives its watch, but a replacement watch supersedes it.
            return started_at(watch.or(ended_watch)) != started;
        }
        let Some(watch) = watch else {
            // A watch the server ended with a final notice still owes the wakes it queued before it.
            let ended_with_notice = self.state.messages.iter().any(|message| {
                stamps_of(message).into_iter().any(|ending| {
                    ending.get("watchEnded") == Some(&Value::Bool(true))
                        && field(ending, "watchStartedAt") == started
                        && keys_equal(stamp_key(ending), stamp_key(stamp))
                })
            });
            return !ended_with_notice
                || started_at(ended_watch) != started
                || started
                    .is_some_and(|started| snapshot_ends_watch(link.get("snapshot"), started));
        };
        started_at(Some(watch)) != started
            || present(stamp, "headSha").is_some_and(|head| watch.get("headSha") != Some(head))
            || started_at(Some(watch))
                .is_some_and(|started| snapshot_ends_watch(link.get("snapshot"), started))
    }

    fn message_of(&self, run: &Value) -> Option<&'a Value> {
        field(run, "userMessageId").and_then(|id| by_id(&self.state.messages, id))
    }

    /// `isStalePullRequestWatchWake`.
    fn is_stale_wake(&self, run: &Value) -> bool {
        let stamps = self.message_of(run).map(stamps_of).unwrap_or_default();
        !stamps.is_empty() && stamps.iter().all(|stamp| self.is_stale_stamp(stamp))
    }

    /// `currentPullRequestWatchWake`.
    fn current_wake(&self, run: &Value) -> Option<Value> {
        let message = self.message_of(run)?;
        let stamps = stamps_of(message);
        if stamps.len() < 2 {
            return None;
        }
        let current: Vec<&Value> = stamps
            .iter()
            .copied()
            .filter(|stamp| !self.is_stale_stamp(stamp))
            .collect();
        let (first, rest) = current.split_first()?;
        if rest.len() == stamps.len() - 1 {
            return None;
        }
        let sections: Vec<&Value> = current
            .iter()
            .filter_map(|stamp| present(stamp, "section"))
            .collect();
        if sections.len() != current.len() {
            return None;
        }
        let (text, outcome, summary) = combine(&sections);
        let mut pull_request = (*first).clone();
        if rest.is_empty() {
            pull_request
                .as_object_mut()
                .expect("a stamp is an object")
                .remove("section");
        }
        let mut source = json!({"kind": "monitor", "pullRequest": pull_request});
        if !rest.is_empty() {
            source["otherPullRequests"] = Value::Array(rest.iter().map(|s| (*s).clone()).collect());
        }
        let mut rewritten = message.clone();
        rewritten["text"] = json!(text);
        rewritten["notification"] =
            json!({"source": source, "outcome": outcome, "summary": summary});
        Some(rewritten)
    }
}

/// `combinePullRequestWatchWakes` over the sections a stamp carries.
fn combine(sections: &[&Value]) -> (String, String, String) {
    let text = |section: &Value| field(section, "text").unwrap_or_default().to_owned();
    let outcome = |section: &Value| field(section, "outcome").unwrap_or_default().to_owned();
    let summary = |section: &Value| field(section, "summary").unwrap_or_default().to_owned();
    if let [only] = sections {
        return (text(only), outcome(only), summary(only));
    }
    let closing = format!("\n\n{WATCHING_CLOSING}");
    let watching = sections
        .iter()
        .any(|section| text(section).ends_with(&closing));
    let outcomes: Vec<String> = sections.iter().map(|section| outcome(section)).collect();
    let mut texts: Vec<String> = sections
        .iter()
        .map(|section| {
            let own = text(section);
            own.strip_suffix(&closing)
                .map_or(own.clone(), str::to_owned)
        })
        .collect();
    if watching {
        texts.push(WATCHING_CLOSING_PLURAL.to_owned());
    }
    let combined = if outcomes.iter().any(|outcome| outcome == "failed") {
        "failed"
    } else if outcomes.iter().all(|outcome| outcome == "completed") {
        "completed"
    } else {
        "updated"
    };
    (
        texts.join("\n\n"),
        combined.to_owned(),
        sections
            .iter()
            .map(|section| summary(section))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// `queuedRunCancellationEvents`.
fn cancellation_events(
    state: &ThreadState,
    run: &Value,
    thread: &ThreadId,
    now: &Timestamp,
    ids: &mut IdAllocator,
) -> Vec<DomainEvent> {
    let root_id = field(run, "rootNodeId");
    let instance = field(run, "providerInstanceId");
    let run_id = record_id(run);
    let mut cancelled = run.clone();
    cancelled["status"] = json!("cancelled");
    cancelled["queuePosition"] = Value::Null;
    cancelled["completedAt"] = json!(now.as_str());
    let mut events = vec![event(
        ids,
        thread,
        now,
        "run.updated",
        (run_id, root_id, instance),
        cancelled,
    )];
    let node = root_id.and_then(|id| by_id(&state.nodes, id));
    let attempt = field(run, "activeAttemptId").and_then(|id| by_id(&state.attempts, id));
    if let (Some(attempt), Some(node)) = (attempt, node) {
        let mut payload = attempt.clone();
        payload["status"] = json!("cancelled");
        payload["completedAt"] = json!(now.as_str());
        events.push(event(
            ids,
            thread,
            now,
            "run-attempt.updated",
            (run_id, record_id(node), instance),
            payload,
        ));
    }
    if let Some(node) = node {
        let mut payload = node.clone();
        payload["status"] = json!("cancelled");
        payload["completedAt"] = json!(now.as_str());
        events.push(event(
            ids,
            thread,
            now,
            "node.updated",
            (run_id, record_id(node), instance),
            payload,
        ));
    }
    events
}

/// What the written events then leave for the rest of the drain, which the
/// original reads back and carries on from.
fn then(
    events: Vec<DomainEvent>,
    state: &ThreadState,
    rest: impl FnOnce(&ThreadState) -> Drained,
) -> Drained {
    let mut next = state.clone();
    for written in &events {
        projector::apply(&mut next, written);
    }
    match rest(&next) {
        Drained::Write {
            events: later,
            effects,
        } => Drained::Write {
            events: events.into_iter().chain(later).collect(),
            effects,
        },
        // What follows is not carried out, but the cancellation or rewrite was committed first.
        _ => Drained::Write {
            events,
            effects: Vec::new(),
        },
    }
}

/// The head of the queue is a watch wake: cancelled when every pull request it
/// names is stale, rewritten when only some are, before the drain goes on.
/// `None` leaves the head as it is.
pub(super) fn settle(
    state: &ThreadState,
    policy: &RuntimePolicy,
    now: &Timestamp,
    ids: &mut IdAllocator,
    options: &Options<'_>,
    head: &Value,
) -> Option<Drained> {
    let message = field(head, "userMessageId").and_then(|id| by_id(&state.messages, id))?;
    if stamps_of(message).is_empty() {
        return None;
    }
    let Some(wakes) = Wakes::new(state) else {
        return Some(Drained::Unported);
    };
    let thread = ThreadId::new(
        state
            .thread
            .as_ref()
            .and_then(record_id)
            .unwrap_or_default(),
    );
    if wakes.is_stale_wake(head) {
        let events = cancellation_events(state, head, &thread, now, ids);
        let following = Options {
            queued_run_id: None,
            ..*options
        };
        return Some(then(events, state, |next| {
            plan(next, policy, now, ids, &following)
        }));
    }
    let rewritten = wakes.current_wake(head)?;
    let mut payload = rewritten;
    payload["updatedAt"] = json!(now.as_str());
    let events = vec![event(
        ids,
        &thread,
        now,
        "message.updated",
        (
            record_id(head),
            field(head, "rootNodeId"),
            field(head, "providerInstanceId"),
        ),
        payload,
    )];
    debug_assert!(status(head) == Some("queued"));
    Some(then(events, state, |next| {
        plan(next, policy, now, ids, options)
    }))
}
