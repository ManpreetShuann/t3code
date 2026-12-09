//! Complete pinned shell snapshot for the dedicated disposable event owner.
//! Only its own bounded creation and title events may source replay.
//! No provider access, legacy reads, or general catalog projection.

use std::{
    collections::{BTreeMap, HashSet},
    io::ErrorKind,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::{Uuid, Variant, Version};

use super::{
    dormant_shell_owner::{
        DormantShellOwner, MAX_DORMANT_THREADS,
        dormant_project_title::verified_project_title_update, dormant_thread_payload,
        dormant_title_payload,
    },
    shell_replay_sqlite::read_shell_replay,
    subscribe_shell::ShellResumePlan,
};
use crate::services::orchestration::db::{StoreError, Stored};

pub(super) const MAX_DORMANT_RENAMES: usize = 32;
const MAX_EVENTS: usize = MAX_DORMANT_THREADS + MAX_DORMANT_RENAMES + 2;
const MAX_SAFE_SEQUENCE: i64 = 9_007_199_254_740_991;

pub(crate) fn read_dormant_shell(owner: &DormantShellOwner) -> Stored<Value> {
    with_verified_shell(owner, |_, shell| {
        let project_identities = match &shell.project {
            VerifiedProject::Active { .. } => project_identity_digest(owner.project_id().as_str())?,
            VerifiedProject::Removed { .. } => URL_SAFE_NO_PAD.encode(Sha256::digest([])),
        };
        let mut snapshot = shell.into_snapshot();
        snapshot["projectIdentities"] = json!(project_identities);
        Ok(snapshot)
    })
}

/// Point-in-time original AppThread projection for the same event owner.
/// No shell summary, replay position, or separate catalog supplies this read.
pub(crate) fn read_dormant_event_thread_projection(
    owner: &DormantShellOwner,
    thread_id: &str,
) -> Stored<Option<Value>> {
    Ok(read_dormant_event_thread_snapshot(owner, thread_id)?.map(|(_, projection)| projection))
}

/// Original ThreadSnapshot uses the selected thread's highest v2 event
/// sequence, not the application head. Read it with its proven projection.
pub(crate) fn read_dormant_event_thread_snapshot(
    owner: &DormantShellOwner,
    thread_id: &str,
) -> Stored<Option<(u64, Value)>> {
    if !canonical_uuid(thread_id) || thread_id == owner.project_id().as_str() {
        return Err(refused());
    }
    with_verified_shell(owner, |_, shell| {
        let Some(row) = shell
            .latest
            .get(thread_id)
            .map(|&index| &shell.history[index])
        else {
            return Ok(None);
        };
        let mut thread = row.app_thread.clone();
        let fields = thread.as_object_mut().ok_or_else(refused)?;
        let updated_at = fields.get("updatedAt").cloned().ok_or_else(refused)?;
        // Persisted on the server's thread state but not declared in the
        // original RPC's AppThread schema. This is not a missing fact.
        fields.remove("snoozedAt");
        // The complete event fold, its receipts and exact projection
        // agree, and the same transaction proved all runtime/item surfaces
        // empty: no history or provider state is being inferred or hidden.
        Ok(Some((
            row.sequence,
            json!({
                "thread":thread, "updatedAt":updated_at,
                "runs":[], "attempts":[], "nodes":[], "subagents":[],
                "providerSessions":[], "providerThreads":[], "providerTurns":[],
                "runtimeRequests":[], "messages":[], "plans":[], "turnItems":[],
                "checkpointScopes":[], "checkpoints":[], "contextHandoffs":[],
                "contextTransfers":[], "visibleTurnItems":[]
            }),
        )))
    })
}

/// One coherent initial or live read. The owner transports these frames;
/// no cursor, acknowledgement, or subscription state is stored here.
pub(crate) struct DormantShellStream {
    pub(crate) head: u64,
    pub(crate) items: Vec<Value>,
    pub(crate) finish_after_ack: bool,
}

pub(crate) fn read_dormant_shell_stream(
    owner: &DormantShellOwner,
    after_sequence: Option<u64>,
    http_snapshot_fallback: bool,
    request_completion_marker: bool,
) -> Stored<DormantShellStream> {
    with_verified_shell(owner, |tx, shell| {
        let head = shell.event_head();
        let replay = if let Some(after) = after_sequence {
            shell.replay(tx, after, http_snapshot_fallback)?
        } else {
            None
        };
        let mut items = if let Some(items) = replay {
            items
        } else if after_sequence.is_some() && http_snapshot_fallback {
            return Ok(DormantShellStream {
                head,
                items: vec![json!({"kind":"snapshot-required"})],
                finish_after_ack: true,
            });
        } else {
            // The WS snapshot schema does not carry the HTTP identities
            // digest. No identity enrichment roots were resolved here.
            vec![json!({"kind":"snapshot", "snapshot":shell.into_snapshot()})]
        };
        if request_completion_marker {
            items.push(json!({"kind":"synchronized"}));
        }
        Ok(DormantShellStream {
            head,
            items,
            finish_after_ack: false,
        })
    })
}

pub(crate) fn read_dormant_shell_deltas(
    owner: &DormantShellOwner,
    after_sequence: u64,
) -> Stored<DormantShellStream> {
    with_verified_shell(owner, |tx, shell| {
        let items = shell
            .replay(tx, after_sequence, false)?
            .ok_or_else(refused)?;
        Ok(DormantShellStream {
            head: shell.event_head(),
            items,
            finish_after_ack: false,
        })
    })
}

fn with_verified_shell<T>(
    owner: &DormantShellOwner,
    read: impl FnOnce(&Transaction<'_>, VerifiedShell) -> Stored<T>,
) -> Stored<T> {
    owner
        .with_store(|store| {
            let tx = store.connection().unchecked_transaction()?;
            let shell = read_verified_dormant_shell(&tx, owner)?;
            let value = read(&tx, shell)?;
            tx.commit()?;
            Ok(value)
        })
        .map_err(|_| refused())
}

/// Shared proof on the caller's already-owned SQLite transaction. Never
/// accesses the owner's mutex; the caller must supply its exact store.
pub(super) fn read_verified_dormant_shell(
    tx: &Transaction<'_>,
    owner: &DormantShellOwner,
) -> Stored<VerifiedShell> {
    let path = owner.workspace();
    let workspace = path.to_str().ok_or_else(refused)?;
    if !path.is_absolute()
        || !path.is_dir()
        || path.canonicalize().ok().as_deref() != Some(path)
        || !path
            .join(".git")
            .symlink_metadata()
            .is_err_and(|error| error.kind() == ErrorKind::NotFound)
    {
        return Err(refused());
    }
    require_pristine_surfaces(tx)?;
    let scope = ShellScope {
        owner,
        project: owner.project_id().as_str(),
        title: owner.project_title(),
        workspace,
        instance: owner.provider_instance().as_str(),
        project_command: owner.project_command_id().as_str(),
    };
    let shell = match owner.verified_empty_project_tombstone(tx)? {
        Some((created_sequence, deletion)) => VerifiedShell {
            project: VerifiedProject::Removed {
                created_sequence,
                sequence: deletion.sequence,
                id: scope.project.to_owned(),
                update: deletion.rename.map(|rename| SequencedShellRow {
                    sequence: rename.sequence,
                    shell: project_value(
                        &scope,
                        &rename.title,
                        &rename.created_at,
                        &rename.updated_at,
                        true,
                    ),
                }),
            },
            history: Vec::new(),
            latest: BTreeMap::new(),
            renames: 0,
        },
        None => read_projection(tx, &scope)?,
    };
    // Match the EventStore application head in the exact caller transaction.
    let head = read_shell_replay(tx, None, false)
        .map_err(|_| refused())?
        .application_head;
    if head != shell.event_head() {
        return Err(refused());
    }
    Ok(shell)
}

struct SequencedShellRow {
    sequence: u64,
    shell: Value,
}

struct SequencedThread {
    sequence: u64,
    shell: Value,
    app_thread: Value,
    event_type: String,
    thread_id: String,
    command: String,
    stream_version: i64,
}

enum VerifiedProject {
    Active {
        genesis: SequencedShellRow,
        update: Option<SequencedShellRow>,
    },
    Removed {
        created_sequence: u64,
        sequence: u64,
        id: String,
        update: Option<SequencedShellRow>,
    },
}

pub(super) struct VerifiedShell {
    project: VerifiedProject,
    history: Vec<SequencedThread>,
    latest: BTreeMap<String, usize>,
    renames: usize,
}

impl VerifiedShell {
    #[cfg(unix)]
    pub(super) fn has_removed_project(&self) -> bool {
        matches!(self.project, VerifiedProject::Removed { .. })
    }

    pub(super) fn current_app_thread(&self, id: &str) -> Option<&Value> {
        self.latest
            .get(id)
            .map(|&index| &self.history[index].app_thread)
    }

    pub(super) fn thread_stream_version(&self, id: &str) -> Option<i64> {
        self.latest
            .get(id)
            .map(|&index| self.history[index].stream_version)
    }

    pub(super) fn proven_command(&self, command_id: &str) -> Option<(&str, &str, u64, &Value)> {
        self.history
            .iter()
            .find(|row| row.command == command_id)
            .map(|row| {
                (
                    row.event_type.as_str(),
                    row.thread_id.as_str(),
                    row.sequence,
                    &row.app_thread,
                )
            })
    }

    pub(super) fn rename_count(&self) -> usize {
        self.renames
    }

    fn event_head(&self) -> u64 {
        match &self.project {
            VerifiedProject::Active { genesis, update } => self
                .history
                .last()
                .map_or(update.as_ref().unwrap_or(genesis).sequence, |row| {
                    row.sequence
                }),
            VerifiedProject::Removed { sequence, .. } => *sequence,
        }
    }

    fn into_snapshot(self) -> Value {
        let head = self.event_head();
        let projects = match &self.project {
            VerifiedProject::Active { genesis, update } => {
                vec![&update.as_ref().unwrap_or(genesis).shell]
            }
            VerifiedProject::Removed { .. } => Vec::new(),
        };
        // Historical events are never returned as duplicate snapshot rows.
        let mut threads = self
            .latest
            .values()
            .map(|&index| &self.history[index].shell)
            .collect::<Vec<_>>();
        threads.sort_by(|left, right| {
            (left["updatedAt"].as_str(), left["id"].as_str())
                .cmp(&(right["updatedAt"].as_str(), right["id"].as_str()))
        });
        json!({
            "schemaVersion":2,
            "snapshotSequence":head,
            "projects":projects,
            "threads":threads,
            "archivedThreads":[],
        })
    }

    fn replay(
        &self,
        tx: &Transaction<'_>,
        after: u64,
        http_snapshot_fallback: bool,
    ) -> Stored<Option<Vec<Value>>> {
        let head = self.event_head();
        // A number in a legal AUTOINCREMENT hole is not evidence a client
        // holds this scratch store's rows. Neither is a future sequence or
        // zero: the real startup snapshot always includes ProjectCreated.
        let known_project_sequence = match &self.project {
            VerifiedProject::Active { genesis, update } => {
                after == genesis.sequence
                    || update.as_ref().is_some_and(|row| after == row.sequence)
            }
            VerifiedProject::Removed {
                created_sequence,
                sequence,
                update,
                ..
            } => {
                after == *created_sequence
                    || after == *sequence
                    || update.as_ref().is_some_and(|row| after == row.sequence)
            }
        };
        if !known_project_sequence && !self.history.iter().any(|row| row.sequence == after) {
            return Ok(None);
        }
        let admission =
            read_shell_replay(tx, Some(after), http_snapshot_fallback).map_err(|_| refused())?;
        if admission.application_head != head {
            return Err(refused());
        }
        match admission.plan {
            ShellResumePlan::Replay {
                after_sequence,
                through_sequence,
            } if after_sequence == after && through_sequence == head => {}
            ShellResumePlan::Replay { .. } => return Err(refused()),
            ShellResumePlan::Snapshot | ShellResumePlan::SnapshotRequired => return Ok(None),
        }
        let rows = self.history.iter().filter(|row| row.sequence > after);
        let removal = match &self.project {
            VerifiedProject::Removed { sequence, id, .. } if *sequence > after => {
                Some(json!({"kind":"project.removed", "sequence":sequence, "projectId":id}))
            }
            _ => None,
        };
        let update = match &self.project {
            VerifiedProject::Active {
                update: Some(row), ..
            }
            | VerifiedProject::Removed {
                update: Some(row), ..
            } if row.sequence > after => Some(
                json!({"kind":"project.updated", "sequence":row.sequence, "project":row.shell}),
            ),
            _ => None,
        };
        let count = u64::try_from(
            rows.clone().count() + usize::from(removal.is_some()) + usize::from(update.is_some()),
        )
        .map_err(|_| refused())?;
        match admission.evidence {
            None if after == head && count == 0 => {}
            Some(evidence) if after < head && count > 0 && evidence.event_count == count => {}
            _ => return Err(refused()),
        }
        // Each delta retains its own proved historical state, not the latest row.
        // A project tombstone only occurs on the empty owner (no thread deltas).
        Ok(Some(
            update
                .into_iter()
                .chain(rows.map(|row| {
                    json!({
                        "kind":"thread.updated", "sequence":row.sequence,
                        "location":"active", "thread":row.shell
                    })
                }))
                .chain(removal)
                .collect(),
        ))
    }
}

struct ShellScope<'a> {
    owner: &'a DormantShellOwner,
    project: &'a str,
    title: &'a str,
    workspace: &'a str,
    instance: &'a str,
    project_command: &'a str,
}

struct EventRow {
    sequence: i64,
    kind: String,
    stream: String,
    event_type: String,
    command: String,
    stamp: String,
    payload: Value,
    metadata: Value,
}

fn read_projection(tx: &Transaction<'_>, scope: &ShellScope<'_>) -> Stored<VerifiedShell> {
    let mut statement = tx.prepare(
        "SELECT sequence,aggregate_kind,stream_id,event_type,command_id,occurred_at,payload_json,
                metadata_json,stream_version,application_event_version,causation_event_id,
                correlation_id,actor_kind
         FROM orchestration_events ORDER BY sequence LIMIT ?1",
    )?;
    let mut rows = statement.query([MAX_EVENTS + 1])?;
    let mut project = None;
    let mut project_update = None;
    let verified_update =
        verified_project_title_update(tx, scope.project, scope.workspace, scope.project_command)?;
    let mut history: Vec<SequencedThread> = Vec::new();
    let mut latest: BTreeMap<String, usize> = BTreeMap::new();
    let mut commands = HashSet::new();
    let mut renames = 0;
    let mut seen = 0;
    while let Some(row) = rows.next()? {
        seen += 1;
        if seen > MAX_EVENTS {
            return Err(refused());
        }
        let event = EventRow {
            sequence: row.get(0)?,
            kind: row.get(1)?,
            stream: row.get(2)?,
            event_type: row.get(3)?,
            command: row.get(4)?,
            stamp: row.get(5)?,
            payload: read_json(row.get_ref(6)?.as_str().map_err(|_| refused())?)?,
            metadata: read_json(row.get_ref(7)?.as_str().map_err(|_| refused())?)?,
        };
        let cause: Option<&str> = row.get_ref(10)?.as_str_or_null().map_err(|_| refused())?;
        let correlation: Option<&str> = row.get_ref(11)?.as_str_or_null().map_err(|_| refused())?;
        let stream_version: i64 = row.get(8)?;
        let actor = if event.kind == "project" && event.event_type == "project.meta-updated" {
            "client"
        } else {
            "server"
        };
        if !(1..=MAX_SAFE_SEQUENCE).contains(&event.sequence)
            || !valid_stamp(&event.stamp)
            || !commands.insert(event.command.clone())
            || row.get::<_, i64>(9)? != 2
            || cause.is_some()
            || correlation != Some(event.command.as_str())
            || row.get_ref(12)?.as_str().map_err(|_| refused())? != actor
        {
            return Err(refused());
        }
        let sequence = u64::try_from(event.sequence).map_err(|_| refused())?;
        match event.kind.as_str() {
            "project" if seen == 1 && stream_version == 0 => {
                project = Some(SequencedShellRow {
                    sequence,
                    shell: project_shell(tx, scope, &event)?,
                });
            }
            // This read lane admits exactly one project rename before any
            // thread event, so historic project deltas precede thread replay.
            "project" if seen == 2 && stream_version == 1 && project.is_some() => {
                let proved = verified_update.as_ref().ok_or_else(refused)?;
                if proved.sequence != sequence
                    || proved.command_id != event.command
                    || proved.updated_at != event.stamp
                {
                    return Err(refused());
                }
                let genesis = project.as_ref().ok_or_else(refused)?;
                if genesis.shell["createdAt"].as_str() != Some(proved.created_at.as_str()) {
                    return Err(refused());
                }
                project_update = Some(SequencedShellRow {
                    sequence,
                    shell: project_value(
                        scope,
                        &proved.title,
                        &proved.created_at,
                        &proved.updated_at,
                        true,
                    ),
                });
            }
            "thread" if project.is_some() => {
                verify_thread_identity(scope, &event)?;
                let prior = latest.get(&event.stream).map(|&index| &history[index]);
                match (event.event_type.as_str(), prior) {
                    ("thread.created", None)
                        if stream_version == 0 && latest.len() < MAX_DORMANT_THREADS =>
                    {
                        verify_creation(scope, &event)?;
                        require_receipt(tx, &event, "thread.create")?;
                    }
                    ("thread.metadata-updated", Some(prior))
                        if prior.stream_version.checked_add(1) == Some(stream_version)
                            && renames < MAX_DORMANT_RENAMES =>
                    {
                        verify_rename(&prior.app_thread, &event)?;
                        require_receipt(tx, &event, "thread.metadata.update")?;
                        renames += 1;
                    }
                    _ => return Err(refused()),
                }
                let shell = thread_shell(&event.payload)?;
                latest.insert(event.stream.clone(), history.len());
                history.push(SequencedThread {
                    sequence,
                    shell,
                    app_thread: event.payload,
                    event_type: event.event_type,
                    thread_id: event.stream,
                    command: event.command,
                    stream_version,
                });
            }
            _ => return Err(refused()),
        }
    }
    drop(rows);
    drop(statement);
    let counts = tx.query_row(
        "SELECT (SELECT count(*) FROM projection_projects),
                (SELECT count(*) FROM orchestration_v2_projection_threads),
                (SELECT count(*) FROM orchestration_command_receipts)",
        [],
        |row| {
            Ok((
                row.get::<_, usize>(0)?,
                row.get::<_, usize>(1)?,
                row.get::<_, usize>(2)?,
            ))
        },
    )?;
    if counts != (1, latest.len(), seen) {
        return Err(refused());
    }
    for (id, &index) in &latest {
        verify_latest_thread(tx, scope, id, &history[index].app_thread)?;
    }
    let genesis = project.ok_or_else(refused)?;
    if verified_update.is_some() != project_update.is_some() {
        return Err(refused());
    }
    require_project_projection(tx, scope, &genesis, project_update.as_ref())?;
    Ok(VerifiedShell {
        project: VerifiedProject::Active {
            genesis,
            update: project_update,
        },
        history,
        latest,
        renames,
    })
}

fn read_json(raw: &str) -> Stored<Value> {
    if raw.len() > 8 * 1024 {
        return Err(refused());
    }
    let value: Value = serde_json::from_str(raw).map_err(|_| refused())?;
    // Canonical bytes also reject an object whose duplicate keys were
    // collapsed by parsing. Value's PartialEq<&str> only compares strings.
    let canonical = serde_json::to_string(&value).map_err(|_| refused())?;
    if canonical != raw {
        return Err(refused());
    }
    Ok(value)
}

fn require_receipt(tx: &Transaction<'_>, event: &EventRow, command_type: &str) -> Stored<()> {
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts
             WHERE command_id=?1 AND aggregate_kind=?2 AND aggregate_id=?3 AND command_type=?4
               AND accepted_at=?5 AND result_sequence=?6 AND status='accepted' AND error IS NULL)",
        params![
            event.command,
            event.kind,
            event.stream,
            command_type,
            event.stamp,
            event.sequence
        ],
        |row| row.get(0),
    )?;
    valid.then_some(()).ok_or_else(refused)
}

fn project_shell(tx: &Transaction<'_>, scope: &ShellScope<'_>, event: &EventRow) -> Stored<Value> {
    if event.event_type != "project.created"
        || event.stream != scope.project
        || event.command != scope.project_command
        || event.metadata != json!({})
        || event.payload
            != json!({
                "projectId":scope.project, "title":scope.title, "workspaceRoot":scope.workspace,
                "defaultModelSelection":null, "faviconPath":null, "projectIcon":null, "scripts":[],
                "createdAt":event.stamp, "updatedAt":event.stamp
            })
    {
        return Err(refused());
    }
    require_receipt(tx, event, "project.create")?;
    Ok(project_value(
        scope,
        scope.title,
        &event.stamp,
        &event.stamp,
        false,
    ))
}

fn project_value(
    scope: &ShellScope<'_>,
    title: &str,
    created_at: &str,
    updated_at: &str,
    custom: bool,
) -> Value {
    json!({
        "id":scope.project, "title":title, "workspaceRoot":scope.workspace,
        "hasCustomTitle":custom, "repositoryIdentity":null,
        "defaultModelSelection":null, "defaultThreadEnvMode":null,
        "autoPull":false, "faviconPath":null, "projectIcon":null, "scripts":[],
        "trackedFolders":[], "pinnedAt":null, "archivedAt":null,
        "createdAt":created_at, "updatedAt":updated_at
    })
}

fn require_project_projection(
    tx: &Transaction<'_>,
    scope: &ShellScope<'_>,
    genesis: &SequencedShellRow,
    update: Option<&SequencedShellRow>,
) -> Stored<()> {
    let current = update.unwrap_or(genesis);
    let title = current.shell["title"].as_str().ok_or_else(refused)?;
    let created_at = genesis.shell["createdAt"].as_str().ok_or_else(refused)?;
    let updated_at = current.shell["updatedAt"].as_str().ok_or_else(refused)?;
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM projection_projects
          WHERE project_id=?1 AND title=?2 AND workspace_root=?3 AND scripts_json='[]'
            AND created_at=?4 AND updated_at=?5 AND archived_at IS NULL AND deleted_at IS NULL
            AND default_model_selection_json IS NULL AND default_thread_env_mode IS NULL
            AND favicon_path IS NULL AND auto_pull=0 AND project_icon_json IS NULL
            AND pinned_at IS NULL AND has_custom_title=?6 AND tracked_folders_json='[]')",
        params![
            scope.project,
            title,
            scope.workspace,
            created_at,
            updated_at,
            i64::from(update.is_some())
        ],
        |row| row.get(0),
    )?;
    valid.then_some(()).ok_or_else(refused)
}

fn verify_thread_identity(scope: &ShellScope<'_>, event: &EventRow) -> Stored<()> {
    if !canonical_uuid(&event.stream)
        || !canonical_uuid(&event.command)
        || event.stream == scope.project
        || event.command == scope.project
        || event.stream == event.command
        || event.metadata != json!({"providerInstanceId":scope.instance})
    {
        return Err(refused());
    }
    Ok(())
}

fn verify_creation(scope: &ShellScope<'_>, event: &EventRow) -> Stored<()> {
    let title = event.payload["title"]
        .as_str()
        .filter(|title| valid_title(title))
        .ok_or_else(refused)?;
    let source = event.payload["creationSource"]
        .as_str()
        .filter(|source| matches!(*source, "web" | "mobile"))
        .ok_or_else(refused)?;
    let interaction = event.payload["interactionMode"]
        .as_str()
        .filter(|mode| matches!(*mode, "default" | "plan"))
        .ok_or_else(refused)?;
    let renamed = match event.payload.get("titleRenamed") {
        None => false,
        Some(Value::Bool(true)) => true,
        _ => return Err(refused()),
    };
    if event.payload
        != dormant_thread_payload(
            scope.owner,
            &event.stream,
            title,
            source,
            interaction,
            &event.stamp,
            renamed,
        )
    {
        return Err(refused());
    }
    Ok(())
}

fn verify_rename(prior: &Value, event: &EventRow) -> Stored<()> {
    let title = event.payload["title"]
        .as_str()
        .filter(|title| valid_title(title))
        .ok_or_else(refused)?;
    if event.payload != dormant_title_payload(prior, title, &event.stamp) {
        return Err(refused());
    }
    Ok(())
}

fn verify_latest_thread(
    tx: &Transaction<'_>,
    scope: &ShellScope<'_>,
    id: &str,
    app_thread: &Value,
) -> Stored<()> {
    let stored: String = tx.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_threads
          WHERE thread_id=?1 AND project_id=?2 AND title=?3
            AND default_provider=?4 AND provider_instance_id=?4
            AND runtime_mode='approval-required' AND interaction_mode=?5
            AND created_at=?6 AND updated_at=?7 AND active_provider_thread_id IS NULL
            AND fork_run_ids_json IS NULL AND archived_at IS NULL AND deleted_at IS NULL",
        params![
            id,
            scope.project,
            app_thread["title"].as_str().ok_or_else(refused)?,
            scope.instance,
            app_thread["interactionMode"].as_str().ok_or_else(refused)?,
            app_thread["createdAt"].as_str().ok_or_else(refused)?,
            app_thread["updatedAt"].as_str().ok_or_else(refused)?
        ],
        |row| row.get(0),
    )?;
    if &read_json(&stored)? != app_thread {
        return Err(refused());
    }
    Ok(())
}

fn thread_shell(app_thread: &Value) -> Stored<Value> {
    let mut shell = app_thread.clone();
    let Value::Object(fields) = json!({
        "latestRunId":null, "latestRunRequestedAt":null, "latestRunStartedAt":null,
        "latestRunCompletedAt":null, "latestRunStopRequested":false, "latestRunBackgroundWake":false,
        "activeRunId":null, "blockedOnThreadWait":false, "activityRunStatus":null,
        "activityRunStartedAt":null, "status":"idle", "pendingRuntimeRequest":null,
        "pendingGuestMessageCount":0, "latestVisibleMessage":null, "latestUserMessageAt":null,
        "latestUserAuthoredMessageAt":null, "hasActionableProposedPlan":false,
        "pendingBackgroundTasks":[], "providerInstanceHistory":[], "goal":null,
        "itemCount":0, "visibleItemCount":0, "unsettledAt":null, "pinnedAt":null,
        "autoSettleDisabledAt":null, "pinOrderKey":null, "opens":null,
        "titleRegeneration":null, "lastTitleRegeneration":null, "limitRecovery":null,
    }) else {
        return Err(refused());
    };
    let shell_fields = shell.as_object_mut().ok_or_else(refused)?;
    shell_fields.remove("titleRenamed"); // AppThread state, not part of ThreadShell.
    shell_fields.extend(fields);
    Ok(shell)
}

pub(super) fn require_pristine_surfaces(tx: &Transaction<'_>) -> Stored<()> {
    // A dormant-only owner may never hide archived/legacy rows, provider
    // identities, active work, or pruned/hinted replay state.
    const EMPTY: &[&str] = &[
        "projection_threads",
        "projection_thread_messages",
        "projection_thread_sessions",
        "projection_thread_pull_requests",
        "provider_session_runtime",
        "orchestration_v2_events",
        "orchestration_v2_command_receipts",
        "orchestration_v2_projection_metadata",
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_nodes",
        "orchestration_v2_projection_provider_sessions",
        "orchestration_v2_projection_provider_session_bindings",
        "orchestration_v2_projection_provider_threads",
        "orchestration_v2_projection_provider_turns",
        "orchestration_v2_projection_runtime_requests",
        "orchestration_v2_projection_messages",
        "orchestration_v2_projection_plans",
        "orchestration_v2_projection_turn_items",
        "orchestration_v2_projection_checkpoint_scopes",
        "orchestration_v2_projection_checkpoints",
        "orchestration_v2_projection_context_handoffs",
        "orchestration_v2_projection_context_transfers",
        "orchestration_v2_projection_subagents",
        "orchestration_v2_turn_item_positions",
        "orchestration_v2_thread_launch_workflows",
        "orchestration_v2_effect_outbox",
        "orchestration_v2_projection_turn_item_counts",
        "orchestration_v2_projection_thread_item_counts",
    ];
    for table in EMPTY {
        if tx.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table})"),
            [],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(refused());
        }
    }
    Ok(())
}

pub(super) fn project_identity_digest(project: &str) -> Stored<String> {
    let source = serde_json::to_vec(&(project, Option::<()>::None)).map_err(|_| refused())?;
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(source)))
}

fn canonical_uuid(value: &str) -> bool {
    Uuid::try_parse(value).is_ok_and(|id| {
        id.get_variant() == Variant::RFC4122
            && id.get_version() == Some(Version::Random)
            && id.to_string() == value
    })
}

fn valid_title(title: &str) -> bool {
    !title.is_empty()
        && title.len() <= 160
        && title.trim() == title
        && !title.chars().any(|ch| ch.is_control() || matches!(
            ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        ))
}

fn valid_stamp(value: &str) -> bool {
    value.len() == 24
        && value
            .parse::<jiff::Timestamp>()
            .is_ok_and(|stamp| stamp.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == value)
}

fn refused() -> StoreError {
    StoreError("dormant disposable shell snapshot unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::command::ServerCommand;

    fn create(owner: &DormantShellOwner) -> (String, u64) {
        let thread = Uuid::new_v4().to_string();
        let command = ServerCommand::decode_client(&json!({
            "type":"thread.create", "commandId":Uuid::new_v4().to_string(), "threadId":thread,
            "projectId":owner.project_id(), "title":"Pinned authored scratch",
            "createdBy":"user", "creationSource":"mobile", "titleRenamed":true,
            "modelSelection":{"instanceId":owner.provider_instance(),"model":owner.model()},
            "runtimeMode":"approval-required", "interactionMode":"plan",
            "branch":null, "worktreePath":null
        }))
        .unwrap();
        let sequence = owner.dispatch_thread_create(&command).unwrap();
        (thread, sequence)
    }

    #[test]
    fn deleted_empty_project_yields_a_verified_cold_snapshot_and_removal_delta() {
        use crate::services::orch_engine::ids::CommandId;

        let owner = DormantShellOwner::new().unwrap();
        let project = owner.project_id();
        let before = read_dormant_shell(&owner).unwrap()["snapshotSequence"]
            .as_u64()
            .unwrap();
        let command = CommandId::new(Uuid::new_v4().to_string());
        let deleted = owner
            .dispatch_empty_project_delete(project, &command)
            .unwrap();

        let snapshot = read_dormant_shell(&owner).unwrap();
        assert_eq!(snapshot["snapshotSequence"], deleted.sequence);
        assert_eq!(snapshot["projects"], json!([]));
        assert_eq!(snapshot["threads"], json!([]));
        assert_eq!(snapshot["archivedThreads"], json!([]));
        assert_eq!(
            snapshot["projectIdentities"],
            "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU"
        );
        let replay = read_dormant_shell_deltas(&owner, before).unwrap();
        assert_eq!(replay.head, deleted.sequence);
        assert_eq!(
            replay.items,
            vec![json!({
                "kind":"project.removed", "sequence":deleted.sequence, "projectId":project
            })]
        );
        assert!(
            read_dormant_shell_deltas(&owner, deleted.sequence)
                .unwrap()
                .items
                .is_empty()
        );

        owner
            .with_store(|store| {
                store.connection().execute(
                    "UPDATE projection_projects SET deleted_at=created_at,updated_at=created_at,
                 has_custom_title=1 WHERE project_id=?1",
                    [project.as_str()],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(read_dormant_shell(&owner).is_err());
    }

    #[test]
    fn original_projection_uses_exact_durable_authored_thread_without_shell_fields() {
        let owner = DormantShellOwner::new().unwrap();
        let other = DormantShellOwner::new().unwrap();
        let (thread, _) = create(&owner);
        let (other_thread, _) = create(&other);
        let projected = read_dormant_event_thread_projection(&owner, &thread)
            .unwrap()
            .unwrap();
        let mut durable = owner
            .with_store(|store| {
                let stored: String = store.connection().query_row(
                "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1",
                [&thread],
                |row| row.get(0),
            )?;
                read_json(&stored)
            })
            .unwrap();
        durable.as_object_mut().unwrap().remove("snoozedAt");
        assert_eq!(projected["thread"], durable);
        assert_eq!(projected["thread"]["titleRenamed"], true);
        assert_eq!(projected["updatedAt"], durable["updatedAt"]);
        assert_eq!(projected.as_object().unwrap().len(), 18);
        for field in [
            "runs",
            "attempts",
            "nodes",
            "subagents",
            "providerSessions",
            "providerThreads",
            "providerTurns",
            "runtimeRequests",
            "messages",
            "plans",
            "turnItems",
            "checkpointScopes",
            "checkpoints",
            "contextHandoffs",
            "contextTransfers",
            "visibleTurnItems",
        ] {
            assert_eq!(projected[field], json!([]), "{field}");
        }
        assert!(
            read_dormant_event_thread_projection(&owner, &other_thread)
                .unwrap()
                .is_none()
        );
        assert!(read_dormant_event_thread_projection(&owner, owner.project_id().as_str()).is_err());
        assert!(read_dormant_event_thread_projection(&owner, &format!(" {thread}")).is_err());
    }

    #[test]
    fn original_projection_refuses_mutated_durable_payload_even_for_absent_id() {
        let owner = DormantShellOwner::new().unwrap();
        let (thread, _) = create(&owner);
        owner
            .with_store(|store| {
                store.connection().execute(
                    "UPDATE orchestration_v2_projection_threads
                 SET payload_json=json_remove(payload_json,'$.titleRenamed') WHERE thread_id=?1",
                    [&thread],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(read_dormant_event_thread_projection(&owner, &thread).is_err());
        assert!(read_dormant_event_thread_projection(&owner, &Uuid::new_v4().to_string()).is_err());
    }

    fn rename(owner: &DormantShellOwner, thread: &str, title: &str) -> (String, u64) {
        let command_id = Uuid::new_v4().to_string();
        let command = ServerCommand::decode_client(&json!({
            "type":"thread.metadata.update", "commandId":command_id, "threadId":thread,
            "title":title
        }))
        .unwrap();
        (
            command_id,
            owner.dispatch_thread_title_update(&command).unwrap(),
        )
    }

    #[test]
    fn original_title_replay_returns_historical_shells_across_real_sequence_gaps() {
        let owner = DormantShellOwner::new().unwrap();
        let project_sequence = read_dormant_shell(&owner).unwrap()["snapshotSequence"]
            .as_u64()
            .unwrap();
        let (thread, initial) = create(&owner);
        let before = read_dormant_event_thread_projection(&owner, &thread)
            .unwrap()
            .unwrap();
        owner
            .with_store(|store| {
                store.connection().execute(
                    "UPDATE sqlite_sequence SET seq=12 WHERE name='orchestration_events'",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let (first_command, first) = rename(&owner, &thread, "First title");
        let (second_command, second) = rename(&owner, &thread, "Second title");
        assert_eq!((first, second), (13, 14));

        let snapshot = read_dormant_shell(&owner).unwrap();
        assert_eq!(snapshot["snapshotSequence"], second);
        assert_eq!(snapshot["threads"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["threads"][0]["title"], "Second title");
        let after = read_dormant_event_thread_projection(&owner, &thread)
            .unwrap()
            .unwrap();
        assert_eq!(after["thread"]["title"], "Second title");
        assert_eq!(after["thread"]["titleRegeneration"], Value::Null);
        assert_eq!(after["thread"]["createdAt"], before["thread"]["createdAt"]);
        assert_eq!(after["updatedAt"], after["thread"]["updatedAt"]);

        let since_project = read_dormant_shell_deltas(&owner, project_sequence).unwrap();
        assert_eq!(since_project.items.len(), 3);
        for (item, sequence, title) in [
            (&since_project.items[0], initial, "Pinned authored scratch"),
            (&since_project.items[1], first, "First title"),
            (&since_project.items[2], second, "Second title"),
        ] {
            assert_eq!(item["sequence"], sequence);
            assert_eq!(item["thread"]["id"], thread);
            assert_eq!(item["thread"]["title"], title);
        }
        let since_first = read_dormant_shell_deltas(&owner, first).unwrap();
        assert_eq!(since_first.items.as_slice(), &since_project.items[2..]);
        assert!(read_dormant_shell_deltas(&owner, 12).is_err());
        owner
            .with_store(|store| {
                let tx = store.connection().unchecked_transaction()?;
                let verified = read_verified_dormant_shell(&tx, &owner)?;
                assert_eq!(verified.rename_count(), 2);
                assert_eq!(verified.thread_stream_version(&thread), Some(2));
                let (_, _, sequence, old) = verified.proven_command(&first_command).unwrap();
                assert_eq!(old["title"], "First title");
                assert_eq!(sequence, first);
                let (_, _, sequence, current) = verified.proven_command(&second_command).unwrap();
                assert_eq!(current["title"], "Second title");
                assert_eq!(sequence, second);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn rename_verifier_rejects_history_tampering_even_with_a_valid_latest_row() {
        for sql in [
            "UPDATE orchestration_events SET stream_version=8 WHERE sequence=?1",
            "UPDATE orchestration_events SET payload_json=json_set(payload_json,'$.creationSource','web') WHERE sequence=?1",
            "UPDATE orchestration_events SET metadata_json='{}' WHERE sequence=?1",
            "UPDATE orchestration_command_receipts SET command_type='thread.create' WHERE result_sequence=?1",
            "UPDATE orchestration_command_receipts SET result_sequence=1 WHERE result_sequence=?1",
            "UPDATE orchestration_events SET command_id=(SELECT command_id FROM orchestration_events WHERE event_type='thread.created'), correlation_id=(SELECT command_id FROM orchestration_events WHERE event_type='thread.created') WHERE sequence=?1",
        ] {
            let owner = DormantShellOwner::new().unwrap();
            let (thread, _) = create(&owner);
            let (_, first) = rename(&owner, &thread, "First title");
            rename(&owner, &thread, "Second title");
            owner
                .with_store(|store| {
                    assert_eq!(
                        store
                            .connection()
                            .execute(sql, [i64::try_from(first).unwrap()])?,
                        1,
                        "{sql}"
                    );
                    Ok(())
                })
                .unwrap();
            assert!(read_dormant_shell(&owner).is_err(), "{sql}");
            assert!(
                read_dormant_event_thread_projection(&owner, &thread).is_err(),
                "{sql}"
            );
            assert!(read_dormant_shell_deltas(&owner, 1).is_err(), "{sql}");
        }
    }

    #[test]
    fn title_history_cap_counts_transitions_not_current_rows() {
        let owner = DormantShellOwner::new().unwrap();
        let (thread, initial) = create(&owner);
        for _ in 0..MAX_DORMANT_RENAMES {
            rename(&owner, &thread, "Same visible title");
        }
        let command = ServerCommand::decode_client(&json!({
            "type":"thread.metadata.update", "commandId":Uuid::new_v4().to_string(),
            "threadId":thread, "title":"One too many"
        }))
        .unwrap();
        assert!(owner.dispatch_thread_title_update(&command).is_err());
        let after = read_dormant_shell(&owner).unwrap();
        assert_eq!(after["threads"].as_array().unwrap().len(), 1);
        assert_eq!(after["threads"][0]["title"], "Same visible title");
        assert_eq!(
            read_dormant_shell_deltas(&owner, initial)
                .unwrap()
                .items
                .len(),
            MAX_DORMANT_RENAMES
        );
    }

    #[test]
    fn digest_is_the_pinned_sha256_base64url_over_ordered_id_and_identity_pairs() {
        assert_eq!(
            project_identity_digest("8af174af-8f7f-42fa-9fe7-fd369a565b1e").unwrap(),
            "7x5xPE71W_T4NM-KN7uvZfAT40w6tFeOyfg2l3LYk60"
        );
    }

    #[test]
    fn actual_application_high_water_includes_project_and_does_not_equal_row_count() {
        let owner = DormantShellOwner::new().unwrap();
        let before = read_dormant_shell(&owner).unwrap();
        assert_eq!(before["schemaVersion"], 2);
        assert_eq!(before["snapshotSequence"], 1);
        assert_eq!(before["projects"][0]["id"], owner.project_id().as_str());
        assert_eq!(before["projects"][0]["repositoryIdentity"], Value::Null);
        assert_eq!(before["threads"], json!([]));
        // A legal AUTOINCREMENT gap distinguishes the event high-water from
        // row count and demonstrates no dependency on contiguous sequences.
        owner
            .with_store(|store| {
                store.connection().execute(
                    "UPDATE sqlite_sequence SET seq=12 WHERE name='orchestration_events'",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let (thread, sequence) = create(&owner);
        let after = read_dormant_shell(&owner).unwrap();
        assert_eq!(after["snapshotSequence"], sequence);
        assert_eq!(sequence, 13);
        assert_eq!(after["projectIdentities"], before["projectIdentities"]);
        let shell = &after["threads"][0];
        assert_eq!(shell["id"], thread);
        assert_eq!(shell["creationSource"], "mobile");
        assert_eq!(shell["interactionMode"], "plan");
        assert_eq!(shell["status"], "idle");
        assert_eq!(shell["itemCount"], 0);
        assert!(shell.get("titleRenamed").is_none());
    }

    #[test]
    fn stream_replays_only_real_scoped_event_sequences_in_order() {
        let owner = DormantShellOwner::new().unwrap();
        let http = read_dormant_shell(&owner).unwrap();
        let first_head = http["snapshotSequence"].as_u64().unwrap();
        let cold = read_dormant_shell_stream(&owner, None, false, true).unwrap();
        assert_eq!(cold.head, first_head);
        assert!(!cold.finish_after_ack);
        assert_eq!(cold.items.len(), 2);
        assert_eq!(cold.items[0]["kind"], "snapshot");
        assert!(cold.items[0]["snapshot"].get("projectIdentities").is_none());
        assert_eq!(cold.items[0]["snapshot"]["projects"], http["projects"]);
        assert_eq!(cold.items[1], json!({"kind":"synchronized"}));

        let at_head = read_dormant_shell_stream(&owner, Some(first_head), true, true).unwrap();
        assert_eq!(at_head.items, vec![json!({"kind":"synchronized"})]);
        assert!(!at_head.finish_after_ack);

        // Keep a legal sqlite sequence hole. It must not be mistaken for
        // a previously served cursor even though the range would fit.
        owner
            .with_store(|store| {
                store.connection().execute(
                    "UPDATE sqlite_sequence SET seq=12 WHERE name='orchestration_events'",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let (first, first_sequence) = create(&owner);
        let (second, second_sequence) = create(&owner);
        let replay = read_dormant_shell_stream(&owner, Some(first_head), true, true).unwrap();
        assert_eq!(replay.head, second_sequence);
        assert!(!replay.finish_after_ack);
        assert_eq!(replay.items.len(), 3);
        for (item, thread, sequence) in [
            (&replay.items[0], first, first_sequence),
            (&replay.items[1], second, second_sequence),
        ] {
            assert_eq!(item["kind"], "thread.updated");
            assert_eq!(item["location"], "active");
            assert_eq!(item["sequence"], sequence);
            assert_eq!(item["thread"]["id"], thread);
        }
        assert_eq!(replay.items[2], json!({"kind":"synchronized"}));
        let live = read_dormant_shell_deltas(&owner, first_sequence).unwrap();
        assert_eq!(live.head, second_sequence);
        assert_eq!(live.items, vec![replay.items[1].clone()]);
        assert!(
            read_dormant_shell_deltas(&owner, second_sequence)
                .unwrap()
                .items
                .is_empty()
        );

        for bad in [0, 2, second_sequence + 1] {
            let fallback = read_dormant_shell_stream(&owner, Some(bad), true, true).unwrap();
            assert_eq!(fallback.items, vec![json!({"kind":"snapshot-required"})]);
            assert!(fallback.finish_after_ack);
            assert!(read_dormant_shell_deltas(&owner, bad).is_err());
            let refresh = read_dormant_shell_stream(&owner, Some(bad), false, false).unwrap();
            assert_eq!(refresh.items.len(), 1);
            assert_eq!(refresh.items[0]["kind"], "snapshot");
            assert_eq!(
                refresh.items[0]["snapshot"]["snapshotSequence"],
                second_sequence
            );
            assert!(!refresh.finish_after_ack);
        }
    }

    #[test]
    fn known_cursor_outside_pinned_replay_gap_falls_back_without_deltas() {
        let owner = DormantShellOwner::new().unwrap();
        let cursor = read_dormant_shell(&owner).unwrap()["snapshotSequence"]
            .as_u64()
            .unwrap();
        owner
            .with_store(|store| {
                store.connection().execute(
                    "UPDATE sqlite_sequence SET seq=1001 WHERE name='orchestration_events'",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let (_, sequence) = create(&owner);
        assert!(sequence - cursor > super::super::subscribe_shell::SHELL_RESUME_MAX_GAP);
        let initial = read_dormant_shell_stream(&owner, Some(cursor), true, true).unwrap();
        assert!(initial.finish_after_ack);
        assert_eq!(initial.items, vec![json!({"kind":"snapshot-required"})]);
        assert!(read_dormant_shell_deltas(&owner, cursor).is_err());
    }

    #[test]
    fn refuses_a_project_or_thread_without_exact_event_receipt_projection_agreement() {
        let owner = DormantShellOwner::new().unwrap();
        let (thread, _) = create(&owner);
        assert!(read_dormant_shell(&owner).is_ok());
        owner
            .with_store(|store| {
                store.connection().execute(
                    "UPDATE orchestration_command_receipts SET result_sequence=1
                 WHERE aggregate_kind='thread' AND aggregate_id=?1",
                    [&thread],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(read_dormant_shell(&owner).is_err());
        assert!(read_dormant_shell_stream(&owner, Some(1), true, true).is_err());
        assert!(read_dormant_shell_deltas(&owner, 1).is_err());

        let owner = DormantShellOwner::new().unwrap();
        owner
            .with_store(|store| {
                store
                    .connection()
                    .execute("UPDATE projection_projects SET archived_at=updated_at", [])?;
                Ok(())
            })
            .unwrap();
        assert!(read_dormant_shell(&owner).is_err());
    }
}
