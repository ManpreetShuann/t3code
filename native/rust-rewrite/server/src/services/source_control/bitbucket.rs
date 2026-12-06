//! The Bitbucket drivers of the forge family: the repository operations and the sign-in this
//! family reports for `bitbucket` and `bitbucket-server`.
//!
//! Mirrors `BitbucketApi.ts` (`resolveRepository`, `getRepository`, `createRepository`,
//! `probeAuth`, `normalizeRepositoryCloneUrls`) and the same four of `BitbucketServerApi.ts`.
//! Both speak REST through this family's own `curl` transport, with the credential read from the
//! saved settings first and the environment second, exactly as the originals read it.
//!
//! The credential is read here rather than shared with the change-request family, because
//! `COMMON.md` keeps each family's state its own.

use std::path::Path;

use serde_json::{Value, json};

use super::discovery::provider_auth;
use super::transport;
use crate::services::{Dispatch, ServiceContext};

pub const CLOUD: &str = "bitbucket";
pub const SERVER: &str = "bitbucket-server";
/// `BitbucketApi.DEFAULT_BASE_URL`.
const CLOUD_BASE: &str = "https://api.bitbucket.org/2.0";
/// Cloud has one host, which `probeAuth` names whether or not a credential is configured.
const CLOUD_HOST: &str = "bitbucket.org";
const SERVER_API_ROOT: &str = "/rest/api/1.0";
/// `mapRepositoryError`'s fallback, which never quotes the forge's own words.
const UNAVAILABLE: &str = "The source control operation could not be completed.";
/// `authFromCredential`'s unauthenticated detail.
const CLOUD_HINT: &str = "Add a Bitbucket token in Settings → Source control & issues, or set the T3CODE_BITBUCKET_* environment variables on the server.";
/// `BitbucketServerApi.CONFIGURATION_HINT`.
const SERVER_HINT: &str = "Add a Bitbucket Data Center host and token in Settings → Source Control, or set T3CODE_BITBUCKET_SERVER_URL and T3CODE_BITBUCKET_SERVER_TOKEN on the server.";

/// Whether this provider is one of the two this module drives.
pub fn is_bitbucket(provider: &str) -> bool {
    provider == CLOUD || provider == SERVER
}

fn failure(provider: &str, operation: &str, detail: &str) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "SourceControlRepositoryError",
        "provider": provider,
        "operation": operation,
        "detail": detail,
    }))
}

/// `HEADER_SAFE`: a credential that cannot be written into a header is unresolved.
fn header_safe(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn base64(raw: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in raw.chunks(3) {
        let bytes = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let triple = u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2]);
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(
                    ALPHABET[(triple >> (18 - index * 6)) as usize & 0x3f],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn settings_group(state_dir: &Path, provider: &str) -> Value {
    std::fs::read_to_string(state_dir.join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|saved| saved.get("sourceControlHosts")?.get(provider).cloned())
        .unwrap_or(Value::Null)
}

fn saved(group: &Value, field: &str) -> Option<String> {
    let text = group.get(field)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn from_env(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?;
    let value = value.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

/// One resolved credential: where the API is and what signs in to it.
pub struct Credential {
    pub provider: &'static str,
    pub base: String,
    pub host: String,
    authorization: String,
    /// Which credential answered, as `probeAuth`'s detail reports it.
    pub detail: &'static str,
    /// The account the credential itself names, which only Cloud's email sign-in has.
    pub account: Option<String>,
}

/// `connectionFromUrl`: credentials in the URL, a query, a fragment and bitbucket.org itself are
/// all refused for a Data Center host.
fn server_mount(raw: &str) -> Option<String> {
    let url = raw.trim().trim_end_matches('/');
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    if rest.contains('@') || url.contains('?') || url.contains('#') || rest.is_empty() {
        return None;
    }
    let host = rest.split('/').next()?.to_ascii_lowercase();
    let bare = host.split(':').next().unwrap_or(&host);
    if bare.is_empty() || bare == "bitbucket.org" || bare == "api.bitbucket.org" {
        return None;
    }
    Some(url.to_owned())
}

/// The credential one Bitbucket provider reads, or nothing where none is configured.
pub fn credential(state_dir: &Path, provider: &str) -> Option<Credential> {
    if provider == SERVER {
        let group = settings_group(state_dir, SERVER);
        let url = saved(&group, "url").or_else(|| from_env("T3CODE_BITBUCKET_SERVER_URL"))?;
        let token = saved(&group, "token")
            .or_else(|| from_env("T3CODE_BITBUCKET_SERVER_TOKEN"))
            .filter(|token| header_safe(token))?;
        let mount = server_mount(&url)?;
        let host = mount
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        return Some(Credential {
            provider: SERVER,
            base: format!("{mount}{SERVER_API_ROOT}"),
            host,
            authorization: format!("Bearer {token}"),
            detail: "An access token is configured.",
            account: None,
        });
    }
    let group = settings_group(state_dir, CLOUD);
    let base = from_env("T3CODE_BITBUCKET_API_BASE_URL")
        .map(|base| base.trim_end_matches('/').to_owned())
        .unwrap_or_else(|| CLOUD_BASE.to_owned());
    if let Some(access) = saved(&group, "accessToken")
        .or_else(|| from_env("T3CODE_BITBUCKET_ACCESS_TOKEN"))
        .filter(|token| header_safe(token))
    {
        return Some(Credential {
            provider: CLOUD,
            base,
            host: CLOUD_HOST.to_owned(),
            authorization: format!("Bearer {access}"),
            detail: "An access token is configured.",
            account: None,
        });
    }
    let email = saved(&group, "email")
        .or_else(|| from_env("T3CODE_BITBUCKET_EMAIL"))
        .filter(|email| header_safe(email))?;
    let token = saved(&group, "apiToken")
        .or_else(|| from_env("T3CODE_BITBUCKET_API_TOKEN"))
        .filter(|token| header_safe(token))?;
    Some(Credential {
        provider: CLOUD,
        base,
        host: CLOUD_HOST.to_owned(),
        authorization: format!("Basic {}", base64(format!("{email}:{token}").as_bytes())),
        detail: "An API token is configured.",
        account: Some(email),
    })
}

async fn request(
    credential: &Credential,
    method: &'static str,
    path: &str,
    body: Option<&Value>,
) -> Option<transport::Response> {
    let url = format!("{}/{path}", credential.base.trim_end_matches('/'));
    let mut call = transport::http(method, url)
        .header("authorization", &credential.authorization)
        .header("accept", "application/json");
    if let Some(body) = body {
        call = call
            .header("content-type", "application/json")
            .body(body.to_string().into_bytes());
    }
    call.send().await.ok()
}

/// `repositoryLocator`: the last two path segments of whatever was given, without `.git`.
pub fn locator(selector: &str) -> Option<(String, String)> {
    let trimmed = selector.trim().trim_end_matches('/');
    let without_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    // `git@bitbucket.org:workspace/repo.git` keeps its path after the colon.
    let path = match without_scheme.split_once('@') {
        Some((_, rest)) => rest.replacen(':', "/", 1),
        None => without_scheme.to_owned(),
    };
    let segments: Vec<&str> = path
        .split('/')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    let (owner, name) = match segments.as_slice() {
        [.., owner, name] => (*owner, *name),
        _ => return None,
    };
    let name = name.trim_end_matches(".git");
    if owner.is_empty() || name.is_empty() || owner.contains(char::is_whitespace) {
        return None;
    }
    Some((owner.to_owned(), name.to_owned()))
}

/// `normalizeRepositoryCloneUrls`: the HTTPS and SSH clone links the host named.
fn clone_urls(body: &Value, full_name: String) -> Option<(String, String, String)> {
    let links = body.get("links")?.get("clone")?.as_array()?;
    let named = |wanted: &[&str]| {
        links.iter().find_map(|link| {
            let name = link.get("name")?.as_str()?.to_ascii_lowercase();
            let href = link.get("href")?.as_str()?.trim();
            (wanted.contains(&name.as_str()) && !href.is_empty()).then(|| href.to_owned())
        })
    };
    let https = named(&["https", "http"])?;
    let ssh = named(&["ssh"]).unwrap_or_else(|| https.clone());
    Some((full_name, https, ssh))
}

fn path_of(credential: &Credential, owner: &str, name: &str) -> String {
    if credential.provider == SERVER {
        format!("projects/{owner}/repos/{name}")
    } else {
        format!("repositories/{owner}/{name}")
    }
}

/// `getRepository`: the repository a selector names, with its clone URLs.
pub async fn read_repository(
    state_dir: &Path,
    provider: &str,
    operation: &str,
    selector: &str,
) -> Result<(String, String, String), Dispatch> {
    let Some(credential) = credential(state_dir, provider) else {
        return Err(failure(
            provider,
            operation,
            if provider == SERVER {
                SERVER_HINT
            } else {
                CLOUD_HINT
            },
        ));
    };
    let Some((owner, name)) = locator(selector) else {
        return Err(failure(
            provider,
            operation,
            if provider == SERVER {
                "Repositories are named PROJECT/slug."
            } else {
                "Repositories are named workspace/repository."
            },
        ));
    };
    let answer = request(
        &credential,
        "GET",
        &path_of(&credential, &owner, &name),
        None,
    )
    .await
    .ok_or_else(|| failure(provider, operation, UNAVAILABLE))?;
    if answer.status == 404 {
        return Err(failure(
            provider,
            operation,
            &format!("No repository named {owner}/{name} that this account can see."),
        ));
    }
    if !answer.ok() {
        return Err(failure(provider, operation, UNAVAILABLE));
    }
    let body = answer
        .json()
        .ok_or_else(|| failure(provider, operation, UNAVAILABLE))?;
    let full_name = full_name_of(&body, provider, &owner, &name);
    clone_urls(&body, full_name).ok_or_else(|| {
        failure(
            provider,
            operation,
            "Bitbucket returned an invalid repository.",
        )
    })
}

fn full_name_of(body: &Value, provider: &str, owner: &str, name: &str) -> String {
    if provider == SERVER {
        let project = body
            .get("project")
            .and_then(|project| project.get("key"))
            .and_then(Value::as_str)
            .unwrap_or(owner);
        let slug = body.get("slug").and_then(Value::as_str).unwrap_or(name);
        return format!("{project}/{slug}");
    }
    body.get("full_name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{owner}/{name}"))
}

/// `createRepository`: a new repository in the workspace or project the selector names.
pub async fn create_repository(
    state_dir: &Path,
    provider: &str,
    operation: &str,
    selector: &str,
    private: bool,
) -> Result<(String, String, String), Dispatch> {
    let Some(credential) = credential(state_dir, provider) else {
        return Err(failure(
            provider,
            operation,
            if provider == SERVER {
                SERVER_HINT
            } else {
                CLOUD_HINT
            },
        ));
    };
    let Some((owner, name)) = locator(selector) else {
        return Err(failure(
            provider,
            operation,
            if provider == SERVER {
                "Name the new repository PROJECT/slug."
            } else {
                "Name the new repository workspace/repository."
            },
        ));
    };
    let (path, body) = if provider == SERVER {
        (
            format!("projects/{owner}/repos"),
            json!({ "name": name, "scmId": "git" }),
        )
    } else {
        (
            format!("repositories/{owner}/{name}"),
            json!({ "scm": "git", "is_private": private }),
        )
    };
    let answer = request(&credential, "POST", &path, Some(&body))
        .await
        .ok_or_else(|| failure(provider, operation, UNAVAILABLE))?;
    if answer.status == 404 {
        return Err(failure(
            provider,
            operation,
            &format!("No workspace or project named {owner} that this account can write to."),
        ));
    }
    if !answer.ok() {
        return Err(failure(provider, operation, UNAVAILABLE));
    }
    let created = answer
        .json()
        .ok_or_else(|| failure(provider, operation, UNAVAILABLE))?;
    let full_name = full_name_of(&created, provider, &owner, &name);
    match clone_urls(&created, full_name) {
        Some(urls) => Ok(urls),
        // A host that answers the create without clone links is read back once, as the original
        // reads the repository it just made.
        None => read_repository(state_dir, provider, operation, &format!("{owner}/{name}")).await,
    }
}

/// `probeAuth`: who the configured credential signs in as, for `server.discoverSourceControl`.
/// `None` means this is not a Bitbucket provider, so discovery answers for it as it did before.
pub async fn probe_auth(ctx: &ServiceContext, provider: &str) -> Option<Value> {
    if !is_bitbucket(provider) {
        return None;
    }
    if provider == SERVER {
        // The original names no host until one is configured, because the hint is all Settings
        // can show for an instance nobody has named yet.
        let Some(credential) = credential(&ctx.state_dir, SERVER) else {
            return Some(provider_auth(
                "unauthenticated",
                None,
                None,
                Some(SERVER_HINT),
            ));
        };
        let host = credential.host.clone();
        let answer = request(&credential, "GET", "projects?limit=1", None).await;
        let mut auth = match answer {
            None => provider_auth(
                "unknown",
                None,
                Some(&host),
                Some(&format!("{host} could not be reached.")),
            ),
            Some(answer) if answer.ok() => provider_auth(
                "authenticated",
                server_account(&credential).await.as_deref(),
                Some(&host),
                None,
            ),
            Some(answer) if answer.status == 401 || answer.status == 403 => provider_auth(
                "unauthenticated",
                None,
                Some(&host),
                Some(&format!(
                    "{host} rejected the configured token (HTTP {}).",
                    answer.status
                )),
            ),
            Some(answer) => provider_auth(
                "unknown",
                None,
                Some(&host),
                Some(&format!("{host} returned HTTP {}.", answer.status)),
            ),
        };
        // `makeDiscovery`: Settings show only the setup hint for an unauthenticated integration,
        // so a token the configured host refused reads as unverified there instead.
        if auth["status"] == json!("unauthenticated") {
            auth["status"] = json!("unknown");
        }
        return Some(auth);
    }
    // Cloud always names its one host, configured or not.
    let Some(credential) = credential(&ctx.state_dir, CLOUD) else {
        return Some(provider_auth(
            "unauthenticated",
            None,
            Some(CLOUD_HOST),
            Some(CLOUD_HINT),
        ));
    };
    // `authFromCredential`: what the credential itself says, which is the answer whenever the
    // host does not confirm it.
    let from_credential = provider_auth(
        "unknown",
        credential.account.as_deref(),
        Some(CLOUD_HOST),
        Some(credential.detail),
    );
    // Bitbucket answers an anonymous `/user` with 401, so it is asked only with a credential.
    Some(match request(&credential, "GET", "user", None).await {
        Some(answer) if answer.ok() => {
            let body = answer.json().unwrap_or(Value::Null);
            let account = ["username", "display_name", "account_id"]
                .iter()
                .find_map(|field| body.get(*field).and_then(Value::as_str))
                .map(str::trim)
                .filter(|account| !account.is_empty());
            provider_auth("authenticated", account, Some(CLOUD_HOST), None)
        }
        _ => from_credential,
    })
}

/// Data Center names the signed-in account in the `X-AUsername` response header, which only the
/// raw answer carries, so this one read runs `curl` itself.
async fn server_account(credential: &Credential) -> Option<String> {
    let output = transport::tool(
        "curl",
        [
            "--silent".to_owned(),
            "--show-error".to_owned(),
            "--include".to_owned(),
            "--request".to_owned(),
            "GET".to_owned(),
            "--header".to_owned(),
            format!("authorization: {}", credential.authorization),
            "--header".to_owned(),
            "accept: application/json".to_owned(),
            "--header".to_owned(),
            "user-agent: t3code".to_owned(),
            "--".to_owned(),
            format!("{}/projects?limit=1", credential.base.trim_end_matches('/')),
        ],
    )
    .run()
    .await
    .ok()?;
    let text = output.text();
    let head = text.split("\r\n\r\n").next().unwrap_or(&text);
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("x-ausername"))
        .map(|(_, value)| percent_decode(value.trim()))
        .filter(|account| !account.is_empty())
}

/// Data Center writes the signed-in account into a header, percent-encoded.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && at + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&raw[at + 1..at + 3], 16)
        {
            out.push(byte);
            at += 3;
            continue;
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selector_is_read_down_to_its_last_two_segments() {
        assert_eq!(
            locator("workspace/repo"),
            Some(("workspace".to_owned(), "repo".to_owned()))
        );
        assert_eq!(
            locator("https://bitbucket.org/workspace/repo.git"),
            Some(("workspace".to_owned(), "repo".to_owned()))
        );
        assert_eq!(
            locator("git@bitbucket.org:workspace/repo.git"),
            Some(("workspace".to_owned(), "repo".to_owned()))
        );
        assert_eq!(
            locator("https://bb.example.com/scm/PROJ/app.git"),
            Some(("PROJ".to_owned(), "app".to_owned()))
        );
        assert_eq!(locator("repo"), None);
        assert_eq!(locator(""), None);
    }

    #[test]
    fn the_clone_links_are_read_by_name() {
        let body = json!({
            "full_name": "ws/repo",
            "links": { "clone": [
                { "name": "https", "href": "https://bitbucket.org/ws/repo.git" },
                { "name": "ssh", "href": "git@bitbucket.org:ws/repo.git" },
            ] },
        });
        assert_eq!(
            clone_urls(&body, "ws/repo".to_owned()),
            Some((
                "ws/repo".to_owned(),
                "https://bitbucket.org/ws/repo.git".to_owned(),
                "git@bitbucket.org:ws/repo.git".to_owned(),
            ))
        );
        // Data Center names its HTTPS link `http`, and a host with no SSH mount names none.
        let data_center = json!({
            "slug": "app",
            "project": { "key": "PROJ" },
            "links": { "clone": [{ "name": "http", "href": "https://bb.example.com/scm/PROJ/app.git" }] },
        });
        let urls = clone_urls(&data_center, "PROJ/app".to_owned()).expect("clone urls");
        assert_eq!(urls.1, urls.2);
        assert_eq!(clone_urls(&json!({}), "x/y".to_owned()), None);
    }

    #[test]
    fn a_data_center_host_url_is_checked_before_it_is_used() {
        assert_eq!(
            server_mount("https://bb.example.com/stash/"),
            Some("https://bb.example.com/stash".to_owned())
        );
        assert_eq!(server_mount("https://u:p@bb.example.com"), None);
        assert_eq!(server_mount("https://bitbucket.org"), None);
    }

    #[test]
    fn a_full_name_is_the_hosts_own_spelling() {
        assert_eq!(
            full_name_of(&json!({ "full_name": "WS/Repo" }), CLOUD, "ws", "repo"),
            "WS/Repo"
        );
        assert_eq!(
            full_name_of(
                &json!({ "slug": "app", "project": { "key": "PROJ" } }),
                SERVER,
                "proj",
                "app"
            ),
            "PROJ/app"
        );
        assert_eq!(full_name_of(&json!({}), CLOUD, "ws", "repo"), "ws/repo");
    }

    #[test]
    fn an_account_name_survives_its_percent_encoding() {
        assert_eq!(
            percent_decode("ada%40example.invalid"),
            "ada@example.invalid"
        );
        assert_eq!(percent_decode("ada"), "ada");
    }

    #[test]
    fn only_the_two_bitbucket_providers_are_driven_here() {
        assert!(is_bitbucket(CLOUD));
        assert!(is_bitbucket(SERVER));
        assert!(!is_bitbucket("github"));
    }
}
