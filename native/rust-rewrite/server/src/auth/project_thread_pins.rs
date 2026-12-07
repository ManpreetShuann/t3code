//! Private catalog pins, not the original WebSocket orchestration surface.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::Response,
    routing::get,
};
use serde::Deserialize;
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::{
    BrowserAuth, Failure, MAX_BODY_TIME, access, authorized, no_store, project_run_owner,
    store_request,
};
use crate::native_project_store::{ProjectStore, StoreError, ThreadPinCommand};

const PATH: &str = "/api/native-projects/thread-pins";
const BODY_LIMIT: usize = 1024;

#[derive(Deserialize)]
#[serde(untagged)]
enum PrivatePinCommand {
    Ordinary(ThreadPinCommand),
    Move(NativePinMove),
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase", deny_unknown_fields)]
enum NativePinMove {
    #[serde(rename = "native.thread.pin.move")]
    Move {
        command_id: String,
        project_id: String,
        thread_id: String,
        neighbor_thread_id: String,
        expected_sequence: u64,
    },
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(read).head(refuse_head).post(dispatch))
}

async fn refuse_head() -> Response {
    no_store((
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "GET, POST")],
    ))
}

fn same_session(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    owner: Uuid,
    write: bool,
) -> Result<(), Failure> {
    authorized(auth, headers, write)?;
    if project_run_owner(auth, headers)? != owner {
        return Err(Failure::Unauthorized);
    }
    Ok(())
}

async fn read(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let access = match access(&auth, &headers, &uri, false, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    let owner = match project_run_owner(&auth, &headers) {
        Ok(owner) => owner,
        Err(error) => return error.response(),
    };
    let read = store_request(access, ProjectStore::thread_pins);
    let response = match tokio::time::timeout(MAX_BODY_TIME, read).await {
        Ok(response) => response,
        Err(_) => return Failure::Timeout.response(),
    };
    match same_session(&auth, &headers, owner, false) {
        Ok(()) => response,
        Err(error) => error.response(),
    }
}

async fn dispatch(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    mut request: Request,
) -> Response {
    let (store, permit) = match access(&auth, request.headers(), request.uri(), true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    let headers = request.headers().clone();
    let owner = match project_run_owner(&auth, &headers) {
        Ok(owner) => owner,
        Err(error) => return error.response(),
    };
    let deadline = tokio::time::Instant::now() + MAX_BODY_TIME;
    DefaultBodyLimit::max(BODY_LIMIT).apply(&mut request);
    let command = match tokio::time::timeout_at(
        deadline,
        Json::<PrivatePinCommand>::from_request(request, &()),
    )
    .await
    {
        Ok(Ok(Json(command))) => command,
        Ok(Err(error)) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return Failure::Oversize.response();
        }
        Ok(Err(_)) => return Failure::Invalid.response(),
        Err(_) => return Failure::Timeout.response(),
    };
    if let Err(error) = same_session(&auth, &headers, owner, true) {
        return error.response();
    }
    if tokio::time::Instant::now() >= deadline {
        return Failure::Timeout.response();
    }
    let write = store_request((store, permit), move |store| {
        if tokio::time::Instant::now() >= deadline {
            return Err(StoreError::Storage);
        }
        match command {
            PrivatePinCommand::Ordinary(command) => store.dispatch_thread_pin(command),
            PrivatePinCommand::Move(NativePinMove::Move {
                command_id,
                project_id,
                thread_id,
                neighbor_thread_id,
                expected_sequence,
            }) => store.move_thread_pin(
                &command_id,
                &project_id,
                &thread_id,
                &neighbor_thread_id,
                expected_sequence,
            ),
        }
    });
    // A timed-out wait never promises to cancel a SQLite transaction that
    // already began. The identical command ID can recover its durable receipt.
    let response = match tokio::time::timeout_at(deadline, write).await {
        Ok(response) => response,
        Err(_) => return Failure::Timeout.response(),
    };
    match same_session(&auth, &headers, owner, true) {
        Ok(()) => response,
        Err(error) => error.response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_private_commands_accept_bounded_pin_operations_only() {
        let pin = r#"{"type":"thread.pin","commandId":"cmd","threadId":"thread","orderKey":"010"}"#;
        assert!(serde_json::from_str::<PrivatePinCommand>(pin).is_ok());
        let unpin = r#"{"type":"thread.unpin","commandId":"cmd","threadId":"thread"}"#;
        assert!(serde_json::from_str::<PrivatePinCommand>(unpin).is_ok());
        let movement = r#"{"type":"native.thread.pin.move","commandId":"cmd","projectId":"project","threadId":"source","neighborThreadId":"adjacent","expectedSequence":7}"#;
        assert!(matches!(
            serde_json::from_str::<PrivatePinCommand>(movement),
            Ok(PrivatePinCommand::Move(_))
        ));
        assert!(serde_json::from_str::<ThreadPinCommand>(movement).is_err());
        for malformed in [
            movement.replace(":7", ":null"),
            movement.replace(":7", r#":7,"expectedSequence":7"#),
            movement.replace(":7", r#":7,"unexpected":9"#),
            pin.replace(r#""010""#, "null"),
            pin.replace(
                r#""orderKey":"010""#,
                r#""orderKey":"010","orderKey":"020""#,
            ),
            pin.replace("thread.pin", "thread.unpin"),
            pin.replace("thread.pin", "thread.delete"),
            unpin.replace(r#""commandId":"cmd""#, r#""commandId":"cmd","branch":null"#),
        ] {
            assert!(serde_json::from_str::<PrivatePinCommand>(&malformed).is_err());
        }
    }
}
