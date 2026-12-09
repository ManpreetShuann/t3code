//! Private SQLite groundwork for local one-use browser pairing links.
//! No listener/session creation, MCP access modes, remote or peer-link support.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const TTL: i64 = 600;
const MAX_LIVE: i64 = 16;
const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";
const ACCESS: &str = "access:write";

#[derive(Debug)]
pub(super) enum PairingError {
    Refused,
    Unavailable,
}

type Result<T> = std::result::Result<T, PairingError>;

impl From<rusqlite::Error> for PairingError {
    fn from(_: rusqlite::Error) -> Self {
        // Never return SQL diagnostics, secrets, or filesystem locations.
        Self::Unavailable
    }
}

/// Caller must take both inputs from the trusted live session and current
/// managed policy, never from a request body. The HTTP caller must also
/// enforce local routing, exact origin/cookie checks and session expiry.
pub(super) struct LocalPairingOwner<'a> {
    pub(super) scopes: &'a [&'a str],
    pub(super) policy_permits_local_pairing: bool,
}

/// Raw credential appears only in the issuance result and redemption input.
/// Deliberately not Debug, Clone, or Serialize.
pub(super) struct IssuedPairing {
    pub(super) id: Uuid,
    pub(super) credential: String,
    pub(super) expires_at_unix: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct LocalPairingGrant {
    pub(super) scopes: Vec<&'static str>,
}

pub(super) struct LocalPairingLedger<'a> {
    conn: &'a mut Connection,
    environment: Uuid,
}

impl<'a> LocalPairingLedger<'a> {
    /// Fixture opt-in only. Supply the exact generated loopback environment
    /// and the already-open local database; this never chooses a path.
    pub(super) fn open_opt_in_fixture(conn: &'a mut Connection, environment: Uuid) -> Result<Self> {
        if environment.is_nil() {
            return Err(PairingError::Refused);
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS dev_local_pairing_links_v1 (
                environment TEXT NOT NULL,
                id TEXT NOT NULL,
                credential_digest BLOB NOT NULL CHECK(length(credential_digest)=32),
                scope_mask INTEGER NOT NULL CHECK(scope_mask IN (1,3)),
                created_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL CHECK(expires_at>created_at),
                PRIMARY KEY(environment,id),
                UNIQUE(credential_digest)
            ) STRICT;",
        )?;
        Ok(Self { conn, environment })
    }

    pub(super) fn issue(
        &mut self,
        owner: &LocalPairingOwner<'_>,
        requested: &[&str],
        now: i64,
    ) -> Result<IssuedPairing> {
        require_owner(owner)?;
        let mask = scope_mask(requested)?;
        if requested.iter().any(|scope| !owner.scopes.contains(scope)) {
            return Err(PairingError::Refused);
        }
        let expires = now
            .checked_add(TTL)
            .filter(|_| now > 0)
            .ok_or(PairingError::Refused)?;
        let mut random = [0_u8; 32];
        getrandom::fill(&mut random).map_err(|_| PairingError::Unavailable)?;
        let credential = URL_SAFE_NO_PAD.encode(random);
        let digest = digest(self.environment, &random);
        let id = Uuid::new_v4();
        let environment = self.environment.to_string();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM dev_local_pairing_links_v1 WHERE environment=?1 AND expires_at<=?2",
            params![environment, now],
        )?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM dev_local_pairing_links_v1 WHERE environment=?1",
            [&environment],
            |r| r.get(0),
        )?;
        if count >= MAX_LIVE {
            return Err(PairingError::Refused);
        }
        tx.execute(
            "INSERT INTO dev_local_pairing_links_v1
             (environment,id,credential_digest,scope_mask,created_at,expires_at)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![environment, id.to_string(), &digest[..], mask, now, expires],
        )?;
        tx.commit()?;
        Ok(IssuedPairing {
            id,
            credential,
            expires_at_unix: expires,
        })
    }

    pub(super) fn revoke(&mut self, owner: &LocalPairingOwner<'_>, id: Uuid) -> Result<bool> {
        require_owner(owner)?;
        let changed = self.conn.execute(
            "DELETE FROM dev_local_pairing_links_v1 WHERE environment=?1 AND id=?2",
            params![self.environment.to_string(), id.to_string()],
        )?;
        Ok(changed == 1)
    }

    /// Redemption removes the exact live credential in the same transaction
    /// as caller-supplied SQLite session persistence. Callback must do only DB
    /// work on this transaction and must not publish a session before commit.
    /// Both eligibility and managed policy must be checked by the trusted
    /// caller; cookie issuance and nonces remain outside this fixture seam.
    pub(super) fn redeem<T>(
        &mut self,
        credential: &str,
        policy_permits_local_pairing: bool,
        now: i64,
        persist: impl FnOnce(&Transaction<'_>, LocalPairingGrant) -> Result<T>,
    ) -> Result<T> {
        if !policy_permits_local_pairing || now <= 0 || credential.len() != 43 {
            return Err(PairingError::Refused);
        }
        let raw = URL_SAFE_NO_PAD
            .decode(credential)
            .map_err(|_| PairingError::Refused)?;
        let raw: [u8; 32] = raw.try_into().map_err(|_| PairingError::Refused)?;
        if URL_SAFE_NO_PAD.encode(raw) != credential {
            return Err(PairingError::Refused);
        }
        let digest = digest(self.environment, &raw);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mask = tx
            .query_row(
                "DELETE FROM dev_local_pairing_links_v1
                 WHERE environment=?1 AND credential_digest=?2
                   AND created_at<=?3 AND expires_at>?3 RETURNING scope_mask",
                params![self.environment.to_string(), &digest[..], now],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .ok_or(PairingError::Refused)?;
        let scopes = match mask {
            1 => vec![READ],
            3 => vec![READ, OPERATE],
            _ => return Err(PairingError::Refused),
        };
        let result = persist(&tx, LocalPairingGrant { scopes })?;
        tx.commit()?;
        Ok(result)
    }
}

fn require_owner(owner: &LocalPairingOwner<'_>) -> Result<()> {
    if owner.policy_permits_local_pairing && owner.scopes.contains(&ACCESS) {
        Ok(())
    } else {
        Err(PairingError::Refused)
    }
}

fn scope_mask(scopes: &[&str]) -> Result<i64> {
    match scopes {
        [READ] => Ok(1),
        [READ, OPERATE] | [OPERATE, READ] => Ok(3),
        _ => Err(PairingError::Refused),
    }
}

fn digest(environment: Uuid, raw: &[u8; 32]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"t3-dev-local-pairing-v1\0");
    hash.update(environment.as_bytes());
    hash.update(raw);
    hash.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: LocalPairingOwner<'static> = LocalPairingOwner {
        scopes: &[ACCESS, READ, OPERATE],
        policy_permits_local_pairing: true,
    };

    #[test]
    fn local_pairing_survives_reopen_and_consumes_once_on_session_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pairing.sqlite");
        let mut conn = Connection::open(&path).unwrap();
        let env = Uuid::new_v4();
        let link = LocalPairingLedger::open_opt_in_fixture(&mut conn, env)
            .unwrap()
            .issue(&OWNER, &[OPERATE, READ], 100)
            .unwrap();
        assert_eq!(link.expires_at_unix, 700);
        let stored: Vec<u8> = conn
            .query_row(
                "SELECT credential_digest FROM dev_local_pairing_links_v1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored.len(), 32);
        assert_ne!(stored, URL_SAFE_NO_PAD.decode(&link.credential).unwrap());
        drop(conn);

        let mut conn = Connection::open(path).unwrap();
        let mut ledger = LocalPairingLedger::open_opt_in_fixture(&mut conn, env).unwrap();
        assert!(
            ledger
                .redeem(&link.credential, true, 110, |_, _| Err::<(), _>(
                    PairingError::Unavailable
                ))
                .is_err()
        );
        let grant = ledger.redeem(&link.credential, true, 110, |tx, grant| {
            tx.execute_batch("CREATE TABLE fixture_session (id INTEGER); INSERT INTO fixture_session VALUES (1)")?;
            Ok(grant)
        }).unwrap();
        assert_eq!(grant.scopes, vec![READ, OPERATE]);
        assert!(
            ledger
                .redeem::<()>(&link.credential, true, 111, |_, _| panic!(
                    "reused credential"
                ))
                .is_err()
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM fixture_session", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn local_pairing_rejects_privilege_escalation_cross_environment_revoked_and_expired() {
        let mut conn = Connection::open_in_memory().unwrap();
        let env = Uuid::new_v4();
        let mut ledger = LocalPairingLedger::open_opt_in_fixture(&mut conn, env).unwrap();
        let read_only = LocalPairingOwner {
            scopes: &[ACCESS, READ],
            policy_permits_local_pairing: true,
        };
        let blocked = LocalPairingOwner {
            scopes: OWNER.scopes,
            policy_permits_local_pairing: false,
        };
        for (owner, scopes) in [
            (&OWNER, &[READ, ACCESS][..]),
            (&OWNER, &[READ, READ]),
            (&read_only, &[READ, OPERATE]),
            (&blocked, &[READ]),
        ] {
            assert!(ledger.issue(owner, scopes, 100).is_err());
        }
        let link = ledger.issue(&OWNER, &[READ], 100).unwrap();
        let expired = ledger.issue(&OWNER, &[READ], 101).unwrap();
        assert!(ledger.revoke(&blocked, link.id).is_err());
        assert!(
            ledger
                .redeem::<()>(&link.credential, false, 110, |_, _| panic!(
                    "policy revoked"
                ))
                .is_err()
        );
        {
            let mut foreign =
                LocalPairingLedger::open_opt_in_fixture(&mut conn, Uuid::new_v4()).unwrap();
            assert!(!foreign.revoke(&OWNER, link.id).unwrap());
            assert!(
                foreign
                    .redeem::<()>(&link.credential, true, 110, |_, _| panic!(
                        "foreign credential"
                    ))
                    .is_err()
            );
        }
        let mut ledger = LocalPairingLedger::open_opt_in_fixture(&mut conn, env).unwrap();
        assert!(ledger.revoke(&OWNER, link.id).unwrap());
        assert!(!ledger.revoke(&OWNER, link.id).unwrap());
        for key in [&link.credential, &expired.credential] {
            assert!(
                ledger
                    .redeem::<()>(key, true, 701, |_, _| panic!("revoked/expired credential"))
                    .is_err()
            );
        }
    }
}
