//! Test-only proof for the pre-handoff titled launch journal and final thread.
//! This is not a substitute for verifying the other Preparing projections.

use super::{root_launch_title::InitialTitleOutcome, *};

/// Immutable launch receipt and the distinct later completion head.
pub(super) struct CompletedTitleWitness {
    pub(super) admission: RootLaunchAdmission,
    pub(super) completion_sequence: u64,
    pub(super) original_thread: Value,
}

/// Verify the completed title while still holding the dormant owner and the
/// caller's transaction. Never invokes generation and never repairs a fact.
pub(super) fn prove_completed_titled_launch(
    tx: &Transaction<'_>,
    owner: &DormantShellOwner,
    create: &ServerCommand,
    message: &MessageId,
    text: &str,
) -> Stored<CompletedTitleWitness> {
    let checked = Create::checked(owner, create)?;
    let thread = create.thread_id();
    let command = create.command_id();
    if !canonical_uuid(thread.as_str())
        || !canonical_uuid(command.as_str())
        || !canonical_uuid(message.as_str())
        || thread.as_str() == command.as_str()
        || [thread.as_str(), command.as_str(), owner.project.as_str()].contains(&message.as_str())
        || !owner.project_is_active(tx)?
    {
        return Err(refused());
    }
    let receipts = ReceiptStore::on_connection(tx);
    let launch = receipts.get(command.as_str())?.ok_or_else(refused)?;
    let completion_id = format!("{command}:title-complete");
    let completion = receipts.get(&completion_id)?.ok_or_else(refused)?;
    let launch_sequence = safe_sequence(launch.result_sequence)?;
    let completion_sequence = safe_sequence(completion.result_sequence)?;
    if !exact_receipt(&launch, command.as_str(), thread.as_str(), "thread.create")
        || !exact_receipt(
            &completion,
            &completion_id,
            thread.as_str(),
            "thread.title.regeneration.complete",
        )
        || completion_sequence != launch_sequence.checked_add(1).ok_or_else(refused)?
        || completion.accepted_at < launch.accepted_at
    {
        return Err(refused());
    }

    let mut statement = tx.prepare_cached(
        "SELECT sequence, stream_id, stream_version, event_id, event_type, occurred_at,
                command_id, correlation_id, actor_kind, causation_event_id, application_event_version,
                CASE WHEN octet_length(payload_json) <= ?1 THEN payload_json ELSE '' END,
                CASE WHEN octet_length(metadata_json) <= 4096 THEN metadata_json ELSE '' END
         FROM orchestration_events WHERE aggregate_kind='thread' ORDER BY sequence LIMIT ?2",
    )?;
    let facts = statement
        .query_map(params![MAX_FACT_BYTES, KINDS.len() as i64 + 3], |row| {
            Ok(TitleJournalRow {
                sequence: row.get(0)?,
                thread: row.get(1)?,
                version: row.get(2)?,
                id: row.get(3)?,
                kind: row.get(4)?,
                timestamp: row.get(5)?,
                command: row.get(6)?,
                correlation: row.get(7)?,
                actor: row.get(8)?,
                cause: row.get(9)?,
                application_version: row.get(10)?,
                payload: row.get(11)?,
                metadata: row.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let [launch_facts @ .., final_fact] = facts.as_slice() else {
        return Err(refused());
    };
    if launch_facts.len() != KINDS.len() + 1
        || launch_facts.last().map(|row| row.sequence) != Some(launch.result_sequence)
        || final_fact.sequence != completion.result_sequence
    {
        return Err(refused());
    }

    let peer: Value = serde_json::from_str(&launch_facts[2].payload).map_err(|_| refused())?;
    let session = peer["providerSessionId"].as_str().ok_or_else(refused)?;
    if !session
        .strip_prefix(&session_prefix(owner, thread))
        .and_then(|rest| rest.strip_prefix(':'))
        .is_some_and(canonical_uuid)
    {
        return Err(refused());
    }
    let plan = Plan::new(
        owner,
        create,
        &checked,
        message,
        text,
        session,
        &launch.accepted_at,
    );
    let title = TitleFacts::from_plan(true, create, message, &plan)?.ok_or_else(refused)?;
    let expected = plan.events[..1]
        .iter()
        .chain([&title.event])
        .chain(&plan.events[1..]);
    for (index, (row, expected)) in launch_facts.iter().zip(expected).enumerate() {
        if !row.matches(expected, command.as_str(), index)
            || (index > 0 && launch_facts[index - 1].sequence.checked_add(1) != Some(row.sequence))
        {
            return Err(refused());
        }
    }

    let saved: Value = serde_json::from_str(&final_fact.payload).map_err(|_| refused())?;
    let seed = title.event.payload["title"].as_str().ok_or_else(refused)?;
    let saved_title = saved["title"].as_str().ok_or_else(refused)?;
    let InitialTitle::Generate(request) = InitialTitle::for_fresh_root(
        true,
        command.clone(),
        thread.clone(),
        message.clone(),
        seed,
        Timestamp::new(launch.accepted_at.clone()),
    )
    .map_err(|_| refused())?
    else {
        return Err(refused());
    };
    // Generated text can be identical to a non-placeholder seed but still
    // explicitly clear titleRenamed. Verify the actual event, not just its title.
    let result = [
        InitialTitleOutcome::Failed,
        InitialTitleOutcome::Generated(saved_title),
    ]
    .into_iter()
    .filter_map(|outcome| {
        request
            .completion(
                &EventId::new(final_fact.id.clone()),
                &title.event.payload,
                &Timestamp::new(completion.accepted_at.clone()),
                outcome,
            )
            .ok()
            .flatten()
    })
    .find(|result| {
        result.command_id.as_str() == completion_id
            && final_fact.matches(&result.event, &completion_id, launch_facts.len())
    })
    .ok_or_else(refused)?;

    let proved: bool = tx.query_row(
        "SELECT
           (SELECT max(sequence) FROM orchestration_events)=?1
           AND (SELECT count(*) FROM orchestration_events)=?14
           AND (SELECT count(*) FROM orchestration_command_receipts)=3
           AND (SELECT count(*) FROM orchestration_command_receipts WHERE aggregate_kind='thread')=2
           AND (SELECT count(*) FROM orchestration_v2_command_receipts)=0
           AND (SELECT count(*) FROM orchestration_v2_effect_outbox)=1
           AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
               WHERE effect_id=?2 AND command_id=?3 AND thread_id=?4 AND effect_type=?5
               AND payload_json=?6 AND status='succeeded' AND attempt_count=1 AND typeof(attempt_count)='integer'
               AND available_at=?7 AND created_at=?7 AND updated_at=?8 AND completed_at=?8
               AND lease_owner IS NULL AND lease_expires_at IS NULL AND last_error IS NULL)
           AND (SELECT count(*) FROM orchestration_v2_projection_threads)=1
           AND EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
               WHERE thread_id=?4 AND project_id=?9 AND title=?10 AND updated_at=?8 AND created_at=?7
               AND runtime_mode='approval-required' AND active_provider_thread_id IS NULL
               AND archived_at IS NULL AND deleted_at IS NULL AND fork_run_ids_json IS NULL
               AND provider_instance_id=?11 AND default_provider=?11 AND interaction_mode=?12
               AND payload_json=?13)",
        params![
            final_fact.sequence, title.effect.id.as_str(), command.as_str(), thread.as_str(),
            title.effect.request.kind.as_str(), title.effect.request.to_wire().to_string(),
            launch.accepted_at, completion.accepted_at, owner.project.as_str(),
            result.event.payload["title"].as_str().ok_or_else(refused)?, owner.instance.as_str(),
            result.event.payload["interactionMode"].as_str().ok_or_else(refused)?,
            result.event.payload.to_string(),
            i64::try_from(facts.len() + 1).map_err(|_| refused())?,
        ],
        |row| row.get(0),
    )?;
    if !proved {
        return Err(refused());
    }

    let projection =
        plan.read_projection_at(tx, owner, final_fact.sequence, &result.event.payload, true)?;
    Ok(CompletedTitleWitness {
        admission: RootLaunchAdmission {
            sequence: launch_sequence,
            resumed: true,
            run: RunId::new(plan.run),
            provider_session_id: session.to_owned(),
            projection,
        },
        completion_sequence,
        original_thread: plan.events[0].payload.clone(),
    })
}

fn exact_receipt(receipt: &Receipt, command: &str, thread: &str, kind: &str) -> bool {
    receipt.command_id == command
        && receipt.aggregate_kind == Aggregate::Thread
        && receipt.aggregate_id == thread
        && receipt.command_type == kind
        && receipt.status == "accepted"
        && receipt.error.is_none()
        && canonical_stamp(&receipt.accepted_at)
}

struct TitleJournalRow {
    sequence: i64,
    thread: String,
    version: i64,
    id: String,
    kind: String,
    timestamp: String,
    command: Option<String>,
    correlation: Option<String>,
    actor: String,
    cause: Option<String>,
    application_version: i64,
    payload: String,
    metadata: String,
}

impl TitleJournalRow {
    fn matches(&self, expected: &AgentEvent, command: &str, version: usize) -> bool {
        if safe_sequence(self.sequence).is_err()
            || self.thread != expected.thread_id
            || self.version != version as i64
            || !canonical_uuid(&self.id)
            || self.kind != expected.event_type
            || self.timestamp != expected.occurred_at
            || self.command.as_deref() != Some(command)
            || self.correlation.as_deref() != Some(command)
            || self.actor != "server"
            || self.cause.is_some()
            || self.application_version != 2
            || serde_json::from_str::<Value>(&self.payload).ok().as_ref() != Some(&expected.payload)
        {
            return false;
        }
        let metadata = [
            ("runId", &expected.run_id),
            ("nodeId", &expected.node_id),
            ("driver", &expected.driver),
            ("providerInstanceId", &expected.provider_instance_id),
            ("rawEventId", &expected.raw_event_id),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_owned(), json!(value.as_ref()?))))
        .collect::<serde_json::Map<_, _>>();
        serde_json::from_str::<Value>(&self.metadata).ok() == Some(Value::Object(metadata))
    }
}

#[test]
fn completed_title_witness_preserves_launch_receipt_and_refuses_drift() {
    let owner = DormantShellOwner::new().unwrap();
    let thread = ThreadId::new(Uuid::new_v4().to_string());
    let command = CommandId::new(Uuid::new_v4().to_string());
    let message = MessageId::new(Uuid::new_v4().to_string());
    let create = ServerCommand::decode_client(&json!({
        "type":"thread.create","commandId":command,"threadId":thread,"projectId":owner.project,
        "title":"Private root launch","createdBy":"user","creationSource":"web",
        "runtimeMode":"approval-required","interactionMode":"default",
        "branch":null,"worktreePath":null,"modelSelection":{"instanceId":owner.instance,"model":MODEL}
    })).unwrap();
    let text = "Document the tide chart";
    let launch = owner
        .admit_private_titled_root_launch(&thread, &command, &create, &message, text)
        .unwrap();
    let complete = owner
        .complete_private_titled_root_launch(&create, &message, text, |_| {
            Some("Tide chart documentation".to_owned())
        })
        .unwrap();
    let read = |text| {
        owner.with_store(|store| {
            let tx = store.connection().unchecked_transaction()?;
            prove_completed_titled_launch(&tx, &owner, &create, &message, text)
        })
    };
    let witness = read(text).unwrap();
    assert_eq!(witness.admission.sequence, launch.sequence);
    assert_eq!(witness.completion_sequence, complete);
    assert_eq!(witness.original_thread["title"], "Private root launch");
    assert_eq!(
        witness.admission.projection["thread"]["title"],
        "Tide chart documentation"
    );
    assert_eq!(
        witness.admission.projection["thread"]["titleRegeneration"],
        Value::Null
    );
    assert!(read("changed text").is_err());

    // A valid title witness alone cannot bless tampered Preparing rows.
    owner
        .with_store(|store| {
            store.connection().execute(
                "UPDATE orchestration_v2_projection_messages
             SET payload_json=json_set(payload_json,'$.text','drift')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(read(text).is_err());
    owner
        .with_store(|store| {
            store.connection().execute(
                "UPDATE orchestration_v2_projection_messages
             SET payload_json=json_set(payload_json,'$.text',?1)",
                [text],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(read(text).is_ok());

    owner
        .with_store(|store| {
            store.connection().execute(
                "UPDATE orchestration_v2_effect_outbox SET last_error='not canonical'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(read(text).is_err());
}
