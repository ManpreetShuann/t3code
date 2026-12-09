//! Isolated, static initial config for a generated signed original socket.
//! Never reads host configuration, registers routes, or mints authorization.

use std::{net::SocketAddr, path::Path};

use axum::{extract::Query, http::Uri};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use t3_native_protocol::{AuthDescriptor, EnvironmentDescriptor};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::services::orch_engine::{
    bound_acp_app_handoff::OriginalDispatchStartupShell,
    bound_acp_original_projects::BoundAcpOriginalProjectSnapshot,
};

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "stock_synthetic_launch_catalog.rs"]
mod stock_synthetic_launch_catalog;

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "original_generated_provider_mode_limits.rs"]
pub(in crate::auth) mod original_generated_provider_mode_limits;

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "original_generated_provider_refresh.rs"]
pub(in crate::auth) mod original_generated_provider_refresh;

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
use super::original_generated_favicon::{GeneratedFaviconKey, GeneratedFaviconRequest};
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
use std::sync::{Arc, OnceLock, Weak};

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[derive(Clone)]
pub(in crate::auth) struct SyntheticCatalogRegistration {
    binding: Arc<OnceLock<(Weak<()>, OffsetDateTime)>>,
    favicon_key: Arc<GeneratedFaviconKey>,
    environment: String,
    bind: SocketAddr,
    project: String,
    instance: String,
    model: &'static str,
}

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
impl SyntheticCatalogRegistration {
    pub(in crate::auth) fn new(
        environment: &EnvironmentDescriptor,
        bind: SocketAddr,
        scope: &crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateScope,
    ) -> Option<Self> {
        if !stock_synthetic_launch_catalog::SyntheticLaunchCatalog::supports_scope(
            scope.instance.as_str(),
            scope.model,
            "approval-required",
        ) {
            return None;
        }
        Some(Self {
            binding: Arc::new(OnceLock::new()),
            favicon_key: Arc::new(GeneratedFaviconKey::fresh().ok()?),
            environment: environment.environment_id.clone(),
            bind,
            project: scope.project.as_str().to_owned(),
            instance: scope.instance.as_str().to_owned(),
            model: scope.model,
        })
    }

    pub(in crate::auth) fn register(&self, alive: Weak<()>) -> bool {
        let Some(_live) = alive.upgrade() else {
            return false;
        };
        self.binding.set((alive, OffsetDateTime::now_utc())).is_ok()
    }

    fn matches(
        &self,
        environment: &EnvironmentDescriptor,
        bind: SocketAddr,
        project: &str,
    ) -> bool {
        self.environment == environment.environment_id
            && self.bind == bind
            && self.project == project
    }

    pub(in crate::auth) fn favicon_exit(
        &self,
        request: &GeneratedFaviconRequest,
        verified_workspace: &str,
    ) -> Option<Value> {
        let (witness, _) = self.binding.get()?;
        let _live = witness.upgrade()?;
        request.missing_exit(verified_workspace, &self.favicon_key)
    }

    fn snapshot(&self) -> Option<stock_synthetic_launch_catalog::SyntheticLaunchCatalog> {
        let (alive, checked_at) = self.binding.get()?;
        let _live = alive.upgrade()?;
        stock_synthetic_launch_catalog::SyntheticLaunchCatalog::for_running_fixture(
            &self.instance,
            self.model,
            "approval-required",
            *checked_at,
        )
    }
}

const MAX_REQUEST_BYTES: usize = 4 * 1024;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "subscribeServerConfig")]
    Config,
    #[serde(rename = "server.probe")]
    Probe,
    #[serde(rename = "subscribeServerLifecycle")]
    Lifecycle,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request<P> {
    #[serde(rename = "_tag")]
    _kind: Kind,
    #[serde(rename = "tag")]
    method: Method,
    id: Value,
    #[serde(rename = "payload")]
    payload: P,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace: Option<String>,
    #[serde(rename = "spanId")]
    _span: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

// These are preferences only. A generated config has no provider/keybinding
// deltas or machine catalogs to omit, and it must not advertise those streams.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    #[serde(default, rename = "omitKeybindings", deserialize_with = "present_bool")]
    _omit_keybindings: bool,
    #[serde(
        default,
        rename = "environmentThemes",
        deserialize_with = "present_bool"
    )]
    _environment_themes: bool,
    #[serde(
        default,
        rename = "usageLimitSources",
        deserialize_with = "present_bool"
    )]
    _usage_limit_sources: bool,
    #[serde(default, rename = "hostPressure", deserialize_with = "present_bool")]
    _host_pressure: bool,
    #[serde(
        default,
        rename = "usageLimitsCommand",
        deserialize_with = "present_bool"
    )]
    _usage_limits_command: bool,
    #[serde(
        default,
        rename = "workspaceSnapshotsOnDemand",
        deserialize_with = "present_bool"
    )]
    _workspace_snapshots_on_demand: bool,
    #[serde(
        default,
        rename = "providerCatalogsOnDemand",
        deserialize_with = "present_bool"
    )]
    _provider_catalogs_on_demand: bool,
    #[serde(
        default,
        rename = "providerCatalogDigests",
        deserialize_with = "present_bool"
    )]
    _provider_catalog_digests: bool,
    #[serde(
        default,
        rename = "providerStatusDeltas",
        deserialize_with = "present_bool"
    )]
    _provider_status_deltas: bool,
}

fn present_bool<'de, D: Deserializer<'de>>(de: D) -> Result<bool, D::Error> {
    bool::deserialize(de)
}

fn valid_request_id(id: &Value) -> bool {
    id.as_str().is_some_and(|text| {
        !text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
    }) || id
        .as_i64()
        .is_some_and(|number| number.unsigned_abs() <= MAX_SAFE_INTEGER)
}

pub(in crate::auth) fn decode_config_request(raw: &str) -> Option<Value> {
    let frame = decode_request::<Options>(raw)?;
    matches!(frame.method, Method::Config).then_some(frame.id)
}

pub(in crate::auth) fn decode_probe_request(raw: &str) -> Option<Value> {
    let frame = decode_request::<Value>(raw)?;
    (matches!(frame.method, Method::Probe)
        && frame
            .payload
            .as_object()
            .is_some_and(|args| args.is_empty()))
    .then_some(frame.id)
}

pub(in crate::auth) fn decode_lifecycle_request(raw: &str) -> Option<Value> {
    let frame = decode_request::<Value>(raw)?;
    (matches!(frame.method, Method::Lifecycle)
        && frame
            .payload
            .as_object()
            .is_some_and(|args| args.is_empty()))
    .then_some(frame.id)
}

fn decode_request<'a, P: Deserialize<'a>>(raw: &'a str) -> Option<Request<P>> {
    if raw.len() > MAX_REQUEST_BYTES || !raw.trim_start().starts_with('{') {
        return None;
    }
    let frame: Request<P> = serde_json::from_str(raw).ok()?;
    valid_request_id(&frame.id).then_some(frame)
}

pub(in crate::auth) fn probe_exit(id: &Value) -> Option<Value> {
    let timestamp = OffsetDateTime::now_utc().format(&Rfc3339).ok()?;
    Some(super::success(id, json!({"serverTime":timestamp})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SignedUpgrade {
    orchestration_protocol: String,
    ws_ticket: String,
    frame_parts: Option<String>,
    client_capabilities: Option<String>,
}

/// The unchanged session factory advertises frameParts=1. Treat it only as
/// a bounded capability hint: never as authentication or ticket exemption.
pub(in crate::auth) fn allowed_configured_upgrade_query(uri: &Uri) -> bool {
    let Ok(Query(query)) = Query::<SignedUpgrade>::try_from_uri(uri) else {
        return false;
    };
    query.orchestration_protocol == "2"
        && query.frame_parts.as_deref().is_none_or(|hint| hint == "1")
        && query
            .client_capabilities
            .as_deref()
            .is_none_or(|hint| hint == "settingsSecretReferences,httpUsageLimitSources")
        && query.ws_ticket.len() == 64
        && query
            .ws_ticket
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone)]
pub(in crate::auth) struct ConfigFixture {
    environment: EnvironmentDescriptor,
    cwd: String,
    keybindings_path: String,
    logs_path: String,
    cookie_name: String,
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    catalog: Option<SyntheticCatalogRegistration>,
}

impl ConfigFixture {
    /// The startup shell is sealed from the generated owner's verified data.
    /// Store paths are diagnostic strings beside that workspace, never opened.
    pub(in crate::auth) fn new(
        environment: EnvironmentDescriptor,
        bind: SocketAddr,
        startup_shell: &OriginalDispatchStartupShell,
    ) -> Option<Self> {
        let view: Value = serde_json::from_slice(startup_shell.json_if_open()?).ok()?;
        let [project] = view["projects"].as_array()?.as_slice() else {
            return None;
        };
        Self::from_generated_workspace(environment, bind, project["workspaceRoot"].as_str()?)
    }

    pub(in crate::auth) fn from_generated_workspace(
        environment: EnvironmentDescriptor,
        bind: SocketAddr,
        workspace: &str,
    ) -> Option<Self> {
        let id = Uuid::parse_str(&environment.environment_id).ok()?;
        if id.is_nil()
            || id.hyphenated().to_string() != environment.environment_id
            || environment.orchestration_protocol_version != Some(2)
            || environment.capabilities.repository_identity
            || !bind.ip().is_loopback()
            || bind.port() == 0
            || workspace.len() > 4096
            || workspace.trim() != workspace
            || workspace.chars().any(char::is_control)
        {
            return None;
        }
        let workspace_path = Path::new(workspace);
        if !workspace_path.is_absolute() || workspace_path.file_name()?.to_str()? != "workspace" {
            return None;
        }
        let state = workspace_path.parent()?.join("state");
        Some(Self {
            environment,
            cwd: workspace.to_owned(),
            keybindings_path: state.join("keybindings.json").to_str()?.to_owned(),
            logs_path: state.join("logs").to_str()?.to_owned(),
            cookie_name: format!("t3_native_{}_{}", id.simple(), bind.port()),
            #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
            catalog: None,
        })
    }

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(in crate::auth) fn with_synthetic_catalog(
        mut self,
        bind: SocketAddr,
        project: &str,
        registration: SyntheticCatalogRegistration,
    ) -> Option<Self> {
        if !registration.matches(&self.environment, bind, project) {
            return None;
        }
        self.catalog = Some(registration);
        Some(self)
    }

    /// An authentic generated project snapshot is the sole welcome source.
    /// No bootstrap target or readiness is inferred from the reserved IDs.
    pub(in crate::auth) fn generated_lifecycle_chunk(
        id: &Value,
        environment: EnvironmentDescriptor,
        bind: SocketAddr,
        projects: &BoundAcpOriginalProjectSnapshot,
        auth: AuthDescriptor,
    ) -> Option<Value> {
        let scope = projects.project_id();
        let view = serde_json::to_value(projects).ok()?;
        let [project] = view["projects"].as_array()?.as_slice() else {
            return None;
        };
        let workspace = project["workspaceRoot"].as_str()?;
        let config = Self::from_generated_workspace(environment, bind, workspace)?;
        config.welcome_from_project(id, scope, project, &auth)
    }

    pub(in crate::auth) fn bound_lifecycle_chunk(
        &self,
        id: &Value,
        projects: &BoundAcpOriginalProjectSnapshot,
        auth: AuthDescriptor,
    ) -> Option<Value> {
        let scope = projects.project_id();
        let view = serde_json::to_value(projects).ok()?;
        let [project] = view["projects"].as_array()?.as_slice() else {
            return None;
        };
        self.welcome_from_project(id, scope, project, &auth)
    }

    fn welcome_from_project(
        &self,
        id: &Value,
        scope: &str,
        project: &Value,
        auth: &AuthDescriptor,
    ) -> Option<Value> {
        let project_name = project["title"].as_str()?;
        if !valid_request_id(id)
            || scope.is_empty()
            || project["id"].as_str()? != scope
            || project["workspaceRoot"].as_str()? != self.cwd
            || project_name.is_empty()
            || project_name.len() > 256
            || project_name.trim() != project_name
            || project_name.chars().any(char::is_control)
            || !self.permits_snapshot(auth)
        {
            return None;
        }
        Some(super::chunk(
            id,
            vec![json!({
                "version":1, "sequence":1, "type":"welcome",
                "payload":{
                    "environment": self.environment,
                    "cwd": self.cwd,
                    "projectName": project_name,
                },
            })],
        ))
    }

    fn permits_snapshot(&self, auth: &AuthDescriptor) -> bool {
        auth.session_cookie_name == self.cookie_name
            && auth.policy == "desktop-managed-local"
            && auth.session_methods == ["browser-session-cookie"]
            && auth.bootstrap_methods.is_empty()
    }

    pub(in crate::auth) fn environment(&self) -> &EnvironmentDescriptor {
        &self.environment
    }

    pub(in crate::auth) fn workspace(&self) -> &str {
        &self.cwd
    }

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(in crate::auth) fn has_live_synthetic_catalog(&self) -> bool {
        self.catalog
            .as_ref()
            .and_then(SyntheticCatalogRegistration::snapshot)
            .is_some()
    }

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(in crate::auth) fn generated_favicon_exit(
        &self,
        request: &GeneratedFaviconRequest,
    ) -> Option<Value> {
        self.catalog
            .as_ref()?
            .favicon_exit(request, self.workspace())
    }

    pub(in crate::auth) fn matches_cookie(&self, cookie_name: &str) -> bool {
        self.cookie_name == cookie_name
    }

    /// Call only within the existing signed session. The caller must keep
    /// the config stream open after the snapshot; this produces no Exit.
    pub(in crate::auth) fn snapshot_chunk(
        &self,
        id: &Value,
        auth: AuthDescriptor,
    ) -> Option<Value> {
        if !valid_request_id(id) || !self.permits_snapshot(&auth) {
            return None;
        }
        let (providers, settings) = (json!([]), json!({}));
        #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
        let (providers, settings) = match self
            .catalog
            .as_ref()
            .and_then(SyntheticCatalogRegistration::snapshot)
        {
            Some(catalog) => (catalog.providers, catalog.settings),
            None => (providers, settings),
        };
        Some(super::chunk(
            id,
            vec![json!({"version":1,"type":"snapshot","config":{
                "environment":self.environment,
                "auth":auth,
                "cwd":self.cwd,
                "keybindingsConfigPath":self.keybindings_path,
                "keybindings":[],
                "issues":[],
                "providers":providers,
                "availableEditors":[],
                "observability":{
                    "logsDirectoryPath":self.logs_path,
                    "localTracingEnabled":false,
                    "otlpTracesEnabled":false,
                    "otlpMetricsEnabled":false,
                    "otlpLogsEnabled":false,
                },
                "settings":settings,
            }})],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    #[test]
    fn parked_catalog_is_exact_single_registration_and_dies_with_task() {
        use crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateIntake;
        let (intake, _task) = ClientThreadCreateIntake::new().unwrap();
        let scope = intake.scope();
        let environment = EnvironmentDescriptor {
            environment_id: Uuid::new_v4().to_string(),
            label: "Synthetic catalog witness".to_owned(),
            platform: t3_native_protocol::Platform::current(),
            server_version: "0-rust-preview".to_owned(),
            capabilities: t3_native_protocol::Capabilities::default(),
            orchestration_protocol_version: Some(2),
        };
        let bind = "127.0.0.1:46100".parse().unwrap();
        let config = ConfigFixture::from_generated_workspace(
            environment.clone(),
            bind,
            "/generated/catalog/workspace",
        )
        .unwrap();
        let registration = SyntheticCatalogRegistration::new(&environment, bind, scope).unwrap();
        assert!(
            config
                .clone()
                .with_synthetic_catalog(bind, "foreign-project", registration.clone())
                .is_none()
        );
        assert!(
            config
                .clone()
                .with_synthetic_catalog(
                    "127.0.0.1:46101".parse().unwrap(),
                    scope.project.as_str(),
                    registration.clone()
                )
                .is_none()
        );
        let fixture = config
            .with_synthetic_catalog(bind, scope.project.as_str(), registration.clone())
            .unwrap();
        let snapshot = || {
            let auth = AuthDescriptor {
                policy: "desktop-managed-local",
                bootstrap_methods: &[],
                session_methods: &["browser-session-cookie"],
                session_cookie_name: fixture.cookie_name.clone(),
            };
            fixture.snapshot_chunk(&json!("ready"), auth).unwrap()
        };
        assert_eq!(snapshot()["values"][0]["config"]["providers"], json!([]));
        assert!(!registration.register(Weak::new()));
        let task_lifetime = Arc::new(());
        assert!(registration.register(Arc::downgrade(&task_lifetime)));
        assert!(!registration.register(Arc::downgrade(&task_lifetime)));
        assert_eq!(
            snapshot()["values"][0]["config"]["providers"][0]["instanceId"],
            scope.instance.as_str()
        );
        drop(task_lifetime);
        assert_eq!(snapshot()["values"][0]["config"]["providers"], json!([]));
    }

    #[test]
    fn initial_config_request_is_exact_and_bounded() {
        let raw = r#"{"_tag":"Request","id":"startup","tag":"subscribeServerConfig",
            "headers":[],"payload":{"workspaceSnapshotsOnDemand":true,"omitKeybindings":false}}"#;
        assert_eq!(decode_config_request(raw), Some(json!("startup")));
        for invalid in [
            raw.replace("subscribeServerConfig", "server.getConfig"),
            raw.replace(r#""startup""#, "9007199254740992"),
            raw.replace("true", "null"),
            raw.replace("true", "true,\"workspaceSnapshotsOnDemand\":true"),
            raw.replace("omitKeybindings", "hostPath"),
            format!("{}{raw}", " ".repeat(MAX_REQUEST_BYTES)),
        ] {
            assert_eq!(decode_config_request(&invalid), None);
        }
    }

    #[test]
    fn lifecycle_requires_exact_empty_object_and_welcome_has_only_witnessed_fields() {
        let raw = r#"{"_tag":"Request","id":"hello","tag":"subscribeServerLifecycle","headers":[],"payload":{}}"#;
        let id = decode_lifecycle_request(raw).expect("empty lifecycle request");
        assert_eq!(id, "hello");
        assert!(decode_config_request(raw).is_none());
        assert!(decode_probe_request(raw).is_none());
        for malformed in [
            raw.replace(r#""payload":{}"#, r#""payload":{"ready":true}"#),
            raw.replace(r#""payload":{}"#, r#""payload":null"#),
            raw.replace(r#""payload":{}"#, r#""payload":[] "#),
            raw.replace(r#","payload":{}"#, ""),
            raw.replace(r#""payload":{}"#, r#""payload":{},"payload":{}"#),
            raw.replace(r#""hello""#, "9007199254740992"),
            format!("{}{raw}", " ".repeat(MAX_REQUEST_BYTES)),
        ] {
            assert!(decode_lifecycle_request(&malformed).is_none());
        }
        let environment: EnvironmentDescriptor = serde_json::from_value(json!({
            "environmentId":"bcd4504b-ea4f-4671-997b-8e0040425f0b","label":"Fixture witness",
            "platform":{"os":"linux","arch":"x64"},"serverVersion":"0.0.0",
            "capabilities":{"repositoryIdentity":false},"orchestrationProtocolVersion":2,
        }))
        .unwrap();
        let config = ConfigFixture::from_generated_workspace(
            environment.clone(),
            "127.0.0.1:4567".parse().unwrap(),
            "/tmp/fixture/workspace",
        )
        .unwrap();
        let auth = AuthDescriptor {
            policy: "desktop-managed-local",
            bootstrap_methods: &[],
            session_methods: &["browser-session-cookie"],
            session_cookie_name: config.cookie_name.clone(),
        };
        let project =
            json!({"id":"owned","title":"Actual title","workspaceRoot":"/tmp/fixture/workspace"});
        let reply = config
            .welcome_from_project(&id, "owned", &project, &auth)
            .unwrap();
        assert_eq!(
            reply,
            json!({
                "_tag":"Chunk","requestId":"hello","values":[{
                    "version":1,"sequence":1,"type":"welcome","payload":{
                        "environment":environment,"cwd":"/tmp/fixture/workspace",
                        "projectName":"Actual title",
                    },
                }],
            })
        );
        assert!(
            config
                .welcome_from_project(&id, "foreign", &project, &auth)
                .is_none()
        );
        let foreign =
            json!({"id":"owned","title":"Actual title","workspaceRoot":"/tmp/foreign/workspace"});
        assert!(
            config
                .welcome_from_project(&id, "owned", &foreign, &auth)
                .is_none()
        );
        let expired = AuthDescriptor {
            bootstrap_methods: &["desktop-bootstrap"],
            ..auth
        };
        assert!(
            config
                .welcome_from_project(&id, "owned", &project, &expired)
                .is_none()
        );
    }

    #[test]
    fn probe_requires_empty_object_and_returns_current_utc_on_unary_exit() {
        let raw =
            r#"{"_tag":"Request","id":"probe","tag":"server.probe","headers":[],"payload":{}}"#;
        let id = decode_probe_request(raw).expect("empty probe");
        assert_eq!(id, "probe");
        assert!(decode_config_request(raw).is_none());
        for malformed in [
            raw.replace(r#""payload":{}"#, r#""payload":{"ignored":true}"#),
            raw.replace(r#""payload":{}"#, r#""payload":null"#),
            raw.replace(r#""payload":{}"#, r#""payload":[]"#),
            raw.replace(r#","payload":{}"#, ""),
            raw.replace(r#""payload":{}"#, r#""payload":{},"payload":{}"#),
            raw.replace(r#""probe""#, "9007199254740992"),
            format!("{}{raw}", " ".repeat(MAX_REQUEST_BYTES)),
        ] {
            assert!(decode_probe_request(&malformed).is_none(), "{malformed}");
        }
        let before = OffsetDateTime::now_utc();
        let reply = probe_exit(&id).expect("clock reply");
        let after = OffsetDateTime::now_utc();
        assert_eq!(reply["_tag"], "Exit");
        assert_eq!(reply["requestId"], id);
        assert_eq!(reply["exit"]["_tag"], "Success");
        let server_time = reply["exit"]["value"]["serverTime"].as_str().unwrap();
        assert!(server_time.ends_with('Z'));
        let reported = OffsetDateTime::parse(server_time, &Rfc3339).unwrap();
        let tolerance = time::Duration::seconds(1);
        assert!(reported >= before - tolerance && reported <= after + tolerance);
    }

    #[test]
    fn configured_query_adds_only_the_pinned_capability_to_an_exact_ticket() {
        let ticket = "a".repeat(64);
        let exact = format!("/ws?orchestrationProtocol=2&wsTicket={ticket}");
        for suffix in ["", "&frameParts=1"] {
            let uri = format!("{exact}{suffix}").parse().unwrap();
            assert!(allowed_configured_upgrade_query(&uri));
        }
        for malformed in [
            "/ws?orchestrationProtocol=2&frameParts=1".to_owned(),
            format!(
                "{exact}&clientCapabilities=settings-secret-references%2Chttp-usage-limit-sources"
            ),
            format!("{exact}&clientCapabilities=settingsSecretReferences%2Cunknown"),
            format!("{exact}&frameParts=0"),
            format!("{exact}&frameParts=1&frameParts=1"),
            format!("{exact}&frameParts=1&bogus=1"),
            format!("{exact}&wsTicket={ticket}"),
        ] {
            assert!(!allowed_configured_upgrade_query(
                &malformed.parse().unwrap()
            ));
        }
    }

    #[test]
    fn generated_config_chunk_binds_the_same_environment_cookie_and_scratch_paths() {
        let id = Uuid::new_v4();
        let environment = EnvironmentDescriptor {
            environment_id: id.to_string(),
            label: "Generated signed fixture".to_owned(),
            platform: t3_native_protocol::Platform::current(),
            server_version: "0-rust-preview".to_owned(),
            capabilities: t3_native_protocol::Capabilities::default(),
            orchestration_protocol_version: Some(2),
        };
        let bind = "127.0.0.1:43125".parse().unwrap();
        let workspace = "/synthetic/private/workspace"; // Pure literals; no files are accessed.
        let fixture = ConfigFixture::from_generated_workspace(environment.clone(), bind, workspace)
            .expect("valid generated fixture shape");
        let auth = |cookie| AuthDescriptor {
            policy: "desktop-managed-local",
            bootstrap_methods: &[],
            session_methods: &["browser-session-cookie"],
            session_cookie_name: cookie,
        };
        assert!(
            fixture
                .snapshot_chunk(&json!("ready"), auth("foreign-cookie".into()))
                .is_none()
        );
        let cookie = format!("t3_native_{}_43125", id.simple());
        let event = fixture
            .snapshot_chunk(&json!("ready"), auth(cookie.clone()))
            .unwrap();
        assert_eq!(event["_tag"], "Chunk");
        assert_eq!(event["requestId"], "ready");
        assert_eq!(
            event["values"],
            json!([{"version":1,"type":"snapshot","config":{
                "environment":environment,"cwd":workspace,
                "auth":{"policy":"desktop-managed-local","bootstrapMethods":[],
                    "sessionMethods":["browser-session-cookie"],"sessionCookieName":cookie},
                "keybindingsConfigPath":"/synthetic/private/state/keybindings.json",
                "keybindings":[],"issues":[],"providers":[],"availableEditors":[],
                "observability":{"logsDirectoryPath":"/synthetic/private/state/logs",
                    "localTracingEnabled":false,"otlpTracesEnabled":false,
                    "otlpMetricsEnabled":false,"otlpLogsEnabled":false},
                "settings":{},
            }}])
        );
    }
}
