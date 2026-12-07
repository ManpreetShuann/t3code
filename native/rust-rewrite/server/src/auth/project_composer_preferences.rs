//! Per-thread preferences for the synthetic ACP composer, not a provider switch.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::Response,
    routing::get,
};
use tokio::sync::Semaphore;
use uuid::{Uuid, Variant, Version};

use super::{
    ActiveThreads, BrowserAuth, Failure, MAX_BODY_TIME, authorize_chat, authorize_generated,
    authorized, generated_read_failure, no_store, store_request,
};
use crate::native_project_store::ComposerPreferences;

const PATH: &str = "/api/native-projects/threads/{thread_id}/composer-preferences";
const BODY_LIMIT: usize = 128;

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(read).head(refuse_head).put(save))
}

pub(super) fn generated_routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(generated_read).head(refuse_generated_head))
}

async fn refuse_generated_head() -> Response {
    no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]))
}

async fn generated_read(
    State(auth): State<BrowserAuth>,
    Path(thread): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (generated, owner) = match authorize_generated(&auth, &headers) {
        Ok(scope) => scope,
        Err(error) => return error.response(),
    };
    if uri.query().is_some() || !valid_thread(&thread) {
        return Failure::Invalid.response();
    }
    let Ok(thread) = Uuid::try_parse(&thread) else {
        return Failure::Invalid.response();
    };
    // The actor owns the exact frozen allowlist. No legacy preference row is
    // read or written; options in this mode are intentionally fixed.
    let result = generated.actor.first(thread).await;
    if !authorize_generated(&auth, &headers).is_ok_and(|(_, current)| current == owner) {
        return Failure::Unauthorized.response();
    }
    match result {
        Ok(_) => no_store(Json(ComposerPreferences::default())),
        Err(error) => generated_read_failure(error).response(),
    }
}

async fn refuse_head() -> Response {
    no_store((
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "GET, PUT")],
    ))
}

fn valid_thread(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

async fn read(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    Path(thread): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let access = match authorize_chat(&auth, &headers, true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    if uri.query().is_some() || !valid_thread(&thread) {
        return Failure::Invalid.response();
    }
    let read = store_request(access, move |store| store.composer_preferences(&thread));
    match tokio::time::timeout(MAX_BODY_TIME, read).await {
        Ok(response) => response,
        // The shared semaphore still belongs to the blocking task.
        Err(_) => Failure::Timeout.response(),
    }
}

async fn save(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    Extension(threads): Extension<Arc<ActiveThreads>>,
    Path(thread): Path<String>,
    mut request: Request,
) -> Response {
    let (store, permit) = match authorize_chat(&auth, request.headers(), true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    if request.uri().query().is_some() || !valid_thread(&thread) {
        return Failure::Invalid.response();
    }
    let headers = request.headers().clone();
    DefaultBodyLimit::max(BODY_LIMIT).apply(&mut request);
    let preferences = match tokio::time::timeout(
        MAX_BODY_TIME,
        Json::<ComposerPreferences>::from_request(request, &()),
    )
    .await
    {
        Ok(Ok(Json(preferences))) => preferences,
        Ok(Err(error)) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return Failure::Oversize.response();
        }
        Ok(Err(_)) => return Failure::Invalid.response(),
        Err(_) => return Failure::Timeout.response(),
    };
    if let Err(error) = authorized(&auth, &headers, true) {
        return error.response();
    }
    // Share the turn lane, so a late preference mutation cannot race an
    // active prompt on the same thread. Archive itself remains transaction-
    // guarded by the store, even if it starts between body read and save.
    let pending = match threads.start(thread.clone()) {
        Ok(pending) => pending,
        Err(error) => return error.response(),
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let _pending = pending;
        store.save_composer_preferences(&thread, preferences)
    })
    .await
    {
        Ok(Ok(())) => no_store(StatusCode::NO_CONTENT),
        Ok(Err(error)) => Failure::Store(error).response(),
        Err(_) => Failure::Busy.response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn typed_wire_only_accepts_real_fixture_choices() {
        assert_eq!(
            serde_json::to_value(ComposerPreferences::default()).unwrap(),
            json!({"profile":"current-new","model":"alternate"})
        );
        for profile in ["current-new", "legacy-load", "current-resume"] {
            for model in ["alternate", "baseline"] {
                let wire = json!({"profile":profile,"model":model});
                let parsed: ComposerPreferences = serde_json::from_value(wire.clone()).unwrap();
                assert_eq!(serde_json::to_value(parsed).unwrap(), wire);
            }
        }
        for invalid in [
            r#"{"profile":"current-new"}"#,
            r#"{"model":"alternate"}"#,
            r#"{"profile":"CurrentNew","model":"alternate"}"#,
            r#"{"profile":"current-new","model":"custom-provider"}"#,
            r#"{"profile":"current-new","model":"alternate","model":"baseline"}"#,
            r#"{"profile":"current-new","model":"alternate","mode":"unsafe"}"#,
        ] {
            assert!(
                serde_json::from_str::<ComposerPreferences>(invalid).is_err(),
                "{invalid}"
            );
        }
    }
}
