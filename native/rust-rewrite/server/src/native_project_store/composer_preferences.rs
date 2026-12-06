//! Durable per-thread choices for the opt-in synthetic composer. These are
//! future draft defaults, not a provider session or command receipt.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::fixture_acp_peer::{FixtureMode, FixtureModel, FixtureProfile};

use super::{ProjectStore, StoreError, valid_id};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComposerPreferences {
    pub profile: FixtureProfile,
    pub model: FixtureModel,
    #[serde(default, skip_serializing_if = "FixtureMode::is_default")]
    pub mode: FixtureMode,
}

impl ProjectStore {
    /// An existing active or archived preview thread has a readable
    /// preference. An unset row defaults to fixture choices, without a write.
    pub fn composer_preferences(&self, thread_id: &str) -> Result<ComposerPreferences, StoreError> {
        if !valid_id(thread_id) {
            return Err(StoreError::Invalid);
        }
        let conn = self.connect(true)?;
        let (profile, model, mode): (Option<String>, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT profile, model, mode FROM threads
                 LEFT JOIN native_composer_preferences ON threads.id = native_composer_preferences.thread_id
                 WHERE threads.id = ?1",
                [thread_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        match (profile.as_deref(), model.as_deref(), mode.as_deref()) {
            (None, None, None) => Ok(ComposerPreferences::default()),
            (Some(profile), Some(model), Some(mode)) => Ok(ComposerPreferences {
                mode: FixtureMode::from_storage_name(mode).ok_or(StoreError::Storage)?,
                profile: match profile {
                    "current-new" => FixtureProfile::CurrentNew,
                    "legacy-load" => FixtureProfile::LegacyLoad,
                    "current-resume" => FixtureProfile::CurrentResume,
                    _ => return Err(StoreError::Storage),
                },
                model: match model {
                    "alternate" => FixtureModel::Alternate,
                    "baseline" => FixtureModel::Baseline,
                    _ => return Err(StoreError::Storage),
                },
            }),
            _ => Err(StoreError::Storage),
        }
    }

    /// Persist only this active thread's draft choices. The API caller must
    /// separately gate this to the synthetic preview. In-flight requests and
    /// their exact command receipts are never updated by these settings.
    pub fn save_composer_preferences(
        &self,
        thread_id: &str,
        preferences: ComposerPreferences,
    ) -> Result<(), StoreError> {
        if !valid_id(thread_id) {
            return Err(StoreError::Invalid);
        }
        let profile = match preferences.profile {
            FixtureProfile::CurrentNew => "current-new",
            FixtureProfile::LegacyLoad => "legacy-load",
            FixtureProfile::CurrentResume => "current-resume",
        };
        let model = match preferences.model {
            FixtureModel::Alternate => "alternate",
            FixtureModel::Baseline => "baseline",
        };
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let archived: bool = tx
            .query_row(
                "SELECT archived_sequence IS NOT NULL FROM threads WHERE id = ?1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        if archived {
            return Err(StoreError::Conflict);
        }
        tx.execute(
            "INSERT INTO native_composer_preferences (thread_id, profile, model, mode) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(thread_id) DO UPDATE SET profile = excluded.profile, model = excluded.model, mode = excluded.mode
             WHERE profile <> excluded.profile OR model <> excluded.model OR mode <> excluded.mode",
            params![thread_id, profile, model, preferences.mode.storage_name()],
        )?;
        tx.commit()?;
        Ok(())
    }
}

pub(super) fn migrate(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE native_composer_preferences (
            thread_id TEXT PRIMARY KEY NOT NULL REFERENCES threads(id),
            profile TEXT NOT NULL CHECK (profile IN ('current-new', 'legacy-load', 'current-resume')),
            model TEXT NOT NULL CHECK (model IN ('alternate', 'baseline'))
        ) STRICT, WITHOUT ROWID;",
    )?;
    Ok(())
}

pub(super) fn migrate_mode(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "ALTER TABLE native_composer_preferences ADD COLUMN mode TEXT NOT NULL DEFAULT 'selected'
         CHECK (mode IN ('selected', 'standard'));",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove_table_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("DROP TABLE native_composer_preferences;")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        super::{APPEARANCE_VERSION, AppearancePreference, ChatPreparation, ChatRequest, Command},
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
    fn defaults_are_read_only_saved_scope_is_durable_and_archive_blocks_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let first = add_thread(&store);
        let second = add_thread(&store);
        let before = store.snapshot_with_dates().unwrap();
        let defaults = ComposerPreferences::default();
        let preferences = ComposerPreferences {
            profile: FixtureProfile::LegacyLoad,
            model: FixtureModel::Baseline,
            mode: crate::fixture_acp_peer::FixtureMode::Selected,
        };
        assert_eq!(store.composer_preferences(&first), Ok(defaults));
        let conn = store.connect(true).unwrap();
        let rows = || {
            conn.query_row(
                "SELECT count(*) FROM native_composer_preferences",
                [],
                |r| r.get::<_, u64>(0),
            )
            .unwrap()
        };
        assert_eq!(rows(), 0);
        assert_eq!(
            store.save_composer_preferences(&id(), preferences),
            Err(StoreError::NotFound)
        );
        assert_eq!(
            store.save_composer_preferences("not-an-id", preferences),
            Err(StoreError::Invalid)
        );
        assert_eq!(rows(), 0);
        store
            .save_composer_preferences(&first, preferences)
            .unwrap();
        store
            .save_composer_preferences(&first, preferences)
            .unwrap();
        assert_eq!(rows(), 1);
        assert_eq!(store.composer_preferences(&second), Ok(defaults));
        assert_eq!(store.snapshot_with_dates().unwrap(), before);
        drop(conn);
        drop(store);

        let store = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(store.composer_preferences(&first), Ok(preferences));
        store
            .dispatch(Command::ThreadArchive {
                command_id: id(),
                thread_id: first.clone(),
            })
            .unwrap();
        assert_eq!(
            store.save_composer_preferences(&first, defaults),
            Err(StoreError::Conflict)
        );
        assert_eq!(store.composer_preferences(&first), Ok(preferences));
        store
            .dispatch(Command::ThreadUnarchive {
                command_id: id(),
                thread_id: first.clone(),
            })
            .unwrap();
        assert_eq!(store.composer_preferences(&first), Ok(preferences));
    }

    #[test]
    fn changing_preferences_preserves_exact_existing_turn_request_and_v8_data() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let thread = add_thread(&store);
        store
            .save_appearance_preference(AppearancePreference::Dark)
            .unwrap();
        let request = ChatRequest {
            command_id: id(),
            text: "Generated text".into(),
            profile: FixtureProfile::CurrentNew,
            model: FixtureModel::Alternate,
            mode: crate::fixture_acp_peer::FixtureMode::Selected,
        };
        let ChatPreparation::Pending(generation) = store.prepare_chat(&thread, &request).unwrap()
        else {
            panic!("generated turn must be new");
        };
        let completed = store
            .commit_chat(&thread, &request, "Generated reply", generation)
            .unwrap();
        let catalog = store.snapshot_with_dates().unwrap();
        let conn = store.connect(true).unwrap();
        super::super::composer_draft::remove_table_for_migration_test(&conn).unwrap();
        super::super::project_workspace::remove_identity_for_migration_test(&conn).unwrap();
        remove_table_for_migration_test(&conn).unwrap();
        conn.pragma_update(None, "user_version", APPEARANCE_VERSION)
            .unwrap();
        drop(conn);
        drop(store);

        let store = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(
            store.appearance_preference(),
            Ok(Some(AppearancePreference::Dark))
        );
        assert_eq!(
            store.composer_preferences(&thread),
            Ok(ComposerPreferences::default())
        );
        let prefs = ComposerPreferences {
            profile: FixtureProfile::CurrentResume,
            model: FixtureModel::Baseline,
            mode: crate::fixture_acp_peer::FixtureMode::Selected,
        };
        store.save_composer_preferences(&thread, prefs).unwrap();
        assert_eq!(
            store.prepare_chat(&thread, &request),
            Ok(ChatPreparation::Replay(completed))
        );
        let mut conflicting = request;
        conflicting.profile = prefs.profile;
        assert_eq!(
            store.prepare_chat(&thread, &conflicting),
            Err(StoreError::Conflict)
        );
        assert_eq!(store.snapshot_with_dates().unwrap(), catalog);
    }

    #[test]
    fn wire_requires_both_exact_fixture_enums() {
        assert_eq!(
            serde_json::to_value(ComposerPreferences::default()).unwrap(),
            serde_json::json!({
                "profile": "current-new", "model": "alternate"
            })
        );
        for invalid in [
            r#"{"profile":"current-new"}"#,
            r#"{"profile":"current-new","model":null}"#,
            r#"{"profile":"current-new","model":"baseline","secret":null}"#,
            r#"{"profile":"live","model":"baseline"}"#,
            r#"{"profile":"current-new","profile":"legacy-load","model":"alternate"}"#,
        ] {
            assert!(serde_json::from_str::<ComposerPreferences>(invalid).is_err());
        }
    }
}
