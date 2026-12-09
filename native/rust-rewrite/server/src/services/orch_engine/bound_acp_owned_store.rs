//! Exclusive scratch persistence for the explicitly owned ACP route.
//!
//! The normal path seeds a fresh project and thread. The selected path
//! consumes a private disposable catalog and creates its exact selected
//! thread via a durable command. No existing workspace path is accepted.
//! Filesystem privacy here is against other OS users, not a sandbox for a
//! provider process running under the same UID.

use std::path::{Path, PathBuf};

#[cfg(unix)]
use serde_json::json;

use super::bound_acp_selected_enrollment::SelectedEnrollmentProof;
#[cfg(unix)]
use super::{
    command::ServerCommand, project_selected_thread_create::commit_selected_thread_create,
};

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;

use super::{
    bound_acp_model_policy::BoundAcpModelEligibility,
    bound_acp_retained_open::RetainedScratchIdentity,
    bound_acp_retained_provenance::RETAINED_SEND_SCHEMA,
    bound_acp_selected_retained_snapshot::SelectedRetiredProof,
    dormant_shell_owner::DormantBoundSeed,
    ids::{ProjectId, ProviderInstanceId, ThreadId, Timestamp},
    outbox_sqlite::SqliteOutbox,
};

const RETENTION_SCHEMA: &str = "
    CREATE TABLE bound_acp_retention (
        singleton INTEGER PRIMARY KEY CHECK (singleton=1),
        generation TEXT NOT NULL,
        project_id TEXT NOT NULL,
        thread_id TEXT NOT NULL,
        instance_id TEXT NOT NULL,
        lifecycle TEXT NOT NULL CHECK (lifecycle IN ('owned','retired-clean'))
    ) STRICT;";

struct Retention {
    identity: RetainedScratchIdentity,
    generation: String,
}

/// Explicit, process-local supervisor custody of a retired generated scratch
/// artifact. It cannot reopen a provider or outbox and is removed on drop.
pub struct BoundAcpRetainedArtifact {
    retention: Retention,
    project: ProjectId,
    thread: ThreadId,
    instance: ProviderInstanceId,
    _root: tempfile::TempDir,
}

impl BoundAcpRetainedArtifact {
    pub(super) fn open_readonly(&self) -> Stored<Store> {
        let store = self.retention.identity.open_readonly()?;
        let valid: bool = store
            .connection()
            .query_row(
                "SELECT EXISTS(
               SELECT 1 FROM bound_acp_retention WHERE singleton=1
                 AND generation=?1 AND project_id=?2 AND thread_id=?3 AND instance_id=?4
                 AND lifecycle='retired-clean'
             )",
                params![
                    self.generation(),
                    self.project.as_str(),
                    self.thread.as_str(),
                    self.instance.as_str()
                ],
                |row| row.get(0),
            )
            .map_err(|_| retention_error())?;
        valid.then_some(store).ok_or_else(retention_error)
    }

    pub(super) fn generation(&self) -> &str {
        &self.retention.generation
    }

    pub(super) fn project(&self) -> &ProjectId {
        &self.project
    }

    pub(super) fn thread(&self) -> &ThreadId {
        &self.thread
    }

    pub(super) fn instance(&self) -> &ProviderInstanceId {
        &self.instance
    }

    pub(super) fn cwd(&self) -> &Path {
        self.retention.identity.cwd()
    }
}

fn retention_error() -> StoreError {
    StoreError("ACP scratch retention unavailable".into())
}

/// Used by first-Send persistence while its exact writer transaction is
/// held. No table is the normal no-retention case; a present mismatched
/// marker, including a retired marker, is never treated as normal.
pub(super) fn is_retained_bound_acp_thread(
    tx: &Transaction<'_>,
    project: &ProjectId,
    thread: &ThreadId,
    instance: &ProviderInstanceId,
) -> Stored<bool> {
    let marker: Option<String> = tx
        .query_row(
            "SELECT type FROM sqlite_schema WHERE name='bound_acp_retention'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match marker.as_deref() {
        None => return Ok(false),
        Some("table") => {}
        Some(_) => return Err(retention_error()),
    }
    let generation: String = tx
        .query_row(
            "SELECT generation FROM bound_acp_retention WHERE singleton=1
             AND project_id=?1 AND thread_id=?2 AND instance_id=?3 AND lifecycle='owned'
             AND typeof(generation)='text' AND octet_length(generation)=36",
            params![project.as_str(), thread.as_str(), instance.as_str()],
            |row| row.get(0),
        )
        .map_err(|_| retention_error())?;
    if uuid::Uuid::parse_str(&generation).is_ok_and(|id| {
        id.get_version() == Some(uuid::Version::Random) && id.hyphenated().to_string() == generation
    }) {
        Ok(true)
    } else {
        Err(retention_error())
    }
}

const THREAD_TITLE: &str = "ACP scratch thread";
const RUNTIME: &str = "approval-required";
const INTERACTION: &str = "default";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScratchThread<'a> {
    id: &'a str,
    project_id: &'a str,
    provider_instance_id: &'a str,
    title: &'static str,
    created_by: &'static str,
    creation_source: &'static str,
    history_origin: &'static str,
    lineage: RootLineage<'a>,
    branch: Option<()>,
    runtime_mode: &'static str,
    interaction_mode: &'static str,
    created_at: &'a str,
    updated_at: &'a str,
    archived_at: Option<()>,
    deleted_at: Option<()>,
    active_provider_thread_id: Option<()>,
    forked_from: Option<()>,
    worktree_path: Option<()>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_selection: Option<SealedModel<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RootLineage<'a> {
    root_thread_id: &'a str,
    parent_thread_id: Option<()>,
    relationship_to_parent: Option<()>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SealedModel<'a> {
    instance_id: &'a str,
    model: &'a str,
}

fn initial_thread_json(
    project: &ProjectId,
    thread: &ThreadId,
    instance: &ProviderInstanceId,
    at: &str,
    model: Option<&str>,
) -> Stored<String> {
    serde_json::to_string(&ScratchThread {
        id: thread.as_str(),
        project_id: project.as_str(),
        provider_instance_id: instance.as_str(),
        title: THREAD_TITLE,
        created_by: "system",
        creation_source: "server",
        history_origin: "native",
        lineage: RootLineage {
            root_thread_id: thread.as_str(),
            parent_thread_id: None,
            relationship_to_parent: None,
        },
        branch: None,
        runtime_mode: RUNTIME,
        interaction_mode: INTERACTION,
        created_at: at,
        updated_at: at,
        archived_at: None,
        deleted_at: None,
        active_provider_thread_id: None,
        forked_from: None,
        worktree_path: None,
        model_selection: model.map(|model| SealedModel {
            instance_id: instance.as_str(),
            model,
        }),
    })
    .map_err(|_| seal_error())
}

#[cfg(unix)]
fn capture_selected_identity(root: &Path) -> Stored<RetainedScratchIdentity> {
    use crate::services::orchestration::db::DATABASE_FILE;
    use rustix::fs::{Mode, OFlags, open};
    use std::{
        fs::{File, Permissions},
        os::unix::fs::{MetadataExt, PermissionsExt},
    };

    let file = File::from(
        open(
            root.join(DATABASE_FILE),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| selected_error())?,
    );
    let meta = file.metadata().map_err(|_| selected_error())?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(selected_error());
    }
    file.set_permissions(Permissions::from_mode(0o600))
        .map_err(|_| selected_error())?;
    drop(file);
    RetainedScratchIdentity::capture_created(root).map_err(|_| selected_error())
}

fn selected_error() -> StoreError {
    StoreError("ACP selected scratch scope unavailable".into())
}

fn event_seed_error() -> StoreError {
    StoreError("ACP dormant event store transfer unavailable".into())
}

fn seal_error() -> StoreError {
    StoreError("ACP scratch model seal unavailable".into())
}
use crate::{
    native_project_store::{
        Project, SelectedActiveCatalogThread, Snapshot, SupervisorDisposableCatalog, Thread,
    },
    services::orchestration::db::{Store, StoreError, Stored},
};

/// Only the disposable owner may create this read-only projection. It
/// carries no worktree path, session details, or catalog write capability.
pub(super) struct BoundAcpCatalog(Snapshot);

impl BoundAcpCatalog {
    pub(super) fn snapshot(&self) -> &Snapshot {
        &self.0
    }
}

struct SelectedCatalogCustody {
    catalog: SupervisorDisposableCatalog,
    selection: SelectedActiveCatalogThread,
    identity: RetainedScratchIdentity,
}

impl SelectedCatalogCustody {
    fn require_current(&self, project: &ProjectId, thread: &ThreadId) -> Stored<()> {
        if self.selection.project_id() != project.as_str()
            || self.selection.thread_id() != thread.as_str()
        {
            return Err(selected_error());
        }
        self.catalog
            .revalidate(&self.selection)
            .map_err(|_| selected_error())
    }
}

/// Opaque custody for a cleanly retired selected catalog thread. No
/// conversion to the ordinary artifact, writer, or provider handle.
pub struct SelectedRetiredArtifact {
    custody: SelectedCatalogCustody,
    project: ProjectId,
    thread: ThreadId,
    instance: ProviderInstanceId,
    enrollment: SelectedEnrollmentProof,
    completed: SelectedRetiredProof,
    _root: tempfile::TempDir,
}

impl SelectedRetiredArtifact {
    pub(super) fn open_readonly(&self) -> Stored<Store> {
        self.custody.require_current(&self.project, &self.thread)?;
        let store = self
            .custody
            .identity
            .open_readonly()
            .map_err(|_| selected_error())?;
        let valid: bool = store
            .connection()
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='bound_acp_retention')
              AND EXISTS(SELECT 1 FROM orchestration_v2_projection_threads t
                JOIN projection_projects p ON p.project_id=t.project_id
                WHERE p.project_id=?1 AND p.title=?2 AND p.workspace_root=?3
                  AND t.thread_id=?4 AND t.title=?5 AND t.provider_instance_id=?6
                  AND p.archived_at IS NULL AND p.deleted_at IS NULL
                  AND t.archived_at IS NULL AND t.deleted_at IS NULL)",
                params![
                    self.project.as_str(),
                    self.custody.selection.project_title(),
                    self.custody.identity.cwd().to_str(),
                    self.thread.as_str(),
                    self.custody.selection.thread_title(),
                    self.instance.as_str()
                ],
                |row| row.get(0),
            )
            .map_err(|_| selected_error())?;
        if !valid {
            return Err(selected_error());
        }
        self.custody.require_current(&self.project, &self.thread)?;
        Ok(store)
    }

    pub(super) fn proof(&self) -> &SelectedRetiredProof {
        &self.completed
    }
    pub(super) fn enrollment(&self) -> &SelectedEnrollmentProof {
        &self.enrollment
    }
}

pub struct BoundAcpOwnedStore {
    store: Store,
    outbox: SqliteOutbox,
    project: ProjectId,
    thread: ThreadId,
    instance: ProviderInstanceId,
    created_at: Timestamp,
    cwd: PathBuf,
    retention: Option<Retention>,
    selected_enrollment: Option<SelectedEnrollmentProof>,
    selected_custody: Option<SelectedCatalogCustody>,
    // Keep the lifetime of the private root beyond both DB connections.
    _root: tempfile::TempDir,
}

impl BoundAcpOwnedStore {
    /// Provision one fresh scratch project and pristine app thread. No
    /// provider session, effects or runs are created by this operation.
    pub fn new(instance: ProviderInstanceId, created_at: Timestamp) -> Stored<Self> {
        Self::new_inner(instance, created_at, None)
    }

    /// Transfer the exact generated event store and attach only the outbox's
    /// second connection to that same database. Never seed or copy rows.
    pub(super) fn from_event_shell_seed(seed: DormantBoundSeed) -> Stored<Self> {
        #[cfg(unix)]
        {
            use crate::services::orchestration::db::DATABASE_FILE;
            use rusqlite::{Connection, OpenFlags};
            use std::os::unix::fs::MetadataExt;

            let model = seed.model();
            let parts = seed.into_parts();
            let root = parts
                .directory
                .path()
                .canonicalize()
                .map_err(|_| event_seed_error())?;
            if parts.cwd != root.join("workspace") {
                return Err(event_seed_error());
            }
            let state = root.join("state");
            let path = state.join(DATABASE_FILE);
            if path.canonicalize().ok().as_deref() != Some(path.as_path())
                || !std::fs::symlink_metadata(&root).is_ok_and(|meta| {
                    meta.is_dir()
                        && meta.mode() & 0o077 == 0
                        && meta.uid() == rustix::process::geteuid().as_raw()
                })
                || parts
                    .store
                    .connection()
                    .path()
                    .and_then(|path| Path::new(path).canonicalize().ok())
                    .as_deref()
                    != Some(path.as_path())
            {
                return Err(event_seed_error());
            }
            let file_identity = || {
                let meta = std::fs::symlink_metadata(&path).map_err(|_| event_seed_error())?;
                if !meta.is_file()
                    || meta.nlink() != 1
                    || meta.uid() != rustix::process::geteuid().as_raw()
                {
                    return Err(event_seed_error());
                }
                Ok((meta.dev(), meta.ino()))
            };
            let identity = file_identity()?;
            let outbox = Connection::open_with_flags(
                &path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .map_err(|_| event_seed_error())?;
            // Independently prove this connection sees the unique original
            // project receipt, target row/model and genuine member event.
            let sees_seed: bool = outbox
                .query_row(
                    "SELECT EXISTS(
                    SELECT 1 FROM orchestration_command_receipts r
                    JOIN orchestration_events project ON project.sequence=r.result_sequence
                    JOIN orchestration_v2_projection_threads t ON t.project_id=r.aggregate_id
                    JOIN orchestration_events thread ON thread.stream_id=t.thread_id
                    WHERE r.command_id=?1 AND r.aggregate_kind='project' AND r.aggregate_id=?2
                      AND r.command_type='project.create' AND r.status='accepted'
                      AND project.aggregate_kind='project' AND project.event_type='project.created'
                      AND project.stream_id=?2 AND project.command_id=?1
                      AND t.thread_id=?3 AND t.provider_instance_id=?4 AND t.created_at=?5
                      AND json_extract(t.payload_json,'$.modelSelection.model')=?6
                      AND thread.aggregate_kind='thread' AND thread.event_type='thread.created'
                      AND thread.stream_version=0 AND thread.application_event_version=2
                      AND thread.payload_json=t.payload_json)",
                    params![
                        parts.project_command.as_str(),
                        parts.project.as_str(),
                        parts.thread.as_str(),
                        parts.instance.as_str(),
                        parts.created_at.as_str(),
                        model
                    ],
                    |row| row.get(0),
                )
                .map_err(|_| event_seed_error())?;
            if !sees_seed || file_identity()? != identity {
                return Err(event_seed_error());
            }
            Ok(Self {
                store: parts.store,
                outbox: SqliteOutbox::new(outbox),
                project: parts.project,
                thread: parts.thread,
                instance: parts.instance,
                created_at: parts.created_at,
                cwd: parts.cwd,
                retention: None,
                selected_enrollment: None,
                selected_custody: None,
                _root: parts.directory,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = seed;
            Err(event_seed_error())
        }
    }

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(super) fn read_pristine_event_shell_bounded(
        &self,
        binding: &super::bound_acp_start::BoundAcpStart,
    ) -> Stored<serde_json::Value> {
        super::bound_acp_event_shell_reopen::EventShellGenesis::read_pristine_bounded(
            &self.store,
            self._root.path(),
            binding,
        )
    }

    #[cfg(unix)]
    pub(super) fn capture_event_shell_genesis(
        &self,
        binding: &super::bound_acp_start::BoundAcpStart,
    ) -> Stored<super::bound_acp_event_shell_reopen::EventShellGenesis> {
        super::bound_acp_event_shell_reopen::EventShellGenesis::capture(
            &self.store,
            self._root.path(),
            binding,
        )
    }

    #[cfg(unix)]
    pub(super) fn reopen_event_shell(
        self,
        genesis: super::bound_acp_event_shell_reopen::EventShellGenesis,
        binding: &super::bound_acp_start::BoundAcpStart,
        send: &super::bound_acp_actor::BoundAcpOwnerSend,
        accepted_at: &Timestamp,
    ) -> Stored<super::bound_acp_event_shell_reopen::EventShellReopenedTranscript> {
        genesis.reopen_after_peer_closed(
            super::bound_acp_event_shell_reopen::EventShellClosedInput {
                directory: self._root,
                store: self.store,
                outbox: self.outbox,
                binding,
                send,
                accepted_at,
            },
        )
    }

    #[cfg(unix)]
    pub(super) fn reopen_stopped_event_shell(
        self,
        genesis: super::bound_acp_event_shell_reopen::EventShellGenesis,
        binding: &super::bound_acp_start::BoundAcpStart,
        send: &super::bound_acp_actor::BoundAcpOwnerSend,
        accepted_at: &Timestamp,
        stop: &ServerCommand,
    ) -> Stored<super::bound_acp_stopped_reopen_proof::StoppedReopenProof> {
        genesis.reopen_stopped_after_peer_closed(
            super::bound_acp_event_shell_reopen::EventShellClosedInput {
                directory: self._root,
                store: self.store,
                outbox: self.outbox,
                binding,
                send,
                accepted_at,
            },
            stop,
        )
    }

    /// Exact selected disposable catalog only. No provider acquisition,
    /// existing orchestration state adoption, or retention capability.
    pub(super) fn new_selected(
        catalog: SupervisorDisposableCatalog,
        selected: SelectedActiveCatalogThread,
        instance: ProviderInstanceId,
        model: &str,
        created_at: Timestamp,
    ) -> Stored<Self> {
        Self::new_inner(instance, created_at, Some((catalog, selected, model)))
    }

    pub(super) fn selected_enrollment(&self) -> Option<&SelectedEnrollmentProof> {
        self.selected_enrollment.as_ref()
    }

    pub(super) fn selected_enrollment_mut(&mut self) -> Option<&mut SelectedEnrollmentProof> {
        self.selected_enrollment.as_mut()
    }

    fn new_inner(
        instance: ProviderInstanceId,
        created_at: Timestamp,
        selected: Option<(
            SupervisorDisposableCatalog,
            SelectedActiveCatalogThread,
            &str,
        )>,
    ) -> Stored<Self> {
        #[cfg(unix)]
        {
            use std::{
                fs::{DirBuilder, Permissions},
                os::unix::fs::{DirBuilderExt, PermissionsExt},
            };

            use rusqlite::{Connection, OpenFlags};

            use crate::services::orchestration::db::DATABASE_FILE;

            let instance_id = instance.as_str();
            let created_at = created_at.as_str();
            if instance_id.is_empty()
                || instance_id.len() > 256
                || instance_id.trim() != instance_id
                || instance_id.chars().any(char::is_control)
                || !created_at.ends_with('Z')
                || !created_at.parse::<jiff::Timestamp>().is_ok_and(|stamp| {
                    stamp.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == created_at
                })
            {
                return Err(StoreError("invalid ACP scratch scope metadata".into()));
            }
            let private_error =
                |_| StoreError("could not create a private ACP scratch directory".into());
            let root = tempfile::Builder::new()
                .prefix("t3-acp-")
                .permissions(Permissions::from_mode(0o700))
                .tempdir()
                .map_err(private_error)?;
            let cwd = root.path().join("workspace");
            DirBuilder::new()
                .mode(0o700)
                .create(&cwd)
                .map_err(private_error)?;
            let cwd = cwd.canonicalize().map_err(private_error)?;
            let workspace_root = cwd
                .to_str()
                .filter(|value| value.len() <= 4096 && !value.chars().any(char::is_control))
                .ok_or_else(|| StoreError("invalid private ACP scratch workspace path".into()))?;

            let (project, thread, project_title) = match selected.as_ref() {
                Some((catalog, selection, _)) => {
                    catalog
                        .revalidate(selection)
                        .map_err(|_| selected_error())?;
                    (
                        ProjectId::new(selection.project_id()),
                        ThreadId::new(selection.thread_id()),
                        selection.project_title(),
                    )
                }
                None => (
                    ProjectId::new(uuid::Uuid::new_v4().to_string()),
                    ThreadId::new(uuid::Uuid::new_v4().to_string()),
                    "ACP scratch project",
                ),
            };
            let store = Store::open(root.path())
                .map_err(|_| StoreError("could not initialize ACP scratch state".into()))?;
            let txn = store.connection().unchecked_transaction()?;
            txn.execute(
                "INSERT INTO projection_projects
                     (project_id,title,workspace_root,scripts_json,created_at,updated_at)
                 VALUES (?1,?2,?3,'[]',?4,?4)",
                params![project.as_str(), project_title, workspace_root, created_at],
            )?;
            if selected.is_none() {
                // Legacy scratch modes keep their known pristine seed. The
                // selected path never seeds a thread projection directly.
                let thread_payload =
                    initial_thread_json(&project, &thread, &instance, created_at, None)?;
                txn.execute(
                    "INSERT INTO orchestration_v2_projection_threads
                         (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                          created_at,updated_at,payload_json,provider_instance_id)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?7,?8,?4)",
                    params![
                        thread.as_str(),
                        project.as_str(),
                        THREAD_TITLE,
                        instance_id,
                        RUNTIME,
                        INTERACTION,
                        created_at,
                        thread_payload
                    ],
                )?;
            }
            txn.commit()?;
            let (selected_enrollment, selected_custody) = match selected {
                Some((mut catalog, selection, model)) => {
                    let command = ServerCommand::decode_client(&json!({
                        "type": "thread.create",
                        "commandId": uuid::Uuid::new_v4().to_string(),
                        "threadId": thread.as_str(),
                        "projectId": project.as_str(),
                        "title": selection.thread_title(),
                        "createdBy": "user",
                        "creationSource": "server",
                        "modelSelection": {"instanceId": instance_id, "model": model},
                        "runtimeMode": RUNTIME,
                        "interactionMode": INTERACTION,
                        "branch": null,
                        "worktreePath": null,
                    }))
                    .map_err(|_| selected_error())?;
                    let committed = commit_selected_thread_create(
                        &store,
                        &mut catalog,
                        &selection,
                        &command,
                        &Timestamp::new(created_at),
                    )?;
                    let proof = SelectedEnrollmentProof::from_creation(&committed, &command)?;
                    let identity =
                        capture_selected_identity(cwd.parent().ok_or_else(selected_error)?)?;
                    if identity.cwd() != cwd {
                        return Err(selected_error());
                    }
                    (
                        Some(proof),
                        Some(SelectedCatalogCustody {
                            catalog,
                            selection,
                            identity,
                        }),
                    )
                }
                None => (None, None),
            };
            // Do not set CREATE: this must be the already seeded database.
            let outbox = Connection::open_with_flags(
                root.path().join(DATABASE_FILE),
                OpenFlags::SQLITE_OPEN_READ_WRITE,
            )
            .map(SqliteOutbox::new)
            .map_err(|_| StoreError("could not attach the ACP scratch outbox".into()))?;

            Ok(Self {
                store,
                outbox,
                project,
                thread,
                instance,
                created_at: Timestamp::new(created_at),
                cwd,
                retention: None,
                selected_enrollment,
                selected_custody,
                _root: root,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (instance, created_at, selected);
            Err(StoreError(
                "private ACP scratch storage is unavailable".into(),
            ))
        }
    }

    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    pub fn thread(&self) -> &ThreadId {
        &self.thread
    }

    pub fn instance(&self) -> &ProviderInstanceId {
        &self.instance
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// This opt-in must run on the newly owned scratch store before opening
    /// any injected peer, sealing a model, or accepting Send.
    pub(super) fn begin_retention(&mut self) -> Stored<()> {
        #[cfg(unix)]
        {
            use crate::services::orchestration::db::DATABASE_FILE;
            use rustix::fs::{Mode, OFlags, open};
            use std::{
                fs::{File, Permissions},
                os::unix::fs::{MetadataExt, PermissionsExt},
            };

            if self.retention.is_some() || self.selected_enrollment.is_some() {
                return Err(retention_error());
            }
            let root = self
                ._root
                .path()
                .canonicalize()
                .map_err(|_| retention_error())?;
            let db = File::from(
                open(
                    root.join(DATABASE_FILE),
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|_| retention_error())?,
            );
            let metadata = db.metadata().map_err(|_| retention_error())?;
            if !metadata.is_file() || metadata.nlink() != 1 {
                return Err(retention_error());
            }
            db.set_permissions(Permissions::from_mode(0o600))
                .map_err(|_| retention_error())?;
            let identity = RetainedScratchIdentity::capture_created(&root)?;
            let generation = uuid::Uuid::new_v4().to_string();
            let at = self.created_at.as_str();
            let seed = initial_thread_json(&self.project, &self.thread, &self.instance, at, None)?;
            let tx = Transaction::new_unchecked(
                self.store.connection(),
                TransactionBehavior::Immediate,
            )?;
            let fresh: bool = tx
                .query_row(
                    "SELECT EXISTS(
                   SELECT 1 FROM orchestration_v2_projection_threads t
                   JOIN projection_projects p ON p.project_id=t.project_id
                   WHERE t.thread_id=?1 AND t.project_id=?2 AND t.provider_instance_id=?3
                     AND p.workspace_root=?4 AND p.archived_at IS NULL AND p.deleted_at IS NULL
                     AND t.archived_at IS NULL AND t.deleted_at IS NULL
                     AND t.created_at=?5 AND t.updated_at=?5 AND t.active_provider_thread_id IS NULL
                     AND t.payload_json=?6
                 ) AND NOT EXISTS(
                   SELECT 1 FROM orchestration_events
                   UNION ALL SELECT 1 FROM orchestration_command_receipts
                   UNION ALL SELECT 1 FROM orchestration_v2_command_receipts
                   UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_sessions
                   UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_threads
                   UNION ALL SELECT 1 FROM orchestration_v2_projection_runs
                   UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox
                 )",
                    params![
                        self.thread.as_str(),
                        self.project.as_str(),
                        self.instance.as_str(),
                        self.cwd.to_str().ok_or_else(retention_error)?,
                        at,
                        seed
                    ],
                    |row| row.get(0),
                )
                .map_err(|_| retention_error())?;
            if !fresh {
                return Err(retention_error());
            }
            tx.execute_batch(RETENTION_SCHEMA)?;
            tx.execute_batch(RETAINED_SEND_SCHEMA)?;
            tx.execute(
                "INSERT INTO bound_acp_retention
                    (singleton,generation,project_id,thread_id,instance_id,lifecycle)
                 VALUES(1,?1,?2,?3,?4,'owned')",
                params![
                    generation,
                    self.project.as_str(),
                    self.thread.as_str(),
                    self.instance.as_str()
                ],
            )?;
            tx.commit()?;
            self.retention = Some(Retention {
                identity,
                generation,
            });
            Ok(())
        }
        #[cfg(not(unix))]
        {
            Err(retention_error())
        }
    }

    pub(super) fn retention_enrolled(&self) -> bool {
        self.retention.is_some()
    }

    /// Consumes the exclusive store after the actor has ended, verified
    /// a terminal or untouched result, and dropped its live peer/adapter.
    /// If any retirement check fails, normal TempDir cleanup still applies.
    pub(super) fn retire_clean(self) -> Stored<BoundAcpRetainedArtifact> {
        let Self {
            store,
            outbox,
            project,
            thread,
            instance,
            retention,
            _root,
            ..
        } = self;
        let retention = retention.ok_or_else(retention_error)?;
        drop(outbox);
        let sql = store.connection();
        let tx = Transaction::new_unchecked(sql, TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE bound_acp_retention SET lifecycle='retired-clean'
             WHERE singleton=1 AND generation=?1 AND project_id=?2 AND thread_id=?3 AND instance_id=?4
               AND lifecycle='owned'
               AND NOT EXISTS(
                 SELECT 1 FROM orchestration_v2_projection_runs
                   WHERE thread_id=?3 AND (status NOT IN ('completed','interrupted') OR completed_at IS NULL)
                 UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox
                   WHERE thread_id=?3 AND (status='running' OR
                     (status='pending' AND effect_type IN ('provider-turn.start','provider-turn.interrupt')))
               )
               AND EXISTS(SELECT 1 FROM bound_acp_retained_send WHERE project_id=?2 AND thread_id=?3)
                   = EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?3)",
            params![retention.generation, project.as_str(), thread.as_str(), instance.as_str()],
        ).map_err(|_| retention_error())?;
        if changed != 1 {
            return Err(retention_error());
        }
        tx.commit()?;
        let checkpoint: (i64, i64, i64) = sql
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(|_| retention_error())?;
        if checkpoint != (0, 0, 0) {
            return Err(retention_error());
        }
        let mode: String = sql
            .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
            .map_err(|_| retention_error())?;
        if mode != "delete" {
            return Err(retention_error());
        }
        drop(store);
        let artifact = BoundAcpRetainedArtifact {
            retention,
            project,
            thread,
            instance,
            _root,
        };
        // Validate final identity and reversible read-side checks before the
        // caller can receive even an empty retained artifact.
        drop(artifact.open_readonly()?);
        Ok(artifact)
    }

    /// Consume selected writer handles after the actor's clean shutdown.
    pub(super) fn retire_selected(
        self,
        completed: SelectedRetiredProof,
    ) -> Stored<SelectedRetiredArtifact> {
        let Self {
            store,
            outbox,
            project,
            thread,
            instance,
            retention,
            selected_enrollment,
            selected_custody,
            _root,
            ..
        } = self;
        if retention.is_some() {
            return Err(selected_error());
        }
        let custody = selected_custody.ok_or_else(selected_error)?;
        let enrollment = selected_enrollment.ok_or_else(selected_error)?;
        custody.require_current(&project, &thread)?;
        drop(outbox);
        let sql = store.connection();
        let checkpoint: (i64, i64, i64) = sql
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(|_| selected_error())?;
        let mode: String = sql
            .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
            .map_err(|_| selected_error())?;
        if checkpoint != (0, 0, 0) || mode != "delete" {
            return Err(selected_error());
        }
        drop(store);
        let artifact = SelectedRetiredArtifact {
            custody,
            project,
            thread,
            instance,
            enrollment,
            completed,
            _root,
        };
        artifact
            .proof()
            .validate_completed(&artifact.open_readonly()?, artifact.enrollment())?;
        Ok(artifact)
    }

    /// Seal only a peer-confirmed model onto this exact private, unactivated
    /// thread. The caller must acquire eligibility from its bound live peer
    /// before starting the owner or exposing a router. No provider call,
    /// project-default mutation, or history event is performed here.
    pub(super) fn seal_original_model(
        &self,
        eligibility: BoundAcpModelEligibility<'_>,
    ) -> Stored<()> {
        self.seal_scratch_model(eligibility, false)
    }

    pub(super) fn seal_two_slot_model(
        &self,
        eligibility: BoundAcpModelEligibility<'_>,
    ) -> Stored<()> {
        self.seal_scratch_model(eligibility, true)
    }

    fn seal_scratch_model(
        &self,
        eligibility: BoundAcpModelEligibility<'_>,
        canonical: bool,
    ) -> Stored<()> {
        let model = eligibility.confirmed_model().ok_or_else(seal_error)?;
        let cwd = self.cwd.to_str().ok_or_else(seal_error)?;
        let at = self.created_at.as_str();
        let unsealed = initial_thread_json(&self.project, &self.thread, &self.instance, at, None)?;
        let sealed =
            initial_thread_json(&self.project, &self.thread, &self.instance, at, Some(model))?;
        // Only the continuation reader requires a canonical projection. Do
        // this at trusted creation rather than normalizing evidence on read.
        let sealed = if canonical {
            serde_json::from_str::<serde_json::Value>(&sealed)
                .map_err(|_| seal_error())?
                .to_string()
        } else {
            sealed
        };
        let tx =
            Transaction::new_unchecked(self.store.connection(), TransactionBehavior::Immediate)
                .map_err(|_| seal_error())?;
        let current: String = tx.query_row(
            "SELECT t.payload_json FROM orchestration_v2_projection_threads AS t
             JOIN projection_projects AS p ON p.project_id=t.project_id
             WHERE t.thread_id=?1 AND t.project_id=?2 AND t.provider_instance_id=?3
               AND t.default_provider=?3 AND p.workspace_root=?4 AND t.created_at=?5 AND t.updated_at=?5
               AND t.title=?6 AND t.runtime_mode=?7 AND t.interaction_mode=?8
               AND t.active_provider_thread_id IS NULL AND t.fork_run_ids_json IS NULL
               AND t.archived_at IS NULL AND t.deleted_at IS NULL
               AND p.archived_at IS NULL AND p.deleted_at IS NULL
               AND (t.payload_json=?9 OR t.payload_json=?10)
               AND NOT EXISTS (
                 SELECT 1 FROM orchestration_v2_projection_provider_sessions WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_session_bindings WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_nodes WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM provider_session_runtime WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?1
                 UNION ALL SELECT 1 FROM orchestration_command_receipts WHERE aggregate_kind='thread' AND aggregate_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_command_receipts WHERE thread_id=?1
               )",
            params![self.thread.as_str(), self.project.as_str(), self.instance.as_str(), cwd, at,
                THREAD_TITLE, RUNTIME, INTERACTION, unsealed, sealed],
            |row| row.get(0),
        ).map_err(|_| seal_error())?;
        if current != sealed
            && tx
                .execute(
                    "UPDATE orchestration_v2_projection_threads SET payload_json=?1
                     WHERE thread_id=?2 AND payload_json=?3",
                    params![sealed, self.thread.as_str(), unsealed],
                )
                .map_err(|_| seal_error())?
                != 1
        {
            return Err(seal_error());
        }
        tx.commit().map_err(|_| seal_error())
    }

    /// Take the initial catalog view from the same authoritative scratch DB.
    /// The owner never renames, adds, or archives these rows, so this view is
    /// immutable for the lifetime of the paired private router.
    pub(super) fn catalog(&self) -> Stored<BoundAcpCatalog> {
        let (project_title, thread_title): (String, String) = self
            .store
            .connection()
            .query_row(
                "SELECT p.title,t.title
             FROM projection_projects p
             JOIN orchestration_v2_projection_threads t ON t.project_id=p.project_id
             WHERE p.project_id=?1 AND p.archived_at IS NULL AND p.deleted_at IS NULL
               AND t.thread_id=?2 AND t.provider_instance_id=?3
               AND t.archived_at IS NULL AND t.deleted_at IS NULL",
                rusqlite::params![
                    self.project.as_str(),
                    self.thread.as_str(),
                    self.instance.as_str()
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|_| StoreError("ACP scratch catalog scope unavailable".into()))?;
        Ok(BoundAcpCatalog(Snapshot {
            // The normal DTO requires sequence >= membership count. The
            // private scope has two initial members and no mutation API.
            sequence: 2,
            projects: vec![Project {
                id: self.project.as_str().to_owned(),
                title: project_title,
            }],
            threads: vec![Thread {
                id: self.thread.as_str().to_owned(),
                project_id: self.project.as_str().to_owned(),
                title: thread_title,
                archived_sequence: None,
            }],
        }))
    }

    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    pub(crate) fn outbox(&self) -> &SqliteOutbox {
        &self.outbox
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::services::orch_engine::bound_acp_model_policy::{
        BoundAcpModelPreference, authorize_first_model,
    };
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn scratch_retention_is_opt_in_and_supervisor_drop_removes_artifact() {
        let at = Timestamp::new("2026-12-06T19:00:00.000Z");
        let instance = ProviderInstanceId::new("acp-test");
        let mut owned = BoundAcpOwnedStore::new(instance.clone(), at).unwrap();
        let project = owned.project().clone();
        let thread = owned.thread().clone();
        let cwd = owned.cwd().to_owned();
        let tx = owned.store().connection().unchecked_transaction().unwrap();
        assert!(!is_retained_bound_acp_thread(&tx, &project, &thread, &instance).unwrap());
        tx.commit().unwrap();

        owned.begin_retention().unwrap();
        assert!(owned.begin_retention().is_err());
        let tx = owned.store().connection().unchecked_transaction().unwrap();
        assert!(is_retained_bound_acp_thread(&tx, &project, &thread, &instance).unwrap());
        assert!(
            is_retained_bound_acp_thread(
                &tx,
                &project,
                &thread,
                &ProviderInstanceId::new("wrong-instance")
            )
            .is_err()
        );
        tx.commit().unwrap();

        let artifact = owned.retire_clean().unwrap();
        assert_eq!(artifact.project(), &project);
        assert_eq!(artifact.thread(), &thread);
        assert_eq!(artifact.instance(), &instance);
        assert_eq!(artifact.cwd(), cwd);
        let reopened = artifact.open_readonly().unwrap();
        let tx = reopened.connection().unchecked_transaction().unwrap();
        assert!(is_retained_bound_acp_thread(&tx, &project, &thread, &instance).is_err());
        tx.commit().unwrap();
        drop(reopened);
        assert!(cwd.exists());
        drop(artifact);
        assert!(!cwd.exists());
    }

    #[test]
    fn scratch_scopes_are_fresh_private_and_removed_on_drop() {
        let at = Timestamp::new("2026-12-06T19:00:00.000Z");
        let instance = ProviderInstanceId::new("acp-test");
        let first = BoundAcpOwnedStore::new(instance.clone(), at.clone()).unwrap();
        let second = BoundAcpOwnedStore::new(instance, at).unwrap();
        assert_ne!(first.project(), second.project());
        assert_ne!(first.thread(), second.thread());
        let cwd = first.cwd().to_owned();
        assert_ne!(cwd, second.cwd());
        assert_eq!(cwd.metadata().unwrap().permissions().mode() & 0o077, 0);
        let db = first.store().connection();
        let row: (String, String, String, String) = db
            .query_row(
                "SELECT p.project_id,t.thread_id,t.provider_instance_id,p.workspace_root
             FROM projection_projects p JOIN orchestration_v2_projection_threads t
                  ON t.project_id=p.project_id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            row,
            (
                first.project().to_string(),
                first.thread().to_string(),
                first.instance().to_string(),
                cwd.to_str().unwrap().to_owned()
            )
        );
        drop(first);
        assert!(!cwd.exists());
        assert!(second.cwd().exists());
    }

    #[test]
    fn seals_only_exact_confirmed_model_before_any_activation() {
        let at = "2026-12-06T19:00:00.000Z";
        let owner =
            BoundAcpOwnedStore::new(ProviderInstanceId::new("acp-test"), Timestamp::new(at))
                .unwrap();
        let db = owner.store().connection();
        let payload = || {
            let json: String = db
                .query_row(
                    "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1",
                    [owner.thread().as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            serde_json::from_str::<serde_json::Value>(&json).unwrap()
        };
        let initial = payload();
        assert_eq!(initial["createdBy"], "system");
        assert_eq!(initial["creationSource"], "server");
        assert_eq!(initial["historyOrigin"], "native");
        assert_eq!(initial["lineage"]["rootThreadId"], owner.thread().as_str());
        assert!(initial["lineage"]["parentThreadId"].is_null());
        assert!(initial["branch"].is_null());
        assert!(initial.get("modelSelection").is_none());
        let no_confirmed_model =
            authorize_first_model(BoundAcpModelPreference::ProviderDefault, None, false).unwrap();
        assert!(owner.seal_original_model(no_confirmed_model).is_err());
        assert_eq!(payload(), initial);

        let eligible = authorize_first_model(
            BoundAcpModelPreference::Exact("peer-current"),
            Some("peer-current"),
            true,
        )
        .unwrap();
        owner.seal_original_model(eligible).unwrap();
        let sealed = payload();
        let mut expected = initial;
        expected["modelSelection"] =
            serde_json::json!({"instanceId":"acp-test","model":"peer-current"});
        assert_eq!(sealed, expected);
        let changes = db.total_changes();
        owner.seal_original_model(eligible).unwrap();
        let incompatible = authorize_first_model(
            BoundAcpModelPreference::Exact("other-model"),
            Some("other-model"),
            true,
        )
        .unwrap();
        assert!(owner.seal_original_model(incompatible).is_err());
        assert_eq!(db.total_changes(), changes);

        db.execute(
            "INSERT INTO orchestration_v2_command_receipts
               (command_id,thread_id,command_type,accepted_at,result_sequence,status)
             VALUES ('already-activated',?1,'message.dispatch',?2,0,'accepted')",
            params![owner.thread().as_str(), at],
        )
        .unwrap();
        assert!(owner.seal_original_model(eligible).is_err());
        assert_eq!(payload(), sealed);
    }
}
