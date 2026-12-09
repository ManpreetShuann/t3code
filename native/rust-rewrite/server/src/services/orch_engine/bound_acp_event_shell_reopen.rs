//! One-shot read-only completion proof for the original generated Event Shell
//! store, after trusted supervisor shutdown of its exact bound ACP peer.
//! No ordinary paths, retention marker, actor, router, or provider returned.

#![cfg(unix)]

use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OpenFlags, Transaction, params};
use serde_json::Value;

use super::{
    bound_acp_actor::BoundAcpOwnerSend,
    bound_acp_continuation_proof::prove_unclaimed_first_checkpoint,
    bound_acp_native_history::{
        BoundAcpNativeHistory, BoundAcpNativeHistoryScope, BoundAcpNativeTurn,
        read_bound_acp_native_history_in,
    },
    bound_acp_selected_retained_snapshot::SelectedCompletedTranscript,
    bound_acp_start::BoundAcpStart,
    bound_acp_stopped_reopen_proof::{StoppedReopenProof, prove_stopped_reopen},
    command::ServerCommand,
    dormant_shell_owner::dormant_project_title::{
        VerifiedProjectTitleUpdate, verified_project_title_update,
    },
    first_send::FirstSendIds,
    first_send_sqlite::FirstSendRequest,
    ids::{MessageId, ProjectId, ThreadId, Timestamp},
    outbox_sqlite::SqliteOutbox,
};
use crate::services::orchestration::{
    db::{DATABASE_FILE, Store, StoreError, Stored, manifest},
    events::EventStore,
};

#[path = "root_launch_readonly_reopen.rs"]
pub(in crate::services::orch_engine) mod root_launch_file;

#[cfg(any(test, all(target_os = "linux", feature = "private-first-message-fixture")))]
#[path = "bound_acp_pristine_bounded.rs"]
mod pristine_bounded;

const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

#[derive(Eq, PartialEq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

fn identity(path: &Path, directory: bool) -> Stored<FileIdentity> {
    let metadata = fs::symlink_metadata(path).map_err(|_| refused())?;
    if metadata.uid() != rustix::process::geteuid().as_raw()
        || if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file() || metadata.nlink() != 1
        }
    {
        return Err(refused());
    }
    Ok(FileIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

pub(super) struct EventShellGenesis {
    root: PathBuf,
    database: PathBuf,
    directories: [FileIdentity; 3],
    file: FileIdentity,
    rows: [Birth; 2],
    project_title_update: Option<VerifiedProjectTitleUpdate>,
}

/// The one transcript proved against the same generated SQLite file after
/// both live handles have closed. No path, writer or peer escapes. Only the
/// exact read-only reopen can mint this sealed type.
#[derive(PartialEq, Eq)]
pub struct EventShellReopenedTranscript {
    project: ProjectId,
    thread: ThreadId,
    user_message: MessageId,
    assistant_message: MessageId,
    sequence: u64,
    title: String,
    turn: BoundAcpNativeTurn,
}

impl EventShellReopenedTranscript {
    pub fn turn(&self) -> &BoundAcpNativeTurn {
        &self.turn
    }

    /// Copy only inert display fields out of the verified, retired preview.
    /// The returned record cannot authorize a reopened chat or a new Send.
    pub fn display_export(
        &self,
    ) -> Result<t3_native_protocol::RetainedPreviewTranscript, &'static str> {
        t3_native_protocol::RetainedPreviewTranscript::new(
            self.title.clone(),
            self.turn.text.clone(),
            self.turn.reply.clone(),
            self.turn.completed_at.clone(),
        )
    }

    pub(super) fn into_view(self) -> SelectedCompletedTranscript {
        SelectedCompletedTranscript {
            project_id: self.project,
            thread_id: self.thread,
            command_id: self.turn.command_id,
            user_message_id: self.user_message,
            assistant_message_id: self.assistant_message,
            prompt: self.turn.text,
            reply: self.turn.reply,
            completed_at: self.turn.completed_at,
            snapshot_sequence: self.sequence,
        }
    }
}

/// Exact actor handoff. Carry the original process-local accepted Send, never
/// reconstruct its command or model from arbitrary caller inputs.
pub(super) struct EventShellClosedInput<'a> {
    pub(super) directory: tempfile::TempDir,
    pub(super) store: Store,
    pub(super) outbox: SqliteOutbox,
    pub(super) binding: &'a BoundAcpStart,
    pub(super) send: &'a BoundAcpOwnerSend,
    pub(super) accepted_at: &'a Timestamp,
}

impl EventShellGenesis {
    /// Called only by provisioning that already exclusively owns the sealed,
    /// newly transferred Event Shell store, before admitting writer work.
    pub(super) fn capture(store: &Store, root: &Path, binding: &BoundAcpStart) -> Stored<Self> {
        Self::capture_in_snapshot(store, root, binding, |_, _, _| Ok(()))
            .map(|(genesis, ())| genesis)
    }

    /// Prove the event-shell source and compute the read while still in the
    /// same SQLite transaction. The callback receives the exact matched birth.
    fn capture_in_snapshot<T>(
        store: &Store,
        root: &Path,
        binding: &BoundAcpStart,
        read: impl FnOnce(
            &Transaction<'_>,
            &[Birth; 2],
            Option<&VerifiedProjectTitleUpdate>,
        ) -> Stored<T>,
    ) -> Stored<(Self, T)> {
        let root = root.canonicalize().map_err(|_| refused())?;
        let database = root.join("state").join(DATABASE_FILE);
        if root.join("workspace").to_str() != Some(binding.cwd())
            || store_path(store).as_deref() != Some(database.as_path())
            || !private_root(&root)
        {
            return Err(refused());
        }
        let directories = directory_identities(&root)?;
        let file = identity(&database, false)?;
        let tx = store.connection().unchecked_transaction()?;
        let rows = genesis_rows(&tx, binding)?;
        let project_title_update = read_project_title_update(&tx, binding, &rows)?;
        let birth_count = if project_title_update.is_some() { 3 } else { 2 };
        let pristine: bool = tx.query_row(
            "SELECT
                (SELECT count(*) FROM orchestration_events)=?5
                AND (SELECT count(*) FROM orchestration_command_receipts)=?5
                AND (SELECT count(*) FROM projection_projects)=1
                AND (SELECT count(*) FROM orchestration_v2_projection_threads)=1
                AND EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
                  WHERE thread_id=?1 AND project_id=?2 AND provider_instance_id=?3
                    AND payload_json=?4 AND active_provider_thread_id IS NULL
                    AND archived_at IS NULL AND deleted_at IS NULL)",
            params![
                binding.thread().as_str(),
                binding.project().as_str(),
                binding.instance().as_str(),
                rows[1].payload,
                birth_count,
            ],
            |row| row.get(0),
        )?;
        if !pristine {
            return Err(refused());
        }
        let projection = read(&tx, &rows, project_title_update.as_ref())?;
        tx.commit()?;
        let result = Self {
            root,
            database,
            directories,
            file,
            rows,
            project_title_update,
        };
        result.require_identity()?;
        Ok((result, projection))
    }

    /// Admit a continuation only for the exact original authored root already
    /// activated by this same provider thread. The calling transaction owns
    /// the same SQLite file and checks every mutable run fact separately.
    pub(super) fn verify_continuation_genesis(
        &self,
        tx: &Transaction<'_>,
        binding: &BoundAcpStart,
        app: &Value,
    ) -> Stored<()> {
        self.require_identity()?;
        if tx
            .path()
            .and_then(|path| Path::new(path).canonicalize().ok())
            .as_deref()
            != Some(self.database.as_path())
            || self.root.join("workspace").to_str() != Some(binding.cwd())
            || !self.has_captured_genesis(tx, binding)?
        {
            return Err(refused());
        }
        let expected =
            self.activated_projection(binding, app["updatedAt"].as_str().ok_or_else(refused)?)?;
        if *app != expected {
            return Err(refused());
        }
        Ok(())
    }

    fn has_captured_genesis(&self, tx: &Transaction<'_>, binding: &BoundAcpStart) -> Stored<bool> {
        let rows = genesis_rows(tx, binding)?;
        Ok(rows == self.rows
            && read_project_title_update(tx, binding, &rows)? == self.project_title_update)
    }

    fn activated_projection(&self, binding: &BoundAcpStart, updated_at: &str) -> Stored<Value> {
        activated_projection_from_birth(&self.rows[1], binding, updated_at)
    }

    pub(super) fn verify_activated_before_continuation(
        &self,
        store: &Store,
        binding: &BoundAcpStart,
    ) -> Stored<()> {
        let tx = store.connection().unchecked_transaction()?;
        self.verify_activated_in_transaction(&tx, binding)?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn verify_activated_in_transaction(
        &self,
        tx: &Transaction<'_>,
        binding: &BoundAcpStart,
    ) -> Stored<()> {
        let raw: String = tx.query_row(
            "SELECT payload_json FROM orchestration_v2_projection_threads
             WHERE thread_id=?1 AND project_id=?2 AND provider_instance_id=?3
               AND active_provider_thread_id=?4 AND archived_at IS NULL AND deleted_at IS NULL
               AND typeof(payload_json)='text' AND octet_length(payload_json)<=8192",
            params![
                binding.thread().as_str(),
                binding.project().as_str(),
                binding.instance().as_str(),
                binding.provider_thread().as_str()
            ],
            |row| row.get(0),
        )?;
        let app: Value = serde_json::from_str(&raw).map_err(|_| refused())?;
        self.verify_continuation_genesis(tx, binding, &app)
    }

    /// The actor supplies this only after its natural completion branch has
    /// dropped the original live peer and no mutable handles can escape.
    /// Recheck before/after close; switched modes are on this file only.
    pub(super) fn reopen_after_peer_closed(
        self,
        input: EventShellClosedInput<'_>,
    ) -> Stored<EventShellReopenedTranscript> {
        self.require_live_file(&input)?;
        let original =
            self.read_completed(&input.store, input.binding, input.send, input.accepted_at)?;
        let binding = input.binding;
        let send = input.send;
        let accepted_at = input.accepted_at;
        self.with_readonly_closed_file(input, |reader| {
            let reopened = self.read_completed(reader, binding, send, accepted_at)?;
            if reopened != original {
                return Err(refused());
            }
            Ok(reopened)
        })
    }

    pub(super) fn reopen_stopped_after_peer_closed(
        self,
        input: EventShellClosedInput<'_>,
        stop: &ServerCommand,
    ) -> Stored<StoppedReopenProof> {
        self.require_live_file(&input)?;
        let binding = input.binding;
        let send = input.send;
        let accepted_at = input.accepted_at;
        self.with_readonly_closed_file(input, |reader| {
            // Check the exact authored genesis in the reopened immutable
            // store, not merely matching path and SQLite schema.
            let tx = reader.connection().unchecked_transaction()?;
            if !self.has_captured_genesis(&tx, binding)? {
                return Err(refused());
            }
            tx.commit()?;
            prove_stopped_reopen(reader, binding, send, accepted_at, stop)
        })
    }

    fn require_live_file(&self, input: &EventShellClosedInput<'_>) -> Stored<()> {
        if input.directory.path().canonicalize().ok().as_deref() != Some(self.root.as_path())
            || store_path(&input.store).as_deref() != Some(self.database.as_path())
            || self.root.join("workspace").to_str() != Some(input.binding.cwd())
        {
            return Err(refused());
        }
        self.require_identity()
    }

    /// Shared physical close/reopen gate. No writer or file path is returned.
    fn with_readonly_closed_file<T>(
        &self,
        input: EventShellClosedInput<'_>,
        read: impl FnOnce(&Store) -> Stored<T>,
    ) -> Stored<T> {
        let EventShellClosedInput {
            directory,
            store,
            outbox,
            ..
        } = input;
        self.require_identity()?;
        drop(outbox);
        close_and_read_same_file(
            directory,
            store,
            &self.database,
            || self.require_identity(),
            || self.require_closed_file(),
            read,
        )
    }

    fn require_identity(&self) -> Stored<()> {
        if !private_root(&self.root)
            || directory_identities(&self.root)? != self.directories
            || identity(&self.database, false)? != self.file
            || self.database.canonicalize().ok().as_deref() != Some(self.database.as_path())
        {
            return Err(refused());
        }
        Ok(())
    }

    fn require_closed_file(&self) -> Stored<()> {
        self.require_identity()?;
        check_closed_file(&self.database, &self.file)
    }

    fn read_completed(
        &self,
        store: &Store,
        binding: &BoundAcpStart,
        send: &BoundAcpOwnerSend,
        at: &Timestamp,
    ) -> Stored<EventShellReopenedTranscript> {
        let tx = store.connection().unchecked_transaction()?;
        if !self.has_captured_genesis(&tx, binding)? {
            return Err(refused());
        }
        let quiet: bool = tx.query_row(
            "SELECT
                (SELECT count(*) FROM projection_projects)=1
                AND (SELECT count(*) FROM orchestration_v2_projection_threads)=1
                AND (SELECT count(*) FROM orchestration_v2_projection_runs)=1
                AND (SELECT count(*) FROM orchestration_v2_projection_provider_turns)=1
                AND (SELECT count(*) FROM orchestration_v2_projection_messages)=2
                AND EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?2 AND workspace_root=?3
                    AND archived_at IS NULL AND deleted_at IS NULL)
                AND EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
                    WHERE project_id=?2 AND thread_id=?1 AND provider_instance_id=?4
                      AND archived_at IS NULL AND deleted_at IS NULL)
                AND (SELECT count(*) FROM orchestration_v2_effect_outbox)=2
                AND NOT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
                    WHERE thread_id<>?1 OR effect_type='provider-turn.interrupt')
                AND NOT EXISTS(SELECT 1 FROM orchestration_events WHERE
                    (aggregate_kind='thread' AND stream_id<>?1)
                    OR (aggregate_kind='project' AND stream_id<>?2)
                    OR aggregate_kind NOT IN ('thread','project'))",
            params![binding.thread().as_str(), binding.project().as_str(), binding.cwd(),
                binding.instance().as_str()],
            |row| row.get(0),
        )?;
        if !quiet {
            return Err(refused());
        }
        let scope = BoundAcpNativeHistoryScope {
            project: binding.project(),
            thread: binding.thread(),
            command: send.command.command_id(),
        };
        let request = FirstSendRequest {
            thread: binding.thread(),
            message: &send.message,
            model: &send.model,
            accepted_at: at,
            provider_template: binding.idle(),
            target: FirstSendIds {
                run: &send.run,
                attempt: &send.attempt,
                root: &send.root,
                checkpoint_scope: &send.checkpoint_scope,
                provider_thread: binding.provider_thread(),
                instance: binding.instance(),
            },
        };
        let target = request.target;
        let (BoundAcpNativeHistory::Completed(turn), Some((user_message, assistant_message))) =
            read_bound_acp_native_history_in(store, &tx, scope, binding, &send.command, request)?
        else {
            return Err(refused());
        };
        prove_unclaimed_first_checkpoint(&tx, binding, &send.command, target, &turn.completed_at)?;
        let sequence = u64::try_from(
            EventStore::new(store).latest_agent_sequence(Some(binding.thread().as_str()))?,
        )
        .ok()
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
        .ok_or_else(refused)?;
        let authoring: Value =
            serde_json::from_str(&self.rows[1].payload).map_err(|_| refused())?;
        let title = authoring["title"].as_str().ok_or_else(refused)?.to_owned();
        tx.commit()?;
        Ok(EventShellReopenedTranscript {
            project: binding.project().clone(),
            thread: binding.thread().clone(),
            user_message,
            assistant_message,
            sequence,
            title,
            turn,
        })
    }
}

fn close_and_read_same_file<T>(
    directory: tempfile::TempDir,
    store: Store,
    database: &Path,
    check_identity: impl Fn() -> Stored<()>,
    check_closed: impl Fn() -> Stored<()>,
    read: impl FnOnce(&Store) -> Stored<T>,
) -> Stored<T> {
    // Store precedes the owning directory in the destruction order, even if
    // the very first identity check fails.
    let owned = (store, directory);
    check_identity()?;
    let (store, directory) = owned;
    close_writer(store)?;
    check_closed()?;
    let reader = Connection::open_with_flags(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| refused())?;
    reader.busy_timeout(std::time::Duration::from_millis(150))?;
    reader.pragma_update(None, "trusted_schema", false)?;
    reader.pragma_update(None, "query_only", true)?;
    let readonly = Store::from_retained_readonly(reader, database.to_path_buf())?;
    check_manifest(readonly.connection())?;
    check_identity()?;
    let answer = read(&readonly)?;
    drop(readonly);
    check_closed()?;
    drop(directory);
    Ok(answer)
}

fn check_closed_file(database: &Path, expected: &FileIdentity) -> Stored<()> {
    for suffix in SIDECARS {
        let sidecar = database.with_file_name(format!("{DATABASE_FILE}{suffix}"));
        if !fs::symlink_metadata(sidecar)
            .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(refused());
        }
    }
    // No raw descriptor is opened while SQLite reader/writer locks exist.
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(database)
        .map_err(|_| refused())?;
    let meta = file.metadata().map_err(|_| refused())?;
    let mut header = [0; 100];
    file.read_exact(&mut header).map_err(|_| refused())?;
    if (meta.dev(), meta.ino()) != (expected.device, expected.inode)
        || &header[..16] != b"SQLite format 3\0"
        || header[18..20] != [1, 1]
    {
        return Err(refused());
    }
    Ok(())
}

fn store_path(store: &Store) -> Option<PathBuf> {
    store
        .connection()
        .path()
        .and_then(|path| Path::new(path).canonicalize().ok())
}

fn private_root(root: &Path) -> bool {
    root.canonicalize().ok().as_deref() == Some(root)
        && fs::symlink_metadata(root).is_ok_and(|meta| {
            meta.is_dir()
                && meta.uid() == rustix::process::geteuid().as_raw()
                && meta.mode() & 0o077 == 0
        })
}

fn directory_identities(root: &Path) -> Stored<[FileIdentity; 3]> {
    Ok([
        identity(root, true)?,
        identity(&root.join("state"), true)?,
        identity(&root.join("workspace"), true)?,
    ])
}

fn close_writer(store: Store) -> Stored<()> {
    let sql = store.connection();
    let checkpoint: (i64, i64, i64) =
        sql.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    if checkpoint != (0, 0, 0) {
        return Err(refused());
    }
    let mode: String = sql.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    if mode != "delete" {
        return Err(refused());
    }
    drop(store);
    Ok(())
}

fn check_manifest(sql: &Connection) -> Stored<()> {
    let expected = manifest();
    let mut query = sql.prepare(
        "SELECT migration_id, CASE WHEN typeof(name)='text' AND octet_length(name)<=256 THEN name END
         FROM effect_sql_migrations ORDER BY migration_id LIMIT ?1",
    )?;
    let mut rows = query.query([expected.len() + 1])?;
    for (id, name) in expected {
        let row = rows.next()?.ok_or_else(refused)?;
        if row.get::<_, i64>(0)? != id || row.get::<_, String>(1)? != name {
            return Err(refused());
        }
    }
    if rows.next()?.is_some() {
        return Err(refused());
    }
    Ok(())
}

#[derive(Eq, PartialEq)]
struct Birth {
    sequence: i64,
    event_id: String,
    command: String,
    at: String,
    payload: String,
    metadata: String,
}

/// Prove a currently active projection against the same persisted generated
/// births inside the terminal reader's transaction. This read mints no
/// continuation/retirement authority and does not read another database.
pub(super) fn verify_generated_original_projection(
    tx: &Transaction<'_>,
    binding: &BoundAcpStart,
    app: &Value,
) -> Stored<()> {
    let rows = genesis_rows(tx, binding)?;
    read_project_title_update(tx, binding, &rows)?;
    let updated_at = app["updatedAt"].as_str().ok_or_else(refused)?;
    let activated = activated_projection_from_birth(&rows[1], binding, updated_at)?;
    if *app != activated {
        return Err(refused());
    }
    Ok(())
}

fn activated_projection_from_birth(
    row: &Birth,
    binding: &BoundAcpStart,
    updated_at: &str,
) -> Stored<Value> {
    let mut birth: Value = serde_json::from_str(&row.payload).map_err(|_| refused())?;
    if birth.get("historyOrigin").is_some()
        || birth["createdBy"] != "user"
        || birth["creationSource"] != "web"
        || birth["id"] != binding.thread().as_str()
        || birth["activeProviderThreadId"] != Value::Null
        || !updated_at.parse::<jiff::Timestamp>().is_ok_and(|new| {
            row.at
                .parse::<jiff::Timestamp>()
                .is_ok_and(|created| new >= created)
                && new.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == updated_at
        })
    {
        return Err(refused());
    }
    birth["activeProviderThreadId"] = serde_json::json!(binding.provider_thread());
    birth["updatedAt"] = serde_json::json!(updated_at);
    Ok(birth)
}

fn genesis_rows(tx: &Transaction<'_>, binding: &BoundAcpStart) -> Stored<[Birth; 2]> {
    let project = birth(
        tx,
        "project",
        binding.project().as_str(),
        "project.created",
        "project.create",
    )?;
    let thread = birth(
        tx,
        "thread",
        binding.thread().as_str(),
        "thread.created",
        "thread.create",
    )?;
    let p: Value = serde_json::from_str(&project.payload).map_err(|_| refused())?;
    let t: Value = serde_json::from_str(&thread.payload).map_err(|_| refused())?;
    let metadata: Value = serde_json::from_str(&thread.metadata).map_err(|_| refused())?;
    let instance = binding.instance().as_str();
    if project.sequence >= thread.sequence
        || project.command == thread.command
        || p["projectId"] != binding.project().as_str()
        || p["workspaceRoot"] != binding.cwd()
        || p["createdAt"] != project.at
        || p["updatedAt"] != project.at
        || t["id"] != binding.thread().as_str()
        || t["projectId"] != binding.project().as_str()
        || t["createdBy"] != "user"
        || !matches!(t["creationSource"].as_str(), Some("web" | "mobile"))
        || t["providerInstanceId"] != instance
        || t["modelSelection"]["instanceId"] != instance
        || instance != "dormant-shell-scratch"
        || t["modelSelection"]["model"] != "inert-dormant-model"
        || metadata != serde_json::json!({"providerInstanceId":instance})
        || t["createdAt"] != thread.at
        || t["updatedAt"] != thread.at
        || t["branch"] != Value::Null
        || t["worktreePath"] != Value::Null
        || t["activeProviderThreadId"] != Value::Null
    {
        return Err(refused());
    }
    Ok([project, thread])
}

fn read_project_title_update(
    tx: &Transaction<'_>,
    binding: &BoundAcpStart,
    [project, thread]: &[Birth; 2],
) -> Stored<Option<VerifiedProjectTitleUpdate>> {
    let update = verified_project_title_update(
        tx,
        binding.project().as_str(),
        binding.cwd(),
        &project.command,
    )?;
    if update.as_ref().is_some_and(|update| {
        let sequence = i64::try_from(update.sequence).ok();
        !sequence.is_some_and(|sequence| project.sequence < sequence && sequence < thread.sequence)
            || update.command_id == thread.command
    }) {
        return Err(refused());
    }
    Ok(update)
}

fn birth(
    tx: &Transaction<'_>,
    aggregate: &str,
    id: &str,
    kind: &str,
    command: &str,
) -> Stored<Birth> {
    Ok(tx.query_row(
        "SELECT e.sequence,e.event_id,e.command_id,e.occurred_at,e.payload_json,e.metadata_json
         FROM orchestration_events e JOIN orchestration_command_receipts r
           ON r.command_id=e.command_id AND r.result_sequence=e.sequence
         WHERE e.aggregate_kind=?1 AND e.stream_id=?2 AND e.event_type=?3
           AND e.stream_version=0 AND e.application_event_version=2 AND e.actor_kind='server'
           AND e.causation_event_id IS NULL AND e.correlation_id=e.command_id
           AND e.sequence BETWEEN 1 AND 9007199254740991
           AND octet_length(e.payload_json)<=8192 AND octet_length(e.metadata_json)<=8192
           AND r.aggregate_kind=?1 AND r.aggregate_id=?2 AND r.command_type=?4
           AND r.accepted_at=e.occurred_at AND r.error IS NULL AND r.status='accepted'",
        params![aggregate, id, kind, command],
        |row| {
            Ok(Birth {
                sequence: row.get(0)?,
                event_id: row.get(1)?,
                command: row.get(2)?,
                at: row.get(3)?,
                payload: row.get(4)?,
                metadata: row.get(5)?,
            })
        },
    )?)
}

fn refused() -> StoreError {
    StoreError("bound event-shell read-only completion unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::super::{
        command::ServerCommand,
        dormant_shell_owner::DormantShellOwner,
        ids::{ProviderSessionId, ThreadId},
    };
    use super::*;
    use serde_json::json;

    fn generated() -> (DormantShellOwner, BoundAcpStart) {
        let owner = DormantShellOwner::new().unwrap();
        let thread_id = ThreadId::new(uuid::Uuid::new_v4().to_string());
        let command = ServerCommand::decode_client(&json!({
            "type":"thread.create", "commandId":uuid::Uuid::new_v4().to_string(),
            "threadId":thread_id, "projectId":owner.project_id(), "title":"Generated original",
            "createdBy":"user","creationSource":"web",
            "modelSelection":{"instanceId":owner.provider_instance(),"model":owner.model()},
            "runtimeMode":"approval-required","interactionMode":"default","branch":null,"worktreePath":null
        })).unwrap();
        owner.dispatch_thread_create(&command).unwrap();
        let session = ProviderSessionId::new(uuid::Uuid::new_v4().to_string());
        let at = "2026-12-08T00:00:00.000Z";
        let binding = BoundAcpStart::capture(
            owner.project_id(), &thread_id, &session, owner.provider_instance(), owner.workspace(),
            &json!({
                "id":session,"driver":"acp","providerInstanceId":owner.provider_instance(),"status":"ready",
                "cwd":owner.workspace(),"model":owner.model(),"capabilities":{},
                "extensionStatuses":[],"createdAt":at,"updatedAt":at,"lastError":null
            }),
            &json!({
                "id":format!("wire-acp:{session}"),"driver":"acp","providerInstanceId":owner.provider_instance(),
                "providerSessionId":session,"appThreadId":thread_id,"ownerNodeId":null,
                "nativeThreadRef":{"driver":"acp","nativeId":"synthetic-shutdown-test","strength":"strong"},
                "nativeConversationHeadRef":null,"status":"idle","firstRunOrdinal":null,
                "lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,
                "pendingBackgroundTasks":[],"contextUsage":null,"createdAt":at,"updatedAt":at
            }),
        ).unwrap();
        (owner, binding)
    }

    #[test]
    fn capture_preserves_exact_original_receipt_and_detects_history_change() {
        let (owner, binding) = generated();
        let root = owner.workspace().parent().unwrap();
        owner.with_store(|store| {
            let witness = EventShellGenesis::capture(store, root, &binding)?;
            assert!(witness.require_identity().is_ok());
            assert!(witness.require_closed_file().is_err());
            assert_eq!(witness.rows[1].sequence, 2);
            store.connection().execute(
                "UPDATE orchestration_command_receipts SET result_sequence=1 WHERE aggregate_kind='thread'",
                [],
            )?;
            assert!(EventShellGenesis::capture(store, root, &binding).is_err());
            Ok(())
        }).unwrap();
    }

    #[test]
    fn generated_pristine_bounded_reads_the_empty_exact_birth_and_refuses_work() {
        let (owner, binding) = generated();
        let root = owner.workspace().parent().unwrap();
        owner
            .with_store(|store| {
                let read = || EventShellGenesis::read_pristine_bounded(store, root, &binding);
                let snapshot = read()?;
                assert_eq!(snapshot["snapshotSequence"], 2);
                assert_eq!(snapshot["projection"]["thread"]["id"], binding.thread().as_str());
                assert_eq!(snapshot["projection"]["thread"]["title"], "Generated original");
                assert_eq!(snapshot["projection"]["thread"]["activeProviderThreadId"], Value::Null);
                assert_eq!(snapshot["projection"]["thread"]["updatedAt"], snapshot["projection"]["updatedAt"]);
                assert!(snapshot["projection"]["thread"].get("snoozedAt").is_none());
                for field in ["providerSessions", "messages", "runs", "visibleTurnItems"] {
                    assert_eq!(snapshot["projection"][field], json!([]));
                }
                assert_eq!(snapshot["latestLocalTurnOrdinal"], Value::Null);
                assert_eq!(snapshot["hasMoreHistory"], false);
                assert_eq!(snapshot["historyCursor"], Value::Null);

                store.connection().execute(
                    "INSERT INTO orchestration_v2_projection_metadata
                       (projection_name,schema_version,last_sequence,updated_at)
                     VALUES ('unexpected-work', 1, 2, '2026-12-08T00:00:00.000Z')",
                    [],
                )?;
                assert!(read().is_err());
                store.connection().execute(
                    "DELETE FROM orchestration_v2_projection_metadata WHERE projection_name='unexpected-work'",
                    [],
                )?;
                assert!(read().is_ok());
                store.connection().execute(
                    "UPDATE projection_projects SET archived_at=created_at WHERE project_id=?1",
                    [binding.project().as_str()],
                )?;
                assert!(read().is_err());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn continuation_requires_the_exact_activation_projection_and_original_receipt() {
        let (owner, binding) = generated();
        let root = owner.workspace().parent().unwrap();
        owner
            .with_store(|store| {
                let witness = EventShellGenesis::capture(store, root, &binding)?;
                assert!(
                    witness
                        .verify_activated_before_continuation(store, &binding)
                        .is_err()
                );
                let at = &witness.rows[1].at;
                let exact = witness.activated_projection(&binding, at)?;
                store.connection().execute(
                    "UPDATE orchestration_v2_projection_threads SET active_provider_thread_id=?1,
                   updated_at=?2, payload_json=?3 WHERE thread_id=?4",
                    params![
                        binding.provider_thread().as_str(),
                        at,
                        exact.to_string(),
                        binding.thread().as_str()
                    ],
                )?;
                witness.verify_activated_before_continuation(store, &binding)?;
                let tx = store.connection().unchecked_transaction()?;
                verify_generated_original_projection(&tx, &binding, &exact)?;
                for (key, value) in [
                    ("title", json!("Copied title")),
                    ("creationSource", json!("server")),
                    ("modelSelection", json!({"model":"other"})),
                    ("historyOrigin", json!("native")),
                ] {
                    let mut modified = exact.clone();
                    modified[key] = value;
                    assert!(
                        verify_generated_original_projection(&tx, &binding, &modified).is_err()
                    );
                    assert!(
                        witness
                            .verify_continuation_genesis(&tx, &binding, &modified)
                            .is_err()
                    );
                }
                tx.execute(
                    "UPDATE orchestration_command_receipts SET result_sequence=1
                WHERE aggregate_kind='thread'",
                    [],
                )?;
                assert!(
                    witness
                        .verify_continuation_genesis(&tx, &binding, &exact)
                        .is_err()
                );
                assert!(verify_generated_original_projection(&tx, &binding, &exact).is_err());
                tx.rollback()?;
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn fresh_readonly_connection_rejects_writes_and_same_content_replacement() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let root_path = root.path().canonicalize().unwrap();
        fs::create_dir(root_path.join("workspace")).unwrap();
        let database = root_path.join("state").join(DATABASE_FILE);
        let store = Store::open(&root_path.join("state")).unwrap();
        let file = identity(&database, false).unwrap();
        let directories = directory_identities(&root_path).unwrap();
        let birth = || Birth {
            sequence: 0,
            event_id: String::new(),
            command: String::new(),
            at: String::new(),
            payload: String::new(),
            metadata: String::new(),
        };
        let witness = EventShellGenesis {
            root: root_path,
            database,
            directories,
            file,
            rows: [birth(), birth()],
            project_title_update: None,
        };
        close_writer(store).unwrap();
        witness.require_closed_file().unwrap();
        let reader = Connection::open_with_flags(
            &witness.database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .unwrap();
        assert!(reader.is_readonly(rusqlite::MAIN_DB).unwrap());
        assert!(
            reader
                .execute("DELETE FROM orchestration_events", [])
                .is_err()
        );
        check_manifest(&reader).unwrap();
        drop(reader);
        let saved = witness.database.with_extension("saved");
        fs::rename(&witness.database, &saved).unwrap();
        fs::copy(&saved, &witness.database).unwrap();
        assert!(witness.require_identity().is_err());
    }
}
