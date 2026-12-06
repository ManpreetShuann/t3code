//! Explicit persistence of an unsent preview draft. No caller of this module
//! runs a provider, sends chat, imports settings, or changes receipt history.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ProjectStore, StoreError, valid_id};

const MAX_TEXT_BYTES: usize = 512;

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComposerDraft {
    pub text: String,
    pub revision: String,
}

impl ProjectStore {
    /// Return an explicit draft (if present) for one exact thread. Authenticated
    /// preview scope is the caller's responsibility. Archived reads are allowed.
    pub fn composer_draft(&self, thread_id: &str) -> Result<Option<ComposerDraft>, StoreError> {
        validate_ids(thread_id, None)?;
        let conn = self.connect(true)?;
        load(&conn, thread_id).map(|(_, draft)| draft)
    }

    /// Change a draft only if its exact predecessor is still current. A null
    /// predecessor means the caller observed no saved draft. Preserve literal
    /// text (including leading/trailing whitespace) without normalizing it.
    pub fn save_composer_draft(
        &self,
        thread_id: &str,
        expected_revision: Option<&str>,
        text: &str,
    ) -> Result<ComposerDraft, StoreError> {
        validate_ids(thread_id, expected_revision)?;
        if !valid_text(text) {
            return Err(StoreError::Invalid);
        }
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let draft = require_writable(&tx, thread_id, expected_revision)?;
        if let Some(draft) = draft
            && draft.text == text
        {
            return Ok(draft);
        }
        let revision = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO native_composer_drafts (thread_id, text, revision) VALUES (?1, ?2, ?3)
             ON CONFLICT(thread_id) DO UPDATE SET text = excluded.text, revision = excluded.revision",
            params![thread_id, text, revision],
        )?;
        tx.commit()?;
        Ok(ComposerDraft {
            text: text.to_owned(),
            revision,
        })
    }

    /// Explicitly discard the exact current draft. Clearing absent state is
    /// idempotent only when the caller also expected absence.
    pub fn clear_composer_draft(
        &self,
        thread_id: &str,
        expected_revision: Option<&str>,
    ) -> Result<(), StoreError> {
        validate_ids(thread_id, expected_revision)?;
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if require_writable(&tx, thread_id, expected_revision)?.is_some() {
            tx.execute(
                "DELETE FROM native_composer_drafts WHERE thread_id = ?1",
                [thread_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn validate_ids(thread_id: &str, expected: Option<&str>) -> Result<(), StoreError> {
    if !valid_id(thread_id) || expected.is_some_and(|revision| !valid_id(revision)) {
        return Err(StoreError::Invalid);
    }
    Ok(())
}

fn valid_text(text: &str) -> bool {
    // Match project chat's byte and character restrictions while allowing
    // unsent whitespace-only text. Empty text uses explicit clear instead.
    !text.is_empty()
        && text.len() <= MAX_TEXT_BYTES
        && !text.chars().any(|c| {
            (c.is_control() && !matches!(c, '\n' | '\t'))
                || matches!(
                    c,
                    '\u{061c}' | '\u{200e}' | '\u{200f}'
                        | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
}

fn load(conn: &Connection, thread_id: &str) -> Result<(bool, Option<ComposerDraft>), StoreError> {
    let (archived, text, revision): (bool, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT archived_sequence IS NOT NULL, text, revision FROM threads
             LEFT JOIN native_composer_drafts ON threads.id = native_composer_drafts.thread_id
             WHERE threads.id = ?1",
            [thread_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or(StoreError::NotFound)?;
    let draft = match (text, revision) {
        (None, None) => None,
        (Some(text), Some(revision)) if valid_text(&text) && valid_id(&revision) => {
            Some(ComposerDraft { text, revision })
        }
        _ => return Err(StoreError::Storage),
    };
    Ok((archived, draft))
}

fn require_writable(
    conn: &Connection,
    thread_id: &str,
    expected: Option<&str>,
) -> Result<Option<ComposerDraft>, StoreError> {
    let (archived, draft) = load(conn, thread_id)?;
    if archived || draft.as_ref().map(|draft| draft.revision.as_str()) != expected {
        return Err(StoreError::Conflict);
    }
    Ok(draft)
}

/// Called within the same archive/restore catalog transaction. This preserves
/// text but prevents a pre-archive writer replaying a stale observed revision
/// once the thread is active again. A replayed catalog receipt skips this.
pub(super) fn invalidate_revision(conn: &Connection, thread_id: &str) -> Result<(), StoreError> {
    let revision = Uuid::new_v4().to_string();
    conn.execute(
        "UPDATE native_composer_drafts SET revision = ?2 WHERE thread_id = ?1",
        params![thread_id, revision],
    )?;
    Ok(())
}

pub(super) fn migrate(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE native_composer_drafts (
            thread_id TEXT PRIMARY KEY NOT NULL REFERENCES threads(id),
            text TEXT NOT NULL CHECK (length(CAST(text AS BLOB)) BETWEEN 1 AND 512),
            revision TEXT NOT NULL UNIQUE CHECK (length(revision) = 36)
        ) STRICT, WITHOUT ROWID;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove_table_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("DROP TABLE native_composer_drafts;")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::fixture_acp_peer::{FixtureModel, FixtureProfile};

    use super::{
        super::{COMPOSER_PREFERENCES_VERSION, Command, ComposerPreferences, Receipt},
        *,
    };

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    fn add_thread(store: &ProjectStore) -> String {
        let project_id = id();
        let thread_id = id();
        store
            .dispatch(Command::ProjectCreate {
                command_id: id(),
                project_id: project_id.clone(),
                title: "Generated project".into(),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadCreate {
                command_id: id(),
                project_id,
                thread_id: thread_id.clone(),
                title: "Generated thread".into(),
            })
            .unwrap();
        thread_id
    }

    #[test]
    fn compare_and_swap_survives_restart_and_never_changes_catalog_or_chat() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let thread = add_thread(&store);
        let sibling = add_thread(&store);
        let before = store.snapshot_with_dates().unwrap();
        assert!(store.composer_draft(&thread).unwrap().is_none());
        let literal = "  preview\t Café\n ";
        let old = store.save_composer_draft(&thread, None, literal).unwrap();
        assert_eq!(old.text, literal);
        assert!(valid_id(&old.revision));
        assert!(store.composer_draft(&sibling).unwrap().is_none());
        assert!(matches!(
            store.save_composer_draft(&thread, None, "lost update"),
            Err(StoreError::Conflict)
        ));
        let same = store
            .save_composer_draft(&thread, Some(&old.revision), literal)
            .unwrap();
        assert_eq!(same.revision, old.revision);
        drop(store);

        let store = ProjectStore::open(state.path()).unwrap();
        assert!(store.composer_draft(&thread).unwrap() == Some(old.clone()));
        let new = store
            .save_composer_draft(&thread, Some(&old.revision), "new")
            .unwrap();
        assert_ne!(new.revision, old.revision);
        assert_eq!(
            store.clear_composer_draft(&thread, Some(&old.revision)),
            Err(StoreError::Conflict)
        );
        assert!(matches!(
            store.save_composer_draft(&thread, Some(&old.revision), "new"),
            Err(StoreError::Conflict)
        ));
        store
            .clear_composer_draft(&thread, Some(&new.revision))
            .unwrap();
        assert_eq!(store.clear_composer_draft(&thread, None), Ok(()));
        assert!(store.composer_draft(&thread).unwrap().is_none());
        assert_eq!(store.snapshot_with_dates().unwrap(), before);
        assert!(store.chat_history(&thread, None).unwrap().turns.is_empty());
    }

    #[test]
    fn archive_and_restore_keep_text_but_expire_previous_cas() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let thread = add_thread(&store);
        let old = store
            .save_composer_draft(&thread, None, "generated only")
            .unwrap();
        let command = id();
        let archive = || Command::ThreadArchive {
            command_id: command.clone(),
            thread_id: thread.clone(),
        };
        assert_eq!(store.dispatch(archive()), Ok(Receipt { sequence: 3 }));
        let archived = store.composer_draft(&thread).unwrap().unwrap();
        assert_eq!(archived.text, old.text);
        assert_ne!(archived.revision, old.revision);
        assert_eq!(
            store.clear_composer_draft(&thread, Some(&archived.revision)),
            Err(StoreError::Conflict)
        );
        assert!(matches!(
            store.save_composer_draft(&thread, Some(&archived.revision), "edit"),
            Err(StoreError::Conflict)
        ));
        store
            .dispatch(Command::ThreadUnarchive {
                command_id: id(),
                thread_id: thread.clone(),
            })
            .unwrap();
        let fresh = store.composer_draft(&thread).unwrap().unwrap();
        assert_eq!(fresh.text, old.text);
        assert_ne!(fresh.revision, archived.revision);
        assert_eq!(store.dispatch(archive()), Ok(Receipt { sequence: 3 }));
        assert!(store.composer_draft(&thread).unwrap() == Some(fresh.clone()));
        assert_eq!(
            store.clear_composer_draft(&thread, Some(&old.revision)),
            Err(StoreError::Conflict)
        );
        store
            .clear_composer_draft(&thread, Some(&fresh.revision))
            .unwrap();
    }

    #[test]
    fn v9_migration_preserves_preferences_and_literal_draft_boundaries() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let thread = add_thread(&store);
        let preferences = ComposerPreferences {
            profile: FixtureProfile::CurrentResume,
            model: FixtureModel::Baseline,
            mode: crate::fixture_acp_peer::FixtureMode::Selected,
        };
        store
            .save_composer_preferences(&thread, preferences)
            .unwrap();
        let before = store.snapshot_with_dates().unwrap();
        let conn = store.connect(true).unwrap();
        super::super::project_workspace::remove_identity_for_migration_test(&conn).unwrap();
        remove_table_for_migration_test(&conn).unwrap();
        conn.pragma_update(None, "user_version", COMPOSER_PREFERENCES_VERSION)
            .unwrap();
        drop(conn);
        drop(store);

        let store = ProjectStore::open(state.path()).unwrap();
        assert_eq!(store.composer_preferences(&thread), Ok(preferences));
        assert_eq!(store.snapshot_with_dates().unwrap(), before);
        assert!(store.composer_draft(&thread).unwrap().is_none());
        assert!(matches!(
            store.composer_draft(&id()),
            Err(StoreError::NotFound)
        ));
        assert!(matches!(
            store.save_composer_draft(&id(), None, "draft"),
            Err(StoreError::NotFound)
        ));
        assert!(matches!(
            store.save_composer_draft(&thread, Some("bad"), "draft"),
            Err(StoreError::Invalid)
        ));
        for bad in ["", "bad\u{202e}", "bad\u{1b}", &"é".repeat(257)] {
            assert!(matches!(
                store.save_composer_draft(&thread, None, bad),
                Err(StoreError::Invalid)
            ));
        }
        let bounded = "é".repeat(256);
        let saved = store.save_composer_draft(&thread, None, &bounded).unwrap();
        assert_eq!(saved.text, bounded);
        assert_eq!(
            store
                .save_composer_draft(&thread, Some(&saved.revision), "\t \n")
                .unwrap()
                .text,
            "\t \n"
        );
    }
}
