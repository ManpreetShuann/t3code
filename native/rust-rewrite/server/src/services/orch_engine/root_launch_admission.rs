//! First-message root admission in the opt-in disposable owner. No provider
//! is opened and no effect is enqueued while this transaction is in flight.

use super::{
    super::{
        ids::{MessageId, RunId},
        ordinary_text_dispatch::MAX_ORDINARY_TEXT_BYTES,
    },
    *,
};
use crate::services::orchestration::events::AgentEvent;
#[path = "root_launch_transfer.rs"]
pub(in crate::services::orch_engine) mod root_launch_transfer;
pub(crate) use root_launch_transfer::ReleasedRootLaunchWireIdentity;

const KINDS: [&str; 8] = [
    "thread.created",
    "provider-thread.updated",
    "run.created",
    "run-attempt.created",
    "node.updated",
    "message.updated",
    "turn-item.updated",
    "turn-item.updated",
];
const PREPARING: &str = "Preparing workspace";
const FIRST_USER_ORDINAL: i64 = 1_000_001;
const PREPARATION_ORDINAL: i64 = 1_000_002;
const MAX_FACT_BYTES: usize = 65_536;

/// The future trusted launch owner supplies pre-offered command/thread IDs.
/// The client cannot choose the project, provider, worktree or runtime mode.
pub(in crate::services::orch_engine) struct RootLaunchAdmission {
    pub sequence: u64,
    pub resumed: bool,
    pub run: RunId,
    pub provider_session_id: String,
    pub projection: Value,
}

impl RootLaunchAdmission {
    /// This is a verified reply to the admitted root launch, not a provider result.
    pub(in crate::services::orch_engine) fn into_original_reply(self) -> Value {
        json!({
            "threadId": self.projection["thread"]["id"],
            "projection": self.projection,
            "resumed": self.resumed,
            "sequence": self.sequence,
        })
    }
}

impl DormantShellOwner {
    pub(in crate::services::orch_engine) fn admit_private_root_launch(
        &self,
        offered_thread: &ThreadId,
        offered_launch: &CommandId,
        create: &ServerCommand,
        message: &MessageId,
        text: &str,
    ) -> Stored<RootLaunchAdmission> {
        let checked = Create::checked(self, create)?;
        let trim = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if create.thread_id() != offered_thread
            || create.command_id() != offered_launch
            || !canonical_uuid(message.as_str())
            || [
                offered_thread.as_str(),
                offered_launch.as_str(),
                self.project.as_str(),
            ]
            .contains(&message.as_str())
            || text.len() > MAX_ORDINARY_TEXT_BYTES
            || trim.is_empty()
            || trim.starts_with('/')
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(refused());
        }

        let store = self.store.lock().map_err(|_| refused())?;
        let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
        if !self.project_is_active(&tx)? {
            return Err(refused());
        }
        let receipts = ReceiptStore::on_connection(&tx);
        if let Some(receipt) = receipts.get(offered_launch.as_str())? {
            let admitted = prove_replay(&tx, self, create, &checked, message, text, &receipt)?;
            tx.commit()?;
            return Ok(admitted);
        }

        // This disposable owner offers exactly one fresh launch. A plain
        // Create receipt or a previously occupied aggregate cannot be reused.
        let shell = read_verified_dormant_shell(&tx, self)?;
        let occupied: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
               UNION ALL SELECT 1 FROM projection_threads
               UNION ALL SELECT 1 FROM orchestration_events
                 WHERE aggregate_kind='thread' OR command_id=?1
               UNION ALL SELECT 1 FROM orchestration_command_receipts
                 WHERE aggregate_kind='thread'
               UNION ALL SELECT 1 FROM orchestration_v2_command_receipts
               UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox
               UNION ALL SELECT 1 FROM sqlite_schema WHERE name='bound_acp_retention')",
            [offered_launch.as_str()],
            |row| row.get(0),
        )?;
        if occupied || shell.rename_count() != 0 {
            return Err(refused());
        }
        let now = timestamp();
        let session = format!(
            "{}:{}",
            session_prefix(self, offered_thread),
            Uuid::new_v4()
        );
        let plan = Plan::new(self, create, &checked, message, text, &session, &now);
        let saved =
            EventStore::append_in_transaction(&tx, Some(offered_launch.as_str()), &plan.events)?;
        let [_, _, _, _, _, _, _, terminal] = saved.as_slice() else {
            return Err(refused());
        };
        let sequence = safe_sequence(terminal.sequence)?;
        plan.project(&tx, self, &checked, message, &session)?;
        if !receipts.insert_if_absent(&accepted(
            offered_launch,
            Aggregate::Thread,
            offered_thread.as_str(),
            "thread.create",
            now,
            terminal.sequence,
        ))? {
            return Err(refused());
        }
        let projection = plan.read_projection(&tx, self, terminal.sequence)?;
        tx.commit()?;
        Ok(RootLaunchAdmission {
            sequence,
            resumed: false,
            run: RunId::new(plan.run),
            provider_session_id: session,
            projection,
        })
    }
}

struct Plan {
    run: String,
    root: String,
    attempt: String,
    provider_thread: String,
    events: [AgentEvent; 8],
}

fn session_prefix(owner: &DormantShellOwner, thread: &ThreadId) -> String {
    format!(
        "provider-session:provider-instance:{}:thread:{}",
        part(owner.instance.as_str()),
        part(thread.as_str())
    )
}

impl Plan {
    fn new(
        owner: &DormantShellOwner,
        command: &ServerCommand,
        checked: &Create<'_>,
        message: &MessageId,
        text: &str,
        session: &str,
        now: &str,
    ) -> Self {
        let thread = command.thread_id().as_str();
        let instance = owner.instance.as_str();
        let run = format!("run:thread:{}:ordinal:1", part(thread));
        let attempt = format!("run-attempt:run:{}:attempt:1", part(&run));
        let root = format!("node:run:{}:root", part(&run));
        let provider_thread = format!(
            "provider-thread:provider:acp:native-thread:{}",
            part(&format!("pending:{run}"))
        );
        let user_item = format!("turn-item:message:{}", part(message.as_str()));
        let preparing = format!(
            "turn-item:provider:acp:native-item:{}",
            part(&format!("workspace-preparation:{run}"))
        );
        let payloads = [
            checked.payload(owner, command, now),
            json!({"id":provider_thread,"driver":"acp","providerInstanceId":instance,
                "providerSessionId":session,"appThreadId":thread,"ownerNodeId":null,
                "nativeThreadRef":null,"nativeConversationHeadRef":null,"status":"not_loaded",
                "firstRunOrdinal":1,"lastRunOrdinal":1,"handoffIds":[],"forkedFrom":null,
                "createdAt":now,"updatedAt":now}),
            json!({"id":run,"threadId":thread,"ordinal":1,"providerInstanceId":instance,
                "modelSelection":{"instanceId":instance,"model":MODEL},
                "providerThreadId":provider_thread,"userMessageId":message,"rootNodeId":root,
                "activeAttemptId":attempt,"status":"preparing","queuePosition":null,
                "requestedAt":now,"startedAt":null,"completedAt":null,"checkpointId":null,
                "contextHandoffId":null,"workspacePreparation":{"type":"root"}}),
            json!({"id":attempt,"runId":run,"attemptOrdinal":1,"rootNodeId":root,
                "providerInstanceId":instance,"providerThreadId":provider_thread,"providerTurnId":null,
                "reason":"initial","status":"pending","startedAt":null,"completedAt":null}),
            json!({"id":root,"threadId":thread,"runId":run,"parentNodeId":null,"rootNodeId":root,
                "kind":"root_turn","status":"pending","countsForRun":true,
                "providerThreadId":provider_thread,"providerTurnId":null,"nativeItemRef":null,
                "runtimeRequestId":null,"checkpointScopeId":null,"startedAt":null,"completedAt":null}),
            json!({"id":message,"threadId":thread,"runId":run,"nodeId":root,"role":"user",
                "text":text,"attachments":[],"streaming":false,"createdBy":"user",
                "creationSource":checked.source,"createdAt":now,"updatedAt":now}),
            json!({"id":user_item,"threadId":thread,"runId":run,"nodeId":root,
                "providerThreadId":provider_thread,"providerTurnId":null,"nativeItemRef":null,
                "parentItemId":null,"ordinal":FIRST_USER_ORDINAL,"status":"completed","title":null,
                "startedAt":now,"completedAt":now,"updatedAt":now,"type":"user_message",
                "messageId":message,"inputIntent":"turn_start","text":text,"attachments":[],
                "createdBy":"user","creationSource":checked.source}),
            json!({"id":preparing,"threadId":thread,"runId":run,"nodeId":root,
                "providerThreadId":provider_thread,"providerTurnId":null,"nativeItemRef":null,
                "parentItemId":null,"ordinal":PREPARATION_ORDINAL,"status":"running","title":PREPARING,
                "startedAt":now,"completedAt":null,"updatedAt":now,
                "type":"command_execution","input":PREPARING}),
        ];
        let mut ids = IdAllocator::random();
        let mut index = 0;
        let events = payloads.map(|payload| {
            let i = index;
            index += 1;
            AgentEvent {
                id: ids.next_event_id().as_str().to_owned(),
                thread_id: thread.to_owned(),
                event_type: KINDS[i].to_owned(),
                occurred_at: now.to_owned(),
                payload,
                run_id: (i >= 2).then(|| run.clone()),
                node_id: (i >= 2).then(|| root.clone()),
                driver: (i == 1).then(|| "acp".into()),
                provider_instance_id: Some(instance.to_owned()),
                raw_event_id: None,
            }
        });
        Self {
            run,
            root,
            attempt,
            provider_thread,
            events,
        }
    }

    fn project(
        &self,
        tx: &Transaction<'_>,
        owner: &DormantShellOwner,
        checked: &Create<'_>,
        message: &MessageId,
        session: &str,
    ) -> Stored<()> {
        let thread = self.events[0].thread_id.as_str();
        let now = self.events[0].occurred_at.as_str();
        let instance = owner.instance.as_str();
        let payload = |i: usize| self.events[i].payload.to_string();
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads
             (thread_id,project_id,title,default_provider,provider_instance_id,runtime_mode,
              interaction_mode,created_at,updated_at,payload_json)
             VALUES (?1,?2,?3,?4,?4,'approval-required',?5,?6,?6,?7)",
            params![
                thread,
                owner.project.as_str(),
                checked.title,
                instance,
                checked.interaction,
                now,
                payload(0)
            ],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_provider_threads
             (provider_thread_id,thread_id,provider,driver,provider_instance_id,provider_session_id,
              status,first_run_ordinal,last_run_ordinal,updated_at,payload_json)
             VALUES (?1,?2,?3,'acp',?3,?4,'not_loaded',1,1,?5,?6)",
            params![
                self.provider_thread,
                thread,
                instance,
                session,
                now,
                payload(1)
            ],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_runs
             (run_id,thread_id,ordinal,provider,provider_instance_id,provider_thread_id,status,requested_at,payload_json)
             VALUES (?1,?2,1,?3,?3,?4,'preparing',?5,?6)",
            params![self.run, thread, instance, self.provider_thread, now, payload(2)],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_run_attempts
             (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_instance_id,
              provider_thread_id,status,payload_json)
             VALUES (?1,?2,?3,1,?4,?5,?5,?6,'pending',?7)",
            params![self.attempt, thread, self.run, self.root, instance, self.provider_thread, payload(3)],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_nodes
             (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,payload_json)
             VALUES (?1,?2,?3,?1,'root_turn','pending',?4,?5)",
            params![
                self.root,
                thread,
                self.run,
                self.provider_thread,
                payload(4)
            ],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id,thread_id,run_id,node_id,role,streaming,created_at,updated_at,payload_json)
             VALUES (?1,?2,?3,?4,'user',0,?5,?5,?6)",
            params![
                message.as_str(),
                thread,
                self.run,
                self.root,
                now,
                payload(5)
            ],
        )?;
        for item in [&self.events[6].payload, &self.events[7].payload] {
            tx.execute(
                "INSERT INTO orchestration_v2_projection_turn_items
                 (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![item["id"].as_str(), thread, self.run, self.root, self.provider_thread,
                        item["ordinal"].as_i64(), item["type"].as_str(), item["status"].as_str(),
                        now, item.to_string()],
            )?;
            tx.execute(
                "INSERT INTO orchestration_v2_turn_item_positions (thread_id,turn_item_id,ordinal)
                 VALUES (?1,?2,?3)",
                params![thread, item["id"].as_str(), item["ordinal"].as_i64()],
            )?;
        }
        Ok(())
    }

    /// A deliberately small, closed-world reader for the private, still-preparing
    /// phase. Read persisted rows and compare them with the accepted event facts;
    /// never return those in-memory event candidates in place of stored projections.
    fn read_projection(
        &self,
        tx: &Transaction<'_>,
        owner: &DormantShellOwner,
        terminal_sequence: i64,
    ) -> Stored<Value> {
        let thread = &self.events[0].thread_id;
        let id = |i: usize| self.events[i].payload["id"].as_str().ok_or_else(refused);
        let now = self.events[0].occurred_at.as_str();
        let instance = owner.instance.as_str();
        let extra: bool = tx.query_row(
            "SELECT EXISTS(
              SELECT 1 FROM orchestration_events WHERE aggregate_kind='thread'
                AND (stream_id!=?1 OR sequence>?2)
              UNION ALL SELECT 1 FROM orchestration_v2_projection_subagents
              UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_sessions
              UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
              UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_turns
              UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests
              UNION ALL SELECT 1 FROM orchestration_v2_projection_plans
              UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes
              UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoints
              UNION ALL SELECT 1 FROM orchestration_v2_projection_context_handoffs
              UNION ALL SELECT 1 FROM orchestration_v2_projection_context_transfers
              UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox
              UNION ALL SELECT 1 FROM orchestration_v2_turn_item_positions WHERE
                 thread_id!=?1 OR NOT (
                    (turn_item_id=?3 AND ordinal=?4) OR (turn_item_id=?5 AND ordinal=?6)
                 )
             )",
            params![
                thread,
                terminal_sequence,
                id(6)?,
                FIRST_USER_ORDINAL,
                id(7)?,
                PREPARATION_ORDINAL
            ],
            |row| row.get(0),
        )?;
        if extra {
            return Err(refused());
        }

        // The row counts enforce the one owned launch boundary even if an
        // extraneous row doesn't match the expected foreign-key columns.
        for (table, count) in [
            ("threads", 1),
            ("provider_threads", 1),
            ("runs", 1),
            ("run_attempts", 1),
            ("nodes", 1),
            ("messages", 1),
            ("turn_items", 2),
        ] {
            let actual: i64 = tx.query_row(
                &format!("SELECT count(*) FROM orchestration_v2_projection_{table}"),
                [],
                |row| row.get(0),
            )?;
            if actual != count {
                return Err(refused());
            }
        }

        let app = self.read_fact(
            tx,
            0,
            "FROM orchestration_v2_projection_threads WHERE thread_id=?2 AND project_id=?3
              AND title=?4 AND provider_instance_id=?5 AND default_provider=?5
              AND runtime_mode='approval-required' AND interaction_mode=?6
              AND active_provider_thread_id IS NULL AND archived_at IS NULL AND deleted_at IS NULL
              AND fork_run_ids_json IS NULL AND created_at=?7 AND updated_at=?7",
            params![
                MAX_FACT_BYTES,
                thread,
                owner.project.as_str(),
                self.events[0].payload["title"].as_str(),
                instance,
                self.events[0].payload["interactionMode"].as_str(),
                now
            ],
        )?;
        let peer = self.read_fact(
            tx,
            1,
            "FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?2
              AND thread_id=?3 AND provider=?4 AND provider_instance_id=?4 AND driver='acp'
              AND provider_session_id=?5 AND status='not_loaded'
              AND first_run_ordinal=1 AND last_run_ordinal=1 AND updated_at=?6",
            params![
                MAX_FACT_BYTES,
                id(1)?,
                thread,
                instance,
                self.events[1].payload["providerSessionId"].as_str(),
                now
            ],
        )?;
        let run = self.read_fact(
            tx,
            2,
            "FROM orchestration_v2_projection_runs WHERE run_id=?2 AND thread_id=?3
              AND provider=?4 AND provider_instance_id=?4 AND provider_thread_id=?5
              AND ordinal=1 AND status='preparing' AND completed_at IS NULL AND requested_at=?6",
            params![MAX_FACT_BYTES, id(2)?, thread, instance, id(1)?, now],
        )?;
        let attempt = self.read_fact(tx, 3,
            "FROM orchestration_v2_projection_run_attempts WHERE attempt_id=?2 AND thread_id=?3
              AND run_id=?4 AND root_node_id=?5 AND provider=?6 AND provider_instance_id=?6
              AND provider_thread_id=?7 AND provider_turn_id IS NULL AND attempt_ordinal=1 AND status='pending'",
            params![MAX_FACT_BYTES, id(3)?, thread, id(2)?, id(4)?, instance, id(1)?])?;
        let node = self.read_fact(tx, 4,
            "FROM orchestration_v2_projection_nodes WHERE node_id=?2 AND thread_id=?3
              AND run_id=?4 AND root_node_id=?2 AND provider_thread_id=?5 AND parent_node_id IS NULL
              AND provider_turn_id IS NULL AND runtime_request_id IS NULL AND checkpoint_scope_id IS NULL
              AND started_at IS NULL AND completed_at IS NULL AND kind='root_turn' AND status='pending'",
            params![MAX_FACT_BYTES, id(4)?, thread, id(2)?, id(1)?])?;
        let message = self.read_fact(tx, 5,
            "FROM orchestration_v2_projection_messages WHERE message_id=?2 AND thread_id=?3
              AND run_id=?4 AND node_id=?5 AND role='user' AND streaming=0 AND created_at=?6 AND updated_at=?6",
            params![MAX_FACT_BYTES, id(5)?, thread, id(2)?, id(4)?, now])?;
        let read_item = |i: usize, ordinal: i64, tag: &str, status: &str| {
            self.read_fact(
                tx,
                i,
                "FROM orchestration_v2_projection_turn_items i
                 JOIN orchestration_v2_turn_item_positions p USING(thread_id,turn_item_id,ordinal)
                 WHERE i.turn_item_id=?2 AND i.thread_id=?3 AND i.run_id=?4 AND i.node_id=?5
                   AND i.provider_thread_id=?6 AND i.ordinal=?7 AND i.type=?8 AND i.status=?9
                   AND i.updated_at=?10 AND i.provider_turn_id IS NULL AND i.parent_item_id IS NULL
                   AND i.inline_work_output=0",
                params![
                    MAX_FACT_BYTES,
                    id(i)?,
                    thread,
                    id(2)?,
                    id(4)?,
                    id(1)?,
                    ordinal,
                    tag,
                    status,
                    now
                ],
            )
        };
        let user = read_item(6, FIRST_USER_ORDINAL, "user_message", "completed")?;
        let preparation = read_item(7, PREPARATION_ORDINAL, "command_execution", "running")?;
        let projection = json!({
            "thread": app, "updatedAt": now,
            "runs": [run], "attempts": [attempt], "nodes": [node], "providerThreads": [peer],
            "messages": [message], "turnItems": [&user, &preparation],
            "visibleTurnItems": [
                {"position":0,"visibility":"local","sourceThreadId":thread,"sourceItemId":id(6)?,"item":user},
                {"position":1,"visibility":"local","sourceThreadId":thread,"sourceItemId":id(7)?,"item":preparation},
            ],
            "subagents": [], "providerSessions": [], "providerTurns": [], "runtimeRequests": [],
            "plans": [], "checkpointScopes": [], "checkpoints": [], "contextHandoffs": [],
            "contextTransfers": [],
        });
        Ok(projection)
    }

    fn read_fact(
        &self,
        tx: &Transaction<'_>,
        i: usize,
        predicate: &str,
        args: impl rusqlite::Params,
    ) -> Stored<Value> {
        let sql = format!(
            "SELECT CASE WHEN octet_length(payload_json) BETWEEN 1 AND ?1
                         THEN payload_json ELSE '' END {predicate}"
        );
        let row: String = tx.query_row(&sql, args, |row| row.get(0))?;
        let payload: Value = serde_json::from_str(&row).map_err(|_| refused())?;
        if payload != self.events[i].payload {
            return Err(refused());
        }
        Ok(payload)
    }
}

fn prove_replay(
    tx: &Transaction<'_>,
    owner: &DormantShellOwner,
    create: &ServerCommand,
    checked: &Create<'_>,
    message: &MessageId,
    text: &str,
    receipt: &Receipt,
) -> Stored<RootLaunchAdmission> {
    if receipt.command_id != create.command_id().as_str()
        || receipt.aggregate_kind != Aggregate::Thread
        || receipt.aggregate_id != create.thread_id().as_str()
        || receipt.command_type != "thread.create"
        || receipt.status != "accepted"
        || receipt.error.is_some()
        || !canonical_stamp(&receipt.accepted_at)
    {
        return Err(refused());
    }
    let mut stmt = tx.prepare(
        "SELECT sequence,stream_version,event_type,occurred_at,
          CASE WHEN length(CAST(payload_json AS BLOB)) <= 65536 THEN payload_json ELSE '' END,
          CASE WHEN length(CAST(metadata_json AS BLOB)) <= 4096 THEN metadata_json ELSE '' END
         FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?1
          AND command_id=?2 AND correlation_id=?2 AND actor_kind='server'
          AND causation_event_id IS NULL AND application_event_version=2 ORDER BY sequence LIMIT 9",
    )?;
    let rows = stmt
        .query_map(
            params![create.thread_id().as_str(), create.command_id().as_str()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.len() != KINDS.len() || rows[7].0 != receipt.result_sequence {
        return Err(refused());
    }
    let original: Value = serde_json::from_str(&rows[1].4).map_err(|_| refused())?;
    let session = original["providerSessionId"].as_str().ok_or_else(refused)?;
    let prefix = session_prefix(owner, create.thread_id());
    if !session
        .strip_prefix(&prefix)
        .and_then(|rest| rest.strip_prefix(':'))
        .is_some_and(canonical_uuid)
    {
        return Err(refused());
    }
    let plan = Plan::new(
        owner,
        create,
        checked,
        message,
        text,
        session,
        &receipt.accepted_at,
    );
    for (i, (row, event)) in rows.iter().zip(&plan.events).enumerate() {
        let payload = serde_json::from_str::<Value>(&row.4).map_err(|_| refused())?;
        let metadata = serde_json::from_str::<Value>(&row.5).map_err(|_| refused())?;
        safe_sequence(row.0)?;
        if row.1 != i as i64
            || row.2 != event.event_type
            || row.3 != event.occurred_at
            || payload != event.payload
            || metadata.get("runId").and_then(Value::as_str) != event.run_id.as_deref()
            || metadata.get("nodeId").and_then(Value::as_str) != event.node_id.as_deref()
            || metadata.get("driver").and_then(Value::as_str) != event.driver.as_deref()
            || metadata.get("providerInstanceId").and_then(Value::as_str)
                != Some(owner.instance.as_str())
            || metadata.get("rawEventId").is_some()
            || (i > 0 && rows[i - 1].0 >= row.0)
        {
            return Err(refused());
        }
    }
    let projection = plan.read_projection(tx, owner, receipt.result_sequence)?;
    Ok(RootLaunchAdmission {
        sequence: safe_sequence(receipt.result_sequence)?,
        resumed: true,
        run: RunId::new(plan.run),
        provider_session_id: session.to_owned(),
        projection,
    })
}

// Pinned joinId percent-encodes each component with encodeURIComponent.
fn part(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[(b >> 4) as usize]));
            out.push(char::from(HEX[(b & 15) as usize]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(owner: &DormantShellOwner, thread: &ThreadId, cmd: &CommandId) -> ServerCommand {
        ServerCommand::decode_client(&json!({
            "type":"thread.create","commandId":cmd,"threadId":thread,"projectId":owner.project,
            "title":"Private root launch","createdBy":"user","creationSource":"web",
            "runtimeMode":"approval-required","interactionMode":"default",
            "branch":null,"worktreePath":null,"modelSelection":{"instanceId":owner.instance,"model":MODEL}
        })).unwrap()
    }

    #[test]
    fn root_launch_commits_preparing_first_message_without_provider_and_replays_exactly() {
        let owner = DormantShellOwner::new().unwrap();
        let thread = ThreadId::new(Uuid::new_v4().to_string());
        let command = CommandId::new(Uuid::new_v4().to_string());
        let message = MessageId::new(Uuid::new_v4().to_string());
        let create = create(&owner, &thread, &command);
        let admit =
            |text| owner.admit_private_root_launch(&thread, &command, &create, &message, text);
        owner
            .with_store(|store| {
                store.connection().execute_batch(
                    "CREATE TEMP TRIGGER fail_last_launch_fact
                   BEFORE INSERT ON orchestration_v2_turn_item_positions WHEN NEW.ordinal=1000002
                   BEGIN SELECT RAISE(ABORT,'rolled back preparation'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        assert!(admit("One real message").is_err());
        owner.with_store(|store| {
            let occupied: bool = store.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
                   UNION ALL SELECT 1 FROM orchestration_events WHERE aggregate_kind='thread'
                   UNION ALL SELECT 1 FROM orchestration_command_receipts WHERE aggregate_kind='thread'
                   UNION ALL SELECT 1 FROM orchestration_v2_projection_runs
                   UNION ALL SELECT 1 FROM orchestration_v2_projection_turn_items
                   UNION ALL SELECT 1 FROM orchestration_v2_turn_item_positions)",
                [], |row| row.get(0),
            )?;
            assert!(!occupied);
            store.connection().execute_batch("DROP TRIGGER fail_last_launch_fact")?;
            Ok(())
        }).unwrap();

        let first = admit("One real message").unwrap();
        let replay = admit("One real message").unwrap();
        assert!(!first.resumed && replay.resumed);
        assert_eq!(first.sequence, replay.sequence);
        assert_eq!(first.run, replay.run);
        assert_eq!(first.projection, replay.projection);
        assert_eq!(first.projection["runs"][0]["status"], "preparing");
        assert_eq!(first.projection["visibleTurnItems"][0]["position"], 0);
        assert_eq!(first.projection["visibleTurnItems"][1]["position"], 1);
        assert_eq!(
            first.projection["turnItems"][0]["ordinal"],
            FIRST_USER_ORDINAL
        );
        assert_eq!(
            first.projection["turnItems"][1]["ordinal"],
            PREPARATION_ORDINAL
        );
        assert_eq!(first.provider_session_id, replay.provider_session_id);
        let reply = replay.into_original_reply();
        assert_eq!(reply["threadId"], thread.as_str());
        assert_eq!(reply["sequence"], first.sequence);
        assert_eq!(reply["resumed"], true);
        assert!(admit("Changed message").is_err());
        assert!(owner.dispatch_thread_create(&create).is_err());
        owner
            .with_store(|store| {
                let sql = store.connection();
                let row: (String, String, String, i64, bool) = sql.query_row(
                    "SELECT r.status, m.payload_json, i.payload_json,
                   (SELECT count(*) FROM orchestration_events WHERE command_id=?3),
                   EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
                     UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes
                     UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_sessions)
                 FROM orchestration_v2_projection_runs r
                 JOIN orchestration_v2_projection_messages m ON m.run_id=r.run_id
                 JOIN orchestration_v2_projection_turn_items i ON i.run_id=r.run_id AND i.ordinal=1000002
                 WHERE r.run_id=?1 AND m.message_id=?2",
                    params![first.run.as_str(), message.as_str(), command.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )?;
                assert_eq!(row.0, "preparing");
                let message: Value = serde_json::from_str(&row.1).unwrap();
                let item: Value = serde_json::from_str(&row.2).unwrap();
                assert_eq!(message["text"], "One real message");
                assert_eq!(item["type"], "command_execution");
                assert_eq!(item["status"], "running");
                assert_eq!(row.3, 8);
                assert!(!row.4);
                Ok(())
            })
            .unwrap();
        owner
            .with_store(|store| {
                let sql = store.connection();
                sql.execute(
                "UPDATE orchestration_v2_turn_item_positions SET ordinal=2 WHERE ordinal=1000002",
                [],
            )?;
                Ok(())
            })
            .unwrap();
        assert!(admit("One real message").is_err());
    }
}
