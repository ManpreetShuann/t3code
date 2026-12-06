//! Repositories on a forge: looking one up, cloning it, publishing a checkout
//! to a new one, and what the server's own forge account did with it.
//!
//! `lookupRepository`, `cloneRepository` and `publishRepository` follow
//! `SourceControlRepositoryService`: a clone URL is chosen by protocol, a
//! destination must be empty, an SSH refusal is retried over HTTPS, and a push
//! that fails after the remote exists reports partial success rather than a
//! failure. `appAccess`, `starred` and `star` are the GitHub driver's own
//! reads, and answer `false`, or `signed-out`, wherever the forge cannot say.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::bitbucket;
use super::gitlab;
use super::hosts::{self, GITHUB, PUBLIC_GITHUB_HOST};
use super::transport::{self, Response};
use super::{Decoded, Payload, invalid_payload, remotes};
use crate::services::{Dispatch, ServiceContext};

const CLONE_TIMEOUT: Duration = Duration::from_secs(120);
const PROTOCOLS: [&str; 3] = ["auto", "ssh", "https"];
const VISIBILITIES: [&str; 2] = ["private", "public"];
const MAX_REPOSITORY: usize = 512;
const MAX_PATH: usize = 4_096;

/// `SourceControlRepositoryError`.
fn failure(provider: &str, operation: &str, detail: &str) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "SourceControlRepositoryError",
        "provider": provider,
        "operation": operation,
        "detail": detail,
    }))
}

/// `mapRepositoryError`'s fallback, which never quotes the forge's own words.
const UNAVAILABLE: &str = "The source control operation could not be completed.";

/// Driver choice by provider: the forges this family has a repository driver for. Every other
/// provider is answered as unavailable, as the original's unimplemented drivers are.
fn driven(provider: &str) -> bool {
    matches!(provider, GITHUB | gitlab::KIND) || bitbucket::is_bitbucket(provider)
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Dispatch {
    let decoded = match tag {
        "sourceControl.lookupRepository" => lookup_input(tag, payload).map(Request::Lookup),
        "sourceControl.cloneRepository" => clone_input(tag, payload).map(Request::Clone),
        "sourceControl.publishRepository" => publish_input(tag, payload).map(Request::Publish),
        _ => repository_input(tag, payload).map(Request::Repository),
    };
    let request = match decoded {
        Err(message) => return invalid_payload(tag, message),
        Ok(request) => request,
    };
    match request {
        Request::Lookup(input) => lookup(ctx, &input).await,
        Request::Clone(input) => clone(ctx, &input).await,
        Request::Publish(input) => publish(ctx, &input).await,
        Request::Repository(input) => match tag {
            "sourceControl.appAccess" => app_access(ctx, &input).await,
            "sourceControl.starred" => starred(&input, false).await,
            _ => starred(&input, true).await,
        },
    }
}

enum Request {
    Lookup(LookupInput),
    Clone(CloneInput),
    Publish(PublishInput),
    Repository(RepositoryInput),
}

struct LookupInput {
    provider: String,
    repository: String,
    cwd: Option<String>,
}

fn kind(fields: &Payload<'_>, key: &str) -> Decoded<String> {
    let value = fields.trimmed(key)?;
    if super::is_kind(&value) {
        Ok(value)
    } else {
        Err(fields.invalid(key, "a lower-case provider kind"))
    }
}

fn lookup_input(tag: &str, payload: &Value) -> Decoded<LookupInput> {
    let fields = Payload::new(tag, payload)?;
    Ok(LookupInput {
        provider: kind(&fields, "provider")?,
        repository: bounded(&fields, "repository", MAX_REPOSITORY)?,
        cwd: fields.optional_trimmed("cwd")?,
    })
}

fn bounded(fields: &Payload<'_>, key: &str, max: usize) -> Decoded<String> {
    let value = fields.trimmed(key)?;
    if value.chars().count() <= max {
        Ok(value)
    } else {
        Err(fields.invalid(key, &format!("at most {max} characters")))
    }
}

struct CloneInput {
    provider: Option<String>,
    repository: Option<String>,
    remote_url: Option<String>,
    destination_path: String,
    protocol: Option<&'static str>,
}

fn clone_input(tag: &str, payload: &Value) -> Decoded<CloneInput> {
    let fields = Payload::new(tag, payload)?;
    let provider = match fields.get("provider") {
        None => None,
        Some(_) => Some(kind(&fields, "provider")?),
    };
    Ok(CloneInput {
        provider,
        repository: fields
            .optional_trimmed("repository")?
            .filter(|repository| repository.chars().count() <= MAX_REPOSITORY),
        remote_url: fields.optional_trimmed("remoteUrl")?,
        destination_path: bounded(&fields, "destinationPath", MAX_PATH)?,
        protocol: fields.literal("protocol", &PROTOCOLS)?,
    })
}

struct PublishInput {
    cwd: String,
    provider: String,
    repository: String,
    visibility: &'static str,
    remote_name: Option<String>,
    protocol: Option<&'static str>,
}

fn publish_input(tag: &str, payload: &Value) -> Decoded<PublishInput> {
    let fields = Payload::new(tag, payload)?;
    Ok(PublishInput {
        cwd: bounded(&fields, "cwd", MAX_PATH)?,
        provider: kind(&fields, "provider")?,
        repository: bounded(&fields, "repository", MAX_REPOSITORY)?,
        visibility: fields.required_literal("visibility", &VISIBILITIES)?,
        remote_name: fields.optional_trimmed("remoteName")?,
        protocol: fields.literal("protocol", &PROTOCOLS)?,
    })
}

struct RepositoryInput {
    provider: String,
    host: String,
    repository: String,
}

fn repository_input(tag: &str, payload: &Value) -> Decoded<RepositoryInput> {
    let fields = Payload::new(tag, payload)?;
    Ok(RepositoryInput {
        provider: kind(&fields, "provider")?,
        host: bounded(&fields, "host", 253)?,
        repository: bounded(&fields, "repository", MAX_REPOSITORY)?,
    })
}

/// One repository as the clone dialog needs it.
struct CloneUrls {
    name_with_owner: String,
    url: String,
    ssh_url: String,
}

impl From<(String, String, String)> for CloneUrls {
    fn from((name_with_owner, url, ssh_url): (String, String, String)) -> Self {
        Self {
            name_with_owner,
            url,
            ssh_url,
        }
    }
}

impl CloneUrls {
    fn to_json(&self, provider: &str) -> Value {
        json!({
            "provider": provider,
            "nameWithOwner": self.name_with_owner,
            "url": self.url,
            "sshUrl": self.ssh_url,
        })
    }

    fn for_protocol(&self, protocol: Option<&str>) -> String {
        match protocol.unwrap_or("auto") {
            "https" => self.url.clone(),
            _ => self.ssh_url.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubLocator {
    pub host: String,
    pub owner: String,
    pub name: String,
}

/// `parseGitHubRepositorySelector`: a clone URL, `owner/name`, or
/// `host/owner/name` when the host is a GitHub one.
pub fn parse_selector(selector: &str, default_host: &str) -> Option<GitHubLocator> {
    let trimmed = selector.trim();
    let without_git = |path: &str| {
        path.trim_end_matches('/')
            .trim_end_matches(".git")
            .to_owned()
    };
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let (host, path) = remotes::parse_remote(trimmed)?;
        let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        return match segments.as_slice() {
            [owner, name] => Some(GitHubLocator {
                host,
                owner: (*owner).to_owned(),
                name: without_git(name),
            }),
            _ => None,
        };
    }
    let path = without_git(trimmed);
    let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    match segments.as_slice() {
        [owner, name] => Some(GitHubLocator {
            host: default_host.to_ascii_lowercase(),
            owner: (*owner).to_owned(),
            name: (*name).to_owned(),
        }),
        [host, owner, name] if remotes::is_github_host(host) => Some(GitHubLocator {
            host: host.to_ascii_lowercase(),
            owner: (*owner).to_owned(),
            name: (*name).to_owned(),
        }),
        _ => None,
    }
}

/// The host a selector with no host of its own belongs to: the checkout's own
/// GitHub remote, else `GH_HOST`, else github.com.
async fn fallback_host(cwd: &Path) -> String {
    if let Some(binding) = remotes::github_bindings(cwd).await.first() {
        return binding.host.clone();
    }
    std::env::var("GH_HOST")
        .ok()
        .map(|host| host.trim().to_ascii_lowercase())
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| PUBLIC_GITHUB_HOST.to_owned())
}

fn api_path(locator: &GitHubLocator) -> String {
    format!(
        "repos/{}/{}",
        urlencode(&locator.owner),
        urlencode(&locator.name)
    )
}

/// Percent-encodes a path segment, as the original's `encodeURIComponent` does.
pub fn urlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => encoded.push(*byte as char),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

fn clone_urls(body: &Value) -> Option<CloneUrls> {
    Some(CloneUrls {
        name_with_owner: body.get("full_name")?.as_str()?.to_owned(),
        url: body.get("html_url")?.as_str()?.to_owned(),
        ssh_url: body.get("ssh_url")?.as_str()?.to_owned(),
    })
}

/// `repositoryNotFoundDetail`, as the original words it.
fn not_found_detail(repository: &str) -> String {
    format!(
        "No repository named {repository} that this account can see. Check the name, or sign in to an account that can see it."
    )
}

async fn read_viewer_login(host: &str) -> Option<String> {
    let response = transport::github(host, "user").send().await.ok()?;
    response
        .json()?
        .get("login")?
        .as_str()
        .map(str::trim)
        .filter(|login| !login.is_empty())
        .map(str::to_owned)
}

/// The repository a selector names, read from the forge.
async fn read_repository(
    operation: &str,
    provider: &str,
    host: &str,
    selector: &str,
) -> Result<CloneUrls, Dispatch> {
    if provider == gitlab::KIND {
        return match gitlab::clone_urls(operation, selector).await {
            Ok((name_with_owner, url, ssh_url)) => Ok(CloneUrls {
                name_with_owner,
                url,
                ssh_url,
            }),
            Err(error) => Err(Dispatch::Failure(error)),
        };
    }
    let bare = selector.trim().trim_end_matches(".git");
    let locator = match parse_selector(selector, host) {
        Some(locator) => locator,
        None if !bare.is_empty() && !bare.contains('/') && !bare.contains(char::is_whitespace) => {
            let owner = read_viewer_login(host).await.ok_or_else(|| {
                failure(provider, operation, "Repositories are named owner/name.")
            })?;
            GitHubLocator {
                host: host.to_owned(),
                owner,
                name: bare.to_owned(),
            }
        }
        None => {
            return Err(failure(
                provider,
                operation,
                "Repositories are named owner/name.",
            ));
        }
    };
    let response = transport::github(&locator.host, api_path(&locator))
        .send()
        .await
        .map_err(|_| failure(provider, operation, UNAVAILABLE))?;
    if response.status == 404 {
        return Err(failure(
            provider,
            operation,
            &not_found_detail(&format!("{}/{}", locator.owner, locator.name)),
        ));
    }
    if !response.ok() {
        return Err(failure(provider, operation, UNAVAILABLE));
    }
    response
        .json()
        .as_ref()
        .and_then(clone_urls)
        .ok_or_else(|| {
            failure(
                provider,
                operation,
                "GitHub returned an invalid repository.",
            )
        })
}

async fn lookup(ctx: &ServiceContext, input: &LookupInput) -> Dispatch {
    if input.provider == "unknown" {
        return failure(
            &input.provider,
            "lookupRepository",
            "Choose a source control provider before continuing.",
        );
    }
    if bitbucket::is_bitbucket(&input.provider) {
        // Each module picks its driver by provider.
        return match bitbucket::read_repository(
            &ctx.state_dir,
            &input.provider,
            "lookupRepository",
            &input.repository,
        )
        .await
        {
            Err(rejected) => rejected,
            Ok(urls) => Dispatch::Success(CloneUrls::from(urls).to_json(&input.provider)),
        };
    }
    if !driven(&input.provider) {
        return failure(&input.provider, "lookupRepository", UNAVAILABLE);
    }
    let cwd = input
        .cwd
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.workspace_root.clone());
    let host = fallback_host(&cwd).await;
    match read_repository(
        "lookupRepository",
        &input.provider,
        &host,
        &input.repository,
    )
    .await
    {
        Err(rejected) => rejected,
        Ok(urls) => Dispatch::Success(urls.to_json(&input.provider)),
    }
}

/// `expandHomePath` and `path.resolve`, with no symlink following.
fn resolve_destination(root: &Path, destination: &str) -> PathBuf {
    let trimmed = destination.trim();
    let expanded = match trimmed.strip_prefix("~") {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(rest.trim_start_matches('/')),
            None => PathBuf::from(trimmed),
        },
        _ => PathBuf::from(trimmed),
    };
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        root.join(expanded)
    };
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            other => resolved.push(other),
        }
    }
    resolved
}

/// Drops a credential a clone URL carried, for anything a client sees.
fn redact_remote_url(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return url.to_owned();
    }
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (scheme, rest),
        None => return url.to_owned(),
    };
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, String::new()),
    };
    let host = authority.rsplit('@').next().unwrap_or(authority);
    // A clone URL has no legitimate query; one that is there is a token.
    let path = match path.split_once('?') {
        Some((kept, _)) => kept.to_owned(),
        None => path,
    };
    format!("{scheme}://{host}{path}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitFailure {
    AuthenticationFailed,
    HostKeyUnverified,
    Other,
}

/// The two `GitCommandFailureReason`s a clone or a publish retries on, read
/// from fixed patterns so no matched text is ever quoted back.
fn git_failure(stderr: &str) -> GitFailure {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("host key verification failed") {
        return GitFailure::HostKeyUnverified;
    }
    let authentication = [
        "authentication failed",
        "could not read username",
        "could not read password",
        "permission denied, please try again",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
        || (lower.contains("permission denied (") && lower.contains(')'));
    if authentication {
        GitFailure::AuthenticationFailed
    } else {
        GitFailure::Other
    }
}

/// `cloneUrlForProtocol` for the shapes a forge hands out: an `https://` URL
/// and an `scp`-like `git@host:path`. A custom port or a query is refused,
/// because the other protocol would not carry it.
fn clone_url_for_protocol(url: &str, protocol: &str) -> Option<String> {
    let trimmed = url.trim();
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let (authority, path) = rest.split_once('/')?;
        if protocol == "https" {
            return Some(trimmed.to_owned());
        }
        if authority.contains(':') || path.contains('?') || path.contains('#') {
            return None;
        }
        let host = authority.rsplit('@').next()?;
        return Some(format!("git@{host}:{path}"));
    }
    let rest = trimmed.strip_prefix("ssh://").unwrap_or(trimmed);
    let (authority, path) = rest.split_once(':').or_else(|| rest.split_once('/'))?;
    if protocol == "ssh" {
        return Some(trimmed.to_owned());
    }
    if path.starts_with('/') {
        return None;
    }
    let host = authority.rsplit('@').next()?;
    if host.contains(':') {
        return None;
    }
    Some(format!("https://{host}/{path}"))
}

struct Prepared {
    destination: PathBuf,
    parent: PathBuf,
    remote_url: String,
    clone_url: String,
    repository: Option<CloneUrls>,
    provider: String,
}

async fn prepare_clone(ctx: &ServiceContext, input: &CloneInput) -> Result<Prepared, Dispatch> {
    let provider = input.provider.clone().unwrap_or_else(|| "unknown".into());
    let destination = resolve_destination(&ctx.workspace_root, &input.destination_path);
    if destination.as_os_str().is_empty() {
        return Err(failure(
            "unknown",
            "cloneRepository",
            "Choose a destination path before cloning.",
        ));
    }
    match std::fs::read_dir(&destination) {
        Ok(entries) => {
            if entries.flatten().next().is_some() {
                return Err(failure(
                    "unknown",
                    "cloneRepository",
                    "Destination path already exists and is not empty.",
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if destination.exists() {
                return Err(failure(
                    "unknown",
                    "cloneRepository",
                    "Destination path already exists and is not a directory.",
                ));
            }
        }
        Err(_) if destination.exists() => {
            return Err(failure(
                "unknown",
                "cloneRepository",
                "Destination path already exists and is not a directory.",
            ));
        }
        Err(_) => {}
    }
    let parent = destination
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| destination.clone());
    if !parent.exists() {
        std::fs::create_dir_all(&parent).map_err(|_| {
            failure(
                "unknown",
                "cloneRepository",
                "The destination's parent folder could not be created.",
            )
        })?;
    }
    let mut repository = None;
    let mut clone_url = input.remote_url.clone();
    if let (Some(provider_kind), Some(selector)) = (&input.provider, &input.repository) {
        if provider_kind == "unknown" {
            return Err(failure(
                provider_kind,
                "cloneRepository",
                "Choose a source control provider before continuing.",
            ));
        }
        if !driven(provider_kind) {
            return Err(failure(provider_kind, "cloneRepository", UNAVAILABLE));
        }
        // Each module picks its driver by provider.
        let urls = if bitbucket::is_bitbucket(provider_kind) {
            CloneUrls::from(
                bitbucket::read_repository(
                    &ctx.state_dir,
                    provider_kind,
                    "cloneRepository",
                    selector,
                )
                .await?,
            )
        } else {
            let host = fallback_host(&parent).await;
            read_repository("cloneRepository", provider_kind, &host, selector).await?
        };
        clone_url = Some(urls.for_protocol(input.protocol));
        repository = Some(urls);
    }
    let Some(clone_url) = clone_url.filter(|url| !url.trim().is_empty()) else {
        return Err(failure(
            &provider,
            "cloneRepository",
            "Enter a repository path or clone URL before cloning.",
        ));
    };
    Ok(Prepared {
        destination,
        parent,
        remote_url: redact_remote_url(&clone_url),
        clone_url,
        repository,
        provider,
    })
}

/// `runClone`: git itself, with no terminal prompt and a deadline.
async fn run_clone(prepared: &Prepared, clone_url: &str, ssh_fallback: bool) -> Result<(), String> {
    let name = prepared
        .destination
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Git misreads `@` in a pathless URL's query as userinfo.
    let mut run = transport::tool(
        "git",
        ["clone", "--progress", "--", clone_url, name.as_str()],
    )
    .cwd(&prepared.parent)
    .timeout(CLONE_TIMEOUT)
    .max_output(256 * 1024)
    .env("GIT_PROGRESS_DELAY", "0");
    if ssh_fallback {
        // Refuse a GUI askpass prompt during an automatic SSH fallback.
        run = run
            .env("SSH_ASKPASS", "")
            .env("SSH_ASKPASS_REQUIRE", "never");
    }
    match run.run().await {
        Err(transport::ToolFailure::Timeout { .. }) => {
            Err("The clone timed out after 2 minutes.".to_owned())
        }
        Err(_) => Err("The repository could not be cloned.".to_owned()),
        Ok(output) if output.code == Some(0) => Ok(()),
        Ok(output) => Err(clone_failure_detail(&output.stderr)),
    }
}

/// The last diagnostic lines git printed, with any URL credential removed.
fn clone_failure_detail(stderr: &str) -> String {
    let mut tail: Vec<String> = Vec::new();
    for line in stderr.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("Cloning into") {
            continue;
        }
        tail.push(redact_url_credentials(line));
        if tail.len() > 4 {
            tail.remove(0);
        }
    }
    if tail.is_empty() {
        "The repository could not be cloned.".to_owned()
    } else {
        tail.join(" ")
    }
}

/// Drops userinfo and a query from any URL inside text git echoed.
fn redact_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_inclusive(char::is_whitespace) {
        let trimmed = word.trim_end();
        let spacing = &word[trimmed.len()..];
        if trimmed.contains("://") {
            out.push_str(&redact_remote_url(trimmed));
        } else {
            out.push_str(trimmed);
        }
        out.push_str(spacing);
    }
    out
}

async fn clone(ctx: &ServiceContext, input: &CloneInput) -> Dispatch {
    let prepared = match prepare_clone(ctx, input).await {
        Err(rejected) => return rejected,
        Ok(prepared) => prepared,
    };
    let is_ssh = !prepared.clone_url.to_ascii_lowercase().starts_with("http");
    // The original falls back the other way too, but only for GitHub HTTPS.
    let fallback = if is_ssh && input.protocol != Some("ssh") {
        prepared
            .repository
            .as_ref()
            .filter(|urls| urls.ssh_url == prepared.clone_url)
            .map(|urls| ("https", urls.url.clone()))
            .or_else(|| {
                clone_url_for_protocol(&prepared.clone_url, "https").map(|url| ("https", url))
            })
    } else if !is_ssh && input.protocol != Some("https") {
        clone_url_for_protocol(&prepared.clone_url, "ssh").map(|url| ("ssh", url))
    } else {
        None
    }
    .filter(|(_, url)| *url != prepared.clone_url);

    let remote_url = match run_clone(&prepared, &prepared.clone_url, false).await {
        Ok(()) => prepared.remote_url.clone(),
        Err(primary) => {
            let retry = fallback.filter(|(protocol, _)| {
                let reason = git_failure(&primary);
                match *protocol {
                    "https" => matches!(
                        reason,
                        GitFailure::AuthenticationFailed | GitFailure::HostKeyUnverified
                    ),
                    _ => reason == GitFailure::AuthenticationFailed,
                }
            });
            let Some((protocol, url)) = retry else {
                return failure(&prepared.provider, "cloneRepository", &primary);
            };
            match run_clone(&prepared, &url, protocol == "ssh").await {
                Ok(()) => redact_remote_url(&url),
                Err(second) => {
                    let detail = if protocol == "https" {
                        format!("{primary} Cloning over HTTPS instead also failed: {second}")
                    } else {
                        format!(
                            "{} Cloning over SSH instead also failed: {} Run `gh auth setup-git` on the server or add an SSH key to your GitHub account, then retry.",
                            sentence(&primary),
                            sentence(&second)
                        )
                    };
                    return failure(&prepared.provider, "cloneRepository", &detail);
                }
            }
        }
    };
    Dispatch::Success(json!({
        "cwd": prepared.destination.to_string_lossy(),
        "remoteUrl": remote_url,
        "repository": match &prepared.repository {
            Some(urls) => urls.to_json(&prepared.provider),
            None => Value::Null,
        },
    }))
}

fn sentence(detail: &str) -> String {
    if detail.ends_with('.') || detail.ends_with('!') || detail.ends_with('?') {
        detail.to_owned()
    } else {
        format!("{detail}.")
    }
}

/// `createRepository`: the viewer's own namespace, or an organization's.
async fn create_repository(input: &PublishInput) -> Result<CloneUrls, Dispatch> {
    if input.provider == gitlab::KIND {
        return match gitlab::create_repository(&input.repository, input.visibility).await {
            Ok((name_with_owner, url, ssh_url)) => Ok(CloneUrls {
                name_with_owner,
                url,
                ssh_url,
            }),
            Err(error) => Err(Dispatch::Failure(error)),
        };
    }
    let default_host = std::env::var("GH_HOST")
        .ok()
        .map(|host| host.trim().to_ascii_lowercase())
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| PUBLIC_GITHUB_HOST.to_owned());
    let locator = parse_selector(&input.repository, &default_host);
    let viewer = match &locator {
        None => None,
        Some(locator) => read_viewer_login(&locator.host).await,
    };
    let owner = locator
        .as_ref()
        .map(|locator| locator.owner.clone())
        .or_else(|| viewer.clone());
    let name = locator
        .as_ref()
        .map(|locator| locator.name.clone())
        .unwrap_or_else(|| input.repository.trim().to_owned());
    let host = locator
        .as_ref()
        .map(|locator| locator.host.clone())
        .unwrap_or(default_host);
    let is_viewer = viewer
        .as_deref()
        .zip(owner.as_deref())
        .is_some_and(|(viewer, owner)| viewer.eq_ignore_ascii_case(owner));
    let path = match &owner {
        Some(owner) if !is_viewer => format!("orgs/{}/repos", urlencode(owner)),
        _ => "user/repos".to_owned(),
    };
    let body = json!({ "name": name, "private": input.visibility == "private" });
    let response = transport::github(&host, path)
        .method("POST")
        .json(&body)
        .send()
        .await
        .map_err(|_| failure(&input.provider, "publishRepository", UNAVAILABLE))?;
    if response.status == 404 {
        return Err(failure(
            &input.provider,
            "publishRepository",
            &format!(
                "No organization named {} that this account can create repositories in.",
                owner.unwrap_or_else(|| "that".into())
            ),
        ));
    }
    if !response.ok() {
        return Err(failure(&input.provider, "publishRepository", UNAVAILABLE));
    }
    response
        .json()
        .as_ref()
        .and_then(clone_urls)
        .ok_or_else(|| {
            failure(
                &input.provider,
                "publishRepository",
                "GitHub returned an invalid repository.",
            )
        })
}

async fn git(cwd: &Path, args: &[&str]) -> Option<transport::Output> {
    transport::tool("git", args.iter().copied())
        .cwd(cwd)
        .max_output(256 * 1024)
        .run()
        .await
        .ok()
}

/// `ensureRemote`: the preferred name when it is free or already points here,
/// else the first free `<name>-<n>`.
async fn ensure_remote(cwd: &Path, preferred: &str, url: &str) -> Option<String> {
    let listed = git(cwd, &["remote", "-v"]).await?;
    let existing: Vec<(String, String)> = listed
        .text()
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some((parts.next()?.to_owned(), parts.next()?.to_owned()))
        })
        .collect();
    let taken = |name: &str| existing.iter().any(|(existing, _)| existing == name);
    if let Some((name, current)) = existing.iter().find(|(name, _)| name == preferred) {
        if current == url {
            return Some(name.clone());
        }
        let mut candidate = String::new();
        for suffix in 2..100 {
            candidate = format!("{preferred}-{suffix}");
            if !taken(&candidate) {
                break;
            }
        }
        let added = git(cwd, &["remote", "add", &candidate, url]).await?;
        return (added.code == Some(0)).then_some(candidate);
    }
    let added = git(cwd, &["remote", "add", preferred, url]).await?;
    (added.code == Some(0)).then(|| preferred.to_owned())
}

/// `publishPushFailureDetail`: the remote exists, so the advice is to fix
/// access and push again, in fixed words git's stderr cannot taint.
fn push_failure_detail(
    urls: &CloneUrls,
    remote_name: &str,
    remote_url: &str,
    reason: GitFailure,
) -> String {
    let created = format!(
        "Created {} and added it as remote \"{remote_name}\", but the push failed",
        urls.name_with_owner
    );
    let switch = format!("git remote set-url {remote_name} {}", urls.url);
    let uses_ssh = remote_url == urls.ssh_url;
    match reason {
        GitFailure::AuthenticationFailed if uses_ssh => format!(
            "{created} because SSH authentication was rejected. Add an SSH key to your account, or switch the remote to HTTPS with \"{switch}\", then push again."
        ),
        GitFailure::AuthenticationFailed => format!(
            "{created} because Git could not authenticate. Check your Git credentials, then push again."
        ),
        GitFailure::HostKeyUnverified => format!(
            "{created} because the host's SSH key is not trusted yet. Verify it by connecting once with ssh, or switch the remote to HTTPS with \"{switch}\", then push again."
        ),
        GitFailure::Other => format!("{created}. Fix the problem, then push again."),
    }
}

async fn current_branch(cwd: &Path) -> Option<String> {
    let output = git(cwd, &["symbolic-ref", "--short", "HEAD"]).await?;
    (output.code == Some(0))
        .then(|| transport::first_non_empty_line(&output.text()))
        .flatten()
}

/// Pushes the current branch and sets its upstream, answering the URL that
/// worked or the reason git gave.
async fn push(
    cwd: &Path,
    remote_name: &str,
    branch: &str,
    url: String,
) -> Result<String, GitFailure> {
    match git(cwd, &["push", "--set-upstream", remote_name, branch]).await {
        Some(output) if output.code == Some(0) => Ok(url),
        Some(output) => Err(git_failure(&output.stderr)),
        None => Err(GitFailure::Other),
    }
}

async fn publish(ctx: &ServiceContext, input: &PublishInput) -> Dispatch {
    if input.provider == "unknown" {
        return failure(
            &input.provider,
            "publishRepository",
            "Choose a source control provider before continuing.",
        );
    }
    if !driven(&input.provider) {
        return failure(&input.provider, "publishRepository", UNAVAILABLE);
    }
    let cwd = resolve_destination(&ctx.workspace_root, &input.cwd);
    // Each module picks its driver by provider.
    let created = if bitbucket::is_bitbucket(&input.provider) {
        bitbucket::create_repository(
            &ctx.state_dir,
            &input.provider,
            "publishRepository",
            &input.repository,
            input.visibility == "private",
        )
        .await
        .map(CloneUrls::from)
    } else {
        create_repository(input).await
    };
    let urls = match created {
        Err(rejected) => return rejected,
        Ok(urls) => urls,
    };
    let remote_url = urls.for_protocol(input.protocol);
    let preferred = input
        .remote_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("origin");
    let Some(remote_name) = ensure_remote(&cwd, preferred, &remote_url).await else {
        return failure(
            &input.provider,
            "publishRepository",
            "The remote could not be added to this checkout.",
        );
    };
    let has_commits = git(&cwd, &["rev-parse", "--verify", "HEAD"])
        .await
        .is_some_and(|output| output.code == Some(0));
    if !has_commits {
        // An empty repository cannot push HEAD; the remote already exists.
        let branch = current_branch(&cwd).await.unwrap_or_else(|| "main".into());
        return Dispatch::Success(json!({
            "repository": urls.to_json(&input.provider),
            "remoteName": remote_name,
            "remoteUrl": remote_url,
            "branch": branch,
            "status": "remote_added",
        }));
    }
    let Some(branch) = current_branch(&cwd).await else {
        return failure(
            &input.provider,
            "publishRepository",
            "This checkout has no branch to push.",
        );
    };
    let pushed = push(&cwd, &remote_name, &branch, remote_url.clone()).await;
    let (remote_url, status) = match pushed {
        Ok(url) => (url, "pushed"),
        Err(reason) => {
            let can_switch = input.protocol != Some("ssh") && remote_url == urls.ssh_url;
            if !(can_switch
                && matches!(
                    reason,
                    GitFailure::AuthenticationFailed | GitFailure::HostKeyUnverified
                ))
            {
                return failure(
                    &input.provider,
                    "publishRepository",
                    &push_failure_detail(&urls, &remote_name, &remote_url, reason),
                );
            }
            let switched = git(&cwd, &["remote", "set-url", &remote_name, &urls.url])
                .await
                .is_some_and(|output| output.code == Some(0));
            if !switched {
                return failure(
                    &input.provider,
                    "publishRepository",
                    &push_failure_detail(&urls, &remote_name, &remote_url, reason),
                );
            }
            match push(&cwd, &remote_name, &branch, urls.url.clone()).await {
                Ok(url) => (url, "pushed"),
                Err(second) => {
                    return failure(
                        &input.provider,
                        "publishRepository",
                        &push_failure_detail(&urls, &remote_name, &urls.url, second),
                    );
                }
            }
        }
    };
    Dispatch::Success(json!({
        "repository": urls.to_json(&input.provider),
        "remoteName": remote_name,
        "remoteUrl": remote_url,
        "branch": branch,
        "status": status,
    }))
}

/// `starredPath`: only `owner/name` can address `user/starred`.
fn starred_path(repository: &str) -> Option<String> {
    let segments: Vec<&str> = repository.split('/').collect();
    if segments.len() != 2
        || segments
            .iter()
            .any(|segment| matches!(*segment, "" | "." | ".."))
    {
        return None;
    }
    Some(format!(
        "user/starred/{}/{}",
        urlencode(segments[0]),
        urlencode(segments[1])
    ))
}

/// Only 204 means starred; a token without star access reads as false.
async fn starred(input: &RepositoryInput, write: bool) -> Dispatch {
    if input.provider != GITHUB {
        return Dispatch::Success(json!(false));
    }
    let Some(path) = starred_path(input.repository.trim()) else {
        return Dispatch::Success(json!(false));
    };
    let mut request = transport::github(&input.host, path);
    if write {
        request = request.method("PUT");
    }
    let starred = request
        .send()
        .await
        .is_ok_and(|response: Response| response.status == 204);
    Dispatch::Success(json!(starred))
}

/// `ownerAndName`: a repository named as a URL, `host/owner/name` or `owner/name.git`.
fn owner_and_name(repository: &str) -> String {
    repository
        .trim()
        .to_ascii_lowercase()
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .split(['/', ':'])
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether the app sign-in reaches a repository. A read that fails answers
/// `covered`, so a GitHub hiccup never nags; no sign-in answers `signed-out`.
async fn app_access(ctx: &ServiceContext, input: &RepositoryInput) -> Dispatch {
    let status = if input.provider != GITHUB || !hosts::is_app_host(&input.host) {
        "signed-out"
    } else {
        match hosts::app_session(&ctx.state_dir, &input.host) {
            None => "signed-out",
            Some(session) => {
                match coverage(&input.host, &session.access_token).await {
                    // GitHub could not say; the original answers covered.
                    None => "covered",
                    Some(coverage) => {
                        let repository = owner_and_name(&input.repository);
                        let owner = repository.split('/').next().unwrap_or_default().to_owned();
                        if coverage.accounts.contains(&owner)
                            || coverage.repositories.contains(&repository)
                        {
                            "covered"
                        } else {
                            "not-covered"
                        }
                    }
                }
            }
        }
    };
    Dispatch::Success(json!({ "status": status }))
}

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 10;

struct Coverage {
    accounts: Vec<String>,
    repositories: Vec<String>,
}

/// Reads the app's installations as the app itself, whatever credential
/// outranks it elsewhere.
async fn coverage(host: &str, token: &str) -> Option<Coverage> {
    let read = async |path: String| -> Option<Value> {
        let response = transport::http("GET", format!("https://api.{host}/{path}"))
            .header("authorization", &format!("Bearer {token}"))
            .header("accept", "application/vnd.github+json")
            .send()
            .await
            .ok()?;
        response.ok().then(|| response.json()).flatten()
    };
    let mut installations: Vec<Value> = Vec::new();
    for page in 1..=MAX_PAGES {
        let listed = read(format!(
            "user/installations?per_page={PAGE_SIZE}&page={page}"
        ))
        .await?;
        let entries = listed.get("installations")?.as_array()?.clone();
        let count = entries.len();
        installations.extend(entries);
        if count < PAGE_SIZE {
            break;
        }
    }
    let mut accounts = Vec::new();
    let mut repositories = Vec::new();
    for installation in installations {
        let Some(login) = installation
            .get("account")
            .and_then(|account| account.get("login"))
            .and_then(Value::as_str)
            .map(|login| login.to_ascii_lowercase())
        else {
            continue;
        };
        if installation
            .get("repository_selection")
            .and_then(Value::as_str)
            == Some("all")
        {
            accounts.push(login);
            continue;
        }
        let id = installation.get("id").and_then(Value::as_i64)?;
        for page in 1..=MAX_PAGES + 1 {
            if page > MAX_PAGES {
                // Past the cap the list is cut short; count the whole account.
                accounts.push(login.clone());
                break;
            }
            let listed = read(format!(
                "user/installations/{id}/repositories?per_page={PAGE_SIZE}&page={page}"
            ))
            .await?;
            let entries = listed.get("repositories")?.as_array()?.clone();
            let count = entries.len();
            for repository in entries {
                if let Some(name) = repository.get("full_name").and_then(Value::as_str) {
                    repositories.push(name.to_ascii_lowercase());
                }
            }
            if count < PAGE_SIZE {
                break;
            }
        }
    }
    Some(Coverage {
        accounts,
        repositories,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_repository_selector_shape() {
        assert_eq!(
            parse_selector("owner/repo", "github.com"),
            Some(GitHubLocator {
                host: "github.com".into(),
                owner: "owner".into(),
                name: "repo".into()
            })
        );
        assert_eq!(
            parse_selector("https://github.example.com/owner/repo.git", "github.com"),
            Some(GitHubLocator {
                host: "github.example.com".into(),
                owner: "owner".into(),
                name: "repo".into()
            })
        );
        assert_eq!(
            parse_selector("tenant.ghe.com/owner/repo", "github.com"),
            Some(GitHubLocator {
                host: "tenant.ghe.com".into(),
                owner: "owner".into(),
                name: "repo".into()
            })
        );
        assert_eq!(parse_selector("gitlab.com/owner/repo", "github.com"), None);
        assert_eq!(parse_selector("repo", "github.com"), None);
    }

    #[test]
    fn drops_a_credential_from_a_remote_url() {
        assert_eq!(
            redact_remote_url("https://user:ghp_x@github.com/owner/repo.git?token=secret"),
            "https://github.com/owner/repo.git"
        );
        assert_eq!(
            redact_remote_url("git@github.com:owner/repo.git"),
            "git@github.com:owner/repo.git"
        );
        assert_eq!(
            redact_url_credentials("fatal: could not read from https://x:y@github.com/o/r?t=1 now"),
            "fatal: could not read from https://github.com/o/r now"
        );
    }

    #[test]
    fn rewrites_a_clone_url_between_protocols() {
        assert_eq!(
            clone_url_for_protocol("https://github.com/owner/repo.git", "ssh").as_deref(),
            Some("git@github.com:owner/repo.git")
        );
        assert_eq!(
            clone_url_for_protocol("git@github.com:owner/repo.git", "https").as_deref(),
            Some("https://github.com/owner/repo.git")
        );
        assert_eq!(
            clone_url_for_protocol("https://github.com:8443/owner/repo.git", "ssh"),
            None
        );
    }

    #[test]
    fn classifies_only_the_two_retryable_git_failures() {
        assert_eq!(
            git_failure("fatal: Authentication failed for 'https://github.com/o/r'"),
            GitFailure::AuthenticationFailed
        );
        assert_eq!(
            git_failure("git@github.com: Permission denied (publickey)."),
            GitFailure::AuthenticationFailed
        );
        assert_eq!(
            git_failure("Host key verification failed."),
            GitFailure::HostKeyUnverified
        );
        assert_eq!(
            git_failure("fatal: repository not found"),
            GitFailure::Other
        );
    }

    #[test]
    fn names_a_repository_however_it_was_written() {
        assert_eq!(
            owner_and_name("https://github.com/Owner/Repo.git"),
            "owner/repo"
        );
        assert_eq!(owner_and_name("github.com/owner/repo"), "owner/repo");
        assert_eq!(owner_and_name("owner/repo"), "owner/repo");
        assert_eq!(
            starred_path("owner/repo").as_deref(),
            Some("user/starred/owner/repo")
        );
        assert_eq!(starred_path("owner/.."), None);
        assert_eq!(starred_path("owner"), None);
    }

    #[test]
    fn resolves_a_destination_without_following_dot_dot() {
        let root = Path::new("/workspace");
        assert_eq!(
            resolve_destination(root, "projects/app"),
            PathBuf::from("/workspace/projects/app")
        );
        assert_eq!(
            resolve_destination(root, "/elsewhere/../app"),
            PathBuf::from("/app")
        );
    }
}
