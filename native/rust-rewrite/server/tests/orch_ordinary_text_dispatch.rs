use serde_json::{Value, json};
use services::orch_engine::{
    command::{ServerCommand, catalog},
    errors::Decoded,
    ids::{MessageId, ThreadId},
};
use t3_native_server::services;

use t3_native_server::services::orch_engine::ordinary_text_dispatch::{
    MAX_ORDINARY_TEXT_BYTES, OrdinaryTextDispatch, OrdinaryTextSource, bind_ordinary_text_dispatch,
};

fn body() -> Value {
    json!({
        "type":"message.dispatch","commandId":"command-1","threadId":"thread-1","messageId":"prompt-1",
        "createdBy":"user","creationSource":"web","text":"hello","attachments":[],
        "dispatchMode":{"type":"start_immediately"},
    })
}

fn bind(cmd: &ServerCommand) -> Decoded<OrdinaryTextDispatch<'_>> {
    bind_ordinary_text_dispatch(cmd, &ThreadId::new("thread-1"), &MessageId::new("prompt-1"))
}

#[test]
fn web_and_mobile_bind_exact_ids_and_preserve_prompt_bytes() {
    let original = "  नमस्ते \r\n\t🙂 /embedded-literal  ";
    for source in [OrdinaryTextSource::Web, OrdinaryTextSource::Mobile] {
        let mut value = body();
        value["creationSource"] = json!(source.as_str());
        value["text"] = json!(original);
        let command = ServerCommand::decode_client(&value).unwrap();
        let ordinary = bind(&command).unwrap();
        assert_eq!(ordinary.thread_id().as_str(), "thread-1");
        assert_eq!(ordinary.message_id().as_str(), "prompt-1");
        assert_eq!(ordinary.command_id().as_str(), "command-1");
        assert_eq!(ordinary.text().as_bytes(), original.as_bytes());
        assert_eq!(ordinary.source(), source);
    }
}

#[test]
fn every_optional_contract_field_is_refused_even_if_null_and_unknown_is_rejected_upstream() {
    let field_names = &catalog().get("message.dispatch").unwrap().fields;
    let mut rejected = 0;
    for (field, optional) in field_names {
        if !optional {
            continue;
        }
        for value in [Value::Null, json!(false), json!({})] {
            let mut payload = body();
            payload[*field] = value;
            let command = ServerCommand::decode_client(&payload).unwrap();
            assert!(bind(&command).is_err(), "{field}");
        }
        rejected += 1;
    }
    assert!(rejected >= 20);
    let mut payload = body();
    payload["futureUnknownOption"] = Value::Null;
    assert!(ServerCommand::decode_client(&payload).is_err());
}

#[test]
fn rejects_other_origins_intents_attachments_and_nonexact_inner_mode() {
    for (field, value) in [
        ("createdBy", json!("agent")),
        ("createdBy", json!("system")),
        ("creationSource", json!("mcp")),
        ("creationSource", json!("provider")),
        ("creationSource", json!("server")),
        ("creationSource", Value::Null),
        ("attachments", json!([{"id":"file-1"}])),
        ("attachments", json!({})),
        ("attachments", Value::Null),
        ("dispatchMode", json!({"type":"defer_start"})),
        ("dispatchMode", json!({"type":"queue_after_active"})),
        (
            "dispatchMode",
            json!({"type":"steer_active","targetRunId":"run-1"}),
        ),
        (
            "dispatchMode",
            json!({"type":"restart_active","targetRunId":"run-1"}),
        ),
        (
            "dispatchMode",
            json!({"type":"start_immediately","targetRunId":null}),
        ),
        (
            "dispatchMode",
            json!({"type":"start_immediately","workspaceStrategy":null}),
        ),
        ("dispatchMode", json!("start_immediately")),
    ] {
        let mut payload = body();
        payload[field] = value;
        let command = ServerCommand::decode_client(&payload).unwrap();
        assert!(bind(&command).is_err(), "{field}: {payload}");
    }
    let stop = ServerCommand::decode_client(&json!({
        "type":"thread.stop","commandId":"command-1","threadId":"thread-1"
    }))
    .unwrap();
    assert!(bind(&stop).is_err());
}

#[test]
fn checks_bound_ids_and_excludes_empty_slash_controls_and_oversized_prompts() {
    let command = ServerCommand::decode_client(&body()).unwrap();
    assert!(
        bind_ordinary_text_dispatch(
            &command,
            &ThreadId::new("wrong-thread"),
            &MessageId::new("prompt-1"),
        )
        .is_err()
    );
    assert!(
        bind_ordinary_text_dispatch(
            &command,
            &ThreadId::new("thread-1"),
            &MessageId::new("wrong-message"),
        )
        .is_err()
    );

    for (key, value) in [
        ("commandId", " command-1"),
        ("commandId", "command-1\u{feff}"),
        ("commandId", "command\0id"),
        ("threadId", " thread-1"),
        ("messageId", "prompt-1 "),
    ] {
        let mut payload = body();
        payload[key] = json!(value);
        let altered = ServerCommand::decode_client(&payload).unwrap();
        let thread = if key == "threadId" { value } else { "thread-1" };
        let message = if key == "messageId" {
            value
        } else {
            "prompt-1"
        };
        assert!(bind_ordinary_text_dispatch(
            &altered, &ThreadId::new(thread), &MessageId::new(message),
        ).is_err(), "{key}");
    }

    for value in [
        Value::Null,
        json!(""),
        json!("\u{feff} \n"),
        json!(" /compact"),
        json!("\u{feff}\t/goal clear"),
        json!("nul\0byte"),
        json!("escape\u{001B}"),
        json!("é".repeat(MAX_ORDINARY_TEXT_BYTES / 2 + 1)),
    ] {
        let mut payload = body();
        payload["text"] = value;
        assert!(bind(&ServerCommand::decode_client(&payload).unwrap()).is_err());
    }
    let mut payload = body();
    payload["text"] = json!("é".repeat(MAX_ORDINARY_TEXT_BYTES / 2));
    let boundary = ServerCommand::decode_client(&payload).unwrap();
    assert_eq!(
        bind(&boundary).unwrap().text().len(),
        MAX_ORDINARY_TEXT_BYTES
    );
}
