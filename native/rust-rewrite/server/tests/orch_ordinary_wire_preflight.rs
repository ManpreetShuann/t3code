use std::path::PathBuf;

use serde_json::{Value, json};
use t3_native_server::services::ServiceContext;
use t3_native_server::services::orch_engine::{
    self,
    ids::{MessageId, ThreadId},
    ordinary_text_dispatch::{
        OrdinaryTextSource, OrdinaryWirePreflight, OrdinaryWirePreflightError,
        preflight_ordinary_wire_text,
    },
};

const OPERATE: &str = "orchestration:operate";
const MANAGE: &str = "providers:manage";
const READ: &str = "orchestration:read";
const THREAD: &str = "thread-1";
const MESSAGE: &str = "prompt-1";

fn payload(text: &str) -> Value {
    json!({
        "type":"message.dispatch","commandId":"command-1","threadId":THREAD,"messageId":MESSAGE,
        "createdBy":"user","creationSource":"web","text":text,"attachments":[],
        "dispatchMode":{"type":"start_immediately"},
    })
}

fn context(scopes: &[&str]) -> ServiceContext {
    ServiceContext {
        state_dir: PathBuf::new(),
        workspace_root: PathBuf::new(),
        granted_scopes: scopes.iter().map(|scope| (*scope).into()).collect(),
    }
}

fn frame(id: Value, command: &Value) -> Value {
    json!({
        "_tag": "Request",
        "id": id,
        "tag": orch_engine::DISPATCH_COMMAND,
        "payload": command,
    })
}

fn preflight(
    command: &Value,
    scopes: &[&str],
    thread: &ThreadId,
    message: &MessageId,
) -> Result<OrdinaryWirePreflight, OrdinaryWirePreflightError> {
    preflight_ordinary_wire_text(
        &frame(json!("request-1"), command).to_string(),
        &context(scopes),
        thread,
        message,
    )
}

#[test]
fn only_exact_request_envelopes_reach_preflight() {
    let thread = ThreadId::new(THREAD);
    let message = MessageId::new(MESSAGE);
    let ctx = context(&[OPERATE]);
    let command = payload("literal");
    let integer_id = frame(json!(17), &command);
    let result =
        preflight_ordinary_wire_text(&integer_id.to_string(), &ctx, &thread, &message).unwrap();
    assert_eq!(result.request_id(), &json!(17));

    let wrong_id = frame(json!(["request"]), &command);
    let nested = frame(json!("request"), &json!({"command": command}));
    let mut wrong_tag = integer_id.clone();
    wrong_tag["tag"] = json!("orchestration.launchThread");
    let mut wrong_kind = integer_id;
    wrong_kind["_tag"] = json!("Ack");
    for value in [wrong_id, nested, wrong_tag, wrong_kind] {
        assert!(matches!(
            preflight_ordinary_wire_text(&value.to_string(), &ctx, &thread, &message),
            Err(OrdinaryWirePreflightError::InvalidFrame)
        ));
    }

    assert!(matches!(
        preflight_ordinary_wire_text("{", &ctx, &thread, &message),
        Err(OrdinaryWirePreflightError::InvalidFrame)
    ));
}

#[test]
fn dry_run_does_not_register_the_general_dispatch_method() {
    assert!(!orch_engine::owns(orch_engine::DISPATCH_COMMAND));
}

#[test]
fn decodes_before_authorization_and_requires_the_exact_operate_scope() {
    let mut invalid = payload("literal");
    invalid.as_object_mut().unwrap().remove("dispatchMode");
    assert!(matches!(
        preflight(
            &invalid,
            &[],
            &ThreadId::new(THREAD),
            &MessageId::new(MESSAGE)
        ),
        Err(OrdinaryWirePreflightError::InvalidFrame)
    ));

    for scopes in [
        &[][..],
        &[READ][..],
        &[MANAGE][..],
        &["Orchestration:Operate"][..],
    ] {
        assert!(matches!(
            preflight(
                &payload("literal"),
                scopes,
                &ThreadId::new(THREAD),
                &MessageId::new(MESSAGE)
            ),
            Err(OrdinaryWirePreflightError::MissingScope(OPERATE))
        ));
    }
}

#[test]
fn scopes_original_sign_out_before_refusing_to_admit_any_slash_prompt() {
    let thread = ThreadId::new(THREAD);
    let message = MessageId::new(MESSAGE);
    for text in [
        "/logout",
        "\t/LoGoUt\r\n",
        "\u{feff}\u{2003}/LOGOUT\u{2029}\u{3000}",
    ] {
        let body = payload(text);
        assert!(
            matches!(
                preflight(&body, &[OPERATE], &thread, &message),
                Err(OrdinaryWirePreflightError::MissingScope(MANAGE))
            ),
            "{text:?}"
        );
        assert!(
            matches!(
                preflight(&body, &[MANAGE], &thread, &message),
                Err(OrdinaryWirePreflightError::MissingScope(OPERATE))
            ),
            "{text:?}"
        );
        assert!(
            matches!(
                preflight(&body, &[OPERATE, MANAGE], &thread, &message),
                Err(OrdinaryWirePreflightError::OutsideFixture)
            ),
            "{text:?}"
        );
    }

    for text in [
        "/logout now",
        "/compact",
        "\u{0085}/logout",
        "/logout\u{0085}",
    ] {
        assert!(
            matches!(
                preflight(&payload(text), &[OPERATE], &thread, &message),
                Err(OrdinaryWirePreflightError::OutsideFixture)
            ),
            "{text:?}"
        );
    }

    let mut attachments = payload("/logout");
    attachments["attachments"] = json!([{"type":"file","id":"attachment-1","name":"note.txt","mimeType":"text/plain","sizeBytes":20}]);
    assert!(matches!(
        preflight(&attachments, &[OPERATE], &thread, &message),
        Err(OrdinaryWirePreflightError::OutsideFixture)
    ));
}

#[test]
fn exact_bound_thread_and_message_keep_client_source_and_raw_text() {
    let thread = ThreadId::new(THREAD);
    let message = MessageId::new(MESSAGE);
    let literal = "  नमस्ते \r\n\tThe words /logout in the middle.  ";
    for source in [OrdinaryTextSource::Web, OrdinaryTextSource::Mobile] {
        let mut body = payload(literal);
        body["creationSource"] = json!(source.as_str());
        let bound = preflight(&body, &[OPERATE], &thread, &message).unwrap();
        assert_eq!(bound.request_id(), &json!("request-1"));
        assert_eq!(bound.thread_id().as_str(), THREAD);
        assert_eq!(bound.message_id().as_str(), MESSAGE);
        assert_eq!(bound.command_id().as_str(), "command-1");
        assert_eq!(bound.source(), source);
        assert_eq!(bound.text().as_bytes(), literal.as_bytes());

        for (expected_thread, expected_message) in [
            (ThreadId::new("Thread-1"), message.clone()),
            (thread.clone(), MessageId::new("Prompt-1")),
        ] {
            assert!(matches!(
                preflight(&body, &[OPERATE], &expected_thread, &expected_message),
                Err(OrdinaryWirePreflightError::OutsideFixture)
            ));
        }
        body["modelSelection"] = Value::Null;
        assert!(matches!(
            preflight(&body, &[OPERATE], &thread, &message),
            Err(OrdinaryWirePreflightError::OutsideFixture)
        ));
    }
}
