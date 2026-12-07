//! Private creation transaction for an exact, selected disposable catalog
//! identity. This is not a server command route and does not acquire a peer.

use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::{Uuid, Variant, Version};

use super::{
    command::ServerCommand,
    event::{DomainEvent, EventBase, EventKind, StoredEvent},
    ids::{IdAllocator, ProjectId, ProviderInstanceId, ThreadId, Timestamp},
    store::Committed,
    store_sqlite::agent_event,
};
use crate::{
    native_project_store::{SelectedActiveCatalogThread, SupervisorDisposableCatalog},
    services::orchestration::{
        db::{Store, StoreError, Stored},
        events::EventStore,
        receipts::{Aggregate, Receipt, ReceiptStore},
    },
};

const KIND: &str = "thread.create";
const EVENT: &str = "thread.created";

// Revalidation proves the actual opaque selection in this fresh owned
// catalog. Requiring an exclusive supervisor borrow prevents a concurrent
// catalog command through the same API during the local transaction. This
// does not make the two databases atomic and never adopts an outside store.
pub(crate) fn commit_selected_thread_create(
    store: &Store,
    catalog: &mut SupervisorDisposableCatalog,
    selected: &SelectedActiveCatalogThread,
    command: &ServerCommand,
    now: &Timestamp,
) -> Stored<Committed> {
    catalog.revalidate(selected).map_err(|_| refused())?;
    let project = ProjectId::new(selected.project_id());
    let thread = ThreadId::new(selected.thread_id());
    commit(
        store,
        &SelectedThreadCreation {
            project: &project,
            project_title: selected.project_title(),
            thread: &thread,
            title: selected.thread_title(),
        },
        command,
        now,
    )
    .map_err(|_| refused())
}

struct SelectedThreadCreation<'a> {
    project: &'a ProjectId,
    project_title: &'a str,
    thread: &'a ThreadId,
    title: &'a str,
}

fn commit(
    store: &Store,
    selection: &SelectedThreadCreation<'_>,
    command: &ServerCommand,
    now: &Timestamp,
) -> Stored<Committed> {
    let shape = CreateShape::checked(selection, command)?;
    let project = selection.project.as_str();
    let thread = selection.thread.as_str();
    let id = command.command_id().as_str();
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let active = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM projection_projects WHERE project_id=?1
            AND archived_at IS NULL AND deleted_at IS NULL
            AND title=?2 AND typeof(title)='text' AND octet_length(title) BETWEEN 1 AND 1024)",
        params![project, selection.project_title],
        |row| row.get::<_, bool>(0),
    )?;
    if !active || has_provider_or_work(&tx, thread)? {
        return Err(refused());
    }

    let receipts = ReceiptStore::on_connection(&tx);
    if let Some(prior) = receipts.get(id)? {
        if prior.aggregate_kind != Aggregate::Thread
            || prior.aggregate_id != thread
            || prior.command_type != KIND
            || prior.status != "accepted"
            || prior.error.is_some()
            || !canonical_stamp(&prior.accepted_at)
            || prior.result_sequence <= 0
        {
            return Err(refused());
        }
        let expected = shape.payload(selection, &prior.accepted_at).to_string();
        let verified: bool = tx.query_row(
            "SELECT EXISTS (
              SELECT 1 FROM orchestration_events e JOIN orchestration_v2_projection_threads t ON t.thread_id=e.stream_id
              WHERE e.sequence=?1 AND e.aggregate_kind='thread' AND e.application_event_version=2 AND e.stream_version=0
                AND e.event_type='thread.created' AND e.stream_id=?2 AND e.command_id=?3 AND e.correlation_id=?3
                AND e.causation_event_id IS NULL AND e.actor_kind='server' AND e.occurred_at=?4 AND e.payload_json=?5
                AND e.metadata_json=json_object('providerInstanceId',?6)
                AND t.project_id=?7 AND t.title=?8 AND t.runtime_mode='approval-required' AND t.interaction_mode='default'
                AND t.provider_instance_id=?6 AND t.default_provider=?6 AND t.created_at=?4 AND t.updated_at=?4
                AND t.payload_json=?5 AND t.active_provider_thread_id IS NULL AND t.fork_run_ids_json IS NULL
                AND t.archived_at IS NULL AND t.deleted_at IS NULL
                AND NOT EXISTS (SELECT 1 FROM orchestration_events other WHERE other.aggregate_kind='thread'
                     AND other.stream_id=?2 AND other.sequence<>?1)
            )",
            params![prior.result_sequence, thread, id, prior.accepted_at, expected, shape.instance, project, selection.title],
            |row| row.get(0),
        )?;
        if !verified {
            return Err(refused());
        }
        tx.commit()?;
        return Ok(Committed {
            committed: false,
            sequence: safe_sequence(prior.result_sequence)?,
            stored_events: Vec::new(),
        });
    }

    let occupied: bool = tx.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1
            UNION ALL SELECT 1 FROM projection_threads WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_events WHERE (aggregate_kind='thread' AND stream_id=?1) OR command_id=?2
            UNION ALL SELECT 1 FROM orchestration_command_receipts WHERE aggregate_kind='thread' AND aggregate_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_command_receipts WHERE thread_id=?1 OR command_id=?2
        )",
        params![thread, id],
        |row| row.get(0),
    )?;
    if occupied || !canonical_stamp(now.as_str()) {
        return Err(refused());
    }

    let mut base = EventBase::server(
        IdAllocator::random().next_event_id(),
        selection.thread.clone(),
        now.clone(),
    );
    base.provider_instance_id = Some(ProviderInstanceId::new(shape.instance));
    let event = DomainEvent::new(
        base,
        EventKind::parse(EVENT).ok_or_else(refused)?,
        shape.payload(selection, now.as_str()),
    );
    let payload = event.payload.to_string();
    let appended = EventStore::append_in_transaction(&tx, Some(id), &[agent_event(&event)])?;
    let [row] = appended.as_slice() else {
        return Err(refused());
    };
    let sequence = safe_sequence(row.sequence)?;
    if tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
          (thread_id,project_id,title,default_provider,provider_instance_id,runtime_mode,interaction_mode,
           active_provider_thread_id,created_at,updated_at,archived_at,deleted_at,payload_json)
          VALUES (?1,?2,?3,?4,?4,'approval-required','default',NULL,?5,?5,NULL,NULL,?6)",
        params![thread, project, selection.title, shape.instance, now.as_str(), payload],
    )? != 1
        || !receipts.insert_if_absent(&Receipt {
            command_id: id.to_owned(),
            aggregate_kind: Aggregate::Thread,
            aggregate_id: thread.to_owned(),
            command_type: KIND.into(),
            accepted_at: now.to_string(),
            result_sequence: row.sequence,
            status: "accepted".into(),
            error: None,
        })?
    {
        return Err(refused());
    }
    tx.commit()?;
    Ok(Committed {
        committed: true,
        sequence,
        stored_events: vec![StoredEvent {
            sequence,
            command_id: Some(command.command_id().clone()),
            event,
        }],
    })
}

fn has_provider_or_work(tx: &Transaction<'_>, thread: &str) -> Stored<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS (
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
            UNION ALL SELECT 1 FROM orchestration_v2_projection_plans WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoints WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_context_transfers WHERE source_thread_id=?1 OR target_thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_subagents WHERE thread_id=?1 OR child_thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1
            UNION ALL SELECT 1 FROM provider_session_runtime WHERE thread_id=?1
        )",
        [thread],
        |row| row.get(0),
    )?)
}

struct CreateShape<'a> {
    actor: &'a str,
    instance: &'a str,
    model: &'a str,
    title_renamed: bool,
}

impl<'a> CreateShape<'a> {
    fn checked(selection: &SelectedThreadCreation<'_>, command: &'a ServerCommand) -> Stored<Self> {
        let body = command.body();
        let field = |name| body.get(name).and_then(Value::as_str);
        let title_renamed = match body.get("titleRenamed") {
            None => false,
            Some(Value::Bool(true)) => true,
            _ => return Err(refused()),
        };
        const REQUIRED: &[&str] = &[
            "commandId",
            "threadId",
            "projectId",
            "title",
            "createdBy",
            "creationSource",
            "modelSelection",
            "runtimeMode",
            "interactionMode",
            "branch",
            "worktreePath",
        ];
        if command.type_tag() != KIND
            || !canonical_uuid(command.command_id().as_str())
            || !canonical_uuid(selection.project.as_str())
            || !canonical_uuid(selection.thread.as_str())
            || command.thread_id() != selection.thread
            || field("projectId") != Some(selection.project.as_str())
            || field("title") != Some(selection.title)
            || !plain_label(selection.title, 1024)
            || field("creationSource") != Some("server")
            || field("runtimeMode") != Some("approval-required")
            || field("interactionMode") != Some("default")
            || body.get("branch") != Some(&Value::Null)
            || body.get("worktreePath") != Some(&Value::Null)
            || body.len() != REQUIRED.len() + usize::from(title_renamed)
            || REQUIRED.iter().any(|key| !body.contains_key(*key))
        {
            return Err(refused());
        }
        let actor = field("createdBy")
            .filter(|actor| matches!(*actor, "system" | "user"))
            .ok_or_else(refused)?;
        let chosen = body
            .get("modelSelection")
            .and_then(Value::as_object)
            .ok_or_else(refused)?;
        let instance = chosen
            .get("instanceId")
            .and_then(Value::as_str)
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 64
                    && value.as_bytes()[0].is_ascii_alphabetic()
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
            .ok_or_else(refused)?;
        let model = chosen
            .get("model")
            .and_then(Value::as_str)
            .filter(|value| plain_label(value, 256))
            .ok_or_else(refused)?;
        if chosen.len() != 2 {
            return Err(refused());
        }
        Ok(Self {
            actor,
            instance,
            model,
            title_renamed,
        })
    }

    fn payload(&self, selection: &SelectedThreadCreation<'_>, now: &str) -> Value {
        let mut payload = json!({
            "createdBy": self.actor, "creationSource": "server",
            "id": selection.thread.as_str(), "projectId": selection.project.as_str(),
            "title": selection.title, "providerInstanceId": self.instance,
            "modelSelection": {"instanceId": self.instance, "model": self.model},
            "runtimeMode": "approval-required", "interactionMode": "default",
            "branch": null, "worktreePath": null, "activeProviderThreadId": null,
            "pullRequests": [],
            "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": selection.thread.as_str()},
            "forkedFrom": null, "createdAt": now, "updatedAt": now,
            "archivedAt": null, "settledOverride": null, "settledAt": null,
            "snoozedUntil": null, "snoozedAt": null, "lastVisitedAt": null, "deletedAt": null,
        });
        if self.title_renamed {
            payload["titleRenamed"] = json!(true);
        }
        payload
    }
}

fn safe_sequence(value: i64) -> Stored<u64> {
    u64::try_from(value)
        .ok()
        .filter(|value| (1..=9_007_199_254_740_991).contains(value))
        .ok_or_else(refused)
}

fn canonical_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| {
        id.get_variant() == Variant::RFC4122
            && id.get_version() == Some(Version::Random)
            && id.to_string() == value
    })
}

fn canonical_stamp(value: &str) -> bool {
    value.len() == 24
        && value
            .parse::<jiff::Timestamp>()
            .is_ok_and(|stamp| stamp.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == value)
}

fn plain_label(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.trim() == value
        && !value.chars().any(|ch| ch.is_control() || matches!(
            ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        ))
}

fn refused() -> StoreError {
    StoreError("selected disposable thread creation refused".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::native_project_store::Command;

    const PROJECT: &str = "Selected disposable project";
    const TITLE: &str = "Same title, exact selected identity";
    const AT: &str = "2026-12-07T23:10:00.000Z";
    const LATER: &str = "2026-12-07T23:11:00.000Z";

    struct Fixture {
        catalog: SupervisorDisposableCatalog,
        selected: SelectedActiveCatalogThread,
        project: String,
        thread: String,
        sibling: String,
        command: String,
        root: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let id = || Uuid::new_v4().to_string();
            let project = id();
            let thread = id();
            let sibling = id();
            let command = id();
            let root = tempfile::tempdir().unwrap();
            let catalog = SupervisorDisposableCatalog::new().unwrap();
            catalog
                .apply(Command::ProjectCreate {
                    command_id: id(),
                    project_id: project.clone(),
                    title: PROJECT.into(),
                })
                .unwrap();
            for chosen in [&thread, &sibling] {
                catalog
                    .apply(Command::ThreadCreate {
                        command_id: id(),
                        project_id: project.clone(),
                        thread_id: chosen.clone(),
                        title: TITLE.into(),
                    })
                    .unwrap();
            }
            let selected = catalog.select(&project, &thread).unwrap();
            assert_ne!(selected.thread_id(), sibling);
            let store = Store::open(root.path()).unwrap();
            // An existing orchestration project is a precondition. The
            // selected-thread operation must not create or guess it itself;
            // only this isolated test establishes the exact existing row.
            store
                .connection()
                .execute(
                    "INSERT INTO projection_projects
                 (project_id,title,workspace_root,scripts_json,created_at,updated_at)
                 VALUES (?1,?2,?3,'[]',?4,?4)",
                    params![project, PROJECT, root.path().to_str().unwrap(), AT],
                )
                .unwrap();
            assert_counts(&store, (0, 0, 0));
            Self {
                catalog,
                selected,
                project,
                thread,
                sibling,
                command,
                root,
            }
        }

        fn payload(&self) -> Value {
            json!({
                "type":"thread.create", "commandId":self.command, "threadId":self.thread,
                "projectId":self.project, "title":TITLE, "createdBy":"user", "creationSource":"server",
                "modelSelection":{"instanceId":"acp-fixture","model":"selected-proof-only"},
                "runtimeMode":"approval-required", "interactionMode":"default",
                "branch":null, "worktreePath":null,
            })
        }

        fn apply(&mut self, store: &Store, payload: &Value, at: &str) -> Stored<Committed> {
            let command = ServerCommand::decode_client(payload).unwrap();
            commit_selected_thread_create(
                store,
                &mut self.catalog,
                &self.selected,
                &command,
                &Timestamp::new(at),
            )
        }
    }

    fn assert_counts(store: &Store, expected: (i64, i64, i64)) {
        assert_eq!(
            store
                .connection()
                .query_row(
                    "SELECT
                   (SELECT count(*) FROM orchestration_events),
                   (SELECT count(*) FROM orchestration_command_receipts),
                   (SELECT count(*) FROM orchestration_v2_projection_threads)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap(),
            expected,
        );
    }

    #[test]
    fn selected_thread_creation_commits_exact_event_receipt_and_projection_then_replays() {
        let mut fixture = Fixture::new();
        let store = Store::open(fixture.root.path()).unwrap();
        let payload = fixture.payload();
        let committed = fixture.apply(&store, &payload, AT).unwrap();
        assert!(committed.committed);
        let [entry] = &committed.stored_events[..] else {
            panic!("exact create event");
        };
        assert_eq!(entry.event.kind.as_str(), EVENT);
        assert_eq!(entry.event.payload["id"], fixture.thread);
        assert_eq!(entry.event.payload["projectId"], fixture.project);
        assert_eq!(entry.event.payload["title"], TITLE);
        assert_eq!(
            entry.event.payload["lineage"]["rootThreadId"],
            fixture.thread
        );
        assert!(entry.event.payload.get("historyOrigin").is_none());
        assert_eq!(entry.event.payload["activeProviderThreadId"], Value::Null);
        assert_counts(&store, (1, 1, 1));
        assert!(
            !has_provider_or_work(
                &store.connection().unchecked_transaction().unwrap(),
                &fixture.thread
            )
            .unwrap()
        );
        drop(store);
        let store = Store::open(fixture.root.path()).unwrap();
        let replay = fixture.apply(&store, &payload, LATER).unwrap();
        assert!(!replay.committed && replay.stored_events.is_empty());
        assert_eq!(replay.sequence, committed.sequence);

        let mut conflict = payload.clone();
        conflict["modelSelection"]["model"] = json!("different-model");
        assert!(fixture.apply(&store, &conflict, LATER).is_err());
        let mut different_command = payload.clone();
        different_command["commandId"] = json!(Uuid::new_v4().to_string());
        assert!(fixture.apply(&store, &different_command, LATER).is_err());
        let mut sibling = payload.clone();
        sibling["threadId"] = json!(fixture.sibling);
        assert!(fixture.apply(&store, &sibling, LATER).is_err());
        assert_counts(&store, (1, 1, 1));
    }

    #[test]
    fn stale_catalog_selection_and_projection_failure_do_not_commit_anything() {
        let mut fixture = Fixture::new();
        let store = Store::open(fixture.root.path()).unwrap();
        let payload = fixture.payload();
        store.connection().execute_batch(
            "CREATE TRIGGER reject_scoped_create BEFORE INSERT ON orchestration_v2_projection_threads
             BEGIN SELECT RAISE(ABORT, 'reject exact test projection'); END;"
        ).unwrap();
        assert!(fixture.apply(&store, &payload, AT).is_err());
        assert_counts(&store, (0, 0, 0));
        store
            .connection()
            .execute_batch("DROP TRIGGER reject_scoped_create")
            .unwrap();

        fixture
            .catalog
            .apply(Command::ThreadArchive {
                command_id: Uuid::new_v4().to_string(),
                thread_id: fixture.thread.clone(),
            })
            .unwrap();
        fixture
            .catalog
            .apply(Command::ThreadUnarchive {
                command_id: Uuid::new_v4().to_string(),
                thread_id: fixture.thread.clone(),
            })
            .unwrap();
        assert!(fixture.apply(&store, &payload, LATER).is_err());
        assert_counts(&store, (0, 0, 0));

        fixture.selected = fixture
            .catalog
            .select(&fixture.project, &fixture.thread)
            .unwrap();
        store
            .connection()
            .execute(
                "UPDATE projection_projects SET title='Wrong existing title' WHERE project_id=?1",
                [&fixture.project],
            )
            .unwrap();
        assert!(fixture.apply(&store, &payload, LATER).is_err());
        assert_counts(&store, (0, 0, 0));
    }
}
