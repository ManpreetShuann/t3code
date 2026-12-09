//! Disposable, test-only settlement of the one initial title request. No
//! provider, async worker, network, or subsequent turn handoff is enabled.
use super::{root_launch_title::InitialTitleOutcome, *};
use crate::services::orch_engine::root_launch_title_outbox::claim_fresh_initial_title;

impl DormantShellOwner {
    /// Complete one proved fixture title effect. The generator must be pure and
    /// bounded; None records a legitimate generation failure. Exact completed
    /// retries reprove the receipt and current state without rerunning generation.
    pub(in crate::services::orch_engine) fn complete_private_titled_root_launch(
        &self,
        create: &ServerCommand,
        message: &MessageId,
        text: &str,
        generate: impl FnOnce(&str) -> Option<String>,
    ) -> Stored<u64> {
        let checked = Create::checked(self, create)?;
        if !canonical_uuid(create.thread_id().as_str())
            || !canonical_uuid(create.command_id().as_str())
            || !canonical_uuid(message.as_str())
        {
            return Err(refused());
        }

        let store = self.store.lock().map_err(|_| refused())?;
        let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
        if !self.project_is_active(&tx)? {
            return Err(refused());
        }
        let receipts = ReceiptStore::on_connection(&tx);
        let launch_id = create.command_id().as_str();
        let thread = create.thread_id().as_str();
        let completion_id = format!("{launch_id}:title-complete");
        if receipts.get(&completion_id)?.is_some() {
            let witness = root_launch_title_completed_replay::prove_completed_titled_launch(
                &tx, self, create, message, text,
            )?;
            tx.commit()?;
            return Ok(witness.completion_sequence);
        }
        let launch = receipts.get(launch_id)?.ok_or_else(refused)?;
        let admitted =
            prove_replay_policy(&tx, self, create, &checked, message, text, &launch, true)?;
        let current = &admitted.projection["thread"];
        let seed = current["title"].as_str().ok_or_else(refused)?;
        let InitialTitle::Generate(request) = InitialTitle::for_fresh_root(
            true,
            create.command_id().clone(),
            create.thread_id().clone(),
            message.clone(),
            seed,
            Timestamp::new(launch.accepted_at.clone()),
        )
        .map_err(|_| refused())?
        else {
            return Err(refused());
        };

        let effect = request.pending_effect().map_err(|_| refused())?;
        let ready_at = launch
            .accepted_at
            .parse::<jiff::Timestamp>()
            .map_err(|_| refused())?;
        let lease = claim_fresh_initial_title(&tx, &effect, ready_at, jiff::Timestamp::now())?;
        let output = generate(text);
        let outcome = output
            .as_deref()
            .map_or(InitialTitleOutcome::Failed, InitialTitleOutcome::Generated);
        let at = timestamp();
        let finished = at.parse::<jiff::Timestamp>().map_err(|_| refused())?;
        let completion = request
            .completion(
                &EventId::new(Uuid::new_v4().to_string()),
                current,
                &Timestamp::new(at.clone()),
                outcome,
            )
            .map_err(|_| refused())?
            .ok_or_else(refused)?;
        if completion.command_id.as_str() != completion_id
            || completion.command["commandId"].as_str() != Some(completion_id.as_str())
            || completion.command["threadId"].as_str() != Some(thread)
            || completion.command["requestId"].as_str() != Some(launch_id)
            || completion.command["type"] != "thread.title.regeneration.complete"
        {
            return Err(refused());
        }

        let updated = &completion.event.payload;
        let new_title = updated["title"].as_str().ok_or_else(refused)?;
        let updated_payload = updated.to_string();
        let appended = EventStore::append_in_transaction(
            &tx,
            Some(&completion_id),
            std::slice::from_ref(&completion.event),
        )?;
        let [event] = appended.as_slice() else {
            return Err(refused());
        };
        let sequence = safe_sequence(event.sequence)?;
        if event.sequence <= launch.result_sequence
            || tx.execute(
                "UPDATE orchestration_v2_projection_threads
                 SET title=?1,updated_at=?2,payload_json=?3
                 WHERE thread_id=?4 AND project_id=?5 AND title=?6 AND updated_at=?7
                   AND active_provider_thread_id IS NULL AND archived_at IS NULL AND deleted_at IS NULL
                   AND CAST(payload_json AS BLOB)=CAST(?8 AS BLOB)",
                params![
                    new_title, at, updated_payload, thread, self.project.as_str(), seed,
                    launch.accepted_at, current.to_string()
                ],
            )? != 1
            || !receipts.insert_if_absent(&accepted(
                &completion.command_id, Aggregate::Thread, thread,
                "thread.title.regeneration.complete", at.clone(), event.sequence,
            ))?
        {
            return Err(refused());
        }
        lease.settle_applied(finished)?;

        // Read the just-written facts before committing rather than relying on
        // the affected-row count if a database trigger changed either payload.
        let proved: bool = tx.query_row(
            "SELECT EXISTS(
              SELECT 1 FROM orchestration_events e
              JOIN orchestration_v2_projection_threads t ON t.thread_id=e.stream_id
              JOIN orchestration_v2_effect_outbox o ON o.thread_id=t.thread_id
              JOIN orchestration_command_receipts r ON r.command_id=e.command_id
              WHERE e.sequence=?1 AND e.stream_id=?2 AND e.stream_version=?3
                AND e.aggregate_kind='thread' AND e.application_event_version=2
                AND e.event_type='thread.metadata-updated' AND e.causation_event_id IS NULL
                AND e.command_id=?4 AND e.correlation_id=?4 AND e.actor_kind='server'
                AND e.occurred_at=?5 AND e.payload_json=?6
                AND t.title=?7 AND t.updated_at=?5 AND t.payload_json=?6
                AND o.effect_id=?8 AND o.status='succeeded' AND o.attempt_count=1
                AND o.completed_at=?5 AND o.lease_owner IS NULL AND o.lease_expires_at IS NULL
                AND r.aggregate_kind='thread' AND r.aggregate_id=?2
                AND r.command_type='thread.title.regeneration.complete' AND r.status='accepted'
                AND r.result_sequence=?1 AND r.accepted_at=?5 AND r.error IS NULL
            )",
            params![
                event.sequence,
                thread,
                // Initial titled launch has one extra pending fact before its terminal.
                KINDS.len() as i64 + 1,
                completion_id,
                at,
                updated_payload,
                new_title,
                effect.id.as_str(),
            ],
            |row| row.get(0),
        )?;
        if !proved {
            return Err(refused());
        }
        tx.commit()?;
        Ok(sequence)
    }
}

#[test]
fn titled_root_completion_is_atomic_and_retries_never_generate_twice() {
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
    let prompt = "Make the tide chart easier to read";
    let admit =
        || owner.admit_private_titled_root_launch(&thread, &command, &create, &message, prompt);
    let pending = admit().unwrap();
    owner.with_store(|store| {
        store.connection().execute_batch(
            "CREATE TEMP TRIGGER reject_title_completion BEFORE UPDATE ON orchestration_v2_effect_outbox
             WHEN NEW.status='succeeded' BEGIN SELECT RAISE(ABORT,'reject settlement'); END;",
        )?;
        Ok(())
    }).unwrap();
    let rejected = owner
        .complete_private_titled_root_launch(&create, &message, prompt, |_| {
            Some("Clearer tide chart".to_owned())
        })
        .expect_err("the test trigger rejects the final settlement");
    assert!(
        rejected.to_string().contains("reject settlement"),
        "{rejected}"
    );
    assert_eq!(admit().unwrap().projection, pending.projection);
    owner
        .with_store(|store| {
            store
                .connection()
                .execute_batch("DROP TRIGGER reject_title_completion")?;
            Ok(())
        })
        .unwrap();
    assert!(
        owner
            .complete_private_titled_root_launch(&create, &message, "altered input", |_| panic!(
                "unproved request invoked generator"
            ),)
            .is_err()
    );
    let sequence = owner
        .complete_private_titled_root_launch(&create, &message, prompt, |text| {
            assert_eq!(text, prompt);
            Some("Clearer tide chart".to_owned())
        })
        .unwrap();
    assert!(sequence > pending.sequence);
    assert_eq!(
        owner
            .complete_private_titled_root_launch(&create, &message, prompt, |_| {
                panic!("completed retry invoked generator")
            })
            .unwrap(),
        sequence
    );
    let replay = admit().unwrap();
    assert!(replay.resumed);
    assert_eq!(replay.sequence, pending.sequence);
    assert_eq!(replay.run, pending.run);
    assert_eq!(replay.provider_session_id, pending.provider_session_id);
    assert_eq!(replay.projection["thread"]["title"], "Clearer tide chart");
    assert_eq!(
        replay.projection["thread"]["titleRegeneration"],
        Value::Null
    );
    assert_eq!(
        replay.projection["messages"],
        pending.projection["messages"]
    );
    assert!(
        owner
            .admit_private_root_launch(&thread, &command, &create, &message, prompt)
            .is_err()
    );
    assert!(
        owner
            .admit_private_titled_root_launch(&thread, &command, &create, &message, "altered input")
            .is_err()
    );

    let db = owner
        .workspace()
        .parent()
        .unwrap()
        .join("state/statev2.sqlite");
    let reopened =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let (title, marker, status, receipt): (String, String, String, i64) = reopened.query_row(
        "SELECT t.title,json_type(t.payload_json,'$.titleRegeneration'),o.status,r.result_sequence
         FROM orchestration_v2_projection_threads t
         JOIN orchestration_v2_effect_outbox o ON o.thread_id=t.thread_id
         JOIN orchestration_command_receipts r ON r.aggregate_id=t.thread_id
         WHERE t.thread_id=?1 AND r.command_id=?2",
        params![thread.as_str(), format!("{command}:title-complete")],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap();
    assert_eq!(title, "Clearer tide chart");
    assert_eq!(marker, "null");
    assert_eq!(status, "succeeded");
    assert_eq!(receipt as u64, sequence);
}
