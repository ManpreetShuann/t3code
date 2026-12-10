//! Turning a fetched pull request summary into the fields and payloads the
//! sync commands carry, and the comparisons that decide whether anything
//! changed. Ported from the pure helpers of `PullRequestSyncReactor.ts`.

use serde_json::{Map, Value, json};
use url::Url;

use super::super::pull_request_keys::{self, KeySource};

pub type Fields = Map<String, Value>;

fn text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

/// A stored link or key as `normalizeThreadPullRequestKey` reads it.
pub fn link_source(link: &Value) -> KeySource<'_> {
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

/// `threadPullRequestKeyOf` of a link.
pub fn key_of(link: &Value) -> String {
    pull_request_keys::normalize_key(link_source(link)).text()
}

/// `normalizeThreadPullRequestKey(link).host`.
pub fn host_of(link: &Value) -> String {
    pull_request_keys::normalize_key(link_source(link)).host
}

/// `visibleThreadPullRequests`: tombstones prevent sync from re-adding
/// hidden members.
pub fn visible(links: &[Value]) -> Vec<Value> {
    links
        .iter()
        .filter(|link| text(link, "source") != Some("stack-dismissed"))
        .cloned()
        .collect()
}

/// `value ?? null` for a field the schema lets be null or absent.
fn or_null(value: Option<&Value>) -> &Value {
    value.unwrap_or(&Value::Null)
}

/// `snapshotFieldsOf`. Fields the contract does not let be null are left out
/// when the read reports null, as the original leaves out `undefined`.
pub fn snapshot_fields_of(summary: &Value) -> Fields {
    let mut fields = Fields::new();
    let copy = |fields: &mut Fields, key: &str| {
        fields.insert(key.to_owned(), or_null(summary.get(key)).clone());
    };
    for key in ["state", "title", "headBranch", "baseBranch"] {
        copy(&mut fields, key);
    }
    fields.insert(
        "isDraft".to_owned(),
        json!(summary.get("isDraft").and_then(Value::as_bool) == Some(true)),
    );
    copy(&mut fields, "updatedAt");
    copy(&mut fields, "closedAt");
    copy(&mut fields, "mergedAt");
    for key in ["author", "reviewDecision", "checksState"] {
        if let Some(value) = summary.get(key) {
            fields.insert(key.to_owned(), value.clone());
        }
    }
    for key in [
        "additions",
        "deletions",
        "changedFiles",
        "mergeability",
        "rebaseRequired",
    ] {
        if let Some(value) = summary.get(key).filter(|value| !value.is_null()) {
            fields.insert(key.to_owned(), value.clone());
        }
    }
    fields
}

/// `withKnownMergeability`: GitHub briefly returns unknown after base pushes;
/// other hosts may mean a lasting condition.
pub fn with_known_mergeability(
    previous: Option<&Value>,
    fields: &Fields,
    provider: &str,
) -> Fields {
    let previous = previous.filter(|previous| !previous.is_null());
    let unchanged = provider != "github"
        || fields.get("state").and_then(Value::as_str) != Some("open")
        || fields.get("mergeability").and_then(Value::as_str) != Some("unknown")
        || previous.and_then(|previous| previous.get("updatedAt")) != fields.get("updatedAt");
    if unchanged {
        return fields.clone();
    }
    let known = previous
        .filter(|previous| text(previous, "state") == Some("open"))
        .and_then(|previous| previous.get("mergeability"));
    match known {
        Some(known) if known.as_str() != Some("unknown") => {
            let mut next = fields.clone();
            next.insert("mergeability".to_owned(), known.clone());
            next
        }
        _ => fields.clone(),
    }
}

/// `avatarIdentity`: rotating ghe.com avatar tokens should not make
/// otherwise identical snapshots differ.
fn avatar_identity(avatar: Option<&Value>) -> Option<String> {
    let avatar = avatar?.as_str()?;
    let Ok(mut url) = Url::parse(avatar) else {
        return Some(avatar.to_owned());
    };
    let host = url.host_str().unwrap_or_default();
    if host != "ghe.com" && !host.ends_with(".ghe.com") {
        return Some(avatar.to_owned());
    }
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, _)| name != "token")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(kept)
            .finish();
        url.set_query(Some(&query));
    }
    Some(url.to_string())
}

/// `snapshotFieldsEqual`. The left side is a stored snapshot, the right the
/// fields of the host's answer.
pub fn snapshot_fields_equal(left: &Value, right: &Fields) -> bool {
    let strict = |key: &str| left.get(key) == right.get(key);
    let nullish = |key: &str| or_null(left.get(key)) == or_null(right.get(key));
    let login = |value: Option<&Value>| {
        value
            .and_then(|author| author.get("login"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let avatar = |value: Option<&Value>| avatar_identity(value.and_then(|a| a.get("avatarUrl")));
    [
        "state",
        "title",
        "headBranch",
        "baseBranch",
        "isDraft",
        "updatedAt",
    ]
    .into_iter()
    .all(strict)
        && nullish("closedAt")
        && nullish("mergedAt")
        && login(left.get("author")) == login(right.get("author"))
        && avatar(left.get("author")) == avatar(right.get("author"))
        && ["additions", "deletions", "changedFiles"]
            .into_iter()
            .all(strict)
        && nullish("reviewDecision")
        && nullish("checksState")
        && strict("mergeability")
        && strict("rebaseRequired")
}

/// `stacksEqual`: a null on either side only equals a null on the other.
pub fn stacks_equal(left: Option<&Value>, right: Option<&Value>) -> bool {
    let left = left.filter(|stack| !stack.is_null());
    let right = right.filter(|stack| !stack.is_null());
    let (Some(left), Some(right)) = (left, right) else {
        return left.is_none() && right.is_none();
    };
    let layers = |stack: &Value| stack.get("layers").and_then(Value::as_array).cloned();
    let (Some(left_layers), Some(right_layers)) = (layers(left), layers(right)) else {
        return false;
    };
    ["kind", "id", "number", "url", "base"]
        .into_iter()
        .all(|key| left.get(key) == right.get(key))
        && left_layers.len() == right_layers.len()
        && left_layers.iter().zip(&right_layers).all(|(a, b)| {
            ["number", "headBranch", "state"]
                .into_iter()
                .all(|key| a.get(key) == b.get(key))
        })
}

/// `nativeStackKeyOf`: stack ids are unique only within a repository, for
/// example GitHub's fallback to the stack number.
pub fn native_stack_key_of(link: &Value, stack: &Value) -> String {
    let key = pull_request_keys::normalize_key(link_source(link));
    format!(
        "{}/{}#stack:{}",
        key.host,
        key.repository,
        text(stack, "id").unwrap_or_default()
    )
}

/// `sameLayerNumbers`.
pub fn same_layer_numbers(left: &Value, right: &Value) -> bool {
    let numbers = |stack: &Value| -> Vec<Option<u64>> {
        stack
            .get("layers")
            .and_then(Value::as_array)
            .map(|layers| {
                layers
                    .iter()
                    .map(|layer| layer.get("number").and_then(Value::as_u64))
                    .collect()
            })
            .unwrap_or_default()
    };
    numbers(left) == numbers(right)
}

/// The host's stack as a thread keeps it: `{ kind: "native", ...stack }` as
/// `PullRequestService.stack` answers it without details.
pub fn native_stack(stack: &Value) -> Value {
    let layers: Vec<Value> = stack
        .get("layers")
        .and_then(Value::as_array)
        .map(|layers| {
            layers
                .iter()
                .map(|layer| {
                    json!({
                        "number": or_null(layer.get("number")),
                        "headBranch": or_null(layer.get("headBranch")),
                        "state": or_null(layer.get("state")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "kind": "native",
        "id": or_null(stack.get("id")),
        "number": or_null(stack.get("number")),
        "url": or_null(stack.get("url")),
        "base": or_null(stack.get("base")),
        "layers": layers,
    })
}

/// `hostUrlFor`: the host's address for the pull request, when it differs
/// from the one the link was given.
pub fn host_url_for(link: &Value, summary: &Value) -> Option<String> {
    let url = pull_request_keys::canonicalize_gitcafe_pull_request_url(text(summary, "url")?);
    if Some(url.as_str()) == text(link, "url") {
        return None;
    }
    let number = pull_request_keys::parse_change_request_url(&url)?.number;
    (Some(number) == link.get("number").and_then(Value::as_u64)).then_some(url)
}

/// `siblingChangeRequestUrl`: another layer of the stack `url` belongs to, in
/// its host's canonical shape. Hosts whose address is not the repository
/// path plus a route and the number (TanStack Source, Cursor Origin) are not
/// rebuilt here.
pub fn sibling_change_request_url(url: &str, number: u64) -> Option<String> {
    if !(1..=9_007_199_254_740_991).contains(&number) {
        return None;
    }
    pull_request_keys::parse_change_request_url(url)?;
    let parsed = Url::parse(url).ok()?;
    if matches!(
        parsed.host_str(),
        Some("source.tanstack.com" | "origin.cursor.com")
    ) {
        return None;
    }
    let path = parsed.path();
    for route in [
        "/-/merge_requests/",
        "/pull-requests/",
        "/pullrequest/",
        "/pulls/",
        "/pull/",
    ] {
        let Some(at) = path.find(route) else { continue };
        let digits = path[at + route.len()..]
            .split('/')
            .next()
            .unwrap_or_default();
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let repository = &path[..at];
        return Some(format!(
            "{}{repository}{route}{number}",
            parsed.origin().ascii_serialization()
        ));
    }
    None
}

/// The `thread.pull-request-link.sync` command `syncEntry` dispatches.
pub fn link_sync_command(
    command_id: &str,
    thread_id: &str,
    link: &Value,
    url: Option<&str>,
    fields: &Fields,
    synced_at: &str,
    stack: &Value,
) -> Value {
    let mut snapshot = fields.clone();
    snapshot.insert("syncedAt".to_owned(), json!(synced_at));
    let mut command = json!({
        "type": "thread.pull-request-link.sync",
        "commandId": command_id,
        "threadId": thread_id,
        "host": host_of(link),
        "repository": or_null(link.get("repository")),
        "number": or_null(link.get("number")),
        "snapshot": snapshot,
        "stack": stack,
    });
    if let Some(url) = url {
        command["url"] = json!(url);
    }
    command
}

/// The `thread.pull-request.link` command that adds a stack layer.
pub fn stack_link_command(
    command_id: &str,
    thread_id: &str,
    host: &str,
    repository: &str,
    number: u64,
    url: &str,
) -> Value {
    json!({
        "type": "thread.pull-request.link",
        "commandId": command_id,
        "threadId": thread_id,
        "host": host,
        "repository": repository,
        "number": number,
        "url": url,
        "source": "stack",
    })
}
