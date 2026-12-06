//! apps/server/src/device/ExpoApi.ts and EasDeviceHost.ts: cloud simulators
//! from Expo Simulators. Sessions bill the Expo account until they stop, so
//! every one is bounded and every one this server may have started is recorded
//! before Expo is asked to create it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use super::decode::SecretValue;
use super::errors::{self, OperationReason};
use super::http::{self, Request};
use super::hub::HostDevice;

const EXPO_GRAPHQL_URL: &str = "https://api.expo.dev/graphql";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Expo's own CLI waits this long once a worker picks the session up.
const START_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The documents the original's generated client prints for these operations.
const VIEWER: &str = "query T3ExpoViewer{meActor{__typename...on UserActor{username}...on Robot{firstName}accounts{name appsPaginated(first:100){edges{node{id fullName}}}}}}";
const CREATE_SESSION: &str = "mutation T3CreateEasSimulatorSession($input:CreateDeviceRunSessionInput!){deviceRunSession{createDeviceRunSession(deviceRunSessionInput:$input){id}}}";
const SESSION: &str = "query T3EasSimulatorSession($id:ID!){deviceRunSessions{byId(deviceRunSessionId:$id){id status remoteConfig{__typename...on AgentDeviceRunSessionRemoteConfig{agentDeviceRemoteSessionUrl agentDeviceRemoteSessionToken webPreviewToken previewApiUrl}}}}}";
const ACTIVE_SESSIONS: &str = "query T3ActiveEasSimulatorSessions($appId:String!$filter:DeviceRunSessionFilterInput){app{byId(appId:$appId){deviceRunSessionsPaginated(first:50 filter:$filter){edges{node{id status name}}}}}}";
const STOP_SESSION: &str = "mutation T3StopEasSimulatorSession($id:ID!){deviceRunSession{ensureDeviceRunSessionStopped(deviceRunSessionId:$id){id status}}}";

/// Where a credential came from, which its messages name.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Settings,
    Env,
    EasLogin,
}

impl Source {
    fn tag(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Env => "env",
            Self::EasLogin => "eas-login",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Settings => "The access token saved for this host",
            Self::Env => "EXPO_TOKEN",
            Self::EasLogin => "The eas login session",
        }
    }
}

/// One resolved Expo credential and the header it travels in.
#[derive(Clone, Debug)]
pub struct Credential {
    pub source: Source,
    header_name: &'static str,
    header_value: String,
}

/// `ExpoNotSignedInError`.
pub fn not_signed_in() -> Value {
    json!({
        "_tag": "ExpoNotSignedInError",
        "message": "No Expo credential on the server: save an access token for this host, set EXPO_TOKEN, or run `eas login`.",
    })
}

/// `ExpoInvalidCredentialError`.
fn invalid_credential(source: Source) -> Value {
    json!({
        "_tag": "ExpoInvalidCredentialError",
        "source": source.tag(),
        "message": format!("{} is not a usable Expo credential. Replace it.", source.name()),
    })
}

/// Expo credentials are printable ASCII. Anything else (the redacted
/// placeholder, a pasted newline) would fail inside fetch with the header
/// value in its message, so it is refused here.
fn printable_ascii(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn credential(source: Source, header: &'static str, value: &str) -> Result<Credential, Value> {
    if !printable_ascii(value) {
        return Err(invalid_credential(source));
    }
    Ok(Credential {
        source,
        header_name: header,
        header_value: if header == "authorization" {
            format!("Bearer {value}")
        } else {
            value.to_owned()
        },
    })
}

/// `resolveExpoCredential`: a token saved for the host, then `EXPO_TOKEN`,
/// then the `eas login` session.
pub fn resolve_credential(saved: &SecretValue) -> Result<Credential, Value> {
    let saved = match saved {
        SecretValue::Literal(token) => token.trim().to_owned(),
        // A secret this port cannot resolve is reported as such by the caller,
        // never silently skipped in favour of the environment.
        SecretValue::Reference { provider, .. } => {
            return Err(json!({
                "_tag": "SettingsSecretUnresolvedError",
                "provider": provider,
                "message": errors::secret_unresolved_message(provider),
            }));
        }
    };
    if !saved.is_empty() {
        return credential(Source::Settings, "authorization", &saved);
    }
    if let Some(from_env) = std::env::var("EXPO_TOKEN")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    {
        return credential(Source::Env, "authorization", &from_env);
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let state_path = Path::new(&home).join(".expo").join("state.json");
    let secret = std::fs::read_to_string(state_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|state| {
            state
                .get("auth")?
                .get("sessionSecret")?
                .as_str()
                .map(|secret| secret.trim().to_owned())
        })
        .filter(|secret| !secret.is_empty());
    match secret {
        None => Err(not_signed_in()),
        Some(secret) => credential(Source::EasLogin, "expo-session", &secret),
    }
}

/// `ExpoApiError`, whose message is what the user acts on. It carries no
/// cause: a transport error's holds the request with its credential header,
/// and a decode error's can quote session tokens.
fn api_error(
    operation: &str,
    detail: Option<&str>,
    rejected: Option<bool>,
    status: Option<u16>,
) -> Value {
    let mut error = json!({
        "_tag": "ExpoApiError",
        "operation": operation,
        "message": match detail {
            Some(detail) => format!("Expo could not {operation}: {detail}"),
            None => format!("Expo could not {operation}."),
        },
    });
    let object = error.as_object_mut().expect("an object");
    if let Some(detail) = detail {
        object.insert("detail".to_owned(), json!(detail));
    }
    if let Some(rejected) = rejected {
        object.insert("rejected".to_owned(), json!(rejected));
    }
    if let Some(status) = status {
        object.insert("status".to_owned(), json!(status));
    }
    error
}

/// What one GraphQL answer was, before it becomes an `ExpoApiError`.
enum Answer {
    /// `data` decoded.
    Data(Value),
    /// Expo answered with GraphQL errors.
    Errors {
        status: u16,
        errors: Vec<Value>,
        data: Option<Value>,
    },
    /// Expo answered something that is not a GraphQL response.
    Transport { status: Option<u16> },
}

/// `toExpoApiError`'s classification of whether a mutation can have run.
fn classify(answer: &Answer) -> (Option<u16>, bool) {
    match answer {
        Answer::Data(_) => (None, false),
        Answer::Transport { status } => {
            // No answer or a non-GraphQL answer: the request may have run.
            let rejected = status.is_some_and(|status| (400..500).contains(&status));
            (*status, rejected)
        }
        Answer::Errors {
            status,
            errors,
            data,
        } => {
            // Expo user errors have `errorType: "USER"`, no `isTransient`, and
            // null data (eas-cli's rule). Apollo's `code` is unreliable: Expo
            // also uses INTERNAL_SERVER_ERROR for user errors.
            let extension = |error: &Value, key: &str| -> Option<Value> {
                error.get("extensions")?.get(key).cloned()
            };
            let fault = errors.iter().any(|error| {
                extension(error, "isTransient") == Some(json!(true))
                    || extension(error, "errorType").is_some_and(|kind| kind != json!("USER"))
                    || extension(error, "errorCode") == Some(json!("INTERNAL_SERVER_ERROR"))
            });
            let users_fault = !errors.is_empty()
                && errors
                    .iter()
                    .all(|error| extension(error, "errorType") == Some(json!("USER")));
            let uncertain = fault
                || match data {
                    None => false,
                    Some(Value::Null) => !users_fault,
                    Some(_) => true,
                };
            let rejected = *status < 500 && !uncertain;
            (Some(*status), rejected)
        }
    }
}

/// Expo's own messages are the reason the user acts on, but nothing promises
/// they never echo a request: the credential is cut out, and they are bounded.
fn scrub(text: &str, credential: &Credential) -> String {
    let secret = &credential.header_value;
    let token = secret.strip_prefix("Bearer ").unwrap_or(secret);
    let scrubbed = text
        .replace(secret, "[redacted]")
        .replace(token, "[redacted]");
    scrubbed.chars().take(300).collect()
}

/// Typed calls against Expo's API with one resolved credential.
pub struct Api {
    pub credential: Credential,
    url: String,
}

impl Api {
    pub fn new(credential: Credential) -> Self {
        Self {
            credential,
            url: EXPO_GRAPHQL_URL.to_owned(),
        }
    }

    /// For tests: the same client against a local server.
    pub fn at(credential: Credential, url: &str) -> Self {
        Self {
            credential,
            url: url.to_owned(),
        }
    }

    async fn call(
        &self,
        operation: &str,
        document: &str,
        name: &str,
        variables: Value,
    ) -> Result<Value, Value> {
        let body = json!({
            "query": document,
            "operationName": name,
            "variables": variables,
        });
        let request = Request::post(&self.url)
            .json(&body)
            .header(self.credential.header_name, &self.credential.header_value)
            .header(
                "accept",
                "application/graphql-response+json, application/json",
            )
            .timeout(REQUEST_TIMEOUT);
        let answer = match http::send(request).await {
            Err(http::Failure::TimedOut) => {
                return Err(api_error(
                    operation,
                    Some("Expo's API did not answer in time"),
                    None,
                    None,
                ));
            }
            Err(http::Failure::Transport) => Answer::Transport { status: None },
            Ok(response) => {
                let parsed = serde_json::from_slice::<Value>(&response.body).ok();
                match parsed {
                    Some(Value::Object(map))
                        if map.contains_key("data") || map.contains_key("errors") =>
                    {
                        let errors = map
                            .get("errors")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        if errors.is_empty() && response.is_ok() {
                            match map.get("data") {
                                Some(Value::Null) | None => Answer::Errors {
                                    status: response.status,
                                    errors: Vec::new(),
                                    data: Some(Value::Null),
                                },
                                Some(data) => Answer::Data(data.clone()),
                            }
                        } else {
                            Answer::Errors {
                                status: response.status,
                                errors,
                                data: map.get("data").cloned(),
                            }
                        }
                    }
                    _ => Answer::Transport {
                        status: Some(response.status),
                    },
                }
            }
        };
        if let Answer::Data(data) = answer {
            return Ok(data);
        }
        let (status, rejected) = classify(&answer);
        let failure = |detail: String| {
            api_error(
                operation,
                Some(&scrub(&detail, &self.credential)),
                Some(rejected),
                status,
            )
        };
        if status == Some(401) || status == Some(403) {
            let what = if self.credential.source == Source::EasLogin {
                "eas login session"
            } else {
                "access token"
            };
            let status = status.expect("a status");
            return Err(failure(format!("the {what} was rejected (HTTP {status})")));
        }
        Err(match answer {
            Answer::Errors { errors, .. } if !errors.is_empty() => failure(
                errors
                    .iter()
                    .filter_map(|error| error.get("message").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            Answer::Errors { .. } => failure("unexpected response".to_owned()),
            Answer::Transport { status: None } => failure("Expo's API is unreachable".to_owned()),
            Answer::Transport {
                status: Some(status),
            } => failure(format!("unexpected response (HTTP {status})")),
            Answer::Data(_) => unreachable!("a data answer returned above"),
        })
    }

    /// `viewer`: the signed-in account's name and the apps it can run.
    pub async fn viewer(&self) -> Result<Value, Value> {
        let operation = "read the signed-in account";
        let data = self
            .call(operation, VIEWER, "T3ExpoViewer", json!({}))
            .await?;
        let actor = data.get("meActor").unwrap_or(&Value::Null);
        if actor.is_null() {
            return Err(api_error(
                operation,
                Some("no account is signed in"),
                None,
                None,
            ));
        }
        let typename = actor
            .get("__typename")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // A user actor is named by its username, a robot by its first name,
        // and anything else by its type.
        let name = actor
            .get("username")
            .and_then(Value::as_str)
            .or_else(|| actor.get("firstName").and_then(Value::as_str))
            .unwrap_or(typename);
        let apps: Vec<Value> = actor
            .get("accounts")
            .and_then(Value::as_array)
            .map(|accounts| {
                accounts
                    .iter()
                    .flat_map(|account| {
                        account
                            .get("appsPaginated")
                            .and_then(|paginated| paginated.get("edges"))
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                    })
                    .filter_map(|edge| {
                        let node = edge.get("node")?;
                        Some(json!({
                            "id": node.get("id")?.as_str()?,
                            "fullName": node.get("fullName")?.as_str()?,
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({"name": name, "apps": apps}))
    }

    /// `create`: one bounded session for the given app and platform.
    pub async fn create(
        &self,
        app_id: &str,
        platform: &str,
        name: &str,
        max_run_time_minutes: i64,
        max_idle_time_minutes: i64,
    ) -> Result<String, Value> {
        let operation = "start a simulator session";
        let data = self
            .call(
                operation,
                CREATE_SESSION,
                "T3CreateEasSimulatorSession",
                json!({"input": {
                    "appId": app_id,
                    "platform": if platform == "ios" { "IOS" } else { "ANDROID" },
                    "type": "AGENT_DEVICE",
                    "name": name,
                    "maxRunTimeMinutes": max_run_time_minutes,
                    "maxIdleTimeMinutes": max_idle_time_minutes,
                    // Expo only issues the preview host's API URL when preview
                    // access is configured.
                    "corsOrigins": ["http://localhost"],
                }}),
            )
            .await?;
        data.get("deviceRunSession")
            .and_then(|mutation| mutation.get("createDeviceRunSession"))
            .and_then(|session| session.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| api_error(operation, Some("unexpected response"), Some(false), None))
    }

    /// `session`: one session's status and, once it is ready, its endpoints.
    pub async fn session(&self, id: &str) -> Result<Session, Value> {
        let operation = "read a simulator session";
        let data = self
            .call(
                operation,
                SESSION,
                "T3EasSimulatorSession",
                json!({"id": id}),
            )
            .await?;
        let session = data
            .get("deviceRunSessions")
            .and_then(|sessions| sessions.get("byId"))
            .ok_or_else(|| api_error(operation, Some("unexpected response"), Some(false), None))?;
        Session::decode(session)
            .ok_or_else(|| api_error(operation, Some("unexpected response"), Some(false), None))
    }

    /// `activeSessions`: the app's sessions that are not over.
    pub async fn active_sessions(&self, app_id: &str) -> Result<Vec<Value>, Value> {
        let operation = "list simulator sessions";
        let data = self
            .call(
                operation,
                ACTIVE_SESSIONS,
                "T3ActiveEasSimulatorSessions",
                json!({
                    "appId": app_id,
                    "filter": {"statuses": ["NEW", "QUEUED", "STARTING", "IN_PROGRESS"]},
                }),
            )
            .await?;
        Ok(data
            .get("app")
            .and_then(|app| app.get("byId"))
            .and_then(|app| app.get("deviceRunSessionsPaginated"))
            .and_then(|paginated| paginated.get("edges"))
            .and_then(Value::as_array)
            .map(|edges| {
                edges
                    .iter()
                    .filter_map(|edge| edge.get("node").cloned())
                    .collect()
            })
            .unwrap_or_default())
    }

    /// `stop`: ensure the session is stopped, and report the status Expo left
    /// it in.
    pub async fn stop(&self, id: &str) -> Result<String, Value> {
        let operation = "stop a simulator session";
        let data = self
            .call(
                operation,
                STOP_SESSION,
                "T3StopEasSimulatorSession",
                json!({"id": id}),
            )
            .await?;
        data.get("deviceRunSession")
            .and_then(|mutation| mutation.get("ensureDeviceRunSessionStopped"))
            .and_then(|session| session.get("status"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| api_error(operation, Some("unexpected response"), Some(false), None))
    }
}

/// One Expo session, as `toSession` shapes it.
#[derive(Clone, Debug)]
pub struct Session {
    pub status: String,
    /// Present once the simulator is ready; tokens grant full device control.
    pub endpoints: Option<Endpoints>,
}

#[derive(Clone, Debug)]
pub struct Endpoints {
    pub agent_url: String,
    pub agent_token: String,
    pub preview: Option<(String, String)>,
}

impl Session {
    fn decode(value: &Value) -> Option<Self> {
        let remote = value.get("remoteConfig").unwrap_or(&Value::Null);
        let endpoints = if remote.get("__typename").and_then(Value::as_str)
            == Some("AgentDeviceRunSessionRemoteConfig")
        {
            let preview_url = remote.get("previewApiUrl").and_then(Value::as_str);
            let preview_token = remote.get("webPreviewToken").and_then(Value::as_str);
            Some(Endpoints {
                agent_url: remote
                    .get("agentDeviceRemoteSessionUrl")?
                    .as_str()?
                    .to_owned(),
                agent_token: remote
                    .get("agentDeviceRemoteSessionToken")?
                    .as_str()?
                    .to_owned(),
                preview: match (preview_url, preview_token) {
                    (Some(url), Some(token)) if !url.is_empty() && !token.is_empty() => {
                        Some((url.to_owned(), token.to_owned()))
                    }
                    _ => None,
                },
            })
        } else {
            None
        };
        // The id is required in the answer, because a session without one is
        // not a session, but the caller already holds the id it asked for.
        value.get("id")?.as_str()?;
        Some(Self {
            status: value.get("status")?.as_str()?.to_owned(),
            endpoints,
        })
    }
}

/// Each session's preview host serves serve-sim at its root and serve-emu
/// under its vendor prefix, and names its device by an id of its own that
/// agent-device also selects it by.
fn platform_name(platform: &str) -> &'static str {
    if platform == "ios" {
        "iPhone (Expo Simulator)"
    } else {
        "Android (Expo Simulator)"
    }
}

fn preview_prefix(platform: &str) -> &'static str {
    if platform == "ios" {
        ""
    } else {
        "/vendor/serve-emu"
    }
}

/// The remote device id key each platform's preview API answers with.
fn remote_device_key(platform: &str) -> &'static str {
    if platform == "ios" {
        "device"
    } else {
        "serial"
    }
}

/// `CATALOG`: Expo picks the simulator model; one entry starts a session.
pub fn catalog() -> Vec<HostDevice> {
    ["ios", "android"]
        .iter()
        .map(|platform| HostDevice {
            id: format!("eas-{platform}"),
            platform: (*platform).to_owned(),
            name: platform_name(platform).to_owned(),
            version: "Cloud".to_owned(),
            booted: false,
            physical: false,
        })
        .collect()
}

/// One running session this host tracks.
#[derive(Clone, Debug)]
pub struct Running {
    pub session_id: String,
    pub name: String,
    pub platform: String,
    pub remote_device_id: String,
    pub preview_origin: String,
    pub preview_token: String,
    pub agent_base_url: String,
    pub agent_token: String,
    /// Set once a stop has been asked for but Expo has not confirmed it.
    pub stopping: bool,
}

/// One configured Expo host.
pub struct EasHost {
    pub id: String,
    pub label: String,
    pub app_id: Option<String>,
    pub max_session_minutes: i64,
    pub idle_minutes: i64,
    pub max_concurrent_sessions: i64,
    state_dir: PathBuf,
    sessions: Mutex<HashMap<String, Running>>,
}

impl EasHost {
    pub fn new(
        id: &str,
        label: &str,
        app_id: Option<String>,
        max_session_minutes: i64,
        idle_minutes: i64,
        max_concurrent_sessions: i64,
        state_dir: &Path,
    ) -> Self {
        Self {
            id: id.to_owned(),
            label: label.to_owned(),
            app_id,
            max_session_minutes,
            idle_minutes,
            max_concurrent_sessions,
            state_dir: state_dir.to_path_buf(),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    fn unavailable(&self, reason: &str) -> Value {
        errors::host_unavailable(&self.id, Some(&self.label), reason)
    }

    /// The host summary an Expo host reports: Expo runs both platforms, and
    /// neither local tool applies.
    pub fn summary(&self) -> Value {
        json!({
            "id": self.id,
            "label": self.label,
            "kind": "eas",
            "platforms": [
                {"platform": "ios", "available": true},
                {"platform": "android", "available": true},
            ],
            "hubInstalled": true,
            "agentDeviceInstalled": true,
        })
    }

    /// Every session this host may have started, recorded by its unique name
    /// before Expo is asked to create it, so a server that crashes at any
    /// point can still find and stop the session on its next start.
    fn ledger_path(&self) -> PathBuf {
        self.state_dir
            .join("device")
            .join("eas")
            .join(format!("{}.json", self.id))
    }

    pub fn ledger(&self) -> Vec<Value> {
        std::fs::read_to_string(self.ledger_path())
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default()
    }

    fn write_ledger(&self, entries: &[Value]) -> Result<(), Value> {
        let path = self.ledger_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|cause| {
                self.unavailable(&format!("its session record could not be written: {cause}"))
            })?;
        }
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, Value::Array(entries.to_vec()).to_string())
            .and_then(|()| std::fs::rename(&temp, &path))
            .map_err(|cause| {
                self.unavailable(&format!("its session record could not be written: {cause}"))
            })
    }

    fn record(&self, name: &str, app_id: &str) -> Result<Value, Value> {
        let entry = json!({
            "name": name,
            "appId": app_id,
            "recordedAt": SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|since| since.as_millis() as u64)
                .unwrap_or_default(),
        });
        let mut entries = self.ledger();
        entries.push(entry.clone());
        self.write_ledger(&entries)?;
        Ok(entry)
    }

    fn forget(&self, name: &str) {
        let entries: Vec<Value> = self
            .ledger()
            .into_iter()
            .filter(|entry| entry.get("name").and_then(Value::as_str) != Some(name))
            .collect();
        let _ = self.write_ledger(&entries);
    }

    /// `reapOrphanedSessions`: a session this host recorded before a crash is
    /// still billed by Expo until it is stopped, and nothing here can stream
    /// it any more. So every session Expo still reports under a name from this
    /// host's own ledger, and that this server is not driving, is stopped.
    /// A session the ledger does not name belongs to another environment or to
    /// a person, and is left alone.
    pub async fn reap(&self, api: &Api) {
        let entries = self.ledger();
        if entries.is_empty() {
            return;
        }
        let mut apps: Vec<String> = entries
            .iter()
            .filter_map(|entry| entry.get("appId")?.as_str().map(str::to_owned))
            .collect();
        apps.sort();
        apps.dedup();
        let live: Vec<String> = self
            .sessions
            .lock()
            .expect("the session lock")
            .values()
            .map(|running| running.name.clone())
            .collect();
        for app_id in apps {
            // Expo being unreachable is not a reason to forget a session that
            // may still be running: the next listing tries again.
            let Ok(active) = api.active_sessions(&app_id).await else {
                continue;
            };
            let mut stopped: Vec<String> = Vec::new();
            for session in &active {
                let (Some(id), Some(name)) = (
                    session.get("id").and_then(Value::as_str),
                    session.get("name").and_then(Value::as_str),
                ) else {
                    continue;
                };
                let ours = entries
                    .iter()
                    .any(|entry| entry.get("name").and_then(Value::as_str) == Some(name));
                if !ours || live.iter().any(|running| running == name) {
                    continue;
                }
                if api.stop(id).await.is_ok() {
                    stopped.push(name.to_owned());
                }
            }
            // A ledger entry Expo no longer reports as active is over, so it
            // can go too.
            let names: Vec<&str> = active
                .iter()
                .filter_map(|session| session.get("name")?.as_str())
                .collect();
            for entry in &entries {
                let Some(name) = entry.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let same_app = entry.get("appId").and_then(Value::as_str) == Some(app_id.as_str());
                let over = !names.contains(&name);
                if same_app && (over || stopped.iter().any(|name_stopped| name_stopped == name)) {
                    self.forget(name);
                }
            }
        }
    }

    /// `list`: the two catalogue entries, plus one booted device per running
    /// session.
    pub fn list(&self) -> Vec<HostDevice> {
        let mut devices = catalog();
        let sessions = self.sessions.lock().expect("the session lock");
        for session in sessions.values() {
            devices.push(HostDevice {
                id: session.session_id.clone(),
                platform: session.platform.clone(),
                name: platform_name(&session.platform).to_owned(),
                version: "Cloud".to_owned(),
                booted: true,
                physical: false,
            });
        }
        devices
    }

    pub fn session_for(&self, device_id: &str) -> Option<Running> {
        self.sessions
            .lock()
            .expect("the session lock")
            .get(device_id)
            .cloned()
    }

    /// The Expo project sessions run under: the host's own, else the one the
    /// opening project names.
    fn app_for(&self, project_app_id: Option<&str>) -> Result<String, Value> {
        match self.app_id.clone().or_else(|| project_app_id.map(str::to_owned)) {
            Some(app_id) => Ok(app_id),
            None => Err(self.unavailable(
                "No Expo project to run the session under. Choose one for this host in Settings, or open the device from a thread whose project names extra.eas.projectId in app.json or its app config.",
            )),
        }
    }

    /// `reserveSlot`: a session beyond the host's limit is refused with what
    /// to do about it.
    fn reserve(&self) -> Result<(), Value> {
        let running = self.sessions.lock().expect("the session lock").len() as i64;
        if running < self.max_concurrent_sessions {
            return Ok(());
        }
        let sessions = if self.max_concurrent_sessions == 1 {
            "session"
        } else {
            "sessions"
        };
        Err(self.unavailable(&format!(
            "{} is limited to {} running {sessions}. Close one in the Device panel first.",
            self.label, self.max_concurrent_sessions
        )))
    }

    /// `boot`: record, create, wait until Expo reports the session running
    /// with its endpoints, then read the device id its preview host uses.
    pub async fn boot(
        &self,
        api: &Api,
        device: &HostDevice,
        project_app_id: Option<&str>,
        session_name: &str,
    ) -> Result<String, Value> {
        if self.session_for(&device.id).is_some() {
            return Ok(device.id.clone());
        }
        let app_id = self.app_for(project_app_id)?;
        self.reserve()?;
        // Recorded first: a session the ledger cannot hold is never started.
        self.record(session_name, &app_id)?;
        let created = api
            .create(
                &app_id,
                &device.platform,
                session_name,
                self.max_session_minutes,
                self.idle_minutes,
            )
            .await;
        let session_id = match created {
            Ok(id) => id,
            Err(error) => {
                // Refused, Expo made nothing, so the record goes. Otherwise it
                // may have made the session before failing to answer, and the
                // record stays for the reaper.
                if error.get("rejected").and_then(Value::as_bool) == Some(true) {
                    self.forget(session_name);
                }
                return Err(error);
            }
        };
        let endpoints = match self.await_running(api, &session_id).await {
            Ok(endpoints) => endpoints,
            Err(error) => {
                let _ = api.stop(&session_id).await;
                self.forget(session_name);
                return Err(error);
            }
        };
        let (preview_origin, preview_token) = endpoints.preview.clone().ok_or_else(|| {
            errors::boot_failed(
                &self.id,
                &session_id,
                errors::BootReason::LaunchFailed,
                Some("The Expo session issued no preview host, so its screen cannot be shown. Configure preview access for this Expo project."),
                Value::Null,
            )
        })?;
        let remote_device_id = self
            .preview_device(&preview_origin, &preview_token, &device.platform)
            .await?;
        let running = Running {
            session_id: session_id.clone(),
            name: session_name.to_owned(),
            platform: device.platform.clone(),
            remote_device_id,
            preview_origin,
            preview_token,
            agent_base_url: endpoints.agent_url,
            agent_token: endpoints.agent_token,
            stopping: false,
        };
        self.sessions
            .lock()
            .expect("the session lock")
            .insert(session_id.clone(), running);
        Ok(session_id)
    }

    /// `awaitRunning`: poll until Expo reports the session in progress with
    /// its endpoints, or until it ends or the wait runs out.
    async fn await_running(&self, api: &Api, session_id: &str) -> Result<Endpoints, Value> {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let session = api.session(session_id).await.map_err(|error| {
                let reason = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Expo could not be reached.");
                self.unavailable(reason)
            })?;
            if session.status == "STOPPED" || session.status == "ERRORED" {
                return Err(errors::boot_failed(
                    &self.id,
                    session_id,
                    errors::BootReason::LaunchFailed,
                    Some(&format!(
                        "Expo Simulators session ended ({}) before it was ready",
                        session.status
                    )),
                    Value::Null,
                ));
            }
            if session.status == "IN_PROGRESS"
                && let Some(endpoints) = session.endpoints
            {
                return Ok(endpoints);
            }
            if Instant::now() >= deadline {
                return Err(errors::boot_failed(
                    &self.id,
                    session_id,
                    errors::BootReason::Timeout,
                    Some("Expo Simulators session did not start in time"),
                    Value::Null,
                ));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// `previewDevice`: the id the session's preview host names its device by.
    async fn preview_device(
        &self,
        origin: &str,
        token: &str,
        platform: &str,
    ) -> Result<String, Value> {
        let url = format!("{origin}{}/api", preview_prefix(platform));
        let response = http::send(Request::get(&url).bearer(token).timeout(PREVIEW_TIMEOUT))
            .await
            .map_err(|_| self.unavailable("Its preview host did not answer."))?;
        if !response.is_ok() {
            return Err(self.unavailable(&format!(
                "Its preview host answered HTTP {}.",
                response.status
            )));
        }
        serde_json::from_slice::<Value>(&response.body)
            .ok()
            .and_then(|api| {
                api.get(remote_device_key(platform))?
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
            })
            .ok_or_else(|| self.unavailable("Its preview host named no device."))
    }

    /// `shutdown`: ask Expo to stop the session and forget it.
    pub async fn shutdown(&self, api: &Api, device_id: &str) -> Result<(), Value> {
        let Some(session) = self.session_for(device_id) else {
            return Ok(());
        };
        if let Some(running) = self
            .sessions
            .lock()
            .expect("the session lock")
            .get_mut(device_id)
        {
            running.stopping = true;
        }
        let stopped = api.stop(&session.session_id).await;
        self.sessions
            .lock()
            .expect("the session lock")
            .remove(device_id);
        self.forget(&session.name);
        stopped.map(|_| ()).map_err(|cause| {
            errors::operation_failed("shutdown", OperationReason::RequestFailed, None, cause)
        })
    }

    /// `screenshot`: the session's preview host serves it.
    pub async fn screenshot(&self, device_id: &str) -> Result<Vec<u8>, Value> {
        let Some(session) = self.session_for(device_id) else {
            return Err(errors::operation_failed(
                "screenshot",
                OperationReason::RequestFailed,
                None,
                json!("The Expo Simulator is not running"),
            ));
        };
        let url = format!(
            "{}{}/api/screenshot?device={}",
            session.preview_origin,
            preview_prefix(&session.platform),
            urlencode(&session.remote_device_id)
        );
        let response = http::send(
            Request::post(&url)
                .bearer(&session.preview_token)
                .timeout(PREVIEW_TIMEOUT),
        )
        .await
        .map_err(|_| {
            errors::operation_failed(
                "screenshot",
                OperationReason::RequestFailed,
                None,
                json!("The preview host did not answer."),
            )
        })?;
        if !response.is_ok() {
            return Err(errors::operation_failed(
                "screenshot",
                OperationReason::RequestFailed,
                None,
                json!(format!(
                    "The preview host answered HTTP {}.",
                    response.status
                )),
            ));
        }
        Ok(response.body)
    }

    /// `agentEndpoint`: the daemon the agent drives this device through.
    pub fn agent_endpoint(&self, device_id: &str) -> Result<(String, String, String), Value> {
        match self.session_for(device_id) {
            None => Err(self.unavailable("This Expo Simulator is no longer running.")),
            Some(session) => Ok((
                session.agent_base_url,
                session.agent_token,
                session.remote_device_id,
            )),
        }
    }

    /// Expo stops sessions at their limits, so a session on a device the host
    /// stops listing is dropped.
    pub fn ends_devices(&self) -> bool {
        true
    }
}

fn urlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(byte) {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token() -> Credential {
        credential(Source::Settings, "authorization", "expo-token").expect("a credential")
    }

    #[test]
    fn the_documents_are_the_originals_printed_operations() {
        assert!(
            VIEWER.starts_with("query T3ExpoViewer{meActor{__typename...on UserActor{username}")
        );
        assert!(CREATE_SESSION.starts_with(
            "mutation T3CreateEasSimulatorSession($input:CreateDeviceRunSessionInput!)"
        ));
        assert!(ACTIVE_SESSIONS.contains("deviceRunSessionsPaginated(first:50 filter:$filter)"));
        assert!(STOP_SESSION.contains("ensureDeviceRunSessionStopped(deviceRunSessionId:$id)"));
    }

    #[test]
    fn a_credential_must_be_printable_ascii() {
        assert!(printable_ascii("abc-123"));
        assert!(!printable_ascii(""));
        assert!(!printable_ascii("has space"));
        assert!(!printable_ascii("line\n"));
        // The redacted placeholder is six bullets, which are not ASCII.
        assert!(!printable_ascii("\u{2022}\u{2022}\u{2022}"));
        let refused = credential(Source::Env, "authorization", "bad token").expect_err("refused");
        assert_eq!(refused["source"], json!("env"));
        assert_eq!(
            refused["message"],
            json!("EXPO_TOKEN is not a usable Expo credential. Replace it.")
        );
    }

    #[test]
    fn a_settings_token_becomes_a_bearer_header() {
        let saved = token();
        assert_eq!(saved.header_name, "authorization");
        assert_eq!(saved.header_value, "Bearer expo-token");
        let session = credential(Source::EasLogin, "expo-session", "secret").expect("ok");
        assert_eq!(session.header_name, "expo-session");
        assert_eq!(session.header_value, "secret");
    }

    #[test]
    fn an_unresolvable_secret_is_reported_rather_than_skipped() {
        let error = resolve_credential(&SecretValue::Reference {
            provider: "1password".to_owned(),
            reference: "op://x".to_owned(),
        })
        .expect_err("unresolved");
        assert_eq!(error["_tag"], json!("SettingsSecretUnresolvedError"));
        assert!(error["message"].as_str().unwrap().contains("\"1password\""));
    }

    #[test]
    fn the_credential_is_cut_out_of_expos_own_messages() {
        let credential = token();
        let scrubbed = scrub("rejected Bearer expo-token and expo-token", &credential);
        assert_eq!(scrubbed, "rejected [redacted] and [redacted]");
        // Messages are bounded.
        let long = "x".repeat(400);
        assert_eq!(scrub(&long, &credential).len(), 300);
    }

    #[test]
    fn a_user_error_with_null_data_counts_as_refused() {
        let answer = Answer::Errors {
            status: 200,
            errors: vec![json!({"message": "no", "extensions": {"errorType": "USER"}})],
            data: Some(Value::Null),
        };
        assert_eq!(classify(&answer), (Some(200), true));
    }

    #[test]
    fn a_transient_error_leaves_the_outcome_uncertain() {
        let answer = Answer::Errors {
            status: 200,
            errors: vec![json!({"message": "retry", "extensions": {"isTransient": true}})],
            data: Some(Value::Null),
        };
        assert_eq!(classify(&answer), (Some(200), false));
        let server = Answer::Errors {
            status: 503,
            errors: vec![json!({"message": "down"})],
            data: None,
        };
        assert_eq!(classify(&server), (Some(503), false));
    }

    #[test]
    fn no_answer_at_all_leaves_the_outcome_uncertain() {
        assert_eq!(classify(&Answer::Transport { status: None }), (None, false));
        assert_eq!(
            classify(&Answer::Transport { status: Some(400) }),
            (Some(400), true)
        );
        assert_eq!(
            classify(&Answer::Transport { status: Some(502) }),
            (Some(502), false)
        );
    }

    #[test]
    fn an_api_error_reads_as_the_original_writes_it() {
        let with_detail = api_error(
            "start a simulator session",
            Some("no seats"),
            Some(true),
            Some(400),
        );
        assert_eq!(
            with_detail["message"],
            json!("Expo could not start a simulator session: no seats")
        );
        assert_eq!(with_detail["rejected"], json!(true));
        let bare = api_error("read a simulator session", None, None, None);
        assert_eq!(
            bare["message"],
            json!("Expo could not read a simulator session.")
        );
        assert!(bare.get("detail").is_none());
    }

    #[test]
    fn a_session_decodes_its_endpoints_only_from_an_agent_remote_config() {
        let ready = json!({
            "id": "s1",
            "status": "IN_PROGRESS",
            "remoteConfig": {
                "__typename": "AgentDeviceRunSessionRemoteConfig",
                "agentDeviceRemoteSessionUrl": "https://agent.expo.dev/s1",
                "agentDeviceRemoteSessionToken": "agent-tok",
                "previewApiUrl": "https://preview.expo.dev/s1",
                "webPreviewToken": "preview-tok",
            },
        });
        let session = Session::decode(&ready).expect("a session");
        let endpoints = session.endpoints.expect("endpoints");
        assert_eq!(endpoints.agent_token, "agent-tok");
        assert_eq!(
            endpoints.preview,
            Some((
                "https://preview.expo.dev/s1".to_owned(),
                "preview-tok".to_owned()
            ))
        );
        let queued = json!({"id": "s2", "status": "QUEUED", "remoteConfig": null});
        assert!(
            Session::decode(&queued)
                .expect("a session")
                .endpoints
                .is_none()
        );
    }

    #[test]
    fn a_session_without_preview_access_has_no_preview() {
        let value = json!({
            "id": "s1",
            "status": "IN_PROGRESS",
            "remoteConfig": {
                "__typename": "AgentDeviceRunSessionRemoteConfig",
                "agentDeviceRemoteSessionUrl": "https://agent.expo.dev/s1",
                "agentDeviceRemoteSessionToken": "agent-tok",
                "previewApiUrl": null,
                "webPreviewToken": null,
            },
        });
        let session = Session::decode(&value).expect("a session");
        assert!(session.endpoints.expect("endpoints").preview.is_none());
    }

    #[test]
    fn the_catalogue_offers_one_entry_per_platform() {
        let catalog = catalog();
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog[0].id, "eas-ios");
        assert_eq!(catalog[0].name, "iPhone (Expo Simulator)");
        assert_eq!(catalog[1].id, "eas-android");
        assert!(catalog.iter().all(|device| device.version == "Cloud"));
        assert!(catalog.iter().all(|device| !device.booted));
    }

    fn host(state_dir: &Path) -> EasHost {
        EasHost::new("cloud", "Expo", None, 30, 10, 2, state_dir)
    }

    #[test]
    fn a_host_without_an_app_says_where_to_choose_one() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let error = host(directory.path()).app_for(None).expect_err("no app");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("No Expo project to run the session under")
        );
        // The project's own id is used when the host names none.
        assert_eq!(
            host(directory.path())
                .app_for(Some("proj"))
                .expect("an app"),
            "proj"
        );
    }

    #[test]
    fn the_ledger_records_a_session_before_it_exists_and_forgets_it_after() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let host = host(directory.path());
        assert!(host.ledger().is_empty());
        host.record("T3 Code · Expo · abc123", "proj")
            .expect("recorded");
        let entries = host.ledger();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["appId"], json!("proj"));
        assert!(entries[0]["recordedAt"].as_u64().is_some());
        host.forget("T3 Code · Expo · abc123");
        assert!(host.ledger().is_empty());
    }

    #[test]
    fn the_session_limit_is_refused_with_what_to_do() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let host = EasHost::new("cloud", "Expo", None, 30, 10, 1, directory.path());
        host.reserve().expect("the first slot");
        host.sessions.lock().unwrap().insert(
            "s1".to_owned(),
            Running {
                session_id: "s1".to_owned(),
                name: "n".to_owned(),
                platform: "ios".to_owned(),
                remote_device_id: "d".to_owned(),
                preview_origin: "https://p".to_owned(),
                preview_token: "t".to_owned(),
                agent_base_url: "https://a".to_owned(),
                agent_token: "t".to_owned(),
                stopping: false,
            },
        );
        let error = host.reserve().expect_err("over the limit");
        assert_eq!(
            error["message"],
            json!(
                "Expo is unavailable: Expo is limited to 1 running session. Close one in the Device panel first."
            )
        );
        // A running session joins the catalogue as a booted device.
        let devices = host.list();
        assert_eq!(devices.len(), 3);
        assert!(
            devices
                .iter()
                .any(|device| device.id == "s1" && device.booted)
        );
    }

    #[test]
    fn an_expo_host_reports_both_platforms_and_no_local_tools() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let summary = host(directory.path()).summary();
        assert_eq!(summary["kind"], json!("eas"));
        assert_eq!(summary["platforms"][0]["available"], json!(true));
        assert_eq!(summary["hubInstalled"], json!(true));
    }

    #[test]
    fn an_agent_endpoint_needs_a_running_session() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let error = host(directory.path())
            .agent_endpoint("s1")
            .expect_err("not running");
        assert_eq!(
            error["message"],
            json!("Expo is unavailable: This Expo Simulator is no longer running.")
        );
    }

    #[tokio::test]
    async fn a_screenshot_without_a_session_is_a_failed_request() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let error = host(directory.path())
            .screenshot("s1")
            .await
            .expect_err("not running");
        assert_eq!(error["reason"], json!("request_failed"));
        assert_eq!(error["cause"], json!("The Expo Simulator is not running"));
    }

    #[test]
    fn each_platforms_preview_prefix_and_device_key_differ() {
        assert_eq!(preview_prefix("ios"), "");
        assert_eq!(preview_prefix("android"), "/vendor/serve-emu");
        assert_eq!(remote_device_key("ios"), "device");
        assert_eq!(remote_device_key("android"), "serial");
    }
}
