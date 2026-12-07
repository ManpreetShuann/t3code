//! Durable app-owned metadata for the native project and thread browser.
//! This separate store contains no workspace paths, messages or provider state.

use std::{
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use uuid::{Uuid, Variant, Version};

pub const STORE_FILE: &str = "native-projects.sqlite";
const APPLICATION_ID: u32 = 0x5433_504d; // T3PM
const INITIAL_VERSION: u32 = 1;
const ARCHIVE_VERSION: u32 = 2;
const CHAT_VERSION: u32 = 3;
const FIXTURE_CHOICE_VERSION: u32 = 4;
const DATES_VERSION: u32 = 5;
const PROVIDER_IDENTITY_VERSION: u32 = 6;
const PROJECT_WORKSPACE_VERSION: u32 = 7;
const APPEARANCE_VERSION: u32 = 8;
const COMPOSER_PREFERENCES_VERSION: u32 = 9;
const COMPOSER_DRAFT_VERSION: u32 = 10;
const WORKSPACE_IDENTITY_VERSION: u32 = 11;
const THREAD_PIN_VERSION: u32 = 12;
const PROVIDER_MODEL_VERSION: u32 = 13;
const PREVIEW_MODE_VERSION: u32 = 14;
const DORMANT_PROJECTION_VERSION: u32 = 15;
const PROJECT_PIN_VERSION: u32 = 16;
const VERSION: u32 = 17;
const MAX_PROJECTS: u64 = 32;
const MAX_THREADS: u64 = 256;
const MAX_COMMANDS: u64 = 4096;
const MAX_TITLE_BYTES: usize = 160;

#[path = "native_project_chat.rs"]
mod chat;
#[path = "native_project_store/compat_rename.rs"]
mod compat_rename;
pub use compat_rename::{CompatThreadArchive, CompatThreadRename};
#[path = "native_project_store/appearance_preference.rs"]
mod appearance_preference;
#[path = "native_project_store/composer_draft.rs"]
mod composer_draft;
#[path = "native_project_store/thread_labels.rs"]
mod thread_labels;
#[path = "native_project_store/thread_pin.rs"]
mod thread_pin;
#[path = "native_project_store/transcript_search.rs"]
mod transcript_search;
pub(crate) use thread_labels::{MAX_SELECTED_THREAD_LABELS, SelectedThreadLabel};
pub use thread_pin::{ThreadPinCommand, ThreadPinRow, ThreadPinSnapshot};
pub use transcript_search::{SearchTranscriptRequest, SearchTranscriptResults};
#[path = "native_project_store/composer_preferences.rs"]
mod composer_preferences;
pub use composer_draft::ComposerDraft;
pub use composer_preferences::ComposerPreferences;
#[path = "native_project_store/dates.rs"]
mod dates;
#[path = "native_project_store/project_pin.rs"]
mod project_pin;
pub use project_pin::{ProjectPinCommand, ProjectPinRow, ProjectPinSnapshot};
#[path = "native_project_store/project_workspace.rs"]
mod project_workspace;
pub use appearance_preference::AppearancePreference;
#[path = "native_project_store/original_thread_projection.rs"]
mod original_thread_projection;
#[path = "native_project_store/provider_identity.rs"]
mod provider_identity;
#[path = "native_project_store/supervisor_catalog.rs"]
mod supervisor_catalog;
pub use chat::{ChatPage, ChatPreparation, ChatRequest, ChatTurn};
pub use dates::{MetadataDates, SnapshotWithDates, ThreadMetadataDates};
pub use original_thread_projection::{
    OriginalCreationSource, OriginalDormantRoot, OriginalDormantRootFacts, OriginalThreadActor,
    OriginalThreadMetadata, OriginalThreadPin,
};
pub use project_workspace::LinkedProjectShell;
pub use provider_identity::{
    AdmittedProviderModel, OpaqueProviderSessionKey, ProviderInstanceKey, ProviderInteractionMode,
    ProviderRuntimeMode, ProviderSessionScope,
};
pub use supervisor_catalog::{SelectedActiveCatalogThread, SupervisorDisposableCatalog};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreError {
    Invalid,
    NotFound,
    Conflict,
    Limit,
    Storage,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "Invalid native metadata command.",
            Self::NotFound => "The native project or thread was not found.",
            Self::Conflict => "The native metadata command conflicts with an existing record.",
            Self::Limit => "The native metadata store reached its preview limit.",
            Self::Storage => "The native metadata store is unavailable.",
        })
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Command {
    #[serde(rename = "project.create")]
    ProjectCreate {
        command_id: String,
        project_id: String,
        title: String,
    },
    #[serde(rename = "project.update")]
    ProjectUpdate {
        command_id: String,
        project_id: String,
        title: String,
    },
    #[serde(rename = "thread.create")]
    ThreadCreate {
        command_id: String,
        thread_id: String,
        project_id: String,
        title: String,
    },
    #[serde(rename = "thread.archive")]
    ThreadArchive {
        command_id: String,
        thread_id: String,
    },
    #[serde(rename = "thread.unarchive")]
    ThreadUnarchive {
        command_id: String,
        thread_id: String,
    },
    #[serde(rename = "thread.metadata.update")]
    ThreadUpdate {
        command_id: String,
        thread_id: String,
        title: String,
    },
}

impl Command {
    fn normalize(&mut self) -> Result<(), StoreError> {
        if let Self::ThreadArchive {
            command_id,
            thread_id,
        }
        | Self::ThreadUnarchive {
            command_id,
            thread_id,
        } = self
        {
            return if valid_id(command_id) && valid_id(thread_id) {
                Ok(())
            } else {
                Err(StoreError::Invalid)
            };
        }
        let (id, target, parent, title) = match self {
            Self::ProjectCreate {
                command_id,
                project_id,
                title,
            }
            | Self::ProjectUpdate {
                command_id,
                project_id,
                title,
            } => (command_id, project_id, None, title),
            Self::ThreadCreate {
                command_id,
                thread_id,
                project_id,
                title,
            } => (command_id, thread_id, Some(project_id), title),
            Self::ThreadUpdate {
                command_id,
                thread_id,
                title,
            } => (command_id, thread_id, None, title),
            Self::ThreadArchive { .. } | Self::ThreadUnarchive { .. } => {
                return Err(StoreError::Invalid);
            }
        };
        if !valid_id(id) || !valid_id(target) || parent.is_some_and(|value| !valid_id(value)) {
            return Err(StoreError::Invalid);
        }
        // Reject control and formatting overrides even at edges before trimming.
        if !safe_title_characters(title) {
            return Err(StoreError::Invalid);
        }
        let normalized = title.trim();
        if normalized.is_empty() || normalized.len() > MAX_TITLE_BYTES {
            return Err(StoreError::Invalid);
        }
        *title = normalized.to_owned();
        Ok(())
    }

    fn id(&self) -> &str {
        match self {
            Self::ProjectCreate { command_id, .. }
            | Self::ProjectUpdate { command_id, .. }
            | Self::ThreadCreate { command_id, .. }
            | Self::ThreadUpdate { command_id, .. }
            | Self::ThreadArchive { command_id, .. }
            | Self::ThreadUnarchive { command_id, .. } => command_id,
        }
    }
}

fn valid_id(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn safe_title_characters(value: &str) -> bool {
    !value.chars().any(|ch| {
        ch.is_control()
            || matches!(
                ch,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
            )
    })
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub archived_sequence: Option<u64>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Snapshot {
    pub sequence: u64,
    pub projects: Vec<Project>,
    pub threads: Vec<Thread>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Receipt {
    pub sequence: u64,
}

pub struct ProjectStore {
    file: PathBuf,
}

impl ProjectStore {
    /// The caller must ensure a dedicated, private app-owned state directory.
    /// Never point this at a real state directory or a workspace.
    pub fn open(state_dir: &Path) -> Result<Self, StoreError> {
        let meta = fs::symlink_metadata(state_dir).map_err(|_| StoreError::Storage)?;
        if !meta.is_dir() {
            return Err(StoreError::Storage);
        }
        let store = Self {
            file: state_dir.join(STORE_FILE),
        };
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let created = match options.open(&store.file) {
            Ok(file) => {
                drop(file);
                true
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
            Err(_) => return Err(StoreError::Storage),
        };
        if !created {
            check_header(&store.file)?;
        }
        let mut conn = store.connect(false)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if created {
            let untouched: bool = tx.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)",
                [],
                |row| row.get(0),
            )?;
            if !untouched || identity(&tx)? != (0, 0) {
                return Err(StoreError::Storage);
            }
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
            tx.execute_batch(
                "CREATE TABLE projects (
                    id TEXT PRIMARY KEY NOT NULL,
                    title TEXT NOT NULL
                ) STRICT;
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY NOT NULL,
                    project_id TEXT NOT NULL REFERENCES projects(id),
                    title TEXT NOT NULL
                ) STRICT;
                CREATE TABLE receipts (
                    id TEXT PRIMARY KEY NOT NULL,
                    fingerprint BLOB NOT NULL,
                    sequence INTEGER NOT NULL UNIQUE
                ) STRICT;",
            )?;
            add_archive_column(&tx)?;
            chat::create_schema(&tx)?;
            chat::add_fixture_choices(&tx)?;
            dates::migrate(&tx)?;
            provider_identity::migrate(&tx)?;
            project_workspace::migrate(&tx)?;
            appearance_preference::migrate(&tx)?;
            composer_preferences::migrate(&tx)?;
            composer_draft::migrate(&tx)?;
            project_workspace::migrate_identity(&tx)?;
            thread_pin::migrate(&tx)?;
            provider_identity::migrate_model_binding(&tx)?;
            chat::migrate_mode(&tx)?;
            composer_preferences::migrate_mode(&tx)?;
            original_thread_projection::migrate(&tx)?;
            project_pin::migrate(&tx)?;
            chat::migrate_stops(&tx)?;
            tx.pragma_update(None, "user_version", VERSION)?;
        } else {
            let previous @ (_, version) = identity(&tx)?;
            match previous {
                (
                    APPLICATION_ID,
                    VERSION
                    | PROJECT_PIN_VERSION
                    | DORMANT_PROJECTION_VERSION
                    | PREVIEW_MODE_VERSION
                    | PROVIDER_MODEL_VERSION
                    | THREAD_PIN_VERSION,
                ) => {}
                (APPLICATION_ID, INITIAL_VERSION) => {
                    add_archive_column(&tx)?;
                    chat::create_schema(&tx)?;
                    chat::add_fixture_choices(&tx)?;
                    dates::migrate(&tx)?;
                    provider_identity::migrate(&tx)?;
                    project_workspace::migrate(&tx)?;
                    appearance_preference::migrate(&tx)?;
                    composer_preferences::migrate(&tx)?;
                    composer_draft::migrate(&tx)?;
                    project_workspace::migrate_identity(&tx)?;
                    thread_pin::migrate(&tx)?;
                }
                (APPLICATION_ID, ARCHIVE_VERSION) => {
                    chat::create_schema(&tx)?;
                    chat::add_fixture_choices(&tx)?;
                    dates::migrate(&tx)?;
                    provider_identity::migrate(&tx)?;
                    project_workspace::migrate(&tx)?;
                    appearance_preference::migrate(&tx)?;
                    composer_preferences::migrate(&tx)?;
                    composer_draft::migrate(&tx)?;
                    project_workspace::migrate_identity(&tx)?;
                    thread_pin::migrate(&tx)?;
                }
                (APPLICATION_ID, CHAT_VERSION) => {
                    chat::add_fixture_choices(&tx)?;
                    dates::migrate(&tx)?;
                    provider_identity::migrate(&tx)?;
                    project_workspace::migrate(&tx)?;
                    appearance_preference::migrate(&tx)?;
                    composer_preferences::migrate(&tx)?;
                    composer_draft::migrate(&tx)?;
                    project_workspace::migrate_identity(&tx)?;
                    thread_pin::migrate(&tx)?;
                }
                (APPLICATION_ID, FIXTURE_CHOICE_VERSION) => {
                    dates::migrate(&tx)?;
                    provider_identity::migrate(&tx)?;
                    project_workspace::migrate(&tx)?;
                    appearance_preference::migrate(&tx)?;
                    composer_preferences::migrate(&tx)?;
                    composer_draft::migrate(&tx)?;
                    project_workspace::migrate_identity(&tx)?;
                    thread_pin::migrate(&tx)?;
                }
                (APPLICATION_ID, DATES_VERSION) => {
                    provider_identity::migrate(&tx)?;
                    project_workspace::migrate(&tx)?;
                    appearance_preference::migrate(&tx)?;
                    composer_preferences::migrate(&tx)?;
                    composer_draft::migrate(&tx)?;
                    project_workspace::migrate_identity(&tx)?;
                    thread_pin::migrate(&tx)?;
                }
                (APPLICATION_ID, PROVIDER_IDENTITY_VERSION) => {
                    project_workspace::migrate(&tx)?;
                    appearance_preference::migrate(&tx)?;
                    composer_preferences::migrate(&tx)?;
                    composer_draft::migrate(&tx)?;
                    project_workspace::migrate_identity(&tx)?;
                    thread_pin::migrate(&tx)?;
                }
                (APPLICATION_ID, PROJECT_WORKSPACE_VERSION) => {
                    appearance_preference::migrate(&tx)?;
                    composer_preferences::migrate(&tx)?;
                    composer_draft::migrate(&tx)?;
                    project_workspace::migrate_identity(&tx)?;
                    thread_pin::migrate(&tx)?;
                }
                (APPLICATION_ID, APPEARANCE_VERSION) => {
                    composer_preferences::migrate(&tx)?;
                    composer_draft::migrate(&tx)?;
                    project_workspace::migrate_identity(&tx)?;
                    thread_pin::migrate(&tx)?;
                }
                (APPLICATION_ID, COMPOSER_PREFERENCES_VERSION) => {
                    composer_draft::migrate(&tx)?;
                    project_workspace::migrate_identity(&tx)?;
                    thread_pin::migrate(&tx)?;
                }
                (APPLICATION_ID, COMPOSER_DRAFT_VERSION) => {
                    project_workspace::migrate_identity(&tx)?;
                    thread_pin::migrate(&tx)?;
                }
                (APPLICATION_ID, WORKSPACE_IDENTITY_VERSION) => {
                    thread_pin::migrate(&tx)?;
                }
                _ => return Err(StoreError::Storage),
            }
            if version < PROVIDER_MODEL_VERSION {
                provider_identity::migrate_model_binding(&tx)?;
            }
            if version < PREVIEW_MODE_VERSION {
                chat::migrate_mode(&tx)?;
                composer_preferences::migrate_mode(&tx)?;
            }
            if version < DORMANT_PROJECTION_VERSION {
                original_thread_projection::migrate(&tx)?;
            }
            if version < PROJECT_PIN_VERSION {
                project_pin::migrate(&tx)?;
            }
            if version < VERSION {
                chat::migrate_stops(&tx)?;
                tx.pragma_update(None, "user_version", VERSION)?;
            }
        }
        tx.commit()?;
        Ok(store)
    }

    fn connect(&self, verify: bool) -> Result<Connection, StoreError> {
        let meta = fs::symlink_metadata(&self.file).map_err(|_| StoreError::Storage)?;
        if !meta.is_file() {
            return Err(StoreError::Storage);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return Err(StoreError::Storage);
            }
        }
        let conn = Connection::open_with_flags(
            &self.file,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_secs(2))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "trusted_schema", false)?;
        if verify && identity(&conn)? != (APPLICATION_ID, VERSION) {
            return Err(StoreError::Storage);
        }
        Ok(conn)
    }

    pub fn snapshot(&self) -> Result<Snapshot, StoreError> {
        let mut conn = self.connect(true)?;
        // A single transaction reads the sequence and both collections from
        // the same version even during concurrent writes.
        let tx = conn.transaction()?;
        let result = Self::snapshot_rows(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    fn snapshot_rows(tx: &Connection) -> Result<Snapshot, StoreError> {
        let sequence = previous_sequence(tx)?;
        let projects = {
            let mut stmt = tx.prepare(
                "SELECT id, title FROM projects ORDER BY title COLLATE NOCASE, id LIMIT ?1",
            )?;
            stmt.query_map([MAX_PROJECTS + 1], |row| {
                Ok(Project {
                    id: row.get(0)?,
                    title: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        let threads = {
            let mut stmt = tx.prepare(
                "SELECT id, project_id, title, archived_sequence FROM threads
                 ORDER BY project_id, title COLLATE NOCASE, id LIMIT ?1",
            )?;
            stmt.query_map([MAX_THREADS + 1], |row| {
                Ok(Thread {
                    id: row.get(0)?,
                    project_id: row.get(1)?,
                    title: row.get(2)?,
                    archived_sequence: row.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        if projects.len() as u64 > MAX_PROJECTS || threads.len() as u64 > MAX_THREADS {
            return Err(StoreError::Limit);
        }
        if threads.iter().any(|thread| {
            thread
                .archived_sequence
                .is_some_and(|archived| archived == 0 || archived > sequence)
        }) {
            return Err(StoreError::Storage);
        }
        Ok(Snapshot {
            sequence,
            projects,
            threads,
        })
    }

    pub fn dispatch(&self, command: Command) -> Result<Receipt, StoreError> {
        self.dispatch_with_clock(command, OffsetDateTime::now_utc)
    }

    fn dispatch_with_clock(
        &self,
        command: Command,
        read_clock: impl FnOnce() -> OffsetDateTime,
    ) -> Result<Receipt, StoreError> {
        self.dispatch_with_creation_facts(command, None, read_clock)
    }

    fn dispatch_with_creation_facts(
        &self,
        mut command: Command,
        original: Option<&OriginalDormantRootFacts>,
        read_clock: impl FnOnce() -> OffsetDateTime,
    ) -> Result<Receipt, StoreError> {
        command.normalize()?;
        let normalized = match original {
            None => serde_json::to_vec(&command),
            // The array namespace cannot collide with the ordinary object fingerprint.
            Some(facts) if matches!(&command, Command::ThreadCreate { .. }) => {
                serde_json::to_vec(&("original-dormant-root-v1", &command, facts.fields()))
            }
            Some(_) => return Err(StoreError::Invalid),
        }
        .map_err(|_| StoreError::Invalid)?;
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sequence = match reserve_receipt(&tx, command.id(), &normalized)? {
            ReceiptSlot::Replay(receipt) => return Ok(receipt),
            ReceiptSlot::New(sequence) => sequence,
        };
        // Sample only for a new receipt. Retries never refresh timestamps.
        let observed = dates::observed_millis(read_clock())?;
        match &command {
            Command::ProjectCreate {
                project_id, title, ..
            } => {
                let count: u64 =
                    tx.query_row("SELECT count(*) FROM projects", [], |row| row.get(0))?;
                if count >= MAX_PROJECTS {
                    return Err(StoreError::Limit);
                }
                if tx.execute(
                    "INSERT INTO projects (id, title, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?3) ON CONFLICT (id) DO NOTHING",
                    params![project_id, title, observed],
                )? != 1
                {
                    return Err(StoreError::Conflict);
                }
            }
            Command::ProjectUpdate {
                project_id, title, ..
            } => {
                if tx.execute(
                    "UPDATE projects SET title = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    params![project_id, title, observed],
                )? != 1
                {
                    return Err(StoreError::NotFound);
                }
            }
            Command::ThreadCreate {
                project_id,
                thread_id,
                title,
                ..
            } => {
                let parent_exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
                    [project_id],
                    |row| row.get(0),
                )?;
                if !parent_exists {
                    return Err(StoreError::NotFound);
                }
                let count: u64 =
                    tx.query_row("SELECT count(*) FROM threads", [], |row| row.get(0))?;
                if count >= MAX_THREADS {
                    return Err(StoreError::Limit);
                }
                if tx.execute(
                    "INSERT INTO threads (id, project_id, title, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?4) ON CONFLICT (id) DO NOTHING",
                    params![thread_id, project_id, title, observed],
                )? != 1
                {
                    return Err(StoreError::Conflict);
                }
                if let Some(facts) = original {
                    facts.insert(&tx, thread_id)?;
                }
            }
            Command::ThreadArchive { thread_id, .. }
            | Command::ThreadUnarchive { thread_id, .. } => {
                let archived = tx
                    .query_row(
                        "SELECT archived_sequence FROM threads WHERE id = ?1",
                        [thread_id],
                        |row| row.get::<_, Option<u64>>(0),
                    )
                    .optional()?
                    .ok_or(StoreError::NotFound)?;
                let archive = matches!(command, Command::ThreadArchive { .. });
                if archived.is_some() == archive {
                    return Err(StoreError::Conflict);
                }
                let after = archive.then_some(sequence);
                if tx.execute(
                    "UPDATE threads SET archived_sequence = ?2, chat_generation = ?3,
                         archived_at_ms = ?4, updated_at_ms = ?5 WHERE id = ?1",
                    params![
                        thread_id,
                        after,
                        sequence,
                        archive.then_some(observed),
                        observed
                    ],
                )? != 1
                {
                    return Err(StoreError::Storage);
                }
                composer_draft::invalidate_revision(&tx, thread_id)?;
            }
            Command::ThreadUpdate {
                thread_id, title, ..
            } => {
                if tx.execute(
                    "UPDATE threads SET title = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    params![thread_id, title, observed],
                )? != 1
                {
                    return Err(StoreError::NotFound);
                }
            }
        }
        tx.commit()?;
        Ok(Receipt { sequence })
    }
}

#[cfg(test)]
fn remove_preview_mode_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    for (probe, ddl) in [
        (
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('chat_turns') WHERE name = 'mode')",
            "ALTER TABLE chat_turns DROP COLUMN mode;",
        ),
        (
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('native_composer_preferences') WHERE name = 'mode')",
            "ALTER TABLE native_composer_preferences DROP COLUMN mode;",
        ),
    ] {
        if conn.query_row(probe, [], |row| row.get::<_, bool>(0))? {
            conn.execute_batch(ddl)?;
        }
    }
    Ok(())
}

// Compare only the fixed SQLite identification header before opening an
// existing file as a database. In particular, do not let SQLite open a
// foreign WAL database or create sidecars for it. This runs only at initial
// startup before this process has any SQLite connections for this store;
// separately opening and closing a file descriptor can release POSIX locks.
fn check_header(path: &Path) -> Result<(), StoreError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.custom_flags(flags.bits() as i32);
    }
    let mut file = options.open(path).map_err(|_| StoreError::Storage)?;
    let metadata = file.metadata().map_err(|_| StoreError::Storage)?;
    if !metadata.is_file() {
        return Err(StoreError::Storage);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(StoreError::Storage);
        }
    }
    let mut header = [0_u8; 100];
    file.read_exact(&mut header)
        .map_err(|_| StoreError::Storage)?;
    if &header[..16] != b"SQLite format 3\0"
        || header[18..20] != [1, 1]
        || (header[60..64] != VERSION.to_be_bytes()
            && header[60..64] != PROJECT_PIN_VERSION.to_be_bytes()
            && header[60..64] != DORMANT_PROJECTION_VERSION.to_be_bytes()
            && header[60..64] != PREVIEW_MODE_VERSION.to_be_bytes()
            && header[60..64] != PROVIDER_MODEL_VERSION.to_be_bytes()
            && header[60..64] != THREAD_PIN_VERSION.to_be_bytes()
            && header[60..64] != WORKSPACE_IDENTITY_VERSION.to_be_bytes()
            && header[60..64] != COMPOSER_DRAFT_VERSION.to_be_bytes()
            && header[60..64] != COMPOSER_PREFERENCES_VERSION.to_be_bytes()
            && header[60..64] != APPEARANCE_VERSION.to_be_bytes()
            && header[60..64] != PROJECT_WORKSPACE_VERSION.to_be_bytes()
            && header[60..64] != PROVIDER_IDENTITY_VERSION.to_be_bytes()
            && header[60..64] != DATES_VERSION.to_be_bytes()
            && header[60..64] != FIXTURE_CHOICE_VERSION.to_be_bytes()
            && header[60..64] != CHAT_VERSION.to_be_bytes()
            && header[60..64] != ARCHIVE_VERSION.to_be_bytes()
            && header[60..64] != INITIAL_VERSION.to_be_bytes())
        || header[68..72] != APPLICATION_ID.to_be_bytes()
    {
        return Err(StoreError::Storage);
    }
    Ok(())
}

fn add_archive_column(conn: &Connection) -> Result<(), StoreError> {
    // A non-null value identifies a committed receipt; old rows stay active.
    // The receipt is inserted first inside the same mutation transaction.
    conn.execute_batch(
        "ALTER TABLE threads ADD COLUMN archived_sequence INTEGER
         REFERENCES receipts(sequence) CHECK (archived_sequence > 0);",
    )?;
    Ok(())
}

fn identity(conn: &Connection) -> Result<(u32, u32), StoreError> {
    let id = conn.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    Ok((id, version))
}

enum ReceiptSlot {
    Replay(Receipt),
    New(u64),
}

// Caller holds an IMMEDIATE transaction. Invalid target/state rolls back this
// new reservation; all native command families share the same ID namespace.
fn reserve_receipt(
    tx: &Connection,
    command_id: &str,
    normalized: &[u8],
) -> Result<ReceiptSlot, StoreError> {
    let fingerprint: [u8; 32] = Sha256::digest(normalized).into();
    let existing: Option<(Vec<u8>, u64)> = tx
        .query_row(
            "SELECT fingerprint, sequence FROM receipts WHERE id = ?1",
            [command_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((previous, sequence)) = existing {
        return if previous == fingerprint {
            Ok(ReceiptSlot::Replay(Receipt { sequence }))
        } else {
            Err(StoreError::Conflict)
        };
    }
    let sequence = previous_sequence(tx)? + 1;
    if sequence > MAX_COMMANDS {
        return Err(StoreError::Limit);
    }
    tx.execute(
        "INSERT INTO receipts (id, fingerprint, sequence) VALUES (?1, ?2, ?3)",
        params![command_id, &fingerprint[..], sequence],
    )?;
    Ok(ReceiptSlot::New(sequence))
}

fn previous_sequence(conn: &Connection) -> Result<u64, StoreError> {
    let sequence: u64 = conn.query_row(
        "SELECT coalesce(max(sequence), 0) FROM receipts",
        [],
        |row| row.get(0),
    )?;
    if sequence > MAX_COMMANDS {
        return Err(StoreError::Storage);
    }
    Ok(sequence)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uuid() -> String {
        Uuid::new_v4().to_string()
    }

    fn project(command: &str, id: &str, title: &str) -> Command {
        Command::ProjectCreate {
            command_id: command.into(),
            project_id: id.into(),
            title: title.into(),
        }
    }

    fn thread(command: &str, id: &str, parent: &str, title: &str) -> Command {
        Command::ThreadCreate {
            command_id: command.into(),
            project_id: parent.into(),
            thread_id: id.into(),
            title: title.into(),
        }
    }

    #[test]
    fn creates_renames_and_reopens_distinct_project_threads() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        assert_eq!(
            store.snapshot().unwrap(),
            Snapshot {
                sequence: 0,
                projects: vec![],
                threads: vec![]
            }
        );
        let a = uuid();
        let b = uuid();
        let one = uuid();
        let two = uuid();
        let create_a = uuid();
        assert_eq!(
            store.dispatch(project(&create_a, &a, "  Same project ")),
            Ok(Receipt { sequence: 1 })
        );
        assert_eq!(
            store.dispatch(project(&uuid(), &b, "Same project")),
            Ok(Receipt { sequence: 2 })
        );
        assert_eq!(
            store.dispatch(thread(&uuid(), &one, &a, "Same thread")),
            Ok(Receipt { sequence: 3 })
        );
        assert_eq!(
            store.dispatch(thread(&uuid(), &two, &b, "Same thread")),
            Ok(Receipt { sequence: 4 })
        );
        assert_eq!(
            store.dispatch(Command::ProjectUpdate {
                command_id: uuid(),
                project_id: a.clone(),
                title: "First".into()
            }),
            Ok(Receipt { sequence: 5 })
        );
        assert_eq!(
            store.dispatch(Command::ThreadUpdate {
                command_id: uuid(),
                thread_id: two.clone(),
                title: "Second".into()
            }),
            Ok(Receipt { sequence: 6 })
        );
        drop(store);
        let store = ProjectStore::open(state.path()).unwrap();
        let snapshot = store.snapshot().unwrap();
        assert_eq!(snapshot.sequence, 6);
        assert_eq!(
            snapshot.projects,
            [
                Project {
                    id: a.clone(),
                    title: "First".into()
                },
                Project {
                    id: b.clone(),
                    title: "Same project".into()
                }
            ]
        );
        assert!(snapshot.threads.contains(&Thread {
            id: one,
            project_id: a.clone(),
            title: "Same thread".into(),
            archived_sequence: None,
        }));
        assert!(snapshot.threads.contains(&Thread {
            id: two,
            project_id: b,
            title: "Second".into(),
            archived_sequence: None,
        }));
        assert_eq!(
            store.dispatch(project(&create_a, &a, "Same project")),
            Ok(Receipt { sequence: 1 })
        );
        assert_eq!(store.snapshot().unwrap(), snapshot);
    }

    #[test]
    fn wrong_parent_bad_ids_and_conflicting_replay_do_not_advance_sequence() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let a = uuid();
        let command = uuid();
        let one = uuid();
        let thread_command = uuid();
        assert_eq!(
            store.dispatch(thread(&thread_command, &one, &a, "No parent yet")),
            Err(StoreError::NotFound)
        );
        assert_eq!(
            store.dispatch(project(&command, &a, "#")),
            Ok(Receipt { sequence: 1 })
        );
        let before = store.snapshot().unwrap();
        assert_eq!(
            store.dispatch(project(&command, &a, "Different")),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.dispatch(project(&uuid(), &a, "#")),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.dispatch(project(&uuid(), &a.to_uppercase(), "#")),
            Err(StoreError::Invalid)
        );
        assert_eq!(
            store.dispatch(project(&uuid(), &uuid(), "\ninvalid")),
            Err(StoreError::Invalid)
        );
        assert_eq!(
            store.dispatch(Command::ThreadUpdate {
                command_id: uuid(),
                thread_id: one.clone(),
                title: "Missing".into()
            }),
            Err(StoreError::NotFound)
        );
        assert_eq!(store.snapshot().unwrap(), before);
        assert_eq!(
            store.dispatch(thread(&thread_command, &one, &a, "Parent now exists")),
            Ok(Receipt { sequence: 2 })
        );
        assert_eq!(
            store.dispatch(thread(&uuid(), &one, &a, "Duplicate")),
            Err(StoreError::Conflict)
        );
        assert_eq!(store.snapshot().unwrap().sequence, 2);
    }

    #[test]
    fn refuses_foreign_empty_or_versioned_files_without_modifying_them() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(STORE_FILE);
        fs::write(&path, []).unwrap();
        assert!(matches!(
            ProjectStore::open(state.path()),
            Err(StoreError::Storage)
        ));
        assert!(fs::read(&path).unwrap().is_empty());
        fs::remove_file(&path).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute("CREATE TABLE foreign_DATA (label TEXT)", [])
            .unwrap();
        drop(conn);
        let before = fs::read(&path).unwrap();
        assert!(matches!(
            ProjectStore::open(state.path()),
            Err(StoreError::Storage)
        ));
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_file(&path).unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let conn = store.connect(true).unwrap();
        conn.pragma_update(None, "user_version", VERSION + 1)
            .unwrap();
        drop(conn);
        assert!(matches!(store.snapshot(), Err(StoreError::Storage)));
        assert!(matches!(
            ProjectStore::open(state.path()),
            Err(StoreError::Storage)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlink_or_hardlink_to_a_valid_store() {
        let target = tempfile::tempdir().unwrap();
        ProjectStore::open(target.path()).unwrap();
        let state = tempfile::tempdir().unwrap();
        let absolute_target = target.path().join(STORE_FILE);
        let link = state.path().join(STORE_FILE);
        std::os::unix::fs::symlink(&absolute_target, &link).unwrap();
        assert!(matches!(
            ProjectStore::open(state.path()),
            Err(StoreError::Storage)
        ));
        fs::remove_file(&link).unwrap();
        fs::hard_link(&absolute_target, &link).unwrap();
        assert!(matches!(
            ProjectStore::open(state.path()),
            Err(StoreError::Storage)
        ));
    }

    #[test]
    fn rejects_wire_aliases_unknown_fields_and_missing_ids() {
        let command = uuid();
        let id = uuid();
        let good = serde_json::json!({"type":"project.create","commandId":command,"projectId":id,"title":"Known"});
        assert_eq!(
            serde_json::to_value(serde_json::from_value::<Command>(good.clone()).unwrap()).unwrap(),
            good
        );
        let mut bad = good;
        bad["workspaceRoot"] = "/tmp/example".into();
        assert!(serde_json::from_value::<Command>(bad.clone()).is_err());
        bad.as_object_mut().unwrap().remove("workspaceRoot");
        bad["type"] = "project.rename".into();
        assert!(serde_json::from_value::<Command>(bad.clone()).is_err());
        bad["type"] = "project.update".into();
        bad.as_object_mut().unwrap().remove("projectId");
        assert!(serde_json::from_value::<Command>(bad).is_err());
    }

    fn archive_command(id: &str, thread: &str, archive: bool) -> Command {
        if archive {
            Command::ThreadArchive {
                command_id: id.into(),
                thread_id: thread.into(),
            }
        } else {
            Command::ThreadUnarchive {
                command_id: id.into(),
                thread_id: thread.into(),
            }
        }
    }

    #[test]
    fn archive_restore_are_distinct_idempotent_and_durable_transitions() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let project_id = uuid();
        let thread_id = uuid();
        let archive_id = uuid();
        let restore_id = uuid();
        assert_eq!(
            store.dispatch(archive_command(&archive_id, &thread_id, true)),
            Err(StoreError::NotFound)
        );
        assert_eq!(
            store.dispatch(archive_command(&restore_id, &thread_id, false)),
            Err(StoreError::NotFound)
        );
        store
            .dispatch(project(&uuid(), &project_id, "Parent"))
            .unwrap();
        store
            .dispatch(thread(&uuid(), &thread_id, &project_id, "Known"))
            .unwrap();
        assert_eq!(
            store.dispatch(archive_command(&restore_id, &thread_id, false)),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.dispatch(archive_command(&archive_id, &thread_id, true)),
            Ok(Receipt { sequence: 3 })
        );
        assert_eq!(
            store.dispatch(archive_command(&archive_id, &thread_id, false)),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.dispatch(archive_command(&uuid(), &thread_id, true)),
            Err(StoreError::Conflict)
        );
        drop(store);
        let store = ProjectStore::open(dir.path()).unwrap();
        let archived = store.snapshot().unwrap();
        assert_eq!(archived.sequence, 3);
        assert_eq!(
            archived.threads,
            [Thread {
                id: thread_id.clone(),
                project_id,
                title: "Known".into(),
                archived_sequence: Some(3),
            }]
        );
        assert_eq!(
            store.dispatch(archive_command(&restore_id, &thread_id, false)),
            Ok(Receipt { sequence: 4 })
        );
        assert_eq!(
            store.dispatch(archive_command(&archive_id, &thread_id, true)),
            Ok(Receipt { sequence: 3 })
        );
        assert_eq!(
            store.dispatch(archive_command(&restore_id, &thread_id, false)),
            Ok(Receipt { sequence: 4 })
        );
        let restored = store.snapshot().unwrap();
        assert_eq!(restored.sequence, 4);
        assert_eq!(restored.threads[0].archived_sequence, None);
        assert_eq!(restored.threads[0].title, "Known");
        let json = serde_json::to_value(restored).unwrap();
        assert_eq!(
            json["threads"][0].get("archivedSequence"),
            Some(&serde_json::Value::Null)
        );
    }

    #[test]
    fn equal_titles_do_not_alias_a_selected_thread_after_rename_archive_and_reload() {
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let (parent, picked_id, sibling_id) = (uuid(), uuid(), uuid());
        store
            .dispatch(project(&uuid(), &parent, "Preview"))
            .unwrap();
        store
            .dispatch(thread(&uuid(), &picked_id, &parent, "Original title"))
            .unwrap();
        store
            .dispatch(thread(&uuid(), &sibling_id, &parent, "Shared title"))
            .unwrap();
        store
            .dispatch(Command::ThreadUpdate {
                command_id: uuid(),
                thread_id: picked_id.clone(),
                title: "Shared title".into(),
            })
            .unwrap();
        let archive = store
            .dispatch(archive_command(&uuid(), &picked_id, true))
            .unwrap();
        drop(store);

        let assert_rows = |store: &ProjectStore, archived_sequence| {
            let snapshot = serde_json::to_value(store.snapshot().unwrap()).unwrap();
            let rows = snapshot["threads"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|row| row["title"] == "Shared title"));
            let exact = |id: &str| {
                let mut matching = rows.iter().filter(|row| row["id"] == id);
                let row = matching
                    .next()
                    .expect("the exact selection must survive reload");
                assert!(matching.next().is_none());
                row
            };
            assert_eq!(
                exact(&picked_id),
                &json!({
                    "id": picked_id,
                    "projectId": parent,
                    "title": "Shared title",
                    "archivedSequence": archived_sequence,
                })
            );
            assert_eq!(
                exact(&sibling_id),
                &json!({
                    "id": sibling_id,
                    "projectId": parent,
                    "title": "Shared title",
                    "archivedSequence": null,
                })
            );
        };
        let store = ProjectStore::open(dir.path()).unwrap();
        assert_rows(&store, Some(archive.sequence));
        store
            .dispatch(archive_command(&uuid(), &picked_id, false))
            .unwrap();
        drop(store);
        assert_rows(&ProjectStore::open(dir.path()).unwrap(), None);
    }

    #[test]
    fn v1_migration_keeps_rows_and_receipts_and_anchors_new_archive_sequence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        conn.pragma_update(None, "user_version", INITIAL_VERSION)
            .unwrap();
        conn.execute_batch(
            "CREATE TABLE projects (id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL) STRICT;
             CREATE TABLE threads (
                 id TEXT PRIMARY KEY NOT NULL, project_id TEXT NOT NULL REFERENCES projects(id), title TEXT NOT NULL
             ) STRICT;
             CREATE TABLE receipts (
                 id TEXT PRIMARY KEY NOT NULL, fingerprint BLOB NOT NULL, sequence INTEGER NOT NULL UNIQUE
             ) STRICT;",
        ).unwrap();
        let project_id = uuid();
        let thread_id = uuid();
        let command_id = uuid();
        conn.execute(
            "INSERT INTO projects VALUES (?1, ?2)",
            params![project_id, "Legacy"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads VALUES (?1, ?2, ?3)",
            params![thread_id, project_id, "Legacy thread"],
        )
        .unwrap();
        let prior_fingerprint = Sha256::digest(
            serde_json::to_vec(&thread(
                &command_id,
                &thread_id,
                &project_id,
                "Legacy thread",
            ))
            .unwrap(),
        );
        conn.execute(
            "INSERT INTO receipts VALUES (?1, ?2, 2)",
            params![command_id, &prior_fingerprint[..]],
        )
        .unwrap();
        drop(conn);
        let store = ProjectStore::open(dir.path()).unwrap();
        let snapshot = store.snapshot().unwrap();
        assert_eq!(snapshot.sequence, 2);
        assert_eq!(
            snapshot.projects,
            [Project {
                id: project_id.clone(),
                title: "Legacy".into()
            }]
        );
        assert_eq!(
            snapshot.threads,
            [Thread {
                id: thread_id.clone(),
                project_id: project_id.clone(),
                title: "Legacy thread".into(),
                archived_sequence: None,
            }]
        );
        assert_eq!(
            store.dispatch(thread(
                &command_id,
                &thread_id,
                &project_id,
                "Legacy thread"
            )),
            Ok(Receipt { sequence: 2 })
        );
        let conn = store.connect(true).unwrap();
        assert_eq!(identity(&conn).unwrap(), (APPLICATION_ID, VERSION));
        for invalid in [0, -1, 3] {
            assert!(
                conn.execute(
                    "UPDATE threads SET archived_sequence = ?2 WHERE id = ?1",
                    params![thread_id, invalid],
                )
                .is_err()
            );
        }
        drop(conn);
        assert_eq!(
            store.dispatch(archive_command(&uuid(), &thread_id, true)),
            Ok(Receipt { sequence: 3 })
        );
        drop(store);
        assert_eq!(
            ProjectStore::open(dir.path())
                .unwrap()
                .snapshot()
                .unwrap()
                .threads[0]
                .archived_sequence,
            Some(3)
        );
    }

    #[test]
    fn metadata_utc_observations_keep_original_wire_replays_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let project_id = uuid();
        let thread_id = uuid();
        let project_create_id = uuid();
        let archive_id = uuid();
        let rename = || Command::ThreadUpdate {
            command_id: "542c0a1c-aaba-4a45-8739-2d5a344ff567".into(),
            thread_id: thread_id.clone(),
            title: "Renamed".into(),
        };
        let ts = |step: i64| OffsetDateTime::from_unix_timestamp(1_800_000_000 + step).unwrap();
        store
            .dispatch_with_clock(project(&project_create_id, &project_id, "Project"), || {
                ts(0)
            })
            .unwrap();
        store
            .dispatch_with_clock(thread(&uuid(), &thread_id, &project_id, "Thread"), || ts(1))
            .unwrap();
        let project_created = store.snapshot_with_dates().unwrap();
        let main = &project_created.projects_by_id[&project_id];
        assert_eq!(main.created_at, Some(ts(0)));
        assert_eq!(main.updated_at, Some(ts(0)));
        let thread_created = &project_created.threads_by_id[&thread_id];
        assert_eq!(thread_created.metadata.created_at, Some(ts(1)));
        assert_eq!(thread_created.metadata.updated_at, Some(ts(1)));
        assert_eq!(thread_created.archived_at, None);

        let rename_receipt = store.dispatch_with_clock(rename(), || ts(2)).unwrap();
        let archive_receipt = store
            .dispatch_with_clock(archive_command(&archive_id, &thread_id, true), || ts(3))
            .unwrap();
        let original = store.snapshot_with_dates().unwrap();
        assert_eq!(original.threads_by_id[&thread_id].archived_at, Some(ts(3)));
        assert_eq!(
            original.threads_by_id[&thread_id].metadata.updated_at,
            Some(ts(3))
        );
        assert_eq!(
            original.metadata.threads[0].archived_sequence,
            Some(archive_receipt.sequence)
        );
        let wire = serde_json::to_value(&original.metadata).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "sequence": 4,
                "projects": [{"id": project_id, "title":"Project"}],
                "threads": [{"id": thread_id, "projectId": project_id, "title":"Renamed", "archivedSequence":4}],
            })
        );
        drop(store);

        let store = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(
            store.dispatch_with_clock(rename(), || panic!("clock read on replay")),
            Ok(rename_receipt)
        );
        assert_eq!(
            store.dispatch_with_clock(archive_command(&archive_id, &thread_id, true), || panic!(
                "clock read on archive replay"
            )),
            Ok(archive_receipt)
        );
        assert_eq!(store.snapshot_with_dates().unwrap(), original);
        store
            .dispatch_with_clock(archive_command(&uuid(), &thread_id, false), || ts(4))
            .unwrap();
        store
            .dispatch_with_clock(
                Command::ProjectUpdate {
                    command_id: uuid(),
                    project_id: project_id.clone(),
                    title: "Project renamed".into(),
                },
                || ts(5),
            )
            .unwrap();
        let restored = store.snapshot_with_dates().unwrap();
        assert_eq!(
            &restored.threads_by_id[&thread_id],
            &ThreadMetadataDates {
                metadata: MetadataDates {
                    created_at: Some(ts(1)),
                    updated_at: Some(ts(4))
                },
                archived_at: None,
            }
        );
        assert_eq!(
            &restored.projects_by_id[&project_id],
            &MetadataDates {
                created_at: Some(ts(0)),
                updated_at: Some(ts(5)),
            }
        );
    }

    #[test]
    fn v4_migration_keeps_unknown_dates_unknown_and_records_later_events() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let project_id = uuid();
        let thread_id = uuid();
        store
            .dispatch(project(&uuid(), &project_id, "Legacy project"))
            .unwrap();
        store
            .dispatch(thread(&uuid(), &thread_id, &project_id, "Legacy thread"))
            .unwrap();
        store
            .dispatch(archive_command(&uuid(), &thread_id, true))
            .unwrap();
        let expected = store.snapshot().unwrap();

        let conn = store.connect(true).unwrap();
        composer_draft::remove_table_for_migration_test(&conn).unwrap();
        composer_preferences::remove_table_for_migration_test(&conn).unwrap();
        appearance_preference::remove_table_for_migration_test(&conn).unwrap();
        project_workspace::remove_table_for_migration_test(&conn).unwrap();
        provider_identity::remove_table_for_migration_test(&conn).unwrap();
        dates::remove_columns_for_migration_test(&conn).unwrap();
        conn.pragma_update(None, "user_version", FIXTURE_CHOICE_VERSION)
            .unwrap();
        drop(conn);
        drop(store);
        let store = ProjectStore::open(dir.path()).unwrap();
        let legacy = store.snapshot_with_dates().unwrap();
        assert_eq!(legacy.metadata, expected);
        assert_eq!(
            &legacy.projects_by_id[&project_id],
            &MetadataDates {
                created_at: None,
                updated_at: None,
            }
        );
        assert_eq!(
            &legacy.threads_by_id[&thread_id],
            &ThreadMetadataDates {
                metadata: MetadataDates {
                    created_at: None,
                    updated_at: None
                },
                archived_at: None,
            }
        );
        assert!(legacy.metadata.threads[0].archived_sequence.is_some());

        let observed = OffsetDateTime::from_unix_timestamp(1_800_000_001).unwrap();
        store
            .dispatch_with_clock(archive_command(&uuid(), &thread_id, false), || observed)
            .unwrap();
        assert_eq!(
            &store.snapshot_with_dates().unwrap().threads_by_id[&thread_id],
            &ThreadMetadataDates {
                metadata: MetadataDates {
                    created_at: None,
                    updated_at: Some(observed)
                },
                archived_at: None,
            }
        );
    }

    #[test]
    fn create_limit_never_evicts_existing_command_receipts() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let first_id = uuid();
        let first_command = uuid();
        store
            .dispatch(project(&first_command, &first_id, "First"))
            .unwrap();
        for _ in 1..MAX_PROJECTS {
            store
                .dispatch(project(&uuid(), &uuid(), "Another"))
                .unwrap();
        }
        assert_eq!(
            store.dispatch(project(&uuid(), &uuid(), "Over limit")),
            Err(StoreError::Limit)
        );
        assert_eq!(
            store.dispatch(project(&first_command, &first_id, "First")),
            Ok(Receipt { sequence: 1 })
        );
        assert_eq!(store.snapshot().unwrap().sequence, MAX_PROJECTS);
    }
}
