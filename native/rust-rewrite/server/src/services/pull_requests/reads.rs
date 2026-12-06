//! The family's reads. Each one resolves the project, spends one credential and maps GitHub's
//! answer onto the contract shape.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::bitbucket;
use super::convert;
use super::decode::{FilterOptionsInput, ListFilters, ListInput, Reference};
use super::errors;
use super::gh::{self, Credential};
use super::gitlab;
use super::graphql;
use super::projects::{self, Project, Target};

/// `PULL_REQUEST_SEARCH_MAX_ROWS` and `pageRows`.
const SEARCH_MAX_ROWS: u64 = 100;
/// `REPOSITORY_SEARCH_CHUNK`: how many repositories one search covers.
const SEARCH_CHUNK: usize = 100;
/// How many pages one read follows before it reports the rest as truncated.
const MAX_PAGES: usize = 10;

fn page_rows(rows: u64) -> u64 {
    rows.clamp(1, SEARCH_MAX_ROWS)
}

/// `observedAt`: milliseconds since the epoch, as `Date.now()` gives it.
pub fn observed_at() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as f64)
        .unwrap_or(0.0)
}

/// `listCursorKey`.
fn cursor_key(host: &str, repository: &str) -> String {
    format!("{host} {}", repository.to_lowercase())
}

/// The signed-in account on a host: `query RoutingIdentityViewer`.
pub struct Identity {
    pub account_id: String,
    pub viewer: String,
}

pub async fn identity(credential: &Credential) -> Result<Identity, Value> {
    let data = gh::graphql(
        credential,
        "routeIdentity",
        graphql::ROUTING_IDENTITY,
        json!({}),
    )
    .await?;
    let viewer = data.get("viewer").filter(|value| !value.is_null());
    let login = viewer.and_then(|viewer| convert::trimmed(viewer.get("login")));
    let account = viewer
        .and_then(|viewer| viewer.get("databaseId"))
        .and_then(|id| match id {
            Value::Number(number) => Some(number.to_string()),
            Value::String(text) => Some(text.clone()),
            _ => None,
        });
    match (login, account) {
        (Some(viewer), Some(account_id)) if !account_id.trim().is_empty() => {
            Ok(Identity { account_id, viewer })
        }
        _ => Err(errors::operation(
            "routeIdentity",
            "The signed-in account could not be verified.",
        )),
    }
}

/// `pullRequests.routingIdentity`.
pub async fn routing_identity(host: &str) -> Result<Value, Value> {
    let credential = gh::credential(host).await?;
    let identity = identity(&credential).await?;
    Ok(json!({
        "accountId": identity.account_id,
        "host": credential.host,
        "provider": "github",
        "viewer": identity.viewer,
    }))
}

/// `pullRequests.routing`.
pub async fn routing(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let identity = identity(credential).await?;
    Ok(json!({
        "accountId": identity.account_id,
        "host": target.host,
        "provider": "github",
        "viewer": identity.viewer,
        "projectTitle": target.project.title,
        "workspaceRoot": target.project.root.to_string_lossy(),
    }))
}

/// `qualifierValue`: a label or login cannot hold a quote, so one is stripped rather than escaped.
fn qualifier_value(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "").trim())
}

/// `resolvePullRequestAuthorFilter`: `author:me` names whoever is signed in.
fn resolve_author(author: &str, viewer: &str) -> String {
    let trimmed = author.trim();
    let bare = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if bare.eq_ignore_ascii_case("me") && !viewer.trim().is_empty() {
        viewer.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// `REVIEW_QUALIFIERS`.
fn review_qualifier(review: &str) -> &'static str {
    match review {
        "approved" => "approved",
        "changes-requested" => "changes_requested",
        "review-required" => "required",
        _ => "none",
    }
}

/// `filterQualifiers`.
fn filter_qualifiers(filters: Option<&ListFilters>, viewer: &str) -> Vec<String> {
    let Some(filters) = filters else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for group in &filters.labels {
        if group.is_empty() {
            continue;
        }
        // A comma within a qualifier means OR to GitHub.
        let names: Vec<String> = group.iter().map(|name| qualifier_value(name)).collect();
        parts.push(format!("label:{}", names.join(",")));
    }
    for label in &filters.excluded_labels {
        parts.push(format!("-label:{}", qualifier_value(label)));
    }
    if let Some(author) = &filters.author {
        parts.push(format!(
            "author:{}",
            qualifier_value(&resolve_author(author, viewer))
        ));
    }
    if let Some(draft) = filters.draft {
        parts.push(format!("draft:{}", draft == "only"));
    }
    if let Some(review) = filters.review {
        parts.push(format!("review:{}", review_qualifier(review)));
    }
    if let Some(checks) = filters.checks {
        parts.push(format!(
            "status:{}",
            if checks == "passing" {
                "success"
            } else {
                "failure"
            }
        ));
    }
    parts
}

/// `SEARCH_REPOSITORY`: an unquoted `repo:` value must not be able to inject a qualifier.
fn is_search_repository(repository: &str) -> bool {
    let mut parts = repository.split('/');
    let ok = |part: Option<&str>| {
        part.is_some_and(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
    };
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

/// `searchPhrase`: free text is quoted so it cannot be read as a qualifier.
fn search_phrase(query: &str) -> String {
    format!("\"{}\"", query.replace('"', ""))
}

/// `searchQuery`.
fn search_query(repositories: &[String], input: &ListInput, viewer: &str) -> Option<String> {
    if repositories.is_empty() || !repositories.iter().all(|one| is_search_repository(one)) {
        return None;
    }
    let mut parts: Vec<String> = vec!["is:pr".to_owned()];
    match input.state {
        "open" => parts.push("is:open".to_owned()),
        "closed" => {
            parts.push("is:closed".to_owned());
            parts.push("is:unmerged".to_owned());
        }
        "merged" => parts.push("is:merged".to_owned()),
        _ => {}
    }
    match input.involvement {
        "authored" => parts.push(format!("author:{viewer}")),
        "reviewing" => parts.push(format!("review-requested:{viewer}")),
        _ => {}
    }
    if let Some(query) = input
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    {
        parts.push(search_phrase(query));
    }
    parts.extend(filter_qualifiers(input.filters.as_ref(), viewer));
    parts.push("sort:updated-desc".to_owned());
    parts.extend(repositories.iter().map(|one| format!("repo:{one}")));
    Some(parts.join(" "))
}

/// `matchesFilters`: the row filters the server re-checks, so a host that answers loosely does
/// not widen the listing.
fn matches_filters(entry: &Value, filters: Option<&ListFilters>, viewer: &str) -> bool {
    let Some(filters) = filters else { return true };
    let names: Vec<String> = entry
        .get("labels")
        .and_then(Value::as_array)
        .map(|labels| {
            labels
                .iter()
                .filter_map(|label| label.get("name").and_then(Value::as_str))
                .map(|name| name.trim().to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let holds = |label: &str| names.contains(&label.trim().to_lowercase());
    if let Some(draft) = filters.draft {
        let is_draft = entry
            .get("isDraft")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if is_draft != (draft == "only") {
            return false;
        }
    }
    if let Some(review) = filters.review {
        let decision = entry.get("reviewDecision").and_then(Value::as_str);
        let matches = if review == "none" {
            decision.is_none()
        } else {
            decision == Some(review)
        };
        if !matches {
            return false;
        }
    }
    if let Some(checks) = filters.checks
        && entry.get("checksState").and_then(Value::as_str) != Some(checks)
    {
        return false;
    }
    if !filters
        .labels
        .iter()
        .all(|group| group.iter().any(|label| holds(label)))
    {
        return false;
    }
    if filters.excluded_labels.iter().any(|label| holds(label)) {
        return false;
    }
    if let Some(author) = &filters.author {
        let wanted = resolve_author(author, viewer).to_lowercase();
        let login = entry
            .get("author")
            .and_then(|author| author.get("login"))
            .and_then(Value::as_str)
            .map(str::to_lowercase);
        if login.as_deref() != Some(wanted.as_str()) {
            return false;
        }
    }
    true
}

/// One `PullRequestProviderSummary`.
fn provider_summary(
    host: &str,
    project_count: usize,
    project_ids: &[String],
    viewer: Option<&str>,
    detail: Option<String>,
) -> Value {
    json!({
        "host": host,
        "kind": "github",
        "searchesOnHost": true,
        "actions": convert::github_capabilities()["actions"],
        "projectCount": project_count.max(1),
        "projectIds": project_ids,
        "configured": viewer.is_some(),
        "detail": detail.map_or(Value::Null, Value::String),
    })
}

/// What a provider that could not be read says about itself, as `providerDetail` does.
fn provider_detail(error: &Value) -> String {
    error
        .get("requirement")
        .and_then(Value::as_str)
        .or_else(|| error.get("detail").and_then(Value::as_str))
        .unwrap_or("This host could not be read.")
        .to_owned()
}

/// `pullRequests.list`.
pub async fn list(state_dir: &std::path::Path, input: &ListInput) -> Result<Value, Value> {
    let scoped = projects::scoped(state_dir, &input.project_ids, input.host.as_deref());
    // Driver choice by provider: a host whose projects are all one forge's is read by its driver.
    let driven = gitlab::list(&scoped, input).await;
    let mut hosts: Vec<String> = Vec::new();
    for project in &scoped {
        if !hosts.contains(&project.host) {
            hosts.push(project.host.clone());
        }
    }
    let mut viewers: Map<String, Value> = Map::new();
    let mut providers: Vec<Value> = Vec::new();
    let mut credentials: Vec<(String, Credential)> = Vec::new();
    // What the Bitbucket drivers read, merged in once this listing's own lists exist.
    let mut bitbucket_reads: Vec<bitbucket::HostRead> = Vec::new();
    for host in &hosts {
        if driven.claims(host) {
            continue;
        }
        let on_host: Vec<&Project> = scoped.iter().filter(|one| &one.host == host).collect();
        let ids: Vec<String> = on_host.iter().map(|one| one.id.clone()).collect();
        let unsupported = on_host.iter().any(|one| one.provider != "github");
        if unsupported {
            // Each module picks its driver by provider: a Bitbucket host is browsed through its
            // own driver, and every other host answers as it did before.
            if let Some(read) = bitbucket::list_host(state_dir, &on_host, host, input).await {
                providers.push(read.provider.clone());
                if let Some(viewer) = &read.viewer {
                    viewers.insert(host.clone(), json!(viewer));
                }
                bitbucket_reads.push(read);
                continue;
            }
            providers.push(json!({
                "host": host,
                "kind": on_host[0].provider,
                "searchesOnHost": false,
                "actions": [],
                "projectCount": on_host.len().max(1),
                "projectIds": ids,
                "configured": false,
                "detail": "This host cannot be browsed here yet.",
            }));
            continue;
        }
        match gh::credential(host).await {
            Ok(credential) => match identity(&credential).await {
                Ok(identity) => {
                    viewers.insert(host.clone(), json!(identity.viewer));
                    providers.push(provider_summary(
                        host,
                        on_host.len(),
                        &ids,
                        Some(&identity.viewer),
                        None,
                    ));
                    credentials.push((host.clone(), credential));
                }
                Err(error) => providers.push(provider_summary(
                    host,
                    on_host.len(),
                    &ids,
                    None,
                    Some(provider_detail(&error)),
                )),
            },
            Err(error) => providers.push(provider_summary(
                host,
                on_host.len(),
                &ids,
                None,
                Some(provider_detail(&error)),
            )),
        }
    }
    let mut entries: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut next_cursors: BTreeMap<String, String> = BTreeMap::new();
    let mut truncated = false;
    for read in bitbucket_reads {
        entries.extend(read.entries);
        errors.extend(read.errors);
        truncated = truncated || read.truncated;
    }
    let cursors: BTreeMap<&str, &str> = input
        .cursors
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let at = observed_at();
    for (host, credential) in &credentials {
        let viewer = viewers
            .get(host)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let on_host: Vec<&Project> = scoped.iter().filter(|one| &one.host == host).collect();
        // Every repository on one host is read by one search, as GitHub's host-wide list scope is.
        for chunk in on_host.chunks(SEARCH_CHUNK) {
            let repositories: Vec<String> =
                chunk.iter().map(|one| one.repository.clone()).collect();
            let Some(query) = search_query(&repositories, input, &viewer) else {
                for project in chunk {
                    errors.push(json!({
                        "projectId": project.id,
                        "projectTitle": project.title,
                        "message": format!("{} could not be read.", project.repository),
                    }));
                }
                continue;
            };
            // Every repository of a chunk shares the search, so they share its cursor too.
            let after = chunk
                .iter()
                .find_map(|project| cursors.get(cursor_key(host, &project.repository).as_str()))
                .map(|cursor| (*cursor).to_owned());
            let rows = search_rows(credential, &query, input.limit, after).await;
            let page = match rows {
                Ok(page) => page,
                Err(error) => {
                    let message = provider_detail(&error);
                    for project in chunk {
                        errors.push(json!({
                            "projectId": project.id,
                            "projectTitle": project.title,
                            "message": message,
                        }));
                    }
                    continue;
                }
            };
            if page.truncated {
                truncated = true;
            }
            for row in &page.rows {
                let repository = row
                    .get("repository")
                    .and_then(|repo| convert::trimmed(repo.get("nameWithOwner")))
                    .unwrap_or_default()
                    .to_lowercase();
                let Some(project) = chunk
                    .iter()
                    .find(|project| project.repository == repository)
                    .or_else(|| chunk.first())
                else {
                    continue;
                };
                let origin = convert::Origin {
                    provider: &project.provider,
                    project_id: &project.id,
                    project_title: &project.title,
                    workspace_root: "",
                    host,
                    repository: &repository,
                    viewer: &viewer,
                    observed_at: at,
                };
                let Some(entry) = convert::list_entry(row, &origin) else {
                    continue;
                };
                if matches_filters(&entry, input.filters.as_ref(), &viewer) {
                    entries.push(entry);
                }
            }
            if let Some(cursor) = page.next_cursor {
                for project in chunk {
                    next_cursors.insert(cursor_key(host, &project.repository), cursor.clone());
                }
            }
        }
    }
    driven.merge(
        &mut viewers,
        &mut providers,
        &mut entries,
        &mut errors,
        &mut next_cursors,
        &mut truncated,
    );
    // A repository whose host could not be read is retried from where it stopped.
    for project in &scoped {
        if viewers.contains_key(&project.host) {
            continue;
        }
        let key = cursor_key(&project.host, &project.repository);
        if let Some(cursor) = cursors.get(key.as_str()) {
            next_cursors.insert(key, (*cursor).to_owned());
        }
    }
    entries.sort_by(|left, right| {
        let at = |value: &Value| {
            value
                .get("updatedAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        at(right).cmp(&at(left))
    });
    let cursors_out: Map<String, Value> = next_cursors
        .into_iter()
        .map(|(key, value)| (key, json!(value)))
        .collect();
    Ok(json!({
        "viewers": viewers,
        "providers": providers,
        "entries": entries,
        "errors": errors,
        "truncated": truncated || !cursors_out.is_empty(),
        "nextCursors": cursors_out,
    }))
}

struct SearchPage {
    rows: Vec<Value>,
    truncated: bool,
    next_cursor: Option<String>,
}

async fn search_rows(
    credential: &Credential,
    query: &str,
    limit: u64,
    after: Option<String>,
) -> Result<SearchPage, Value> {
    let data = gh::graphql(
        credential,
        "listChangeRequestsAcross",
        &graphql::pull_request_search(),
        json!({
            "q": query,
            "first": page_rows(limit),
            "after": after,
            "stacks": false,
            "stats": false,
        }),
    )
    .await?;
    let search = data.get("search");
    let rows: Vec<Value> = convert::nodes(search)
        .into_iter()
        .filter(|node| node.get("__typename").and_then(Value::as_str) == Some("PullRequest"))
        .cloned()
        .collect();
    let next = convert::next_cursor(search);
    Ok(SearchPage {
        truncated: next.is_some(),
        next_cursor: next,
        rows,
    })
}

/// `pullRequests.listStats`: the line counts the listing left out.
pub async fn list_stats(state_dir: &std::path::Path, refs: &[Reference]) -> Result<Value, Value> {
    let mut stats: Vec<Value> = Vec::new();
    for reference in refs {
        let Ok(target) = projects::require(state_dir, reference) else {
            continue;
        };
        if target.project.provider == gitlab::KIND {
            // Driver choice by provider: that forge's own driver reads its counts.
            if let Some(stat) = gitlab::list_stat(&target).await {
                stats.push(stat);
            }
            continue;
        }
        if target.project.provider != "github" {
            // Each module picks its driver by provider.
            if let Some(stat) = bitbucket::stats(state_dir, &target).await {
                stats.push(stat);
            }
            continue;
        }
        let Ok((owner, name)) = target.owner_and_name() else {
            continue;
        };
        let Ok(credential) = gh::credential(&target.host).await else {
            continue;
        };
        let read = gh::graphql(
            &credential,
            "listStats",
            graphql::PULL_REQUEST_STATS,
            json!({ "owner": owner, "name": name, "number": target.number }),
        )
        .await;
        let Ok(data) = read else { continue };
        let Some(pr) = data
            .get("repository")
            .and_then(|repo| repo.get("pullRequest"))
            .filter(|value| !value.is_null())
        else {
            continue;
        };
        stats.push(json!({
            "projectId": target.project.id,
            "host": target.host,
            "repository": target.repository,
            "number": target.number,
            "additions": pr.get("additions").and_then(Value::as_u64).unwrap_or(0),
            "deletions": pr.get("deletions").and_then(Value::as_u64).unwrap_or(0),
        }));
    }
    Ok(json!({ "stats": stats }))
}

/// `pullRequests.filterOptions`.
pub async fn filter_options(
    state_dir: &std::path::Path,
    input: &FilterOptionsInput,
) -> Result<Value, Value> {
    let scoped = projects::scoped(state_dir, &input.project_ids, input.host.as_deref());
    // Driver choice by provider: with no GitHub project in scope, a forge with its own driver
    // answers for its own.
    if !scoped.iter().any(|one| one.provider == "github")
        && let Some(project) = scoped.iter().find(|one| one.provider == gitlab::KIND)
    {
        return gitlab::filter_options(project, input).await;
    }
    let Some(project) = scoped.iter().find(|one| one.provider == "github") else {
        return Err(errors::provider_unsupported());
    };
    let Some((owner, name)) = project.repository.split_once('/') else {
        return Err(errors::operation(
            "filterOptions",
            "Pass repository as owner/repo, without the host.",
        ));
    };
    let credential = gh::credential(&project.host).await?;
    let mut labels: Vec<Value> = Vec::new();
    let mut authors: Vec<Value> = Vec::new();
    let mut references: Vec<Value> = Vec::new();
    let truncated;
    match input.kind {
        "labels" => {
            let data = gh::graphql(
                &credential,
                "listRepositoryLabels",
                graphql::REPOSITORY_LABELS,
                json!({ "owner": owner, "name": name, "query": input.query }),
            )
            .await?;
            let connection = data
                .get("repository")
                .filter(|value| !value.is_null())
                .and_then(|repository| repository.get("labels"));
            labels = convert::labels(&convert::nodes(connection));
            truncated = has_next_page(connection);
        }
        "authors" => {
            let data = gh::graphql(
                &credential,
                "listRepositoryAuthors",
                graphql::REPOSITORY_AUTHORS,
                json!({ "owner": owner, "name": name, "query": input.query }),
            )
            .await?;
            let connection = data
                .get("repository")
                .filter(|value| !value.is_null())
                .and_then(|repository| repository.get("mentionableUsers"));
            authors = convert::nodes(connection)
                .iter()
                .map(|node| convert::actor(Some(node)))
                .filter(|actor| !actor.is_null())
                .collect();
            truncated = has_next_page(connection);
        }
        _ => {
            // GitHub writes every bare reference through `#`, so another sigil matches nothing.
            if input.sigil.is_some_and(|sigil| sigil != "#") {
                return Ok(json!({
                    "labels": [], "authors": [], "references": [], "truncated": false,
                }));
            }
            let query = input.query.clone().unwrap_or_default();
            let exact = query.parse::<u64>().ok().filter(|number| *number >= 1);
            let search = format!(
                "repo:{} {}",
                project.repository,
                if query.is_empty() {
                    "sort:updated-desc".to_owned()
                } else {
                    search_phrase(&query)
                }
            );
            let data = gh::graphql(
                &credential,
                "searchRepositoryReferences",
                graphql::REPOSITORY_REFERENCES,
                json!({
                    "owner": owner,
                    "name": name,
                    "q": search,
                    "number": exact.unwrap_or(1),
                    "exact": exact.is_some(),
                }),
            )
            .await?;
            let connection = data.get("search");
            let mut found: Vec<Value> = convert::nodes(connection)
                .iter()
                .filter_map(|node| reference_candidate(node))
                .collect();
            if let Some(direct) = data
                .get("repository")
                .filter(|value| !value.is_null())
                .and_then(|repository| repository.get("issueOrPullRequest"))
                .filter(|value| !value.is_null())
                .and_then(reference_candidate)
                && !found
                    .iter()
                    .any(|candidate| candidate["number"] == direct["number"])
            {
                found.insert(0, direct);
            }
            truncated = has_next_page(connection);
            references = found;
        }
    }
    Ok(json!({
        "labels": labels,
        "authors": authors,
        "references": references,
        "truncated": truncated,
    }))
}

fn has_next_page(connection: Option<&Value>) -> bool {
    connection
        .and_then(|value| value.get("pageInfo"))
        .and_then(|page| page.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// `ReferenceCandidate` as `PullRequestReferenceCandidate`.
fn reference_candidate(node: &Value) -> Option<Value> {
    let number = node.get("number").and_then(Value::as_u64)?;
    let is_pull_request = node.get("__typename").and_then(Value::as_str) == Some("PullRequest");
    let state = convert::trimmed(node.get(if is_pull_request {
        "pullRequestState"
    } else {
        "issueState"
    }))
    .unwrap_or_default()
    .to_uppercase();
    Some(json!({
        "reference": format!("#{number}"),
        "kind": if is_pull_request { "change-request" } else { "issue" },
        "number": number,
        "title": node.get("title").and_then(Value::as_str).unwrap_or(""),
        "state": match state.as_str() {
            "MERGED" => "merged",
            "CLOSED" => "closed",
            _ => "open",
        },
    }))
}

/// `pullRequests.summary`.
pub async fn summary(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        "summary",
        graphql::PULL_REQUEST_SUMMARY,
        json!({ "owner": owner, "name": name, "number": target.number }),
    )
    .await?;
    let pr = data
        .get("repository")
        .and_then(|repository| repository.get("pullRequest"))
        .filter(|value| !value.is_null())
        .ok_or_else(|| errors::not_found("summary", "GitHub has no such change request."))?;
    convert::summary(
        pr,
        &target.project.provider,
        &target.project.id,
        &target.repository,
        observed_at(),
    )
    .ok_or_else(|| errors::operation("summary", "GitHub's answer was missing a required field."))
}

/// `pullRequests.preview`.
pub async fn preview(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        "preview",
        graphql::PULL_REQUEST_PREVIEW,
        json!({ "owner": owner, "name": name, "number": target.number }),
    )
    .await?;
    let pr = data
        .get("repository")
        .and_then(|repository| repository.get("pullRequest"))
        .filter(|value| !value.is_null())
        .ok_or_else(|| errors::not_found("preview", "GitHub has no such change request."))?;
    convert::preview(pr, &target.project.id, &target.repository, observed_at()).ok_or_else(|| {
        errors::operation("preview", "GitHub's answer was missing a required field.")
    })
}

/// `pullRequests.detail`.
pub async fn detail(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let viewer = identity(credential).await?.viewer;
    let github_dot_com = target.host == "github.com" || target.host.ends_with(".ghe.com");
    let data = gh::graphql(
        credential,
        "detail",
        &graphql::pull_request_core(),
        json!({
            "owner": owner,
            "name": name,
            "number": target.number,
            "headRef": format!("refs/pull/{}/head", target.number),
            // An older Enterprise Server knows neither field, and an unknown field fails a read.
            "required": github_dot_com,
            "requestedReviewers": 100,
            "mergeQueue": github_dot_com,
        }),
    )
    .await?;
    let root = target.project.root.to_string_lossy();
    let origin = convert::Origin {
        provider: &target.project.provider,
        project_id: &target.project.id,
        project_title: &target.project.title,
        workspace_root: &root,
        host: &target.host,
        repository: &target.repository,
        viewer: &viewer,
        observed_at: observed_at(),
    };
    convert::detail(&data, &origin)
        .ok_or_else(|| errors::not_found("detail", "GitHub has no such change request."))
}

/// `pullRequests.checks`.
pub async fn checks(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let github_dot_com = target.host == "github.com" || target.host.ends_with(".ghe.com");
    let mut after: Option<String> = None;
    let mut contexts: Vec<Value> = Vec::new();
    let mut pull_request = Value::Null;
    for _ in 0..MAX_PAGES {
        let data = gh::graphql(
            credential,
            "checks",
            &graphql::pull_request_check_contexts(),
            json!({
                "owner": owner,
                "name": name,
                "number": target.number,
                "required": github_dot_com,
                "after": after,
            }),
        )
        .await?;
        let pr = data
            .get("repository")
            .and_then(|repository| repository.get("pullRequest"))
            .filter(|value| !value.is_null())
            .cloned()
            .ok_or_else(|| errors::not_found("checks", "GitHub has no such change request."))?;
        let rollup = convert::nodes(pr.get("commits"))
            .first()
            .and_then(|commit| commit.get("commit"))
            .and_then(|commit| commit.get("statusCheckRollup"))
            .filter(|value| !value.is_null())
            .cloned();
        let connection = rollup.as_ref().and_then(|rollup| rollup.get("contexts"));
        contexts.extend(convert::check_contexts(&convert::nodes(connection)));
        let next = convert::next_cursor(connection);
        pull_request = pr;
        match next {
            Some(cursor) => after = Some(cursor),
            None => break,
        }
    }
    if pull_request.is_null() {
        return Ok(Value::Null);
    }
    let borrowed: Vec<&Value> = contexts.iter().collect();
    Ok(convert::checks_result(
        &pull_request,
        &borrowed,
        observed_at(),
    ))
}

/// The head commit alone, which the review guide reports as `currentHeadSha`.
pub async fn head_sha(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        "reviewGuide",
        graphql::PULL_REQUEST_HEAD_SHA,
        json!({ "owner": owner, "name": name, "number": target.number }),
    )
    .await?;
    Ok(data
        .get("repository")
        .and_then(|repository| repository.get("pullRequest"))
        .filter(|value| !value.is_null())
        .map(|pr| convert::trimmed(pr.get("headRefOid")).map_or(Value::Null, Value::String))
        .unwrap_or(Value::Null))
}

/// `pullRequests.stack`.
pub async fn stack(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        "stack",
        graphql::PULL_REQUEST_STACK,
        json!({ "owner": owner, "name": name, "number": target.number }),
    )
    .await;
    let data = match data {
        Ok(data) => data,
        // A host that does not know stacks refuses the field; the original answers with no stack.
        Err(error) if error["_tag"] == json!("PullRequestOperationError") => {
            return Ok(Value::Null);
        }
        Err(error) => return Err(error),
    };
    let pr = data
        .get("repository")
        .and_then(|repository| repository.get("pullRequest"))
        .filter(|value| !value.is_null())
        .ok_or_else(|| errors::not_found("stack", "GitHub has no such change request."))?;
    let Some(stack) = pr.get("stack").filter(|value| !value.is_null()) else {
        return Ok(Value::Null);
    };
    let layers: Vec<Value> = convert::nodes(stack.get("pullRequests"))
        .iter()
        .filter_map(|layer| {
            let mut built = Map::new();
            built.insert("number".to_owned(), json!(layer.get("number")?.as_u64()?));
            if let Some(title) = layer.get("title").and_then(Value::as_str) {
                built.insert("title".to_owned(), json!(title));
            }
            if let Some(draft) = layer.get("isDraft").and_then(Value::as_bool) {
                built.insert("isDraft".to_owned(), json!(draft));
            }
            if let Some(head) = convert::trimmed(layer.get("headRefOid")) {
                built.insert("headSha".to_owned(), json!(head));
            }
            built.insert(
                "headBranch".to_owned(),
                json!(convert::trimmed(layer.get("headRefName"))?),
            );
            built.insert("state".to_owned(), json!(convert::state(layer)));
            Some(Value::Object(built))
        })
        .collect();
    Ok(json!({
        "id": convert::trimmed(stack.get("id"))
            .unwrap_or_else(|| format!("{}#{}", target.repository, target.number)),
        "number": stack.get("number").and_then(Value::as_u64).unwrap_or(target.number),
        "url": convert::trimmed(pr.get("url")).unwrap_or_default(),
        "base": convert::trimmed(stack.get("baseRefName")).unwrap_or_default(),
        "layers": layers,
    }))
}

/// `pullRequests.activity`: the conversation, the review threads and the newest commits.
pub async fn activity(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let mut comment_nodes: Vec<Value> = Vec::new();
    let mut review_nodes: Vec<Value> = Vec::new();
    let mut commit_nodes: Vec<Value> = Vec::new();
    let mut author = Value::Null;
    let mut comments_after: Option<String> = None;
    let mut reviews_after: Option<String> = None;
    let mut with_comments = true;
    let mut with_reviews = true;
    let mut truncated = false;
    let mut head = true;
    for page in 0..MAX_PAGES {
        let data = gh::graphql(
            credential,
            "activity",
            graphql::PULL_REQUEST_ACTIVITY,
            json!({
                "owner": owner,
                "name": name,
                "number": target.number,
                "head": head,
                "withComments": with_comments,
                "commentsAfter": comments_after,
                "withReviews": with_reviews,
                "reviewsAfter": reviews_after,
            }),
        )
        .await?;
        let pr = data
            .get("repository")
            .and_then(|repository| repository.get("pullRequest"))
            .filter(|value| !value.is_null())
            .cloned()
            .ok_or_else(|| errors::not_found("activity", "GitHub has no such change request."))?;
        if head {
            author = convert::actor(pr.get("author"));
            commit_nodes = convert::nodes(pr.get("commits"))
                .into_iter()
                .cloned()
                .collect();
            head = false;
        }
        if with_comments {
            let connection = pr.get("comments");
            comment_nodes.extend(convert::nodes(connection).into_iter().cloned());
            comments_after = convert::next_cursor(connection);
            with_comments = comments_after.is_some();
        }
        if with_reviews {
            let connection = pr.get("reviews");
            review_nodes.extend(convert::nodes(connection).into_iter().cloned());
            reviews_after = convert::next_cursor(connection);
            with_reviews = reviews_after.is_some();
        }
        if !with_comments && !with_reviews {
            break;
        }
        if page + 1 == MAX_PAGES {
            truncated = true;
        }
    }
    let threads = review_threads(target, credential, owner, name).await?;
    let comments = convert::comments(
        &comment_nodes.iter().collect::<Vec<&Value>>(),
        &review_nodes.iter().collect::<Vec<&Value>>(),
    );
    let mut built = Map::new();
    built.insert("author".to_owned(), author);
    built.insert("reviewers".to_owned(), Value::Array(threads.reviewers));
    built.insert("commentCount".to_owned(), json!(comments.len()));
    built.insert("comments".to_owned(), Value::Array(comments));
    built.insert("commentsTruncated".to_owned(), json!(truncated));
    built.insert(
        "reviewThreadsTruncated".to_owned(),
        json!(threads.truncated),
    );
    built.insert("reviewThreads".to_owned(), Value::Array(threads.threads));
    built.insert("reactions".to_owned(), Value::Array(threads.reactions));
    built.insert(
        "commits".to_owned(),
        Value::Array(convert::commits(
            &commit_nodes.iter().collect::<Vec<&Value>>(),
        )),
    );
    Ok(Value::Object(built))
}

struct Threads {
    threads: Vec<Value>,
    reviewers: Vec<Value>,
    reactions: Vec<Value>,
    truncated: bool,
}

async fn review_threads(
    target: &Target,
    credential: &Credential,
    owner: &str,
    name: &str,
) -> Result<Threads, Value> {
    let data = gh::graphql(
        credential,
        "reviewThreads",
        &graphql::review_threads(),
        json!({
            "owner": owner,
            "name": name,
            "number": target.number,
            "requestedReviewers": 100,
        }),
    )
    .await?;
    let viewer = convert::trimmed(data.get("viewer").and_then(|viewer| viewer.get("login")))
        .unwrap_or_default();
    let pr = data
        .get("repository")
        .and_then(|repository| repository.get("pullRequest"))
        .filter(|value| !value.is_null())
        .ok_or_else(|| errors::not_found("reviewThreads", "GitHub has no such change request."))?;
    let can_resolve = pr.get("viewerDidAuthor").and_then(Value::as_bool) == Some(true)
        || pr.get("viewerCanUpdate").and_then(Value::as_bool) != Some(false);
    let mut threads: Vec<Value> = Vec::new();
    let mut after = {
        let connection = pr.get("reviewThreads");
        for thread in convert::nodes(connection) {
            if let Some(built) = convert::review_thread(thread, &viewer, can_resolve) {
                threads.push(built);
            }
        }
        convert::next_cursor(connection)
    };
    let mut truncated = false;
    for page in 0..MAX_PAGES {
        let Some(cursor) = after.clone() else { break };
        if page + 1 == MAX_PAGES {
            truncated = true;
            break;
        }
        let later = gh::graphql(
            credential,
            "reviewThreadPages",
            &graphql::review_thread_pages(),
            json!({
                "owner": owner,
                "name": name,
                "number": target.number,
                "after": cursor,
            }),
        )
        .await?;
        let connection = later
            .get("repository")
            .and_then(|repository| repository.get("pullRequest"))
            .filter(|value| !value.is_null())
            .and_then(|pr| pr.get("reviewThreads"));
        for thread in convert::nodes(connection) {
            if let Some(built) = convert::review_thread(thread, &viewer, can_resolve) {
                threads.push(built);
            }
        }
        after = convert::next_cursor(connection);
    }
    // `reviewRequests` holds only outstanding requests, so `latestReviews` adds back whoever has
    // already reviewed.
    let mut reviewers: Vec<Value> = Vec::new();
    let mut push = |person: Value| {
        if person.is_null() {
            return;
        }
        let login = person.get("login").and_then(Value::as_str).unwrap_or("");
        if !reviewers
            .iter()
            .any(|seen| seen.get("login").and_then(Value::as_str) == Some(login))
        {
            reviewers.push(person);
        }
    };
    for request in convert::nodes(pr.get("reviewRequests")) {
        let raw = request.get("requestedReviewer");
        let person = convert::actor(raw);
        if person.is_null() {
            push(convert::requested_team(raw));
        } else {
            push(person);
        }
    }
    for review in convert::nodes(pr.get("latestReviews")) {
        push(convert::actor(review.get("author")));
    }
    Ok(Threads {
        threads,
        reviewers,
        reactions: convert::reactions(pr, &viewer),
        truncated,
    })
}

/// `pullRequests.threadComments`.
pub async fn thread_comments(
    target: &Target,
    credential: &Credential,
    thread_id: &str,
    cursor: &str,
) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        "threadComments",
        &graphql::review_thread_comments(),
        json!({
            "owner": owner,
            "name": name,
            "number": target.number,
            "threadId": thread_id,
            "after": cursor,
        }),
    )
    .await?;
    let viewer = convert::trimmed(data.get("viewer").and_then(|viewer| viewer.get("login")))
        .unwrap_or_default();
    let pull_request_id = data
        .get("repository")
        .and_then(|repository| repository.get("pullRequest"))
        .filter(|value| !value.is_null())
        .and_then(|pr| convert::trimmed(pr.get("id")));
    let node = data.get("node").filter(|value| !value.is_null());
    // A thread id from another pull request must not be readable through this one.
    let owning = node
        .and_then(|node| node.get("pullRequest"))
        .filter(|value| !value.is_null())
        .and_then(|pr| convert::trimmed(pr.get("id")));
    if owning.is_none() || owning != pull_request_id {
        return Err(errors::not_found(
            "threadComments",
            "That review thread is not on this change request.",
        ));
    }
    let connection = node.and_then(|node| node.get("comments"));
    let all = convert::nodes(connection);
    let visible: Vec<&Value> = all
        .iter()
        .copied()
        .filter(|comment| comment.get("isMinimized").and_then(Value::as_bool) != Some(true))
        .collect();
    let comments: Vec<Value> = visible
        .iter()
        .filter_map(|comment| convert::thread_comment(comment, &viewer))
        .collect();
    Ok(json!({
        "comments": comments,
        "nextCursor": convert::next_cursor(connection).map_or(Value::Null, Value::String),
        "hiddenCount": all.len().saturating_sub(visible.len()),
    }))
}

/// `pullRequests.filesViewed`.
pub async fn files_viewed(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let mut after: Option<String> = None;
    let mut files: Vec<Value> = Vec::new();
    let mut truncated = false;
    for page in 0..MAX_PAGES {
        let data = gh::graphql(
            credential,
            "filesViewed",
            graphql::PULL_REQUEST_FILES_VIEWED,
            json!({ "owner": owner, "name": name, "number": target.number, "after": after }),
        )
        .await?;
        let connection = data
            .get("repository")
            .and_then(|repository| repository.get("pullRequest"))
            .filter(|value| !value.is_null())
            .and_then(|pr| pr.get("files"));
        for node in convert::nodes(connection) {
            let Some(path) = node.get("path").and_then(Value::as_str) else {
                continue;
            };
            let state = match node.get("viewerViewedState").and_then(Value::as_str) {
                Some("VIEWED") => "viewed",
                Some("DISMISSED") => "dismissed",
                _ => continue,
            };
            files.push(json!({ "path": path, "state": state }));
        }
        match convert::next_cursor(connection) {
            Some(cursor) if page + 1 < MAX_PAGES => after = Some(cursor),
            Some(_) => {
                truncated = true;
                break;
            }
            None => break,
        }
    }
    Ok(json!({ "files": files, "truncated": truncated }))
}

/// `pullRequests.changeBreakdown`: null when the host has more files than one read covers,
/// because a split of part of a change would not add up to the totals shown beside it.
pub async fn change_breakdown(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let mut after: Option<String> = None;
    let mut files: Vec<(String, u64, u64)> = Vec::new();
    for page in 0..MAX_PAGES {
        let data = gh::graphql(
            credential,
            "changeBreakdown",
            graphql::PULL_REQUEST_FILE_STATS,
            json!({ "owner": owner, "name": name, "number": target.number, "after": after }),
        )
        .await?;
        let pr = data
            .get("repository")
            .and_then(|repository| repository.get("pullRequest"))
            .filter(|value| !value.is_null())
            .ok_or_else(|| {
                errors::not_found("changeBreakdown", "GitHub has no such change request.")
            })?;
        let connection = pr.get("files");
        for node in convert::nodes(connection) {
            let Some(path) = node.get("path").and_then(Value::as_str) else {
                continue;
            };
            files.push((
                path.to_owned(),
                node.get("additions").and_then(Value::as_u64).unwrap_or(0),
                node.get("deletions").and_then(Value::as_u64).unwrap_or(0),
            ));
        }
        match convert::next_cursor(connection) {
            Some(cursor) if page + 1 < MAX_PAGES => after = Some(cursor),
            Some(_) => return Ok(Value::Null),
            None => break,
        }
    }
    Ok(convert::change_breakdown(&files))
}

/// `pullRequests.diffFileContents`: the two sides of one changed file.
pub async fn diff_file_contents(
    target: &Target,
    credential: &Credential,
    change_type: &str,
    old_path: &str,
    new_path: &str,
    commit: Option<&str>,
) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    // A pull request read grants no arbitrary repository read: only its changed files.
    let changed = changes_file(target, credential, old_path, new_path).await?;
    if !changed {
        return Err(errors::not_found(
            "diffFileContents",
            "This file is not part of the change request.",
        ));
    }
    let pull = gh::rest(
        credential,
        "diffFileContents",
        "GET",
        &format!("repos/{owner}/{name}/pulls/{}", target.number),
        None,
    )
    .await?;
    let base = pull
        .get("base")
        .and_then(|side| convert::trimmed(side.get("sha")))
        .unwrap_or_default();
    let head = commit
        .map(str::to_owned)
        .or_else(|| {
            pull.get("head")
                .and_then(|side| convert::trimmed(side.get("sha")))
        })
        .unwrap_or_default();
    let old_contents = if change_type == "new" {
        String::new()
    } else {
        blob(credential, owner, name, &base, old_path).await?
    };
    let new_contents = if change_type == "deleted" {
        String::new()
    } else {
        blob(credential, owner, name, &head, new_path).await?
    };
    Ok(json!({ "oldContents": old_contents, "newContents": new_contents }))
}

/// Whether a path is one of the change's own files.
async fn changes_file(
    target: &Target,
    credential: &Credential,
    old_path: &str,
    new_path: &str,
) -> Result<bool, Value> {
    let (owner, name) = target.owner_and_name()?;
    for page in 1..=MAX_PAGES {
        let listed = gh::rest(
            credential,
            "diffFileContents",
            "GET",
            &format!(
                "repos/{owner}/{name}/pulls/{}/files?per_page=100&page={page}",
                target.number
            ),
            None,
        )
        .await?;
        let Some(items) = listed.as_array() else {
            return Ok(false);
        };
        for file in items {
            let filename = file.get("filename").and_then(Value::as_str);
            let previous = file.get("previous_filename").and_then(Value::as_str);
            if filename == Some(new_path)
                || filename == Some(old_path)
                || previous == Some(old_path)
            {
                return Ok(true);
            }
        }
        if items.len() < 100 {
            return Ok(false);
        }
    }
    Ok(false)
}

/// One file at one revision, through the REST contents endpoint.
async fn blob(
    credential: &Credential,
    owner: &str,
    name: &str,
    revision: &str,
    path: &str,
) -> Result<String, Value> {
    if revision.is_empty() {
        return Ok(String::new());
    }
    let encoded = path
        .split('/')
        .map(encode_path_segment)
        .collect::<Vec<String>>()
        .join("/");
    let read = gh::rest(
        credential,
        "diffFileContents",
        "GET",
        &format!("repos/{owner}/{name}/contents/{encoded}?ref={revision}"),
        None,
    )
    .await;
    let answer = match read {
        Ok(answer) => answer,
        // A side that does not hold the file reads as empty, as a diff's own missing side does.
        Err(error) if error.get("reason") == Some(&json!("not-found")) => return Ok(String::new()),
        Err(error) => return Err(error),
    };
    let Some(content) = answer.get("content").and_then(Value::as_str) else {
        return Ok(String::new());
    };
    let packed: String = content.chars().filter(|ch| !ch.is_whitespace()).collect();
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(packed)
        .map_err(|_| {
            errors::operation("diffFileContents", "GitHub's file contents did not decode.")
        })?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Percent-encodes one path segment, because a file name can hold any byte but `/`.
fn encode_path_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `pullRequests.reviewerCandidates`.
pub async fn reviewer_candidates(
    target: &Target,
    credential: &Credential,
    query: Option<&str>,
) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        "reviewerCandidates",
        graphql::REVIEWER_CANDIDATES,
        json!({ "owner": owner, "name": name, "number": target.number, "query": query }),
    )
    .await?;
    let repository = data
        .get("repository")
        .filter(|value| !value.is_null())
        .ok_or_else(|| errors::not_found("reviewerCandidates", "GitHub has no such repository."))?;
    let pr = repository
        .get("pullRequest")
        .filter(|value| !value.is_null());
    let author = pr
        .and_then(|pr| pr.get("author"))
        .filter(|value| !value.is_null())
        .and_then(|author| convert::trimmed(author.get("login")));
    let mut requested: Vec<Value> = Vec::new();
    for request in convert::nodes(pr.and_then(|pr| pr.get("reviewRequests"))) {
        let raw = request.get("requestedReviewer");
        let person = convert::actor(raw);
        let (candidate, kind, id) = if person.is_null() {
            let team = convert::requested_team(raw);
            if team.is_null() {
                continue;
            }
            let slug = raw
                .and_then(|raw| convert::trimmed(raw.get("slug")))
                .or_else(|| {
                    team.get("login")
                        .and_then(Value::as_str)
                        .and_then(|login| login.rsplit('/').next())
                        .map(str::to_owned)
                });
            let Some(slug) = slug else { continue };
            (team, "team", slug)
        } else {
            let login = person
                .get("login")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (person, "user", login)
        };
        requested.push(candidate_entry(&candidate, kind, &id, true));
    }
    let mut candidates = requested.clone();
    for node in convert::nodes(repository.get("assignableUsers")) {
        let person = convert::actor(Some(node));
        if person.is_null() {
            continue;
        }
        let login = person
            .get("login")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        // An author cannot be asked to review their own change request.
        if author
            .as_deref()
            .is_some_and(|author| author.eq_ignore_ascii_case(&login))
        {
            continue;
        }
        if candidates
            .iter()
            .any(|seen| seen.get("id").and_then(Value::as_str) == Some(login.as_str()))
        {
            continue;
        }
        candidates.push(candidate_entry(&person, "user", &login, false));
    }
    Ok(json!({
        "candidates": candidates,
        "truncated": has_next_page(repository.get("assignableUsers")),
    }))
}

fn candidate_entry(actor: &Value, kind: &str, id: &str, requested: bool) -> Value {
    let mut built = actor.as_object().cloned().unwrap_or_default();
    built.insert("id".to_owned(), json!(id));
    built.insert("kind".to_owned(), json!(kind));
    built.insert("isRequested".to_owned(), json!(requested));
    Value::Object(built)
}

/// `pullRequests.labelCandidates`.
pub async fn label_candidates(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        "labelCandidates",
        graphql::LABEL_CANDIDATES,
        json!({ "owner": owner, "name": name, "number": target.number }),
    )
    .await?;
    let repository = data
        .get("repository")
        .filter(|value| !value.is_null())
        .ok_or_else(|| errors::not_found("labelCandidates", "GitHub has no such repository."))?;
    let applied: Vec<String> = convert::nodes(
        repository
            .get("pullRequest")
            .filter(|value| !value.is_null())
            .and_then(|pr| pr.get("labels")),
    )
    .iter()
    .filter_map(|label| convert::trimmed(label.get("name")))
    .collect();
    let repository_labels = convert::labels(&convert::nodes(repository.get("labels")));
    let known: Vec<String> = repository_labels
        .iter()
        .filter_map(|label| label.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect();
    // An applied label the repository page does not list stays removable.
    let mut candidates: Vec<Value> = applied
        .iter()
        .filter(|name| !known.contains(name))
        .map(|name| {
            json!({
                "name": name,
                "color": Value::Null,
                "description": Value::Null,
                "isApplied": true,
            })
        })
        .collect();
    for label in repository_labels {
        let name = label
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut built = label.as_object().cloned().unwrap_or_default();
        built.insert("isApplied".to_owned(), json!(applied.contains(&name)));
        candidates.push(Value::Object(built));
    }
    Ok(json!({
        "candidates": candidates,
        "truncated": has_next_page(repository.get("labels")),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::pull_requests::decode::Payload;

    fn list_input(payload: Value) -> ListInput {
        let fields = Payload::new("pullRequests.list", &payload).expect("object");
        ListInput::decode(&fields).expect("decodes")
    }

    #[test]
    fn a_search_names_the_state_the_involvement_and_each_repository() {
        let input = list_input(json!({ "state": "open", "involvement": "reviewing" }));
        let query =
            search_query(&["o/r".to_owned(), "o/s".to_owned()], &input, "me").expect("a query");
        assert_eq!(
            query,
            "is:pr is:open review-requested:me sort:updated-desc repo:o/r repo:o/s"
        );
    }

    #[test]
    fn a_closed_listing_excludes_merged_change_requests() {
        let input = list_input(json!({ "state": "closed" }));
        let query = search_query(&["o/r".to_owned()], &input, "me").expect("a query");
        assert!(query.contains("is:closed is:unmerged"));
    }

    #[test]
    fn a_repository_that_could_inject_a_qualifier_is_refused() {
        let input = list_input(json!({ "state": "all" }));
        assert!(search_query(&["o/r is:draft".to_owned()], &input, "me").is_none());
        assert!(search_query(&[], &input, "me").is_none());
    }

    #[test]
    fn filters_become_qualifiers_with_their_values_quoted() {
        let input = list_input(json!({
            "state": "all",
            "filters": {
                "labels": [["bug", "needs triage"]],
                "excludedLabels": ["wip"],
                "author": "@me",
                "draft": "hide",
                "review": "changes-requested",
                "checks": "failing",
            },
        }));
        let query = search_query(&["o/r".to_owned()], &input, "octo").expect("a query");
        assert!(query.contains("label:\"bug\",\"needs triage\""));
        assert!(query.contains("-label:\"wip\""));
        assert!(query.contains("author:\"octo\""));
        assert!(query.contains("draft:false"));
        assert!(query.contains("review:changes_requested"));
        assert!(query.contains("status:failure"));
    }

    #[test]
    fn a_free_text_query_is_quoted_so_it_cannot_be_a_qualifier() {
        let input = list_input(json!({ "state": "all", "query": "is:draft hello" }));
        let query = search_query(&["o/r".to_owned()], &input, "me").expect("a query");
        assert!(query.contains("\"is:draft hello\""));
    }

    #[test]
    fn the_server_rechecks_the_filters_the_host_answered() {
        let input = list_input(json!({ "state": "all", "filters": { "draft": "only" } }));
        let entry = json!({ "isDraft": false, "labels": [] });
        assert!(!matches_filters(&entry, input.filters.as_ref(), "me"));
        let draft = json!({ "isDraft": true, "labels": [] });
        assert!(matches_filters(&draft, input.filters.as_ref(), "me"));
    }

    #[test]
    fn a_cursor_is_keyed_by_host_and_repository() {
        assert_eq!(
            cursor_key("github.com", "Octo/Code"),
            "github.com octo/code"
        );
    }

    #[test]
    fn a_path_segment_is_encoded_byte_for_byte() {
        assert_eq!(encode_path_segment("a b.rs"), "a%20b.rs");
        assert_eq!(encode_path_segment("plain.rs"), "plain.rs");
    }

    #[test]
    fn a_reference_candidate_keeps_the_sigil_github_links() {
        let node =
            json!({ "__typename": "Issue", "number": 7, "title": "x", "issueState": "OPEN" });
        let built = reference_candidate(&node).expect("a candidate");
        assert_eq!(built["reference"], json!("#7"));
        assert_eq!(built["kind"], json!("issue"));
        assert_eq!(built["state"], json!("open"));
    }
}
