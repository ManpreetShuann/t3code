//! Talking to a peer: which addresses may receive a credential, the
//! descriptor probe behind every reachability check, the MCP OAuth sign-in a
//! link is made with, and the two calls a link makes afterwards.

use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::clock;
use super::decode::CreateInput;
use super::host;
use super::http::{self, Failure, Request, RequestBody};

/// The redirect registered for a link. Nothing ever listens there: the code
/// comes back in the response.
const LINK_REDIRECT_URI: &str = "http://127.0.0.1/t3code-peer-link";
const PEER_LINK_SOFTWARE_ID: &str = "t3code-peer-link";
const DESCRIPTOR_ROUTE: &str = "/.well-known/t3/environment";
const CLIENT_PAIRING_ROUTE: &str = "/api/peer-link/client-pairing";

pub const THREAD_STREAM_ROUTE: &str = "/api/links/thread/stream";
pub const THREAD_HISTORY_ROUTE: &str = "/api/links/thread/history";
pub const THREAD_ITEM_ROUTE: &str = "/api/links/thread/item";

/// How long a listing waits on a link's addresses; a real call still gives a
/// waking peer [`probe_timeout`].
pub const LIST_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// How long a peer's descriptor or MCP handshake may take before a route
/// counts as unreachable. A tailnet or relayed route to a machine that is
/// waking up takes longer.
pub fn probe_timeout(origin: &str) -> Duration {
    match url::Url::parse(origin) {
        Ok(parsed) if host::is_local_loopback(parsed.host_str().unwrap_or_default()) => {
            Duration::from_secs(3)
        }
        _ => Duration::from_secs(10),
    }
}

/// A `PeerLinkError` before it reaches the wire, so a batch of addresses can
/// be summed up into one.
#[derive(Debug, Clone)]
pub struct LinkFailure {
    pub reason: &'static str,
    pub message: String,
    /// The environment that answered at the address of the one the user
    /// picked, when one did.
    pub answered_as: Option<String>,
}

impl LinkFailure {
    pub fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
            answered_as: None,
        }
    }

    pub fn unreachable(message: impl Into<String>) -> Self {
        Self::new("unreachable", message)
    }

    pub fn to_wire(&self) -> Value {
        super::links::peer_link_error(self.reason, &self.message, self.answered_as.as_deref())
    }
}

/// What a peer said it can do when it answered.
#[derive(Debug, Clone)]
pub struct Descriptor {
    pub environment_id: String,
    pub label: String,
    pub mcp_mode_limit_header: bool,
    pub link_fence: bool,
    pub link_thread_stream: bool,
    pub link_client_pairing: bool,
    pub link_pairing_for_link: bool,
}

impl Descriptor {
    /// Whether a peer holds a linked agent to its limits and keeps its work
    /// within its link.
    pub fn link_limits_hold(&self) -> bool {
        self.mcp_mode_limit_header && self.link_fence
    }

    fn parse(body: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(body).ok()?;
        let flag = |name: &str| {
            value
                .get("capabilities")
                .and_then(|capabilities| capabilities.get(name))
                .and_then(Value::as_bool)
                == Some(true)
        };
        let text = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        Some(Self {
            environment_id: text("environmentId")?,
            label: text("label")?,
            mcp_mode_limit_header: flag("mcpModeLimitHeader"),
            link_fence: flag("linkFence"),
            link_thread_stream: flag("linkThreadStream"),
            link_client_pairing: flag("linkClientPairing"),
            link_pairing_for_link: flag("linkPairingForLink"),
        })
    }
}

/// The base URL a peer is reached at, normalised to its origin. The pairing
/// code and then the link's token travel to it, so plain http is accepted
/// only where the network already encrypts: this machine, or a Tailscale
/// address.
pub fn origin_of(url: &str) -> Result<String, LinkFailure> {
    let Ok(parsed) = url::Url::parse(url) else {
        return Err(LinkFailure::unreachable(
            // Never the address as given: it may hold a username, password or query.
            "That address is not an http or https address.",
        ));
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(LinkFailure::unreachable(
            "That address is not an http or https address.",
        ));
    }
    let hostname = parsed.host_str().unwrap_or_default();
    let origin = parsed.origin().ascii_serialization();
    if parsed.scheme() == "http"
        && !host::is_local_loopback(hostname)
        && !host::is_tailnet(hostname)
    {
        return Err(LinkFailure::unreachable(format!(
            "{origin} is plain http, which would send the link's credentials unencrypted. Use its https address, or its Tailscale address."
        )));
    }
    Ok(origin)
}

/// Why `origin` did not answer as T3 Code, short enough for a toast. Never
/// echoes a body.
fn probe_failure(origin: &str, failure: &Failure, timeout: Duration) -> LinkFailure {
    match failure {
        Failure::Certificate(code) => LinkFailure::unreachable(format!(
            "{origin} presented a certificate this machine rejected ({code})."
        )),
        Failure::TimedOut => LinkFailure::unreachable(format!(
            "{origin} did not answer within {} seconds.",
            timeout.as_secs()
        )),
        Failure::Transport(Some(code)) => {
            LinkFailure::unreachable(format!("{origin} did not answer ({code})."))
        }
        Failure::Transport(None) => LinkFailure::unreachable(format!("{origin} did not answer.")),
    }
}

fn not_a_t3_environment(origin: &str) -> LinkFailure {
    LinkFailure::new(
        "not_a_t3_environment",
        format!("{origin} answered, but not as a T3 Code environment this version understands."),
    )
}

/// The environment answering at `origin`, or why nothing there answers as T3
/// Code. A brief network drop must not list a live peer as down, so one retry
/// follows a transport failure.
pub async fn probe(origin: &str, timeout: Duration) -> Result<Descriptor, LinkFailure> {
    let deadline = tokio::time::Instant::now() + timeout;
    let url = format!("{origin}{DESCRIPTOR_ROUTE}");
    let mut attempt = 0;
    loop {
        attempt += 1;
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return Err(probe_failure(origin, &Failure::TimedOut, timeout));
        }
        match http::send(Request::get(&url, left)).await {
            Ok(response) if response.status == 200 => {
                return Descriptor::parse(&response.body)
                    .ok_or_else(|| not_a_t3_environment(origin));
            }
            // An answer that is not the descriptor is not a retry's business.
            Ok(_) => return Err(not_a_t3_environment(origin)),
            Err(failure) => {
                let certificate = matches!(failure, Failure::Certificate(_));
                if attempt > 1 || certificate {
                    return Err(probe_failure(origin, &failure, timeout));
                }
                tokio::time::sleep_until(
                    (tokio::time::Instant::now() + Duration::from_secs(1)).min(deadline),
                )
                .await;
            }
        }
    }
}

/// Whether `url` answers as `environment_id`, counting any failure as no.
pub async fn answers_as(url: &str, environment_id: &str) -> Option<(String, Descriptor)> {
    let origin = origin_of(url).ok()?;
    let timeout = probe_timeout(&origin);
    let descriptor = probe(&origin, timeout).await.ok()?;
    (descriptor.environment_id == environment_id).then_some((origin, descriptor))
}

/// The peer the user picked, reached only through addresses that answer as it.
pub struct Answering {
    pub primary: String,
    pub peer: Descriptor,
    /// Each address kept once, even when two spellings share an origin.
    pub origins: Vec<String>,
}

/// `answeringAs`: the addresses that answer as `environment_id`, in the order
/// given. Addresses this environment would not send credentials to are
/// skipped; when none answers as it, the failure says why for each.
pub async fn answering_as(
    urls: &[String],
    environment_id: &str,
    name: &str,
    is_own_loopback: fn(&str) -> bool,
) -> Result<Answering, LinkFailure> {
    // The original races every address at once and keeps the results in the
    // order given, so a silent address never delays one that answers.
    let probes: Vec<_> = urls
        .iter()
        .map(|url| {
            let url = url.clone();
            let environment_id = environment_id.to_owned();
            let name = name.to_owned();
            tokio::spawn(
                async move { check_one(&url, &environment_id, &name, is_own_loopback).await },
            )
        })
        .collect();
    let mut checked = Vec::new();
    for probe in probes {
        checked.push(probe.await.unwrap_or_else(|_| {
            Err(LinkFailure::unreachable(format!(
                "This environment could not check an address for {name}."
            )))
        }));
    }
    let matching: Vec<&(String, Descriptor)> = checked
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .collect();
    let Some((primary, peer)) = matching.first() else {
        let failures: Vec<&LinkFailure> = checked
            .iter()
            .filter_map(|result| result.as_ref().err())
            .collect();
        let answered_as = failures
            .iter()
            .find_map(|failure| failure.answered_as.clone());
        let joined = failures
            .iter()
            .map(|failure| failure.message.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        return Err(LinkFailure {
            reason: "unreachable",
            message: format!("This environment could not reach {name}: {joined}"),
            answered_as,
        });
    };
    let mut origins: Vec<String> = Vec::new();
    for (origin, _) in &matching {
        if !origins.contains(origin) {
            origins.push(origin.clone());
        }
    }
    Ok(Answering {
        primary: primary.clone(),
        peer: peer.clone(),
        origins,
    })
}

async fn check_one(
    url: &str,
    environment_id: &str,
    name: &str,
    is_own_loopback: fn(&str) -> bool,
) -> Result<(String, Descriptor), LinkFailure> {
    let origin = origin_of(url)?;
    let hostname = url::Url::parse(&origin)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_owned))
        .unwrap_or_default();
    // Loopback is this machine, where anything may answer as the one picked.
    if is_own_loopback(&hostname) {
        return Err(LinkFailure::unreachable(format!(
            "{origin} is this machine, not {name}."
        )));
    }
    let descriptor = probe(&origin, probe_timeout(&origin)).await?;
    if descriptor.environment_id != environment_id {
        return Err(LinkFailure {
            reason: "unreachable",
            message: format!(
                "{origin} answered as another environment, {}.",
                descriptor.label
            ),
            answered_as: Some(descriptor.label.clone()),
        });
    }
    Ok((origin, descriptor))
}

/// `answeringAt`: the peer at the first address, with every address checked
/// for credentials first.
pub async fn answering_at(urls: &[String]) -> Result<Answering, LinkFailure> {
    let mut origins = Vec::new();
    for url in urls {
        origins.push(origin_of(url)?);
    }
    let primary = origins
        .first()
        .cloned()
        .ok_or_else(|| LinkFailure::unreachable("That address is not an http or https address."))?;
    let peer = probe(&primary, probe_timeout(&primary)).await?;
    Ok(Answering {
        primary,
        peer,
        origins,
    })
}

/// What the peer issued for a link: its session token and how long it lasts.
pub struct Issued {
    pub access_token: String,
    pub expires_in: i64,
}

fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn random_bytes(length: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; length];
    getrandom::fill(&mut bytes).expect("the system random source");
    bytes
}

/// A fresh name for one link's token; the record points at it.
pub fn new_secret_name() -> String {
    format!("peer-link-{}", hex::encode(random_bytes(16)))
}

/// The error body an MCP OAuth endpoint answers a refusal with, which is the
/// peer's own refusal rather than a transport or decoding failure.
fn endpoint_refusal(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    // `AuthMcpRegistrationError` and `AuthMcpTokenError` carry their message
    // in `error_description`; `AuthMcpApprovalError` is tagged and carries it
    // in `message`.
    value
        .get("error_description")
        .or_else(|| value.get("message"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn incompatible_shape(origin: &str) -> LinkFailure {
    LinkFailure::new(
        "incompatible",
        format!(
            "{origin} answered in a shape this version does not understand. Update both environments."
        ),
    )
}

fn stopped_answering(origin: &str) -> LinkFailure {
    LinkFailure::unreachable(format!("{origin} stopped answering while linking."))
}

/// Signs in to the peer's `/mcp` with a pairing code: register, decide,
/// exchange. Only the peer's own refusals are rejections; a dropped
/// connection or an answer this version cannot read is classified apart.
pub async fn sign_in(
    origin: &str,
    input: &CreateInput,
    client_name: &str,
) -> Result<Issued, LinkFailure> {
    let timeout = probe_timeout(origin);
    let registered = http::send(Request::post(
        &format!("{origin}/oauth/mcp/register"),
        RequestBody::Json(
            json!({
                "client_name": client_name,
                "redirect_uris": [LINK_REDIRECT_URI],
                "software_id": PEER_LINK_SOFTWARE_ID,
            })
            .to_string(),
        ),
        timeout,
    ))
    .await
    .map_err(|_| stopped_answering(origin))?;
    if registered.status >= 400 {
        return Err(match endpoint_refusal(&registered.body) {
            Some(message) => LinkFailure::new(
                "pairing_rejected",
                format!("The peer refused to register this environment: {message}"),
            ),
            None => incompatible_shape(origin),
        });
    }
    let client_id = serde_json::from_str::<Value>(&registered.body)
        .ok()
        .and_then(|value| {
            value
                .get("client_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .ok_or_else(|| incompatible_shape(origin))?;
    let verifier = base64url(&random_bytes(32));
    let challenge = base64url(&Sha256::digest(verifier.as_bytes()));
    let state = base64url(&random_bytes(16));
    let resource = format!("{origin}/mcp");
    let decided = http::send(Request::post(
        &format!("{origin}/oauth/mcp/decision"),
        RequestBody::Json(
            json!({
                "authorization": {
                    "response_type": "code",
                    "client_id": client_id,
                    "redirect_uri": LINK_REDIRECT_URI,
                    "code_challenge": challenge,
                    "code_challenge_method": "S256",
                    "state": state,
                    "resource": resource,
                },
                "decision": {
                    "_tag": "pairing-code",
                    "access": input.access,
                    "code": input.pairing_code,
                },
            })
            .to_string(),
        ),
        timeout,
    ))
    .await
    .map_err(|_| stopped_answering(origin))?;
    if decided.status >= 400 {
        return Err(match endpoint_refusal(&decided.body) {
            Some(message) => LinkFailure::new("pairing_rejected", message),
            None => incompatible_shape(origin),
        });
    }
    let redirect_to = serde_json::from_str::<Value>(&decided.body)
        .ok()
        .and_then(|value| {
            value
                .get("redirectTo")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .ok_or_else(|| incompatible_shape(origin))?;
    let Ok(redirect) = url::Url::parse(&redirect_to) else {
        return Err(LinkFailure::new(
            "incompatible",
            format!(
                "{origin} answered the sign-in with an address this version cannot read. Update both environments."
            ),
        ));
    };
    let parameter = |name: &str| {
        redirect
            .query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    let code = parameter("code");
    if code.is_none() || parameter("state").as_deref() != Some(state.as_str()) {
        return Err(LinkFailure::new(
            "pairing_rejected",
            parameter("error_description").unwrap_or_else(|| {
                "The peer did not approve the link. Check the pairing code and try again.".into()
            }),
        ));
    }
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code.as_deref().unwrap_or_default()),
        ("redirect_uri", LINK_REDIRECT_URI),
        ("client_id", client_id.as_str()),
        ("code_verifier", verifier.as_str()),
        ("resource", resource.as_str()),
    ]
    .iter()
    .map(|(name, value)| format!("{name}={}", http::encode_component(value)))
    .collect::<Vec<_>>()
    .join("&");
    let issued = http::send(Request::post(
        &format!("{origin}/oauth/mcp/token"),
        RequestBody::Form(form),
        timeout,
    ))
    .await
    .map_err(|_| stopped_answering(origin))?;
    if issued.status >= 400 {
        return Err(match endpoint_refusal(&issued.body) {
            Some(message) => LinkFailure::new(
                "pairing_rejected",
                format!("The peer refused the sign-in: {message}"),
            ),
            None => incompatible_shape(origin),
        });
    }
    let token = serde_json::from_str::<Value>(&issued.body).ok();
    let access_token = token
        .as_ref()
        .and_then(|value| {
            value
                .get("access_token")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .ok_or_else(|| incompatible_shape(origin))?;
    let expires_in = token
        .as_ref()
        .and_then(|value| value.get("expires_in").and_then(Value::as_i64))
        .ok_or_else(|| incompatible_shape(origin))?;
    Ok(Issued {
        access_token,
        expires_in,
    })
}

/// Best effort: a peer that is gone or too old to revoke lets its session
/// expire instead.
pub async fn revoke(origin: &str, token: &str) -> bool {
    let form = format!("token={}", http::encode_component(token));
    http::send(Request::post(
        &format!("{origin}/oauth/mcp/revoke"),
        RequestBody::Form(form),
        probe_timeout(origin),
    ))
    .await
    .is_ok_and(|response| response.status < 400)
}

/// A one-time pairing credential the peer mints for a client of this
/// environment, or nothing when it refuses or cannot be read.
pub struct Credential {
    pub credential: String,
    pub expires_at: String,
}

/// Why asking the peer for a pairing credential did not produce one.
pub enum PairingRefusal {
    /// This environment could not reach the linked one; the client still might.
    Unreachable,
    /// The linked environment refused.
    Refused,
}

pub async fn client_pairing(
    origin: &str,
    token: &str,
    request: &Value,
) -> Result<Credential, PairingRefusal> {
    let response = http::send(
        Request::post(
            &format!("{origin}{CLIENT_PAIRING_ROUTE}"),
            RequestBody::Json(request.to_string()),
            probe_timeout(origin),
        )
        .bearer(token),
    )
    .await
    .map_err(|_| PairingRefusal::Unreachable)?;
    if response.status != 200 {
        return Err(PairingRefusal::Refused);
    }
    // No cause is logged or returned: a response this version cannot read may
    // hold the credential.
    let value: Value = serde_json::from_str(&response.body).map_err(|_| PairingRefusal::Refused)?;
    let credential = value
        .get("credential")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|credential| !credential.is_empty())
        .ok_or(PairingRefusal::Refused)?
        .to_owned();
    let expires_at = value
        .get("expiresAt")
        .and_then(Value::as_str)
        .and_then(clock::parse)
        .map(clock::format)
        .ok_or(PairingRefusal::Refused)?;
    Ok(Credential {
        credential,
        expires_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_http_is_accepted_only_where_the_network_encrypts() {
        assert_eq!(
            origin_of("http://127.0.0.1:4000/mcp").expect("loopback is accepted"),
            "http://127.0.0.1:4000"
        );
        assert_eq!(
            origin_of("http://box.tail1.ts.net/").expect("a tailnet is accepted"),
            "http://box.tail1.ts.net"
        );
        assert_eq!(
            origin_of("https://peer.example.com:8443/x?y=1").expect("https is accepted"),
            "https://peer.example.com:8443"
        );
        let refused = origin_of("http://peer.example.com").expect_err("plain http is refused");
        assert_eq!(refused.reason, "unreachable");
        assert!(
            refused.message.contains("plain http"),
            "{}",
            refused.message
        );
        for address in ["ftp://peer.example.com", "not an address", "/relative"] {
            let refused = origin_of(address).expect_err("only http and https are addresses");
            assert!(
                refused.message.contains("not an http or https address"),
                "{address}: {}",
                refused.message
            );
        }
    }

    #[test]
    fn a_probe_waits_longer_off_this_machine() {
        assert_eq!(probe_timeout("http://127.0.0.1:1"), Duration::from_secs(3));
        assert_eq!(
            probe_timeout("https://peer.ts.net"),
            Duration::from_secs(10)
        );
    }

    #[test]
    fn link_limits_need_both_capabilities() {
        let descriptor = |limit: bool, fence: bool| Descriptor {
            environment_id: "env:1".into(),
            label: "Attic".into(),
            mcp_mode_limit_header: limit,
            link_fence: fence,
            link_thread_stream: false,
            link_client_pairing: false,
            link_pairing_for_link: false,
        };
        assert!(descriptor(true, true).link_limits_hold());
        assert!(!descriptor(true, false).link_limits_hold());
        assert!(!descriptor(false, true).link_limits_hold());
    }

    #[test]
    fn a_descriptor_needs_an_id_and_a_label() {
        let parsed = Descriptor::parse(
            r#"{"environmentId":"env:1","label":"Attic","capabilities":{"linkFence":true}}"#,
        )
        .expect("the descriptor parses");
        assert_eq!(parsed.environment_id, "env:1");
        assert!(parsed.link_fence);
        assert!(!parsed.mcp_mode_limit_header);
        assert!(Descriptor::parse(r#"{"label":"Attic","capabilities":{}}"#).is_none());
        assert!(Descriptor::parse("not json").is_none());
    }
}
