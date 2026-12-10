//! Turn "a server address and maybe a pairing link" into a signed-in `Client`.
//!
//! The order matches what a returning user expects: a pairing code the user
//! just supplied wins, otherwise the bearer saved for that server is reused,
//! and a saved bearer the server no longer accepts (revoked, expired, or the
//! server's state was reset) is forgotten so the next step is a new pairing,
//! never a silent retry loop.

use crate::rpc::{Client, Endpoint, RpcError, exchange_pairing};

use super::config::{ConfigStore, StoredSession};

pub(crate) const DEVICE_LABEL: &str = "T3 Code native desktop";

/// What was typed into the pairing prompt: a full `pairingUrl`, or just its code.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PairingLink {
    pub(crate) server_url: Option<String>,
    pub(crate) code: String,
}

/// `http://host:3773/pair#token=CODE`, or `CODE` alone.
pub(crate) fn parse_pairing_link(input: &str) -> Option<PairingLink> {
    let input = input.trim();
    if input.is_empty() || input.len() > 1024 || input.chars().any(char::is_whitespace) {
        return None;
    }
    let (server_url, code) = match input.split_once("/pair#token=") {
        Some((origin, code)) => (Some(origin.to_owned()), code),
        None if input.contains(['/', '#', '?', '=']) => return None,
        None => (None, input),
    };
    if code.is_empty() {
        return None;
    }
    Some(PairingLink {
        server_url,
        code: code.to_owned(),
    })
}

#[derive(Debug)]
pub(crate) enum ConnectError {
    /// There is no usable pairing for this server. The reason is for display.
    NeedsPairing(String),
    /// The server could not be reached, or answered something unusable.
    Unreachable(String),
}

impl ConnectError {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::NeedsPairing(reason) | Self::Unreachable(reason) => reason,
        }
    }
}

pub(crate) struct Connected {
    pub(crate) client: Client,
    pub(crate) endpoint: Endpoint,
    /// True when this call spent a pairing code, false when it reused a saved session.
    pub(crate) paired_now: bool,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

pub(crate) fn connect(
    store: &ConfigStore,
    endpoint: &Endpoint,
    pairing_code: Option<&str>,
    label: &str,
) -> Result<Connected, ConnectError> {
    let origin = endpoint.origin();
    let mut refused = None;
    if let Some(code) = pairing_code {
        match exchange_pairing(endpoint, code, label) {
            Ok(paired) => {
                store
                    .save(
                        origin,
                        StoredSession {
                            bearer: paired.access_token.clone(),
                            label: label.to_owned(),
                            expires_in_seconds: paired.expires_in_seconds,
                            paired_at_ms: now_ms(),
                        },
                    )
                    .map_err(|error| {
                        ConnectError::Unreachable(format!(
                            "Paired, but the session could not be saved in {}: {error}",
                            store.directory().display()
                        ))
                    })?;
                return open(endpoint, &paired.access_token, true, store);
            }
            // A spent or wrong code falls back to the saved session when there is one.
            Err(RpcError::Unauthorized(reason)) => refused = Some(reason),
            Err(error) => return Err(ConnectError::Unreachable(error.message())),
        }
    }
    match store.load(origin) {
        Some(saved) => open(endpoint, &saved.bearer, false, store),
        None => Err(ConnectError::NeedsPairing(match refused {
            Some(reason) => format!("The server refused the pairing code ({reason})."),
            None => "This server needs a pairing link.".to_owned(),
        })),
    }
}

fn open(
    endpoint: &Endpoint,
    bearer: &str,
    paired_now: bool,
    store: &ConfigStore,
) -> Result<Connected, ConnectError> {
    match Client::connect_bearer(endpoint, bearer) {
        Ok(client) => Ok(Connected {
            client,
            endpoint: endpoint.clone(),
            paired_now,
        }),
        Err(RpcError::Unauthorized(reason)) => {
            let _ = store.clear(endpoint.origin());
            Err(ConnectError::NeedsPairing(format!(
                "The saved pairing is no longer valid ({reason}). Pair again."
            )))
        }
        Err(error) => Err(ConnectError::Unreachable(error.message())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pairing_link_or_a_bare_code_is_accepted_and_nothing_else() {
        assert_eq!(
            parse_pairing_link(" http://127.0.0.1:3773/pair#token=ABC123 "),
            Some(PairingLink {
                server_url: Some("http://127.0.0.1:3773".into()),
                code: "ABC123".into()
            })
        );
        assert_eq!(
            parse_pairing_link("ABC123"),
            Some(PairingLink {
                server_url: None,
                code: "ABC123".into()
            })
        );
        for refused in [
            "",
            "   ",
            "http://127.0.0.1:3773/pair#token=",
            "http://127.0.0.1:3773/other",
            "two words",
            "a=b",
        ] {
            assert_eq!(parse_pairing_link(refused), None, "{refused:?}");
        }
    }
}
