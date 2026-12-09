//! Route-core adapter for the separately enabled generated pairing fixture.
//! This module mounts no routes, sees no owner cookie and cannot mutate the
//! global BrowserAuth owner/session/ticket state.

use serde::Deserialize;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::{
    local_paired_session_sqlite::{PairedFixtureStore, PairedReadSession},
    local_pairing_sqlite::{LocalPairingOwner, PairingError},
    local_pairing_wire::{
        self as wire, PairingIssueResponse, PairingLinkLookup, PairingOperation,
        PairingRevokeResponse, PairingScope, PairingWireError,
    },
};

const READ: &str = "orchestration:read";
const ISSUE: &str = "/api/auth/pairing-token";
const REVOKE: &str = "/api/auth/pairing-links/revoke";
const REDEEM: &str = "/api/auth/browser-session";

/// Caller has already checked explicit fixture, unique exact local Host/Origin,
/// no forwarded credentials, and a single exact authenticated owner cookie
/// (not a paired cookie). Owner grants and policy come from trusted auth state.
pub(super) struct OwnerProof<'a>(&'a LocalPairingOwner<'a>);

impl<'a> OwnerProof<'a> {
    pub(super) fn after_exact_owner_check(owner: &'a LocalPairingOwner<'a>) -> Option<Self> {
        (owner.policy_permits_local_pairing
            && owner.scopes.contains(&"access:write")
            && owner.scopes.contains(&READ))
        .then_some(Self(owner))
    }
}

/// Caller has already checked explicit fixture, unique exact local Host/Origin,
/// no authentication/DPoP, both fixture cookies absent (including invalid or
/// duplicate names), and the owner epoch is known live. Never create one on
/// ordinary bootstrap or if any owner session was presented by this client.
pub(super) struct GuestProof<'a> {
    paired_name: &'a str,
}

impl<'a> GuestProof<'a> {
    pub(super) fn after_exact_guest_check(
        policy_permits_local_pairing: bool,
        paired_cookie_name: &'a str,
        owner_cookie_name: &str,
    ) -> Option<Self> {
        (policy_permits_local_pairing
            && paired_cookie_name.starts_with("t3_native_pair_")
            && paired_cookie_name != owner_cookie_name
            && paired_cookie_name.len() <= 128
            && paired_cookie_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .then_some(Self {
            paired_name: paired_cookie_name,
        })
    }
}

/// No Debug/Clone: body/header may contain a single-use credential.
/// Axum adapter must set Cache-Control: no-store on every response and mark
/// Set-Cookie sensitive before attaching it, never log contents.
pub(super) struct Reply {
    pub(super) status: u16,
    pub(super) body: Value,
    pub(super) set_cookie: Option<String>,
}

impl Reply {
    fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            body,
            set_cookie: None,
        }
    }

    fn malformed() -> Self {
        Self::json(
            400,
            json!({"_tag":"EnvironmentRequestInvalidError","code":"invalid_request",
            "reason":"invalid_json","traceId":Uuid::new_v4().to_string()}),
        )
    }

    fn forbidden(message: &'static str) -> Self {
        Self::json(
            403,
            json!({"_tag":"EnvironmentHttpForbiddenError","message":message}),
        )
    }

    fn unavailable() -> Self {
        Self::json(
            503,
            json!({"_tag":"EnvironmentInternalError","code":"internal_error",
            "reason":"generated_pairing_unavailable","traceId":Uuid::new_v4().to_string()}),
        )
    }

    fn from_wire(error: PairingWireError, operation: PairingOperation) -> Self {
        let trace = Uuid::new_v4().to_string();
        error
            .response(operation, &trace)
            .map_or_else(Self::malformed, |(status, body)| Self::json(status, body))
    }

    fn unauthenticated() -> Self {
        Self::json(
            401,
            json!({"_tag":"EnvironmentAuthInvalidError","code":"auth_invalid",
            "reason":"invalid_credential","traceId":Uuid::new_v4().to_string()}),
        )
    }
}

/// Caller rejects non-POST/absolute URI/query, wrong authority, missing proof
/// and wrong Content-Type before reading a body limited to wire::MAX_BODY.
pub(super) fn owner_post(
    path: &str,
    body: &[u8],
    proof: OwnerProof<'_>,
    store: &mut PairedFixtureStore<'_>,
    now: i64,
) -> Option<Reply> {
    let operation = match path {
        ISSUE => PairingOperation::Issue,
        REVOKE => PairingOperation::Revoke,
        _ => return None,
    };
    let success = match operation {
        PairingOperation::Issue => {
            let scope = match wire::decode_issue(body) {
                Ok(PairingScope::Read) => PairingScope::Read,
                Ok(PairingScope::ReadOperate) => {
                    return Some(Reply::forbidden(
                        "This generated fixture pairs read-only browsers.",
                    ));
                }
                Err(error) => return Some(Reply::from_wire(error, operation)),
            };
            if scope.scopes() != [READ] {
                return Some(Reply::forbidden(
                    "This generated fixture pairs read-only browsers.",
                ));
            }
            match store.issue_read_link(proof.0, now) {
                Ok(result) => PairingIssueResponse::try_from(result).and_then(|wire| {
                    serde_json::to_value(wire).map_err(|_| PairingWireError::Unavailable)
                }),
                Err(PairingError::Refused) => {
                    return Some(Reply::forbidden("This pairing request is not allowed."));
                }
                Err(PairingError::Unavailable) => Err(PairingWireError::Unavailable),
            }
        }
        PairingOperation::Revoke => {
            let id = match wire::decode_revoke(body) {
                Ok(id) => id,
                Err(error) => return Some(Reply::from_wire(error, operation)),
            };
            let revoked = match id {
                PairingLinkLookup::Unknown => false,
                PairingLinkLookup::Generated(id) => {
                    match store.revoke_read_link(proof.0, id, now) {
                        Ok(revoked) => revoked,
                        Err(PairingError::Refused) => {
                            return Some(Reply::forbidden("This pairing request is not allowed."));
                        }
                        Err(PairingError::Unavailable) => {
                            return Some(Reply::from_wire(
                                PairingWireError::Unavailable,
                                operation,
                            ));
                        }
                    }
                }
            };
            serde_json::to_value(PairingRevokeResponse { revoked })
                .map_err(|_| PairingWireError::Unavailable)
        }
    };
    Some(match success {
        Ok(wire) => Reply::json(200, wire),
        Err(error) => Reply::from_wire(error, operation),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RedemptionInput {
    credential: String,
}

/// Route caller must never retry this as the owner bootstrap branch on failure.
pub(super) fn guest_post(
    path: &str,
    body: &[u8],
    proof: GuestProof<'_>,
    store: &mut PairedFixtureStore<'_>,
    now: i64,
) -> Option<Reply> {
    if path != REDEEM {
        return None;
    }
    if body.len() > wire::MAX_BODY || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
    {
        return Some(Reply::malformed());
    }
    let Ok(input) = serde_json::from_slice::<RedemptionInput>(body) else {
        return Some(Reply::malformed());
    };
    let redeemed = match store.redeem_read(&input.credential, true, now) {
        Ok(result) => result,
        Err(PairingError::Refused) => return Some(Reply::unauthenticated()),
        Err(PairingError::Unavailable) => return Some(Reply::unavailable()),
    };
    // A separate response type rather than BrowserAuth's mutable Session;
    // bounded safe key/cookie grammar means all generated header bytes are ASCII.
    let Some(expires_at) = expiry(&redeemed.session) else {
        return Some(Reply::unavailable());
    };
    let max_age = redeemed.session.expires_at_unix - now;
    let mut reply = Reply::json(
        200,
        json!({
            "authenticated":true,"scopes":[READ],"permissions":[READ],
            "sessionMethod":"browser-session-cookie","expiresAt":expires_at,
        }),
    );
    reply.set_cookie = Some(format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}",
        proof.paired_name, redeemed.cookie,
    ));
    Some(reply)
}

fn expiry(session: &PairedReadSession) -> Option<String> {
    OffsetDateTime::from_unix_timestamp(session.expires_at_unix)
        .ok()?
        .format(&Rfc3339)
        .ok()
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::super::local_paired_session_sqlite::PairedFixtureEpoch;
    use super::*;

    const OWNER: LocalPairingOwner<'static> = LocalPairingOwner {
        scopes: &["access:write", READ],
        policy_permits_local_pairing: true,
    };
    const PAIRED: &str = "t3_native_pair_testing";
    const OWNER_COOKIE: &str = "t3_native_owner_testing";

    #[test]
    fn exact_issue_then_guest_redeem_sets_only_separate_read_cookie() {
        let mut conn = Connection::open_in_memory().unwrap();
        let epoch = PairedFixtureEpoch {
            environment: Uuid::new_v4(),
            owner_epoch: Uuid::new_v4(),
            owner_deadline_unix: 1000,
        };
        let mut store = PairedFixtureStore::open(&mut conn, epoch, 100).unwrap();
        assert!(
            OwnerProof::after_exact_owner_check(&LocalPairingOwner {
                scopes: &[READ],
                policy_permits_local_pairing: true
            })
            .is_none()
        );
        assert!(GuestProof::after_exact_guest_check(true, OWNER_COOKIE, OWNER_COOKIE).is_none());
        assert!(
            GuestProof::after_exact_guest_check(
                true,
                "t3_native_pair_abc; Domain=other",
                OWNER_COOKIE
            )
            .is_none()
        );
        let owner = || OwnerProof::after_exact_owner_check(&OWNER).unwrap();
        let guest = || GuestProof::after_exact_guest_check(true, PAIRED, OWNER_COOKIE).unwrap();
        assert!(owner_post(REDEEM, b"{}", owner(), &mut store, 100).is_none());
        assert!(guest_post(ISSUE, b"{}", guest(), &mut store, 100).is_none());
        assert_eq!(
            owner_post(
                ISSUE,
                br#"{"scopes":["orchestration:operate","orchestration:read"]}"#,
                owner(),
                &mut store,
                100
            )
            .unwrap()
            .status,
            403
        );
        let issued = owner_post(
            ISSUE,
            br#"{"scopes":["orchestration:read"]}"#,
            owner(),
            &mut store,
            100,
        )
        .unwrap();
        assert_eq!(issued.status, 200);
        assert!(issued.set_cookie.is_none());
        let body = serde_json::to_vec(&json!({"credential":issued.body["credential"]})).unwrap();
        let result = guest_post(REDEEM, &body, guest(), &mut store, 105).unwrap();
        assert_eq!(result.status, 200);
        assert_eq!(result.body["scopes"], json!([READ]));
        assert_eq!(result.body["permissions"], json!([READ]));
        assert_eq!(result.body["sessionMethod"], "browser-session-cookie");
        let cookie = result.set_cookie.unwrap();
        assert!(cookie.starts_with("t3_native_pair_testing="));
        assert!(cookie.ends_with("; Path=/; HttpOnly; SameSite=Strict; Max-Age=600"));
        let raw = cookie.split_once('=').unwrap().1.split_once(';').unwrap().0;
        let read = store.lookup_read(raw, true, 106).unwrap().unwrap();
        assert_ne!(read.id, epoch.owner_epoch);
        assert_eq!(
            guest_post(REDEEM, &body, guest(), &mut store, 106)
                .unwrap()
                .status,
            401
        );
        let revoke = serde_json::to_vec(&json!({"id":issued.body["id"]})).unwrap();
        assert_eq!(
            owner_post(REVOKE, &revoke, owner(), &mut store, 106)
                .unwrap()
                .body,
            json!({"revoked":false})
        );
        assert!(store.lookup_read(raw, true, 106).unwrap().is_some());
    }
}
