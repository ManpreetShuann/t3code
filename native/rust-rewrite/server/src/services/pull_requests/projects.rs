//! Which project a `PullRequestRef` names, and the repository identity behind it.
//!
//! The original reads this from the orchestration project store: every project it knows, each
//! with the `repositoryIdentity` derived from its checkout's remote. That store belongs to a
//! family this port has not reached, and `COMMON.md` forbids sharing state between families, so
//! this module keeps its own register at `<state_dir>/pull_requests/projects.json`:
//!
//! ```json
//! { "projects": [ { "id": "p1", "title": "T3 Code", "root": "/srv/t3code",
//!                   "remoteUrl": "https://github.com/t3/code.git" } ] }
//! ```
//!
//! `remoteUrl` is optional; without it the remote is read with `git -C <root> config --get
//! remote.origin.url`. `provider` is optional too and is otherwise read from the host. An entry
//! with no usable identity is left out of the register, exactly as the original leaves a project
//! with no recognised remote out of `supported`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::decode::{Reference, trim_js};
use super::errors;

pub const REGISTER_FILE: &str = "projects.json";

/// A project this family can read change requests for.
#[derive(Clone, Debug)]
pub struct Project {
    pub id: String,
    pub title: String,
    pub root: PathBuf,
    pub host: String,
    pub repository: String,
    pub provider: String,
}

/// One change request on one project: what every host read needs.
#[derive(Clone, Debug)]
pub struct Target {
    pub project: Project,
    pub host: String,
    pub repository: String,
    pub number: u64,
}

impl Target {
    /// GitHub names a repository by owner and name apart.
    pub fn owner_and_name(&self) -> Result<(&str, &str), Value> {
        self.repository.split_once('/').ok_or_else(|| {
            errors::operation(
                "resolveRepository",
                "Pass repository as owner/repo, without the host.",
            )
        })
    }
}

pub fn family_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("pull_requests")
}

fn register_path(state_dir: &Path) -> PathBuf {
    family_dir(state_dir).join(REGISTER_FILE)
}

/// The public hosts whose provider is known without the project saying so.
fn provider_for_host(host: &str) -> &'static str {
    if host == "github.com" || host.ends_with(".ghe.com") {
        return "github";
    }
    match host {
        "gitlab.com" => "gitlab",
        "bitbucket.org" => "bitbucket",
        "dev.azure.com" | "ssh.dev.azure.com" => "azure-devops",
        "codeberg.org" => "forgejo",
        _ => "unknown",
    }
}

/// Host and `owner/name` of a Git remote, for `https://`, `ssh://` and the `git@host:path` form.
/// Returns the host lowercased, as `normalizeHost` does, and the path without a `.git` suffix.
pub fn parse_remote(remote: &str) -> Option<(String, String)> {
    let remote = trim_js(remote);
    if remote.is_empty() {
        return None;
    }
    let (host, path) = match remote.split_once("://") {
        Some((_, rest)) => {
            let rest = rest.split_once('@').map_or(rest, |(_, after)| after);
            let (authority, path) = rest.split_once('/')?;
            (authority.to_owned(), path.to_owned())
        }
        None => {
            let rest = remote.split_once('@').map_or(remote, |(_, after)| after);
            let (authority, path) = rest.split_once(':')?;
            (authority.to_owned(), path.to_owned())
        }
    };
    // A port never belongs to the API host the reads are built from.
    let host = host
        .split_once(':')
        .map_or(host.as_str(), |(name, _)| name)
        .trim()
        .to_lowercase();
    let path = path
        .trim_matches('/')
        .strip_suffix(".git")
        .unwrap_or_else(|| path.trim_matches('/'));
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some((host, path.trim_matches('/').to_lowercase()))
}

fn remote_of(root: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["-C"])
        .arg(root)
        .args(["config", "--get", "remote.origin.url"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn entry(raw: &Value) -> Option<Project> {
    let fields = raw.as_object()?;
    let text = |key: &str| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .map(trim_js)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let id = text("id")?;
    let root = PathBuf::from(text("root")?);
    let remote = match text("remoteUrl") {
        Some(url) => url,
        None => remote_of(&root)?,
    };
    let (host, repository) = parse_remote(&remote)?;
    let provider = text("provider").unwrap_or_else(|| provider_for_host(&host).to_owned());
    Some(Project {
        title: text("title").unwrap_or_else(|| id.clone()),
        id,
        root,
        host,
        repository,
        provider,
    })
}

/// Every project with a usable identity, in the order the register lists them.
pub fn register(state_dir: &Path) -> Vec<Project> {
    let Ok(bytes) = std::fs::read(register_path(state_dir)) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    parsed
        .get("projects")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(entry).collect())
        .unwrap_or_default()
}

/// Projects within the scope a listing names: some ids, one host, or everything.
pub fn scoped(state_dir: &Path, project_ids: &[String], host: Option<&str>) -> Vec<Project> {
    let host = host.map(|value| value.trim().to_lowercase());
    register(state_dir)
        .into_iter()
        .filter(|project| project_ids.is_empty() || project_ids.contains(&project.id))
        .filter(|project| host.as_deref().is_none_or(|wanted| project.host == wanted))
        .collect()
}

/// `PullRequestService.requireProject`: the project that serves this reference, or the original's
/// error for a reference no project serves.
pub fn require(state_dir: &Path, reference: &Reference) -> Result<Target, Value> {
    let own: Vec<Project> = register(state_dir)
        .into_iter()
        .filter(|project| project.id == reference.project_id)
        .collect();
    let repository = reference.repository.trim().to_lowercase();
    let host = reference.host.as_deref().map(|value| value.to_lowercase());
    let matched = own.iter().find(|candidate| {
        candidate.repository == repository
            && host
                .as_deref()
                .is_none_or(|wanted| wanted == candidate.host)
    });
    if let Some(project) = matched {
        return with_a_driver(Target {
            project: project.clone(),
            host: project.host.clone(),
            repository: project.repository.clone(),
            number: reference.number,
        });
    }
    let Some(host) = host else {
        // With no host to route by, the selected project is the only candidate.
        return Err(if own.is_empty() {
            errors::provider_unsupported()
        } else {
            errors::operation(
                "resolveRepository",
                "The change request does not belong to the selected project.",
            )
        });
    };
    // A host the client names routes through any checkout on it, as the original does for a
    // provider that reads a public host without one of its own.
    let on_host: Vec<Project> = register(state_dir)
        .into_iter()
        .filter(|project| project.host == host)
        .collect();
    let routed = on_host
        .iter()
        .find(|candidate| candidate.repository == repository)
        .or_else(|| on_host.first());
    match routed {
        Some(project) => with_a_driver(Target {
            project: project.clone(),
            host,
            repository,
            number: reference.number,
        }),
        None if provider_for_host(&host) == "github" => {
            Err(errors::repository_without_project(&host))
        }
        None => Err(errors::provider_unsupported()),
    }
}

/// Driver choice by provider: the forges this family has a driver for. A project on any other
/// host is refused with the original's no-provider error rather than read through a driver that
/// would answer for the wrong host or not at all.
fn with_a_driver(target: Target) -> Result<Target, Value> {
    if matches!(
        target.project.provider.as_str(),
        "github" | super::gitlab::KIND | "bitbucket" | "bitbucket-server"
    ) {
        return Ok(target);
    }
    Err(errors::provider_unsupported())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_an_https_remote() {
        assert_eq!(
            parse_remote("https://github.com/Octo/Code.git"),
            Some(("github.com".to_owned(), "octo/code".to_owned()))
        );
    }

    #[test]
    fn parses_an_scp_style_ssh_remote() {
        assert_eq!(
            parse_remote("git@github.com:octo/code.git"),
            Some(("github.com".to_owned(), "octo/code".to_owned()))
        );
    }

    #[test]
    fn parses_an_ssh_url_with_a_port() {
        assert_eq!(
            parse_remote("ssh://git@ghe.example.com:2222/octo/code"),
            Some(("ghe.example.com".to_owned(), "octo/code".to_owned()))
        );
    }

    #[test]
    fn refuses_a_remote_with_no_path() {
        assert_eq!(parse_remote("https://github.com"), None);
    }

    #[test]
    fn reads_the_provider_of_a_public_host() {
        assert_eq!(provider_for_host("github.com"), "github");
        assert_eq!(provider_for_host("acme.ghe.com"), "github");
        assert_eq!(provider_for_host("gitlab.com"), "gitlab");
        assert_eq!(provider_for_host("git.internal"), "unknown");
    }
}
