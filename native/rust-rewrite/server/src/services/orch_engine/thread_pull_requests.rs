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
