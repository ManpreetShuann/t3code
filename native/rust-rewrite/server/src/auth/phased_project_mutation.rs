//! Original empty-project deletion and title update on the admitted ClientCreate SQLite owner.
//! Never falls back to the separate workspace catalog or activates a provider.
use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{StatusCode, header},
    response::Response,
    routing::post,
};
use serde::Deserialize;
use serde_json::json;
use uuid::{Uuid, Variant, Version};

use super::{
    BrowserAuth, EventShellLane, authenticated_session, denied, event_phase_is_current, no_store,
    resolve_event_lane, unique_header,
};
use crate::services::orch_engine::{
    dormant_shell_owner::dormant_project_delete::EmptyProjectDeleteError,
    ids::{CommandId, ProjectId},
};

const PATH: &str = "/api/projects/mutate";
const MAX_BODY: usize = 4 * 1024;
const LIMIT: Duration = Duration::from_secs(4);

#[derive(Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase", deny_unknown_fields)]
enum Mutation {
    #[serde(rename = "project.delete")]
    Delete {
        project_id: ProjectId,
        command_id: CommandId,
        // Pinned optional boolean. Empty-only deletion has the same effect either way.
        #[serde(default, rename = "force")]
        _force: bool,
    },
    #[serde(rename = "project.update")]
    UpdateTitle {
        project_id: ProjectId,
        command_id: CommandId,
        title: String,
    },
}

impl Mutation {
    fn identity(&self) -> (&ProjectId, &CommandId) {
        match self {
            Self::Delete {
                project_id,
                command_id,
                ..
            }
            | Self::UpdateTitle {
                project_id,
                command_id,
                ..
            } => (project_id, command_id),
        }
    }
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, post(mutate_project))
}

async fn mutate_project(State(auth): State<BrowserAuth>, request: Request) -> Response {
    let headers = request.headers();
    if request.uri().scheme().is_some()
        || request.uri().authority().is_some()
        || !auth.local_request(headers)
        || unique_header(headers, header::ORIGIN) != Some(Some(auth.shared.origin.as_str()))
        || headers
            .keys()
            .any(|name| name.as_str() == "forwarded" || name.as_str().starts_with("x-forwarded-"))
    {
        return no_store(StatusCode::FORBIDDEN);
    }
    if headers.contains_key(header::AUTHORIZATION)
        || headers.contains_key("dpop")
        || headers.get_all(header::COOKIE).iter().count() > 1
    {
        return denied();
    }
    let Some(outer) = auth
        .project_rpc_event_shell
        .as_ref()
        .filter(|lane| matches!(lane.as_ref(), EventShellLane::Phased(_)))
    else {
        return no_store(StatusCode::NOT_FOUND);
    };
    let (session_id, expiry, phase) = {
        let Ok(state) = auth.shared.state.lock() else {
            return failed();
        };
        let Some(session) =
            authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
                .filter(|session| outer.allowed_session(session))
        else {
            return denied();
        };
        let Some(phase) = resolve_event_lane(outer, &state) else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        (session.id, session.deadline, phase)
    };
    let EventShellLane::ClientCreate(lane) = phase.as_ref() else {
        return no_store(StatusCode::NOT_FOUND);
    };
    if request.uri().path() != PATH || request.uri().query().is_some() {
        return invalid();
    }
    let live = {
        let shared = auth.shared.clone();
        let outer = outer.clone();
        let phase = phase.clone();
        move || {
            shared.state.lock().is_ok_and(|state| {
                event_phase_is_current(&state, &outer, &phase)
                    && state.session.as_ref().is_some_and(|session| {
                        session.id == session_id
                            && session.deadline == expiry
                            && expiry > Instant::now()
                            && phase.allowed_session(session)
                    })
            })
        }
    };
    let deadline = expiry.min(Instant::now() + LIMIT);
    let result = tokio::time::timeout_at(deadline.into(), async {
        let Ok(body) = to_bytes(request.into_body(), MAX_BODY).await else {
            return invalid();
        };
        let Ok(input) = serde_json::from_slice::<Mutation>(&body) else {
            return invalid();
        };
        let (project, command) = input.identity();
        let command_text = command.as_str();
        if project.as_str() != outer.project_id()
            || project != &lane.scope().project
            || command_text.len() != 36
            || !Uuid::parse_str(command_text).is_ok_and(|id| {
                id.to_string() == command_text
                    && (matches!(input, Mutation::Delete { .. })
                        || (id.get_variant() == Variant::RFC4122
                            && id.get_version() == Some(Version::Random)))
            })
        {
            return invalid();
        }
        if !live() {
            return denied();
        }
        match input {
            Mutation::Delete {
                project_id,
                command_id,
                ..
            } => match lane.delete_project(project_id, command_id, deadline).await {
                Ok(receipt) => no_store(Json(receipt.project)),
                Err(EmptyProjectDeleteError::NotEmpty | EmptyProjectDeleteError::Refused) => {
                    invalid()
                }
            },
            Mutation::UpdateTitle {
                project_id,
                command_id,
                title,
            } => {
                if command_id == lane.scope().command || command_id == lane.scope().launch_command {
                    return invalid();
                }
                match lane
                    .update_project_title(
                        project_id,
                        command_id,
                        title,
                        deadline,
                        Box::new(live.clone()),
                    )
                    .await
                {
                    Ok(receipt) => no_store(Json(receipt.project)),
                    Err(_) => invalid(),
                }
            }
        }
    })
    .await;
    if !live() {
        return denied();
    }
    result.unwrap_or_else(|_| no_store(StatusCode::REQUEST_TIMEOUT))
}

fn invalid() -> Response {
    no_store((
        StatusCode::BAD_REQUEST,
        Json(json!({
            "_tag": "EnvironmentRequestInvalidError", "code": "invalid_request",
            "reason": "invalid_command", "traceId": Uuid::new_v4().to_string(),
        })),
    ))
}

fn failed() -> Response {
    no_store((
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "_tag": "EnvironmentInternalError", "code": "internal_error",
            "reason": "project_mutation_failed", "traceId": Uuid::new_v4().to_string(),
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_mutation_parser_keeps_delete_and_accepts_only_title_update() {
        let delete = r#"{"type":"project.delete","projectId":"project","commandId":"command"}"#;
        for body in [delete.into(), delete.replace('}', ",\"force\":true}")] {
            assert!(matches!(
                serde_json::from_str::<Mutation>(&body).unwrap(),
                Mutation::Delete { .. }
            ));
        }
        let update = delete
            .replace("project.delete", "project.update")
            .replace('}', ",\"title\":\"Renamed\"}");
        assert!(matches!(
            serde_json::from_str::<Mutation>(&update).unwrap(),
            Mutation::UpdateTitle { title, .. } if title == "Renamed"
        ));
        for bad in [
            update.replace('}', ",\"workspaceRoot\":\"/not-allowed\"}"),
            update.replace('}', ",\"title\":\"duplicate\"}"),
            update.replace('}', ",\"type\":\"project.delete\"}"),
            update.replace("\"Renamed\"", "null"),
            delete.replace("project.delete", "project.update"),
            delete.replace('}', ",\"title\":\"not-delete\"}"),
        ] {
            assert!(serde_json::from_str::<Mutation>(&bad).is_err(), "{bad}");
        }
    }
}
