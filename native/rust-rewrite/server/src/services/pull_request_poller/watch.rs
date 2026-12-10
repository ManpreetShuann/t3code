//! The part of `PullRequestWatchReactor.ts` that needs no read of the host:
//! which watches the pass looks at, the watches that end without a read (the
//! thread moved, settled or is a subagent), and the watch of a pull request
//! whose snapshot already says it merged.
//!
//! Not ported: reading a watch's pull request in detail (head, checks,
//! conflicts, remarks) and evaluating it into wakes (`readGroup`,
//! `evaluatePullRequestWatch`, `pullRequestWatchMessage`), the host change
//! feeds, the host's watch fingerprints and the merge and close commands an
//! agent runs itself (`agentEnds`). A watch of an open pull request is
//! therefore left as it is, and a closed one is not ended here: the original
//! learns that from the detail read, whose merge commit and merger this
//! server cannot name either.

use std::sync::Arc;

use serde_json::{Value, json};

use super::sink::CommandSink;
use super::snapshot::{self, key_of};
use super::threads::{ThreadRow, ThreadSource};

/// Why a watch ended, as the original's log names it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EndReason {
    Merged,
    Settled,
    Moved,
    Subagent,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merged => "merged",
            Self::Settled => "settled",
            Self::Moved => "moved",
            Self::Subagent => "subagent",
        }
    }
}

/// `WatchTarget`: a visible link with a watch, and its thread.
#[derive(Clone)]
pub struct WatchTarget {
    pub thread: Arc<ThreadRow>,
    pub link: Value,
    pub watch: Value,
}

impl WatchTarget {
    fn number(&self) -> u64 {
        self.link
            .get("number")
            .and_then(Value::as_u64)
            .unwrap_or_default()
    }

    fn url(&self) -> &str {
        self.link
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    /// `identityOf`.
    fn identity(&self) -> Value {
        json!({
            "host": snapshot::host_of(&self.link),
            "repository": self.link.get("repository").cloned().unwrap_or(Value::Null),
            "number": self.number(),
        })
    }

    fn started_at(&self) -> Value {
        self.watch.get("startedAt").cloned().unwrap_or(Value::Null)
    }

    /// `checksPendingBeforeOf`: lets the engine tell that a push cleared the
    /// answer while a read was in flight.
    fn checks_pending_before(&self) -> Option<Value> {
        self.watch.get("checksPending").cloned()
    }
}

/// `endsWithoutRead`.
pub fn ends_without_read(thread: &ThreadRow) -> Option<EndReason> {
    if thread.handoff_state.as_deref() == Some("departed") {
        Some(EndReason::Moved)
    } else if thread.settled_override.as_deref() == Some("settled") || !thread.settled_at_is_null {
        Some(EndReason::Settled)
    } else if thread.relationship_to_parent.as_deref() == Some("subagent") {
        Some(EndReason::Subagent)
    } else {
        None
    }
}

/// `pullRequestWatchEndMessage` for a snapshot, which names no merge commit
/// or merger.
pub fn end_message(number: u64, url: &str, snapshot: &Value) -> (String, Value) {
    let merged = snapshot.get("state").and_then(Value::as_str) == Some("merged");
    let base = snapshot
        .get("baseBranch")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let how = if merged {
        format!("was merged into {base}")
    } else {
        "was closed without merging".to_owned()
    };
    let mut text = vec![format!(
        "Pull request #{number} ({url}) {how}, so T3 Code stopped watching it."
    )];
    if !merged {
        text.push("If it is reopened, call watch_pull_request to watch it again.".to_owned());
    }
    (
        text.join(" "),
        json!({
            "source": {"kind": "monitor"},
            "outcome": if merged { "completed" } else { "updated" },
            "summary": format!(
                "#{number}: {}, stopped watching",
                if merged { "merged" } else { "closed" }
            ),
        }),
    )
}

/// `combinePullRequestWatchWakes` for wakes none of which is a running
/// update (the end messages): their texts and summaries joined, and the
/// worst outcome.
fn combine_end_wakes(wakes: &[(String, Value)]) -> (String, Value) {
    if let [only] = wakes {
        return only.clone();
    }
    let outcomes: Vec<&str> = wakes
        .iter()
        .map(|(_, notification)| {
            notification
                .get("outcome")
                .and_then(Value::as_str)
                .unwrap_or_default()
        })
        .collect();
    let outcome = if outcomes.contains(&"failed") {
        "failed"
    } else if outcomes.iter().all(|outcome| *outcome == "completed") {
        "completed"
    } else {
        "updated"
    };
    let summaries: Vec<&str> = wakes
        .iter()
        .map(|(_, notification)| {
            notification
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or_default()
        })
        .collect();
    (
        wakes
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        json!({
            "source": {"kind": "monitor"},
            "outcome": outcome,
            "summary": summaries.join("; "),
        }),
    )
}

struct HeldWake {
    target: WatchTarget,
    wake: (String, Value),
    reason: EndReason,
}

/// What a pass did.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct WatchReport {
    /// Watches whose end was recorded: thread, pull request key, reason.
    pub ended: Vec<(String, String, EndReason)>,
    /// Recordings the engine refused, such as a watch that changed meanwhile.
    pub failed: usize,
}

pub struct PullRequestWatchReactor {
    threads: Arc<dyn ThreadSource>,
    sink: Arc<dyn CommandSink>,
    uuids: Arc<dyn Fn() -> String + Send + Sync>,
}

impl PullRequestWatchReactor {
    pub fn new(
        threads: Arc<dyn ThreadSource>,
        sink: Arc<dyn CommandSink>,
        uuids: Arc<dyn Fn() -> String + Send + Sync>,
    ) -> Self {
        Self {
            threads,
            sink,
            uuids,
        }
    }

    fn entry(target: &WatchTarget, watch: Value, ended_watch: Option<&Value>) -> Value {
        let mut entry = target.identity();
        entry["startedAt"] = target.started_at();
        entry["watch"] = watch;
        if let Some(pending) = target.checks_pending_before() {
            entry["checksPendingBefore"] = pending;
        }
        if let Some(ended) = ended_watch {
            entry["endedWatch"] = ended.clone();
        }
        entry
    }

    /// `record` with no watch left: the end, with the wake that says so.
    async fn record_end(
        &self,
        target: &WatchTarget,
        wake: Option<&(String, Value)>,
    ) -> Result<(), String> {
        let uuid = (self.uuids)();
        let mut command = Self::entry(target, Value::Null, None);
        command["type"] = json!("thread.pull-request-watch.sync");
        command["commandId"] = json!(format!("server:pr-watch:{}:{uuid}", target.thread.id));
        command["threadId"] = json!(target.thread.id);
        if let Some((text, notification)) = wake {
            command["wake"] = json!({
                "text": text,
                "notification": notification,
                "messageId": format!("message:pr-watch:{uuid}"),
            });
        }
        self.sink.dispatch(command).await
    }

    /// `sendTogether`: one command carrying every end a thread's pass found.
    async fn send_together(&self, held: &[HeldWake]) -> Result<(), String> {
        let uuid = (self.uuids)();
        let first = &held[0];
        let wakes: Vec<(String, Value)> = held.iter().map(|item| item.wake.clone()).collect();
        let (text, notification) = combine_end_wakes(&wakes);
        let mut command = Self::entry(&first.target, Value::Null, None);
        command["type"] = json!("thread.pull-request-watch.sync");
        command["commandId"] = json!(format!("server:pr-watch:{}:{uuid}", first.target.thread.id));
        command["threadId"] = json!(first.target.thread.id);
        command["others"] = Value::Array(
            held[1..]
                .iter()
                .map(|item| Self::entry(&item.target, Value::Null, None))
                .collect(),
        );
        command["wake"] = json!({
            "text": text,
            "notification": notification,
            "sections": held.iter().map(|item| json!({
                "text": item.wake.0,
                "outcome": item.wake.1["outcome"],
                "summary": item.wake.1["summary"],
            })).collect::<Vec<_>>(),
            "messageId": format!("message:pr-watch:{uuid}"),
        });
        self.sink.dispatch(command).await
    }

    /// One pass over every watch.
    pub async fn pass(&self) -> WatchReport {
        let mut report = WatchReport::default();
        let threads = match self.threads.threads_with_pull_requests(None, false).await {
            Ok(threads) => threads,
            Err(error) => {
                eprintln!("pull request watch sweep failed: {error}");
                return report;
            }
        };
        let mut ending: Vec<(WatchTarget, EndReason)> = Vec::new();
        let mut reading: Vec<WatchTarget> = Vec::new();
        for thread in &threads {
            for link in snapshot::visible(&thread.pull_requests) {
                let Some(watch) = link.get("watch").filter(|watch| !watch.is_null()) else {
                    continue;
                };
                let target = WatchTarget {
                    thread: Arc::clone(thread),
                    link: link.clone(),
                    watch: watch.clone(),
                };
                if let Some(reason) = ends_without_read(thread) {
                    ending.push((target, reason));
                // The watch must survive a failed handoff, but it cannot wake the source during the move.
                } else if thread.handoff_state.as_deref() != Some("departing") {
                    reading.push(target);
                }
            }
        }
        for (target, reason) in ending {
            match self.record_end(&target, None).await {
                Ok(()) => {
                    report
                        .ended
                        .push((target.thread.id.clone(), key_of(&target.link), reason))
                }
                Err(error) => {
                    report.failed += 1;
                    eprintln!(
                        "pull request watch stop failed: {} {}: {error}",
                        target.thread.id,
                        key_of(&target.link)
                    );
                }
            }
        }
        // A merged PR's watch holds its thread from settling, so it must not wait out the host.
        let mut held: Vec<HeldWake> = Vec::new();
        for target in reading {
            let Some(stored) = target
                .link
                .get("snapshot")
                .filter(|stored| stored.get("state").and_then(Value::as_str) == Some("merged"))
            else {
                continue;
            };
            let wake = end_message(target.number(), target.url(), stored);
            held.push(HeldWake {
                target,
                wake,
                reason: EndReason::Merged,
            });
        }
        let mut by_thread: Vec<Vec<HeldWake>> = Vec::new();
        for item in held {
            match by_thread
                .iter_mut()
                .find(|group| group[0].target.thread.id == item.target.thread.id)
            {
                Some(group) => group.push(item),
                None => by_thread.push(vec![item]),
            }
        }
        for group in by_thread {
            // A watch that ended or moved during the pass fails the whole command; each then
            // goes on its own, as the engine decides for it alone.
            if group.len() > 1 && self.send_together(&group).await.is_ok() {
                for item in &group {
                    report.ended.push((
                        item.target.thread.id.clone(),
                        key_of(&item.target.link),
                        item.reason,
                    ));
                }
                continue;
            }
            for item in &group {
                match self.record_end(&item.target, Some(&item.wake)).await {
                    Ok(()) => report.ended.push((
                        item.target.thread.id.clone(),
                        key_of(&item.target.link),
                        item.reason,
                    )),
                    Err(error) => {
                        report.failed += 1;
                        eprintln!(
                            "pull request watch update failed: {} {}: {error}",
                            item.target.thread.id,
                            key_of(&item.target.link)
                        );
                    }
                }
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn thread(payload: Value) -> ThreadRow {
        let mut base = json!({"id": "t", "projectId": "p", "settledAt": null});
        base.as_object_mut()
            .unwrap()
            .extend(payload.as_object().unwrap().clone());
        ThreadRow::from_payload(&base).unwrap()
    }

    #[test]
    fn a_watch_ends_unread_for_a_moved_settled_or_subagent_thread() {
        let ends = |payload| ends_without_read(&thread(payload));
        assert_eq!(ends(json!({})), None);
        assert_eq!(ends(json!({"handoff": {"state": "departing"}})), None);
        assert_eq!(
            ends(json!({"handoff": {"state": "departed"}, "settledOverride": "settled"})),
            Some(EndReason::Moved)
        );
        assert_eq!(
            ends(json!({"settledOverride": "settled"})),
            Some(EndReason::Settled)
        );
        assert_eq!(
            ends(json!({"settledAt": "2026-12-10T00:00:00.000Z"})),
            Some(EndReason::Settled)
        );
        assert_eq!(
            ends(json!({"lineage": {"relationshipToParent": "subagent"}})),
            Some(EndReason::Subagent)
        );
    }

    #[test]
    fn the_end_messages_say_how_the_pull_request_ended() {
        let merged = end_message(
            7,
            "https://github.com/o/r/pull/7",
            &json!({"state": "merged", "baseBranch": "main"}),
        );
        assert_eq!(
            merged.0,
            "Pull request #7 (https://github.com/o/r/pull/7) was merged into main, so T3 Code stopped watching it."
        );
        assert_eq!(merged.1["outcome"], "completed");
        assert_eq!(merged.1["summary"], "#7: merged, stopped watching");
        let closed = end_message(8, "u", &json!({"state": "closed", "baseBranch": "main"}));
        assert_eq!(
            closed.0,
            "Pull request #8 (u) was closed without merging, so T3 Code stopped watching it. If it is reopened, call watch_pull_request to watch it again."
        );
        let both = combine_end_wakes(&[merged, closed]);
        assert_eq!(both.1["outcome"], "updated");
        assert_eq!(
            both.1["summary"],
            "#7: merged, stopped watching; #8: closed, stopped watching"
        );
    }
}
