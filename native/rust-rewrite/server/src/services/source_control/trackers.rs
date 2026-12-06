//! Standalone issue trackers: Linear and Jira, as Settings manages them.
//!
//! `issueTrackers.list` probes every stored credential and reports what it
//! reaches, `issueTrackers.connect` verifies a credential before storing it (a
//! null token disconnects and unbinds), and `issueTrackers.bindProject` points
//! a project at one of an account's scopes. The original keeps credentials in
//! the server's secret store and bindings in the orchestration database; this
//! family keeps both in its own store under `state_dir/source_control/`, which
//! is the one divergence here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};

use super::hosts::write_private;
use super::transport::{self, Response};
use super::{Decoded, Payload, invalid_payload};
use crate::services::{Dispatch, ServiceContext};

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
pub const LINEAR: &str = "linear";
pub const JIRA: &str = "jira";
const LINEAR_DEFAULT_API_URL: &str = "https://api.linear.app/graphql";
const MAX_SCOPES: usize = 250;
const MAX_TOKEN: usize = 4_096;
const MAX_FIELD: usize = 512;
const JIRA_PAGE: usize = 50;

/// `T3Viewer`, inlined: who the key signs in as, the workspace its URLs name,
/// and the teams it reaches.
const LINEAR_VIEWER: &str = "query T3Viewer { viewer { id name displayName email avatarUrl } \
organization { urlKey } teams(first: 250) { nodes { id key name } } }";

/// One tracker's descriptor, from the original's `DESCRIPTOR` constants.
struct Descriptor {
    tracker: &'static str,
    display_name: &'static str,
    host: &'static str,
    scope_noun: &'static str,
    credential_label: &'static str,
    help_url: &'static str,
    /// What the tracker needs beside the secret, in the order a form asks:
    /// key, label, placeholder.
    fields: &'static [(&'static str, &'static str, &'static str)],
}

const DESCRIPTORS: [Descriptor; 2] = [
    Descriptor {
        tracker: LINEAR,
        display_name: "Linear",
        host: "linear.app",
        scope_noun: "team",
        credential_label: "Personal API key",
        help_url: "https://linear.app/settings/account/security",
        fields: &[],
    },
    Descriptor {
        tracker: JIRA,
        display_name: "Jira",
        // Every Jira Cloud site; the one this server reads is in the credential.
        host: "atlassian.net",
        scope_noun: "project",
        credential_label: "API token",
        help_url: "https://id.atlassian.com/manage-profile/security/api-tokens",
        fields: &[
            ("site", "Site", "yourteam.atlassian.net"),
            ("email", "Account email", "you@example.com"),
        ],
    },
];

impl Descriptor {
    fn to_json(&self) -> Map<String, Value> {
        let fields: Vec<Value> = self
            .fields
            .iter()
            .map(|(key, label, placeholder)| {
                json!({ "key": key, "label": label, "placeholder": placeholder })
            })
            .collect();
        let mut credential = json!({
            "label": self.credential_label,
            "helpUrl": self.help_url,
        });
        if !fields.is_empty() {
            credential["fields"] = Value::Array(fields);
        }
        let mut descriptor = Map::new();
        descriptor.insert("tracker".into(), json!(self.tracker));
        descriptor.insert("displayName".into(), json!(self.display_name));
        descriptor.insert("host".into(), json!(self.host));
        descriptor.insert("scopeNoun".into(), json!(self.scope_noun));
        descriptor.insert("credential".into(), credential);
        descriptor
    }
}

fn descriptor(tracker: &str) -> Option<&'static Descriptor> {
    DESCRIPTORS.iter().find(|entry| entry.tracker == tracker)
}

/// `IssueTrackerConnectionError`.
fn failure(tracker: &str, reason: &str, detail: impl Into<String>) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "IssueTrackerConnectionError",
        "tracker": tracker,
        "reason": reason,
        "detail": detail.into(),
    }))
}

/// Carries any report an unbind makes, as the original's `anyTracker` does.
fn any_tracker() -> &'static str {
    DESCRIPTORS[0].tracker
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Dispatch {
    match tag {
        "issueTrackers.list" => match Payload::new(tag, payload) {
            Err(message) => invalid_payload(tag, message),
            Ok(_) => list(ctx).await,
        },
        "issueTrackers.connect" => match connect_input(tag, payload) {
            Err(message) => invalid_payload(tag, message),
            Ok(input) => connect(ctx, &input).await,
        },
        _ => match bind_input(tag, payload) {
            Err(message) => invalid_payload(tag, message),
            Ok(input) => bind_project(ctx, &input),
        },
    }
}

/// One stored tracker account and its credential.
#[derive(Debug, Clone)]
struct Account {
    tracker: String,
    /// None for a tracker's first account, which predates accounts.
    account_id: Option<String>,
    token: String,
    fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
struct Binding {
    tracker: String,
    account_id: Option<String>,
    scope: String,
    additional_scopes: Vec<String>,
}

impl Binding {
    fn to_json(&self) -> Value {
        let mut binding = json!({ "tracker": self.tracker, "scope": self.scope });
        if let Some(account_id) = &self.account_id {
            binding["accountId"] = json!(account_id);
        }
        if !self.additional_scopes.is_empty() {
            binding["additionalScopes"] = json!(self.additional_scopes);
        }
        binding
    }
}

#[derive(Debug, Default)]
struct Store {
    accounts: Vec<Account>,
    bindings: BTreeMap<String, Binding>,
}

fn store_path(state_dir: &Path) -> PathBuf {
    state_dir.join("source_control").join("issue-trackers.json")
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|found| !found.is_empty())
        .map(str::to_owned)
}

fn record(value: Option<&Value>) -> BTreeMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|fields| {
            fields
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.trim().to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// Reads the store, ignoring anything in it that no longer decodes.
fn read_store(state_dir: &Path) -> Store {
    let Some(stored) = std::fs::read_to_string(store_path(state_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return Store::default();
    };
    let accounts = stored
        .get("accounts")
        .and_then(Value::as_array)
        .map(|accounts| {
            accounts
                .iter()
                .filter_map(|account| {
                    Some(Account {
                        tracker: text(account, "tracker")?,
                        account_id: text(account, "accountId"),
                        token: text(account, "token")?,
                        fields: record(account.get("fields")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let bindings = stored
        .get("bindings")
        .and_then(Value::as_object)
        .map(|bindings| {
            bindings
                .iter()
                .filter_map(|(project_id, binding)| {
                    Some((
                        project_id.clone(),
                        Binding {
                            tracker: text(binding, "tracker")?,
                            account_id: text(binding, "accountId"),
                            scope: text(binding, "scope")?,
                            additional_scopes: scope_list(binding.get("additionalScopes")),
                        },
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    Store { accounts, bindings }
}

fn scope_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|scopes| {
            scopes
                .iter()
                .filter_map(|scope| Some(scope.as_str()?.trim().to_owned()))
                .filter(|scope| !scope.is_empty())
                .take(MAX_SCOPES)
                .collect()
        })
        .unwrap_or_default()
}

/// Writes the store with the credentials in it, so it is never world-readable.
fn write_store(state_dir: &Path, store: &Store) -> std::io::Result<()> {
    let accounts: Vec<Value> = store
        .accounts
        .iter()
        .map(|account| {
            let mut entry = json!({ "tracker": account.tracker, "token": account.token });
            if let Some(account_id) = &account.account_id {
                entry["accountId"] = json!(account_id);
            }
            if !account.fields.is_empty() {
                entry["fields"] = Value::Object(
                    account
                        .fields
                        .iter()
                        .map(|(key, value)| (key.clone(), json!(value)))
                        .collect(),
                );
            }
            entry
        })
        .collect();
    let bindings: Map<String, Value> = store
        .bindings
        .iter()
        .map(|(project_id, binding)| (project_id.clone(), binding.to_json()))
        .collect();
    let document = json!({ "accounts": accounts, "bindings": bindings });
    let path = store_path(state_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_private(&path, &format!("{document:#}\n"))
}

/// What a credential reaches, as `probeCredential` reports it.
struct Probe {
    account: String,
    workspace: Option<String>,
    scopes: Vec<(String, String)>,
}

/// Why a probe did not answer; `unauthenticated` becomes a `rejected` connect.
struct Refused {
    unauthenticated: bool,
    detail: String,
}

fn refused(unauthenticated: bool, detail: impl Into<String>) -> Refused {
    Refused {
        unauthenticated,
        detail: detail.into(),
    }
}

async fn probe(account: &Account) -> Result<Probe, Refused> {
    match account.tracker.as_str() {
        LINEAR => probe_linear(&account.token).await,
        JIRA => probe_jira(&account.token, &account.fields).await,
        other => Err(refused(
            false,
            format!("This server has no {other} tracker."),
        )),
    }
}

pub fn linear_api_url() -> String {
    std::env::var("T3CODE_LINEAR_API_URL")
        .ok()
        .map(|url| url.trim().to_owned())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| LINEAR_DEFAULT_API_URL.to_owned())
}

/// Linear's answer classified as `LinearApi.toTrackerError` classifies it.
fn linear_refusal(response: &Response) -> Refused {
    let errors: Vec<Value> = response
        .json()
        .and_then(|body| body.get("errors").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let has_code = |code: &str| {
        errors.iter().any(|error| {
            error
                .get("extensions")
                .and_then(|extensions| extensions.get("code"))
                .and_then(Value::as_str)
                == Some(code)
        })
    };
    if response.status == 429 || has_code("RATELIMITED") {
        return refused(false, "Linear's rate limit was reached.");
    }
    if response.status == 401 || response.status == 403 || has_code("AUTHENTICATION_ERROR") {
        return refused(true, "Linear rejected the API key.");
    }
    if let Some(first) = errors.first().and_then(|error| text(error, "message")) {
        return refused(false, first);
    }
    if response.ok() {
        refused(false, "Linear returned an unexpected body.")
    } else {
        refused(
            false,
            format!(
                "Linear returned HTTP {} with an unexpected body.",
                response.status
            ),
        )
    }
}

async fn probe_linear(token: &str) -> Result<Probe, Refused> {
    let response = transport::http("POST", linear_api_url())
        // A personal API key goes in as-is; `Bearer` is for OAuth tokens.
        .header("authorization", token)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("user-agent", "t3code")
        .body(json!({ "query": LINEAR_VIEWER }).to_string().into_bytes())
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
        .map_err(|_| refused(false, "Linear could not be reached."))?;
    let data = response
        .json()
        .and_then(|body| body.get("data").cloned())
        .filter(Value::is_object);
    let Some(data) = data else {
        return Err(linear_refusal(&response));
    };
    let Some(viewer) = data.get("viewer").filter(|viewer| viewer.is_object()) else {
        return Err(linear_refusal(&response));
    };
    // The login is Linear's handle, which is what people see and filter by.
    let account = text(viewer, "displayName")
        .or_else(|| text(viewer, "id"))
        .ok_or_else(|| refused(false, "Linear returned an unexpected body."))?;
    let scopes = data
        .get("teams")
        .and_then(|teams| teams.get("nodes"))
        .and_then(Value::as_array)
        .map(|nodes| {
            nodes
                .iter()
                .filter_map(|team| Some((text(team, "key")?, text(team, "name")?)))
                .take(MAX_SCOPES)
                .collect()
        })
        .unwrap_or_default();
    Ok(Probe {
        account,
        workspace: data
            .get("organization")
            .and_then(|organization| text(organization, "urlKey")),
        scopes,
    })
}

/// `siteOrigin`: `acme`, `acme.atlassian.net` or any page of the site. Https
/// only, because the email and token ride on every request.
pub fn site_origin(site: &str) -> Option<String> {
    let trimmed = site.trim();
    if trimmed.is_empty() {
        return None;
    }
    let named = if trimmed
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        format!("{trimmed}.atlassian.net")
    } else {
        trimmed.to_owned()
    };
    let lower = named.to_ascii_lowercase();
    let rest = if let Some(rest) = lower.strip_prefix("https://") {
        rest
    } else if lower.contains("://") {
        return None;
    } else {
        lower.as_str()
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return None;
    }
    if !host
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '.' || character == '-')
    {
        return None;
    }
    Some(format!("https://{host}"))
}

pub fn basic_auth(email: &str, token: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{email}:{token}")))
}

async fn jira_get(origin: &str, path: &str, auth: &str) -> Result<Response, Refused> {
    transport::http("GET", format!("{origin}{path}"))
        .header("authorization", auth)
        .header("accept", "application/json")
        .header("user-agent", "t3code")
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
        .map_err(|_| refused(false, "Jira could not be reached."))
}

fn jira_refusal(response: &Response) -> Refused {
    match response.status {
        401 | 403 => refused(true, "Jira rejected the API token."),
        429 => refused(false, "Jira's rate limit was reached."),
        404 => refused(false, "Jira could not find that site."),
        status => refused(false, format!("Jira returned HTTP {status}.")),
    }
}

async fn probe_jira(token: &str, fields: &BTreeMap<String, String>) -> Result<Probe, Refused> {
    let Some(origin) = fields.get("site").and_then(|site| site_origin(site)) else {
        return Err(refused(
            true,
            "Enter the Jira site as yourteam.atlassian.net.",
        ));
    };
    let email = fields
        .get("email")
        .map(|email| email.trim())
        .unwrap_or_default();
    if email.is_empty() {
        return Err(refused(true, "Enter the Jira account's email."));
    }
    let auth = basic_auth(email, token);
    let me = jira_get(&origin, "/rest/api/3/myself", &auth).await?;
    if !me.ok() {
        return Err(jira_refusal(&me));
    }
    let Some(body) = me.json() else {
        return Err(refused(false, "Jira returned an unexpected body."));
    };
    let account = text(&body, "displayName")
        .or_else(|| text(&body, "emailAddress"))
        .or_else(|| text(&body, "accountId"))
        .ok_or_else(|| refused(false, "Jira returned an unexpected body."))?;
    let mut scopes: Vec<(String, String)> = Vec::new();
    let mut start_at = 0usize;
    while scopes.len() < MAX_SCOPES {
        let page = jira_get(
            &origin,
            &format!(
                "/rest/api/3/project/search?startAt={start_at}&maxResults={JIRA_PAGE}&orderBy=name"
            ),
            &auth,
        )
        .await?;
        if !page.ok() {
            return Err(jira_refusal(&page));
        }
        let values = page
            .json()
            .and_then(|body| body.get("values").and_then(Value::as_array).cloned())
            .unwrap_or_default();
        let count = values.len();
        for project in values {
            if let (Some(key), Some(name)) = (text(&project, "key"), text(&project, "name")) {
                scopes.push((key, name));
            }
        }
        if count < JIRA_PAGE {
            break;
        }
        start_at += count;
    }
    Ok(Probe {
        account,
        // The workspace is the site its issue URLs name; links elsewhere are foreign.
        workspace: origin.strip_prefix("https://").map(str::to_owned),
        scopes,
    })
}

/// A tracker with no credential stored for it.
fn disconnected(descriptor: &Descriptor, account_id: Option<&str>) -> Value {
    let mut connection = descriptor.to_json();
    if let Some(account_id) = account_id {
        connection.insert("accountId".into(), json!(account_id));
    }
    connection.insert("connected".into(), json!(false));
    connection.insert("account".into(), Value::Null);
    connection.insert("detail".into(), Value::Null);
    connection.insert("scopes".into(), json!([]));
    Value::Object(connection)
}

fn scopes_json(scopes: Vec<(String, String)>) -> Value {
    Value::Array(
        scopes
            .into_iter()
            .map(|(key, name)| json!({ "key": key, "name": name }))
            .collect(),
    )
}

fn fields_json(fields: &BTreeMap<String, String>) -> Value {
    Value::Object(
        fields
            .iter()
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect(),
    )
}

/// A tracker with a credential stored, probed against the tracker.
async fn connection(descriptor: &Descriptor, account: &Account) -> Value {
    let mut connection = descriptor.to_json();
    if let Some(account_id) = &account.account_id {
        connection.insert("accountId".into(), json!(account_id));
    }
    connection.insert("connected".into(), json!(true));
    match probe(account).await {
        Ok(probed) => {
            connection.insert("account".into(), json!(probed.account));
            connection.insert("detail".into(), Value::Null);
            if let Some(workspace) = probed.workspace {
                connection.insert("workspace".into(), json!(workspace));
            }
            connection.insert("scopes".into(), scopes_json(probed.scopes));
        }
        Err(refusal) => {
            // A stored credential that no longer works keeps `connected`.
            connection.insert("account".into(), Value::Null);
            connection.insert("detail".into(), json!(trimmed_detail(&refusal.detail)));
            connection.insert("scopes".into(), json!([]));
        }
    }
    if !account.fields.is_empty() {
        connection.insert("fields".into(), fields_json(&account.fields));
    }
    Value::Object(connection)
}

/// `trackerDetail`: the tracker's own words, or a fixed line when it gave none.
fn trimmed_detail(detail: &str) -> String {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        "The issue tracker request failed.".to_owned()
    } else {
        trimmed.to_owned()
    }
}

async fn list(ctx: &ServiceContext) -> Dispatch {
    let store = read_store(&ctx.state_dir);
    let mut trackers = Vec::new();
    for descriptor in &DESCRIPTORS {
        let first = store
            .accounts
            .iter()
            .find(|account| account.tracker == descriptor.tracker && account.account_id.is_none());
        trackers.push(match first {
            None => disconnected(descriptor, None),
            Some(account) => connection(descriptor, account).await,
        });
    }
    let mut accounts = Vec::new();
    for account in &store.accounts {
        if account.account_id.is_none() {
            continue;
        }
        if let Some(descriptor) = descriptor(&account.tracker) {
            accounts.push(connection(descriptor, account).await);
        }
    }
    // A project bound with an added account goes in `accountBindings`, so an
    // older client never reads another account's scope as the first account's.
    let mut bindings = Map::new();
    let mut account_bindings = Map::new();
    for (project_id, binding) in &store.bindings {
        let target = if binding.account_id.is_none() {
            &mut bindings
        } else {
            &mut account_bindings
        };
        target.insert(project_id.clone(), binding.to_json());
    }
    Dispatch::Success(json!({
        "trackers": trackers,
        "accounts": accounts,
        "bindings": bindings,
        "accountBindings": account_bindings,
    }))
}

struct ConnectInput {
    tracker: String,
    account_id: Option<String>,
    add_account: bool,
    token: Option<String>,
    fields: BTreeMap<String, String>,
}

fn connect_input(tag: &str, payload: &Value) -> Decoded<ConnectInput> {
    let fields = Payload::new(tag, payload)?;
    let token = match fields.get("token") {
        Some(Value::Null) | None => None,
        Some(_) => {
            let token = fields.trimmed("token")?;
            if token.chars().count() > MAX_TOKEN {
                return Err(fields.invalid("token", "at most 4096 characters"));
            }
            Some(token)
        }
    };
    let values = fields.record("fields", MAX_FIELD)?.unwrap_or_default();
    Ok(ConnectInput {
        tracker: fields.trimmed("tracker")?,
        account_id: fields.optional_trimmed("accountId")?,
        add_account: fields.flag("addAccount")?.unwrap_or(false),
        token,
        fields: values.into_iter().collect(),
    })
}

/// Disconnects an account: the credential goes, and so do the bindings that
/// pointed at it, which would otherwise only produce errors in every listing.
fn disconnect(ctx: &ServiceContext, descriptor: &Descriptor, input: &ConnectInput) -> Dispatch {
    let mut store = read_store(&ctx.state_dir);
    if input.add_account {
        return failure(
            descriptor.tracker,
            "failed",
            "A new account needs a credential.",
        );
    }
    let account_id = match require_account(&store, descriptor.tracker, input.account_id.as_deref())
    {
        Err(rejected) => return rejected,
        Ok(account_id) => account_id,
    };
    store.accounts.retain(|account| {
        account.tracker != descriptor.tracker || account.account_id != account_id
    });
    store.bindings.retain(|_, binding| {
        binding.tracker != descriptor.tracker || binding.account_id != account_id
    });
    if write_store(&ctx.state_dir, &store).is_err() {
        return failure(
            descriptor.tracker,
            "failed",
            "The credential could not be removed.",
        );
    }
    Dispatch::Success(disconnected(descriptor, account_id.as_deref()))
}

async fn connect(ctx: &ServiceContext, input: &ConnectInput) -> Dispatch {
    let Some(descriptor) = descriptor(&input.tracker) else {
        return failure(
            &input.tracker,
            "unknown-tracker",
            "This server has no such issue tracker.",
        );
    };
    let Some(token) = input.token.clone() else {
        return disconnect(ctx, descriptor, input);
    };
    let mut credential = BTreeMap::new();
    for (key, label, _) in descriptor.fields {
        let Some(value) = input.fields.get(*key).filter(|value| !value.is_empty()) else {
            return failure(
                &input.tracker,
                "rejected",
                format!(
                    "{} needs its {} too.",
                    descriptor.display_name,
                    label.to_ascii_lowercase()
                ),
            );
        };
        credential.insert((*key).to_owned(), value.clone());
    }
    let candidate = Account {
        tracker: descriptor.tracker.to_owned(),
        account_id: None,
        token,
        fields: credential.clone(),
    };
    // The tracker is asked before anything is stored, as the original does.
    let probed = match probe(&candidate).await {
        Err(refusal) => {
            return failure(
                &input.tracker,
                if refusal.unauthenticated {
                    "rejected"
                } else {
                    "failed"
                },
                trimmed_detail(&refusal.detail),
            );
        }
        Ok(probed) => probed,
    };
    let mut store = read_store(&ctx.state_dir);
    let account_id = if input.add_account {
        Some(uuid::Uuid::new_v4().to_string())
    } else {
        match require_account(&store, descriptor.tracker, input.account_id.as_deref()) {
            Err(rejected) => return rejected,
            Ok(account_id) => account_id,
        }
    };
    let held_elsewhere = store.accounts.iter().any(|stored| {
        stored.tracker == descriptor.tracker
            && stored.account_id != account_id
            && stored.token == candidate.token
            && stored.fields == candidate.fields
    });
    if held_elsewhere {
        return failure(
            &input.tracker,
            "failed",
            "This credential is already connected as another account.",
        );
    }
    store.accounts.retain(|account| {
        account.tracker != descriptor.tracker || account.account_id != account_id
    });
    store.accounts.push(Account {
        account_id: account_id.clone(),
        ..candidate
    });
    if write_store(&ctx.state_dir, &store).is_err() {
        return failure(
            &input.tracker,
            "failed",
            "The credential could not be stored.",
        );
    }
    let mut connection = descriptor.to_json();
    if let Some(account_id) = &account_id {
        connection.insert("accountId".into(), json!(account_id));
    }
    connection.insert("connected".into(), json!(true));
    connection.insert("account".into(), json!(probed.account));
    connection.insert("detail".into(), Value::Null);
    if let Some(workspace) = probed.workspace {
        connection.insert("workspace".into(), json!(workspace));
    }
    connection.insert("scopes".into(), scopes_json(probed.scopes));
    if !credential.is_empty() {
        connection.insert("fields".into(), fields_json(&credential));
    }
    Dispatch::Success(Value::Object(connection))
}

/// An account id a client names must be one this server saved.
fn require_account(
    store: &Store,
    tracker: &str,
    account_id: Option<&str>,
) -> Result<Option<String>, Dispatch> {
    let Some(account_id) = account_id else {
        return Ok(None);
    };
    let saved = store.accounts.iter().any(|account| {
        account.tracker == tracker && account.account_id.as_deref() == Some(account_id)
    });
    if saved {
        Ok(Some(account_id.to_owned()))
    } else {
        Err(failure(
            tracker,
            "failed",
            "This account is not saved on the server.",
        ))
    }
}

struct BindInput {
    project_id: String,
    binding: Option<Binding>,
    account_id: Option<String>,
}

fn bind_input(tag: &str, payload: &Value) -> Decoded<BindInput> {
    let fields = Payload::new(tag, payload)?;
    let project_id = fields.trimmed("projectId")?;
    let binding = match fields.object("binding")? {
        None => None,
        Some(binding) => Some(Binding {
            tracker: binding.trimmed("tracker")?,
            account_id: binding.optional_trimmed("accountId")?,
            scope: binding.trimmed("scope")?,
            additional_scopes: binding
                .trimmed_list("additionalScopes", MAX_SCOPES, MAX_FIELD)?
                .unwrap_or_default(),
        }),
    };
    Ok(BindInput {
        project_id,
        binding,
        account_id: fields.optional_trimmed("accountId")?,
    })
}

fn bind_project(ctx: &ServiceContext, input: &BindInput) -> Dispatch {
    let mut store = read_store(&ctx.state_dir);
    match &input.binding {
        None => {
            // An unbind that does not name the binding's account leaves it alone,
            // because an older client cannot see which account bound a project.
            if let Some(current) = store.bindings.get(&input.project_id)
                && current.account_id.as_deref() != input.account_id.as_deref()
            {
                return Dispatch::Success(Value::Null);
            }
            store.bindings.remove(&input.project_id);
        }
        Some(binding) => {
            let Some(descriptor) = descriptor(&binding.tracker) else {
                return failure(
                    &binding.tracker,
                    "unknown-tracker",
                    "This server has no such issue tracker.",
                );
            };
            if let Err(rejected) =
                require_account(&store, descriptor.tracker, binding.account_id.as_deref())
            {
                return rejected;
            }
            store
                .bindings
                .insert(input.project_id.clone(), binding.clone());
        }
    }
    // Unbinding names no tracker; the first registered one carries any report.
    let tracker = match &input.binding {
        Some(binding) => binding.tracker.as_str(),
        None => any_tracker(),
    };
    if write_store(&ctx.state_dir, &store).is_err() {
        return failure(tracker, "failed", "The project binding could not be saved.");
    }
    Dispatch::Success(Value::Null)
}

/// The standalone tracker a project reads beside its git host, for the issue
/// methods: which tracker, which scopes, and the account to read them with.
pub struct ProjectBinding {
    pub tracker: String,
    pub scopes: Vec<String>,
    pub account_id: Option<String>,
}

pub fn project_binding(state_dir: &Path, project_id: &str) -> Option<ProjectBinding> {
    let store = read_store(state_dir);
    let binding = store.bindings.get(project_id)?;
    let mut scopes = vec![binding.scope.clone()];
    scopes.extend(binding.additional_scopes.iter().cloned());
    Some(ProjectBinding {
        tracker: binding.tracker.clone(),
        scopes,
        account_id: binding.account_id.clone(),
    })
}

/// What a standalone tracker reads with.
pub struct Credential {
    pub token: String,
    pub fields: BTreeMap<String, String>,
}

/// The account a binding names, else the tracker's first, which predates
/// accounts and is what a binding without one meant.
pub fn credential(state_dir: &Path, tracker: &str, account_id: Option<&str>) -> Option<Credential> {
    let store = read_store(state_dir);
    let account = store.accounts.iter().find(|account| {
        account.tracker == tracker
            && account_id.is_none_or(|wanted| account.account_id.as_deref() == Some(wanted))
    })?;
    Some(Credential {
        token: account.token.clone(),
        fields: account.fields.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(dir: &Path) -> ServiceContext {
        ServiceContext {
            state_dir: dir.to_path_buf(),
            workspace_root: dir.to_path_buf(),
            granted_scopes: Vec::new(),
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("forge-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn describes_both_trackers_as_the_settings_page_needs() {
        let linear = Value::Object(DESCRIPTORS[0].to_json());
        assert_eq!(linear["scopeNoun"], json!("team"));
        assert_eq!(linear["credential"]["label"], json!("Personal API key"));
        // Linear's key alone identifies it, so its credential asks for no fields.
        assert!(linear["credential"].get("fields").is_none());
        let jira = Value::Object(DESCRIPTORS[1].to_json());
        assert_eq!(jira["credential"]["fields"][0]["key"], json!("site"));
        assert_eq!(
            jira["credential"]["fields"][1]["placeholder"],
            json!("you@example.com")
        );
    }

    #[test]
    fn reads_a_jira_site_https_only() {
        assert_eq!(
            site_origin("acme").as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(
            site_origin("acme.atlassian.net").as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(
            site_origin("https://acme.atlassian.net/jira/software").as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(site_origin("http://acme.atlassian.net"), None);
        assert_eq!(site_origin("acme.atlassian.net:8443"), None);
        // A bare word is the site's name, so only a host with no dot of its
        // own is refused.
        assert_eq!(
            site_origin("localhost").as_deref(),
            Some("https://localhost.atlassian.net")
        );
        assert_eq!(site_origin("acme_corp"), None);
        assert_eq!(site_origin("  "), None);
    }

    #[test]
    fn encodes_jira_basic_auth() {
        assert_eq!(
            basic_auth("you@example.com", "token"),
            "Basic eW91QGV4YW1wbGUuY29tOnRva2Vu"
        );
    }

    #[test]
    fn round_trips_the_store() {
        let dir = temp("trackers");
        let store = Store {
            accounts: vec![Account {
                tracker: LINEAR.to_owned(),
                account_id: Some("a1".to_owned()),
                token: "lin_api_x".to_owned(),
                fields: BTreeMap::new(),
            }],
            bindings: BTreeMap::from([(
                "project-1".to_owned(),
                Binding {
                    tracker: LINEAR.to_owned(),
                    account_id: Some("a1".to_owned()),
                    scope: "ENG".to_owned(),
                    additional_scopes: vec!["OPS".to_owned()],
                },
            )]),
        };
        write_store(&dir, &store).unwrap();
        let read = read_store(&dir);
        assert_eq!(read.accounts.len(), 1);
        assert_eq!(read.accounts[0].token, "lin_api_x");
        let binding = read.bindings.get("project-1").unwrap();
        assert_eq!(binding.scope, "ENG");
        assert_eq!(binding.additional_scopes, vec!["OPS".to_owned()]);
        let resolved = project_binding(&dir, "project-1").unwrap();
        assert_eq!(resolved.tracker, LINEAR);
        assert_eq!(resolved.scopes, vec!["ENG".to_owned(), "OPS".to_owned()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn refuses_an_unknown_tracker_and_a_missing_jira_field() {
        let dir = temp("connect");
        let ctx = context(&dir);
        let unknown = connect(
            &ctx,
            &ConnectInput {
                tracker: "notion".to_owned(),
                account_id: None,
                add_account: false,
                token: Some("x".to_owned()),
                fields: BTreeMap::new(),
            },
        )
        .await;
        let Dispatch::Failure(error) = unknown else {
            panic!("expected a refusal");
        };
        assert_eq!(error["reason"], json!("unknown-tracker"));
        let incomplete = connect(
            &ctx,
            &ConnectInput {
                tracker: JIRA.to_owned(),
                account_id: None,
                add_account: false,
                token: Some("x".to_owned()),
                fields: BTreeMap::from([("site".to_owned(), "acme".to_owned())]),
            },
        )
        .await;
        let Dispatch::Failure(error) = incomplete else {
            panic!("expected a refusal");
        };
        assert_eq!(error["reason"], json!("rejected"));
        assert_eq!(error["detail"], json!("Jira needs its account email too."));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn lists_both_trackers_disconnected_and_keeps_bindings_apart() {
        let dir = temp("list");
        let ctx = context(&dir);
        let Dispatch::Success(listed) = list(&ctx).await else {
            panic!("expected a listing");
        };
        assert_eq!(listed["trackers"][0]["tracker"], json!("linear"));
        assert_eq!(listed["trackers"][0]["connected"], json!(false));
        assert_eq!(listed["trackers"][1]["tracker"], json!("jira"));
        assert_eq!(listed["accounts"], json!([]));

        // A first-account binding and an added-account binding are reported apart.
        let store = Store {
            accounts: vec![
                Account {
                    tracker: LINEAR.to_owned(),
                    account_id: None,
                    token: "first".to_owned(),
                    fields: BTreeMap::new(),
                },
                Account {
                    tracker: LINEAR.to_owned(),
                    account_id: Some("a2".to_owned()),
                    token: "second".to_owned(),
                    fields: BTreeMap::new(),
                },
            ],
            bindings: BTreeMap::from([
                (
                    "p1".to_owned(),
                    Binding {
                        tracker: LINEAR.to_owned(),
                        account_id: None,
                        scope: "ENG".to_owned(),
                        additional_scopes: Vec::new(),
                    },
                ),
                (
                    "p2".to_owned(),
                    Binding {
                        tracker: LINEAR.to_owned(),
                        account_id: Some("a2".to_owned()),
                        scope: "OPS".to_owned(),
                        additional_scopes: Vec::new(),
                    },
                ),
            ]),
        };
        write_store(&dir, &store).unwrap();
        let unbind_other_account = bind_project(
            &ctx,
            &BindInput {
                project_id: "p2".to_owned(),
                binding: None,
                account_id: None,
            },
        );
        assert!(matches!(
            unbind_other_account,
            Dispatch::Success(Value::Null)
        ));
        // The binding another account made is still there.
        assert!(project_binding(&dir, "p2").is_some());
        std::fs::remove_dir_all(&dir).ok();
    }
}
