//! Which forge a checkout belongs to, read from its git remotes.
//!
//! The original resolves this through the VCS driver and the shared source
//! control definitions: every remote URL is offered to each host's
//! `recognizeRemote`, `origin` wins, and the repository's `owner/name` becomes
//! the issue scope. Only GitHub's recognition is implemented here, which is the
//! host this family drives; any other remote is left unclaimed.

use std::path::Path;

use super::transport;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub url: String,
}

/// One repository on one forge: where it is served from and how it is named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locator {
    pub host: String,
    /// `owner/name`, the scope an issue listing reads.
    pub scope: String,
    pub remote_name: String,
    pub remote_url: String,
}

/// `git remote -v`, which names every remote even in a repository with no commits.
pub async fn list(cwd: &Path) -> Vec<Remote> {
    let Ok(output) = transport::tool("git", ["remote", "-v"])
        .cwd(cwd)
        .max_output(64 * 1024)
        .run()
        .await
    else {
        return Vec::new();
    };
    if output.code != Some(0) {
        return Vec::new();
    }
    let mut remotes: Vec<Remote> = Vec::new();
    for line in output.text().lines() {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(url)) = (parts.next(), parts.next()) else {
            continue;
        };
        if remotes.iter().any(|remote| remote.name == name) {
            continue;
        }
        remotes.push(Remote {
            name: name.to_owned(),
            url: url.to_owned(),
        });
    }
    remotes
}

/// `isGitHubHost`: github.com, a `.ghe.com` tenant, or any name with a
/// `github` label, which is how GitHub Enterprise Server is recognized.
pub fn is_github_host(hostname: &str) -> bool {
    let host = hostname.trim().to_ascii_lowercase();
    host == "github.com"
        || host.ends_with(".ghe.com")
        || host.split('.').any(|part| part == "github")
}

/// The host and path of a remote URL, for both `https://` and `git@host:path`.
pub fn parse_remote(url: &str) -> Option<(String, String)> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (host, path) = match trimmed.find("://") {
        Some(at) => {
            let rest = &trimmed[at + 3..];
            let (authority, path) = rest.split_once('/')?;
            let host = authority.rsplit('@').next()?;
            (host, path)
        }
        None => {
            let rest = trimmed.rsplit('@').next()?;
            let (host, path) = rest.split_once(':')?;
            (host, path)
        }
    };
    let host = host.split(':').next()?.trim().to_ascii_lowercase();
    let path = path.trim().trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some((host, path.to_owned()))
}

fn is_repository_path(path: &str) -> bool {
    let segments: Vec<&str> = path.split('/').collect();
    segments.len() == 2
        && segments.iter().all(|segment| {
            !segment.is_empty()
                && *segment != "."
                && *segment != ".."
                && segment
                    .chars()
                    .all(|char| char.is_alphanumeric() || matches!(char, '_' | '.' | '-'))
        })
}

/// A remote that names a GitHub repository, or none.
pub fn github_locator(remote: &Remote) -> Option<Locator> {
    let (host, path) = parse_remote(&remote.url)?;
    if !is_github_host(&host) || !is_repository_path(&path) {
        return None;
    }
    Some(Locator {
        host,
        scope: path,
        remote_name: remote.name.clone(),
        remote_url: remote.url.clone(),
    })
}

/// Every GitHub repository whose issues are the checkout's own, as
/// `issueBindings` chooses them: the one `origin` names first, then any other
/// remote on the same host, each scope once.
pub async fn github_bindings(cwd: &Path) -> Vec<Locator> {
    let remotes = list(cwd).await;
    let mut claimed: Vec<Locator> = Vec::new();
    for remote in &remotes {
        if let Some(locator) = github_locator(remote) {
            claimed.push(locator);
        }
    }
    claimed.sort_by_key(|locator| u8::from(locator.remote_name != "origin"));
    let mut bindings: Vec<Locator> = Vec::new();
    for locator in claimed {
        let duplicate = bindings.iter().any(|kept| {
            kept.host == locator.host && kept.scope.eq_ignore_ascii_case(&locator.scope)
        });
        // A second host's repositories are another project's issues.
        let foreign = bindings
            .first()
            .is_some_and(|primary| primary.host != locator.host);
        if !duplicate && !foreign {
            bindings.push(locator);
        }
    }
    bindings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_remote_url_shapes() {
        assert_eq!(
            parse_remote("https://github.com/owner/repo.git"),
            Some(("github.com".into(), "owner/repo".into()))
        );
        assert_eq!(
            parse_remote("git@github.com:owner/repo.git"),
            Some(("github.com".into(), "owner/repo".into()))
        );
        assert_eq!(
            parse_remote("https://user:token@git.example.com:8443/owner/repo/"),
            Some(("git.example.com".into(), "owner/repo".into()))
        );
        assert_eq!(parse_remote("not a url"), None);
    }

    #[test]
    fn claims_only_github_hosts() {
        assert!(is_github_host("github.com"));
        assert!(is_github_host("tenant.ghe.com"));
        assert!(is_github_host("github.example.com"));
        assert!(!is_github_host("gitlab.com"));
        assert_eq!(
            github_locator(&Remote {
                name: "origin".into(),
                url: "https://gitlab.com/owner/repo".into(),
            }),
            None
        );
        let locator = github_locator(&Remote {
            name: "origin".into(),
            url: "https://github.com/owner/repo".into(),
        })
        .expect("locator");
        assert_eq!(locator.scope, "owner/repo");
    }

    #[test]
    fn refuses_a_path_that_is_not_one_repository() {
        assert!(!is_repository_path("owner"));
        assert!(!is_repository_path("owner/repo/extra"));
        assert!(!is_repository_path("owner/.."));
        assert!(is_repository_path("owner/repo.js"));
    }
}
