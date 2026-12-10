//! The guest share decider against plans captured from the original
//! orchestrator, plus the guest send helpers `message.dispatch` and
//! `queued-run.cancel` use.

use serde_json::{Map, Value, json};
use t3_native_server::services::orch_engine::{
    self,
    command::ServerCommand,
    decider::{DecideInput, RuntimePolicy},
    guest,
    ids::{IdAllocator, Timestamp},
    state::ThreadState,
};

const NOW: &str = "2026-12-06T19:00:00.000Z";

fn projected(before: &Value) -> ThreadState {
    let list = |key: &str| before[key].as_array().cloned().unwrap_or_default();
    ThreadState {
        thread: Some(before["thread"].clone()),
        runs: list("runs"),
        messages: list("messages"),
        turn_items: list("turnItems"),
        ..ThreadState::default()
    }
}

fn without_id(mut event: Value) -> Value {
    event.as_object_mut().unwrap().remove("id");
    event
}

/// Every plan and refusal here was captured from the original orchestrator
/// by `tools/capture-orch-guest.mjs`.
#[test]
fn guest_share_plans_match_the_original_capture() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-guest-capture.json")).unwrap();
    assert_eq!(cases.len(), 26);
    for case in cases {
        let label = case["label"].as_str().unwrap();
        let state = projected(&case["before"]);
        let command = ServerCommand::decode_internal(&case["command"]).unwrap();
        let now = case["events"]
            .get(0)
            .map_or(&case["now"], |event| &event["occurredAt"])
            .as_str()
            .unwrap();
        let policy = RuntimePolicy::default();
        let mut ids = IdAllocator::seeded((1..=4).map(|n| format!("event-{n}")));
        let decided = orch_engine::dispatch::decide(DecideInput {
            state: &state,
            command: &command,
            now: Timestamp::new(now),
            ids: &mut ids,
            policy: &policy,
        })
        .unwrap_or_else(|| panic!("{label}: the guest slice answers"));
        if case["accepted"] == false {
            let rejection = decided.expect_err(label);
            assert_eq!(rejection.tag(), case["rejection"]["tag"], "{label}");
            assert_eq!(
                json!(rejection.user_facing_detail()),
                case["rejection"]["detail"],
                "{label}"
            );
            continue;
        }
        let plan = decided.unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
        let planned: Vec<Value> = plan
            .events
            .iter()
            .map(|event| without_id(event.to_wire()))
            .collect();
        let expected: Vec<Value> = case["events"]
            .as_array()
            .unwrap()
            .iter()
            .cloned()
            .map(without_id)
            .collect();
        assert_eq!(planned, expected, "{label}");
        let effects: Vec<Value> = plan
            .effects
            .iter()
            .map(|effect| json!({"id": effect.id.as_str(), "request": effect.request.to_wire()}))
            .collect();
        assert_eq!(json!(effects), case["effects"], "{label}");
    }
}

fn shared_thread(messages: Value) -> Map<String, Value> {
    json!({
        "id": "thread-1", "providerInstanceId": "codex", "deletedAt": null,
        "archivedAt": null, "settledOverride": null, "updatedAt": NOW,
        "guestShare": {
            "id": "share-1", "host": "env.t3.test", "createdAt": NOW,
            "expiresAt": "2026-12-07T19:00:00.000Z", "guestName": "Sam",
            "messages": messages,
        },
    })
    .as_object()
    .cloned()
    .unwrap()
}

#[test]
fn a_sent_guest_message_names_the_guest_and_keeps_its_files() {
    let thread = shared_thread(json!([
        {"id": "m-1", "text": "Why not keep the cache?", "status": "pending",
         "submittedAt": NOW, "attachments": [{"id": "file-1", "sizeBytes": 3}]},
    ]));
    let later = Timestamp::new("2026-12-06T19:05:00.000Z");
    let sent = guest::decide_guest_message_send(&thread, &json!("m-1"), &later).unwrap();
    assert_eq!(
        sent.text,
        "Message from guest Sam, sent by the owner:\n\nWhy not keep the cache?"
    );
    assert_eq!(
        sent.guest,
        json!({"guestMessageId": "m-1", "name": "Sam",
               "text": "Why not keep the cache?", "shareId": "share-1"})
    );
    assert_eq!(sent.thread["guestShare"]["messages"][0]["status"], "sent");
    assert_eq!(sent.thread["updatedAt"], "2026-12-06T19:05:00.000Z");
    // A sent message's files now belong to its thread message.
    assert!(
        guest::released_guest_attachment_ids(
            guest::share_of(&thread),
            guest::share_of(&sent.thread)
        )
        .is_empty()
    );

    let again = guest::decide_guest_message_send(&sent.thread, &json!("m-1"), &later);
    assert_eq!(again.unwrap_err(), "Guest message m-1 is not pending.");
    let mut unshared = thread.clone();
    unshared.insert("guestShare".into(), Value::Null);
    assert_eq!(
        guest::decide_guest_message_send(&unshared, &json!("m-1"), &later).unwrap_err(),
        "This thread has no guest link."
    );
}

#[test]
fn a_cancelled_guest_send_reads_as_dismissed_only_on_the_same_share() {
    let thread = shared_thread(json!([
        {"id": "m-1", "text": "One", "status": "sent", "submittedAt": NOW},
        {"id": "m-2", "text": "Two", "status": "pending", "submittedAt": NOW},
    ]));
    let later = Timestamp::new("2026-12-06T19:05:00.000Z");
    let cancelled =
        guest::guest_share_after_cancelled_send(&thread, &json!("m-1"), &json!("share-1"), &later)
            .unwrap();
    assert_eq!(
        cancelled["guestShare"]["messages"][0]["status"],
        "dismissed"
    );
    assert_eq!(cancelled["guestShare"]["messages"][1]["status"], "pending");
    assert_eq!(cancelled["updatedAt"], "2026-12-06T19:05:00.000Z");
    for (message, share) in [("m-1", "share-2"), ("m-2", "share-1"), ("m-9", "share-1")] {
        assert!(
            guest::guest_share_after_cancelled_send(
                &thread,
                &json!(message),
                &json!(share),
                &later
            )
            .is_none()
        );
    }
}

#[test]
fn expiry_reads_dates_as_date_parse_does() {
    let thread = shared_thread(json!([]));
    let redeem = |expires_at: &str, now: &str| {
        let mut thread = thread.clone();
        let share = thread["guestShare"].as_object_mut().unwrap();
        share.insert("expiresAt".into(), json!(expires_at));
        share.insert("guestName".into(), Value::Null);
        let command = json!({"shareId": "share-1", "guestName": "Alex"});
        guest::decide_guest_share_command(
            &thread,
            "thread.guest-share.redeem",
            command.as_object().unwrap(),
            &Timestamp::new(now),
        )
    };
    let refused = Err(guest::failure::INACTIVE.to_owned());
    assert_eq!(redeem(NOW, NOW), refused, "expiry is inclusive");
    assert!(redeem("2026-12-06T19:00:00.001Z", NOW).is_ok());
    assert!(redeem("2026-12-06T20:00:00.000+01:00", NOW) == refused);
    assert_eq!(
        redeem("2026-12-06", NOW),
        refused,
        "a bare date is UTC midnight"
    );
    assert!(redeem("2026-12-07", NOW).is_ok());
    assert!(redeem("not a date", NOW).is_ok(), "NaN never expires");
}
