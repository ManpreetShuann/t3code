//! Native catalog appearance preference only: no OS setting or catalog mutation.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::Response,
    routing::get,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use super::{BrowserAuth, Failure, MAX_BODY_TIME, access, authorized, no_store, store_request};
use crate::native_project_store::AppearancePreference;

const PATH: &str = "/api/native-projects/appearance";
const BODY_LIMIT: usize = 128;

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(read).head(refuse_head).put(save))
}

async fn refuse_head() -> Response {
    no_store((
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "GET, PUT")],
    ))
}

#[derive(Serialize)]
struct Preference {
    appearance: Option<AppearancePreference>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mutation {
    appearance: AppearancePreference,
}

async fn read(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let access = match access(&auth, &headers, &uri, true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    let read = store_request(access, |store| {
        store
            .appearance_preference()
            .map(|appearance| Preference { appearance })
    });
    match tokio::time::timeout(MAX_BODY_TIME, read).await {
        Ok(response) => response,
        // The shared slot stays with the blocking read until it actually exits.
        Err(_) => Failure::Timeout.response(),
    }
}

async fn save(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    mut request: Request,
) -> Response {
    let (store, permit) = match access(&auth, request.headers(), request.uri(), true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    let headers = request.headers().clone();
    DefaultBodyLimit::max(BODY_LIMIT).apply(&mut request);
    let appearance =
        match tokio::time::timeout(MAX_BODY_TIME, Json::<Mutation>::from_request(request, &()))
            .await
        {
            Ok(Ok(Json(input))) => input.appearance,
            Ok(Err(error)) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                return Failure::Oversize.response();
            }
            Ok(Err(_)) => return Failure::Invalid.response(),
            Err(_) => return Failure::Timeout.response(),
        };
    // A request whose session expired while it supplied a body cannot write.
    if let Err(error) = authorized(&auth, &headers, true) {
        return error.response();
    }
    match tokio::task::spawn_blocking(move || {
        // Keep the shared metadata slot until SQLite actually finishes.
        let _permit = permit;
        store.save_appearance_preference(appearance)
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
    use serde_json::{json, to_value};

    #[test]
    fn wire_shape_distinguishes_unset_preference_and_strict_write_modes() {
        assert_eq!(
            to_value(Preference { appearance: None }).unwrap(),
            json!({"appearance":null})
        );
        for (raw, mode) in [
            ("dark", AppearancePreference::Dark),
            ("light", AppearancePreference::Light),
            ("system", AppearancePreference::System),
        ] {
            let body = json!({"appearance":raw});
            let mutation = serde_json::from_value::<Mutation>(body.clone()).unwrap();
            assert_eq!(mutation.appearance, mode);
            assert_eq!(
                to_value(Preference {
                    appearance: Some(mode)
                })
                .unwrap(),
                body
            );
        }
        for invalid in [
            "{}",
            r#"{"appearance":null}"#,
            r#"{"appearance":"Dark"}"#,
            r#"{"appearance":"dark","appearance":"light"}"#,
            r#"{"appearance":"dark","other":1}"#,
            r#"{"appearance":"automatic"}"#,
        ] {
            assert!(
                serde_json::from_str::<Mutation>(invalid).is_err(),
                "{invalid}"
            );
        }
    }
}
