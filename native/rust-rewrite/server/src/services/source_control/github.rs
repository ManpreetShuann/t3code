//! The GitHub driver's shared parts: what `gh auth status` says, who a token
//! signs in as, and how a GitHub answer is classified.
//!
//! Every request goes through `gh api`, which holds the credential the
//! original's `GitHubCredentials` would choose. The classification of an answer
//! follows `GitHubRequestPolicy`: 401 is an authentication failure, 404 is a
//! miss, and 429 (or a 403 whose body names a limit) is a rate limit.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::discovery::{provider_auth, unknown_auth};
use super::hosts::HostSettings;
use super::transport::{self, Response, ToolFailure};

const AUTH_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// One account `gh auth status --json hosts` reported.
#[derive(Debug, Clone)]
pub struct AuthAccount {
    pub host: String,
    pub account: String,
    pub authenticated: bool,
    pub active: bool,
    pub error: Option<String>,
    /// Set when the login comes from a token variable, which outranks Settings.
    pub environment_variable: Option<String>,
}

#[derive(Debug, Default)]
pub struct AuthStatus {
    /// False when the answer was not the JSON this port understands.
    pub parsed: bool,
    pub accounts: Vec<AuthAccount>,
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// `ENVIRONMENT_TOKEN_SOURCE`: `GH_TOKEN`, `GITHUB_TOKEN` and their enterprise forms.
fn is_environment_token_source(source: &str) -> bool {
    matches!(
        source.trim(),
        "GH_TOKEN" | "GITHUB_TOKEN" | "GH_ENTERPRISE_TOKEN" | "GITHUB_ENTERPRISE_TOKEN"
    )
}

pub fn parse_auth_status(text: &str) -> AuthStatus {
    let Some(hosts) = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.get("hosts").cloned())
        .and_then(|hosts| hosts.as_object().cloned())
    else {
        return AuthStatus::default();
    };
    let mut accounts = Vec::new();
    for entries in hosts.values() {
        for entry in entries.as_array().into_iter().flatten() {
            let (Some(host), Some(login)) = (
                non_empty(entry.get("host").and_then(Value::as_str)),
                non_empty(entry.get("login").and_then(Value::as_str)),
            ) else {
                continue;
            };
            accounts.push(AuthAccount {
                host: host.to_ascii_lowercase(),
                account: login,
                authenticated: entry.get("state").and_then(Value::as_str) == Some("success"),
                active: entry
                    .get("active")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                error: non_empty(entry.get("error").and_then(Value::as_str)),
                environment_variable: non_empty(entry.get("tokenSource").and_then(Value::as_str))
                    .filter(|source| is_environment_token_source(source)),
            });
        }
    }
    AuthStatus {
        parsed: true,
        accounts,
    }
}

/// `findAuthenticatedGitHubAccount`: the active signed-in account, else any.
pub fn find_authenticated(accounts: &[&AuthAccount]) -> Option<usize> {
    accounts
        .iter()
        .position(|account| account.authenticated && account.active)
        .or_else(|| accounts.iter().position(|account| account.authenticated))
}

/// `effectiveGitHubAccount`: a token variable wins, then the account chosen in
/// Settings, then whichever signed-in account the CLI would use.
pub fn effective_account<'a>(
    host: &str,
    accounts: &'a [AuthAccount],
    settings: &HostSettings,
) -> Option<&'a AuthAccount> {
    let choice = settings.choice(host);
    if choice.and_then(|choice| choice.enabled) == Some(false) {
        return None;
    }
    let usable: Vec<&AuthAccount> = accounts
        .iter()
        .filter(|account| account.host == host && account.authenticated)
        .collect();
    if let Some(from_variable) = usable
        .iter()
        .find(|account| account.environment_variable.is_some())
    {
        return Some(from_variable);
    }
    if let Some(wanted) = choice.and_then(|choice| choice.account.as_deref())
        && let Some(chosen) = usable.iter().find(|account| account.account == wanted)
    {
        return Some(chosen);
    }
    find_authenticated(&usable).map(|at| usable[at])
}

fn accounts_field(accounts: &[AuthAccount]) -> Value {
    Value::Array(
        accounts
            .iter()
            .map(|account| {
                let mut entry = json!({
                    "host": account.host,
                    "account": account.account,
                    "active": account.active,
                    "authenticated": account.authenticated,
                });
                if let Some(error) = &account.error {
                    entry["error"] = json!(error);
                }
                if let Some(variable) = &account.environment_variable {
                    entry["environmentVariable"] = json!(variable);
                }
                entry
            })
            .collect(),
    )
}

/// `parseGitHubAuth` over the output of `gh auth status --json hosts`.
pub fn parse_cli_auth(
    stdout: &str,
    stderr: &str,
    code: Option<i32>,
    settings: &HostSettings,
) -> Value {
    let output = [stdout, stderr]
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let status = parse_auth_status(stdout);
    let accounts = if status.parsed {
        Some(accounts_field(&status.accounts))
    } else {
        None
    };
    let with_accounts = |mut auth: Value| {
        if let (Some(accounts), Value::Object(fields)) = (accounts.clone(), &mut auth) {
            fields.insert("accounts".into(), accounts);
        }
        auth
    };
    let mut hosts: Vec<String> = Vec::new();
    for account in &status.accounts {
        if !hosts.contains(&account.host) {
            hosts.push(account.host.clone());
        }
    }
    let listed: Vec<&AuthAccount> = status.accounts.iter().collect();
    let fallback = find_authenticated(&listed).map(|at| &status.accounts[at]);
    let ordered: Vec<String> = match fallback {
        Some(fallback) => std::iter::once(fallback.host.clone())
            .chain(hosts.iter().filter(|host| **host != fallback.host).cloned())
            .collect(),
        None => hosts,
    };
    let chosen = ordered
        .iter()
        .find_map(|host| effective_account(host, &status.accounts, settings));
    if let Some(chosen) = chosen {
        let detail = chosen.environment_variable.as_ref().map(|variable| {
            format!(
                "Using {variable} from the server environment; it overrides the account chosen in Settings."
            )
        });
        return with_accounts(provider_auth(
            "authenticated",
            Some(&chosen.account),
            Some(&chosen.host),
            detail.as_deref(),
        ));
    }
    if let Some(fallback) = fallback {
        return with_accounts(provider_auth(
            "unauthenticated",
            None,
            Some(&fallback.host),
            Some(
                "Every GitHub host gh is signed in to is turned off in Settings → Source control & issues.",
            ),
        ));
    }
    if status.parsed {
        let failed = status
            .accounts
            .iter()
            .find(|account| account.active)
            .or_else(|| status.accounts.first());
        let detail = failed
            .and_then(|account| account.error.clone())
            .unwrap_or_else(|| {
                "Run `gh auth login` to authenticate GitHub CLI with an active account.".to_owned()
            });
        return with_accounts(provider_auth(
            "unauthenticated",
            None,
            failed.map(|account| account.host.as_str()),
            Some(&detail),
        ));
    }
    // gh before 2.81.0 rejects --json with a nonzero exit that resembles a signed-out CLI.
    if code != Some(0) && output.contains("unknown flag: --json") {
        return unknown_auth(Some(
            "GitHub CLI is too old to report sign-in status. Update `gh` to 2.81.0 or newer (for example `brew upgrade gh`) and rescan.",
        ));
    }
    if code != Some(0) {
        let detail = transport::first_safe_line(&output)
            .unwrap_or_else(|| "Run `gh auth login` to authenticate GitHub CLI.".to_owned());
        return provider_auth("unauthenticated", None, None, Some(&detail));
    }
    let detail = transport::first_safe_line(&output)
        .unwrap_or_else(|| "GitHub CLI auth status could not be parsed.".to_owned());
    unknown_auth(Some(&detail))
}

/// Runs `gh auth status --json hosts` and reads it, as discovery's auth probe does.
pub async fn cli_auth(cwd: &Path, settings: &HostSettings) -> Value {
    match transport::tool("gh", ["auth", "status", "--json", "hosts"])
        .cwd(cwd)
        .timeout(AUTH_PROBE_TIMEOUT)
        .max_output(8_000)
        .run()
        .await
    {
        Err(failure) => unknown_auth(Some(&failure.detail())),
        Ok(output) => parse_cli_auth(&output.text(), &output.stderr, output.code, settings),
    }
}

/// Why the `user` read did not name the viewer.
#[derive(Debug, Clone)]
pub enum ViewerRefusal {
    /// GitHub refused the credential.
    Refused,
    /// The check itself could not be made, which is not a refusal.
    Unreadable(String),
}

/// The login whichever credential `gh` would use signs in as.
pub async fn viewer_login(host: &str) -> Result<String, ViewerRefusal> {
    let response = transport::github(host, "user")
        .send()
        .await
        .map_err(|failure| ViewerRefusal::Unreadable(failure.detail()))?;
    match classify(&response) {
        Outcome::Unauthorized => Err(ViewerRefusal::Refused),
        Outcome::Ok => response
            .json()
            .and_then(|body| body.get("login").and_then(Value::as_str).map(str::to_owned))
            .filter(|login| !login.trim().is_empty())
            .ok_or_else(|| {
                ViewerRefusal::Unreadable("GitHub returned an unreadable account.".to_owned())
            }),
        other => Err(ViewerRefusal::Unreadable(other.detail(&response))),
    }
}

/// How `GitHubRequestPolicy` reads one answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Unauthorized,
    NotFound,
    RateLimited,
    Failed,
}

impl Outcome {
    /// What the original reports for this outcome, never the forge's own words
    /// about a credential.
    pub fn detail(&self, response: &Response) -> String {
        match self {
            Self::Ok => String::new(),
            Self::Unauthorized => "GitHub authentication is unavailable. Sign in and retry.".into(),
            Self::NotFound => "GitHub could not find the requested issue.".into(),
            Self::RateLimited => "GitHub API rate limit exceeded.".into(),
            Self::Failed => github_messages(response)
                .first()
                .cloned()
                .unwrap_or_else(|| "The GitHub issue request failed.".to_owned()),
        }
    }
}

/// Every message GitHub put in the answer, REST and GraphQL alike.
pub fn github_messages(response: &Response) -> Vec<String> {
    let Some(body) = response.json() else {
        return Vec::new();
    };
    let mut messages = Vec::new();
    if let Some(message) = body.get("message").and_then(Value::as_str) {
        messages.push(message.to_owned());
    }
    for error in body
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(message) = error.get("message").and_then(Value::as_str) {
            messages.push(message.to_owned());
        }
    }
    messages
}

fn names_limit(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("rate limit") || lower.contains("abuse detection mechanism")
}

pub fn classify(response: &Response) -> Outcome {
    let messages = github_messages(response);
    let rate_limited = response.status == 429
        || (response.status == 403
            && (names_limit(&response.body)
                || messages.iter().any(|message| names_limit(message))));
    if rate_limited {
        return Outcome::RateLimited;
    }
    if response.status == 401 {
        return Outcome::Unauthorized;
    }
    if response.status == 404 {
        return Outcome::NotFound;
    }
    if !response.ok() {
        return Outcome::Failed;
    }
    // A GraphQL answer carries its refusal in a 200.
    let graphql_errors = response
        .json()
        .and_then(|body| body.get("errors").cloned())
        .and_then(|errors| errors.as_array().cloned())
        .unwrap_or_default();
    if graphql_errors.is_empty() {
        return Outcome::Ok;
    }
    let typed_limit = graphql_errors.iter().any(|error| {
        error.get("type").and_then(Value::as_str) == Some("RATE_LIMITED")
            || error
                .get("message")
                .and_then(Value::as_str)
                .is_some_and(names_limit)
    });
    if typed_limit {
        return Outcome::RateLimited;
    }
    let not_found = graphql_errors
        .iter()
        .any(|error| error.get("type").and_then(Value::as_str) == Some("NOT_FOUND"));
    if not_found {
        return Outcome::NotFound;
    }
    Outcome::Failed
}

/// The `data` of a GraphQL answer, or the outcome that explains its absence.
pub fn graphql_data(response: &Response) -> Result<Value, Outcome> {
    match classify(response) {
        Outcome::Ok => response
            .json()
            .and_then(|body| body.get("data").cloned())
            .filter(|data| !data.is_null())
            .ok_or(Outcome::Failed),
        other => Err(other),
    }
}

/// A failure of the tool itself, which the original reports as a missing tool
/// when the CLI is absent.
pub fn tool_outcome(failure: &ToolFailure) -> &'static str {
    match failure {
        ToolFailure::Missing { .. } => "missing-tool",
        _ => "failed",
    }
}

/// A read made as the app sign-in itself, with the token the device flow saved,
/// so it never picks up whatever credential outranks it elsewhere.
pub fn app_request(host: &str, token: &str, path: &str) -> transport::Http {
    let base = if host == super::hosts::PUBLIC_GITHUB_HOST {
        format!("https://api.{host}")
    } else {
        format!("https://{host}/api/v3")
    };
    transport::http("GET", format!("{base}/{path}"))
        .header("authorization", &format!("Bearer {token}"))
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "t3code")
}

/// The login the app sign-in belongs to, as `GitHubAppAccess.viewer` reads it.
pub async fn app_viewer(host: &str, token: &str) -> Option<String> {
    let response = app_request(host, token, "user").send().await.ok()?;
    if !response.ok() {
        return None;
    }
    response
        .json()?
        .get("login")?
        .as_str()
        .map(str::trim)
        .filter(|login| !login.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(hosts: &[(&str, Option<&str>, Option<bool>)]) -> HostSettings {
        let mut settings = HostSettings::default();
        for (host, account, enabled) in hosts {
            settings.hosts.insert(
                (*host).to_owned(),
                super::super::hosts::HostChoice {
                    account: account.map(str::to_owned),
                    enabled: *enabled,
                },
            );
        }
        settings
    }

    const TWO_ACCOUNTS: &str = r#"{"hosts":{"github.com":[
        {"state":"success","active":false,"host":"GitHub.com","login":"octocat"},
        {"state":"success","active":true,"host":"github.com","login":"hubot"}
    ]}}"#;

    #[test]
    fn prefers_the_account_settings_chose() {
        let status = parse_auth_status(TWO_ACCOUNTS);
        assert!(status.parsed);
        let chosen = effective_account(
            "github.com",
            &status.accounts,
            &settings(&[("github.com", Some("octocat"), None)]),
        )
        .expect("account");
        assert_eq!(chosen.account, "octocat");
    }

    #[test]
    fn prefers_a_token_variable_over_settings() {
        let status = parse_auth_status(
            r#"{"hosts":{"github.com":[
                {"state":"success","active":true,"host":"github.com","login":"chosen"},
                {"state":"success","active":false,"host":"github.com","login":"fromEnv","tokenSource":"GH_TOKEN"}
            ]}}"#,
        );
        let chosen = effective_account(
            "github.com",
            &status.accounts,
            &settings(&[("github.com", Some("chosen"), None)]),
        )
        .expect("account");
        assert_eq!(chosen.account, "fromEnv");
        let auth = parse_cli_auth(
            r#"{"hosts":{"github.com":[{"state":"success","active":true,"host":"github.com","login":"fromEnv","tokenSource":"GH_TOKEN"}]}}"#,
            "",
            Some(0),
            &HostSettings::default(),
        );
        assert_eq!(auth["status"], json!("authenticated"));
        assert!(
            auth["detail"]["value"]
                .as_str()
                .expect("detail")
                .contains("overrides the account chosen in Settings")
        );
        assert_eq!(
            auth["accounts"][0]["environmentVariable"],
            json!("GH_TOKEN")
        );
    }

    #[test]
    fn reports_a_host_every_setting_turned_off() {
        let auth = parse_cli_auth(
            TWO_ACCOUNTS,
            "",
            Some(0),
            &settings(&[("github.com", None, Some(false))]),
        );
        assert_eq!(auth["status"], json!("unauthenticated"));
        assert_eq!(auth["host"]["value"], json!("github.com"));
        assert!(
            auth["detail"]["value"]
                .as_str()
                .expect("detail")
                .contains("turned off in Settings")
        );
    }

    #[test]
    fn names_an_outdated_cli_rather_than_a_signed_out_one() {
        let auth = parse_cli_auth(
            "",
            "unknown flag: --json",
            Some(1),
            &HostSettings::default(),
        );
        assert_eq!(auth["status"], json!("unknown"));
        assert!(
            auth["detail"]["value"]
                .as_str()
                .expect("detail")
                .contains("2.81.0")
        );
    }

    #[test]
    fn never_quotes_a_token_line_from_a_failed_probe() {
        let auth = parse_cli_auth(
            "",
            "  - Token: ghp_secret\n  X Failed to log in to github.com",
            Some(1),
            &HostSettings::default(),
        );
        assert_eq!(auth["status"], json!("unauthenticated"));
        let detail = auth["detail"]["value"].as_str().expect("detail");
        assert!(!detail.contains("ghp_secret"));
        assert_eq!(detail, "X Failed to log in to github.com");
    }

    #[test]
    fn classifies_a_github_answer_as_the_policy_does() {
        let answer = |status: u16, body: &str| Response {
            status,
            body: body.to_owned(),
        };
        assert_eq!(classify(&answer(200, "{}")), Outcome::Ok);
        assert_eq!(classify(&answer(401, "{}")), Outcome::Unauthorized);
        assert_eq!(classify(&answer(404, "{}")), Outcome::NotFound);
        assert_eq!(classify(&answer(429, "{}")), Outcome::RateLimited);
        assert_eq!(
            classify(&answer(403, r#"{"message":"API rate limit exceeded"}"#)),
            Outcome::RateLimited
        );
        assert_eq!(
            classify(&answer(403, r#"{"message":"Forbidden"}"#)),
            Outcome::Failed
        );
        assert_eq!(
            classify(&answer(200, r#"{"errors":[{"type":"NOT_FOUND"}]}"#)),
            Outcome::NotFound
        );
        assert_eq!(
            classify(&answer(200, r#"{"errors":[{"type":"RATE_LIMITED"}]}"#)),
            Outcome::RateLimited
        );
    }
}
