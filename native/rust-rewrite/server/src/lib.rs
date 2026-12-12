#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod acp_canary_leaf;
pub mod acp_catalog;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod acp_cgroup_counters;
pub mod acp_instance_draft;
pub mod acp_instance_store;
pub mod acp_launch_contract;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod acp_linux_host_preflight;
pub mod acp_option_update;
pub mod acp_owned_stdio;
pub mod acp_provider_adapter;
pub mod acp_registry_settings;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod acp_sealed_artifact;
pub mod acp_text_session;
pub mod acp_transport;
pub mod auth;
pub mod bitbucket_server_merge_checks;
#[cfg(all(unix, feature = "private-first-message-fixture"))]
#[doc(hidden)]
pub mod developer_first_message_fixture;
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[doc(hidden)]
pub mod developer_phased_renderer;
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
mod phase_demo_peer;
pub mod fixture_acp_peer;
mod fixture_acp_permission;
pub mod git_diff_summary;
pub mod git_index_inventory;
pub mod git_local_probe;
pub mod git_patch_preview;
pub mod git_refs;
pub mod git_review;
pub mod git_numstat;
pub mod git_status;
pub mod http_routes;
pub mod jira_issue_status;
pub mod keybinding_config;
pub mod lifecycle_fixture;
pub mod linked_git_index;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod local_workspace;
pub mod native_project_store;
mod preview_wire_peer;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod renderer_static;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod retained_preview_transcript;
pub mod services;
pub mod settings_client_patch;
pub mod settings_read_fixture;
pub mod workspace_tree;

use std::{fs, io, path::Path};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;
use t3_native_protocol::{DESKTOP_READINESS_PATH, ENVIRONMENT_PATH, EnvironmentDescriptor};
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub descriptor: EnvironmentDescriptor,
    pub readiness_secret: Option<std::sync::Arc<str>>,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(ENVIRONMENT_PATH, get(environment))
        .route(DESKTOP_READINESS_PATH, get(readiness))
        .with_state(state)
}

async fn environment(State(state): State<AppState>) -> Json<EnvironmentDescriptor> {
    Json(state.descriptor)
}

#[derive(Deserialize)]
struct ReadinessQuery {
    challenge: Option<String>,
}

async fn readiness(
    State(state): State<AppState>,
    query: Result<Query<ReadinessQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let (
        Some(secret),
        Ok(Query(ReadinessQuery {
            challenge: Some(challenge),
        })),
    ) = (state.readiness_secret, query)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if challenge.is_empty() || challenge.encode_utf16().count() > 128 {
        return StatusCode::NOT_FOUND.into_response();
    }

    let mut hmac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts all key lengths");
    hmac.update(b"t3-desktop-readiness:");
    hmac.update(challenge.as_bytes());
    (
        [(header::CACHE_CONTROL, "no-store")],
        hex::encode(hmac.finalize().into_bytes()),
    )
        .into_response()
}

pub fn load_or_create_identity(state_dir: &Path) -> io::Result<Uuid> {
    fs::create_dir_all(state_dir)?;
    let path = state_dir.join("environment-id");
    match read_identity(&path) {
        Ok(id) => return Ok(id),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let id = Uuid::new_v4();
    let pending = state_dir.join(format!(".environment-id-{id}"));
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pending)?;
    let publish = (|| {
        writeln!(file, "{id}")?;
        file.sync_all()?;
        fs::hard_link(&pending, &path)
    })();
    drop(file);
    let _ = fs::remove_file(&pending);
    match publish {
        Ok(()) => Ok(id),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => read_identity(&path),
        Err(error) => Err(error),
    }
}

fn read_identity(path: &Path) -> io::Result<Uuid> {
    let id = fs::read_to_string(path)?;
    id.trim().parse().map_err(io::Error::other)
}
