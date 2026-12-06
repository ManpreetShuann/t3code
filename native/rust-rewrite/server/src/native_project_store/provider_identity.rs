//! Internal references for explicitly admitted provider sessions. No provider
//! launches, account secrets, upstream IDs, or workspace paths are stored here.

use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use super::{ProjectStore, StoreError, safe_title_characters, valid_id};

#[derive(Clone, Eq, PartialEq)]
pub struct ProviderInstanceKey(String);

impl ProviderInstanceKey {
    /// Case-sensitive slug syntax for persisted provider instances.
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        let mut bytes = value.bytes();
        if value.len() > 64
            || !bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
            || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(StoreError::Invalid);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// Pinned providerPolicy.ts values. These are recorded facts, not permission
// to launch an agent, elevate a sandbox, or fall back to an original default.
macro_rules! admitted_mode {
    ($name:ident { $($variant:ident => $label:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Eq, PartialEq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $label),+ }
            }

            pub(super) fn from_stored(value: &str) -> Result<Self, StoreError> {
                match value { $($label => Ok(Self::$variant),)+ _ => Err(StoreError::Storage) }
            }
        }
    };
}

admitted_mode!(ProviderRuntimeMode {
    ApprovalRequired => "approval-required",
    AutoAcceptEdits => "auto-accept-edits",
    Auto => "auto",
    FullAccess => "full-access",
});
admitted_mode!(ProviderInteractionMode { Default => "default", Plan => "plan" });

/// Explicit model/modes captured at an independently admitted open. Intentionally
/// no serde, Debug, option payloads, or credentials. The provider instance is
/// already carried by the matching admission scope; it cannot disagree here.
#[derive(Clone, Eq, PartialEq)]
pub struct AdmittedProviderModel {
    model: String,
    pub runtime_mode: ProviderRuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
}

impl AdmittedProviderModel {
    pub fn new(
        model: &str,
        runtime_mode: ProviderRuntimeMode,
        interaction_mode: ProviderInteractionMode,
    ) -> Result<Self, StoreError> {
        if model.is_empty()
            || model.len() > 256
            || model.trim() != model
            || !safe_title_characters(model)
        {
            return Err(StoreError::Invalid);
        }
        Ok(Self {
            model: model.to_owned(),
            runtime_mode,
            interaction_mode,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }
}

/// App-generated session reference, not the upstream provider session ID.
/// The adapter retains any separately authenticated resume mapping it needs.
/// These keys have no serde, display, or debug implementations.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct OpaqueProviderSessionKey(Uuid);

impl OpaqueProviderSessionKey {
    /// Generate once for an explicitly admitted open session and reuse on an
    /// exact retry; this function does not open or contact a provider.
    pub fn for_opened_session() -> Self {
        Self(Uuid::new_v4())
    }
}

/// A point-in-time write/read scope with private fields. Archive and restore
/// both invalidate it, even if the thread is active again by commit time.
pub struct ProviderSessionScope {
    store_file: PathBuf,
    thread_id: String,
    provider: ProviderInstanceKey,
    generation: u64,
}

impl ProjectStore {
    pub fn prepare_provider_session(
        &self,
        thread_id: &str,
        provider: &ProviderInstanceKey,
    ) -> Result<ProviderSessionScope, StoreError> {
        if !valid_id(thread_id) {
            return Err(StoreError::Invalid);
        }
        let generation = active_generation(&self.connect(true)?, thread_id)?;
        Ok(ProviderSessionScope {
            store_file: self.file.clone(),
            thread_id: thread_id.to_owned(),
            provider: provider.clone(),
            generation,
        })
    }

    /// Record an app reference only after the caller has independently verified
    /// and admitted a real provider session. Fixture/default paths do not call
    /// this API; storage does not attempt to establish or validate a provider.
    pub fn record_opened_provider_session(
        &self,
        scope: &ProviderSessionScope,
        session: OpaqueProviderSessionKey,
    ) -> Result<(), StoreError> {
        self.record_opened_provider_binding(scope, session, None)
    }

    /// Record the bound model and modes together with a verified admission.
    /// The same scope/session and exact binding are required on retry; old
    /// binding-less rows cannot be guessed or promoted by this write.
    pub fn record_opened_provider_model(
        &self,
        scope: &ProviderSessionScope,
        session: OpaqueProviderSessionKey,
        model: &AdmittedProviderModel,
    ) -> Result<(), StoreError> {
        self.record_opened_provider_binding(scope, session, Some(model))
    }

    fn record_opened_provider_binding(
        &self,
        scope: &ProviderSessionScope,
        session: OpaqueProviderSessionKey,
        model: Option<&AdmittedProviderModel>,
    ) -> Result<(), StoreError> {
        if scope.store_file != self.file {
            return Err(StoreError::Conflict);
        }
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_current(&tx, scope)?;
        let key = session.0.to_string();
        if let Some((provider, persisted)) = stored(&tx, scope)? {
            return if provider == scope.provider
                && persisted == session
                && stored_model(&tx, scope)?.as_ref() == model
            {
                Ok(())
            } else {
                Err(StoreError::Conflict)
            };
        }
        // Even after a fresh admission, retired references stay reserved.
        // One row per thread generation is bounded by catalog commands.
        let already_bound: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM native_provider_sessions WHERE session_key = ?1)",
            [&key],
            |row| row.get(0),
        )?;
        if already_bound {
            return Err(StoreError::Conflict);
        }

        if tx.execute(
            "INSERT INTO native_provider_sessions (thread_id, provider, session_key, generation)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                scope.thread_id,
                scope.provider.as_str(),
                key,
                scope.generation
            ],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        if let Some(model) = model {
            tx.execute(
                "INSERT INTO native_provider_models (thread_id, generation, model, runtime_mode, interaction_mode)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![scope.thread_id, scope.generation, model.model(), model.runtime_mode.as_str(), model.interaction_mode.as_str()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Read only a current exact admission. `None` is a known admission that
    /// never recorded model/modes, distinct from a missing provider scope.
    pub fn read_admitted_provider_model(
        &self,
        scope: &ProviderSessionScope,
    ) -> Result<Option<AdmittedProviderModel>, StoreError> {
        if scope.store_file != self.file {
            return Err(StoreError::Conflict);
        }
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        require_current(&tx, scope)?;
        if !stored(&tx, scope)?.is_some_and(|(provider, _)| provider == scope.provider) {
            return Err(StoreError::NotFound);
        }
        let model = stored_model(&tx, scope)?;
        tx.commit()?;
        Ok(model)
    }

    pub fn read_provider_session(
        &self,
        scope: &ProviderSessionScope,
    ) -> Result<OpaqueProviderSessionKey, StoreError> {
        if scope.store_file != self.file {
            return Err(StoreError::Conflict);
        }
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        require_current(&tx, scope)?;
        let (provider, session) = stored(&tx, scope)?.ok_or(StoreError::NotFound)?;
        if scope.provider != provider {
            return Err(StoreError::NotFound);
        }
        tx.commit()?;
        Ok(session)
    }
}

fn active_generation(conn: &Connection, thread_id: &str) -> Result<u64, StoreError> {
    // The catalog's archive/restore revision currently uses this column name
    // for the synthetic chat's equivalent commit fence; no fixture row is read.
    let (archived, generation): (bool, u64) = conn
        .query_row(
            "SELECT archived_sequence IS NOT NULL, chat_generation FROM threads WHERE id = ?1",
            [thread_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(StoreError::NotFound)?;
    if archived {
        return Err(StoreError::Conflict);
    }
    Ok(generation)
}

fn require_current(conn: &Connection, scope: &ProviderSessionScope) -> Result<(), StoreError> {
    if active_generation(conn, &scope.thread_id)? != scope.generation {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

type StoredSession = (ProviderInstanceKey, OpaqueProviderSessionKey);

fn stored(
    conn: &Connection,
    scope: &ProviderSessionScope,
) -> Result<Option<StoredSession>, StoreError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT provider, session_key FROM native_provider_sessions
             WHERE thread_id = ?1 AND generation = ?2",
            params![scope.thread_id, scope.generation],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(provider, key)| {
        if !valid_id(&key) {
            return Err(StoreError::Storage);
        }
        let key = Uuid::parse_str(&key).map_err(|_| StoreError::Storage)?;
        let provider = ProviderInstanceKey::parse(&provider).map_err(|_| StoreError::Storage)?;
        Ok((provider, OpaqueProviderSessionKey(key)))
    })
    .transpose()
}

fn stored_model(
    conn: &Connection,
    scope: &ProviderSessionScope,
) -> Result<Option<AdmittedProviderModel>, StoreError> {
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT model, runtime_mode, interaction_mode FROM native_provider_models
         WHERE thread_id = ?1 AND generation = ?2",
            params![scope.thread_id, scope.generation],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    row.map(|(model, runtime, interaction)| {
        AdmittedProviderModel::new(
            &model,
            ProviderRuntimeMode::from_stored(&runtime)?,
            ProviderInteractionMode::from_stored(&interaction)?,
        )
        .map_err(|_| StoreError::Storage)
    })
    .transpose()
}

pub(super) fn migrate_model_binding(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE native_provider_models (
             thread_id TEXT NOT NULL,
             generation INTEGER NOT NULL CHECK (generation >= 0),
             model TEXT NOT NULL CHECK (length(CAST(model AS BLOB)) BETWEEN 1 AND 256),
             runtime_mode TEXT NOT NULL CHECK (runtime_mode IN ('approval-required', 'auto-accept-edits', 'auto', 'full-access')),
             interaction_mode TEXT NOT NULL CHECK (interaction_mode IN ('default', 'plan')),
             PRIMARY KEY (thread_id, generation),
             FOREIGN KEY (thread_id, generation) REFERENCES native_provider_sessions(thread_id, generation)
         ) STRICT, WITHOUT ROWID;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove_model_binding_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    super::remove_preview_mode_for_migration_test(conn)?;
    conn.execute_batch("DROP TABLE native_provider_models;")?;
    Ok(())
}

pub(super) fn migrate(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE native_provider_sessions (
             thread_id TEXT NOT NULL REFERENCES threads(id),
             provider TEXT NOT NULL CHECK (length(provider) BETWEEN 1 AND 64),
             session_key TEXT NOT NULL UNIQUE CHECK (length(session_key) = 36),
             generation INTEGER NOT NULL CHECK (generation >= 0),
             PRIMARY KEY (thread_id, generation)
         ) STRICT, WITHOUT ROWID;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove_table_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("DROP TABLE native_provider_sessions;")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_project_store::{Command, DATES_VERSION};
    use tempfile::TempDir;

    fn add_project_thread(store: &ProjectStore, thread_id: &str) {
        let project_id = Uuid::new_v4().to_string();
        store
            .dispatch(Command::ProjectCreate {
                command_id: Uuid::new_v4().to_string(),
                project_id: project_id.clone(),
                title: "Generated project".into(),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadCreate {
                command_id: Uuid::new_v4().to_string(),
                thread_id: thread_id.into(),
                project_id,
                title: "Generated thread".into(),
            })
            .unwrap();
    }

    fn setup() -> (TempDir, ProjectStore, String) {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let thread_id = Uuid::new_v4().to_string();
        add_project_thread(&store, &thread_id);
        (dir, store, thread_id)
    }

    #[test]
    fn exact_provider_reference_and_retry_survive_restart() {
        let (dir, store, thread) = setup();
        let provider = ProviderInstanceKey::parse("Custom_A").unwrap();
        let other_provider = ProviderInstanceKey::parse("custom_A").unwrap();
        let scope = store.prepare_provider_session(&thread, &provider).unwrap();
        let other = store
            .prepare_provider_session(&thread, &other_provider)
            .unwrap();
        assert!(matches!(
            store.read_provider_session(&scope),
            Err(StoreError::NotFound)
        ));

        let key = OpaqueProviderSessionKey::for_opened_session();
        store.record_opened_provider_session(&scope, key).unwrap();
        store.record_opened_provider_session(&scope, key).unwrap();
        assert_eq!(
            store.record_opened_provider_session(
                &scope,
                OpaqueProviderSessionKey::for_opened_session()
            ),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.record_opened_provider_session(&other, key),
            Err(StoreError::Conflict)
        );
        assert!(matches!(
            store.read_provider_session(&other),
            Err(StoreError::NotFound)
        ));

        drop(store);
        let store = ProjectStore::open(dir.path()).unwrap();
        let scope = store.prepare_provider_session(&thread, &provider).unwrap();
        assert!(store.read_provider_session(&scope).unwrap() == key);
        let second = Uuid::new_v4().to_string();
        add_project_thread(&store, &second);
        let second = store.prepare_provider_session(&second, &provider).unwrap();
        assert_eq!(
            store.record_opened_provider_session(&second, key),
            Err(StoreError::Conflict)
        );

        let second_dir = tempfile::tempdir().unwrap();
        let second_store = ProjectStore::open(second_dir.path()).unwrap();
        add_project_thread(&second_store, &thread);
        assert_eq!(
            second_store.record_opened_provider_session(&scope, key),
            Err(StoreError::Conflict)
        );
        assert!(matches!(
            second_store.read_provider_session(&scope),
            Err(StoreError::Conflict)
        ));
    }

    #[test]
    fn archive_and_restore_invalidate_old_admission_even_if_active_again() {
        let (_dir, store, thread) = setup();
        let provider = ProviderInstanceKey::parse("acp").unwrap();
        let scope = store.prepare_provider_session(&thread, &provider).unwrap();
        let key = OpaqueProviderSessionKey::for_opened_session();
        store.record_opened_provider_session(&scope, key).unwrap();
        store
            .dispatch(Command::ThreadArchive {
                command_id: Uuid::new_v4().to_string(),
                thread_id: thread.clone(),
            })
            .unwrap();
        assert!(matches!(
            store.prepare_provider_session(&thread, &provider),
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store.read_provider_session(&scope),
            Err(StoreError::Conflict)
        ));
        store
            .dispatch(Command::ThreadUnarchive {
                command_id: Uuid::new_v4().to_string(),
                thread_id: thread.clone(),
            })
            .unwrap();
        assert_eq!(
            store.record_opened_provider_session(&scope, key),
            Err(StoreError::Conflict)
        );
        let new_scope = store.prepare_provider_session(&thread, &provider).unwrap();
        assert!(matches!(
            store.read_provider_session(&new_scope),
            Err(StoreError::NotFound)
        ));
        assert_eq!(
            store.record_opened_provider_session(&new_scope, key),
            Err(StoreError::Conflict)
        );
        let new_key = OpaqueProviderSessionKey::for_opened_session();
        store
            .record_opened_provider_session(&new_scope, new_key)
            .unwrap();
        assert!(store.read_provider_session(&new_scope).unwrap() == new_key);
        let second = Uuid::new_v4().to_string();
        add_project_thread(&store, &second);
        let second = store.prepare_provider_session(&second, &provider).unwrap();
        assert_eq!(
            store.record_opened_provider_session(&second, key),
            Err(StoreError::Conflict)
        );
    }

    #[test]
    fn admitted_model_is_exact_scoped_and_atomic_across_restarts() {
        let (dir, store, thread) = setup();
        let provider = ProviderInstanceKey::parse("acp").unwrap();
        let scope = store.prepare_provider_session(&thread, &provider).unwrap();
        let key = OpaqueProviderSessionKey::for_opened_session();
        let selected = AdmittedProviderModel::new(
            "provider/model α",
            ProviderRuntimeMode::ApprovalRequired,
            ProviderInteractionMode::Plan,
        )
        .unwrap();
        let changed = AdmittedProviderModel::new(
            selected.model(),
            ProviderRuntimeMode::FullAccess,
            ProviderInteractionMode::Plan,
        )
        .unwrap();
        for invalid in ["", " model", "z\nt", "a\u{202e}b", &"𐐷".repeat(65)] {
            assert!(matches!(
                AdmittedProviderModel::new(
                    invalid,
                    ProviderRuntimeMode::Auto,
                    ProviderInteractionMode::Default
                ),
                Err(StoreError::Invalid)
            ));
        }

        assert!(matches!(
            store.read_admitted_provider_model(&scope),
            Err(StoreError::NotFound)
        ));
        store
            .record_opened_provider_model(&scope, key, &selected)
            .unwrap();
        store
            .record_opened_provider_model(&scope, key, &selected)
            .unwrap();
        assert_eq!(
            store.record_opened_provider_session(&scope, key),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.record_opened_provider_model(&scope, key, &changed),
            Err(StoreError::Conflict)
        );
        let different_provider = ProviderInstanceKey::parse("ACP").unwrap();
        let wrong = store
            .prepare_provider_session(&thread, &different_provider)
            .unwrap();
        assert!(matches!(
            store.read_admitted_provider_model(&wrong),
            Err(StoreError::NotFound)
        ));

        drop(store);
        let store = ProjectStore::open(dir.path()).unwrap();
        let scope = store.prepare_provider_session(&thread, &provider).unwrap();
        assert!(store.read_admitted_provider_model(&scope).unwrap() == Some(selected.clone()));
        store
            .dispatch(Command::ThreadArchive {
                command_id: Uuid::new_v4().to_string(),
                thread_id: thread.clone(),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadUnarchive {
                command_id: Uuid::new_v4().to_string(),
                thread_id: thread.clone(),
            })
            .unwrap();
        assert!(matches!(
            store.read_admitted_provider_model(&scope),
            Err(StoreError::Conflict)
        ));
        let fresh = store.prepare_provider_session(&thread, &provider).unwrap();
        assert!(matches!(
            store.read_admitted_provider_model(&fresh),
            Err(StoreError::NotFound)
        ));
        assert_eq!(
            store.record_opened_provider_model(&fresh, key, &selected),
            Err(StoreError::Conflict)
        );
    }

    #[test]
    fn v12_migration_preserves_old_session_but_does_not_fill_unknown_fields() {
        let (dir, store, thread) = setup();
        let provider = ProviderInstanceKey::parse("acp").unwrap();
        let scope = store.prepare_provider_session(&thread, &provider).unwrap();
        let key = OpaqueProviderSessionKey::for_opened_session();
        store.record_opened_provider_session(&scope, key).unwrap();
        let snapshot = store.snapshot().unwrap();
        let conn = store.connect(true).unwrap();
        remove_model_binding_for_migration_test(&conn).unwrap();
        conn.pragma_update(None, "user_version", super::super::THREAD_PIN_VERSION)
            .unwrap();
        drop(conn);
        drop(store);

        let store = ProjectStore::open(dir.path()).unwrap();
        let scope = store.prepare_provider_session(&thread, &provider).unwrap();
        assert!(
            (store.read_provider_session(&scope).unwrap() == key)
                && store
                    .read_admitted_provider_model(&scope)
                    .unwrap()
                    .is_none()
        );
        assert_eq!(store.snapshot().unwrap(), snapshot);
        let selected = AdmittedProviderModel::new(
            "generated-model",
            ProviderRuntimeMode::ApprovalRequired,
            ProviderInteractionMode::Default,
        )
        .unwrap();
        assert_eq!(
            store.record_opened_provider_model(&scope, key, &selected),
            Err(StoreError::Conflict)
        );
    }

    #[test]
    fn v5_migration_never_infers_a_session_and_keeps_existing_metadata() {
        let (dir, store, thread) = setup();
        let old = store.snapshot_with_dates().unwrap();
        let conn = store.connect(true).unwrap();
        super::super::composer_draft::remove_table_for_migration_test(&conn).unwrap();
        super::super::composer_preferences::remove_table_for_migration_test(&conn).unwrap();
        super::super::appearance_preference::remove_table_for_migration_test(&conn).unwrap();
        super::super::project_workspace::remove_table_for_migration_test(&conn).unwrap();
        remove_table_for_migration_test(&conn).unwrap();
        conn.pragma_update(None, "user_version", DATES_VERSION)
            .unwrap();
        drop(conn);
        drop(store);

        let store = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(store.snapshot_with_dates().unwrap(), old);
        let provider = ProviderInstanceKey::parse("AcP-1_x").unwrap();
        let scope = store.prepare_provider_session(&thread, &provider).unwrap();
        assert!(matches!(
            store.read_provider_session(&scope),
            Err(StoreError::NotFound)
        ));
        for invalid in [
            "",
            "1acp",
            " acp",
            "dir/acp",
            "key:value",
            "é",
            &"a".repeat(65),
        ] {
            assert!(matches!(
                ProviderInstanceKey::parse(invalid),
                Err(StoreError::Invalid)
            ));
        }
    }
}
