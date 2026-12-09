//! Pure wire adapter for an explicitly opted-in generated browser pairing fixture.
//! The caller must enforce method, bounded streaming body, content type, Host,
//! Origin, owner cookie, live session, access:write and current managed policy.
//! This module mounts nothing, never issues a credential and touches no store.

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::{Uuid, Variant, Version};

use super::local_pairing_sqlite::IssuedPairing;

pub(super) const MAX_BODY: usize = 2 * 1024;
const MAX_TEXT: usize = 128;
const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PairingOperation {
    Issue,
    Revoke,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PairingWireError {
    /// JSON/schema/body-limit rejection, not a claim about delegated scope.
    Malformed,
    InvalidScope,
    LabelUnavailable,
    ModeUnavailable,
    Unavailable,
}

impl PairingWireError {
    /// Known pinned application errors. For malformed input the HTTP adapter
    /// should use its normal bounded request/schema rejection (400).
    pub(super) fn response(
        self,
        op: PairingOperation,
        request_trace_id: &str,
    ) -> Option<(u16, Value)> {
        let response = match (self, op) {
            (Self::Malformed, _) => return None,
            (Self::InvalidScope, PairingOperation::Issue) => (
                400,
                json!({
                    "_tag": "EnvironmentRequestInvalidError",
                    "code": "invalid_request",
                    "reason": "invalid_scope",
                    "traceId": request_trace_id,
                }),
            ),
            (Self::LabelUnavailable | Self::ModeUnavailable, PairingOperation::Issue) => {
                let message = match self {
                    Self::LabelUnavailable => {
                        "This generated fixture does not store pairing link labels."
                    }
                    _ => {
                        "This generated fixture only supports explicit local browser pairing scopes."
                    }
                };
                (
                    403,
                    json!({"_tag": "EnvironmentHttpForbiddenError", "message": message}),
                )
            }
            (Self::Unavailable, _) => {
                let reason = match op {
                    PairingOperation::Issue => "pairing_credential_issuance_failed",
                    PairingOperation::Revoke => "pairing_link_revoke_failed",
                };
                (
                    500,
                    json!({
                        "_tag": "EnvironmentInternalError",
                        "code": "internal_error",
                        "reason": reason,
                        "traceId": request_trace_id,
                    }),
                )
            }
            _ => return None,
        };
        Some(response)
    }
}

fn present<'de, D, T>(de: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(de).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueInput {
    #[serde(default, deserialize_with = "present")]
    scopes: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    label: Option<String>,
    #[serde(default, deserialize_with = "present")]
    access: Option<String>,
    #[serde(default, deserialize_with = "present")]
    purpose: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PairingScope {
    Read,
    ReadOperate,
}

impl PairingScope {
    pub(super) fn scopes(self) -> &'static [&'static str] {
        match self {
            Self::Read => &[READ],
            Self::ReadOperate => &[READ, OPERATE],
        }
    }
}

pub(super) fn decode_issue(body: &[u8]) -> Result<PairingScope, PairingWireError> {
    let input: IssueInput = parse(body)?;
    if input
        .label
        .as_deref()
        .is_some_and(|label| !usable_text(label))
    {
        return Err(PairingWireError::Malformed);
    }
    // These are recognized as pinned request fields, but neither mode nor
    // label is silently dropped. No mode becomes a narrower client grant.
    if input.access.is_some() || input.purpose.is_some() {
        return Err(PairingWireError::ModeUnavailable);
    }
    if input.label.is_some() {
        return Err(PairingWireError::LabelUnavailable);
    }
    let scopes = input.scopes.ok_or(PairingWireError::ModeUnavailable)?;
    match scopes.as_slice() {
        [scope] if scope == READ => Ok(PairingScope::Read),
        [a, b] if (a == READ && b == OPERATE) || (a == OPERATE && b == READ) => {
            Ok(PairingScope::ReadOperate)
        }
        _ => Err(PairingWireError::InvalidScope),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeInput {
    id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PairingLinkLookup {
    Generated(Uuid),
    /// The pinned API accepts a nonempty string. A well-formed string that
    /// cannot identify any generated link is an unknown lookup, not a grant.
    Unknown,
}

pub(super) fn decode_revoke(body: &[u8]) -> Result<PairingLinkLookup, PairingWireError> {
    let RevokeInput { id } = parse(body)?;
    let id = id.trim(); // Pinned TrimmedNonEmptyString trims before validation.
    if !usable_text(id) {
        return Err(PairingWireError::Malformed);
    }
    Ok(match Uuid::parse_str(id) {
        Ok(key)
            if key.get_variant() == Variant::RFC4122
                && key.get_version() == Some(Version::Random)
                && key.to_string() == id =>
        {
            PairingLinkLookup::Generated(key)
        }
        _ => PairingLinkLookup::Unknown,
    })
}

fn usable_text(input: &str) -> bool {
    !input.trim().is_empty() && input.len() <= MAX_TEXT && !input.chars().any(char::is_control)
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, PairingWireError> {
    if body.is_empty() || body.len() > MAX_BODY {
        return Err(PairingWireError::Malformed);
    }
    // serde struct deserialization also accepts positional arrays by default.
    // The pinned contract is a JSON object, so prohibit arrays at the boundary.
    if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(PairingWireError::Malformed);
    }
    serde_json::from_slice(body).map_err(|_| PairingWireError::Malformed)
}

/// Serialize only a real committed result from the fixture ledger. It
/// contains a one-use credential and deliberately has no Debug or Clone.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PairingIssueResponse {
    id: String,
    credential: String,
    expires_at: String,
}

impl TryFrom<IssuedPairing> for PairingIssueResponse {
    type Error = PairingWireError;

    fn try_from(issued: IssuedPairing) -> Result<Self, Self::Error> {
        let expires_at = OffsetDateTime::from_unix_timestamp(issued.expires_at_unix)
            .map_err(|_| PairingWireError::Unavailable)?
            .format(&Rfc3339)
            .map_err(|_| PairingWireError::Unavailable)?;
        Ok(Self {
            id: issued.id.to_string(),
            credential: issued.credential,
            expires_at,
        })
    }
}

#[derive(Serialize)]
pub(super) struct PairingRevokeResponse {
    pub(super) revoked: bool,
}

#[cfg(test)]
mod tests {
    use super::super::local_pairing_sqlite::{LocalPairingLedger, LocalPairingOwner};
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn pairing_wire_admits_only_two_exact_explicit_scope_sets() {
        for (body, scope) in [
            (
                br#"{"scopes":["orchestration:read"]}"#.as_slice(),
                PairingScope::Read,
            ),
            (
                br#"{"scopes":["orchestration:operate","orchestration:read"]}"#.as_slice(),
                PairingScope::ReadOperate,
            ),
        ] {
            assert_eq!(decode_issue(body), Ok(scope));
        }
        for body in [
            br#"{"scopes":[]}"#.as_slice(),
            br#"{"scopes":["orchestration:read","orchestration:read"]}"#,
            br#"{"scopes":["orchestration:operate"]}"#,
            br#"{"scopes":["orchestration:read","access:write"]}"#,
        ] {
            assert_eq!(decode_issue(body), Err(PairingWireError::InvalidScope));
        }
        for body in [
            br#"{}"#.as_slice(),
            br#"{"scopes":["orchestration:read"],"access":"read-only"}"#,
            br#"{"scopes":["orchestration:read"],"access":"read-only","purpose":"peer-link"}"#,
        ] {
            assert_eq!(decode_issue(body), Err(PairingWireError::ModeUnavailable));
        }
        assert_eq!(
            decode_issue(br#"{"scopes":["orchestration:read"],"label":"Spare browser"}"#),
            Err(PairingWireError::LabelUnavailable)
        );
        for body in [
            br#"[]"#.as_slice(),
            br#"{"scopes":null}"#,
            br#"{"scopes":["orchestration:read"],"label":null}"#,
            br#"{"scopes":["orchestration:read"],"label":"  "}"#,
            br#"{"scopes":["orchestration:read"],"extra":true}"#,
            br#"{"scopes":["orchestration:read"],"scopes":["orchestration:read"]}"#,
        ] {
            assert_eq!(decode_issue(body), Err(PairingWireError::Malformed));
        }
        assert_eq!(
            decode_issue(&vec![b' '; MAX_BODY + 1]),
            Err(PairingWireError::Malformed)
        );
    }

    #[test]
    fn pairing_wire_revocation_and_pinned_application_errors_use_exact_fields() {
        let id = "d13733be-c4e4-4d91-8214-0adabade36d2";
        assert_eq!(
            decode_revoke(format!(r#"{{"id":"  {id}  "}}"#).as_bytes()),
            Ok(PairingLinkLookup::Generated(Uuid::parse_str(id).unwrap()))
        );
        assert_eq!(
            decode_revoke(br#"{"id":"other-link"}"#),
            Ok(PairingLinkLookup::Unknown)
        );
        for body in [
            br#"{"id":""}"#.as_slice(),
            br#"{"id":" "}"#,
            br#"{"id":null}"#,
            br#"["an-id"]"#,
        ] {
            assert_eq!(decode_revoke(body), Err(PairingWireError::Malformed));
        }
        assert_eq!(
            PairingWireError::InvalidScope.response(PairingOperation::Issue, "test"),
            Some((
                400,
                json!({
                    "_tag":"EnvironmentRequestInvalidError","code":"invalid_request",
                    "reason":"invalid_scope","traceId":"test"
                })
            ))
        );
        assert_eq!(
            PairingWireError::LabelUnavailable
                .response(PairingOperation::Issue, "test")
                .unwrap()
                .1["_tag"],
            "EnvironmentHttpForbiddenError"
        );
        assert_eq!(
            PairingWireError::Unavailable
                .response(PairingOperation::Revoke, "test")
                .unwrap()
                .1["reason"],
            "pairing_link_revoke_failed"
        );
        assert_eq!(
            serde_json::to_value(PairingRevokeResponse { revoked: false }).unwrap(),
            json!({"revoked":false})
        );
    }

    #[test]
    fn pairing_wire_serializes_only_a_real_ledger_result() {
        let mut conn = Connection::open_in_memory().unwrap();
        let mut ledger =
            LocalPairingLedger::open_opt_in_fixture(&mut conn, Uuid::new_v4()).unwrap();
        let owner = LocalPairingOwner {
            scopes: &["access:write", READ],
            policy_permits_local_pairing: true,
        };
        let scope = decode_issue(br#"{"scopes":["orchestration:read"]}"#).unwrap();
        let issued = ledger.issue(&owner, scope.scopes(), 1_800_000_000).unwrap();
        let id = issued.id.to_string();
        let wire = serde_json::to_value(PairingIssueResponse::try_from(issued).unwrap()).unwrap();
        assert_eq!(wire["id"], id);
        assert_eq!(wire.as_object().unwrap().len(), 3);
        assert_eq!(wire["expiresAt"], "2027-01-15T08:10:00Z");
        let raw = wire["credential"].as_str().unwrap();
        assert_eq!(raw.len(), 43);
        // Wire output can actually redeem, and redemption remains one-use.
        assert_eq!(
            ledger
                .redeem(raw, true, 1_800_000_001, |_, grant| Ok(grant.scopes))
                .unwrap(),
            [READ]
        );
        assert!(
            ledger
                .redeem(raw, true, 1_800_000_001, |_, _| Ok(()))
                .is_err()
        );
    }
}
