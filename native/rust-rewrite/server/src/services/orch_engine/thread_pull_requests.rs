//! `thread.pull-request.link` and `thread.pull-request.unlink`: the thread's
//! pull request list, ported from the matching arm of `dispatchThreadMutation`
//! in `orchestration-v2/Orchestrator.ts`.
//!
//! Links are compared by key, which reads each link's URL through the source
//! control hosts ([`pull_request_keys`]). The original compares links by object
//! identity; here that is their index in the list.

use serde_json::{Map, Value, json};

use crate::services::pull_request_keys::{self, KeySource, PullRequestKey};

/// What a link command names, decoded and trimmed.
pub struct LinkRequest<'a> {
    pub host: &'a str,
    pub repository: &'a str,
    pub number: u64,
    /// `thread.pull-request.link` only: its url, source and repository web URL.
    pub link: Option<(&'a str, &'a str, Option<&'a str>)>,
}

fn text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

fn source_of(link: &Value) -> &str {
    text(link, "source").unwrap_or_default()
}

/// A stored link or key as `threadPullRequestKeysEqual` reads it.
fn link_source(link: &Value) -> KeySource<'_> {
    KeySource {
        host: text(link, "host").unwrap_or_default(),
        repository: text(link, "repository").unwrap_or_default(),
        number: link
            .get("number")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
        authority: text(link, "authority"),
        url: text(link, "url"),
    }
}

fn key_source(key: &PullRequestKey) -> KeySource<'_> {
    KeySource {
        host: &key.host,
        repository: &key.repository,
        number: key.number,
        authority: None,
        url: None,
    }
}

fn link_has_key(link: &Value, key: &PullRequestKey) -> bool {
    pull_request_keys::keys_equal(link_source(link), key_source(key))
}

/// `legacyThreadPullRequestKey` of a `ThreadLinkedPullRequest`.
fn legacy_key(linked: &Value) -> Option<PullRequestKey> {
    Some(pull_request_keys::legacy_key(
        text(linked, "repository")?,
        linked.get("number")?.as_u64()?,
        text(linked, "url")?,
    ))
}

/// `threadPullRequestsOf`: the list, or the one pre-list `linkedPullRequest`.
fn links_of(thread: &Map<String, Value>) -> Vec<Value> {
    if let Some(links) = thread.get("pullRequests") {
        return links.as_array().cloned().unwrap_or_default();
    }
    let Some(linked) = thread
        .get("linkedPullRequest")
        .filter(|linked| !linked.is_null())
    else {
        return Vec::new();
    };
    let Some(key) = legacy_key(linked) else {
        return Vec::new();
    };
    vec![json!({
        "host": key.host, "repository": key.repository, "number": key.number,
        "url": linked.get("url").cloned().unwrap_or(Value::Null),
        "source": "manual", "linkedAt": "1970-01-01T00:00:00.000Z",
        "snapshot": null, "stack": null,
    })]
}

fn watch_of(link: &Value) -> Option<&Value> {
    link.get("watch").filter(|watch| !watch.is_null())
}

/// `withPullRequestWatch`.
fn with_watch(link: &Value, watch: Option<&Value>) -> Value {
    let mut rest = link.as_object().cloned().unwrap_or_default();
    let previous = rest.remove("watch").filter(|watch| !watch.is_null());
    let ended_before = rest.remove("endedWatch");
    match watch {
        Some(watch) => {
            rest.insert("watch".into(), watch.clone());
        }
        None => {
            if let Some(ended) = previous.or(ended_before) {
                rest.insert("endedWatch".into(), ended);
            }
        }
    }
    Value::Object(rest)
}

/// `foldDuplicatesInto`: one link stands for every link naming the same pull
/// request, in the first one's place. Returns the list and that place.
fn fold_duplicates_into(existing: usize, links: Vec<Value>) -> (Vec<Value>, usize) {
    let owner = link_source(&links[existing]);
    let duplicates: Vec<usize> = (0..links.len())
        .filter(|&index| {
            index != existing && pull_request_keys::keys_equal(link_source(&links[index]), owner)
        })
        .collect();
    if duplicates.is_empty() {
        return (links, existing);
    }
    let group: Vec<usize> = std::iter::once(existing)
        .chain(duplicates.iter().copied())
        .collect();
    let kept = group
        .iter()
        .copied()
        .find(|&index| source_of(&links[index]) != "stack-dismissed")
        .unwrap_or(existing);
    let survivor = match watch_of(&links[kept]) {
        Some(_) => links[kept].clone(),
        None => match group.iter().find_map(|&index| watch_of(&links[index])) {
            Some(watch) => with_watch(&links[kept], Some(watch)),
            None => links[kept].clone(),
        },
    };
    let mut place = 0;
    let mut folded = Vec::with_capacity(links.len() - duplicates.len());
    for (index, link) in links.into_iter().enumerate() {
        if index == existing {
            place = folded.len();
            folded.push(survivor.clone());
        } else if !duplicates.contains(&index) {
            folded.push(link);
        }
    }
    (folded, place)
}

/// Applies the command to `thread`, or leaves it as it is when the original
/// returns the thread unchanged. `now` is an encoded `DateTimeUtc`.
pub fn apply(thread: &mut Map<String, Value>, request: &LinkRequest<'_>, now: &Value) {
    let key = pull_request_keys::normalize_key(KeySource {
        host: request.host,
        repository: request.repository,
        number: request.number,
        authority: None,
        url: request.link.map(|(url, _, _)| url),
    });
    let links = links_of(thread);
    let existing = links.iter().position(|link| link_has_key(link, &key));
    let pull_requests = match request.link {
        Some((url, source, repository_web_url)) => {
            let undismisses = existing.is_some_and(|index| {
                source_of(&links[index]) == "stack-dismissed"
                    && !matches!(source, "stack" | "stack-dismissed")
            });
            if existing.is_some() && !undismisses {
                return;
            }
            // A synced link carries the host's URL, whose path can give another
            // key for the same pull request (a forge served under a subpath).
            let url = pull_request_keys::canonicalize_gitcafe_pull_request_url(url);
            if existing.is_none()
                && links.iter().any(|link| {
                    source_of(link) != "stack-dismissed" && text(link, "url") == Some(&url)
                })
            {
                return;
            }
            let mut link = match existing {
                Some(index) => links[index].as_object().cloned().unwrap_or_default(),
                None => {
                    let mut link = Map::new();
                    link.insert("host".into(), json!(key.host));
                    link.insert("repository".into(), json!(key.repository));
                    link.insert("number".into(), json!(key.number));
                    link.insert("linkedAt".into(), now.clone());
                    link.insert("snapshot".into(), Value::Null);
                    link.insert("stack".into(), Value::Null);
                    link
                }
            };
            link.insert("source".into(), json!(source));
            link.insert("url".into(), json!(url));
            if let Some(web) = repository_web_url {
                link.insert("repositoryWebUrl".into(), json!(web));
            }

            // A link hides the branch pull request, so the first one keeps it:
            // always when the user links, and for one opened here when it is in
            // another repository, such as a tracked one.
            let branch = thread
                .get("branchPullRequest")
                .filter(|branch| !branch.is_null());
            let branch_key = branch.and_then(legacy_key);
            let keeps_branch = source == "manual"
                || (source == "created"
                    && branch_key.as_ref().is_some_and(|branch_key| {
                        branch_key.host != key.host || branch_key.repository != key.repository
                    }));
            let mut pull_requests = Vec::new();
            if let (true, Some(branch), Some(branch_key)) = (keeps_branch, branch, &branch_key)
                && !links
                    .iter()
                    .any(|link| source_of(link) != "stack-dismissed")
                && !pull_request_keys::keys_equal(key_source(branch_key), key_source(&key))
                && !links.iter().any(|entry| link_has_key(entry, branch_key))
            {
                pull_requests.push(json!({
                    "host": branch_key.host, "repository": branch_key.repository,
                    "number": branch_key.number,
                    "url": pull_request_keys::canonicalize_gitcafe_pull_request_url(
                        text(branch, "url").unwrap_or_default(),
                    ),
                    "source": "manual", "linkedAt": now, "snapshot": null, "stack": null,
                }));
            }
            pull_requests.extend(
                links
                    .iter()
                    .filter(|entry| !link_has_key(entry, &key))
                    .cloned(),
            );
            pull_requests.push(Value::Object(link));
            pull_requests
        }
        None => {
            let Some(existing) = existing else { return };
            let found = &links[existing];
            // Clients show the branch's pull request when nothing is linked, so it
            // needs a tombstone too, or unlinking it brings it straight back.
            let is_branch_pull_request = thread
                .get("branchPullRequest")
                .filter(|branch| !branch.is_null())
                .and_then(legacy_key)
                .is_some_and(|branch_key| {
                    pull_request_keys::keys_equal(key_source(&branch_key), key_source(&key))
                });
            let keeps_tombstone = is_branch_pull_request
                || source_of(found) == "stack"
                || found.get("stack") != Some(&Value::Null)
                || links
                    .iter()
                    .any(|link| source_of(link) == "stack-dismissed" && link_has_key(link, &key))
                || links.iter().any(|link| {
                    let normalized = pull_request_keys::normalize_key(link_source(link));
                    normalized.host == key.host
                        && normalized.repository == key.repository
                        && link
                            .get("stack")
                            .and_then(|stack| stack.get("layers"))
                            .and_then(Value::as_array)
                            .is_some_and(|layers| {
                                layers.iter().any(|layer| {
                                    layer.get("number").and_then(Value::as_u64) == Some(key.number)
                                })
                            })
                });
            let (folded, place) = fold_duplicates_into(existing, links);
            folded
                .into_iter()
                .enumerate()
                .filter_map(|(index, link)| {
                    if index != place {
                        return Some(link);
                    }
                    keeps_tombstone.then(|| {
                        let mut tombstone = with_watch(&link, None);
                        tombstone["source"] = json!("stack-dismissed");
                        tombstone
                    })
                })
                .collect()
        }
    };

    let linked = thread
        .get("linkedPullRequest")
        .filter(|linked| !linked.is_null())
        .cloned();
    let keeps_linked = linked
        .as_ref()
        .and_then(legacy_key)
        .is_some_and(|linked_key| {
            pull_requests
                .iter()
                .any(|link| source_of(link) != "stack-dismissed" && link_has_key(link, &linked_key))
        });
    thread.insert("pullRequests".into(), Value::Array(pull_requests));
    thread.insert(
        "linkedPullRequest".into(),
        if keeps_linked {
            linked.unwrap_or(Value::Null)
        } else {
            Value::Null
        },
    );
    thread.insert("updatedAt".into(), now.clone());
}

/// What `thread.pull-request.watch` asks for, decoded.
pub struct WatchRequest<'a> {
    pub host: &'a str,
    pub repository: &'a str,
    pub number: u64,
    pub watching: bool,
    pub until: Option<&'a str>,
    pub checks_pending: Option<bool>,
    /// `Some(None)` is an explicit null: the caller saw no ended watch.
    pub expected_ended_watch: Option<Option<&'a str>>,
    /// The link to add when none is visible: url, source, repository web URL.
    pub link: Option<(&'a str, &'a str, Option<&'a str>)>,
}

/// `withUntil`: `checks` is the default and is spelled by leaving it out.
fn with_until(watch: Value, until: Option<&str>) -> (Value, bool) {
    let Some(until) = until else {
        return (watch, false);
    };
    if until == text(&watch, "until").unwrap_or("checks") {
        return (watch, false);
    }
    let mut watch = watch.as_object().cloned().unwrap_or_default();
    if until == "merged" {
        watch.insert("until".into(), json!(until));
    } else {
        watch.remove("until");
    }
    (Value::Object(watch), true)
}

/// A new watch, carrying on from the link's last one so watching again does
/// not repeat news that watch already told.
fn fresh_watch(existing: &Value, checks_pending: Option<bool>, now: &Value) -> Value {
    let ended = existing.get("endedWatch").filter(|ended| !ended.is_null());
    let mut watch = Map::new();
    watch.insert("startedAt".into(), now.clone());
    watch.insert("headSha".into(), Value::Null);
    watch.insert("failedChecks".into(), json!([]));
    watch.insert("passed".into(), json!(false));
    watch.insert("passedChecks".into(), json!([]));
    watch.insert("conflicting".into(), json!(false));
    let carry = |watch: &mut Map<String, Value>, field: &str| {
        // A spread of a missing field leaves the key undefined, which encodes as absent.
        match ended.and_then(|ended| ended.get(field)) {
            Some(value) => watch.insert(field.into(), value.clone()),
            None => watch.remove(field),
        };
    };
    match ended {
        Some(_) => {
            for field in [
                "headSha",
                "failedChecks",
                "passed",
                "passedChecks",
                "conflicting",
                "rebaseRequired",
                "awaitingBaseline",
            ] {
                carry(&mut watch, field);
            }
        }
        None => {
            watch.insert("awaitingBaseline".into(), json!("all"));
        }
    }
    for field in ["owedChecks", "awaitingApproval", "approvalAnnounced"] {
        if let Some(value) = ended.and_then(|ended| ended.get(field)) {
            watch.insert(field.into(), value.clone());
        }
    }
    // CI pending with no failure yet at the start may fail before the first
    // read. A caller's fresh read beats the link's last sync.
    let pending = checks_pending.unwrap_or_else(|| {
        existing
            .get("snapshot")
            .and_then(|snapshot| snapshot.get("checksState"))
            .and_then(Value::as_str)
            == Some("pending")
            || ended.and_then(|ended| ended.get("checksPending")) == Some(&json!(true))
    });
    if pending {
        watch.insert("checksPending".into(), json!(true));
    }
    if let Some(since) = ended.and_then(|ended| ended.get("checksAwaitedSince")) {
        watch.insert("checksAwaitedSince".into(), since.clone());
    }
    watch.insert("remarksThrough".into(), now.clone());
    watch.insert("remarkIds".into(), json!([]));
    watch.insert("wakes".into(), json!(0));
    Value::Object(watch)
}

/// `thread.pull-request.watch`: starts or stops watching a visible link,
/// adding the link first when the command carries one. Leaves the thread as
/// it is where the original returns it unchanged.
pub fn watch(thread: &mut Map<String, Value>, request: &WatchRequest<'_>, now: &Value) {
    let key = normalize_key_of(request.host, request.repository, request.number);
    let linked = links_of(thread);
    let visible = |link: &Value| source_of(link) != "stack-dismissed" && link_has_key(link, &key);
    let dismissed = linked.iter().find(|link| link_has_key(link, &key));
    let current = linked.iter().find(|link| visible(link));
    if request.watching
        && let Some(expected) = request.expected_ended_watch
        && let Some(current) = current
        && watch_of(current).is_none()
        && current
            .get("endedWatch")
            .and_then(|ended| ended.get("startedAt"))
            .and_then(Value::as_str)
            != expected
    {
        return;
    }
    let mut links = linked.clone();
    let mut links_changed = false;
    if request.watching
        && let Some((url, source, web)) = request.link
        && current.is_none()
    {
        links.retain(|link| !link_has_key(link, &key));
        let mut link = Map::new();
        link.insert("host".into(), json!(key.host));
        link.insert("repository".into(), json!(key.repository));
        link.insert("number".into(), json!(key.number));
        link.insert(
            "url".into(),
            json!(pull_request_keys::canonicalize_gitcafe_pull_request_url(
                url
            )),
        );
        if let Some(web) = web.map(|web| json!(web)).or_else(|| {
            dismissed
                .and_then(|link| link.get("repositoryWebUrl"))
                .cloned()
        }) {
            link.insert("repositoryWebUrl".into(), web);
        }
        link.insert("source".into(), json!(source));
        link.insert("linkedAt".into(), now.clone());
        link.insert("snapshot".into(), Value::Null);
        link.insert("stack".into(), Value::Null);
        if let Some(ended) = dismissed
            .and_then(|link| link.get("endedWatch"))
            .filter(|ended| !ended.is_null())
        {
            link.insert("endedWatch".into(), ended.clone());
        }
        links.push(Value::Object(link));
        links_changed = true;
    }
    let Some(place) = links.iter().position(|link| visible(link)) else {
        return;
    };
    let existing = &links[place];
    let (watch, watch_changed) = if !request.watching {
        (None, watch_of(existing).is_some())
    } else {
        let (current, fresh) = match watch_of(existing) {
            Some(watch) => (watch.clone(), false),
            None => (fresh_watch(existing, request.checks_pending, now), true),
        };
        let (watch, until_changed) = with_until(current, request.until);
        (Some(watch), fresh || until_changed)
    };
    if !watch_changed && !links_changed {
        return;
    }
    links[place] = with_watch(&links[place], watch.as_ref());
    thread.insert("pullRequests".into(), Value::Array(links));
    thread.insert("updatedAt".into(), now.clone());
}

fn normalize_key_of(host: &str, repository: &str, number: u64) -> PullRequestKey {
    pull_request_keys::normalize_key(KeySource {
        host,
        repository,
        number,
        authority: None,
        url: None,
    })
}

/// `latestExecutedRun` and `stopReachedRun`: whether a stop already reached
/// the run that ended last.
pub fn stop_reached_latest_run(runs: &[Value], turn_items: &[Value]) -> bool {
    let end = |run: &Value| -> i128 {
        text(run, "completedAt")
            .and_then(|at| at.parse::<jiff::Timestamp>().ok())
            .map_or(i128::MAX, |at| i128::from(at.as_millisecond()))
    };
    let ordinal = |run: &Value| {
        run.get("ordinal")
            .and_then(Value::as_i64)
            .unwrap_or_default()
    };
    let mut latest: Option<&Value> = None;
    for run in runs {
        let status = text(run, "status").unwrap_or_default();
        if status == "queued"
            || (status == "cancelled" && run.get("startedAt").is_none_or(Value::is_null))
        {
            continue;
        }
        let ran_after = |other: &Value| {
            if end(run) == end(other) {
                ordinal(run) > ordinal(other)
            } else {
                end(run) > end(other)
            }
        };
        if latest.is_none_or(ran_after) {
            latest = Some(run);
        }
    }
    let Some(run_id) = latest.and_then(|run| text(run, "id")) else {
        return false;
    };
    turn_items.iter().any(|item| {
        text(item, "runId") == Some(run_id)
            && text(item, "type") == Some("run_interrupt_request")
            && text(item, "status") != Some("cancelled")
    })
}

/// `thread.pull-request-link.sync`: the host's snapshot and stack for a link
/// the thread already has, and the address the host gives it. `None` where the
/// original returns the thread unchanged; otherwise the link the
/// `thread.pull-request-link-updated` event carries.
pub fn link_sync(
    thread: &Map<String, Value>,
    host: &str,
    repository: &str,
    number: u64,
    url: Option<&str>,
    snapshot: Value,
    stack: Value,
) -> Option<Value> {
    // A sync's url is the host's address for the link it names, not part of that key.
    let key = normalize_key_of(host, repository, number);
    let links = links_of(thread);
    let existing = links.iter().position(|link| link_has_key(link, &key))?;
    let (mut links, place) = fold_duplicates_into(existing, links);
    let mut link = links[place].as_object().cloned().unwrap_or_default();
    // An older spelling of the key (a Source companion) takes the canonical one.
    link.insert("host".into(), json!(key.host));
    link.insert("repository".into(), json!(key.repository));
    if let Some(url) = url {
        link.insert(
            "url".into(),
            json!(pull_request_keys::canonicalize_gitcafe_pull_request_url(
                url
            )),
        );
    }
    link.insert("snapshot".into(), snapshot);
    link.insert("stack".into(), stack);
    links[place] = Value::Object(link);
    link_named(links, host, repository, number)
}

/// The first link, dismissed or not, whose key is the command's: the one the
/// original's `thread.pull-request-link-updated` event carries.
fn link_named(links: Vec<Value>, host: &str, repository: &str, number: u64) -> Option<Value> {
    let named = KeySource {
        host,
        repository,
        number,
        authority: None,
        url: None,
    };
    links
        .into_iter()
        .find(|link| pull_request_keys::keys_equal(link_source(link), named))
}

/// One pull request a `thread.pull-request-watch.sync` records.
pub struct WatchSyncEntry<'a> {
    pub host: &'a str,
    pub repository: &'a str,
    pub number: u64,
    pub started_at: &'a str,
    /// `None` is `watch: null`: the read ended the watch.
    pub watch: Option<&'a Value>,
    pub checks_pending_before: bool,
    pub ended_watch: Option<&'a Value>,
}

/// The visible link a watch sync entry names, in the thread as stored.
pub fn visible_link(
    thread: &Map<String, Value>,
    host: &str,
    repository: &str,
    number: u64,
) -> Option<Value> {
    let key = normalize_key_of(host, repository, number);
    links_of(thread)
        .into_iter()
        .find(|link| source_of(link) != "stack-dismissed" && link_has_key(link, &key))
}

/// When a link's current watch started.
pub fn watch_started_at(link: &Value) -> Option<&str> {
    watch_of(link).and_then(|watch| text(watch, "startedAt"))
}

/// `thread.pull-request-watch.sync` for one entry: the read a watch recorded.
/// `None` where the original returns the thread unchanged; otherwise the link
/// the `thread.pull-request-link-updated` event carries.
pub fn watch_sync(thread: &Map<String, Value>, entry: &WatchSyncEntry<'_>) -> Option<Value> {
    let mut links = links_of(thread);
    let key = normalize_key_of(entry.host, entry.repository, entry.number);
    let place = links
        .iter()
        .position(|link| source_of(link) != "stack-dismissed" && link_has_key(link, &key))?;
    let existing = links[place].clone();
    let current = watch_of(&existing)?;
    if text(current, "startedAt") != Some(entry.started_at) {
        return None;
    }
    let watch = synced_watch(current, entry);
    let mut link = existing.clone();
    if watch.is_none()
        && let Some(ended) = entry.ended_watch
    {
        link["watch"] = ended.clone();
    }
    links[place] = with_watch(&link, watch.as_ref());
    link_named(links, entry.host, entry.repository, entry.number)
}

/// `syncedPullRequestWatch`.
fn synced_watch(existing: &Value, entry: &WatchSyncEntry<'_>) -> Option<Value> {
    let watch = entry.watch?;
    // Only the agent sets `until`, so a read in flight keeps what the watch has now.
    let (mut watch, _) = with_until(
        watch.clone(),
        Some(text(existing, "until").unwrap_or("checks")),
    );
    // A push cleared the answer while this read was in flight, so its answer is the old head's.
    if entry.checks_pending_before
        && existing.get("checksPending").is_none()
        && let Some(watch) = watch.as_object_mut()
    {
        watch.remove("checksPending");
    }
    Some(watch)
}

/// `thread.pull-request-watch.checks-reopen`: every watch forgets whether its
/// checks were running. False where the original returns the thread unchanged.
pub fn reopen_checks(thread: &mut Map<String, Value>) -> bool {
    let answered =
        |link: &Value| watch_of(link).is_some_and(|watch| watch.get("checksPending").is_some());
    let links = links_of(thread);
    if !links.iter().any(answered) {
        return false;
    }
    let links = links
        .into_iter()
        .map(|mut link| {
            if answered(&link)
                && let Some(watch) = link.get_mut("watch").and_then(Value::as_object_mut)
            {
                watch.remove("checksPending");
            }
            link
        })
        .collect();
    thread.insert("pullRequests".into(), Value::Array(links));
    true
}

/// `thread.pull-request.sync`: the branch's pull request, and a replacement
/// for the linked one when discovery found one. `updatedAt` is left alone.
pub fn pull_request_sync(
    thread: &mut Map<String, Value>,
    branch: Value,
    linked: Option<&Value>,
    now: &Value,
) {
    thread.insert("branchPullRequest".into(), branch);
    let Some(linked) = linked else { return };
    let previous = thread
        .get("linkedPullRequest")
        .filter(|previous| !previous.is_null())
        .and_then(legacy_key);
    let replacement = legacy_key(linked);
    let named = |link: &Value, key: &Option<PullRequestKey>| {
        key.as_ref().is_some_and(|key| link_has_key(link, key))
    };
    let mut links: Vec<Value> = links_of(thread)
        .into_iter()
        .filter(|link| !named(link, &previous) && !named(link, &replacement))
        .collect();
    links.push(legacy_pull_request_link(thread, linked, now));
    thread.insert("linkedPullRequest".into(), linked.clone());
    thread.insert("pullRequests".into(), Value::Array(links));
}

/// `legacyPullRequestLink`.
fn legacy_pull_request_link(thread: &Map<String, Value>, linked: &Value, now: &Value) -> Value {
    let key = legacy_key(linked);
    let links = links_of(thread);
    let existing = key
        .as_ref()
        .and_then(|key| links.iter().find(|link| link_has_key(link, key)));
    let mut link = Map::new();
    if let Some(key) = &key {
        link.insert("host".into(), json!(key.host));
        link.insert("repository".into(), json!(key.repository));
        link.insert("number".into(), json!(key.number));
    }
    link.insert(
        "url".into(),
        json!(pull_request_keys::canonicalize_gitcafe_pull_request_url(
            text(linked, "url").unwrap_or_default()
        )),
    );
    link.insert("source".into(), json!("manual"));
    link.insert("linkedAt".into(), now.clone());
    link.insert("snapshot".into(), Value::Null);
    link.insert("stack".into(), Value::Null);
    if let Some(web) = existing.and_then(|link| link.get("repositoryWebUrl")) {
        link.insert("repositoryWebUrl".into(), web.clone());
    }
    if let Some(ended) = existing
        .and_then(|link| link.get("endedWatch"))
        .filter(|ended| !ended.is_null())
    {
        link.insert("endedWatch".into(), ended.clone());
    }
    with_watch(&Value::Object(link), existing.and_then(watch_of))
}

/// `Schema.toEquivalence(Schema.NullOr(ThreadLinkedPullRequest))`: the four
/// declared fields, nothing else.
pub fn linked_pull_requests_equal(left: &Value, right: &Value) -> bool {
    match (left.is_null(), right.is_null()) {
        (true, true) => true,
        (false, false) => ["projectId", "repository", "number", "url"]
            .iter()
            .all(|field| left.get(*field) == right.get(*field)),
        _ => false,
    }
}

/// `pullRequestSnapshotEndsWatch`.
pub fn snapshot_ends_watch(snapshot: Option<&Value>, watch_started_at: &str) -> bool {
    let Some(snapshot) = snapshot.filter(|snapshot| !snapshot.is_null()) else {
        return false;
    };
    let at = |value: &str| value.parse::<jiff::Timestamp>().ok();
    match text(snapshot, "state") {
        Some("merged") => true,
        // A restarted watch can see a closed snapshot from before the PR reopened.
        Some("closed") => matches!(
            (text(snapshot, "syncedAt").and_then(at), at(watch_started_at)),
            (Some(synced), Some(started)) if synced >= started
        ),
        _ => false,
    }
}

/// `applyThreadPullRequestLinkUpdate`: the update stands for every link
/// naming its pull request, in the first one's place.
pub fn apply_link_update(thread: &mut Map<String, Value>, updated: &Value) {
    let mut replaced = false;
    let links = links_of(thread)
        .into_iter()
        .filter_map(|link| {
            if !pull_request_keys::keys_equal(link_source(&link), link_source(updated)) {
                return Some(link);
            }
            if replaced {
                return None;
            }
            replaced = true;
            Some(updated.clone())
        })
        .collect();
    thread.insert("pullRequests".into(), Value::Array(links));
}

/// The client schemas `thread.pull-request-link.sync` and
/// `thread.pull-request.sync` decode their payloads with: each check the
/// schema makes, its trims, and the keys it drops. `None` is a payload the
/// schema refuses.
pub mod schema {
    use serde_json::{Map, Value, json};

    use crate::services::orchestration::decode::js_trim;

    /// `TrimmedNonEmptyString`.
    pub fn trimmed(value: &Value) -> Option<Value> {
        let trimmed = js_trim(value.as_str()?);
        (!trimmed.is_empty()).then(|| json!(trimmed))
    }

    /// `GitRefName`: ASCII whitespace only, so Unicode spaces stay.
    pub fn git_ref(value: &Value) -> Option<Value> {
        let trimmed = value
            .as_str()?
            .trim_matches(|c: char| c == ' ' || ('\u{9}'..='\u{d}').contains(&c));
        (!trimmed.is_empty()).then(|| json!(trimmed))
    }

    fn string(value: &Value) -> Option<Value> {
        value.is_string().then(|| value.clone())
    }

    fn boolean(value: &Value) -> Option<Value> {
        value.is_boolean().then(|| value.clone())
    }

    /// `Schema.Int` (`Number.isSafeInteger`) at or above `min`.
    pub fn int_at_least(value: &Value, min: i64) -> Option<Value> {
        let number = value.as_f64()?;
        (number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0 && number >= min as f64)
            .then(|| json!(number as i64))
    }

    pub fn positive_int(value: &Value) -> Option<Value> {
        int_at_least(value, 1)
    }

    pub fn non_negative_int(value: &Value) -> Option<Value> {
        int_at_least(value, 0)
    }

    fn literal(options: &'static [&'static str]) -> impl Fn(&Value) -> Option<Value> {
        move |value| {
            value
                .as_str()
                .filter(|text| options.contains(text))
                .map(|_| value.clone())
        }
    }

    pub fn nullable(decode: impl Fn(&Value) -> Option<Value>) -> impl Fn(&Value) -> Option<Value> {
        move |value| {
            if value.is_null() {
                Some(Value::Null)
            } else {
                decode(value)
            }
        }
    }

    /// A `Schema.Struct` decode: the declared keys only, each decoded.
    struct Struct<'a> {
        source: &'a Map<String, Value>,
        out: Map<String, Value>,
    }

    impl<'a> Struct<'a> {
        fn of(value: &'a Value) -> Option<Self> {
            Some(Self {
                source: value.as_object()?,
                out: Map::new(),
            })
        }

        fn required(mut self, key: &str, decode: impl Fn(&Value) -> Option<Value>) -> Option<Self> {
            let decoded = decode(self.source.get(key)?)?;
            self.out.insert(key.to_owned(), decoded);
            Some(self)
        }

        fn optional(mut self, key: &str, decode: impl Fn(&Value) -> Option<Value>) -> Option<Self> {
            if let Some(value) = self.source.get(key) {
                let decoded = decode(value)?;
                self.out.insert(key.to_owned(), decoded);
            }
            Some(self)
        }

        fn done(self) -> Option<Value> {
            Some(Value::Object(self.out))
        }
    }

    const STATES: &[&str] = &["open", "closed", "merged"];

    /// `PullRequestActor`.
    fn actor(value: &Value) -> Option<Value> {
        Struct::of(value)?
            .optional("isBot", boolean)?
            .required("login", trimmed)?
            .required("name", nullable(string))?
            .required("avatarUrl", nullable(string))?
            .done()
    }

    /// `ThreadPullRequestSnapshot`.
    pub fn snapshot(value: &Value) -> Option<Value> {
        Struct::of(value)?
            .required("state", literal(STATES))?
            .required("title", trimmed)?
            .required("headBranch", git_ref)?
            .required("baseBranch", git_ref)?
            .required("isDraft", boolean)?
            .required("updatedAt", nullable(string))?
            .required("syncedAt", string)?
            .optional("closedAt", nullable(string))?
            .optional("mergedAt", nullable(string))?
            .optional("author", nullable(actor))?
            .optional("additions", non_negative_int)?
            .optional("deletions", non_negative_int)?
            .optional("changedFiles", non_negative_int)?
            .optional(
                "reviewDecision",
                nullable(literal(&[
                    "approved",
                    "changes-requested",
                    "review-required",
                ])),
            )?
            .optional(
                "checksState",
                nullable(literal(&["passing", "failing", "pending"])),
            )?
            .optional(
                "mergeability",
                literal(&["mergeable", "conflicting", "unknown"]),
            )?
            .optional("rebaseRequired", boolean)?
            .done()
    }

    fn stack_layer(value: &Value) -> Option<Value> {
        Struct::of(value)?
            .required("number", positive_int)?
            .required("headBranch", git_ref)?
            .required("state", literal(STATES))?
            .done()
    }

    /// `ThreadPullRequestStack`.
    pub fn stack(value: &Value) -> Option<Value> {
        let layers = value
            .get("layers")?
            .as_array()?
            .iter()
            .map(stack_layer)
            .collect::<Option<Vec<_>>>()?;
        let mut decoded = Struct::of(value)?
            .required("kind", literal(&["native"]))?
            .required("id", trimmed)?
            .required("number", positive_int)?
            .required("url", trimmed)?
            .required("base", git_ref)?
            .done()?;
        decoded["layers"] = Value::Array(layers);
        Some(decoded)
    }

    /// `ThreadLinkedPullRequest`.
    pub fn linked_pull_request(value: &Value) -> Option<Value> {
        Struct::of(value)?
            .required("projectId", trimmed)?
            .required("repository", trimmed)?
            .required("number", positive_int)?
            .required("url", trimmed)?
            .done()
    }

    /// The `expected` fields of `thread.pull-request.sync`.
    pub fn expected_discovery(value: &Value) -> Option<Value> {
        Struct::of(value)?
            .required("workspaceRoot", trimmed)?
            .required("branch", nullable(git_ref))?
            .required("worktreePath", nullable(trimmed))?
            .required("linkedPullRequest", nullable(linked_pull_request))?
            .required("branchPullRequest", nullable(linked_pull_request))?
            .done()
    }
}
