//! One opt-in startup scratch store with genuine original application events.
//! No native catalog, provider runtime, or caller-owned path.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::{Uuid, Variant, Version};

#[cfg(unix)]
use super::bound_acp_original_projects::{
    BoundAcpOriginalProjectSnapshot, read_dormant_deleted_project, read_dormant_original_project,
};
use super::{
    command::ServerCommand,
    dormant_shell_snapshot::{MAX_DORMANT_RENAMES, VerifiedShell, read_verified_dormant_shell},
    event::{DomainEvent, EventBase, EventKind},
    ids::{CommandId, IdAllocator, ProjectId, ProviderInstanceId, ThreadId, Timestamp},
    store_sqlite::agent_event,
};
#[path = "dormant_project_delete.rs"]
pub(crate) mod dormant_project_delete;
#[path = "dormant_project_title.rs"]
pub(crate) mod dormant_project_title;
#[path = "root_launch_admission.rs"]
#[allow(dead_code)] // Opt-in launch admission; no transport invokes it yet.
pub(super) mod root_launch_admission;
pub(crate) use root_launch_admission::ReleasedRootLaunchWireIdentity;

use crate::services::orchestration::{
    db::{Store, StoreError, Stored},
    events::{EventStore, ProjectEvent},
    receipts::{Aggregate, Receipt, ReceiptStore},
};

pub(super) const MAX_DORMANT_THREADS: usize = 32;
const PROJECT_TITLE: &str = "Dormant shell scratch project";
const PROVIDER: &str = "dormant-shell-scratch";
const MODEL: &str = "inert-dormant-model";
const MAX_TITLE_BYTES: usize = 160;
const MAX_SAFE_SEQUENCE: i64 = 9_007_199_254_740_991;

pub(crate) struct DormantShellOwner {
    store: Mutex<Store>,
    project: ProjectId,
    project_command: CommandId,
    workspace: PathBuf,
    instance: ProviderInstanceId,
    // Keep the directory until after its DB connection is closed.
    _directory: tempfile::TempDir,
}

/// Sealed transfer from the unpublished disposable event owner. It cannot
/// be produced from a DB path, an ordinary Store, or a borrowed owner.
pub(super) struct DormantBoundSeed(DormantBoundParts);

pub(super) struct DormantBoundParts {
    pub(super) store: Store,
    pub(super) project: ProjectId,
    pub(super) thread: ThreadId,
    pub(super) instance: ProviderInstanceId,
    pub(super) created_at: Timestamp,
    pub(super) project_command: CommandId,
    pub(super) cwd: PathBuf,
    pub(super) directory: tempfile::TempDir,
}

impl DormantBoundSeed {
    pub(super) fn into_parts(self) -> DormantBoundParts {
        self.0
    }

    pub(super) fn model(&self) -> &'static str {
        MODEL
    }
}

impl DormantShellOwner {
    pub(crate) fn new() -> Stored<Self> {
        let mut temp = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = temp
            .prefix("t3-dormant-shell-")
            .tempdir()
            .map_err(|_| refused())?;
        let workspace = directory.path().join("workspace");
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&workspace)
                .map_err(|_| refused())?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir(&workspace).map_err(|_| refused())?;
        let workspace = workspace.canonicalize().map_err(|_| refused())?;
        let store = Store::open(&directory.path().join("state"))?;
        let project = ProjectId::new(Uuid::new_v4().to_string());
        let project_command = CommandId::new(format!("server:{}", Uuid::new_v4()));
        create_project(&store, &project, &project_command, &workspace)?;
        Ok(Self {
            store: Mutex::new(store),
            project,
            project_command,
            workspace,
            instance: ProviderInstanceId::new(PROVIDER),
            _directory: directory,
        })
    }

    pub(crate) fn project_id(&self) -> &ProjectId {
        &self.project
    }

    pub(super) fn project_title(&self) -> &'static str {
        PROJECT_TITLE
    }

    pub(super) fn project_command_id(&self) -> &CommandId {
        &self.project_command
    }

    pub(super) fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub(crate) fn provider_instance(&self) -> &ProviderInstanceId {
        &self.instance
    }

    pub(crate) fn model(&self) -> &'static str {
        MODEL
    }

    /// Permanently leave the dormant lane with exactly one verified original
    /// creation. No connection, path, or source can be supplied by a client.
    pub(super) fn into_bound_seed(self, thread: &ThreadId) -> Stored<DormantBoundSeed> {
        if !canonical_uuid(thread.as_str()) || thread.as_str() == self.project.as_str() {
            return Err(refused());
        }
        let created_at = self.with_store(|store| {
            let tx = store.connection().unchecked_transaction()?;
            let proved = read_verified_dormant_shell(&tx, &self)?;
            let app = proved
                .current_app_thread(thread.as_str())
                .ok_or_else(refused)?;
            let count: i64 = tx.query_row(
                "SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_threads LIMIT 2)",
                [],
                |row| row.get(0),
            )?;
            let nonordinary: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='bound_acp_retention')",
                [],
                |row| row.get(0),
            )?;
            if count != 1
                || nonordinary
                || proved.rename_count() != 0
                || proved.thread_stream_version(thread.as_str()) != Some(0)
                || app["modelSelection"] != json!({"instanceId": self.instance, "model": MODEL})
            {
                return Err(refused());
            }
            let stamp = app["createdAt"]
                .as_str()
                .filter(|stamp| canonical_stamp(stamp))
                .map(Timestamp::new)
                .ok_or_else(refused)?;
            tx.commit()?;
            Ok(stamp)
        })?;
        Ok(DormantBoundSeed(DormantBoundParts {
            store: self.store.into_inner().map_err(|_| refused())?,
            project: self.project,
            thread: thread.clone(),
            instance: self.instance,
            created_at,
            project_command: self.project_command,
            cwd: self.workspace,
            directory: self._directory,
        }))
    }

    /// Only the scoped shell reader may borrow this connection. Its snapshot
    /// must not mutate storage or leak a connection to the transport.
    pub(super) fn with_store<T>(&self, read: impl FnOnce(&Store) -> Stored<T>) -> Stored<T> {
        let store = self.store.lock().map_err(|_| refused())?;
        read(&store)
    }

    /// Return the accepted original event sequence, not a native catalog
    /// revision. Exact retries reuse the proved event and change nothing.
    pub(crate) fn dispatch_thread_create(&self, command: &ServerCommand) -> Stored<u64> {
        let create = Create::checked(self, command)?;
        let store = self.store.lock().map_err(|_| refused())?;
        let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
        if !self.project_is_active(&tx)? {
            return Err(refused());
        }

        let history = read_verified_dormant_shell(&tx, self)?;
        let receipts = ReceiptStore::on_connection(&tx);
        if let Some(replay) = receipts.get(command.command_id().as_str())? {
            let sequence = verify_create_replay(&history, self, command, &create, &replay)?;
            tx.commit()?;
            return Ok(sequence);
        }

        let duplicate: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1
                UNION ALL SELECT 1 FROM projection_threads WHERE thread_id=?1
                UNION ALL SELECT 1 FROM orchestration_events
                    WHERE (aggregate_kind='thread' AND stream_id=?1) OR command_id=?2
                UNION ALL SELECT 1 FROM orchestration_command_receipts
                    WHERE aggregate_kind='thread' AND aggregate_id=?1
                UNION ALL SELECT 1 FROM orchestration_v2_command_receipts
                    WHERE thread_id=?1 OR command_id=?2
            )",
            params![command.thread_id().as_str(), command.command_id().as_str()],
            |row| row.get(0),
        )?;
        let thread_count: usize = tx.query_row(
            "SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_threads LIMIT ?1)",
            [MAX_DORMANT_THREADS],
            |row| row.get(0),
        )?;
        if duplicate || thread_count >= MAX_DORMANT_THREADS {
            return Err(refused());
        }

        let now = timestamp();
        let mut base = EventBase::server(
            IdAllocator::random().next_event_id(),
            command.thread_id().clone(),
            Timestamp::new(now.clone()),
        );
        base.provider_instance_id = Some(self.instance.clone());
        let event = DomainEvent::new(
            base,
            EventKind::parse("thread.created").ok_or_else(refused)?,
            create.payload(self, command, &now),
        );
        let rows = EventStore::append_in_transaction(
            &tx,
            Some(command.command_id().as_str()),
            &[agent_event(&event)],
        )?;
        let [stored] = rows.as_slice() else {
            return Err(refused());
        };
        let sequence = safe_sequence(stored.sequence)?;
        if tx.execute(
            "INSERT INTO orchestration_v2_projection_threads (
                thread_id,project_id,title,default_provider,provider_instance_id,runtime_mode,
                interaction_mode,active_provider_thread_id,created_at,updated_at,archived_at,
                deleted_at,payload_json,fork_run_ids_json
             ) VALUES (?1,?2,?3,?4,?4,'approval-required',?5,NULL,?6,?6,NULL,NULL,?7,NULL)",
            params![
                command.thread_id().as_str(),
                self.project.as_str(),
                create.title,
                self.instance.as_str(),
                create.interaction,
                now,
                event.payload.to_string()
            ],
        )? != 1
            || !receipts.insert_if_absent(&accepted(
                command.command_id(),
                Aggregate::Thread,
                command.thread_id().as_str(),
                "thread.create",
                now,
                stored.sequence,
            ))?
        {
            return Err(refused());
        }
        tx.commit()?;
        Ok(sequence)
    }

    /// Append the original title metadata event only for a verified active
    /// dormant thread. Caller must already have the writer's operate scope.
    pub(crate) fn dispatch_thread_title_update(&self, command: &ServerCommand) -> Stored<u64> {
        let title = title_only(self, command)?;
        let thread = command.thread_id().as_str();
        let command_id = command.command_id().as_str();
        let store = self.store.lock().map_err(|_| refused())?;
        let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
        let history = read_verified_dormant_shell(&tx, self)?;
        let current = history.current_app_thread(thread).ok_or_else(refused)?;
        let receipts = ReceiptStore::on_connection(&tx);
        if let Some(replay) = receipts.get(command_id)? {
            let sequence = prove_title_replay(&history, command, title, &replay)?;
            tx.commit()?;
            return Ok(sequence);
        }

        let occupied: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM orchestration_events WHERE command_id=?1
                UNION ALL SELECT 1 FROM orchestration_v2_command_receipts WHERE command_id=?1
                UNION ALL SELECT 1 FROM orchestration_v2_events WHERE command_id=?1
            )",
            [command_id],
            |row| row.get(0),
        )?;
        if occupied || history.rename_count() >= MAX_DORMANT_RENAMES {
            return Err(refused());
        }

        let updated = current["updatedAt"].as_str().ok_or_else(refused)?;
        let old_title = current["title"].as_str().ok_or_else(refused)?;
        let created = current["createdAt"].as_str().ok_or_else(refused)?;
        let mode = current["interactionMode"].as_str().ok_or_else(refused)?;
        let now = timestamp();
        if !canonical_stamp(updated) || now.as_str() < updated {
            return Err(refused());
        }
        let next_version = history
            .thread_stream_version(thread)
            .and_then(|version| version.checked_add(1))
            .ok_or_else(refused)?;
        let original = current.to_string();
        let mut base = EventBase::server(
            IdAllocator::random().next_event_id(),
            command.thread_id().clone(),
            Timestamp::new(now.clone()),
        );
        base.provider_instance_id = Some(self.instance.clone());
        let event = DomainEvent::new(
            base,
            EventKind::parse("thread.metadata-updated").ok_or_else(refused)?,
            dormant_title_payload(current, title, &now),
        );
        let rows =
            EventStore::append_in_transaction(&tx, Some(command_id), &[agent_event(&event)])?;
        let [appended] = rows.as_slice() else {
            return Err(refused());
        };
        let sequence = safe_sequence(appended.sequence)?;
        let actual_version: i64 = tx.query_row(
            "SELECT stream_version FROM orchestration_events
              WHERE sequence=?1 AND aggregate_kind='thread' AND stream_id=?2 AND command_id=?3",
            params![appended.sequence, thread, command_id],
            |row| row.get(0),
        )?;
        if actual_version != next_version
            || tx.execute(
                "UPDATE orchestration_v2_projection_threads
                 SET title=?1,updated_at=?2,payload_json=?3
                 WHERE thread_id=?4 AND project_id=?5 AND default_provider=?6
                   AND provider_instance_id=?6 AND runtime_mode='approval-required'
                   AND interaction_mode=?7 AND created_at=?8 AND updated_at=?9 AND title=?10
                   AND active_provider_thread_id IS NULL AND fork_run_ids_json IS NULL
                   AND archived_at IS NULL AND deleted_at IS NULL
                   AND typeof(payload_json)='text' AND CAST(payload_json AS BLOB)=CAST(?11 AS BLOB)",
                params![title, now, event.payload.to_string(), thread, self.project.as_str(),
                    self.instance.as_str(), mode, created, updated, old_title, original],
            )? != 1
            || !receipts.insert_if_absent(&accepted(
                command.command_id(), Aggregate::Thread, thread, "thread.metadata.update",
                now, appended.sequence,
            ))?
        {
            return Err(refused());
        }
        let verified = read_verified_dormant_shell(&tx, self)?;
        if verified.proven_command(command_id)
            != Some(("thread.metadata-updated", thread, sequence, &event.payload))
            || verified.current_app_thread(thread) != Some(&event.payload)
        {
            return Err(refused());
        }
        tx.commit()?;
        Ok(sequence)
    }

    #[cfg(unix)]
    pub(super) fn original_project_snapshot(&self) -> Stored<BoundAcpOriginalProjectSnapshot> {
        let store = self.store.lock().map_err(|_| refused())?;
        let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Deferred)?;
        // Select the proof family by row state. A renamed tombstone still
        // has a custom title, but must not enter the active-title verifier.
        let deleted: bool = tx.query_row(
            "SELECT deleted_at IS NOT NULL FROM projection_projects WHERE project_id=?1",
            [self.project.as_str()],
            |row| row.get(0),
        )?;
        let snapshot = if deleted {
            read_dormant_deleted_project(&tx, self)?
        } else if self.project_is_active(&tx)? {
            read_dormant_original_project(
                &tx,
                self.project.as_str(),
                self.workspace.to_str().ok_or_else(refused)?,
            )?
        } else {
            return Err(refused());
        };
        tx.commit()?;
        Ok(snapshot)
    }

    fn project_is_active(&self, tx: &Transaction<'_>) -> Stored<bool> {
        let root = self.workspace.to_str().ok_or_else(refused)?;
        if dormant_project_title::verified_project_title_update(
            tx,
            self.project.as_str(),
            root,
            self.project_command.as_str(),
        )?
        .is_some()
        {
            return Ok(true);
        }
        Ok(tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM projection_projects p
                JOIN orchestration_command_receipts receipt ON receipt.command_id=?3
                JOIN orchestration_events e ON e.sequence=receipt.result_sequence
                WHERE p.project_id=?1 AND p.workspace_root=?2 AND p.title=?4
                  AND p.archived_at IS NULL AND p.deleted_at IS NULL
                  AND receipt.aggregate_kind='project' AND receipt.aggregate_id=?1
                  AND receipt.command_type='project.create' AND receipt.status='accepted'
                  AND receipt.error IS NULL AND receipt.accepted_at=p.created_at
                  AND e.aggregate_kind='project' AND e.stream_id=?1 AND e.stream_version=0
                  AND e.event_type='project.created' AND e.command_id=?3 AND e.correlation_id=?3
                  AND e.causation_event_id IS NULL AND e.actor_kind='server'
                  AND e.application_event_version=2 AND e.occurred_at=p.created_at
                  AND p.created_at=p.updated_at
            )",
            params![
                self.project.as_str(),
                root,
                self.project_command.as_str(),
                PROJECT_TITLE
            ],
            |row| row.get(0),
        )?)
    }
}

fn create_project(
    store: &Store,
    project: &ProjectId,
    command: &CommandId,
    workspace: &Path,
) -> Stored<()> {
    let workspace = workspace.to_str().ok_or_else(refused)?;
    let now = timestamp();
    let payload = json!({
        "projectId": project, "title": PROJECT_TITLE, "workspaceRoot": workspace,
        "defaultModelSelection": null, "faviconPath": null, "projectIcon": null,
        "scripts": [], "createdAt": now, "updatedAt": now
    });
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let event_id = IdAllocator::random().next_event_id();
    let sequence = EventStore::new(store).append_project_event(&ProjectEvent {
        event_id: event_id.as_str(),
        aggregate_id: project.as_str(),
        event_type: "project.created",
        occurred_at: &now,
        command_id: Some(command.as_str()),
        causation_event_id: None,
        correlation_id: Some(command.as_str()),
        payload: &payload,
        metadata: &json!({}),
    })?;
    safe_sequence(sequence)?;
    if tx.execute(
        "INSERT INTO projection_projects (
            project_id,title,workspace_root,scripts_json,created_at,updated_at,deleted_at,
            default_model_selection_json,default_thread_env_mode,favicon_path,auto_pull,
            project_icon_json,pinned_at,archived_at,has_custom_title,tracked_folders_json
         ) VALUES (?1,?2,?3,'[]',?4,?4,NULL,NULL,NULL,NULL,0,NULL,NULL,NULL,0,'[]')",
        params![project.as_str(), PROJECT_TITLE, workspace, now],
    )? != 1
        || !ReceiptStore::on_connection(&tx).insert_if_absent(&accepted(
            command,
            Aggregate::Project,
            project.as_str(),
            "project.create",
            now,
            sequence,
        ))?
    {
        return Err(refused());
    }
    tx.commit()?;
    Ok(())
}

struct Create<'a> {
    title: &'a str,
    source: &'a str,
    interaction: &'a str,
    renamed: bool,
}

impl<'a> Create<'a> {
    fn checked(scope: &DormantShellOwner, command: &'a ServerCommand) -> Stored<Self> {
        let body = command.body();
        let field = |name| body.get(name).and_then(Value::as_str);
        let title = field("title")
            .filter(|title| plain_title(title))
            .ok_or_else(refused)?;
        let source = field("creationSource")
            .filter(|source| matches!(*source, "web" | "mobile"))
            .ok_or_else(refused)?;
        let interaction = field("interactionMode")
            .filter(|mode| matches!(*mode, "default" | "plan"))
            .ok_or_else(refused)?;
        let renamed = match body.get("titleRenamed") {
            None => false,
            Some(Value::Bool(true)) => true,
            _ => return Err(refused()),
        };
        if command.type_tag() != "thread.create"
            || !canonical_uuid(command.command_id().as_str())
            || !canonical_uuid(command.thread_id().as_str())
            || field("projectId") != Some(scope.project.as_str())
            || command.thread_id().as_str() == scope.project.as_str()
            || command.command_id().as_str() == scope.project.as_str()
            || command.command_id().as_str() == command.thread_id().as_str()
            || field("createdBy") != Some("user")
            || field("runtimeMode") != Some("approval-required")
            || body.get("modelSelection") != Some(&json!({"instanceId":scope.instance,"model":MODEL}))
            || body.get("branch") != Some(&Value::Null)
            || body.get("worktreePath") != Some(&Value::Null)
            // The checked command decoder already requires the core fields.
            // Reject all optional launch/work data including a first prompt.
            || body.len() != 11 + usize::from(renamed)
        {
            return Err(refused());
        }
        Ok(Self {
            title,
            source,
            interaction,
            renamed,
        })
    }

    fn payload(&self, scope: &DormantShellOwner, command: &ServerCommand, now: &str) -> Value {
        dormant_thread_payload(
            scope,
            command.thread_id().as_str(),
            self.title,
            self.source,
            self.interaction,
            now,
            self.renamed,
        )
    }
}

/// Exact shared original event payload. Callers must independently validate
/// provenance, identifiers, time and metadata before using this comparison.
pub(super) fn dormant_thread_payload(
    scope: &DormantShellOwner,
    thread_id: &str,
    title: &str,
    source: &str,
    interaction: &str,
    now: &str,
    title_renamed: bool,
) -> Value {
    let mut payload = json!({
        "createdBy":"user", "creationSource":source,
        "id":thread_id, "projectId":scope.project, "title":title,
        "providerInstanceId":scope.instance,
        "modelSelection":{"instanceId":scope.instance,"model":MODEL},
        "runtimeMode":"approval-required", "interactionMode":interaction,
        "branch":null, "worktreePath":null, "activeProviderThreadId":null,
        "pullRequests":[],
        "lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":thread_id},
        "forkedFrom":null, "createdAt":now, "updatedAt":now, "archivedAt":null,
        "settledOverride":null, "settledAt":null, "snoozedUntil":null,
        "snoozedAt":null, "lastVisitedAt":null, "deletedAt":null
    });
    if title_renamed {
        payload["titleRenamed"] = json!(true);
    }
    payload
}

fn title_only<'a>(scope: &DormantShellOwner, command: &'a ServerCommand) -> Stored<&'a str> {
    let thread = command.thread_id().as_str();
    let command_id = command.command_id().as_str();
    if command.type_tag() != "thread.metadata.update"
        || !canonical_uuid(thread)
        || !canonical_uuid(command_id)
        || command_id == thread
        || command_id == scope.project.as_str()
        || thread == scope.project.as_str()
        || command.body().len() != 3
    {
        return Err(refused());
    }
    command
        .body()
        .get("title")
        .and_then(Value::as_str)
        .filter(|value| plain_title(value))
        .ok_or_else(refused)
}

/// Exact pinned title-only transform. The caller proves the prior full app
/// row and validates the title/clock before using or comparing this payload.
pub(super) fn dormant_title_payload(previous: &Value, title: &str, updated_at: &str) -> Value {
    let mut next = previous.clone();
    next["title"] = json!(title);
    next["titleRenamed"] = json!(true);
    next["titleRegeneration"] = Value::Null;
    next["updatedAt"] = json!(updated_at);
    next
}

fn prove_thread_replay<'a>(
    history: &'a VerifiedShell,
    command: &ServerCommand,
    receipt: &Receipt,
    operation: &str,
    event_kind: &str,
) -> Stored<(u64, &'a Value)> {
    let thread = command.thread_id().as_str();
    let sequence = safe_sequence(receipt.result_sequence)?;
    let (stored_kind, stored_thread, stored_sequence, payload) = history
        .proven_command(command.command_id().as_str())
        .ok_or_else(refused)?;
    if receipt.aggregate_kind != Aggregate::Thread
        || receipt.aggregate_id != thread
        || receipt.command_type != operation
        || receipt.status != "accepted"
        || receipt.error.is_some()
        || !canonical_stamp(&receipt.accepted_at)
        || stored_kind != event_kind
        || stored_thread != thread
        || stored_sequence != sequence
        || payload["updatedAt"].as_str() != Some(receipt.accepted_at.as_str())
    {
        return Err(refused());
    }
    Ok((sequence, payload))
}

fn verify_create_replay(
    history: &VerifiedShell,
    scope: &DormantShellOwner,
    command: &ServerCommand,
    create: &Create<'_>,
    receipt: &Receipt,
) -> Stored<u64> {
    let (sequence, payload) =
        prove_thread_replay(history, command, receipt, "thread.create", "thread.created")?;
    if payload != &create.payload(scope, command, &receipt.accepted_at) {
        return Err(refused());
    }
    Ok(sequence)
}

fn prove_title_replay(
    history: &VerifiedShell,
    command: &ServerCommand,
    title: &str,
    receipt: &Receipt,
) -> Stored<u64> {
    let (sequence, payload) = prove_thread_replay(
        history,
        command,
        receipt,
        "thread.metadata.update",
        "thread.metadata-updated",
    )?;
    if payload["title"].as_str() != Some(title) {
        return Err(refused());
    }
    Ok(sequence)
}

fn accepted(
    command: &CommandId,
    aggregate_kind: Aggregate,
    aggregate_id: &str,
    kind: &str,
    accepted_at: String,
    sequence: i64,
) -> Receipt {
    Receipt {
        command_id: command.as_str().to_owned(),
        aggregate_kind,
        aggregate_id: aggregate_id.to_owned(),
        command_type: kind.to_owned(),
        accepted_at,
        result_sequence: sequence,
        status: "accepted".into(),
        error: None,
    }
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|uuid| {
            uuid.get_variant() == Variant::RFC4122
                && uuid.get_version() == Some(Version::Random)
                && uuid.hyphenated().to_string() == value
        })
}

pub(super) fn plain_title(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_TITLE_BYTES
        && value.trim() == value
        && !value.chars().any(|scalar| {
            scalar.is_control()
                || matches!(
                    scalar,
                    '\u{061c}' | '\u{200e}' | '\u{200f}'
                        | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
}

fn timestamp() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn canonical_stamp(value: &str) -> bool {
    value.len() == 24
        && value
            .parse::<jiff::Timestamp>()
            .is_ok_and(|stamp| stamp.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == value)
}

fn safe_sequence(value: i64) -> Stored<u64> {
    if !(1..=MAX_SAFE_SEQUENCE).contains(&value) {
        return Err(refused());
    }
    u64::try_from(value).map_err(|_| refused())
}

fn refused() -> StoreError {
    StoreError("private dormant shell command unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn authored(owner: &DormantShellOwner, source: &str, mode: &str) -> Value {
        json!({
            "type":"thread.create",
            "commandId":Uuid::new_v4().to_string(),
            "threadId":Uuid::new_v4().to_string(),
            "projectId":owner.project_id(), "title":"Authored scratch thread",
            "createdBy":"user", "creationSource":source,
            "modelSelection":{"instanceId":owner.provider_instance(),"model":owner.model()},
            "runtimeMode":"approval-required", "interactionMode":mode,
            "branch":null,"worktreePath":null
        })
    }

    fn dispatch(owner: &DormantShellOwner, value: &Value) -> Stored<u64> {
        let command = ServerCommand::decode_client(value).map_err(|_| refused())?;
        owner.dispatch_thread_create(&command)
    }

    fn head(owner: &DormantShellOwner) -> i64 {
        owner
            .with_store(|store| EventStore::new(store).latest_application_sequence())
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn original_project_snapshot_requires_the_full_renamed_tombstone_proof() {
        let owner = DormantShellOwner::new().unwrap();
        let project = owner.project_id();
        let rename = CommandId::new(Uuid::new_v4().to_string());
        let delete = CommandId::new(Uuid::new_v4().to_string());
        let title = "Renamed project that will be deleted";
        let renamed = owner
            .dispatch_empty_project_title_update(project, &rename, title)
            .unwrap();
        let active = serde_json::to_value(owner.original_project_snapshot().unwrap()).unwrap();
        assert_eq!(active["projects"][0]["title"], title);

        owner.dispatch_empty_project_delete(project, &delete).unwrap();
        let removed = serde_json::to_value(owner.original_project_snapshot().unwrap()).unwrap();
        assert_eq!(removed["projects"], json!([]));

        owner
            .with_store(|store| {
                assert_eq!(
                    store.connection().execute(
                        "UPDATE orchestration_events SET payload_json='{}' WHERE sequence=?1",
                        [renamed.sequence],
                    )?,
                    1
                );
                Ok(())
            })
            .unwrap();
        assert!(owner.original_project_snapshot().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn bound_seed_moves_the_original_connection_and_authored_events() {
        use super::super::bound_acp_owned_store::BoundAcpOwnedStore;
        let owner = DormantShellOwner::new().unwrap();
        let project = owner.project_id().clone();
        let workspace = owner.workspace().to_owned();
        let input = authored(&owner, "web", "default");
        let command = ServerCommand::decode_client(&input).unwrap();
        let sequence = owner.dispatch_thread_create(&command).unwrap();
        owner
            .with_store(|store| {
                // TEMP survives only when the existing Store connection moves.
                store.connection().execute_batch(
                    "CREATE TEMP TABLE same_connection (value TEXT);
                INSERT INTO same_connection VALUES('retained');",
                )?;
                Ok(())
            })
            .unwrap();
        let seed = owner.into_bound_seed(command.thread_id()).unwrap();
        let owned = BoundAcpOwnedStore::from_event_shell_seed(seed).unwrap();
        assert_eq!(owned.project(), &project);
        assert_eq!(owned.thread(), command.thread_id());
        assert_eq!(owned.cwd(), workspace);
        let conn = owned.store().connection();
        let probe: String = conn
            .query_row("SELECT value FROM same_connection", [], |row| row.get(0))
            .unwrap();
        assert_eq!(probe, "retained");
        let events: (i64, String, String) = conn
            .query_row(
                "SELECT sequence,command_id,json_extract(payload_json,'$.creationSource')
             FROM orchestration_events WHERE event_type='thread.created'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            events,
            (
                i64::try_from(sequence).unwrap(),
                command.command_id().as_str().to_owned(),
                "web".to_owned()
            )
        );
        assert_eq!(
            EventStore::new(owned.store())
                .latest_application_sequence()
                .unwrap(),
            events.0
        );
        assert_eq!(owned.catalog().unwrap().snapshot().threads.len(), 1);
        drop(owned);
        assert!(!workspace.exists());
    }

    #[test]
    fn bound_seed_rejects_other_membership_or_renamed_history() {
        let owner = DormantShellOwner::new().unwrap();
        let input = authored(&owner, "mobile", "plan");
        dispatch(&owner, &input).unwrap();
        assert!(
            owner
                .into_bound_seed(&ThreadId::new(Uuid::new_v4().to_string()))
                .is_err()
        );

        let owner = DormantShellOwner::new().unwrap();
        let input = authored(&owner, "mobile", "plan");
        let thread = ThreadId::new(input["threadId"].as_str().unwrap());
        dispatch(&owner, &input).unwrap();
        dispatch(&owner, &authored(&owner, "web", "default")).unwrap();
        assert!(owner.into_bound_seed(&thread).is_err());

        let owner = DormantShellOwner::new().unwrap();
        let input = authored(&owner, "web", "default");
        let thread = ThreadId::new(input["threadId"].as_str().unwrap());
        dispatch(&owner, &input).unwrap();
        let renamed = ServerCommand::decode_client(&json!({
            "type":"thread.metadata.update", "commandId":Uuid::new_v4().to_string(),
            "threadId":thread, "title":"Renamed after create"
        }))
        .unwrap();
        owner.dispatch_thread_title_update(&renamed).unwrap();
        assert!(owner.into_bound_seed(&thread).is_err());
    }

    #[test]
    fn events_projection_and_original_receipts_share_one_sequence() {
        let owner = DormantShellOwner::new().unwrap();
        assert!(owner.workspace().is_dir());
        let boot = head(&owner);
        assert_eq!(boot, 1);
        let mut input = authored(&owner, "mobile", "plan");
        input["titleRenamed"] = json!(true);
        let actual = dispatch(&owner, &input).unwrap();
        assert_eq!(dispatch(&owner, &input).unwrap(), actual);
        assert_eq!(head(&owner), i64::try_from(actual).unwrap());
        owner
            .with_store(|store| {
                let receipts = ReceiptStore::new(store);
                let project_receipt = receipts.get(owner.project_command_id().as_str())?.unwrap();
                assert_eq!(project_receipt.aggregate_kind, Aggregate::Project);
                assert_eq!(project_receipt.result_sequence, boot);
                let receipt = receipts.get(input["commandId"].as_str().unwrap())?.unwrap();
                assert_eq!(receipt.aggregate_kind, Aggregate::Thread);
                assert_eq!(receipt.result_sequence, i64::try_from(actual).unwrap());
                let (event, projected): (String, String) = store.connection().query_row(
                    "SELECT e.payload_json,t.payload_json FROM orchestration_events e
                     JOIN orchestration_v2_projection_threads t ON t.thread_id=e.stream_id
                     WHERE e.sequence=?1 AND e.event_type='thread.created'",
                    [receipt.result_sequence],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(projected, event);
                let projected: Value = serde_json::from_str(&projected).unwrap();
                assert_eq!(projected["creationSource"], "mobile");
                assert_eq!(projected["interactionMode"], "plan");
                assert_eq!(projected["titleRenamed"], true);
                assert_eq!(projected["createdAt"], receipt.accepted_at);
                assert!(projected.get("historyOrigin").is_none());
                Ok(())
            })
            .unwrap();
        let mut changed = input.clone();
        changed["title"] = json!("Replay must match");
        assert!(dispatch(&owner, &changed).is_err());
        let mut collision = input;
        collision["commandId"] = json!(Uuid::new_v4().to_string());
        assert!(dispatch(&owner, &collision).is_err());
        assert_eq!(head(&owner), i64::try_from(actual).unwrap());
    }

    #[test]
    fn invalid_scope_and_failed_projection_do_not_leave_event_or_receipt() {
        let owner = DormantShellOwner::new().unwrap();
        let boot = head(&owner);
        let command = authored(&owner, "web", "default");
        for (key, value) in [
            ("projectId", json!(Uuid::new_v4().to_string())),
            ("createdBy", json!("system")),
            ("creationSource", json!("server")),
            (
                "modelSelection",
                json!({"instanceId":"other","model":MODEL}),
            ),
            ("worktreePath", json!("/not-a-generated-workspace")),
            ("titleRenamed", json!(false)),
        ] {
            let mut tampered = command.clone();
            tampered[key] = value;
            assert!(dispatch(&owner, &tampered).is_err(), "{key}");
        }
        {
            let store = owner.store.lock().unwrap();
            store
                .connection()
                .execute_batch(
                    "CREATE TEMP TRIGGER abort_shell_thread BEFORE INSERT
                 ON orchestration_v2_projection_threads
                 BEGIN SELECT RAISE(ABORT,'only a synthetic test fault'); END;",
                )
                .unwrap();
        }
        assert!(dispatch(&owner, &command).is_err());
        assert_eq!(head(&owner), boot);
        owner
            .with_store(|store| {
                assert!(
                    ReceiptStore::new(store)
                        .get(command["commandId"].as_str().unwrap())?
                        .is_none()
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn cap_does_not_prevent_reading_the_original_receipt_for_exact_replay() {
        let owner = DormantShellOwner::new().unwrap();
        let first = authored(&owner, "web", "default");
        let first_sequence = dispatch(&owner, &first).unwrap();
        for _ in 1..MAX_DORMANT_THREADS {
            dispatch(&owner, &authored(&owner, "mobile", "plan")).unwrap();
        }
        let capped = head(&owner);
        assert!(dispatch(&owner, &authored(&owner, "web", "default")).is_err());
        assert_eq!(dispatch(&owner, &first).unwrap(), first_sequence);
        assert_eq!(head(&owner), capped);
    }

    fn rename(thread: &Value, title: &str) -> Value {
        json!({
            "type":"thread.metadata.update", "commandId":Uuid::new_v4().to_string(),
            "threadId":thread, "title":title,
        })
    }

    fn dispatch_title(owner: &DormantShellOwner, value: &Value) -> Stored<u64> {
        let command = ServerCommand::decode_client(value).map_err(|_| refused())?;
        owner.dispatch_thread_title_update(&command)
    }

    #[test]
    fn title_rename_replays_the_historical_result_and_preserves_immutable_facts() {
        let owner = DormantShellOwner::new().unwrap();
        let create = authored(&owner, "mobile", "plan");
        let thread = &create["threadId"];
        let first = dispatch(&owner, &create).unwrap();
        let same = rename(thread, create["title"].as_str().unwrap());
        let same_sequence = dispatch_title(&owner, &same).unwrap();
        assert!(same_sequence > first);
        let changed = rename(thread, "Changed only the title");
        let last = dispatch_title(&owner, &changed).unwrap();
        assert!(last > same_sequence);
        assert_eq!(dispatch_title(&owner, &same).unwrap(), same_sequence);
        assert_eq!(dispatch(&owner, &create).unwrap(), first);
        assert_eq!(head(&owner), i64::try_from(last).unwrap());

        let mut conflict = same.clone();
        conflict["title"] = changed["title"].clone();
        assert!(dispatch_title(&owner, &conflict).is_err());
        owner.with_store(|store| {
            let conn = store.connection();
            let (version, raw, kind, seq, at): (i64,String,String,i64,String) = conn.query_row(
                "SELECT e.stream_version,t.payload_json,r.command_type,r.result_sequence,r.accepted_at
                FROM orchestration_v2_projection_threads t
                JOIN orchestration_events e ON e.stream_id=t.thread_id AND e.event_type='thread.metadata-updated'
                JOIN orchestration_command_receipts r ON r.command_id=e.command_id
                WHERE t.thread_id=?1 AND e.sequence=?2",
                params![thread.as_str().unwrap(),i64::try_from(last).unwrap()],
                |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
            )?;
            let current: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(version, 2);
            assert_eq!(kind, "thread.metadata.update");
            assert_eq!(seq, i64::try_from(last).unwrap());
            assert_eq!(current["title"], changed["title"]);
            assert_eq!(current["titleRenamed"], true);
            assert_eq!(current.get("titleRegeneration"), Some(&Value::Null));
            assert_eq!(current["updatedAt"], at);
            assert_eq!(current["creationSource"], "mobile");
            assert_eq!(current["interactionMode"], "plan");
            assert_eq!(current["modelSelection"], create["modelSelection"]);
            Ok(())
        }).unwrap();
    }

    #[test]
    fn title_projection_or_receipt_failure_rolls_back_the_appended_event() {
        let owner = DormantShellOwner::new().unwrap();
        let create = authored(&owner, "web", "default");
        dispatch(&owner, &create).unwrap();
        let before = head(&owner);
        let command = rename(&create["threadId"], "Never committed");
        let mut extra = command.clone();
        extra["branch"] = Value::Null;
        assert!(dispatch_title(&owner, &extra).is_err());
        assert!(
            dispatch_title(
                &owner,
                &rename(&json!(Uuid::new_v4().to_string()), "Foreign")
            )
            .is_err()
        );
        for sql in [
            "CREATE TEMP TRIGGER abort_rename BEFORE UPDATE ON orchestration_v2_projection_threads
             BEGIN SELECT RAISE(ABORT,'synthetic title projection error'); END;",
            "CREATE TEMP TRIGGER abort_rename BEFORE INSERT ON orchestration_command_receipts
             BEGIN SELECT RAISE(ABORT,'synthetic title receipt error'); END;",
        ] {
            owner
                .with_store(|store| {
                    store.connection().execute_batch(sql)?;
                    Ok(())
                })
                .unwrap();
            assert!(dispatch_title(&owner, &command).is_err());
            assert_eq!(head(&owner), before);
            owner
                .with_store(|store| {
                    let conn = store.connection();
                    let title: String = conn.query_row(
                        "SELECT title FROM orchestration_v2_projection_threads WHERE thread_id=?1",
                        [create["threadId"].as_str().unwrap()],
                        |row| row.get(0),
                    )?;
                    assert_eq!(title, create["title"].as_str().unwrap());
                    assert!(
                        ReceiptStore::new(store)
                            .get(command["commandId"].as_str().unwrap())?
                            .is_none()
                    );
                    conn.execute_batch("DROP TRIGGER abort_rename;")?;
                    Ok(())
                })
                .unwrap();
        }
    }

    #[test]
    fn fresh_renames_capped_without_losing_original_receipts() {
        let owner = DormantShellOwner::new().unwrap();
        let create = authored(&owner, "web", "default");
        let first_create = dispatch(&owner, &create).unwrap();
        let first = rename(&create["threadId"], "One");
        let first_rename = dispatch_title(&owner, &first).unwrap();
        for _ in 1..MAX_DORMANT_RENAMES {
            dispatch_title(&owner, &rename(&create["threadId"], "Repeated")).unwrap();
        }
        let capped = head(&owner);
        assert!(dispatch_title(&owner, &rename(&create["threadId"], "Over limit")).is_err());
        assert_eq!(dispatch_title(&owner, &first).unwrap(), first_rename);
        assert_eq!(dispatch(&owner, &create).unwrap(), first_create);
        assert_eq!(head(&owner), capped);
    }
}
