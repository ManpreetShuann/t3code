//! The native catalog's local appearance preference, separate from existing
//! T3 settings, environment appearance, and the catalog event sequence.

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{ProjectStore, StoreError};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AppearancePreference {
    Dark,
    Light,
    System,
}

impl AppearancePreference {
    fn value(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::System => "system",
        }
    }
}

impl ProjectStore {
    /// None means this catalog has no explicit preference. It does not write
    /// a default or infer a theme from how the process or OS is running.
    pub fn appearance_preference(&self) -> Result<Option<AppearancePreference>, StoreError> {
        let conn = self.connect(true)?;
        let value: Option<String> = conn
            .query_row(
                "SELECT mode FROM native_catalog_appearance WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        value
            .as_deref()
            .map(|mode| match mode {
                "dark" => Ok(AppearancePreference::Dark),
                "light" => Ok(AppearancePreference::Light),
                "system" => Ok(AppearancePreference::System),
                _ => Err(StoreError::Storage),
            })
            .transpose()
    }

    /// An explicit selection, including System, persists locally. Repeating
    /// the same selection does not change the row or create catalog receipts.
    pub fn save_appearance_preference(&self, mode: AppearancePreference) -> Result<(), StoreError> {
        self.connect(true)?.execute(
            "INSERT INTO native_catalog_appearance (id, mode) VALUES (1, ?1)
             ON CONFLICT (id) DO UPDATE SET mode = excluded.mode
             WHERE native_catalog_appearance.mode <> excluded.mode",
            [mode.value()],
        )?;
        Ok(())
    }
}

pub(super) fn migrate(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE native_catalog_appearance (
             id INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
             mode TEXT NOT NULL CHECK (mode IN ('dark', 'light', 'system'))
         ) STRICT, WITHOUT ROWID;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove_table_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("DROP TABLE native_catalog_appearance;")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        super::{Command, PROJECT_WORKSPACE_VERSION},
        *,
    };

    #[test]
    fn empty_defaults_remain_unset_and_explicit_modes_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(store.appearance_preference(), Ok(None));
        let before = store.snapshot().unwrap();
        for (mode, tag) in [
            (AppearancePreference::Dark, "dark"),
            (AppearancePreference::Light, "light"),
            (AppearancePreference::System, "system"),
        ] {
            store.save_appearance_preference(mode).unwrap();
            store.save_appearance_preference(mode).unwrap();
            assert_eq!(store.appearance_preference(), Ok(Some(mode)));
            assert_eq!(serde_json::to_value(mode).unwrap(), tag);
            assert_eq!(store.snapshot().unwrap(), before);
        }
        let conn = store.connect(true).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM native_catalog_appearance",
                [],
                |row| row.get::<_, u8>(0)
            )
            .unwrap(),
            1
        );
        assert!(
            conn.execute(
                "INSERT INTO native_catalog_appearance VALUES (2, 'dark')",
                []
            )
            .is_err()
        );
        assert!(
            conn.execute("UPDATE native_catalog_appearance SET mode = 'other'", [])
                .is_err()
        );
        drop(conn);
        drop(store);
        let store = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(
            store.appearance_preference(),
            Ok(Some(AppearancePreference::System))
        );
        assert_eq!(store.snapshot().unwrap(), before);
        for not_a_mode in ["null", "true", "\"Dark\"", "\"dark \"", "{}"] {
            assert!(serde_json::from_str::<AppearancePreference>(not_a_mode).is_err());
        }
    }

    #[test]
    fn v7_migration_leaves_catalog_workspace_and_dates_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&state).unwrap();
        std::fs::create_dir(&workspace).unwrap();
        let workspace = std::fs::canonicalize(workspace).unwrap();
        let store = ProjectStore::open(&state).unwrap();
        let project_id = Uuid::new_v4().to_string();
        store
            .dispatch(Command::ProjectCreate {
                command_id: Uuid::new_v4().to_string(),
                project_id: project_id.clone(),
                title: "Generated".into(),
            })
            .unwrap();
        store
            .link_project_workspace(&project_id, &workspace)
            .unwrap();
        let before = store.snapshot_with_dates().unwrap();
        let conn = store.connect(true).unwrap();
        super::super::composer_draft::remove_table_for_migration_test(&conn).unwrap();
        super::super::composer_preferences::remove_table_for_migration_test(&conn).unwrap();
        super::super::project_workspace::remove_identity_for_migration_test(&conn).unwrap();
        remove_table_for_migration_test(&conn).unwrap();
        conn.pragma_update(None, "user_version", PROJECT_WORKSPACE_VERSION)
            .unwrap();
        drop(conn);
        drop(store);

        let store = ProjectStore::open(&state).unwrap();
        assert_eq!(store.appearance_preference(), Ok(None));
        assert_eq!(store.snapshot_with_dates().unwrap(), before);
        assert_eq!(
            store.project_shell(&project_id).unwrap().workspace_root,
            workspace
        );
        store
            .save_appearance_preference(AppearancePreference::Light)
            .unwrap();
        assert_eq!(store.snapshot_with_dates().unwrap(), before);
    }
}
