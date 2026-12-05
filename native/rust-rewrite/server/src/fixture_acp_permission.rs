//! Exactly one opt-in permission exchange for the in-memory generated peer.
//! Neither this callback nor its options enable tools or a process transport.

use std::{future::Future, pin::Pin, time::Duration};

use serde_json::{Value, json};

use crate::acp_transport::{Frame, RequestId};

pub(crate) const SESSION: &str = "deterministic-acp-fixture";
const METHOD: &str = "session/request_permission";
const CALL_ID: &str = "fixture-permission-1";
const RPC_ID: &str = "fixture-agent-permission-1";
pub(crate) const DECISION_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FixturePermissionDecision {
    AllowOnce,
    Deny,
    Cancelled,
}

pub(crate) type PendingFixturePermission<'a> =
    Pin<&'a mut (dyn Future<Output = FixturePermissionDecision> + Send)>;

pub(crate) fn request() -> Frame {
    Frame::Request {
        id: RequestId::String(RPC_ID.into()),
        method: METHOD.into(),
        params: Some(params()),
    }
}

fn params() -> Value {
    json!({
        "sessionId": SESSION,
        "toolCall": {
            "toolCallId": CALL_ID,
            "title": "Show a generated preview message",
            "kind": "other",
            "status": "pending"
        },
        "options": [
            {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
            {"optionId": "reject-once", "name": "Deny", "kind": "reject_once"}
        ]
    })
}

pub(crate) fn is_expected(
    session: &str,
    prompt_id: &RequestId,
    id: &RequestId,
    method: &str,
    payload: Option<&Value>,
) -> bool {
    session == SESSION
        && id != prompt_id
        && matches!(id, RequestId::String(value) if value == RPC_ID)
        && method == METHOD
        && payload.is_some_and(|payload| *payload == params())
}

fn result(decision: FixturePermissionDecision) -> Value {
    let option_id = match decision {
        FixturePermissionDecision::AllowOnce => "allow-once",
        FixturePermissionDecision::Deny => "reject-once",
        FixturePermissionDecision::Cancelled => return json!({"outcome": {"outcome": "cancelled"}}),
    };
    json!({"outcome": {"outcome": "selected", "optionId": option_id}})
}

pub(crate) fn response(id: RequestId, decision: FixturePermissionDecision) -> Frame {
    Frame::Success {
        id,
        result: result(decision),
    }
}

pub(crate) fn parse_response(frame: Option<Frame>) -> Option<FixturePermissionDecision> {
    if let Some(Frame::Notification { method, params }) = frame.as_ref()
        && method == "session/cancel"
        && params.as_ref() == Some(&json!({"sessionId": SESSION}))
    {
        return Some(FixturePermissionDecision::Cancelled);
    }
    let Some(Frame::Success {
        id: RequestId::String(id),
        result: received,
    }) = frame
    else {
        return None;
    };
    if id != RPC_ID {
        return None;
    }
    [
        FixturePermissionDecision::AllowOnce,
        FixturePermissionDecision::Deny,
        FixturePermissionDecision::Cancelled,
    ]
    .into_iter()
    .find(|&decision| result(decision) == received)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_mutated_scope_inbound_metadata_and_always_options() {
        let Frame::Request {
            id,
            method,
            params: Some(params),
        } = request()
        else {
            panic!("expected fixture callback")
        };
        let prompt_id = RequestId::Number(3.into());
        assert!(is_expected(
            SESSION,
            &prompt_id,
            &id,
            &method,
            Some(&params)
        ));
        assert!(!is_expected(
            "another",
            &prompt_id,
            &id,
            &method,
            Some(&params)
        ));
        assert!(!is_expected(SESSION, &id, &id, &method, Some(&params)));
        assert!(!is_expected(
            SESSION,
            &prompt_id,
            &prompt_id,
            &method,
            Some(&params)
        ));
        assert!(!is_expected(
            SESSION,
            &prompt_id,
            &id,
            "fs/read_text_file",
            Some(&params)
        ));
        for (path, altered) in [
            ("/sessionId", json!("another")),
            ("/toolCall/toolCallId", json!("different-call")),
            ("/toolCall", json!({"rawInput": {"path": "/generated"}})),
            ("/options/0/kind", json!("allow_always")),
            ("/options/1/optionId", json!("allow-once")),
        ] {
            let mut unexpected = params.clone();
            *unexpected.pointer_mut(path).unwrap() = altered;
            assert!(!is_expected(
                SESSION,
                &prompt_id,
                &id,
                &method,
                Some(&unexpected)
            ));
        }
        let mut added = params;
        added["toolCall"]["rawInput"] = json!({});
        assert!(!is_expected(
            SESSION,
            &prompt_id,
            &id,
            &method,
            Some(&added)
        ));
    }

    #[test]
    fn correlates_selected_and_cancelled_outcomes() {
        for decision in [
            FixturePermissionDecision::AllowOnce,
            FixturePermissionDecision::Deny,
            FixturePermissionDecision::Cancelled,
        ] {
            let id = RequestId::String(RPC_ID.into());
            assert_eq!(parse_response(Some(response(id, decision))), Some(decision));
            assert_eq!(
                parse_response(Some(response(RequestId::Number(123.into()), decision))),
                None
            );
        }
        assert_eq!(
            parse_response(Some(Frame::Success {
                id: RequestId::String(RPC_ID.into()),
                result: json!({"outcome": {"outcome": "selected", "optionId": "allow-always"}}),
            })),
            None
        );
    }
}
