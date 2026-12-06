//! Explicitly saved, unsent draft text for the synthetic ACP composer.
//! Nothing in these routes sends prompts or changes transcript history.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::Response,
    routing::{get, post},
};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::{Uuid, Variant, Version};

use super::{
    ActiveThreads, BrowserAuth, Failure, MAX_BODY_TIME, PendingTurn, authorize_chat, authorized,
    no_store, store_request,
};
use crate::native_project_store::{ComposerDraft, ProjectStore};

const PATH: &str = "/api/native-projects/threads/{thread_id}/composer-draft";
const CLEAR_PATH: &str = "/api/native-projects/threads/{thread_id}/composer-draft/clear";
const SAVE_BODY_LIMIT: usize = 4096;
const CLEAR_BODY_LIMIT: usize = 128;

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route(PATH, get(read).head(refuse_head).put(save))
        .route(CLEAR_PATH, post(clear))
}

async fn refuse_head() -> Response {
    no_store((
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "GET, PUT")],
    ))
}

#[derive(Serialize)]
struct DraftValue {
    draft: Option<ComposerDraft>,
}

fn explicit_revision<'de, D: Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    // A nullable revision must be provided explicitly; omission is not an
    // implicit "assume absent" CAS. The store validates UUIDs and equality.
    Option::<String>::deserialize(input)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaveDraft {
    #[serde(deserialize_with = "explicit_revision")]
    expected_revision: Option<String>,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClearDraft {
    #[serde(deserialize_with = "explicit_revision")]
    expected_revision: Option<String>,
}

fn valid_thread(thread: &str) -> bool {
    thread.len() == 36
        && Uuid::try_parse(thread).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == thread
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
    let get = store_request(access, move |store| {
        store
            .composer_draft(&thread)
            .map(|draft| DraftValue { draft })
    });
    match tokio::time::timeout(MAX_BODY_TIME, get).await {
        Ok(response) => response,
        Err(_) => Failure::Timeout.response(),
    }
}

struct WriteAccess<T> {
    store: Arc<ProjectStore>,
    permit: OwnedSemaphorePermit,
    pending: PendingTurn,
    input: T,
}

async fn mutation<T: DeserializeOwned>(
    auth: &BrowserAuth,
    slots: Arc<Semaphore>,
    threads: &Arc<ActiveThreads>,
    thread: &str,
    mut request: Request,
    body_limit: usize,
) -> Result<WriteAccess<T>, Failure> {
    let (store, permit) = authorize_chat(auth, request.headers(), true, slots)?;
    if request.uri().query().is_some() || !valid_thread(thread) {
        return Err(Failure::Invalid);
    }
    let headers = request.headers().clone();
    DefaultBodyLimit::max(body_limit).apply(&mut request);
    let input =
        match tokio::time::timeout(MAX_BODY_TIME, Json::<T>::from_request(request, &())).await {
            Ok(Ok(Json(input))) => input,
            Ok(Err(error)) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                return Err(Failure::Oversize);
            }
            Ok(Err(_)) => return Err(Failure::Invalid),
            Err(_) => return Err(Failure::Timeout),
        };
    authorized(auth, &headers, true)?;
    let pending = Arc::clone(threads).start(thread.to_owned())?;
    Ok(WriteAccess {
        store,
        permit,
        pending,
        input,
    })
}

async fn save(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    Extension(threads): Extension<Arc<ActiveThreads>>,
    Path(thread): Path<String>,
    request: Request,
) -> Response {
    let WriteAccess {
        store,
        permit,
        pending,
        input,
    } = match mutation::<SaveDraft>(&auth, slots, &threads, &thread, request, SAVE_BODY_LIMIT).await
    {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    match tokio::task::spawn_blocking(move || {
        let (_permit, _pending) = (permit, pending);
        store.save_composer_draft(&thread, input.expected_revision.as_deref(), &input.text)
    })
    .await
    {
        Ok(Ok(draft)) => no_store(Json(DraftValue { draft: Some(draft) })),
        Ok(Err(error)) => Failure::Store(error).response(),
        Err(_) => Failure::Busy.response(),
    }
}

async fn clear(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    Extension(threads): Extension<Arc<ActiveThreads>>,
    Path(thread): Path<String>,
    request: Request,
) -> Response {
    let WriteAccess {
        store,
        permit,
        pending,
        input,
    } = match mutation::<ClearDraft>(&auth, slots, &threads, &thread, request, CLEAR_BODY_LIMIT)
        .await
    {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    match tokio::task::spawn_blocking(move || {
        let (_permit, _pending) = (permit, pending);
        store.clear_composer_draft(&thread, input.expected_revision.as_deref())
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
    fn accepts_explicit_null_and_preserves_literal_draft_text() {
        let parsed: SaveDraft =
            serde_json::from_str(r#"{"text":"  sample\n\t","expectedRevision":null}"#).unwrap();
        assert!(parsed.expected_revision.is_none());
        assert_eq!(parsed.text, "  sample\n\t");
        assert!(
            serde_json::from_str::<ClearDraft>(r#"{"expectedRevision":null}"#)
                .unwrap()
                .expected_revision
                .is_none()
        );
        assert_eq!(
            serde_json::to_value(DraftValue { draft: None }).unwrap(),
            json!({"draft":null})
        );
    }

    #[test]
    fn missing_duplicate_and_unknown_cas_fields_fail_closed() {
        for invalid in [
            r#"{"text":"draft"}"#,
            r#"{"expectedRevision":null}"#,
            r#"{"text":"x","text":"y","expectedRevision":null}"#,
            r#"{"text":"x","expectedRevision":null,"expectedRevision":null}"#,
            r#"{"text":"x","expectedRevision":null,"send":true}"#,
        ] {
            assert!(serde_json::from_str::<SaveDraft>(invalid).is_err());
        }
        for invalid in [
            r#"{}"#,
            r#"{"expectedRevision":null,"expectedRevision":null}"#,
            r#"{"expectedRevision":null,"text":"must not be here"}"#,
        ] {
            assert!(serde_json::from_str::<ClearDraft>(invalid).is_err());
        }
    }
}
