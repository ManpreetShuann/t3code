//! Signing the server in to a forge through the forge's own app.
//!
//! GitHub's device flow, as `GitHubAppSignIn` runs it: `signInStart` asks for a
//! device code and leaves a poller running, `signInWait` resolves when that
//! poller saves a session (and then says which account it belongs to), and
//! `signInCancel` ends it so a code approved afterwards signs nothing in.
//! Every other provider is a typed `unsupported` refusal, as the original's
//! `signInFor` makes it.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::hosts::{self, APP_NAME, GITHUB, now_millis};
use super::transport;
use super::{Decoded, Payload, github, invalid_payload};
use crate::services::{Dispatch, ServiceContext};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_INTERVAL: u64 = 5;
const MAX_INTERVAL: u64 = 60;
/// A device code lives 15 minutes, so a poller can never outlive this.
const MAX_POLLS: usize = 400;

struct Input {
    provider: String,
    host: String,
}

fn input(tag: &str, payload: &Value) -> Decoded<Input> {
    let fields = Payload::new(tag, payload)?;
    let provider = fields.trimmed("provider")?;
    if !super::is_kind(&provider) {
        return Err(fields.invalid("provider", "a lower-case provider kind"));
    }
    let host = fields.trimmed("host")?;
    if host.chars().count() > 253 {
        return Err(fields.invalid("host", "at most 253 characters"));
    }
    Ok(Input {
        provider,
        host: host.to_ascii_lowercase(),
    })
}

/// `SourceControlSignInError`.
fn failure(provider: &str, host: &str, reason: &str, detail: impl Into<String>) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "SourceControlSignInError",
        "provider": provider,
        "host": host,
        "reason": reason,
        "detail": detail.into(),
    }))
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Dispatch {
    let input = match input(tag, payload) {
        Err(message) => return invalid_payload(tag, message),
        Ok(input) => input,
    };
    if input.provider != GITHUB {
        return failure(
            &input.provider,
            &input.host,
            "unsupported",
            format!(
                "This server cannot sign in to {}. Use a token or the host's CLI.",
                input.provider
            ),
        );
    }
    match tag {
        "sourceControl.signInStart" => start(ctx, &input).await,
        "sourceControl.signInWait" => wait(ctx, &input).await,
        _ => cancel(&input),
    }
}

/// How a poller ended, read by every waiter on that host.
#[derive(Debug, Clone)]
enum Outcome {
    SignedIn,
    Refused {
        reason: &'static str,
        detail: String,
    },
}

struct Pending {
    outcome: watch::Sender<Option<Outcome>>,
    poller: JoinHandle<()>,
}

/// One sign-in per host at a time, for the life of the process, as the
/// original's `Ref<Map<host, PendingSignIn>>` is for the life of the server.
static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Ends whatever sign-in that host had, telling its waiters why.
fn take(host: &str, reason: &'static str, detail: &str) -> bool {
    let Some(previous) = PENDING
        .lock()
        .ok()
        .and_then(|mut pending| pending.remove(host))
    else {
        return false;
    };
    previous.outcome.send_replace(Some(Outcome::Refused {
        reason,
        detail: detail.to_owned(),
    }));
    previous.poller.abort();
    true
}

fn form(fields: &[(&str, &str)]) -> Vec<u8> {
    fields
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                super::repository::urlencode(key),
                super::repository::urlencode(value)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
        .into_bytes()
}

/// `postForm`: a form body, a JSON answer, and GitHub's refusals inside it.
async fn post_form(host: &str, path: &str, fields: &[(&str, &str)]) -> Option<Value> {
    let response = transport::http("POST", format!("https://{host}{path}"))
        .header("accept", "application/json")
        .header("user-agent", "t3code")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(fields))
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !response.ok() {
        return None;
    }
    response.json().filter(Value::is_object)
}

fn text(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn seconds(body: &Value, key: &str) -> Option<i64> {
    body.get(key).and_then(Value::as_i64)
}

/// `sessionFrom`: an answer that carried a token, dated from now.
fn session_from(now: i64, body: &Value, access_token: String) -> hosts::AppSession {
    hosts::AppSession {
        access_token,
        access_token_expires_at: seconds(body, "expires_in").map(|life| now + life * 1_000),
        refresh_token: text(body, "refresh_token"),
        refresh_token_expires_at: seconds(body, "refresh_token_expires_in")
            .map(|life| now + life * 1_000),
    }
}

async fn start(ctx: &ServiceContext, input: &Input) -> Dispatch {
    let host = input.host.as_str();
    let Some(client_id) = hosts::github_app_client_id() else {
        return failure(
            GITHUB,
            host,
            "unsupported",
            format!("This server is not set up to sign in with {APP_NAME}."),
        );
    };
    if !hosts::is_app_host(host) {
        return failure(
            GITHUB,
            host,
            "unsupported",
            format!(
                "{APP_NAME} only signs in to {}. Use a token or the GitHub CLI for {host}.",
                hosts::APP_HOSTS.join(", ")
            ),
        );
    }
    let Some(code) = post_form(host, "/login/device/code", &[("client_id", &client_id)]).await
    else {
        return failure(
            GITHUB,
            host,
            "failed",
            "The server could not reach GitHub to start the sign-in.",
        );
    };
    let device_code = text(&code, "device_code");
    let user_code = text(&code, "user_code");
    let verification_uri = text(&code, "verification_uri");
    let life = seconds(&code, "expires_in");
    let (Some(device_code), Some(user_code), Some(verification_uri), Some(life)) =
        (device_code, user_code, verification_uri, life)
    else {
        let detail = text(&code, "error_description").unwrap_or_else(|| {
            format!(
                "GitHub would not start the sign-in ({}).",
                text(&code, "error").unwrap_or_else(|| "no reason given".into())
            )
        });
        return failure(GITHUB, host, "failed", detail);
    };
    let expires_at = now_millis() + life * 1_000;
    let interval = seconds(&code, "interval")
        .filter(|interval| *interval > 0)
        .map(|interval| interval as u64)
        .unwrap_or(DEFAULT_INTERVAL)
        .min(MAX_INTERVAL);

    let outcome: watch::Sender<Option<Outcome>> = watch::Sender::new(None);
    let sender = outcome.clone();
    let state_dir = ctx.state_dir.clone();
    let owned_host = host.to_owned();
    let poller = tokio::spawn(async move {
        let ended = poll(
            &state_dir,
            &owned_host,
            &client_id,
            &device_code,
            expires_at,
            interval,
        )
        .await;
        sender.send_replace(Some(ended));
        // A finished sign-in is no longer pending, but its outcome stays readable.
        if let Ok(mut pending) = PENDING.lock()
            && pending
                .get(&owned_host)
                .is_some_and(|current| current.outcome.same_channel(&sender))
        {
            pending.remove(&owned_host);
        }
    });
    // A newer sign-in replaces whatever was pending, as the original does.
    take(host, "failed", "A newer sign-in replaced this one.");
    if let Ok(mut pending) = PENDING.lock() {
        pending.insert(host.to_owned(), Pending { outcome, poller });
    }
    Dispatch::Success(json!({
        "userCode": user_code,
        "verificationUri": verification_uri,
        "expiresAt": expires_at,
    }))
}

/// The token grant, polled until GitHub answers one way or the other.
async fn poll(
    state_dir: &std::path::Path,
    host: &str,
    client_id: &str,
    device_code: &str,
    expires_at: i64,
    initial_interval: u64,
) -> Outcome {
    let mut interval = initial_interval;
    for _ in 0..MAX_POLLS {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        if now_millis() >= expires_at {
            return Outcome::Refused {
                reason: "expired",
                detail: "The sign-in code expired. Start again.".to_owned(),
            };
        }
        let Some(answer) = post_form(
            host,
            "/login/oauth/access_token",
            &[
                ("client_id", client_id),
                ("device_code", device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ],
        )
        .await
        else {
            // A dropped poll is retried; the code stays valid until it expires.
            continue;
        };
        if let Some(access_token) = text(&answer, "access_token") {
            let session = session_from(now_millis(), &answer, access_token);
            return match hosts::write_app_session(state_dir, host, Some(&session)) {
                Ok(()) => Outcome::SignedIn,
                Err(_) => Outcome::Refused {
                    reason: "failed",
                    detail: "The server could not save the sign-in.".to_owned(),
                },
            };
        }
        match text(&answer, "error").as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval = seconds(&answer, "interval")
                    .filter(|interval| *interval > 0)
                    .map(|interval| interval as u64)
                    .unwrap_or(interval + 5)
                    .min(MAX_INTERVAL);
                continue;
            }
            Some("expired_token") => {
                return Outcome::Refused {
                    reason: "expired",
                    detail: "The sign-in code expired. Start again.".to_owned(),
                };
            }
            Some("access_denied") => {
                return Outcome::Refused {
                    reason: "denied",
                    detail: "The sign-in was cancelled on GitHub.".to_owned(),
                };
            }
            other => {
                let detail = text(&answer, "error_description").unwrap_or_else(|| {
                    format!(
                        "GitHub refused the sign-in ({}).",
                        other.unwrap_or("no reason given")
                    )
                });
                return Outcome::Refused {
                    reason: "failed",
                    detail,
                };
            }
        }
    }
    Outcome::Refused {
        reason: "expired",
        detail: "The sign-in code expired. Start again.".to_owned(),
    }
}

async fn wait(ctx: &ServiceContext, input: &Input) -> Dispatch {
    let host = input.host.as_str();
    let watcher = PENDING
        .lock()
        .ok()
        .and_then(|pending| pending.get(host).map(|current| current.outcome.subscribe()));
    let Some(mut watcher) = watcher else {
        return failure(
            GITHUB,
            host,
            "not-started",
            "No sign-in is in progress. Start again.",
        );
    };
    let outcome = loop {
        if let Some(outcome) = watcher.borrow_and_update().clone() {
            break outcome;
        }
        if watcher.changed().await.is_err() {
            // The poller is gone without an outcome: nothing is in progress.
            return failure(
                GITHUB,
                host,
                "not-started",
                "No sign-in is in progress. Start again.",
            );
        }
    };
    match outcome {
        Outcome::Refused { reason, detail } => failure(GITHUB, host, reason, detail),
        Outcome::SignedIn => {
            let token =
                hosts::app_session(&ctx.state_dir, host).map(|session| session.access_token);
            let account = match token {
                Some(token) => github::app_viewer(host, &token).await,
                None => None,
            };
            match account {
                Some(account) => Dispatch::Success(json!({ "account": account })),
                None => failure(
                    GITHUB,
                    host,
                    "failed",
                    "Signed in, but GitHub would not say which account it belongs to.",
                ),
            }
        }
    }
}

fn cancel(input: &Input) -> Dispatch {
    take(&input.host, "cancelled", "The sign-in was cancelled.");
    Dispatch::Success(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_a_form_body() {
        assert_eq!(
            String::from_utf8(form(&[
                ("client_id", "Iv1.abc"),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ]))
            .unwrap(),
            "client_id=Iv1.abc&grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code"
        );
    }

    #[test]
    fn dates_a_session_from_the_answer() {
        let body = json!({
            "access_token": "gho_x",
            "expires_in": 28_800,
            "refresh_token": "ghr_x",
            "refresh_token_expires_in": 15_897_600,
        });
        let session = session_from(1_000, &body, "gho_x".into());
        assert_eq!(session.access_token_expires_at, Some(28_801_000));
        assert_eq!(session.refresh_token.as_deref(), Some("ghr_x"));
        assert_eq!(session.refresh_token_expires_at, Some(15_897_601_000));
        let no_expiry = session_from(1_000, &json!({ "access_token": "gho_y" }), "gho_y".into());
        assert_eq!(no_expiry.access_token_expires_at, None);
        assert_eq!(no_expiry.refresh_token, None);
    }

    #[tokio::test]
    async fn waiting_without_a_sign_in_is_not_started() {
        let input = Input {
            provider: GITHUB.to_owned(),
            host: "signin-tests.invalid".to_owned(),
        };
        let ctx = ServiceContext {
            state_dir: std::env::temp_dir(),
            workspace_root: std::env::temp_dir(),
            granted_scopes: Vec::new(),
        };
        let Dispatch::Failure(error) = wait(&ctx, &input).await else {
            panic!("expected a refusal");
        };
        assert_eq!(error["reason"], json!("not-started"));
        // Cancelling nothing is still void, as the original's `cancel` is.
        assert!(matches!(cancel(&input), Dispatch::Success(Value::Null)));
    }
}
