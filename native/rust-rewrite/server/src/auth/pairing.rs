//! Pairing links and bootstrap credentials, as the original keeps them in
//! `auth_pairing_links`.
//!
//! Ports `auth/PairingGrantStore.ts` and `persistence/AuthPairingLinks.ts` for
//! one-time tokens and the desktop bootstrap seed. T3 Connect device approval,
//! MCP approval codes and peer links are not served here; a row that needs
//! one of them can never be spent through this module.
//!
//! The original stores the raw pairing code in the `credential` column. Here
//! the column holds `sha256:<hex>` of the code, so a copied database does not
//! hold a spendable credential; a raw code written by the original still
//! redeems.

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::sessions::{
    ADMINISTRATIVE_CLIENT_SCOPES, SessionError, grant_scope, iso, parse_iso, scope_static,
};

/// `PAIRING_CODE_ALPHABET` and `PAIRING_CODE_LENGTH` from contracts `auth.ts`.
const PAIRING_CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const PAIRING_CODE_LENGTH: usize = 12;
/// `DEFAULT_ONE_TIME_TOKEN_TTL_MINUTES`.
pub(super) const DEFAULT_ONE_TIME_TOKEN_TTL_MS: i64 = 5 * 60 * 1000;
/// `DESKTOP_BOOTSTRAP_TTL_HOURS`.
const DESKTOP_BOOTSTRAP_TTL_MS: i64 = 24 * 60 * 60 * 1000;
/// `MCP_APPROVAL_SUBJECT_PREFIX`.
pub(super) const MCP_APPROVAL_SUBJECT_PREFIX: &str = "mcp-approval:";

pub(super) const METHOD_ONE_TIME: &str = "one-time-token";
pub(super) const METHOD_DESKTOP: &str = "desktop-bootstrap";

pub(super) const SUBJECT_ONE_TIME: &str = "one-time-token";
pub(super) const SUBJECT_ADMINISTRATIVE_BOOTSTRAP: &str = "administrative-bootstrap";
pub(super) const SUBJECT_DESKTOP: &str = "desktop-bootstrap";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ConsumeError {
    /// Unknown, expired, revoked, already used or bound to another key.
    Invalid,
    /// `BootstrapCredentialScopeNotGrantedError`.
    ScopeNotGranted,
    /// A T3 Connect device that waits for approval.
    ConnectApprovalPending,
    Internal,
}

impl From<rusqlite::Error> for ConsumeError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Internal
    }
}

impl From<SessionError> for ConsumeError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::Invalid(_) => Self::Invalid,
            SessionError::Internal => Self::Internal,
        }
    }
}

/// `BootstrapGrant`.
#[derive(Clone, Debug)]
pub(super) struct Grant {
    pub method: &'static str,
    pub scopes: Vec<&'static str>,
    pub subject: String,
    pub label: Option<String>,
}

#[derive(Default)]
pub(super) struct ConsumeInput<'a> {
    /// Needs an overlap with the link's scopes.
    pub requested_scopes: Option<&'a [&'static str]>,
    /// Every one of these must be among the link's scopes.
    pub required_scopes: Option<&'a [&'static str]>,
    pub allowed_subject: Option<&'a str>,
}

/// The desktop launcher's bootstrap credential: administrative scopes, valid for
/// a day and spendable again, so a reload or an expired session can re-exchange it.
pub(super) struct SeededGrant {
    digest: [u8; 32],
    expires_at_ms: i64,
}

impl SeededGrant {
    pub(super) fn new(credential: &str, now: i64) -> Self {
        Self {
            digest: Sha256::digest(credential).into(),
            expires_at_ms: now + DESKTOP_BOOTSTRAP_TTL_MS,
        }
    }
}

pub(super) struct IssuedLink {
    pub id: String,
    pub credential: String,
    pub label: Option<String>,
    pub scopes: Vec<&'static str>,
    pub subject: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

fn stored_credential(raw: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(raw)))
}

fn generate_credential() -> Result<String, ConsumeError> {
    let mut bytes = [0_u8; PAIRING_CODE_LENGTH];
    getrandom::fill(&mut bytes).map_err(|_| ConsumeError::Internal)?;
    // 256 is a multiple of the alphabet size, so no byte is rejected.
    Ok(bytes
        .iter()
        .map(|byte| {
            char::from(PAIRING_CODE_ALPHABET[usize::from(*byte) % PAIRING_CODE_ALPHABET.len()])
        })
        .collect())
}

/// `PairingGrantStore.issueOneTimeToken`.
pub(super) fn issue_one_time_token(
    conn: &Connection,
    scopes: &[&'static str],
    subject: &str,
    label: Option<&str>,
    ttl_ms: i64,
    now: i64,
) -> Result<IssuedLink, ConsumeError> {
    let id = Uuid::new_v4().to_string();
    let credential = generate_credential()?;
    let expires_at = now + ttl_ms;
    conn.execute(
        "INSERT INTO auth_pairing_links (id, credential, method, scopes, subject, label, \
         proof_key_thumbprint, requires_connect_approval, created_at, expires_at, consumed_at, \
         revoked_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 0, ?7, ?8, NULL, NULL)",
        params![
            id,
            stored_credential(&credential),
            METHOD_ONE_TIME,
            serde_json::to_string(scopes).map_err(|_| ConsumeError::Internal)?,
            subject,
            label,
            iso(now),
            iso(expires_at),
        ],
    )?;
    Ok(IssuedLink {
        id,
        credential,
        label: label.map(str::to_owned),
        scopes: scopes.to_vec(),
        subject: subject.to_owned(),
        created_at_ms: now,
        expires_at_ms: expires_at,
    })
}

/// `PAIRING_TOKEN_PATTERN` on the compacted code.
fn is_pairing_code(compact: &str) -> bool {
    compact.len() == PAIRING_CODE_LENGTH
        && compact
            .bytes()
            .all(|byte| PAIRING_CODE_ALPHABET.contains(&byte.to_ascii_uppercase()))
}

/// JavaScript `\s` as the original's `replace(/[\s-]/g, "")` sees it.
fn is_js_space(character: char) -> bool {
    character.is_whitespace() || character == '\u{feff}'
}

struct LinkRow {
    scopes: Vec<&'static str>,
    subject: String,
    label: Option<String>,
    method: String,
    expires_at: String,
    consumed_at: Option<String>,
    revoked_at: Option<String>,
    proof_key_thumbprint: Option<String>,
    requires_connect_approval: i64,
    connect_approved: bool,
}

fn decode_link_scopes(text: &str) -> Option<Vec<&'static str>> {
    let names: Vec<String> = serde_json::from_str(text).ok()?;
    names.iter().map(|name| scope_static(name)).collect()
}

/// `PairingGrantStore.consume` for a credential presented without a proof key.
pub(super) fn consume(
    conn: &Connection,
    seeded: Option<&SeededGrant>,
    credential: &str,
    input: &ConsumeInput<'_>,
    now: i64,
) -> Result<Grant, ConsumeError> {
    let covers = |scopes: &[&'static str]| {
        input
            .requested_scopes
            .is_none_or(|wanted| wanted.iter().any(|scope| scopes.contains(scope)))
            && input
                .required_scopes
                .is_none_or(|needed| needed.iter().all(|scope| scopes.contains(scope)))
    };
    if let Some(seed) = seeded {
        let presented: [u8; 32] = Sha256::digest(credential).into();
        if bool::from(seed.digest.ct_eq(&presented)) {
            if now >= seed.expires_at_ms {
                return Err(ConsumeError::Invalid);
            }
            if !covers(&ADMINISTRATIVE_CLIENT_SCOPES) {
                return Err(ConsumeError::ScopeNotGranted);
            }
            return Ok(Grant {
                method: METHOD_DESKTOP,
                scopes: ADMINISTRATIVE_CLIENT_SCOPES.to_vec(),
                subject: SUBJECT_DESKTOP.to_owned(),
                label: None,
            });
        }
    }
    // Only codes in the issued format are case-insensitive, and people type
    // them in groups such as XXXX-XXXX-XXXX.
    let compact: String = credential
        .chars()
        .filter(|character| !is_js_space(*character) && *character != '-')
        .collect();
    let presented = if is_pairing_code(&compact) {
        compact.to_ascii_uppercase()
    } else {
        credential.to_owned()
    };
    let hashed = stored_credential(&presented);
    let requested = serde_json::to_string(
        &input
            .requested_scopes
            .map(<[_]>::to_vec)
            .unwrap_or_default(),
    )
    .map_err(|_| ConsumeError::Internal)?;
    let required =
        serde_json::to_string(&input.required_scopes.map(<[_]>::to_vec).unwrap_or_default())
            .map_err(|_| ConsumeError::Internal)?;
    // The scope checks sit in the UPDATE so a refused request cannot spend a link.
    let consumed: Option<(String, String, Option<String>, String)> = conn
        .query_row(
            "UPDATE auth_pairing_links SET consumed_at = ?1 \
             WHERE (credential = ?2 OR credential = ?3) \
               AND revoked_at IS NULL AND consumed_at IS NULL AND expires_at > ?1 \
               AND (subject NOT LIKE ?4 OR subject = ?5) \
               AND proof_key_thumbprint IS NULL \
               AND (requires_connect_approval = 0 OR proof_key_thumbprint IN \
                    (SELECT proof_key_thumbprint FROM auth_connect_devices)) \
               AND (?6 OR EXISTS (SELECT 1 FROM json_each(?7) AS requested \
                    WHERE requested.value IN (SELECT value FROM json_each(auth_pairing_links.scopes)))) \
               AND NOT EXISTS (SELECT 1 FROM json_each(?8) AS required \
                    WHERE required.value NOT IN (SELECT value FROM json_each(auth_pairing_links.scopes))) \
             RETURNING scopes, subject, label, method",
            params![
                iso(now),
                hashed,
                presented,
                format!("{MCP_APPROVAL_SUBJECT_PREFIX}%"),
                input.allowed_subject,
                input.requested_scopes.is_none(),
                requested,
                required,
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    if let Some((scopes, subject, label, method)) = consumed {
        return Ok(Grant {
            method: if method == METHOD_DESKTOP {
                METHOD_DESKTOP
            } else {
                METHOD_ONE_TIME
            },
            scopes: decode_link_scopes(&scopes).ok_or(ConsumeError::Internal)?,
            subject,
            label,
        });
    }
    // Spending failed: say why, in the original's order, without changing anything.
    let row = conn
        .query_row(
            "SELECT scopes, subject, label, method, expires_at, consumed_at, revoked_at, \
             proof_key_thumbprint, requires_connect_approval, EXISTS (SELECT 1 FROM \
             auth_connect_devices WHERE auth_connect_devices.proof_key_thumbprint = \
             auth_pairing_links.proof_key_thumbprint) FROM auth_pairing_links \
             WHERE credential = ?1 OR credential = ?2",
            params![hashed, presented],
            |row| {
                let scopes: String = row.get(0)?;
                Ok((
                    decode_link_scopes(&scopes),
                    LinkRow {
                        scopes: Vec::new(),
                        subject: row.get(1)?,
                        label: row.get(2)?,
                        method: row.get(3)?,
                        expires_at: row.get(4)?,
                        consumed_at: row.get(5)?,
                        revoked_at: row.get(6)?,
                        proof_key_thumbprint: row.get(7)?,
                        requires_connect_approval: row.get(8)?,
                        connect_approved: row.get::<_, i64>(9)? != 0,
                    },
                ))
            },
        )
        .optional()?;
    let Some((scopes, row)) = row else {
        return Err(ConsumeError::Invalid);
    };
    let _ = (&row.label, &row.method, &row.scopes);
    if row.revoked_at.is_some() || row.consumed_at.is_some() {
        return Err(ConsumeError::Invalid);
    }
    if parse_iso(&row.expires_at).is_none_or(|expires| now >= expires) {
        return Err(ConsumeError::Invalid);
    }
    if row.proof_key_thumbprint.is_some() {
        return Err(ConsumeError::Invalid);
    }
    if !scopes.as_deref().is_some_and(covers) {
        return Err(ConsumeError::ScopeNotGranted);
    }
    if row.requires_connect_approval == 1 && !row.connect_approved {
        return Err(ConsumeError::ConnectApprovalPending);
    }
    let _ = &row.subject;
    Err(ConsumeError::Invalid)
}

/// `AuthPairingLinkRepository.revoke`.
pub(super) fn revoke(conn: &Connection, id: &str, now: i64) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "UPDATE auth_pairing_links SET revoked_at = ?2, connect_denied = requires_connect_approval \
         WHERE id = ?1 AND revoked_at IS NULL AND consumed_at IS NULL \
           AND NOT (requires_connect_approval = 1 AND proof_key_thumbprint IN \
                    (SELECT proof_key_thumbprint FROM auth_connect_devices))",
        params![id, iso(now)],
    )? > 0)
}

/// An active pairing link as `AuthPairingLink` shows it (no credential).
pub(super) struct ActiveLink {
    pub id: String,
    pub scopes: Vec<&'static str>,
    pub subject: String,
    pub label: Option<String>,
    pub created_at: String,
    pub expires_at: String,
}

/// `PairingGrantStore.listActive` without T3 Connect requests.
pub(super) fn list_active(conn: &Connection, now: i64) -> rusqlite::Result<Vec<ActiveLink>> {
    let mut statement = conn.prepare(
        "SELECT id, scopes, subject, label, created_at, expires_at FROM auth_pairing_links \
         WHERE revoked_at IS NULL AND consumed_at IS NULL AND expires_at > ?1 \
           AND requires_connect_approval = 0 \
         ORDER BY created_at DESC, id DESC",
    )?;
    let rows = statement
        .query_map([iso(now)], |row| {
            let scopes: String = row.get(1)?;
            Ok((
                row.get::<_, String>(0)?,
                decode_link_scopes(&scopes),
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, scopes, subject, label, created_at, expires_at)| {
            Some(ActiveLink {
                id,
                scopes: scopes?,
                subject,
                label,
                created_at,
                expires_at,
            })
        })
        .filter(|link| !link.subject.starts_with(MCP_APPROVAL_SUBJECT_PREFIX))
        .collect())
}

#[allow(dead_code)]
fn _grant_scope_is_used(name: &str) -> Option<&'static str> {
    grant_scope(name)
}
