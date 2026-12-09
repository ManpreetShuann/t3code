//! Thread pull request identity: which pull request a link or URL names.
//!
//! Ported from `makeThreadPullRequests` (source-control-core) bound to the
//! built-in registry (source-control-definitions), with each host's
//! `parseChangeRequestUrl` and `canonicalRepositoryKey`. Keys are persisted
//! and compared as text, so `fixtures/pull-request-keys.json`, captured from
//! the original, pins every function here.

use std::sync::LazyLock;

use regex::Regex;
use url::Url;

/// A pull request as a URL or link names it (`ChangeRequestLink`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeRequestLink {
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub authority: Option<String>,
}

/// A pull request's identity (`ThreadPullRequestKey`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestKey {
    pub host: String,
    pub repository: String,
    pub number: u64,
}

impl PullRequestKey {
    /// `threadPullRequestKeyOf` of an already normalized key.
    pub fn text(&self) -> String {
        format!("{}/{}#{}", self.host, self.repository, self.number)
    }
}

/// What `normalizeThreadPullRequestKey` reads (`ThreadPullRequestKeySource`).
#[derive(Clone, Copy, Debug)]
pub struct KeySource<'a> {
    pub host: &'a str,
    pub repository: &'a str,
    pub number: u64,
    pub authority: Option<&'a str>,
    pub url: Option<&'a str>,
}

const TANSTACK_SOURCE_HOST: &str = "source.tanstack.com";
const CURSOR_ORIGIN_GIT_HOST: &str = "origin.cursor.com";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static GITCAFE_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^/([^/]+/[^/]+)/pulls?/([0-9]+)(?:/|$)"));
static TANSTACK_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^/(?:@|%40)?([^/@%]+/[^/]+)/pull/([0-9]+)(?:/|$)"));
static ORIGIN_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^/codebase/([^/]+/[^/]+)/pull/([0-9]+)(?:/|$)"));
static AZURE_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^/((?:[^/]+/)*_git/[^/]+)/pullrequest/([0-9]+)(?:/|$)"));
static GITLAB_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^/([^/]+(?:/[^/]+)+)/-/merge_requests/([0-9]+)(?:/|$)"));
static GITHUB_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^/([^/]+/[^/]+)/pull/([0-9]+)(?:/|$)"));
static FORGEJO_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^/([^/]+(?:/[^/]+)+)/pulls/([0-9]+)(?:/|$)"));
static BITBUCKET_SERVER_PATH: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"^(.*?)/(projects|users)/([^/]+)/repos/([^/]+)/pull-requests/([0-9]+)(?:/|$)")
});
static BITBUCKET_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^/([^/]+/[^/]+)/pull-requests/([0-9]+)(?:/|$)"));

static GITLAB_ALT_SSH_KEY: LazyLock<Regex> = LazyLock::new(|| regex(r"^altssh\.gitlab\.com/(.+)$"));
static BITBUCKET_SSH_KEY: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(?:alt)?ssh\.bitbucket\.org/([^/]+/[^/]+)$"));
static AZURE_SSH_KEY: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"^(?:ssh\.dev\.azure\.com|vs-ssh\.visualstudio\.com)/v3/([^/]+)/([^/]+)/([^/]+)$")
});
static AZURE_LEGACY_KEY: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"^([^./]+)\.visualstudio\.com/(?:defaultcollection/)?((?:[^/]+/)?_git/[^/]+)$")
});
static AZURE_SHORTHAND_KEY: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(dev\.azure\.com/[^/]+)/(?:defaultcollection/)?_git/([^/]+)$"));
static OWNER_MARK: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^(?:@|%40)"));
static PRIVATE_COMPANION: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\.private$"));

/// `new URL(value)` restricted to HTTP, as the registry's `httpUrl`.
fn http_url(value: &str) -> Option<Url> {
    Url::parse(value)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
}

/// `URL.hostname`.
fn hostname(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_lowercase()
}

/// `URL.host`: the hostname and a port that is not the scheme's default.
fn host_with_port(url: &Url) -> String {
    match url.port() {
        Some(port) => format!("{}:{port}", hostname(url)),
        None => hostname(url),
    }
}

/// `Number(digits)` kept only when it is a safe positive integer.
fn positive_number(digits: &str) -> Option<u64> {
    let value: u128 = digits.parse().ok()?;
    (1..=(1u128 << 53) - 1)
        .contains(&value)
        .then(|| u64::try_from(value).ok())
        .flatten()
}

/// `parseChangeRequestPath`.
fn change_request_path(url: &Url, route: &Regex) -> Option<ChangeRequestLink> {
    let found = route.captures(url.path())?;
    let repository = found.get(1)?.as_str();
    let number = positive_number(found.get(2)?.as_str())?;
    (!repository.is_empty()).then(|| ChangeRequestLink {
        host: hostname(url),
        repository: canonical_repository_path(repository),
        number,
        authority: None,
    })
}

fn is_bitbucket_host(host: &str) -> bool {
    host == "bitbucket.org"
        || host.ends_with(".bitbucket.org")
        || host.split('.').any(|label| label == "bitbucket")
}

fn pull_request_repository(repository: &str) -> String {
    PRIVATE_COMPANION.replace(repository, "").into_owned()
}

fn gitcafe(url: &Url) -> Option<ChangeRequestLink> {
    matches!(hostname(url).as_str(), "git.cafe" | "staging.git.cafe")
        .then(|| change_request_path(url, &GITCAFE_PATH))
        .flatten()
}

fn tanstack_source(url: &Url) -> Option<ChangeRequestLink> {
    if hostname(url) != TANSTACK_SOURCE_HOST {
        return None;
    }
    let link = change_request_path(url, &TANSTACK_PATH)?;
    Some(ChangeRequestLink {
        repository: pull_request_repository(&link.repository),
        ..link
    })
}

fn cursor_origin(url: &Url) -> Option<ChangeRequestLink> {
    if !matches!(hostname(url).as_str(), "cursor.com" | "www.cursor.com") {
        return None;
    }
    let found = ORIGIN_PATH.captures(url.path())?;
    let repository = found.get(1)?.as_str();
    let number = positive_number(found.get(2)?.as_str())?;
    (!repository.is_empty()).then(|| ChangeRequestLink {
        host: CURSOR_ORIGIN_GIT_HOST.to_owned(),
        repository: repository.to_lowercase(),
        number,
        authority: None,
    })
}

fn azure_devops(url: &Url) -> Option<ChangeRequestLink> {
    let link = change_request_path(url, &AZURE_PATH)?;
    Some(match url.port() {
        None => link,
        Some(_) => ChangeRequestLink {
            authority: Some(host_with_port(url)),
            ..link
        },
    })
}

fn gitlab(url: &Url) -> Option<ChangeRequestLink> {
    change_request_path(url, &GITLAB_PATH)
}

fn github(url: &Url) -> Option<ChangeRequestLink> {
    change_request_path(url, &GITHUB_PATH)
}

fn forgejo(url: &Url) -> Option<ChangeRequestLink> {
    let link = change_request_path(url, &FORGEJO_PATH)?;
    Some(ChangeRequestLink {
        authority: Some(host_with_port(url)),
        ..link
    })
}

fn bitbucket_server(url: &Url) -> Option<ChangeRequestLink> {
    let found = BITBUCKET_SERVER_PATH.captures(url.path())?;
    let number = positive_number(&found[5])?;
    let mark = if &found[2] == "users" { "~" } else { "" };
    Some(ChangeRequestLink {
        host: hostname(url),
        repository: format!("{mark}{}/{}", &found[3], &found[4]).to_lowercase(),
        number,
        authority: url.port().map(|_| host_with_port(url)),
    })
}

fn bitbucket(url: &Url) -> Option<ChangeRequestLink> {
    is_bitbucket_host(&hostname(url))
        .then(|| change_request_path(url, &BITBUCKET_PATH))
        .flatten()
}

/// The registry's `parseChangeRequestUrl`: the first host, in claim order,
/// that reads `value` as one of its change requests.
pub fn parse_change_request_url(value: &str) -> Option<ChangeRequestLink> {
    let url = http_url(value)?;
    [
        gitcafe,
        tanstack_source,
        cursor_origin,
        azure_devops,
        gitlab,
        github,
        forgejo,
        bitbucket_server,
        bitbucket,
    ]
    .iter()
    .find_map(|parse| parse(&url))
}

/// `canonicalRepositoryPath`: one lower-case spelling of a repository path.
pub fn canonical_repository_path(path: &str) -> String {
    path.split('/')
        .map(|segment| match decode_uri_component(segment) {
            // Lower case before encoding: lower-casing `%C3%84` never reaches the `Ä` it names.
            Some(decoded) => encode_uri_component(&decoded.to_lowercase()).to_lowercase(),
            None => segment.to_lowercase(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// `decodeURIComponent`, `None` where it throws.
fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `encodeURIComponent`.
fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The canonical key of the one host with more than one spelling of `key`.
fn repository_key_owner(key: &str) -> Option<String> {
    if let Some(found) = GITLAB_ALT_SSH_KEY.captures(key) {
        return Some(format!("gitlab.com/{}", &found[1]));
    }
    if let Some(slash) = key.find('/').filter(|slash| *slash > 0)
        && key[..slash].to_lowercase() == TANSTACK_SOURCE_HOST
    {
        let repository = OWNER_MARK.replace(&key[slash + 1..], "");
        return Some(format!(
            "{TANSTACK_SOURCE_HOST}/{}",
            pull_request_repository(&repository)
        ));
    }
    if let Some(found) = BITBUCKET_SSH_KEY.captures(key) {
        return Some(format!("bitbucket.org/{}", &found[1]));
    }
    let canonical = AZURE_SSH_KEY.replace(key, "dev.azure.com/${1}/${2}/_git/${3}");
    let canonical = AZURE_LEGACY_KEY.replace(&canonical, "dev.azure.com/${1}/${2}");
    let canonical = AZURE_SHORTHAND_KEY.replace(&canonical, "${1}/${2}/_git/${2}");
    canonical
        .starts_with("dev.azure.com/")
        .then(|| canonical.into_owned())
}

/// Keys persisted before paths had one spelling still compare equal.
fn canonical_key_path(key: &str) -> String {
    match key.find('/') {
        Some(slash) => format!(
            "{}/{}",
            &key[..slash],
            canonical_repository_path(&key[slash + 1..])
        ),
        None => key.to_owned(),
    }
}

/// The registry's `canonicalRepositoryKey`.
pub fn canonical_repository_key(key: &str) -> String {
    let path = canonical_key_path(key);
    repository_key_owner(&path).unwrap_or(path)
}

/// The registry's `findByRepositoryKey`, as whether any host claims the key.
fn has_repository_key_owner(key: &str) -> bool {
    repository_key_owner(&canonical_key_path(key)).is_some()
}

/// `normalizeThreadPullRequestKey`.
pub fn normalize_key(source: KeySource<'_>) -> PullRequestKey {
    let parsed = source.url.and_then(parse_change_request_url);
    let authority = source.authority.map(str::to_owned).or_else(|| {
        parsed
            .filter(|parsed| {
                parsed.repository == canonical_repository_path(js_trim(source.repository))
                    && parsed.number == source.number
            })
            .and_then(|parsed| parsed.authority)
    });
    let canonical = canonical_repository_key(&format!(
        "{}/{}",
        js_trim(authority.as_deref().unwrap_or(source.host)).to_lowercase(),
        js_trim(source.repository).to_lowercase(),
    ));
    let (host, repository) = canonical.split_once('/').unwrap_or((&canonical, ""));
    PullRequestKey {
        host: host.to_owned(),
        repository: repository.to_owned(),
        number: source.number,
    }
}

/// `threadPullRequestKeysEqual`.
pub fn keys_equal(left: KeySource<'_>, right: KeySource<'_>) -> bool {
    normalize_key(left) == normalize_key(right)
}

/// `legacyThreadPullRequestKey`: the key of a pre-link `linkedPullRequest`.
pub fn legacy_key(repository: &str, number: u64, url: &str) -> PullRequestKey {
    if let Some(parsed) = parse_change_request_url(url).filter(|parsed| parsed.number == number)
        && (parsed.authority.is_some()
            || has_repository_key_owner(&format!("{}/{}", parsed.host, parsed.repository)))
    {
        return normalize_key(KeySource {
            host: &parsed.host,
            repository: &parsed.repository,
            number: parsed.number,
            authority: parsed.authority.as_deref(),
            url: None,
        });
    }
    let host = Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned());
    let host = js_trim(&host).to_lowercase();
    PullRequestKey {
        host: if host.is_empty() {
            "unknown".to_owned()
        } else {
            host
        },
        repository: js_trim(repository).to_lowercase(),
        number,
    }
}

/// `canonicalizeGitCafePullRequestUrl`: GitCafe's one spelling of its own
/// pull request URLs; any other URL is returned as it is.
pub fn canonicalize_gitcafe_pull_request_url(value: &str) -> String {
    match Url::parse(value)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .and_then(|url| gitcafe(&url))
    {
        Some(link) => format!(
            "https://{}/{}/pulls/{}",
            link.host, link.repository, link.number
        ),
        None => value.to_owned(),
    }
}

/// `String.prototype.trim`.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c| {
        matches!(
            c,
            '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
                | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
        )
    })
}
