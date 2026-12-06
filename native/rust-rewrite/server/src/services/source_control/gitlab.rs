//! The GitLab driver of the `source_control` family: `GitLabSourceControlProvider` and the
//! sign-in state `gitLabAuthStatus` reads, with `GitLabIssueTracker` in the `issues` submodule.
//!
//! Everything here reaches GitLab the way the original does, through `glab`.

#[path = "gitlab_api.rs"]
pub mod api;
#[path = "gitlab_issue_json.rs"]
pub mod issue_json;
#[path = "gitlab_issues.rs"]
pub mod issues;
#[path = "gitlab_shared.rs"]
pub mod shared;

use std::time::Duration;

use serde_json::{Value, json};

use super::discovery::provider_auth;
use super::transport;
use api::{Failure, Kind};

/// The budget discovery's own auth probe gives a CLI.
const AUTH_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// `SourceControlProviderKind` for this driver.
pub const KIND: &str = "gitlab";
/// `GitLabSourceControlProvider.UNAVAILABLE`, which the family already words this way.
const UNAVAILABLE: &str = "The source control operation could not be completed.";

/// The three URLs a repository read answers with, in `CloneUrls`' own order.
pub type Urls = (String, String, String);

fn failure(operation: &str, detail: &str) -> Value {
    json!({
        "_tag": "SourceControlRepositoryError",
        "provider": KIND,
        "operation": operation,
        "detail": detail,
    })
}

/// `repositoryNotFoundDetail`.
fn not_found_detail(repository: &str) -> String {
    format!(
        "No repository named {repository} that this account can see. Check the name, or sign in to an account that can see it."
    )
}

/// How a glab failure reads to the person asking for a repository.
fn repository_failure(operation: &str, repository: &str, error: &Failure) -> Value {
    match error.kind {
        Kind::NotFound => failure(operation, &not_found_detail(repository)),
        Kind::Missing | Kind::Unauthenticated | Kind::RateLimited => {
            failure(operation, &error.detail)
        }
        Kind::Failed => failure(operation, UNAVAILABLE),
    }
}

/// `parseRepositoryLookup`: a selector that is a URL names its own host and project path.
fn parse_lookup(repository: &str) -> (Option<String>, String) {
    let trimmed = repository.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return (None, trimmed.to_owned());
    }
    let host = api::host_of(trimmed);
    let after_scheme = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    let path = match after_scheme.split_once('/') {
        Some((_, path)) => path,
        None => "",
    };
    // GitLab writes a project's own pages under `/-/`, which is not part of its path.
    let path = match path.split_once("/-/") {
        Some((project, _)) => project,
        None => path.trim_end_matches("/-"),
    };
    let path = path
        .trim_matches('/')
        .trim_end_matches(".git")
        .trim_matches('/');
    if path.is_empty() || host.is_empty() {
        (None, trimmed.to_owned())
    } else {
        (Some(host), path.to_owned())
    }
}

/// `normalizeRepositoryCloneUrls`.
fn urls_of(project: &Value) -> Option<Urls> {
    let field = |key: &str| {
        project
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    Some((
        field("path_with_namespace")?,
        field("web_url")?,
        field("ssh_url_to_repo")?,
    ))
}

/// `GitLabCli.getRepositoryCloneUrls`: `sourceControl.lookupRepository` and the repository half of
/// `sourceControl.cloneRepository`.
pub async fn clone_urls(operation: &str, selector: &str) -> Result<Urls, Value> {
    let (named, project_path) = parse_lookup(selector);
    // The family's own fallback host is read from a GitHub remote, so it never names a GitLab
    // one: a selector that carries no host is read on the host `glab` itself would use, as the
    // original's client is built for one host.
    let host = named.unwrap_or_else(api::default_host);
    if project_path.is_empty() {
        return Err(failure(operation, "Repositories are named group/name."));
    }
    let path = format!("projects/{}", api::project_path(&project_path));
    let project = api::get(&host, &path)
        .await
        .map_err(|error| repository_failure(operation, selector, &error))?;
    urls_of(&project).ok_or_else(|| failure(operation, "GitLab returned an invalid repository."))
}

/// `parseRepositoryPath`: the namespace and the project's own path, apart.
fn parse_repository_path(repository: &str) -> (Option<String>, String) {
    let parts: Vec<&str> = repository
        .split('/')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let project = parts
        .last()
        .map(|part| (*part).to_owned())
        .unwrap_or_else(|| repository.trim().to_owned());
    let namespace = if parts.len() > 1 {
        Some(parts[..parts.len() - 1].join("/"))
    } else {
        None
    };
    (namespace, project)
}

/// `GitLabCli.createRepository`: `sourceControl.publishRepository`. A namespace is named by its
/// own id, which GitLab answers for its path.
pub async fn create_repository(repository: &str, visibility: &str) -> Result<Urls, Value> {
    let operation = "publishRepository";
    let (named, selector) = parse_lookup(repository);
    let host = named.unwrap_or_else(api::default_host);
    let (namespace, project) = parse_repository_path(&selector);
    let mut body = json!({
        "path": project,
        "name": project,
        "visibility": visibility,
    });
    if let Some(namespace) = &namespace {
        let path = format!("namespaces/{}", api::encode(namespace));
        let found = api::get(&host, &path).await.map_err(|error| {
            if error.kind == Kind::NotFound {
                failure(
                    operation,
                    &format!(
                        "No group named {namespace} that this account can create projects in."
                    ),
                )
            } else {
                repository_failure(operation, repository, &error)
            }
        })?;
        let id = found
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| failure(operation, "GitLab returned an invalid group."))?;
        body["namespace_id"] = json!(id);
    }
    let created = api::send(&host, "POST", "projects", Some(body))
        .await
        .map_err(|error| repository_failure(operation, repository, &error))?;
    urls_of(&created).ok_or_else(|| failure(operation, "GitLab returned an invalid repository."))
}

/// `parseGitLabAuthStatusHosts`: `glab auth status` prints one unindented host line, then that
/// host's own lines, of which `Logged in to … as <account>` names the account.
pub fn parse_auth_status(text: &str) -> Vec<(String, Option<String>)> {
    let mut hosts: Vec<(String, Option<String>)> = Vec::new();
    let mut current: Option<String> = None;
    let mut lines: Vec<String> = Vec::new();
    let mut flush = |host: &mut Option<String>, lines: &mut Vec<String>| {
        if let Some(name) = host.take() {
            let account = lines.iter().find_map(|line| logged_in_account(line));
            hosts.push((name, account));
        }
        lines.clear();
    };
    for raw in text.split('\n') {
        let raw = raw.trim_end_matches('\r');
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if raw.len() == raw.trim_start().len() && is_host_line(line) {
            flush(&mut current, &mut lines);
            current = Some(line.to_ascii_lowercase());
            continue;
        }
        if current.is_some() {
            lines.push(line.to_owned());
        }
    }
    flush(&mut current, &mut lines);
    hosts
}

/// `HOST_LINE_PATTERN`: a bare host name, with an optional port, and nothing else.
fn is_host_line(line: &str) -> bool {
    let (name, port) = match line.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|one| one.is_ascii_digit()) => {
            (name, true)
        }
        _ => (line, false),
    };
    let _ = port;
    if name.starts_with('[') {
        return name.ends_with(']')
            && name[1..name.len() - 1]
                .bytes()
                .all(|one| one.is_ascii_hexdigit() || matches!(one, b':' | b'.'));
    }
    let bytes = name.as_bytes();
    let alphanumeric = |byte: u8| byte.is_ascii_alphanumeric();
    !bytes.is_empty()
        && alphanumeric(bytes[0])
        && alphanumeric(bytes[bytes.len() - 1])
        && bytes
            .iter()
            .all(|byte| alphanumeric(*byte) || matches!(byte, b'.' | b'-'))
}

/// `LOGGED_IN_PATTERN`.
fn logged_in_account(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let start = lower.find("logged in to ")?;
    let rest = &line[start + "logged in to ".len()..];
    let lower_rest = rest.to_ascii_lowercase();
    let marker = lower_rest.find(" as ")?;
    let account = rest[marker + " as ".len()..]
        .trim_start()
        .split([' ', '('])
        .next()
        .unwrap_or_default()
        .trim();
    (!account.is_empty()).then(|| account.to_owned())
}

/// What `sourceControl.discoverSystems` reports for GitLab: the sign-in `glab auth status` shows.
pub async fn cli_auth() -> Value {
    let host = api::default_host();
    let mut tool = transport::tool("glab", ["auth".to_owned(), "status".to_owned()])
        .timeout(AUTH_PROBE_TIMEOUT)
        .max_output(8_000);
    if !host.is_empty() {
        // glab may otherwise report whichever host the working directory's remote names.
        tool = tool.env("GITLAB_HOST", host);
    }
    let output = match tool.run().await {
        Ok(output) => output,
        Err(failure) => return super::discovery::unknown_auth(Some(&failure.detail())),
    };
    // `glab auth status` prints its host lines on stderr, as `gh` does, and exits non-zero with
    // no login while still naming the hosts it knows.
    let printed = format!("{}\n{}", output.text(), output.stderr);
    let hosts = parse_auth_status(&printed);
    if hosts.is_empty() && output.code != Some(0) {
        let detail = match api::classify(&output.stderr) {
            Kind::Unauthenticated => api::UNAUTHENTICATED_REQUIREMENT.to_owned(),
            _ => transport::first_safe_line(&output.stderr)
                .unwrap_or_else(|| "GitLab CLI auth status could not be read.".to_owned()),
        };
        return provider_auth("unauthenticated", None, None, Some(&detail));
    }
    match hosts.iter().find(|(_, account)| account.is_some()) {
        Some((host, account)) => provider_auth(
            "authenticated",
            account.as_deref(),
            Some(host.as_str()),
            None,
        ),
        None => provider_auth(
            "unauthenticated",
            None,
            hosts.first().map(|(host, _)| host.as_str()),
            Some(api::UNAUTHENTICATED_REQUIREMENT),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_selector_names_its_host_and_project() {
        assert_eq!(
            parse_lookup("https://gitlab.example.com/group/sub/app.git"),
            (
                Some("gitlab.example.com".to_owned()),
                "group/sub/app".to_owned()
            )
        );
        assert_eq!(
            parse_lookup("https://gitlab.com/group/app/-/merge_requests/4"),
            (Some("gitlab.com".to_owned()), "group/app".to_owned())
        );
        assert_eq!(parse_lookup(" group/app "), (None, "group/app".to_owned()));
    }

    #[test]
    fn a_namespace_is_everything_but_the_last_segment() {
        assert_eq!(
            parse_repository_path("group/sub/app"),
            (Some("group/sub".to_owned()), "app".to_owned())
        );
        assert_eq!(parse_repository_path("app"), (None, "app".to_owned()));
    }

    #[test]
    fn reads_the_signed_in_account_of_each_host() {
        let text = concat!(
            "gitlab.com\n",
            "  ✓ Logged in to gitlab.com as octo (/root/.config/glab-cli/config.yml)\n",
            "  ✓ Token: **************\n",
            "gitlab.example.com\n",
            "  x No token provided\n",
        );
        let hosts = parse_auth_status(text);
        assert_eq!(
            hosts,
            vec![
                ("gitlab.com".to_owned(), Some("octo".to_owned())),
                ("gitlab.example.com".to_owned(), None),
            ]
        );
    }

    #[test]
    fn an_indented_host_name_is_not_a_host_line() {
        assert!(is_host_line("gitlab.example.com:8443"));
        assert!(!is_host_line("Logged in to gitlab.com as octo"));
    }
}
