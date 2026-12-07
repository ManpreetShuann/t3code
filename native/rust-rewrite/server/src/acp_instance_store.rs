//! Disabled ACP setup drafts. Disposable test drafts and app-owned project
//! drafts have separate databases and identities. Nothing in this module can
//! start an agent, import credentials, or enable an instance.

use std::{
    collections::HashSet,
    fmt,
    fs::{self, Metadata, OpenOptions},
    io::{self, Read as _},
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use tempfile::TempDir;
use uuid::{Uuid, Variant, Version};

use crate::{acp_instance_draft::CreateAcpInstance, acp_registry_settings::AcpSource};

const STORE_FILE: &str = "native-acp-drafts.sqlite";
pub const PROJECT_STORE_FILE: &str = "native-project-acp-drafts.sqlite";
pub const PROJECT_STORE_JOURNAL_FILE: &str = "native-project-acp-drafts.sqlite-journal";
const APPLICATION_ID: u32 = 0x5433_4144; // T3AD (scratch)
const PROJECT_APPLICATION_ID: u32 = 0x5433_5044; // T3PD (project)
const VERSION: u32 = 2;
const CREATE_DRAFTS: &str = "CREATE TABLE acp_drafts (
                        instance_id TEXT NOT NULL PRIMARY KEY,
                        display_name TEXT,
                        source TEXT NOT NULL,
                        preview TEXT NOT NULL,
                        revision TEXT NOT NULL
                    ) STRICT";
const MAX_INSTANCES: usize = 32;
const MAX_DRAFT_BYTES: usize = 4096;
const MAX_DISPLAY_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreError {
    Collision,
    Limit,
    InvalidDraft,
    Storage,
}

impl From<rusqlite::Error> for StoreError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct StoredAcpInstance {
    pub instance_id: String,
    pub display_name: Option<String>,
    pub source: AcpSource,
    pub enabled: bool,
    pub revision: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenameDraftResult {
    Renamed,
    Missing,
    Conflict,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectDraftAvailability {
    Disabled,
    Missing,
    Stale,
}

pub struct AcpInstanceStore {
    path: PathBuf,
    project: Option<ProjectDirectory>,
}

struct ProjectDirectory {
    path: PathBuf,
    #[cfg(unix)]
    uid: u32,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl fmt::Debug for AcpInstanceStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpInstanceStore").finish_non_exhaustive()
    }
}

impl AcpInstanceStore {
    /// The caller must keep the private, disposable directory alive for the
    /// entire lifetime of the store. Dropping it deliberately deletes drafts.
    pub fn open(disposable_dir: &TempDir) -> Result<Self, StoreError> {
        let store = Self {
            path: disposable_dir.path().join(STORE_FILE),
            project: None,
        };
        store.initialize(true)?;
        Ok(store)
    }

    /// Open app-owned local ACP drafts in the native project's already
    /// validated, private state directory. Never pass settings or a workspace.
    /// Prior scratch databases are not imported or accepted.
    pub fn open_project(state_dir: &Path) -> Result<Self, StoreError> {
        let project = ProjectDirectory::check(state_dir)?;
        let store = Self {
            path: project.path.join(PROJECT_STORE_FILE),
            project: Some(project),
        };
        store.check_project_files(true)?;

        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let created = match options.open(&store.path) {
            Ok(file) => {
                drop(file);
                true
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
            Err(_) => return Err(StoreError::Storage),
        };
        if !created {
            // Read the header without letting SQLite open an unrelated WAL
            // file or create sidecars. This only happens during startup.
            store.check_project_header()?;
        }
        store.initialize(created)?;
        Ok(store)
    }

    /// Validate existing draft state even when management is disabled. An
    /// absent store is fine; a foreign file or an incomplete store is not.
    /// Never creates the database or performs SQLite crash recovery.
    pub fn validate_existing_project(state_dir: &Path) -> Result<(), StoreError> {
        let project = ProjectDirectory::check(state_dir)?;
        let store = Self {
            path: project.path.join(PROJECT_STORE_FILE),
            project: Some(project),
        };
        if !store.check_project_files(true)? {
            return Ok(());
        }
        store.check_project_header()?;
        let conn = Connection::open_with_flags(
            &store.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_millis(150))?;
        conn.pragma_update(None, "trusted_schema", false)?;
        store.check_identity(&conn)?;
        require_project_schema(&conn)
    }

    fn app_id(&self) -> u32 {
        if self.project.is_some() {
            PROJECT_APPLICATION_ID
        } else {
            APPLICATION_ID
        }
    }

    fn initialize(&self, create: bool) -> Result<(), StoreError> {
        let mut conn = self.connect(create)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let application_id: u32 =
            tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match (application_id, version) {
            (id, VERSION) if id == self.app_id() => {}
            (0, 0) if create => {
                if tx.query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
                    row.get::<_, i64>(0)
                })? != 0
                {
                    return Err(StoreError::Storage);
                }
                tx.pragma_update(None, "application_id", self.app_id())?;
                tx.pragma_update(None, "user_version", VERSION)?;
                tx.execute_batch(CREATE_DRAFTS)?;
            }
            _ => return Err(StoreError::Storage),
        }
        if self.project.is_some() {
            require_project_schema(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn create(&self, draft: CreateAcpInstance) -> Result<(), StoreError> {
        if !valid_id(&draft.instance_id) {
            return Err(StoreError::InvalidDraft);
        }
        let instance_id = draft.instance_id.clone();
        let mut preview = serde_json::to_value(draft).map_err(|_| StoreError::InvalidDraft)?;
        let instance = preview
            .get_mut("instance")
            .and_then(Value::as_object_mut)
            .ok_or(StoreError::InvalidDraft)?;
        let display_name = instance
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if !valid_display(display_name.as_deref()) {
            return Err(StoreError::Limit);
        }
        instance.insert("enabled".into(), Value::Bool(false));
        let config = instance
            .get_mut("config")
            .and_then(Value::as_object_mut)
            .ok_or(StoreError::InvalidDraft)?;
        config.remove("authMethodId");
        let source = match config.get("source").and_then(Value::as_str) {
            Some("local") => "local",
            None => "registry",
            _ => return Err(StoreError::InvalidDraft),
        };
        if self.project.is_some() && (source != "local" || !valid_local_config(config)) {
            return Err(StoreError::InvalidDraft);
        }
        let preview = serde_json::to_string(&preview).map_err(|_| StoreError::InvalidDraft)?;
        if preview.len() > MAX_DRAFT_BYTES {
            return Err(StoreError::Limit);
        }
        let mut conn = self.connect(false)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM acp_drafts WHERE instance_id = ?1)",
            [&instance_id],
            |row| row.get(0),
        )?;
        if existing {
            return Err(StoreError::Collision);
        }
        let count: usize = tx.query_row("SELECT count(*) FROM acp_drafts", [], |row| row.get(0))?;
        if count >= MAX_INSTANCES {
            return Err(StoreError::Limit);
        }
        tx.execute(
            "INSERT INTO acp_drafts (instance_id, display_name, source, preview, revision)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                instance_id,
                display_name,
                source,
                preview,
                Uuid::new_v4().to_string()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Remove exactly one draft from this disposable database. All rows in
    /// this store are disabled by construction; no provider is uninstalled
    /// and no executable, live state, or original settings are touched.
    pub fn remove_disabled_draft(&self, id: &str) -> Result<bool, StoreError> {
        // Persisted project drafts can only be removed against a displayed
        // revision. Preserve the existing scratch API's ID-only deletion.
        if self.project.is_some() || !valid_id(id) {
            return Err(StoreError::InvalidDraft);
        }
        let mut conn = self.connect(false)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx.execute("DELETE FROM acp_drafts WHERE instance_id = ?1", [id])?;
        if removed > 1 {
            return Err(StoreError::Storage);
        }
        tx.commit()?;
        Ok(removed == 1)
    }

    /// Remove the displayed disabled draft, never a rename or replacement
    /// that changed its revision while the confirmation was open.
    /// A successful change uses the same `Renamed` result as a label update.
    pub fn remove_disabled_draft_revision(
        &self,
        id: &str,
        expected_revision: &str,
    ) -> Result<RenameDraftResult, StoreError> {
        if !valid_id(id) || !valid_revision(expected_revision) {
            return Err(StoreError::InvalidDraft);
        }
        let mut conn = self.connect(false)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let revision = tx
            .query_row(
                "SELECT revision FROM acp_drafts WHERE instance_id = ?1",
                [id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(revision) = revision else {
            return Ok(RenameDraftResult::Missing);
        };
        if !valid_revision(&revision) {
            return Err(StoreError::Storage);
        }
        if revision != expected_revision {
            return Ok(RenameDraftResult::Conflict);
        }
        if tx.execute(
            "DELETE FROM acp_drafts WHERE instance_id = ?1 AND revision = ?2",
            [id, expected_revision],
        )? != 1
        {
            return Err(StoreError::Storage);
        }
        tx.commit()?;
        Ok(RenameDraftResult::Renamed)
    }

    /// Change only the display label of an existing disabled draft.
    /// The revision belongs to this row generation, not just to its ID, so
    /// stale clients cannot rename a replacement that reused the same ID.
    pub fn rename_disabled_draft(
        &self,
        id: &str,
        expected_revision: &str,
        display_name: Option<&str>,
    ) -> Result<RenameDraftResult, StoreError> {
        if !valid_id(id)
            || !valid_revision(expected_revision)
            || !valid_display(display_name)
            || display_name
                .is_some_and(|name| name.is_empty() || name.trim_matches(rename_whitespace) != name)
        {
            return Err(StoreError::InvalidDraft);
        }
        let mut conn = self.connect(false)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx
            .query_row(
                "SELECT revision, display_name, preview FROM acp_drafts WHERE instance_id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((revision, previous, preview)) = row else {
            return Ok(RenameDraftResult::Missing);
        };
        if !valid_revision(&revision) {
            return Err(StoreError::Storage);
        }
        if revision != expected_revision {
            return Ok(RenameDraftResult::Conflict);
        }
        if !valid_display(previous.as_deref()) || preview.len() > MAX_DRAFT_BYTES {
            return Err(StoreError::Storage);
        }
        let mut preview: Value = serde_json::from_str(&preview).map_err(|_| StoreError::Storage)?;
        if preview.get("instanceId").and_then(Value::as_str) != Some(id) {
            return Err(StoreError::Storage);
        }
        let instance = preview
            .get_mut("instance")
            .and_then(Value::as_object_mut)
            .ok_or(StoreError::Storage)?;
        let current = instance.get("displayName");
        let matching_name = match (current, previous.as_deref()) {
            (None, None) => true,
            (Some(Value::String(current)), Some(previous)) => current == previous,
            _ => false,
        };
        if instance.get("enabled").and_then(Value::as_bool) != Some(false) || !matching_name {
            return Err(StoreError::Storage);
        }
        if previous.as_deref() == display_name {
            return Ok(RenameDraftResult::Renamed);
        }
        if let Some(name) = display_name {
            instance.insert("displayName".into(), Value::String(name.into()));
        } else {
            instance.remove("displayName");
        }
        let preview = serde_json::to_string(&preview).map_err(|_| StoreError::Storage)?;
        if preview.len() > MAX_DRAFT_BYTES {
            return Err(StoreError::Limit);
        }
        if tx.execute(
            "UPDATE acp_drafts SET display_name = ?1, preview = ?2, revision = ?3
             WHERE instance_id = ?4 AND revision = ?5",
            params![
                display_name,
                preview,
                Uuid::new_v4().to_string(),
                id,
                expected_revision
            ],
        )? != 1
        {
            return Err(StoreError::Storage);
        }
        tx.commit()?;
        Ok(RenameDraftResult::Renamed)
    }

    /// Replace only the literal command of an app-owned disabled local draft.
    /// Old command data is never returned, and no executable is opened.
    pub fn replace_disabled_local_command(
        &self,
        id: &str,
        expected_revision: &str,
        command_path: &str,
        command_args: &[String],
    ) -> Result<RenameDraftResult, StoreError> {
        let command_path = command_path.trim_matches(rename_whitespace);
        if self.project.is_none()
            || !valid_id(id)
            || !valid_revision(expected_revision)
            || command_path.is_empty()
            || !valid_command_literal(command_path)
            || command_args.len() > 24
            || !command_args.iter().all(|arg| valid_command_literal(arg))
        {
            return Err(StoreError::InvalidDraft);
        }
        let mut conn = self.connect(false)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx
            .query_row(
                "SELECT revision, display_name, source, preview FROM acp_drafts WHERE instance_id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((revision, name, source, preview)) = row else {
            return Ok(RenameDraftResult::Missing);
        };
        if !valid_revision(&revision) {
            return Err(StoreError::Storage);
        }
        if revision != expected_revision {
            return Ok(RenameDraftResult::Conflict);
        }
        if source != "local" || !valid_display(name.as_deref()) || preview.len() > MAX_DRAFT_BYTES {
            return Err(StoreError::Storage);
        }
        let mut preview: Value = serde_json::from_str(&preview).map_err(|_| StoreError::Storage)?;
        let envelope = preview.as_object_mut().ok_or(StoreError::Storage)?;
        if envelope.len() != 3
            || envelope.get("instanceId").and_then(Value::as_str) != Some(id)
            || envelope.get("operation").and_then(Value::as_str) != Some("create")
        {
            return Err(StoreError::Storage);
        }
        let instance = envelope
            .get_mut("instance")
            .and_then(Value::as_object_mut)
            .ok_or(StoreError::Storage)?;
        let matching_name = match (instance.get("displayName"), name.as_deref()) {
            (None, None) => true,
            (Some(Value::String(current)), Some(expected)) => current == expected,
            _ => false,
        };
        if !matching_name
            || instance.get("driver").and_then(Value::as_str) != Some("acpRegistry")
            || instance.get("enabled").and_then(Value::as_bool) != Some(false)
            || instance.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "driver" | "enabled" | "displayName" | "accentColor" | "config"
                )
            })
            || instance.get("accentColor").is_some_and(|value| {
                !value.as_str().is_some_and(|value| {
                    value.len() == 7
                        && value.starts_with('#')
                        && value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
                })
            })
        {
            return Err(StoreError::Storage);
        }
        let config = instance
            .get_mut("config")
            .and_then(Value::as_object_mut)
            .ok_or(StoreError::Storage)?;
        if config.len() != 3
            || config.get("source").and_then(Value::as_str) != Some("local")
            || !valid_local_config(config)
            || !config
                .get("commandPath")
                .and_then(Value::as_str)
                .is_some_and(|path| path.trim_matches(rename_whitespace) == path)
        {
            return Err(StoreError::Storage);
        }
        let args = Value::Array(command_args.iter().cloned().map(Value::String).collect());
        if config["commandPath"].as_str() == Some(command_path) && config["commandArgs"] == args {
            return Ok(RenameDraftResult::Renamed);
        }
        config.insert("commandPath".into(), Value::String(command_path.into()));
        config.insert("commandArgs".into(), args);
        let preview = serde_json::to_string(&preview).map_err(|_| StoreError::Storage)?;
        if preview.len() > MAX_DRAFT_BYTES {
            return Err(StoreError::Limit);
        }
        if tx.execute(
            "UPDATE acp_drafts SET preview = ?1, revision = ?2
             WHERE instance_id = ?3 AND revision = ?4",
            params![preview, Uuid::new_v4().to_string(), id, expected_revision],
        )? != 1
        {
            return Err(StoreError::Storage);
        }
        tx.commit()?;
        Ok(RenameDraftResult::Renamed)
    }

    /// Inspect only the selected revision in the private project draft store.
    /// An exact match is a disabled draft, not evidence that an executable is
    /// present or that a provider can launch. No command metadata is loaded.
    pub fn project_draft_availability(
        &self,
        instance_id: &str,
        revision: &str,
    ) -> Result<ProjectDraftAvailability, StoreError> {
        if self.project.is_none() || !valid_id(instance_id) || !valid_revision(revision) {
            return Err(StoreError::InvalidDraft);
        }
        self.check_project_files(false)?;
        self.check_project_header()?;
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_millis(150))?;
        conn.pragma_update(None, "trusted_schema", false)?;
        let tx = conn.unchecked_transaction()?;
        self.check_identity(&tx)?;
        require_project_schema(&tx)?;
        let stored: Option<(String, String)> = tx
            .query_row(
                "SELECT source, revision FROM acp_drafts WHERE instance_id = ?1",
                [instance_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match stored {
            None => Ok(ProjectDraftAvailability::Missing),
            Some((source, current)) if source != "local" || !valid_revision(&current) => {
                Err(StoreError::Storage)
            }
            Some((_, current)) if current != revision => Ok(ProjectDraftAvailability::Stale),
            Some(_) => Ok(ProjectDraftAvailability::Disabled),
        }
    }

    pub fn list(&self) -> Result<Vec<StoredAcpInstance>, StoreError> {
        let conn = self.connect(false)?;
        let mut query = conn.prepare(
            "SELECT instance_id, display_name, source, revision FROM acp_drafts
             ORDER BY instance_id LIMIT ?1",
        )?;
        let mut rows = query.query([MAX_INSTANCES + 1])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let instance_id: String = row.get(0)?;
            let display_name: Option<String> = row.get(1)?;
            let source = match row.get_ref(2)?.as_str().map_err(|_| StoreError::Storage)? {
                "registry" if self.project.is_none() => AcpSource::Registry,
                "local" => AcpSource::Local,
                _ => return Err(StoreError::Storage),
            };
            let revision: String = row.get(3)?;
            if result.len() >= MAX_INSTANCES
                || !valid_revision(&revision)
                || !valid_id(&instance_id)
                || !valid_display(display_name.as_deref())
            {
                return Err(StoreError::Storage);
            }
            result.push(StoredAcpInstance {
                instance_id,
                display_name,
                source,
                enabled: false,
                revision,
            });
        }
        Ok(result)
    }

    pub fn ids(&self) -> Result<HashSet<String>, StoreError> {
        Ok(self
            .list()?
            .into_iter()
            .map(|item| item.instance_id)
            .collect())
    }

    fn connect(&self, create: bool) -> Result<Connection, StoreError> {
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        if self.project.is_some() {
            self.check_project_files(false)?;
        } else if create {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let conn = Connection::open_with_flags(&self.path, flags)?;
        conn.busy_timeout(Duration::from_millis(150))?;
        conn.pragma_update(None, "trusted_schema", false)?;
        if !create {
            self.check_identity(&conn)?;
            if self.project.is_some() {
                require_project_schema(&conn)?;
            }
        }
        Ok(conn)
    }

    fn check_identity(&self, conn: &Connection) -> Result<(), StoreError> {
        let application_id: u32 =
            conn.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if (application_id, version) != (self.app_id(), VERSION) {
            return Err(StoreError::Storage);
        }
        Ok(())
    }

    fn check_project_files(&self, allow_missing: bool) -> Result<bool, StoreError> {
        let project = self.project.as_ref().ok_or(StoreError::Storage)?;
        let meta = fs::symlink_metadata(&project.path).map_err(|_| StoreError::Storage)?;
        if !project.matches_directory(&meta) {
            return Err(StoreError::Storage);
        }
        let has_database = match fs::symlink_metadata(&self.path) {
            Ok(meta) if project.matches_file(&meta) => true,
            Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => false,
            _ => return Err(StoreError::Storage),
        };
        match fs::symlink_metadata(project.path.join(PROJECT_STORE_JOURNAL_FILE)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Ok(meta) if has_database && project.matches_file(&meta) => (),
            _ => return Err(StoreError::Storage),
        }
        // Rollback journal only; do not open or delete sidecars belonging to an
        // unrelated SQLite connection even if the main header looks valid.
        for suffix in ["-wal", "-shm"] {
            match fs::symlink_metadata(project.path.join(format!("{PROJECT_STORE_FILE}{suffix}"))) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                _ => return Err(StoreError::Storage),
            }
        }
        Ok(has_database)
    }

    fn check_project_header(&self) -> Result<(), StoreError> {
        let project = self.project.as_ref().ok_or(StoreError::Storage)?;
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
            options.custom_flags(flags.bits() as i32);
        }
        let mut file = options.open(&self.path).map_err(|_| StoreError::Storage)?;
        if !project.matches_file(&file.metadata().map_err(|_| StoreError::Storage)?) {
            return Err(StoreError::Storage);
        }
        let mut header = [0_u8; 100];
        file.read_exact(&mut header)
            .map_err(|_| StoreError::Storage)?;
        if &header[..16] != b"SQLite format 3\0"
            || header[18..20] != [1, 1]
            || header[60..64] != VERSION.to_be_bytes()
            || header[68..72] != PROJECT_APPLICATION_ID.to_be_bytes()
        {
            return Err(StoreError::Storage);
        }
        Ok(())
    }
}

impl ProjectDirectory {
    fn check(path: &Path) -> Result<Self, StoreError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if !path.is_absolute() {
                return Err(StoreError::Storage);
            }
            // Strip trailing slash before checking that the leaf is not a
            // symlink, and remember its identity across subsequent opens.
            let leaf = path.file_name().ok_or(StoreError::Storage)?;
            let parent = path.parent().ok_or(StoreError::Storage)?;
            let path = parent.join(leaf);
            let meta = fs::symlink_metadata(&path).map_err(|_| StoreError::Storage)?;
            if !meta.is_dir() {
                return Err(StoreError::Storage);
            }
            let this = Self {
                path: fs::canonicalize(&path).map_err(|_| StoreError::Storage)?,
                uid: meta.uid(),
                device: meta.dev(),
                inode: meta.ino(),
            };
            if !this.matches_directory(&meta) {
                return Err(StoreError::Storage);
            }
            Ok(this)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(StoreError::Storage)
        }
    }

    #[cfg(unix)]
    fn matches_directory(&self, meta: &Metadata) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        meta.is_dir()
            && meta.mode() & 0o777 == 0o700
            && meta.uid() == self.uid
            && meta.dev() == self.device
            && meta.ino() == self.inode
    }

    #[cfg(unix)]
    fn matches_file(&self, meta: &Metadata) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        meta.is_file()
            && meta.mode() & 0o7777 == 0o600
            && meta.uid() == self.uid
            && meta.dev() == self.device
            && meta.nlink() == 1
    }

    #[cfg(not(unix))]
    fn matches_directory(&self, _: &Metadata) -> bool {
        false
    }

    #[cfg(not(unix))]
    fn matches_file(&self, _: &Metadata) -> bool {
        false
    }
}

fn require_project_schema(conn: &Connection) -> Result<(), StoreError> {
    let schema_matches = conn.query_row(
        "SELECT COUNT(*) = 1 AND COUNT(CASE WHEN name = 'acp_drafts' AND type = 'table'
             AND sql = ?1 THEN 1 END) = 1 FROM sqlite_schema WHERE sql IS NOT NULL",
        [CREATE_DRAFTS],
        |row| row.get::<_, bool>(0),
    )?;
    if !schema_matches {
        return Err(StoreError::Storage);
    }
    Ok(())
}

fn valid_command_literal(value: &str) -> bool {
    value.len() <= 512 && !value.chars().any(char::is_control)
}

fn valid_local_config(config: &serde_json::Map<String, Value>) -> bool {
    config
        .get("commandPath")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty() && valid_command_literal(value))
        && config
            .get("commandArgs")
            .and_then(Value::as_array)
            .is_some_and(|args| {
                args.len() <= 24
                    && args
                        .iter()
                        .all(|arg| arg.as_str().is_some_and(valid_command_literal))
            })
}

pub(crate) fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    id.len() <= 64
        && bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_display(name: Option<&str>) -> bool {
    name.is_none_or(|name| name.len() <= MAX_DISPLAY_BYTES && !name.chars().any(char::is_control))
}

pub(crate) fn valid_revision(revision: &str) -> bool {
    revision.len() == 36
        && Uuid::try_parse(revision).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == revision
        })
}

fn rename_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
        '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Barrier, thread};

    use serde_json::json;

    use super::*;
    use crate::acp_instance_draft::AcpInstanceDraft;

    fn draft(input: Value) -> CreateAcpInstance {
        serde_json::from_value::<AcpInstanceDraft>(input)
            .expect("decode test draft")
            .prepare(&HashSet::new())
            .expect("prepare test draft")
    }

    fn registry(id: &str) -> CreateAcpInstance {
        draft(json!({
            "selection": {
                "source": "registry",
                "agentId": "example-agent",
                "authMethodId": "not-persisted"
            },
            "instanceIdOverride": id,
            "label": "Example"
        }))
    }

    #[test]
    fn opens_multiple_times_and_reads_disabled_records_in_id_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        assert!(store.list().unwrap().is_empty());
        store.create(registry("zRegistry")).unwrap();
        store
            .create(draft(json!({
                "selection": {
                    "source": "local",
                    "commandPath": "/missing/untrusted-executable",
                    "commandArgs": ["literally; not invoked"]
                },
                "instanceIdOverride": "aLocal"
            })))
            .unwrap();
        let conn = store.connect(false).unwrap();
        let preview: String = conn
            .query_row(
                "SELECT preview FROM acp_drafts WHERE instance_id = 'zRegistry'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!preview.contains("not-persisted"));
        let envelope: Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(envelope["instance"]["enabled"], false);
        let preview: String = conn
            .query_row(
                "SELECT preview FROM acp_drafts WHERE instance_id = 'aLocal'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let envelope: Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(
            envelope["instance"]["config"]["commandArgs"][0],
            "literally; not invoked"
        );
        drop(conn);
        let revisions = store
            .list()
            .unwrap()
            .into_iter()
            .map(|row| row.revision)
            .collect::<Vec<_>>();
        assert!(revisions.iter().all(|revision| valid_revision(revision)));
        assert_ne!(revisions[0], revisions[1]);
        drop(store);

        let store = AcpInstanceStore::open(&dir).unwrap();
        assert_eq!(
            store.list().unwrap(),
            vec![
                StoredAcpInstance {
                    instance_id: "aLocal".into(),
                    display_name: None,
                    source: AcpSource::Local,
                    enabled: false,
                    revision: revisions[0].clone(),
                },
                StoredAcpInstance {
                    instance_id: "zRegistry".into(),
                    display_name: Some("Example".into()),
                    source: AcpSource::Registry,
                    enabled: false,
                    revision: revisions[1].clone(),
                }
            ]
        );
        assert_eq!(
            store.ids().unwrap(),
            HashSet::from(["aLocal".into(), "zRegistry".into()])
        );
    }

    #[test]
    fn one_concurrent_create_wins_duplicate_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        let gate = Barrier::new(2);
        thread::scope(|scope| {
            let create = || {
                gate.wait();
                store.create(registry("sameId"))
            };
            let a = scope.spawn(create);
            let b = scope.spawn(create);
            let a = a.join().unwrap();
            let b = b.join().unwrap();
            assert!(matches!(
                (a, b),
                (Ok(()), Err(StoreError::Collision)) | (Err(StoreError::Collision), Ok(()))
            ));
        });
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn remove_only_deletes_exact_inactive_id_and_keeps_other_draft() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        store.create(registry("ToRemove")).unwrap();
        store
            .create(draft(json!({
                "selection": {
                    "source": "local",
                    "commandPath": "/missing/literal-path",
                    "commandArgs": ["never executed"]
                },
                "instanceIdOverride": "toRemove",
                "label": "Other disabled draft"
            })))
            .unwrap();
        let rows = store.list().unwrap();
        let other = rows
            .iter()
            .find(|row| row.instance_id == "toRemove")
            .unwrap();
        let get_preview = |store: &AcpInstanceStore| {
            store
                .connect(false)
                .unwrap()
                .query_row(
                    "SELECT preview FROM acp_drafts WHERE instance_id = ?1",
                    ["toRemove"],
                    |row| row.get::<_, String>(0),
                )
                .unwrap()
        };
        let before = get_preview(&store);
        for bad in [
            "",
            "../ToRemove",
            "ToRemove\0",
            "ToRemove'; --",
            &"x".repeat(65),
        ] {
            assert_eq!(
                store.remove_disabled_draft(bad),
                Err(StoreError::InvalidDraft)
            );
        }
        assert_eq!(store.remove_disabled_draft("unknown"), Ok(false));
        assert_eq!(store.list().unwrap(), rows);
        assert_eq!(store.remove_disabled_draft("ToRemove"), Ok(true));
        assert_eq!(store.remove_disabled_draft("ToRemove"), Ok(false));
        drop(store);
        let reopened = AcpInstanceStore::open(&dir).unwrap();
        assert_eq!(
            reopened.list().unwrap().iter().collect::<Vec<_>>(),
            vec![other]
        );
        assert_eq!(get_preview(&reopened), before);
    }

    #[test]
    fn concurrent_remove_reports_exactly_one_deleted_row() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        store.create(registry("single")).unwrap();
        let gate = Barrier::new(2);
        thread::scope(|scope| {
            let remove = || {
                gate.wait();
                store.remove_disabled_draft("single")
            };
            let a = scope.spawn(remove);
            let b = scope.spawn(remove);
            assert!(matches!(
                (a.join().unwrap(), b.join().unwrap()),
                (Ok(true), Ok(false)) | (Ok(false), Ok(true))
            ));
        });
        assert!(store.list().unwrap().is_empty());
    }

    fn read_preview(store: &AcpInstanceStore, id: &str) -> Value {
        let raw: String = store
            .connect(false)
            .unwrap()
            .query_row(
                "SELECT preview FROM acp_drafts WHERE instance_id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    #[test]
    fn rename_updates_only_the_disabled_drafts_label_and_revision() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        store.create(registry("First")).unwrap();
        store.create(registry("Second")).unwrap();
        let before = store.list().unwrap();
        let mut expected = read_preview(&store, "First");
        let peer = read_preview(&store, "Second");

        assert_eq!(
            store.rename_disabled_draft("First", &before[0].revision, Some("Different 名")),
            Ok(RenameDraftResult::Renamed),
        );
        let renamed = store.list().unwrap();
        assert_ne!(renamed[0].revision, before[0].revision);
        assert_eq!(renamed[0].display_name.as_deref(), Some("Different 名"));
        assert_eq!(renamed[0].instance_id, before[0].instance_id);
        assert_eq!(renamed[0].source, before[0].source);
        assert!(!renamed[0].enabled);
        assert_eq!(renamed[1], before[1]);
        expected["instance"]["displayName"] = json!("Different 名");
        assert_eq!(read_preview(&store, "First"), expected);

        assert_eq!(
            store.rename_disabled_draft("First", &renamed[0].revision, Some("Different 名")),
            Ok(RenameDraftResult::Renamed),
        );
        assert_eq!(store.list().unwrap(), renamed);
        assert_eq!(
            store.rename_disabled_draft("First", &before[0].revision, Some("Stale")),
            Ok(RenameDraftResult::Conflict),
        );
        assert_eq!(
            store.rename_disabled_draft("First", &renamed[0].revision, None),
            Ok(RenameDraftResult::Renamed),
        );
        let cleared = store.list().unwrap();
        assert_eq!(cleared[0].display_name, None);
        assert_ne!(cleared[0].revision, renamed[0].revision);
        expected["instance"]
            .as_object_mut()
            .unwrap()
            .remove("displayName");
        assert_eq!(read_preview(&store, "First"), expected);
        assert_eq!(read_preview(&store, "Second"), peer);
    }

    #[test]
    fn stale_revision_cannot_rename_a_recreated_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        store.create(registry("Reused")).unwrap();
        let first = store.list().unwrap().remove(0);
        assert_eq!(store.remove_disabled_draft("Reused"), Ok(true));
        assert_eq!(
            store.rename_disabled_draft("Reused", &first.revision, Some("Stale")),
            Ok(RenameDraftResult::Missing),
        );
        store.create(registry("Reused")).unwrap();
        let second = store.list().unwrap().remove(0);
        assert_ne!(first.revision, second.revision);
        assert_eq!(
            store.rename_disabled_draft("Reused", &first.revision, Some("Stale")),
            Ok(RenameDraftResult::Conflict),
        );
        assert_eq!(store.list().unwrap(), vec![second]);
    }

    #[test]
    fn rejects_malformed_or_oversize_names_and_concurrent_updates() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        store.create(registry("Race")).unwrap();
        let before = store.list().unwrap();
        let revision = before[0].revision.as_str();
        for (id, expected, name) in [
            ("../Race", revision, "Valid"),
            ("Race", "not-a-revision", "Valid"),
            ("Race", "00000000-0000-0000-0000-000000000000", "Valid"),
            ("Race", revision, ""),
            ("Race", revision, " surrounding "),
            ("Race", revision, "Control\nname"),
            ("Race", revision, &"🦀".repeat(65)),
        ] {
            assert_eq!(
                store.rename_disabled_draft(id, expected, Some(name)),
                Err(StoreError::InvalidDraft),
            );
        }
        assert_eq!(store.list().unwrap(), before);
        let gate = Barrier::new(2);
        let (a, b) = thread::scope(|scope| {
            let rename = |name| {
                gate.wait();
                store.rename_disabled_draft("Race", revision, Some(name))
            };
            let a = scope.spawn(move || rename("First writer"));
            let b = scope.spawn(move || rename("Second writer"));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert!(matches!(
            (a, b),
            (
                Ok(RenameDraftResult::Renamed),
                Ok(RenameDraftResult::Conflict)
            ) | (
                Ok(RenameDraftResult::Conflict),
                Ok(RenameDraftResult::Renamed)
            ),
        ));
        let after = store.list().unwrap().remove(0);
        assert_ne!(after.revision, revision);
    }

    #[test]
    fn rename_checks_combined_preview_budget_without_mutating() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        let make = |id: &str, arg_len| {
            draft(json!({
                "selection": {
                    "source": "local",
                    "commandPath": "/missing/literal",
                    "commandArgs": ["x".repeat(arg_len)]
                },
                "instanceIdOverride": id
            }))
        };
        store.create(make("b", 0)).unwrap();
        let base_len = serde_json::to_string(&read_preview(&store, "b"))
            .unwrap()
            .len();
        store.create(make("a", MAX_DRAFT_BYTES - base_len)).unwrap();
        let before = store.list().unwrap();
        let preview = read_preview(&store, "a");
        assert_eq!(
            store.rename_disabled_draft("a", &before[0].revision, Some("Too large in total")),
            Err(StoreError::Limit),
        );
        assert_eq!(store.list().unwrap(), before);
        assert_eq!(read_preview(&store, "a"), preview);
    }

    #[test]
    fn rejects_oversize_drafts_and_caps_instance_count() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        let oversized = draft(json!({
            "selection": {
                "source": "local",
                "commandPath": "/missing/bin",
                "commandArgs": ["x".repeat(MAX_DRAFT_BYTES)]
            }
        }));
        assert_eq!(store.create(oversized), Err(StoreError::Limit));
        let mut bad_id = registry("valid");
        bad_id.instance_id = "../outside".into();
        assert_eq!(store.create(bad_id), Err(StoreError::InvalidDraft));
        assert_eq!(store.list().unwrap().len(), 0);
        for i in 0..MAX_INSTANCES {
            store.create(registry(&format!("instance{i}"))).unwrap();
        }
        assert_eq!(store.create(registry("overflow")), Err(StoreError::Limit));
        assert_eq!(store.list().unwrap().len(), MAX_INSTANCES);
    }

    #[test]
    fn corrupt_foreign_and_future_databases_are_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        fs::write(&path, "not a database").unwrap();
        assert_eq!(
            AcpInstanceStore::open(&dir).unwrap_err(),
            StoreError::Storage
        );
        assert_eq!(fs::read(&path).unwrap(), b"not a database");

        fs::remove_file(&path).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute("CREATE TABLE unrelated (id INTEGER)", [])
            .unwrap();
        drop(conn);
        assert_eq!(
            AcpInstanceStore::open(&dir).unwrap_err(),
            StoreError::Storage
        );

        fs::remove_file(&path).unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        store
            .connect(false)
            .unwrap()
            .pragma_update(None, "user_version", VERSION + 1)
            .unwrap();
        assert_eq!(
            AcpInstanceStore::open(&dir).unwrap_err(),
            StoreError::Storage
        );
        assert_eq!(store.list(), Err(StoreError::Storage));
        assert_eq!(
            store.remove_disabled_draft("valid"),
            Err(StoreError::Storage)
        );
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_a_database_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let target = target_dir.path().join(STORE_FILE);
        fs::write(&target, "other state").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(STORE_FILE)).unwrap();
        assert_eq!(
            AcpInstanceStore::open(&dir).unwrap_err(),
            StoreError::Storage
        );
        assert_eq!(fs::read(target).unwrap(), b"other state");
    }

    #[cfg(unix)]
    fn project_tempdir() -> TempDir {
        use std::os::unix::fs::PermissionsExt as _;

        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

    #[cfg(unix)]
    fn local_project(id: &str, args: Vec<String>) -> CreateAcpInstance {
        draft(json!({
            "selection": {
                "source": "local",
                "commandPath": "/generated/not-an-agent",
                "commandArgs": args,
            },
            "instanceIdOverride": id,
            "label": "Example project draft",
            "accentColor": "#AaBB44"
        }))
    }

    #[cfg(unix)]
    #[test]
    fn command_replace_preserves_inert_metadata_and_rotates_only_on_change() {
        let state = project_tempdir();
        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        store.create(local_project("draft", vec![])).unwrap();
        let old = store.list().unwrap().remove(0);
        let mut expected = read_preview(&store, "draft");
        let args = ["", "  literal", "café", "café"].map(str::to_owned);
        let path = "/generated/replacement";
        assert_eq!(
            store.replace_disabled_local_command("draft", &old.revision, path, &args),
            Ok(RenameDraftResult::Renamed),
        );
        let latest = store.list().unwrap().remove(0);
        assert_ne!(latest.revision, old.revision);
        assert_eq!(latest.display_name, old.display_name);
        assert!(!latest.enabled);
        expected["instance"]["config"]["commandPath"] = json!(path);
        expected["instance"]["config"]["commandArgs"] = json!(args);
        assert_eq!(read_preview(&store, "draft"), expected);
        assert_eq!(
            store.replace_disabled_local_command("draft", &old.revision, path, &args),
            Ok(RenameDraftResult::Conflict),
        );
        assert_eq!(
            store.replace_disabled_local_command(
                "draft",
                &latest.revision,
                &format!("  {path}  "),
                &args
            ),
            Ok(RenameDraftResult::Renamed),
        );
        assert_eq!(
            store.replace_disabled_local_command(
                "draft",
                &latest.revision,
                path,
                &vec!["x".repeat(512); 12]
            ),
            Err(StoreError::Limit),
        );
        assert_eq!(
            store.replace_disabled_local_command(
                "draft",
                &latest.revision,
                path,
                &[String::from("bad\narg")]
            ),
            Err(StoreError::InvalidDraft),
        );
        assert_eq!(store.list().unwrap().remove(0), latest);
        drop(store);
        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        assert_eq!(store.list().unwrap().remove(0), latest);
        assert_eq!(read_preview(&store, "draft"), expected);
        store
            .remove_disabled_draft_revision("draft", &latest.revision)
            .unwrap();
        assert_eq!(
            store.replace_disabled_local_command("draft", &latest.revision, path, &args),
            Ok(RenameDraftResult::Missing),
        );
        store.create(local_project("draft", vec![])).unwrap();
        assert_eq!(
            store.replace_disabled_local_command("draft", &latest.revision, path, &args),
            Ok(RenameDraftResult::Conflict),
        );
    }

    #[cfg(unix)]
    #[test]
    fn command_replace_and_rename_share_revision_fence() {
        let state = project_tempdir();
        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        store.create(local_project("draft", vec![])).unwrap();
        let revision = store.list().unwrap().remove(0).revision;
        let barrier = Barrier::new(2);
        let (replace, rename) = thread::scope(|scope| {
            let replace = scope.spawn(|| {
                barrier.wait();
                store.replace_disabled_local_command("draft", &revision, "/generated/changed", &[])
            });
            let rename = scope.spawn(|| {
                barrier.wait();
                store.rename_disabled_draft("draft", &revision, Some("Changed"))
            });
            (replace.join().unwrap(), rename.join().unwrap())
        });
        assert!(matches!(
            (replace, rename),
            (
                Ok(RenameDraftResult::Renamed),
                Ok(RenameDraftResult::Conflict)
            ) | (
                Ok(RenameDraftResult::Conflict),
                Ok(RenameDraftResult::Renamed)
            )
        ));
    }

    #[cfg(unix)]
    #[test]
    fn command_replace_rejects_scratch_and_non_inert_stored_shape() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch = AcpInstanceStore::open(&scratch).unwrap();
        assert_eq!(
            scratch.replace_disabled_local_command(
                "draft",
                &Uuid::new_v4().to_string(),
                "literal",
                &[]
            ),
            Err(StoreError::InvalidDraft),
        );
        let state = project_tempdir();
        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        store.create(local_project("draft", vec![])).unwrap();
        let revision = store.list().unwrap().remove(0).revision;
        let mut altered = read_preview(&store, "draft");
        altered["instance"]["config"]["foreign"] = json!(true);
        store
            .connect(false)
            .unwrap()
            .execute(
                "UPDATE acp_drafts SET preview = ?1 WHERE instance_id = 'draft'",
                [altered.to_string()],
            )
            .unwrap();
        assert_eq!(
            store.replace_disabled_local_command("draft", &revision, "literal", &[]),
            Err(StoreError::Storage),
        );
        assert_eq!(read_preview(&store, "draft"), altered);
    }

    #[cfg(unix)]
    #[test]
    fn project_drafts_are_local_inert_and_persist_across_restart() {
        use std::os::unix::fs::PermissionsExt as _;

        let state = project_tempdir();
        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        assert_eq!(
            fs::metadata(state.path().join(PROJECT_STORE_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(store.list().unwrap().is_empty());
        assert_eq!(
            store.create(registry("notLocal")),
            Err(StoreError::InvalidDraft)
        );
        for args in [
            vec!["x".repeat(513)],
            vec!["embedded\nline".into()],
            vec![String::new(); 25],
        ] {
            assert_eq!(
                store.create(local_project("bad", args)),
                Err(StoreError::InvalidDraft)
            );
        }
        let literal = "literal $(input);  spaces  ";
        store
            .create(local_project(
                "myLocal",
                vec![literal.into(), String::new()],
            ))
            .unwrap();
        let original = store.list().unwrap().remove(0);
        assert!(!original.enabled);
        assert_eq!(original.source, AcpSource::Local);
        assert_eq!(
            store.remove_disabled_draft("myLocal"),
            Err(StoreError::InvalidDraft)
        );
        assert_ne!(
            store
                .connect(false)
                .unwrap()
                .pragma_query_value(None, "application_id", |row| row.get::<_, u32>(0))
                .unwrap(),
            APPLICATION_ID,
        );
        drop(store);

        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        let mut rows = store.list().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows.remove(0), original);
        let persisted = read_preview(&store, "myLocal");
        assert_eq!(persisted["instance"]["enabled"], false);
        assert_eq!(persisted["instance"]["accentColor"], "#AaBB44");
        assert_eq!(
            persisted["instance"]["config"]["commandArgs"],
            json!([literal, ""])
        );
        assert!(
            persisted["instance"]["config"]
                .get("authMethodId")
                .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_availability_requires_exact_local_revision_and_rejects_aba() {
        let state = project_tempdir();
        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        store.create(local_project("Draft", vec![])).unwrap();
        store.create(local_project("sibling", vec![])).unwrap();
        let rows = store.list().unwrap();
        let original = &rows[0].revision;
        let sibling = &rows[1].revision;
        let db = state.path().join(PROJECT_STORE_FILE);
        let bytes_before_read = fs::read(&db).unwrap();
        assert_eq!(
            store.project_draft_availability("Draft", original),
            Ok(ProjectDraftAvailability::Disabled)
        );
        assert_eq!(
            store.project_draft_availability("Draft", sibling),
            Ok(ProjectDraftAvailability::Stale)
        );
        assert_eq!(
            store.project_draft_availability("draft", original),
            Ok(ProjectDraftAvailability::Missing)
        );
        assert_eq!(
            store.project_draft_availability("invalid/id", original),
            Err(StoreError::InvalidDraft)
        );
        assert_eq!(
            store.project_draft_availability("Draft", "00000000-0000-4000-8000-00000000000A"),
            Err(StoreError::InvalidDraft)
        );
        assert_eq!(fs::read(&db).unwrap(), bytes_before_read);
        assert!(!state.path().join(PROJECT_STORE_JOURNAL_FILE).exists());

        let foreign = project_tempdir();
        let foreign_store = AcpInstanceStore::open_project(foreign.path()).unwrap();
        foreign_store
            .create(local_project("Draft", vec![]))
            .unwrap();
        let foreign_revision = foreign_store.list().unwrap().remove(0).revision;
        assert_eq!(
            store.project_draft_availability("Draft", &foreign_revision),
            Ok(ProjectDraftAvailability::Stale)
        );
        let scratch = AcpInstanceStore::open(&foreign).unwrap();
        assert_eq!(
            scratch.project_draft_availability("Draft", original),
            Err(StoreError::InvalidDraft)
        );

        assert_eq!(
            store.remove_disabled_draft_revision("Draft", original),
            Ok(RenameDraftResult::Renamed)
        );
        assert_eq!(
            store.project_draft_availability("Draft", original),
            Ok(ProjectDraftAvailability::Missing)
        );
        store.create(local_project("Draft", vec![])).unwrap();
        let replacement = store.list().unwrap().remove(0).revision;
        assert_ne!(&replacement, original);
        assert_eq!(
            store.project_draft_availability("Draft", original),
            Ok(ProjectDraftAvailability::Stale)
        );
        assert_eq!(
            store.project_draft_availability("Draft", &replacement),
            Ok(ProjectDraftAvailability::Disabled)
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_availability_does_not_decode_command_or_accept_foreign_source() {
        let state = project_tempdir();
        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        store.create(local_project("exact", vec![])).unwrap();
        store.create(local_project("sibling", vec![])).unwrap();
        let rows = store.list().unwrap();
        let exact = &rows[0].revision;
        let sibling = &rows[1].revision;
        let writer = store.connect(false).unwrap();
        writer
            .execute(
                "UPDATE acp_drafts SET preview = 'not-json' WHERE instance_id = 'exact'",
                [],
            )
            .unwrap();
        writer
            .execute(
                "UPDATE acp_drafts SET source = 'registry' WHERE instance_id = 'sibling'",
                [],
            )
            .unwrap();
        assert_eq!(
            store.project_draft_availability("exact", exact),
            Ok(ProjectDraftAvailability::Disabled)
        );
        assert_eq!(
            store.project_draft_availability("sibling", sibling),
            Err(StoreError::Storage)
        );
        writer
            .execute(
                "UPDATE acp_drafts SET revision = 'invalid' WHERE instance_id = 'exact'",
                [],
            )
            .unwrap();
        assert_eq!(
            store.project_draft_availability("exact", exact),
            Err(StoreError::Storage)
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_revisioned_delete_serializes_with_rename_and_rejects_replacement() {
        let state = project_tempdir();
        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        store.create(local_project("draft", vec![])).unwrap();
        let original = store.list().unwrap().remove(0).revision;
        let barrier = Barrier::new(2);
        let (rename, remove) = thread::scope(|tasks| {
            let rename = tasks.spawn(|| {
                barrier.wait();
                store
                    .rename_disabled_draft("draft", &original, Some("Updated"))
                    .unwrap()
            });
            let remove = tasks.spawn(|| {
                barrier.wait();
                store
                    .remove_disabled_draft_revision("draft", &original)
                    .unwrap()
            });
            (rename.join().unwrap(), remove.join().unwrap())
        });
        match (rename, remove) {
            (RenameDraftResult::Renamed, RenameDraftResult::Conflict) => {
                let renamed = store.list().unwrap().remove(0);
                assert_eq!(renamed.display_name.as_deref(), Some("Updated"));
                assert_eq!(
                    store.remove_disabled_draft_revision("draft", &renamed.revision),
                    Ok(RenameDraftResult::Renamed)
                );
            }
            (RenameDraftResult::Missing, RenameDraftResult::Renamed) => {}
            other => panic!("unexpected mutation result: {other:?}"),
        }
        assert!(store.list().unwrap().is_empty());
        store.create(local_project("draft", vec![])).unwrap();
        let new = store.list().unwrap().remove(0).revision;
        assert_ne!(new, original);
        assert_eq!(
            store.remove_disabled_draft_revision("draft", &original),
            Ok(RenameDraftResult::Conflict)
        );
        assert_eq!(
            store.remove_disabled_draft_revision("draft", &new),
            Ok(RenameDraftResult::Renamed)
        );
        assert_eq!(
            store.remove_disabled_draft_revision("draft", &new),
            Ok(RenameDraftResult::Missing)
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_store_refuses_foreign_headers_spoofed_schemas_and_nonprivate_paths() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let state = project_tempdir();
        let path = state.path().join(PROJECT_STORE_FILE);
        let foreign = tempfile::tempdir().unwrap();
        let foreign_db = foreign.path().join(STORE_FILE);
        AcpInstanceStore::open(&foreign)
            .unwrap()
            .create(registry("scratch"))
            .unwrap();
        fs::copy(&foreign_db, &path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let original = fs::read(&path).unwrap();
        assert_eq!(
            AcpInstanceStore::open_project(state.path()).unwrap_err(),
            StoreError::Storage
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        let spoofed = Connection::open(&path).unwrap();
        spoofed
            .pragma_update(None, "application_id", PROJECT_APPLICATION_ID)
            .unwrap();
        spoofed
            .execute("CREATE TABLE unrelated (id INTEGER)", [])
            .unwrap();
        drop(spoofed);
        let original = fs::read(&path).unwrap();
        assert_eq!(
            AcpInstanceStore::open_project(state.path()).unwrap_err(),
            StoreError::Storage
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::remove_file(&path).unwrap();

        symlink(&foreign_db, &path).unwrap();
        assert_eq!(
            AcpInstanceStore::open_project(state.path()).unwrap_err(),
            StoreError::Storage
        );
        fs::remove_file(&path).unwrap();
        fs::hard_link(&foreign_db, &path).unwrap();
        assert_eq!(
            AcpInstanceStore::open_project(state.path()).unwrap_err(),
            StoreError::Storage
        );
        fs::remove_file(&path).unwrap();

        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        let journal = state.path().join(PROJECT_STORE_JOURNAL_FILE);
        symlink(&foreign_db, &journal).unwrap();
        assert_eq!(store.list(), Err(StoreError::Storage));
        assert_eq!(
            AcpInstanceStore::open_project(state.path()).unwrap_err(),
            StoreError::Storage
        );
        fs::remove_file(&journal).unwrap();

        let wal = state.path().join(format!("{PROJECT_STORE_FILE}-wal"));
        fs::write(&wal, b"unrelated").unwrap();
        assert_eq!(store.list(), Err(StoreError::Storage));
        assert_eq!(fs::read(&wal).unwrap(), b"unrelated");
        fs::remove_file(wal).unwrap();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert_eq!(store.list(), Err(StoreError::Storage));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(state.path(), fs::Permissions::from_mode(0o750)).unwrap();
        assert_eq!(store.list(), Err(StoreError::Storage));
        assert_eq!(
            AcpInstanceStore::open_project(state.path()).unwrap_err(),
            StoreError::Storage
        );
        fs::set_permissions(state.path(), fs::Permissions::from_mode(0o700)).unwrap();

        let alias = foreign.path().join("alias");
        symlink(state.path(), &alias).unwrap();
        assert_eq!(
            AcpInstanceStore::open_project(&alias.join("")).unwrap_err(),
            StoreError::Storage
        );
        assert!(store.list().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn project_preflight_does_not_create_mutate_or_recover_state() {
        use std::os::unix::fs::PermissionsExt as _;

        let state = project_tempdir();
        let db = state.path().join(PROJECT_STORE_FILE);
        let journal = state.path().join(PROJECT_STORE_JOURNAL_FILE);

        assert_eq!(
            AcpInstanceStore::validate_existing_project(state.path()),
            Ok(())
        );
        assert!(fs::read_dir(state.path()).unwrap().next().is_none());

        fs::write(&journal, b"unrelated").unwrap();
        fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            AcpInstanceStore::validate_existing_project(state.path()),
            Err(StoreError::Storage)
        );
        assert_eq!(fs::read(&journal).unwrap(), b"unrelated");
        assert!(!db.exists());
        fs::remove_file(&journal).unwrap();

        fs::File::create(&db).unwrap();
        fs::set_permissions(&db, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            AcpInstanceStore::validate_existing_project(state.path()),
            Err(StoreError::Storage)
        );
        assert_eq!(fs::metadata(&db).unwrap().len(), 0);
        fs::remove_file(&db).unwrap();

        let store = AcpInstanceStore::open_project(state.path()).unwrap();
        store.create(local_project("actual", vec![])).unwrap();
        let original = fs::read(&db).unwrap();
        assert_eq!(
            AcpInstanceStore::validate_existing_project(state.path()),
            Ok(())
        );
        assert_eq!(fs::read(&db).unwrap(), original);
        assert!(!journal.exists());
    }
}
