//! Atomic persisted inputs for a future original thread projection.
//!
//! Ordinary native catalog threads have no original creation provenance or
//! original thread model binding. Only the explicitly opted-in create path
//! can establish that a thread starts as a dormant root with no options or
//! branch/worktree. No transport or untrusted call can opt in here.

use rusqlite::{Connection, OptionalExtension, params};
use time::OffsetDateTime;

use super::{
    Command, MAX_TITLE_BYTES, ProjectStore, ProviderInstanceKey, ProviderInteractionMode,
    ProviderRuntimeMode, Receipt, StoreError, Thread, previous_sequence, safe_title_characters,
    valid_id,
};

#[derive(Debug, Eq, PartialEq)]
pub struct OriginalThreadPin {
    pub observed_at: OffsetDateTime,
    pub order_key: Option<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct OriginalThreadMetadata {
    pub thread: Thread,
    pub created_at: Option<OffsetDateTime>,
    pub updated_at: Option<OffsetDateTime>,
    pub archived_at: Option<OffsetDateTime>,
    pub pin: Option<OriginalThreadPin>,
    pub has_native_preview_turns: bool,
    pub has_native_provider_identity: bool,
}

macro_rules! creation_enum {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),+ }
            }

            fn from_stored(value: &str) -> Result<Self, StoreError> {
                match value { $($value => Ok(Self::$variant),)+ _ => Err(StoreError::Storage) }
            }
        }
    };
}

creation_enum!(OriginalThreadActor { User => "user", Agent => "agent", System => "system" });
creation_enum!(OriginalCreationSource {
    Web => "web", Mobile => "mobile", Mcp => "mcp", Provider => "provider", Server => "server",
});

/// These are explicit creation facts, not granted capabilities or facts
/// retroactively inferred from an admitted provider session. Model options
/// are unsupported in this restricted no-options creation path.
#[derive(Clone, Eq, PartialEq)]
pub struct OriginalDormantRootFacts {
    pub actor: OriginalThreadActor,
    pub source: OriginalCreationSource,
    pub instance: ProviderInstanceKey,
    pub runtime_mode: ProviderRuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    model: String,
}

impl OriginalDormantRootFacts {
    pub fn new(
        actor: OriginalThreadActor,
        source: OriginalCreationSource,
        instance: ProviderInstanceKey,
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
            actor,
            source,
            instance,
            runtime_mode,
            interaction_mode,
            model: model.to_owned(),
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub(super) fn fields(&self) -> [&str; 6] {
        [
            self.actor.as_str(),
            self.source.as_str(),
            self.instance.as_str(),
            self.model(),
            self.runtime_mode.as_str(),
            self.interaction_mode.as_str(),
        ]
    }

    pub(super) fn insert(&self, tx: &Connection, thread_id: &str) -> Result<(), StoreError> {
        let [actor, source, instance, model, runtime, interaction] = self.fields();
        tx.execute(
            "INSERT INTO native_original_dormant_roots
                 (thread_id, actor, source, instance, model, runtime_mode, interaction_mode)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                thread_id,
                actor,
                source,
                instance,
                model,
                runtime,
                interaction
            ],
        )?;
        Ok(())
    }
}

/// Point-in-time read. The store never creates a stream cursor, a provider
/// reference, an execution event, or a transcript projection on this path.
pub struct OriginalDormantRoot {
    pub thread: Thread,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
    pub archived_at: Option<OffsetDateTime>,
    pub pin: Option<OriginalThreadPin>,
    pub facts: OriginalDormantRootFacts,
}

pub(super) fn migrate(tx: &Connection) -> Result<(), StoreError> {
    // Older schemas have no dormant-root facts. No rows are backfilled.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_original_dormant_roots (
            thread_id TEXT PRIMARY KEY NOT NULL REFERENCES threads(id),
            actor TEXT NOT NULL CHECK (actor IN ('user', 'agent', 'system')),
            source TEXT NOT NULL CHECK (source IN ('web', 'mobile', 'mcp', 'provider', 'server')),
            instance TEXT NOT NULL,
            model TEXT NOT NULL,
            runtime_mode TEXT NOT NULL CHECK (runtime_mode IN
                ('approval-required', 'auto-accept-edits', 'auto', 'full-access')),
            interaction_mode TEXT NOT NULL CHECK (interaction_mode IN ('default', 'plan'))
        ) STRICT;",
    )?;
    let empty: bool = tx.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM native_original_dormant_roots)",
        [],
        |row| row.get(0),
    )?;
    if !empty {
        return Err(StoreError::Storage);
    }
    Ok(())
}

fn decode_date(millis: i64) -> Result<OffsetDateTime, StoreError> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000)
        .map_err(|_| StoreError::Storage)
}

impl ProjectStore {
    /// Read only one known thread and its bounded metadata. There is no event
    /// sequence in the result: the native catalog receipt sequence is not an
    /// original stream cursor.
    pub fn original_thread_metadata(
        &self,
        thread_id: &str,
    ) -> Result<OriginalThreadMetadata, StoreError> {
        if !valid_id(thread_id) {
            return Err(StoreError::Invalid);
        }
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        let result = Self::read_original_metadata(&tx, thread_id)?;
        tx.commit()?;
        Ok(result)
    }

    /// Trusted callers must explicitly establish the original actor/source
    /// before invoking this constructor. Existing catalog rows cannot be
    /// upgraded or labeled by later callers. The ordinary command receipt is
    /// shared, but cannot replay a creation with different provenance.
    pub fn create_original_dormant_root(
        &self,
        command_id: String,
        thread_id: String,
        project_id: String,
        title: String,
        facts: &OriginalDormantRootFacts,
    ) -> Result<Receipt, StoreError> {
        self.dispatch_with_creation_facts(
            Command::ThreadCreate {
                command_id,
                thread_id,
                project_id,
                title,
            },
            Some(facts),
            OffsetDateTime::now_utc,
        )
    }

    /// Only opted-in roots with no persisted Preview turns and no admitted
    /// provider history at any generation qualify. Contents and eligibility
    /// come from one snapshot, including archival and pin state.
    pub fn original_dormant_root(
        &self,
        thread_id: &str,
    ) -> Result<OriginalDormantRoot, StoreError> {
        if !valid_id(thread_id) {
            return Err(StoreError::Invalid);
        }
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        let metadata = Self::read_original_metadata(&tx, thread_id)?;
        if metadata.has_native_preview_turns || metadata.has_native_provider_identity {
            return Err(StoreError::NotFound);
        }
        let [actor, source, instance, model, runtime, interaction] = tx
            .query_row(
                "SELECT actor, source, instance, model, runtime_mode, interaction_mode
                 FROM native_original_dormant_roots WHERE thread_id = ?1",
                [thread_id],
                |row| {
                    Ok([
                        row.get::<_, String>(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ])
                },
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        let facts = OriginalDormantRootFacts::new(
            OriginalThreadActor::from_stored(&actor)?,
            OriginalCreationSource::from_stored(&source)?,
            ProviderInstanceKey::parse(&instance).map_err(|_| StoreError::Storage)?,
            &model,
            ProviderRuntimeMode::from_stored(&runtime)?,
            ProviderInteractionMode::from_stored(&interaction)?,
        )
        .map_err(|_| StoreError::Storage)?;
        let created_at = metadata.created_at.ok_or(StoreError::Storage)?;
        let updated_at = metadata.updated_at.ok_or(StoreError::Storage)?;
        if metadata.archived_at.is_some() != metadata.thread.archived_sequence.is_some() {
            return Err(StoreError::Storage);
        }
        tx.commit()?;
        Ok(OriginalDormantRoot {
            thread: metadata.thread,
            created_at,
            updated_at,
            archived_at: metadata.archived_at,
            pin: metadata.pin,
            facts,
        })
    }

    fn read_original_metadata(
        tx: &Connection,
        thread_id: &str,
    ) -> Result<OriginalThreadMetadata, StoreError> {
        let sequence = previous_sequence(tx)?;
        let (thread, created, updated, archived, pinned, order_key, pin_sequence, preview, provider) =
            tx.query_row(
                "SELECT t.project_id, t.title, t.archived_sequence,
                            t.created_at_ms, t.updated_at_ms, t.archived_at_ms,
                            p.pinned_at_ms, p.order_key, p.pin_sequence,
                            EXISTS (SELECT 1 FROM chat_turns c WHERE c.thread_id = t.id),
                            EXISTS (SELECT 1 FROM native_provider_sessions s WHERE s.thread_id = t.id)
                     FROM threads t LEFT JOIN native_thread_pins p ON p.thread_id = t.id
                     WHERE t.id = ?1 AND EXISTS (SELECT 1 FROM projects j WHERE j.id = t.project_id)",
                [thread_id],
                |row| {
                    Ok((
                        Thread {
                            id: thread_id.to_owned(),
                            project_id: row.get(0)?,
                            title: row.get(1)?,
                            archived_sequence: row.get(2)?,
                        },
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                        row.get::<_, Option<i64>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, Option<u64>>(8)?,
                        row.get(9)?,
                        row.get(10)?,
                    ))
                },
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        if !valid_id(&thread.project_id)
            || thread.title.is_empty()
            || thread.title.len() > MAX_TITLE_BYTES
            || thread.title.trim() != thread.title
            || !safe_title_characters(&thread.title)
            || thread
                .archived_sequence
                .is_some_and(|archive| !(1..=sequence).contains(&archive))
            || (created.is_some() && updated.is_none())
            || (archived.is_some() && thread.archived_sequence.is_none())
        {
            return Err(StoreError::Storage);
        }
        let pin = match (pinned, pin_sequence, order_key) {
            (None, None, None) => None,
            (Some(millis), Some(pin_sequence), order_key)
                if (1..=sequence).contains(&pin_sequence)
                    && order_key.as_ref().is_none_or(|key| {
                        !key.is_empty()
                            && key.len() <= 128
                            && key.trim() == key
                            && safe_title_characters(key)
                    }) =>
            {
                Some(OriginalThreadPin {
                    observed_at: decode_date(millis)?,
                    order_key,
                })
            }
            _ => return Err(StoreError::Storage),
        };
        Ok(OriginalThreadMetadata {
            thread,
            created_at: created.map(decode_date).transpose()?,
            updated_at: updated.map(decode_date).transpose()?,
            archived_at: archived.map(decode_date).transpose()?,
            pin,
            has_native_preview_turns: preview,
            has_native_provider_identity: provider,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_project_store::{Command, ThreadPinCommand};
    use tempfile::tempdir;
    use uuid::Uuid;

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    #[test]
    fn only_reads_persisted_metadata_and_preserves_unknown_legacy_dates() {
        let directory = tempdir().unwrap();
        let project_id = id();
        let thread_id = id();
        let archived_sequence;
        {
            let store = ProjectStore::open(directory.path()).unwrap();
            assert_eq!(
                store.original_thread_metadata("bad"),
                Err(StoreError::Invalid)
            );
            assert_eq!(
                store.original_thread_metadata(&thread_id),
                Err(StoreError::NotFound)
            );
            store
                .dispatch(Command::ProjectCreate {
                    command_id: id(),
                    project_id: project_id.clone(),
                    title: "Project".into(),
                })
                .unwrap();
            store
                .dispatch(Command::ThreadCreate {
                    command_id: id(),
                    project_id: project_id.clone(),
                    thread_id: thread_id.clone(),
                    title: "Native thread".into(),
                })
                .unwrap();
            let fresh = store.original_thread_metadata(&thread_id).unwrap();
            assert_eq!(fresh.thread.project_id, project_id);
            assert!(fresh.created_at.is_some());
            assert_eq!(fresh.created_at, fresh.updated_at);
            assert!(!fresh.has_native_preview_turns && !fresh.has_native_provider_identity);
            assert_eq!(fresh.pin, None);
            assert_eq!(fresh.archived_at, None);
            store
                .dispatch_thread_pin(ThreadPinCommand::Pin {
                    command_id: id(),
                    thread_id: thread_id.clone(),
                    order_key: Some("in-order".into()),
                })
                .unwrap();
            archived_sequence = store
                .dispatch(Command::ThreadArchive {
                    command_id: id(),
                    thread_id: thread_id.clone(),
                })
                .unwrap()
                .sequence;
        }
        let store = ProjectStore::open(directory.path()).unwrap();
        let result = store.original_thread_metadata(&thread_id).unwrap();
        assert_eq!(result.thread.archived_sequence, Some(archived_sequence));
        assert!(result.archived_at.is_some());
        assert_eq!(result.pin.unwrap().order_key.as_deref(), Some("in-order"));

        let conn = store.connect(true).unwrap();
        conn.execute(
            "UPDATE threads SET created_at_ms = NULL, updated_at_ms = NULL, archived_at_ms = NULL
             WHERE id = ?1",
            [&thread_id],
        )
        .unwrap();
        let legacy = store.original_thread_metadata(&thread_id).unwrap();
        assert_eq!(legacy.thread.archived_sequence, Some(archived_sequence));
        assert_eq!(
            (legacy.created_at, legacy.updated_at, legacy.archived_at),
            (None, None, None)
        );
        conn.execute(
            "UPDATE threads SET created_at_ms = 1 WHERE id = ?1",
            [&thread_id],
        )
        .unwrap();
        assert_eq!(
            store.original_thread_metadata(&thread_id),
            Err(StoreError::Storage)
        );
    }

    fn setup() -> (tempfile::TempDir, ProjectStore, String) {
        let dir = tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let project = id();
        store
            .dispatch(Command::ProjectCreate {
                command_id: id(),
                project_id: project.clone(),
                title: "Project".into(),
            })
            .unwrap();
        (dir, store, project)
    }

    fn facts() -> OriginalDormantRootFacts {
        OriginalDormantRootFacts::new(
            OriginalThreadActor::System,
            OriginalCreationSource::Server,
            ProviderInstanceKey::parse("disposable-ACP").unwrap(),
            "model/version",
            ProviderRuntimeMode::ApprovalRequired,
            ProviderInteractionMode::Plan,
        )
        .unwrap()
    }

    fn create_opt_in(store: &ProjectStore, project: &str) -> String {
        let thread = id();
        store
            .create_original_dormant_root(
                id(),
                thread.clone(),
                project.into(),
                "Native root".into(),
                &facts(),
            )
            .unwrap();
        thread
    }

    #[test]
    fn original_creation_facts_require_opt_in_and_exact_idempotent_creation() {
        let (dir, store, project) = setup();
        let thread = id();
        let command_id = id();
        let ordinary_thread = id();
        store
            .dispatch(Command::ThreadCreate {
                command_id: id(),
                thread_id: ordinary_thread.clone(),
                project_id: project.clone(),
                title: "Ordinary thread".into(),
            })
            .unwrap();
        assert!(matches!(
            store.original_dormant_root(&ordinary_thread),
            Err(StoreError::NotFound)
        ));
        assert!(matches!(
            store.create_original_dormant_root(
                id(),
                ordinary_thread,
                project.clone(),
                "Ordinary thread".into(),
                &facts(),
            ),
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store.create_original_dormant_root(
                command_id.clone(),
                thread.clone(),
                id(),
                "Native root".into(),
                &facts(),
            ),
            Err(StoreError::NotFound)
        ));
        let receipt = store
            .create_original_dormant_root(
                command_id.clone(),
                thread.clone(),
                project.clone(),
                " Native root ".into(),
                &facts(),
            )
            .unwrap();
        assert_eq!(receipt.sequence, 3);
        assert_eq!(
            store.create_original_dormant_root(
                command_id.clone(),
                thread.clone(),
                project.clone(),
                "Native root".into(),
                &facts(),
            ),
            Ok(receipt)
        );
        let changed_facts = OriginalDormantRootFacts {
            actor: OriginalThreadActor::User,
            ..facts()
        };
        assert!(matches!(
            store.create_original_dormant_root(
                command_id.clone(),
                thread.clone(),
                project.clone(),
                "Native root".into(),
                &changed_facts,
            ),
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store.dispatch(Command::ThreadCreate {
                command_id,
                thread_id: thread.clone(),
                project_id: project.clone(),
                title: "Native root".into(),
            }),
            Err(StoreError::Conflict)
        ));
        store
            .dispatch_thread_pin(ThreadPinCommand::Pin {
                command_id: id(),
                thread_id: thread.clone(),
                order_key: Some("first".into()),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadArchive {
                command_id: id(),
                thread_id: thread.clone(),
            })
            .unwrap();
        let reopened = ProjectStore::open(dir.path()).unwrap();
        let root = reopened.original_dormant_root(&thread).unwrap();
        assert_eq!(root.thread.project_id, project);
        assert_eq!(root.thread.title, "Native root");
        assert!(root.facts == facts());
        assert!(root.archived_at.is_some());
        assert_eq!(root.pin.unwrap().order_key.as_deref(), Some("first"));
    }

    #[test]
    fn preview_turns_and_any_generation_of_admitted_session_disqualify_root() {
        use crate::native_project_store::{ChatPreparation, ChatRequest, OpaqueProviderSessionKey};

        let (_dir, store, project) = setup();
        let with_turn = create_opt_in(&store, &project);
        let with_session = create_opt_in(&store, &project);
        let request = ChatRequest {
            command_id: id(),
            text: "Local fixture".into(),
            profile: Default::default(),
            model: Default::default(),
            mode: Default::default(),
        };
        let ChatPreparation::Pending(generation) =
            store.prepare_chat(&with_turn, &request).unwrap()
        else {
            panic!("new command must not replay");
        };
        store
            .commit_chat(&with_turn, &request, "Local reply", generation)
            .unwrap();
        assert!(matches!(
            store.original_dormant_root(&with_turn),
            Err(StoreError::NotFound)
        ));

        // Record an opaque test reference, not a process or an upstream session.
        let scope = store
            .prepare_provider_session(&with_session, &facts().instance)
            .unwrap();
        store
            .record_opened_provider_session(&scope, OpaqueProviderSessionKey::for_opened_session())
            .unwrap();
        store
            .dispatch(Command::ThreadArchive {
                command_id: id(),
                thread_id: with_session.clone(),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadUnarchive {
                command_id: id(),
                thread_id: with_session.clone(),
            })
            .unwrap();
        assert!(matches!(
            store.original_dormant_root(&with_session),
            Err(StoreError::NotFound)
        ));
    }

    #[test]
    fn v14_catalog_migrates_without_inventing_rows_or_modifying_existing_metadata() {
        let (dir, store, project) = setup();
        let thread = id();
        store
            .dispatch(Command::ThreadCreate {
                command_id: id(),
                thread_id: thread.clone(),
                project_id: project.clone(),
                title: "Preexisting thread".into(),
            })
            .unwrap();
        let old = store.original_thread_metadata(&thread).unwrap();
        let conn = store.connect(true).unwrap();
        conn.execute_batch("DROP TABLE native_original_dormant_roots;")
            .unwrap();
        conn.pragma_update(None, "user_version", super::super::PREVIEW_MODE_VERSION)
            .unwrap();
        drop(conn);
        let reopened = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(reopened.original_thread_metadata(&thread).unwrap(), old);
        assert!(matches!(
            reopened.original_dormant_root(&thread),
            Err(StoreError::NotFound)
        ));
        assert!(
            reopened
                .original_dormant_root(&create_opt_in(&reopened, &project))
                .is_ok()
        );
    }
}
