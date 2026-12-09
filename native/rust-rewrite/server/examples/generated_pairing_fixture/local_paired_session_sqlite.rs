//! Opt-in generated paired sessions. Never authenticates the owner or grants
//! generic browser authorization. Use a separate cookie and explicit read lane.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::local_pairing_sqlite::{
    IssuedPairing, LocalPairingLedger, LocalPairingOwner, PairingError,
};

const READ: &str = "orchestration:read";
const TTL: i64 = 600;
const MAX_SESSIONS: i64 = 8;
// Last ordinary RFC3339 UTC second (year 9999).
const MAX_WIRE_SECOND: i64 = 253_402_300_799;
type Result<T> = std::result::Result<T, PairingError>;

#[derive(Clone, Copy)]
pub(super) struct PairedFixtureEpoch {
    pub(super) environment: Uuid,
    pub(super) owner_epoch: Uuid,
    /// Must come from the live owner session, not a request or persisted wall time.
    pub(super) owner_deadline_unix: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct PairedReadSession {
    pub(super) id: Uuid,
    pub(super) expires_at_unix: i64,
}

/// Deliberately no Debug/Clone/Serialize. Publish the cookie only after commit.
pub(super) struct RedeemedPairedSession {
    pub(super) session: PairedReadSession,
    pub(super) cookie: String,
}

pub(super) struct PairedFixtureStore<'a> {
    conn: &'a mut Connection,
    epoch: PairedFixtureEpoch,
}

impl<'a> PairedFixtureStore<'a> {
    /// Only an explicitly enrolled generated caller may invoke this seam, after
    /// local/Host/Origin checks and reading the real owner epoch/deadline/policy.
    /// All links in this environment must be issued via this wrapper exclusively.
    pub(super) fn open(
        conn: &'a mut Connection,
        epoch: PairedFixtureEpoch,
        now: i64,
    ) -> Result<Self> {
        epoch.require_live(now)?;
        LocalPairingLedger::open_opt_in_fixture(conn, epoch.environment)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS dev_local_paired_epochs_v1(
               environment TEXT PRIMARY KEY, owner_epoch TEXT NOT NULL
             ) STRICT;
             CREATE TABLE IF NOT EXISTS dev_local_paired_sessions_v1(
               environment TEXT NOT NULL, owner_epoch TEXT NOT NULL,
               session_id TEXT NOT NULL, cookie_digest BLOB NOT NULL UNIQUE CHECK(length(cookie_digest)=32),
               created_at INTEGER NOT NULL CHECK(created_at>0),
               expires_at INTEGER NOT NULL CHECK(expires_at>created_at),
               PRIMARY KEY(environment,owner_epoch,session_id)
             ) STRICT;",
        )?;
        let env = epoch.environment.to_string();
        let owner = epoch.owner_epoch.to_string();
        let binding: Option<String> = tx
            .query_row(
                "SELECT owner_epoch FROM dev_local_paired_epochs_v1 WHERE environment=?1",
                [&env],
                |row| row.get(0),
            )
            .optional()?;
        match binding {
            Some(existing) if existing == owner => {}
            Some(_) => return Err(PairingError::Refused),
            None => {
                let unbound_links: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM dev_local_pairing_links_v1 WHERE environment=?1)",
                    [&env],
                    |row| row.get(0),
                )?;
                if unbound_links {
                    return Err(PairingError::Refused);
                }
                tx.execute(
                    "INSERT INTO dev_local_paired_epochs_v1(environment,owner_epoch) VALUES (?1,?2)",
                    params![env, owner],
                )?;
            }
        }
        tx.commit()?;
        Ok(Self { conn, epoch })
    }

    /// Resume the existing exact owner generation with a freshly sampled live
    /// deadline. No DDL, table creation, or writes on this request path.
    pub(super) fn resume(
        conn: &'a mut Connection,
        epoch: PairedFixtureEpoch,
        now: i64,
    ) -> Result<Self> {
        epoch.require_live(now)?;
        let bound: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM dev_local_paired_epochs_v1
              WHERE environment=?1 AND owner_epoch=?2)",
            params![epoch.environment.to_string(), epoch.owner_epoch.to_string()],
            |row| row.get(0),
        )?;
        if !bound {
            return Err(PairingError::Refused);
        }
        Ok(Self { conn, epoch })
    }

    pub(super) fn issue_read_link(
        &mut self,
        owner: &LocalPairingOwner<'_>,
        now: i64,
    ) -> Result<IssuedPairing> {
        self.epoch.require_live(now)?;
        // The existing ledger issues an exact fixed lifetime. Refuse to
        // advertise a longer validity than the trusted owner currently has.
        if now
            .checked_add(TTL)
            .filter(|v| *v <= self.epoch.owner_deadline_unix)
            .is_none()
        {
            return Err(PairingError::Refused);
        }
        LocalPairingLedger::open_opt_in_fixture(self.conn, self.epoch.environment)?.issue(
            owner,
            &[READ],
            now,
        )
    }

    /// Delete only an unredeemed owner-authored link; redeemed sessions persist.
    pub(super) fn revoke_read_link(
        &mut self,
        owner: &LocalPairingOwner<'_>,
        id: Uuid,
        now: i64,
    ) -> Result<bool> {
        self.epoch.require_live(now)?;
        LocalPairingLedger::open_opt_in_fixture(self.conn, self.epoch.environment)?
            .revoke(owner, id)
    }

    pub(super) fn redeem_read(
        &mut self,
        credential: &str,
        policy_permits_local_pairing: bool,
        now: i64,
    ) -> Result<RedeemedPairedSession> {
        self.epoch.require_live(now)?;
        let expires_at = now
            .checked_add(TTL)
            .map(|limit| limit.min(self.epoch.owner_deadline_unix))
            .filter(|limit| *limit > now)
            .ok_or(PairingError::Refused)?;
        let mut raw = [0_u8; 32];
        getrandom::fill(&mut raw).map_err(|_| PairingError::Unavailable)?;
        let id = Uuid::new_v4();
        if id == self.epoch.owner_epoch {
            return Err(PairingError::Unavailable);
        }
        let env = self.epoch.environment.to_string();
        let owner = self.epoch.owner_epoch.to_string();
        let digest = cookie_digest(self.epoch, &raw);
        LocalPairingLedger::open_opt_in_fixture(self.conn, self.epoch.environment)?
            .redeem(credential, policy_permits_local_pairing, now, move |tx, grant| {
                if grant.scopes != [READ] {
                    return Err(PairingError::Refused);
                }
                tx.execute(
                    "DELETE FROM dev_local_paired_sessions_v1
                     WHERE environment=?1 AND owner_epoch=?2 AND expires_at<=?3",
                    params![env, owner, now],
                )?;
                let active: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM dev_local_paired_sessions_v1 WHERE environment=?1 AND owner_epoch=?2",
                    params![env, owner], |row| row.get(0),
                )?;
                if active >= MAX_SESSIONS {
                    return Err(PairingError::Refused);
                }
                tx.execute(
                    "INSERT INTO dev_local_paired_sessions_v1
                     (environment,owner_epoch,session_id,cookie_digest,created_at,expires_at)
                     VALUES (?1,?2,?3,?4,?5,?6)",
                    params![env,owner,id.to_string(), &digest[..],now,expires_at],
                )?;
                Ok(RedeemedPairedSession {
                    session: PairedReadSession { id, expires_at_unix: expires_at },
                    cookie: URL_SAFE_NO_PAD.encode(raw),
                })
            })
    }

    /// A successful result grants only the explicitly paired read role. Callers
    /// must supply a fresh live owner witness, and must not fall through to owner auth.
    pub(super) fn lookup_read(
        &self,
        cookie: &str,
        policy_permits_local_pairing: bool,
        now: i64,
    ) -> Result<Option<PairedReadSession>> {
        self.epoch.require_live(now)?;
        if !policy_permits_local_pairing {
            return Err(PairingError::Refused);
        }
        if cookie.len() != 43 {
            return Ok(None);
        }
        let Some(raw) = URL_SAFE_NO_PAD
            .decode(cookie)
            .ok()
            .and_then(|raw| <[u8; 32]>::try_from(raw).ok())
        else {
            return Ok(None);
        };
        if URL_SAFE_NO_PAD.encode(raw) != cookie {
            return Ok(None);
        }
        let digest = cookie_digest(self.epoch, &raw);
        let found: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT session_id, expires_at FROM dev_local_paired_sessions_v1
             WHERE environment=?1 AND owner_epoch=?2 AND cookie_digest=?3
               AND created_at<=?4 AND expires_at>?4",
                params![
                    self.epoch.environment.to_string(),
                    self.epoch.owner_epoch.to_string(),
                    &digest[..],
                    now
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        found
            .map(|(id, expiry)| {
                let uuid = Uuid::parse_str(&id).map_err(|_| PairingError::Unavailable)?;
                if uuid.to_string() != id
                    || uuid.get_version_num() != 4
                    || uuid == self.epoch.owner_epoch
                {
                    return Err(PairingError::Unavailable);
                }
                Ok(PairedReadSession {
                    id: uuid,
                    expires_at_unix: expiry.min(self.epoch.owner_deadline_unix),
                })
            })
            .transpose()
    }

    /// Distinct from link revocation; never changes owner authentication.
    #[cfg(test)]
    pub(super) fn revoke_paired_session(
        &mut self,
        owner: &LocalPairingOwner<'_>,
        id: Uuid,
        now: i64,
    ) -> Result<bool> {
        self.epoch.require_live(now)?;
        if !owner.policy_permits_local_pairing
            || !owner.scopes.contains(&"access:write")
            || id.is_nil()
            || id == self.epoch.owner_epoch
        {
            return Err(PairingError::Refused);
        }
        Ok(self.conn.execute(
            "DELETE FROM dev_local_paired_sessions_v1
             WHERE environment=?1 AND owner_epoch=?2 AND session_id=?3",
            params![
                self.epoch.environment.to_string(),
                self.epoch.owner_epoch.to_string(),
                id.to_string()
            ],
        )? == 1)
    }
}

impl PairedFixtureEpoch {
    fn require_live(self, now: i64) -> Result<()> {
        if now <= 0
            || self.owner_deadline_unix > MAX_WIRE_SECOND
            || self.owner_deadline_unix <= now
            || self.environment.is_nil()
            || self.owner_epoch.is_nil()
        {
            Err(PairingError::Refused)
        } else {
            Ok(())
        }
    }
}

fn cookie_digest(epoch: PairedFixtureEpoch, raw: &[u8; 32]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"t3-dev-local-paired-session-v1\0");
    hash.update(epoch.environment.as_bytes());
    hash.update(epoch.owner_epoch.as_bytes());
    hash.update(raw);
    hash.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: LocalPairingOwner<'static> = LocalPairingOwner {
        scopes: &["access:write", READ],
        policy_permits_local_pairing: true,
    };

    fn epoch() -> PairedFixtureEpoch {
        PairedFixtureEpoch {
            environment: Uuid::new_v4(),
            owner_epoch: Uuid::new_v4(),
            owner_deadline_unix: 1400,
        }
    }

    #[test]
    fn paired_read_cookie_has_separate_identity_and_revoke_protocol() {
        let mut conn = Connection::open_in_memory().unwrap();
        let e = epoch();
        let mut store = PairedFixtureStore::open(&mut conn, e, 100).unwrap();
        let link = store.issue_read_link(&OWNER, 100).unwrap();
        assert!(store.redeem_read(&link.credential, false, 130).is_err());
        let got = store.redeem_read(&link.credential, true, 130).unwrap();
        assert_eq!(got.session.expires_at_unix, 730);
        assert_ne!(got.session.id, e.owner_epoch);
        assert_ne!(got.cookie, link.credential);
        assert!(store.redeem_read(&link.credential, true, 130).is_err());
        assert!(!store.revoke_read_link(&OWNER, link.id, 130).unwrap());
        assert_eq!(
            store.lookup_read(&got.cookie, true, 131).unwrap(),
            Some(got.session)
        );
        assert!(
            store
                .lookup_read(&link.credential, true, 131)
                .unwrap()
                .is_none()
        );
        assert!(store.lookup_read(&got.cookie, true, 730).unwrap().is_none());
        assert!(
            store
                .revoke_paired_session(&OWNER, e.owner_epoch, 131)
                .is_err()
        );
        let session = store.lookup_read(&got.cookie, true, 131).unwrap().unwrap();
        assert!(
            store
                .revoke_paired_session(&OWNER, session.id, 131)
                .unwrap()
        );
        assert!(
            !store
                .revoke_paired_session(&OWNER, session.id, 131)
                .unwrap()
        );
        assert!(store.lookup_read(&got.cookie, true, 131).unwrap().is_none());
    }

    #[test]
    fn paired_epoch_is_immutable_and_unbound_old_links_are_refused() {
        let mut conn = Connection::open_in_memory().unwrap();
        let e = epoch();
        let mut store = PairedFixtureStore::open(&mut conn, e, 100).unwrap();
        let link = store.issue_read_link(&OWNER, 100).unwrap();
        let got = store.redeem_read(&link.credential, true, 140).unwrap();
        let mut other = PairedFixtureStore::open(&mut conn, epoch(), 140).unwrap();
        assert!(other.lookup_read(&got.cookie, true, 141).unwrap().is_none());
        assert!(
            !other
                .revoke_paired_session(&OWNER, got.session.id, 141)
                .unwrap()
        );
        assert!(
            PairedFixtureStore::open(
                &mut conn,
                PairedFixtureEpoch {
                    owner_epoch: Uuid::new_v4(),
                    ..e
                },
                141
            )
            .is_err()
        );
        let unbound = epoch();
        let _old = LocalPairingLedger::open_opt_in_fixture(&mut conn, unbound.environment)
            .unwrap()
            .issue(&OWNER, &[READ], 101)
            .unwrap();
        assert!(PairedFixtureStore::open(&mut conn, unbound, 141).is_err());
        let store = PairedFixtureStore::resume(&mut conn, e, 141).unwrap();
        assert!(store.lookup_read(&got.cookie, true, 141).unwrap().is_some());
        assert!(store.lookup_read(&got.cookie, true, 1400).is_err());
    }

    #[test]
    fn paired_session_capacity_rolls_back_link_consumption() {
        let mut conn = Connection::open_in_memory().unwrap();
        let e = epoch();
        let mut store = PairedFixtureStore::open(&mut conn, e, 100).unwrap();
        let mut first = None;
        for _ in 0..MAX_SESSIONS {
            let link = store.issue_read_link(&OWNER, 100).unwrap();
            let got = store.redeem_read(&link.credential, true, 130).unwrap();
            first.get_or_insert(got.session.id);
        }
        let link = store.issue_read_link(&OWNER, 100).unwrap();
        assert!(store.redeem_read(&link.credential, true, 130).is_err());
        assert!(
            store
                .revoke_paired_session(&OWNER, first.unwrap(), 130)
                .unwrap()
        );
        assert!(store.redeem_read(&link.credential, true, 130).is_ok());
    }
}
