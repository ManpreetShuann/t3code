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

use super::sessions::{ADMINISTRATIVE_CLIENT_SCOPES, SessionError, iso, scope_static};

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

#[cfg_attr(test, derive(Debug))]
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
    // Spending failed. Name the one refusal a client can act on: a link that is
    // otherwise spendable but does not carry the scopes asked for.
    let scopes: Option<String> = conn
        .query_row(
            "SELECT scopes FROM auth_pairing_links WHERE (credential = ?1 OR credential = ?2) \
             AND revoked_at IS NULL AND consumed_at IS NULL AND expires_at > ?3 \
             AND proof_key_thumbprint IS NULL",
            params![hashed, presented, iso(now)],
            |row| row.get(0),
        )
        .optional()?;
    match scopes.as_deref().and_then(decode_link_scopes) {
        Some(scopes) if !covers(&scopes) => Err(ConsumeError::ScopeNotGranted),
        _ => Err(ConsumeError::Invalid),
    }
}

/// An unspent link as `subscribeAuthAccess` lists it (`toPairingLink`).
pub(super) struct ActiveLink {
    pub id: String,
    pub scopes: Vec<&'static str>,
    pub subject: String,
    pub label: Option<String>,
    pub created_at: String,
    pub expires_at: String,
}

/// `PairingGrantStore.listActive` as `EnvironmentAuth.listPairingLinks` filters it:
/// unspent and unexpired, newest first, without the startup credential and the
/// MCP approval codes. A link that waits for a T3 Connect device is not served
/// by this module, so it is left out.
pub(super) fn list_active(conn: &Connection, now: i64) -> rusqlite::Result<Vec<ActiveLink>> {
    let mut statement = conn.prepare(
        "SELECT id, scopes, subject, label, created_at, expires_at FROM auth_pairing_links \
         WHERE revoked_at IS NULL AND consumed_at IS NULL AND expires_at > ?1 \
           AND requires_connect_approval = 0 AND subject != ?2 AND subject NOT LIKE ?3 \
         ORDER BY created_at DESC, id DESC",
    )?;
    let rows = statement.query_map(
        params![
            iso(now),
            SUBJECT_ADMINISTRATIVE_BOOTSTRAP,
            format!("{MCP_APPROVAL_SUBJECT_PREFIX}%"),
        ],
        |row| {
            let scopes: String = row.get(1)?;
            let (id, subject, label, created_at, expires_at) = (
                row.get(0)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            );
            Ok(decode_link_scopes(&scopes).map(|scopes| ActiveLink {
                id,
                scopes,
                subject,
                label,
                created_at,
                expires_at,
            }))
        },
    )?;
    Ok(rows
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect())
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

/// `PairingGrantStore.approveConnectRequest`: trusts the proof key of an
/// unspent link that was waiting for approval. A link that is spent, expired,
/// revoked, unbound or never needed approval answers `false`.
pub(super) fn approve_connect_request(
    conn: &Connection,
    pairing_link_id: &str,
    now: i64,
) -> rusqlite::Result<bool> {
    let waiting: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT proof_key_thumbprint, requested_client_json FROM auth_pairing_links \
             WHERE id = ?1 AND revoked_at IS NULL AND consumed_at IS NULL AND expires_at > ?2 \
               AND requires_connect_approval = 1 AND proof_key_thumbprint IS NOT NULL",
            params![pairing_link_id, iso(now)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((proof_key_thumbprint, client)) = waiting else {
        return Ok(false);
    };
    conn.execute(
        "INSERT INTO auth_connect_devices (proof_key_thumbprint, client_json, approved_at) \
         VALUES (?1, ?2, ?3) ON CONFLICT (proof_key_thumbprint) DO UPDATE \
         SET client_json = COALESCE(excluded.client_json, auth_connect_devices.client_json)",
        params![proof_key_thumbprint, client, iso(now)],
    )?;
    Ok(true)
}

/// `PairingGrantStore.revokeConnectDevice`: the device's unspent credentials
/// die with its trust, or exchanging one would trust the key again.
pub(super) fn revoke_connect_device(
    conn: &Connection,
    proof_key_thumbprint: &str,
    now: i64,
) -> rusqlite::Result<bool> {
    conn.execute(
        "UPDATE auth_pairing_links SET revoked_at = ?2 WHERE revoked_at IS NULL \
           AND consumed_at IS NULL AND proof_key_thumbprint = ?1",
        params![proof_key_thumbprint, iso(now)],
    )?;
    Ok(conn.execute(
        "DELETE FROM auth_connect_devices WHERE proof_key_thumbprint = ?1",
        params![proof_key_thumbprint],
    )? > 0)
}
