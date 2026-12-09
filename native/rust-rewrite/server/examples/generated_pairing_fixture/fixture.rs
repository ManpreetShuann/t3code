use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use t3_native_protocol::{AuthDescriptor, BrowserSession, SessionState, SessionStatus};
use t3_native_server::services::orch_engine::{
    bound_acp_original_projects::read_bound_acp_original_projects,
    bound_acp_owned_store::BoundAcpOwnedStore,
    ids::{ProviderInstanceId, Timestamp},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

mod local_paired_session_http;
mod local_paired_session_sqlite;
#[path = "../../src/auth/local_pairing_sqlite.rs"]
mod local_pairing_sqlite;
mod local_pairing_wire;

use local_paired_session_http::{GuestProof, OwnerProof, Reply, guest_post, owner_post};
use local_paired_session_sqlite::{PairedFixtureEpoch, PairedFixtureStore};
use local_pairing_sqlite::LocalPairingOwner;

const OWNER_BOOT: &str = "/__fixture/owner-session";
const OWNER_ISSUE: &str = "/api/auth/pairing-token";
const OWNER_REVOKE: &str = "/api/auth/pairing-links/revoke";
const GUEST_REDEEM: &str = "/api/auth/browser-session";
const SESSION: &str = "/api/auth/session";
const PROJECTS: &str = "/api/projects";
const READ: &[&str] = &["orchestration:read"];
const OWNER: &[&str] = &["access:write", "orchestration:read"];
const FIXTURE_DURATION: Duration = Duration::from_secs(15 * 60);

struct App {
    authority: String,
    origin: String,
    owner_cookie: String,
    paired_cookie: String,
    epoch: PairedFixtureEpoch,
    deadline: Instant,
    db: Mutex<Db>,
}

struct Db {
    pairing: Connection,
    project: BoundAcpOwnedStore,
    boot_digest: Option<[u8; 32]>,
    owner_digest: Option<[u8; 32]>,
}

enum Presented<'a> {
    Absent,
    Owner(&'a str),
    Paired(&'a str),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BootBody {
    credential: String,
}

pub(super) async fn run() -> io::Result<()> {
    let proof = std::env::var("T3_NATIVE_PAIRING_OWNER_PROOF").map_err(|_| refused())?;
    if !valid_proof(&proof) {
        return Err(refused());
    }
    let boot_digest = digest(b"generated owner bootstrap", &proof);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let environment = Uuid::new_v4();
    let now = wall_now();
    let epoch = PairedFixtureEpoch {
        environment,
        owner_epoch: Uuid::new_v4(),
        owner_deadline_unix: now + FIXTURE_DURATION.as_secs() as i64,
    };
    let mut pairing = Connection::open_in_memory().map_err(|_| refused())?;
    PairedFixtureStore::open(&mut pairing, epoch, now).map_err(|_| refused())?;
    let project = BoundAcpOwnedStore::new(
        ProviderInstanceId::new("generated-pairing-dormant"),
        Timestamp::now(),
    )
    .map_err(|_| refused())?;
    // Verify that this is a genuine original-format store before advertising.
    read_bound_acp_original_projects(&project).map_err(|_| refused())?;
    let origin = format!("http://{address}");
    let app = Arc::new(App {
        authority: address.to_string(),
        origin: origin.clone(),
        owner_cookie: format!("t3_native_owner_{}", environment.simple()),
        paired_cookie: format!("t3_native_pair_{}", environment.simple()),
        epoch,
        deadline: Instant::now() + FIXTURE_DURATION,
        db: Mutex::new(Db {
            boot_digest: Some(boot_digest),
            owner_digest: None,
            pairing,
            project,
        }),
    });
    let router = Router::new().fallback(handle).with_state(app);
    println!("{}", json!({"event":"ready","origin":origin}));
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = tokio::time::sleep(FIXTURE_DURATION) => {}
            }
        })
        .await
}

async fn handle(State(app): State<Arc<App>>, request: Request) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let post = match path.as_str() {
        OWNER_BOOT | OWNER_ISSUE | OWNER_REVOKE | GUEST_REDEEM => true,
        SESSION | PROJECTS => false,
        _ => return failure(StatusCode::NOT_FOUND),
    };
    if method != if post { Method::POST } else { Method::GET } {
        return failure(StatusCode::METHOD_NOT_ALLOWED);
    }
    if request.uri().query().is_some()
        || request.uri().authority().is_some()
        || request.uri().scheme().is_some()
        || !headers_allowed(request.headers(), &app, post)
        || Instant::now() >= app.deadline
    {
        return failure(StatusCode::FORBIDDEN);
    }
    let headers = request.headers().clone();
    let Some(presented) = presented(&headers, &app) else {
        return failure(StatusCode::FORBIDDEN);
    };
    if !matches!(
        (path.as_str(), &presented),
        (OWNER_BOOT | GUEST_REDEEM, Presented::Absent)
            | (OWNER_ISSUE | OWNER_REVOKE, Presented::Owner(_))
            | (SESSION, _)
            | (PROJECTS, Presented::Paired(_))
    ) {
        return failure(StatusCode::UNAUTHORIZED);
    }
    if path == PROJECTS
        && unique_header_named(&headers, "x-t3-orchestration-protocol") != Some(Some("2"))
    {
        return failure(StatusCode::UPGRADE_REQUIRED);
    }
    if post && unique_header(&headers, header::CONTENT_TYPE) != Some(Some("application/json")) {
        return failure(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let Ok(Ok(bytes)) = tokio::time::timeout(
        Duration::from_secs(2),
        to_bytes(
            request.into_body(),
            if post {
                local_pairing_wire::MAX_BODY
            } else {
                0
            },
        ),
    )
    .await
    else {
        return failure(StatusCode::BAD_REQUEST);
    };
    if !post && !bytes.is_empty() {
        return failure(StatusCode::BAD_REQUEST);
    }
    dispatch(&app, &path, presented, &bytes)
}

fn dispatch(app: &App, path: &str, presented: Presented<'_>, body: &[u8]) -> Response {
    let Ok(mut db) = app.db.lock() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE);
    };
    let now = wall_now();
    if Instant::now() >= app.deadline || now >= app.epoch.owner_deadline_unix {
        return failure(StatusCode::FORBIDDEN);
    }
    if path == OWNER_BOOT {
        if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
            return failure(StatusCode::BAD_REQUEST);
        }
        let Ok(input) = serde_json::from_slice::<BootBody>(body) else {
            return failure(StatusCode::BAD_REQUEST);
        };
        let Some(expected) = db.boot_digest else {
            return failure(StatusCode::UNAUTHORIZED);
        };
        if !valid_proof(&input.credential)
            || !equal(
                &expected,
                &digest(b"generated owner bootstrap", &input.credential),
            )
        {
            return failure(StatusCode::UNAUTHORIZED);
        }
        let (Some(cookie), Some(session)) = (
            fresh_cookie(),
            session(OWNER, app.epoch.owner_deadline_unix),
        ) else {
            return failure(StatusCode::SERVICE_UNAVAILABLE);
        };
        db.boot_digest = None;
        db.owner_digest = Some(digest(b"generated owner cookie", &cookie));
        let max_age = app.epoch.owner_deadline_unix - now;
        return with_cookie(
            private_json(StatusCode::OK, session),
            &format!(
                "{}={cookie}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}",
                app.owner_cookie
            ),
        );
    }
    let owner_live = db.owner_digest.is_some();
    let checked_owner = match presented {
        Presented::Owner(raw) => db
            .owner_digest
            .as_ref()
            .is_some_and(|expected| equal(expected, &digest(b"generated owner cookie", raw))),
        _ => false,
    };
    if path == SESSION && matches!(presented, Presented::Absent) {
        return state_reply(app, None);
    }
    if !owner_live {
        return failure(StatusCode::UNAUTHORIZED);
    }
    let Ok(mut store) = PairedFixtureStore::resume(&mut db.pairing, app.epoch, now) else {
        return failure(StatusCode::SERVICE_UNAVAILABLE);
    };
    match (path, presented) {
        (OWNER_ISSUE | OWNER_REVOKE, Presented::Owner(_)) if checked_owner => {
            let owner = LocalPairingOwner {
                scopes: OWNER,
                policy_permits_local_pairing: true,
            };
            wire_reply(
                OwnerProof::after_exact_owner_check(&owner)
                    .and_then(|proof| owner_post(path, body, proof, &mut store, now)),
            )
        }
        (GUEST_REDEEM, Presented::Absent) => wire_reply(
            GuestProof::after_exact_guest_check(true, &app.paired_cookie, &app.owner_cookie)
                .and_then(|proof| guest_post(path, body, proof, &mut store, now)),
        ),
        (SESSION, Presented::Owner(_)) if checked_owner => state_reply(
            app,
            Some((
                OWNER,
                app.epoch.owner_epoch,
                app.epoch.owner_deadline_unix,
                &app.owner_cookie,
            )),
        ),
        (SESSION | PROJECTS, Presented::Paired(raw)) => match store.lookup_read(raw, true, now) {
            Ok(Some(paired)) if path == SESSION => state_reply(
                app,
                Some((READ, paired.id, paired.expires_at_unix, &app.paired_cookie)),
            ),
            Ok(Some(_)) => match read_bound_acp_original_projects(&db.project) {
                Ok(projects) => private_json(StatusCode::OK, projects),
                Err(_) => failure(StatusCode::SERVICE_UNAVAILABLE),
            },
            Ok(None) => failure(StatusCode::UNAUTHORIZED),
            Err(_) => failure(StatusCode::SERVICE_UNAVAILABLE),
        },
        _ => failure(StatusCode::UNAUTHORIZED),
    }
}

fn headers_allowed(headers: &HeaderMap, app: &App, post: bool) -> bool {
    if unique_header(headers, header::HOST) != Some(Some(app.authority.as_str()))
        || headers.keys().any(|key| {
            let text = key.as_str();
            text.starts_with("x-forwarded-")
                || matches!(
                    text,
                    "authorization" | "proxy-authorization" | "dpop" | "forwarded" | "x-real-ip"
                )
        })
    {
        return false;
    }
    let origin = unique_header(headers, header::ORIGIN);
    let fetch_site = unique_header_named(headers, "sec-fetch-site");
    match (origin, fetch_site) {
        (Some(Some(origin)), Some(None | Some("same-origin"))) => origin == app.origin,
        (Some(None), Some(Some("same-origin"))) => !post,
        _ => false,
    }
}

fn presented<'a>(headers: &'a HeaderMap, app: &App) -> Option<Presented<'a>> {
    let Some(raw) = unique_header(headers, header::COOKIE)? else {
        return Some(Presented::Absent);
    };
    if raw.len() > 2048 {
        return None;
    }
    // A fixture uses a clean cookie jar; refuse mixed, duplicate and invalid
    // presented cookies rather than considering them a fresh guest.
    let (name, cookie) = raw.split_once('=')?;
    if !valid_cookie(cookie) {
        return None;
    }
    if name == app.owner_cookie {
        Some(Presented::Owner(cookie))
    } else if name == app.paired_cookie {
        Some(Presented::Paired(cookie))
    } else {
        None
    }
}

fn unique_header(headers: &HeaderMap, name: header::HeaderName) -> Option<Option<&str>> {
    let mut all = headers.get_all(name).iter();
    let Some(first) = all.next() else {
        return Some(None);
    };
    if all.next().is_some() {
        return None;
    }
    Some(Some(first.to_str().ok()?))
}

fn unique_header_named<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<Option<&'a str>> {
    unique_header(headers, header::HeaderName::from_static(name))
}

fn wall_now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

fn refused() -> io::Error {
    io::Error::other("generated pairing fixture refused")
}

fn valid_proof(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_cookie(raw: &str) -> bool {
    if raw.len() != 43 {
        return false;
    }
    URL_SAFE_NO_PAD
        .decode(raw)
        .is_ok_and(|bytes| bytes.len() == 32 && URL_SAFE_NO_PAD.encode(bytes) == raw)
}

fn fresh_cookie() -> Option<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

fn digest(domain: &[u8], secret: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update([0]);
    hash.update(secret.as_bytes());
    hash.finalize().into()
}

fn equal(first: &[u8; 32], second: &[u8; 32]) -> bool {
    first.ct_eq(second).into()
}

fn session(scopes: &'static [&'static str], expires: i64) -> Option<BrowserSession> {
    Some(BrowserSession {
        authenticated: true,
        scopes,
        permissions: scopes,
        session_method: "browser-session-cookie",
        expires_at: OffsetDateTime::from_unix_timestamp(expires)
            .ok()?
            .format(&Rfc3339)
            .ok()?,
    })
}

fn state_reply(app: &App, checked: Option<(&'static [&'static str], Uuid, i64, &str)>) -> Response {
    let (session_id, session, name) = match checked {
        Some((scopes, id, expires, name)) => {
            let Some(session) = session(scopes, expires) else {
                return failure(StatusCode::SERVICE_UNAVAILABLE);
            };
            (Some(id.to_string()), SessionStatus::SignedIn(session), name)
        }
        None => (
            None,
            SessionStatus::SignedOut {
                authenticated: false,
            },
            app.paired_cookie.as_str(),
        ),
    };
    private_json(
        StatusCode::OK,
        SessionState {
            auth: AuthDescriptor {
                policy: "desktop-managed-local",
                bootstrap_methods: &[],
                session_methods: &["browser-session-cookie"],
                session_cookie_name: name.to_owned(),
            },
            session_id,
            session,
        },
    )
}

fn private_json<T: serde::Serialize>(status: StatusCode, body: T) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn failure(status: StatusCode) -> Response {
    let body: Value = match status {
        StatusCode::UNAUTHORIZED => {
            json!({"_tag":"EnvironmentAuthInvalidError","code":"auth_invalid","reason":"invalid_credential","traceId":Uuid::new_v4().to_string()})
        }
        StatusCode::FORBIDDEN => {
            json!({"_tag":"EnvironmentHttpForbiddenError","message":"Generated pairing request refused."})
        }
        StatusCode::UPGRADE_REQUIRED => {
            json!({"code":"orchestration_protocol_incompatible","message":"Orchestration protocol 2 is required.","orchestrationProtocolVersion":2})
        }
        _ => json!({"message":"Generated pairing request not available."}),
    };
    private_json(status, body)
}

fn with_cookie(mut response: Response, value: &str) -> Response {
    let Ok(mut header_value) = HeaderValue::from_str(value) else {
        return failure(StatusCode::SERVICE_UNAVAILABLE);
    };
    header_value.set_sensitive(true);
    response
        .headers_mut()
        .append(header::SET_COOKIE, header_value);
    response
}

fn wire_reply(reply: Option<Reply>) -> Response {
    let Some(reply) = reply else {
        return failure(StatusCode::FORBIDDEN);
    };
    let Ok(status) = StatusCode::from_u16(reply.status) else {
        return failure(StatusCode::SERVICE_UNAVAILABLE);
    };
    let response = private_json(status, reply.body);
    match reply.set_cookie {
        Some(value) => with_cookie(response, &value),
        None => response,
    }
}
