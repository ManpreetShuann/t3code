mod access_feed;
mod acp_chat;
mod acp_fixture;
#[cfg(target_os = "linux")]
mod browser_trace_ingest;
#[cfg(test)]
#[path = "auth/local_pairing_sqlite.rs"]
mod local_pairing_sqlite;
#[cfg(all(test, unix))]
mod original_bound_dispatch_tests;
#[cfg(all(test, unix))]
mod original_bound_live_tests;
#[cfg(all(test, unix))]
mod original_bound_stop_tests;
#[cfg(all(test, unix))]
mod original_bound_stream_tests;
mod original_projects;
mod pairing;
mod real;
mod real_http;
mod real_routes;
#[cfg(all(test, target_os = "linux"))]
mod persisted_project_navigation_fixture;
#[cfg(unix)]
mod phased_bound_reads;
#[cfg(unix)]
mod phased_project_mutation;
#[cfg(unix)]
mod phased_project_reads;
mod project_acp_drafts;
mod project_metadata;
mod project_mutation_http;
mod rpc;
mod sessions;
mod voice_cloud_http;
mod voice_credential_status_http;

#[doc(hidden)]
pub use rpc::dormant_shell::EventShellDeltaFixture;
mod shared_history;
mod thread_fixture;
mod workspace_fixture;
#[cfg(target_os = "linux")]
mod workspace_shell_http;
#[cfg(target_os = "linux")]
mod workspace_thread_reads;

use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use t3_native_protocol::{
    AUTH_BROWSER_SESSION_PATH, AUTH_SESSION_PATH, AuthDescriptor, BrowserSession,
    BrowserSessionRequest, EnvironmentDescriptor, SessionState, SessionStatus,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{
    native_project_store::{Command as CatalogCommand, ProjectStore, ProviderInstanceKey},
    services::orch_engine::{
        bound_acp_owned_store::BoundAcpRetainedArtifact,
        bound_acp_retained_snapshot::RetainedAuthoredSearch, ids::CommandId,
        project_preview::PreviewActor,
    },
};

const BOOTSTRAP_TTL: Duration = Duration::from_secs(300);
const SEARCH_TICKET_TTL: Duration = Duration::from_secs(30);
const MAX_SEARCH_TICKETS: usize = 8;
const DORMANT_CREATE_INSTANCE: &str = "dormant-create-scratch";
const DORMANT_CREATE_MODEL: &str = "inert-dormant-model";
const SESSION_TTL: Duration = Duration::from_secs(3600);
const COOKIE_METHOD: &str = "browser-session-cookie";
const SCOPES: &[&str] = &["orchestration:read"];
const FIXTURE_OPERATE_SCOPES: &[&str] = &["orchestration:read", "orchestration:operate"];
const PROJECT_METADATA_WRITE_SCOPE: &str = "native-projects:write";
const PROJECT_METADATA_SCOPES: &[&str] = &["orchestration:read", PROJECT_METADATA_WRITE_SCOPE];
const GENERATED_PROJECT_COMPOSER_SCOPE: &str = "native-projects:generated-composer";
const GENERATED_PROJECT_COMPOSER_SCOPES: &[&str] =
    &["orchestration:read", GENERATED_PROJECT_COMPOSER_SCOPE];
const PROJECT_CHAT_SCOPE: &str = "native-projects:synthetic-chat";
const PROJECT_CHAT_SCOPES: &[&str] = &[
    "orchestration:read",
    PROJECT_METADATA_WRITE_SCOPE,
    PROJECT_CHAT_SCOPE,
];
const PROJECT_ACP_DRAFTS_SCOPE: &str = "native-projects:acp-drafts";
const PROJECT_ACP_DRAFTS_SCOPES: &[&str] = &[
    "orchestration:read",
    PROJECT_METADATA_WRITE_SCOPE,
    PROJECT_ACP_DRAFTS_SCOPE,
];
const PROJECT_CHAT_AND_ACP_DRAFTS_SCOPES: &[&str] = &[
    "orchestration:read",
    PROJECT_METADATA_WRITE_SCOPE,
    PROJECT_CHAT_SCOPE,
    PROJECT_ACP_DRAFTS_SCOPE,
];
const FIXTURE_ACP_WRITE_SCOPE: &str = "native-test:acp-drafts:write";
const FIXTURE_ACP_SCOPES: &[&str] = &["orchestration:read", FIXTURE_ACP_WRITE_SCOPE];
const FIXTURE_BOTH_SCOPES: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    FIXTURE_ACP_WRITE_SCOPE,
];

/// An opaque, already-admitted directory capability for scratch keybindings.
/// Construct it before any startup code opens or creates state by path.
pub struct NativeKeybindingsScratchAdmission(Arc<crate::services::settings::ScratchStore>);

impl NativeKeybindingsScratchAdmission {
    pub fn pin_existing(root: &Path) -> io::Result<Self> {
        Ok(Self(Arc::new(
            crate::services::settings::ScratchStore::open(root)?,
        )))
    }
}

#[cfg(all(unix, feature = "private-first-message-fixture"))]
use crate::services::orch_engine::client_thread_create_intake::{
    ClientThreadCreateScope,
    first_message_fixture_intake::{
        FirstMessageFixture, FirstMessageFixtureSupervisor, FirstMessageFixtureTask,
    },
};
#[cfg(all(unix, feature = "private-first-message-fixture"))]
pub(crate) type DeveloperFirstMessageFixture = (
    BrowserAuth,
    ClientThreadCreateScope,
    FirstMessageFixtureSupervisor,
    FirstMessageFixtureTask,
    tokio::sync::oneshot::Receiver<()>,
);

#[derive(Clone)]
pub struct BrowserAuth {
    shared: Arc<Shared>,
    config: Option<Arc<rpc::ConfigSource>>,
    test_thread: Option<Arc<thread_fixture::FixtureStore>>,
    test_dormant_projection: Option<Arc<rpc::dormant_projection::DormantLane>>,
    test_acp_drafts: Option<Arc<acp_fixture::ScratchDrafts>>,
    test_web_startup: bool,
    original_projects: Option<Arc<original_projects::StartupProjects>>,
    search_fixture: bool,
    authored_search: Option<Arc<RetainedAuthoredSearch>>,
    project_metadata: Option<Arc<ProjectStore>>,
    generated_project_composer: Option<Arc<GeneratedProjectComposer>>,
    shared_project_history: bool,
    project_rpc_metadata_lane: Option<Arc<rpc::native_metadata::Lane>>,
    project_rpc_dormant_create: Option<Arc<tempfile::TempDir>>,
    project_rpc_event_shell: Option<Arc<EventShellLane>>,
    #[cfg(unix)]
    phased_discovery: Option<EnvironmentDescriptor>,
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    private_stock_cookie_upgrade: bool,
    project_rpc_title_compat: bool,
    project_rpc_archive_compat: bool,
    project_rpc_pin_compat: bool,
    project_rpc_shell_compat: Option<Arc<rpc::native_shell::Lane>>,
    project_git_index: bool,
    project_git_head: bool,
    project_acp_drafts: Option<Arc<crate::acp_instance_store::AcpInstanceStore>>,
    synthetic_project_chat: bool,
    test_acp_chat: Option<Arc<acp_chat::Turns>>,
    workspace_services: Option<Arc<crate::services::Lane>>,
    real: Option<Arc<real::RealAuth>>,
    #[cfg(target_os = "linux")]
    local_trace_ingest: bool,
    native_keybindings_scratch: Option<Arc<crate::services::settings::ScratchStore>>,
}

struct GeneratedProjectComposer {
    catalog: Arc<ProjectStore>,
    actor: PreviewActor,
}

struct Shared {
    authority: String,
    origin: String,
    cookie_name: String,
    state: Mutex<AuthState>,
}

struct AuthState {
    bootstrap: Option<Bootstrap>,
    session: Option<Session>,
    real_sessions: Vec<Session>,
    tickets: Vec<rpc::Ticket>,
    search_tickets: Vec<SearchTicket>,
    #[cfg(unix)]
    phased_lane: Option<Arc<EventShellLane>>,
}

struct SearchTicket {
    digest: [u8; 32],
    parent: Uuid,
    deadline: Instant,
    authored_thread: Option<String>,
}

struct Bootstrap {
    digest: [u8; 32],
    deadline: Instant,
}

struct Session {
    id: Uuid,
    digest: [u8; 32],
    deadline: Instant,
    expires_at: String,
    fixture_operate: bool,
    fixture_acp_write: bool,
    project_metadata_write: bool,
    generated_project_composer: bool,
    project_acp_drafts: bool,
    synthetic_project_chat: bool,
    workspace_services: bool,
    granted: Option<real_http::Granted>,
}

impl Session {
    fn response(&self) -> BrowserSession {
        if let Some(granted) = self.granted {
            return BrowserSession {
                authenticated: true,
                scopes: granted.legacy,
                permissions: granted.permissions,
                session_method: granted.method,
                expires_at: self.expires_at.clone(),
            };
        }
        if self.workspace_services {
            return BrowserSession {
                authenticated: true,
                scopes: crate::services::OWNER_LEGACY_SCOPES,
                permissions: crate::services::OWNER_PERMISSIONS,
                session_method: COOKIE_METHOD,
                expires_at: self.expires_at.clone(),
            };
        }
        let scopes = if self.generated_project_composer {
            GENERATED_PROJECT_COMPOSER_SCOPES
        } else if self.project_acp_drafts {
            if self.synthetic_project_chat {
                PROJECT_CHAT_AND_ACP_DRAFTS_SCOPES
            } else {
                PROJECT_ACP_DRAFTS_SCOPES
            }
        } else if self.synthetic_project_chat {
            PROJECT_CHAT_SCOPES
        } else if self.project_metadata_write {
            PROJECT_METADATA_SCOPES
        } else {
            match (self.fixture_operate, self.fixture_acp_write) {
                (true, true) => FIXTURE_BOTH_SCOPES,
                (true, false) => FIXTURE_OPERATE_SCOPES,
                (false, true) => FIXTURE_ACP_SCOPES,
                (false, false) => SCOPES,
            }
        };
        BrowserSession {
            authenticated: true,
            scopes,
            permissions: scopes,
            session_method: COOKIE_METHOD,
            expires_at: self.expires_at.clone(),
        }
    }
}

// Both opt-in event lanes reuse the same mutually exclusive bootstrap/ticket
// slot. A signed bound owner never coexists with a dormant writer.
enum EventShellLane {
    Dormant(rpc::dormant_shell::Lane),
    #[cfg(unix)]
    ClientCreate(rpc::client_create_lane::Lane),
    #[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
    FirstMessageFixture(Box<crate::services::orch_engine::client_thread_create_intake::first_message_fixture_intake::FirstMessageFixture>),
    #[cfg(unix)]
    Phased(crate::services::orch_engine::ids::ProjectId),
    #[cfg(unix)]
    BoundDispatch {
        project: crate::services::orch_engine::ids::ProjectId,
        lane: Box<rpc::original_bound_dispatch::Lane>,
    },
}

impl EventShellLane {
    fn can_operate(&self) -> bool {
        match self {
            Self::Dormant(lane) => lane.can_operate(),
            #[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
            Self::FirstMessageFixture(_) => true,
            #[cfg(unix)]
            Self::BoundDispatch { .. } | Self::ClientCreate(_) | Self::Phased(_) => true,
        }
    }

    fn allowed_session(&self, session: &Session) -> bool {
        match self {
            Self::Dormant(lane) => lane.allowed_session(session),
            #[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
            Self::FirstMessageFixture(fixture) => {
                let expected: &[&str] = &["orchestration:read", "orchestration:operate"];
                let response = session.response();
                response.scopes == expected
                    && response.permissions == expected
                    && fixture.allows_socket(session.id, session.deadline)
            }
            #[cfg(unix)]
            Self::BoundDispatch { .. } | Self::ClientCreate(_) | Self::Phased(_) => {
                let expected: &[&str] = &["orchestration:read", "orchestration:operate"];
                let response = session.response();
                response.scopes == expected && response.permissions == expected
            }
        }
    }

    fn project_id(&self) -> &str {
        match self {
            Self::Dormant(lane) => lane.project_id(),
            #[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
            Self::FirstMessageFixture(lane) => lane.scope().project.as_str(),
            #[cfg(unix)]
            Self::BoundDispatch { project, .. } | Self::Phased(project) => project.as_str(),
            #[cfg(unix)]
            Self::ClientCreate(lane) => lane.scope().project.as_str(),
        }
    }

    fn dormant(&self) -> Option<&rpc::dormant_shell::Lane> {
        match self {
            Self::Dormant(lane) => Some(lane),
            #[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
            Self::FirstMessageFixture(_) => None,
            #[cfg(unix)]
            Self::BoundDispatch { .. } | Self::ClientCreate(_) | Self::Phased(_) => None,
        }
    }
}

/// Resolve under the same lock that controls the one-use tickets. A static
/// lane points to itself; a phased lane has no handler during or after a
/// failed activation. Existing sockets compare their captured Arc identity.
fn resolve_event_lane(
    outer: &Arc<EventShellLane>,
    _state: &AuthState,
) -> Option<Arc<EventShellLane>> {
    #[cfg(unix)]
    if matches!(outer.as_ref(), EventShellLane::Phased(_)) {
        return _state.phased_lane.clone();
    }
    Some(outer.clone())
}

#[cfg(unix)]
fn event_phase_is_current(
    state: &AuthState,
    outer: &Arc<EventShellLane>,
    lane: &Arc<EventShellLane>,
) -> bool {
    if matches!(outer.as_ref(), EventShellLane::Phased(_)) {
        state
            .phased_lane
            .as_ref()
            .is_some_and(|phase| Arc::ptr_eq(phase, lane))
    } else {
        Arc::ptr_eq(outer, lane)
    }
}

/// The in-process supervisor alone can close Create and activate its exact
/// ledger. The browser must mint a fresh ticket and reconnect afterward.
#[cfg(unix)]
pub struct PhasedClientCreateSupervisor {
    inner: crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateSupervisor,
    shared: Arc<Shared>,
    bind: SocketAddr,
    startup_environment: Option<EnvironmentDescriptor>,
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    startup_catalog: Option<rpc::original_bound_startup::SyntheticCatalogRegistration>,
}

#[cfg(unix)]
impl PhasedClientCreateSupervisor {
    pub fn scope(
        &self,
    ) -> &crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateScope {
        self.inner.scope()
    }

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(crate) async fn verified_generated_fixture_workspace(&self) -> io::Result<String> {
        if self.startup_catalog.is_none() {
            return Err(BrowserAuth::event_shell_refused());
        }
        self.inner
            .verified_generated_workspace(Instant::now() + Duration::from_secs(2))
            .await
            .map_err(|_| BrowserAuth::event_shell_refused())
    }

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(crate) fn register_parked_synthetic_catalog(
        &self,
        alive: std::sync::Weak<()>,
    ) -> io::Result<()> {
        if self
            .startup_catalog
            .as_ref()
            .is_some_and(|catalog| catalog.register(alive))
        {
            Ok(())
        } else {
            Err(BrowserAuth::event_shell_refused())
        }
    }

    pub async fn activate(
        self,
        peer: tokio::io::DuplexStream,
        peer_eof: tokio::sync::oneshot::Receiver<()>,
        stoppable: bool,
    ) -> io::Result<(
        crate::services::orch_engine::bound_acp_app_handoff::OriginalDispatchScope,
        crate::services::orch_engine::bound_acp_app_handoff::EventShellReopenTask,
    )> {
        use crate::services::orch_engine::bound_acp_app_handoff::activate_generated_client_thread_dispatch;

        self.activate_with(move |bind, handoff| {
            activate_generated_client_thread_dispatch(bind, handoff, peer, peer_eof, stoppable)
        })
        .await
    }

    /// Retain the same signed phases and one durable turn, but let the
    /// generated stock composer choose its real UUIDs instead of a fixture ID.
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(crate) async fn activate_generated_client_send(
        self,
        peer: tokio::io::DuplexStream,
        peer_eof: tokio::sync::oneshot::Receiver<()>,
    ) -> io::Result<(
        crate::services::orch_engine::bound_acp_app_handoff::OriginalDispatchScope,
        crate::services::orch_engine::bound_acp_app_handoff::EventShellReopenTask,
    )> {
        use crate::services::orch_engine::bound_acp_app_handoff::activate_generated_client_thread_dispatch;

        if self.startup_catalog.is_none() || !self.bind.ip().is_loopback() {
            return Err(BrowserAuth::event_shell_refused());
        }
        let project = self.inner.scope().project.clone();
        self.activate_with(move |bind, handoff| async move {
            let (owner, scope, task) =
                activate_generated_client_thread_dispatch(bind, handoff, peer, peer_eof, false)
                    .await?;
            Ok((owner.with_generated_client_send(&project)?, scope, task))
        })
        .await
    }

    /// Developer-only discarded-reply Stop; returns the existing exact stopped reopen proof.
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub async fn activate_stopped_reopen(
        self,
        peer: tokio::io::DuplexStream,
        peer_eof: tokio::sync::oneshot::Receiver<()>,
    ) -> io::Result<(
        crate::services::orch_engine::bound_acp_app_handoff::OriginalDispatchScope,
        crate::services::orch_engine::bound_acp_app_handoff::EventShellStoppedReopenTask,
    )> {
        use crate::services::orch_engine::bound_acp_app_handoff::activate_generated_client_thread_stopped_reopen_dispatch;

        self.activate_with(move |bind, handoff| {
            activate_generated_client_thread_stopped_reopen_dispatch(bind, handoff, peer, peer_eof)
        })
        .await
    }

    async fn activate_with<T, F, Fut>(
        self,
        activate: F,
    ) -> io::Result<(
        crate::services::orch_engine::bound_acp_app_handoff::OriginalDispatchScope,
        T,
    )>
    where
        F: FnOnce(
            SocketAddr,
            crate::services::orch_engine::client_thread_create_intake::ClientThreadHandoff,
        ) -> Fut,
        Fut: std::future::Future<
                Output = crate::services::orchestration::db::Stored<(
                    crate::services::orch_engine::bound_acp_actor::BoundAcpOwner,
                    crate::services::orch_engine::bound_acp_app_handoff::OriginalDispatchScope,
                    T,
                )>,
            >,
    {
        use crate::services::orch_engine::client_thread_create_intake::ClientHandoffError;

        let expected = self.inner.scope().clone();
        let (phase, parent, expiry) = {
            let state = self
                .shared
                .state
                .lock()
                .map_err(|_| BrowserAuth::event_shell_refused())?;
            let phase = state
                .phased_lane
                .as_ref()
                .ok_or_else(BrowserAuth::event_shell_refused)?;
            let EventShellLane::ClientCreate(create) = phase.as_ref() else {
                return Err(BrowserAuth::event_shell_refused());
            };
            if create.scope().project != expected.project
                || create.scope().thread != expected.thread
            {
                return Err(BrowserAuth::event_shell_refused());
            }
            let session = state
                .session
                .as_ref()
                .filter(|s| s.deadline > Instant::now() && phase.allowed_session(s))
                .ok_or_else(BrowserAuth::event_shell_refused)?;
            (Arc::clone(phase), session.id, session.deadline)
        };

        // Claim on the same mailbox as create/delete. Only a typed refusal
        // before the actor takes ownership preserves the authoring phase.
        let claimed = match self.inner.handoff_claim(expiry).await {
            Ok(handoff) => Some(handoff),
            Err(ClientHandoffError::NoAcceptedThread) => {
                return Err(BrowserAuth::event_shell_refused());
            }
            Err(ClientHandoffError::Refused) => None,
        };
        {
            let mut state = self
                .shared
                .state
                .lock()
                .map_err(|_| BrowserAuth::event_shell_refused())?;
            if !state
                .phased_lane
                .as_ref()
                .is_some_and(|lane| Arc::ptr_eq(lane, &phase))
            {
                return Err(BrowserAuth::event_shell_refused());
            }
            // Ownership was taken or its outcome is ambiguous. Do not leave
            // an authoritative-looking phase behind, including on expiry.
            state.phased_lane = None;
            state.tickets.clear();
            if !state.session.as_ref().is_some_and(|s| {
                s.id == parent
                    && s.deadline == expiry
                    && expiry > Instant::now()
                    && phase.allowed_session(s)
            }) {
                return Err(BrowserAuth::event_shell_refused());
            }
        }
        let handoff = claimed.ok_or_else(BrowserAuth::event_shell_refused)?;
        let (owner, scope, task) = activate(self.bind, handoff)
            .await
            .map_err(|_| BrowserAuth::event_shell_refused())?;
        if scope.bind() != self.bind
            || scope.project() != &expected.project
            || scope.thread() != &expected.thread
            || owner.thread() != &expected.thread
        {
            return Err(BrowserAuth::event_shell_refused());
        }
        let dispatch = rpc::original_bound_dispatch::Lane::new(
            owner,
            scope.thread().clone(),
            scope.command().clone(),
        )
        .with_startup_shell(scope.startup_shell().clone());
        let dispatch = if let Some(environment) = self.startup_environment {
            let config = rpc::original_bound_startup::ConfigFixture::new(
                environment,
                self.bind,
                scope.startup_shell(),
            )
            .filter(|fixture| fixture.matches_cookie(&self.shared.cookie_name))
            .ok_or_else(BrowserAuth::event_shell_refused)?;
            #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
            let config = match self.startup_catalog {
                Some(catalog) => config
                    .with_synthetic_catalog(self.bind, scope.project().as_str(), catalog)
                    .ok_or_else(BrowserAuth::event_shell_refused)?,
                None => config,
            };
            dispatch.with_startup_config(config)
        } else {
            dispatch
        };
        let dispatch = match scope.stop_command() {
            Some(stop) => dispatch.with_stop_command(stop.clone()),
            None => dispatch,
        };
        let bound = Arc::new(EventShellLane::BoundDispatch {
            project: expected.project,
            lane: Box::new(dispatch),
        });
        let mut state = self
            .shared
            .state
            .lock()
            .map_err(|_| BrowserAuth::event_shell_refused())?;
        if state.phased_lane.is_some()
            || !state.session.as_ref().is_some_and(|s| {
                s.id == parent
                    && s.deadline == expiry
                    && expiry > Instant::now()
                    && bound.allowed_session(s)
            })
        {
            return Err(BrowserAuth::event_shell_refused());
        }
        state.phased_lane = Some(bound);
        Ok((scope, task))
    }
}

impl BrowserAuth {
    pub fn new(
        address: SocketAddr,
        environment: Uuid,
        credential: Option<&str>,
    ) -> io::Result<Self> {
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "auth requires a bound loopback address",
            ));
        }
        let bootstrap = credential
            .map(|value| {
                if value.len() != 64
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "bootstrap credential must be 32 random bytes encoded as lowercase hex",
                    ));
                }
                Ok(Bootstrap {
                    digest: Sha256::digest(value).into(),
                    deadline: Instant::now() + BOOTSTRAP_TTL,
                })
            })
            .transpose()?;
        Ok(Self {
            config: None,
            test_thread: None,
            test_dormant_projection: None,
            test_acp_drafts: None,
            test_web_startup: false,
            original_projects: None,
            search_fixture: false,
            authored_search: None,
            project_metadata: None,
            generated_project_composer: None,
            shared_project_history: false,
            project_rpc_metadata_lane: None,
            project_rpc_dormant_create: None,
            project_rpc_event_shell: None,
            #[cfg(unix)]
            phased_discovery: None,
            #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
            private_stock_cookie_upgrade: false,
            project_rpc_title_compat: false,
            project_rpc_archive_compat: false,
            project_rpc_pin_compat: false,
            project_rpc_shell_compat: None,
            project_git_index: false,
            project_git_head: false,
            project_acp_drafts: None,
            synthetic_project_chat: false,
            test_acp_chat: None,
            workspace_services: None,
            real: None,
            #[cfg(target_os = "linux")]
            local_trace_ingest: false,
            native_keybindings_scratch: None,
            shared: Arc::new(Shared {
                authority: address.to_string(),
                origin: format!("http://{address}"),
                cookie_name: format!("t3_native_{}_{}", environment.simple(), address.port()),
                state: Mutex::new(AuthState {
                    bootstrap,
                    session: None,
                    real_sessions: Vec::new(),
                    tickets: Vec::new(),
                    search_tickets: Vec::new(),
                    #[cfg(unix)]
                    phased_lane: None,
                }),
            }),
        })
    }

    /// Opt into an isolated read-only RPC listener backed only by seeded search data.
    pub fn with_search_fixture(self) -> io::Result<Self> {
        self.with_isolated_search()
    }

    /// Opt into a dedicated read-only listener backed by exactly one
    /// supervisor-owned, retired-clean, completed ACP scratch artifact.
    /// No incoming request supplies an artifact, pathname, or command.
    pub fn with_retained_authored_search(
        self,
        artifact: BoundAcpRetainedArtifact,
        expected: CommandId,
    ) -> io::Result<Self> {
        if self.test_acp_drafts.is_some()
            || self.test_acp_chat.is_some()
            || self.test_web_startup
            || self.project_acp_drafts.is_some()
            || self.project_rpc_metadata_lane.is_some()
            || self.project_rpc_shell_compat.is_some()
            || self.synthetic_project_chat
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Authored search requires a separate fresh read-only listener.",
            ));
        }
        let mut auth = self.with_isolated_search()?;
        let authority = RetainedAuthoredSearch::new(artifact, expected)
            .map_err(|_| io::Error::other("Retained authored search is unavailable."))?;
        auth.authored_search = Some(Arc::new(authority));
        Ok(auth)
    }

    fn with_isolated_search(mut self) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Search fixture requires its own fresh loopback bootstrap.",
            )
        };
        // Refuse already shared auth: no normal listener may share this bootstrap.
        let state = Arc::get_mut(&mut self.shared)
            .ok_or_else(invalid)?
            .state
            .get_mut()
            .map_err(|_| invalid())?;
        if self.search_fixture
            || self.project_rpc_event_shell.is_some()
            || self.config.is_some()
            || self.test_thread.is_some()
            || self.test_dormant_projection.is_some()
            || self.project_metadata.is_some()
            || self.generated_project_composer.is_some()
            || self.workspace_services.is_some()
            || state.session.is_some()
            || !state
                .bootstrap
                .as_ref()
                .is_some_and(|entry| entry.deadline > Instant::now())
        {
            return Err(invalid());
        }
        self.search_fixture = true;
        Ok(self)
    }

    fn mint_search_ticket(&self, headers: &HeaderMap) -> Result<(String, String), Response> {
        if !self.search_fixture || !self.local_request(headers) {
            return Err(no_store(StatusCode::FORBIDDEN));
        }
        let mut state = self
            .shared
            .state
            .lock()
            .map_err(|_| no_store(StatusCode::SERVICE_UNAVAILABLE))?;
        let now = Instant::now();
        let session = authenticated_session(&state, headers, &self.shared.cookie_name, now)
            .ok_or_else(denied)?;
        if !self.search_scope(session) {
            return Err(denied());
        }
        let parent = session.id;
        let authored_thread = self.authored_search.as_ref().map(|scope| scope.thread());
        let ttl = SEARCH_TICKET_TTL.min(session.deadline - now);
        state.search_tickets.retain(|ticket| {
            ticket.parent == parent
                && ticket.deadline > now
                && ticket.authored_thread.as_deref() == authored_thread
        });
        if state.search_tickets.len() >= MAX_SEARCH_TICKETS {
            return Err(no_store(StatusCode::TOO_MANY_REQUESTS));
        }
        let expires_at = time::Duration::try_from(ttl)
            .ok()
            .and_then(|ttl| OffsetDateTime::now_utc().checked_add(ttl))
            .and_then(|date| date.format(&Rfc3339).ok())
            .ok_or_else(|| no_store(StatusCode::SERVICE_UNAVAILABLE))?;
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        state.search_tickets.push(SearchTicket {
            parent,
            deadline: now + ttl,
            digest: Sha256::digest(&token).into(),
            authored_thread: authored_thread.map(str::to_owned),
        });
        Ok((token, expires_at))
    }

    fn consume_search_ticket(&self, headers: &HeaderMap, ticket: &str) -> Result<Uuid, Response> {
        if !self.search_fixture || !self.local_request(headers) {
            return Err(no_store(StatusCode::FORBIDDEN));
        }
        if ticket.len() != 64
            || !ticket
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(denied());
        }
        let mut state = self
            .shared
            .state
            .lock()
            .map_err(|_| no_store(StatusCode::SERVICE_UNAVAILABLE))?;
        let now = Instant::now();
        let parent = state
            .session
            .as_ref()
            .filter(|session| session.deadline > now && self.search_scope(session))
            .map(|session| session.id)
            .ok_or_else(denied)?;
        state.search_tickets.retain(|ticket| {
            ticket.parent == parent
                && ticket.deadline > now
                && ticket.authored_thread.as_deref()
                    == self.authored_search.as_ref().map(|scope| scope.thread())
        });
        let digest: [u8; 32] = Sha256::digest(ticket).into();
        let index = state
            .search_tickets
            .iter()
            .position(|ticket| bool::from(ticket.digest.ct_eq(&digest)))
            .ok_or_else(denied)?;
        state.search_tickets.swap_remove(index);
        Ok(parent)
    }

    fn search_session_active(&self, parent: Uuid) -> bool {
        self.search_fixture
            && self.shared.state.lock().is_ok_and(|state| {
                state.session.as_ref().is_some_and(|session| {
                    session.id == parent
                        && session.deadline > Instant::now()
                        && self.search_scope(session)
                })
            })
    }

    fn search_scope(&self, session: &Session) -> bool {
        self.authored_search.is_none() || session.response().scopes == SCOPES
    }

    pub fn with_server_config(
        mut self,
        environment: EnvironmentDescriptor,
        cwd: PathBuf,
        state_dir: PathBuf,
    ) -> Self {
        // Disposable lanes must never expose host config.
        if !self.search_fixture
            && self.test_dormant_projection.is_none()
            && self.generated_project_composer.is_none()
        {
            self.config = Some(Arc::new(rpc::ConfigSource {
                environment,
                cwd,
                state_dir,
            }));
        }
        self
    }

    /// Install the isolated, app-seeded catalog and its in-process generated actor.
    /// Never set the legacy metadata field: generated sessions cannot edit the
    /// catalog, use the legacy chat store, or acquire a compatibility lane.
    pub fn with_generated_project_composer(
        mut self,
        catalog: ProjectStore,
        actor: PreviewActor,
    ) -> io::Result<Self> {
        let ready = {
            let state = self.shared.state.lock().map_err(|_| {
                io::Error::other("Could not check generated composer authentication.")
            })?;
            state.session.is_none()
                && state
                    .bootstrap
                    .as_ref()
                    .is_some_and(|entry| entry.deadline > Instant::now())
        };
        if !ready
            || self.project_rpc_event_shell.is_some()
            || self.search_fixture
            || self.config.is_some()
            || self.test_thread.is_some()
            || self.test_dormant_projection.is_some()
            || self.project_metadata.is_some()
            || self.generated_project_composer.is_some()
            || self.workspace_services.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Generated composer requires its own fresh loopback bootstrap.",
            ));
        }
        self.generated_project_composer = Some(Arc::new(GeneratedProjectComposer {
            catalog: Arc::new(catalog),
            actor,
        }));
        Ok(self)
    }

    /// Add only the original bounded history read to a fresh isolated
    /// generated composer. It does not change session scopes or enable RPC.
    pub fn with_shared_project_history(mut self) -> io::Result<Self> {
        let ready = {
            let state =
                self.shared.state.lock().map_err(|_| {
                    io::Error::other("Could not check shared history authentication.")
                })?;
            state.session.is_none()
                && state
                    .bootstrap
                    .as_ref()
                    .is_some_and(|entry| entry.deadline > Instant::now())
        };
        if !ready || self.generated_project_composer.is_none() || self.shared_project_history {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Shared history requires a fresh isolated generated composer.",
            ));
        }
        self.shared_project_history = true;
        Ok(self)
    }

    pub fn with_project_metadata(
        mut self,
        store: crate::native_project_store::ProjectStore,
    ) -> io::Result<Self> {
        let has_bootstrap = self
            .shared
            .state
            .lock()
            .map_err(|_| io::Error::other("Could not check project authentication."))?
            .bootstrap
            .is_some();
        if !has_bootstrap
            || self.project_rpc_event_shell.is_some()
            || self.search_fixture
            || self.test_thread.is_some()
            || self.config.is_some()
            || self.test_dormant_projection.is_some()
            || self.generated_project_composer.is_some()
            || self.project_rpc_dormant_create.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Project metadata needs its own signed-in native server.",
            ));
        }
        self.project_metadata = Some(Arc::new(store));
        Ok(self)
    }

    /// Independently own the disposable original event-backed shell. There
    /// is no caller-supplied store, project, path, provider or metadata lane.
    pub fn with_project_rpc_event_shell(self) -> io::Result<Self> {
        self.with_event_shell_access(rpc::dormant_shell::Access::Operate)
    }

    /// Explicit private Rust-only mode for the native sidebar supervisor.
    /// No CLI, caller-provided source, or write capability.
    #[doc(hidden)]
    pub fn with_private_event_shell_viewer(self) -> io::Result<Self> {
        self.with_event_shell_access(rpc::dormant_shell::Access::ReadOnly)
    }

    /// Create one fresh read-only sidebar lane and a distinct, one-use
    /// server-side synthetic fixture. The returned authority is never sent
    /// to a child, exposed as a route, or inferred from the bootstrap.
    #[doc(hidden)]
    pub fn with_private_event_shell_delta_test(
        mut self,
    ) -> io::Result<(Self, EventShellDeltaFixture)> {
        self.require_fresh_event_shell()?;
        let (lane, fixture) =
            rpc::dormant_shell::Lane::new_delta_test().map_err(|_| Self::event_shell_refused())?;
        self.project_rpc_event_shell = Some(Arc::new(EventShellLane::Dormant(lane)));
        Ok((self, fixture))
    }

    fn event_shell_refused() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Event-backed shell requires a fresh, dedicated loopback bootstrap.",
        )
    }

    fn with_event_shell_access(mut self, access: rpc::dormant_shell::Access) -> io::Result<Self> {
        self.require_fresh_event_shell()?;
        self.project_rpc_event_shell = Some(Arc::new(EventShellLane::Dormant(
            rpc::dormant_shell::Lane::new(access).map_err(|_| Self::event_shell_refused())?,
        )));
        Ok(self)
    }

    /// Explicit in-process generated thread creation surface. No user path,
    /// share, process, or arbitrary caller-selected thread is enrolled.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn with_private_client_thread_create(
        mut self,
    ) -> io::Result<(
        Self,
        crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateSupervisor,
        crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateTask,
    )> {
        use crate::services::orch_engine::client_thread_create_intake::{
            ClientThreadCreateIntake, ClientThreadCreateSupervisor,
        };
        self.require_fresh_event_shell()?;
        let (intake, task) =
            ClientThreadCreateIntake::new().map_err(|_| Self::event_shell_refused())?;
        let supervisor = ClientThreadCreateSupervisor::new(intake.clone());
        self.project_rpc_event_shell = Some(Arc::new(EventShellLane::ClientCreate(
            rpc::client_create_lane::Lane::new(intake),
        )));
        Ok((self, supervisor, task))
    }

    /// Explicit opt-in with a single local listener across Create and Bound.
    /// After activation, the exact browser session must mint a fresh ticket.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn with_private_phased_client_thread_create(
        self,
    ) -> io::Result<(
        Self,
        PhasedClientCreateSupervisor,
        crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateTask,
    )> {
        self.with_private_phased_client_thread_create_inner(None, false)
    }

    #[cfg(unix)]
    fn with_private_phased_client_thread_create_inner(
        mut self,
        startup_environment: Option<EnvironmentDescriptor>,
        registered_catalog: bool,
    ) -> io::Result<(
        Self,
        PhasedClientCreateSupervisor,
        crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateTask,
    )> {
        use crate::services::orch_engine::client_thread_create_intake::{
            ClientThreadCreateIntake, ClientThreadCreateSupervisor,
        };
        self.require_fresh_event_shell()?;
        let bind: SocketAddr = self
            .shared
            .authority
            .parse()
            .map_err(|_| Self::event_shell_refused())?;
        if !bind.ip().is_loopback() || bind.port() == 0 {
            return Err(Self::event_shell_refused());
        }
        let (intake, task) =
            ClientThreadCreateIntake::new().map_err(|_| Self::event_shell_refused())?;
        let project = intake.scope().project.clone();
        let inner = ClientThreadCreateSupervisor::new(intake.clone());
        let create = rpc::client_create_lane::Lane::new(intake);
        let create = match startup_environment.clone() {
            Some(environment) => create.with_startup(environment, bind),
            None => create,
        };
        #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
        let startup_catalog = if registered_catalog {
            Some(
                rpc::original_bound_startup::SyntheticCatalogRegistration::new(
                    startup_environment
                        .as_ref()
                        .ok_or_else(Self::event_shell_refused)?,
                    bind,
                    create.scope(),
                )
                .ok_or_else(Self::event_shell_refused)?,
            )
        } else {
            None
        };
        #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
        let create = match startup_catalog.as_ref() {
            Some(catalog) => create.with_synthetic_catalog(catalog.clone()),
            None => create,
        };
        #[cfg(not(all(target_os = "linux", feature = "private-first-message-fixture")))]
        if registered_catalog {
            return Err(Self::event_shell_refused());
        }
        let create = Arc::new(EventShellLane::ClientCreate(create));
        self.shared
            .state
            .lock()
            .map_err(|_| Self::event_shell_refused())?
            .phased_lane = Some(create);
        self.project_rpc_event_shell = Some(Arc::new(EventShellLane::Phased(project)));
        let supervisor = PhasedClientCreateSupervisor {
            inner,
            shared: self.shared.clone(),
            bind,
            startup_environment,
            #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
            startup_catalog,
        };
        Ok((self, supervisor, task))
    }

    /// Advertise the explicitly enabled local phased listener with a public
    /// original descriptor and cookie-backed original RPC ticket routes.
    /// Config subscriptions use the same generated workspace in both phases.
    /// The stock browser broker still needs explicit ticket support.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn with_private_discoverable_phased_client_thread_create(
        self,
        environment: Uuid,
    ) -> io::Result<(
        Self,
        PhasedClientCreateSupervisor,
        crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateTask,
    )> {
        self.with_private_discoverable_phased_client_thread_create_inner(environment, false)
    }

    #[cfg(unix)]
    fn with_private_discoverable_phased_client_thread_create_inner(
        self,
        environment: Uuid,
        registered_catalog: bool,
    ) -> io::Result<(
        Self,
        PhasedClientCreateSupervisor,
        crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateTask,
    )> {
        let bind: SocketAddr = self
            .shared
            .authority
            .parse()
            .map_err(|_| Self::event_shell_refused())?;
        if environment.is_nil()
            || !bind.ip().is_loopback()
            || bind.port() == 0
            || self.shared.cookie_name
                != format!("t3_native_{}_{}", environment.simple(), bind.port())
        {
            return Err(Self::event_shell_refused());
        }
        let descriptor = EnvironmentDescriptor {
            environment_id: environment.hyphenated().to_string(),
            label: "Local Rust T3 Code".into(),
            platform: t3_native_protocol::Platform::current(),
            server_version: env!("CARGO_PKG_VERSION").into(),
            capabilities: t3_native_protocol::Capabilities::default(),
            orchestration_protocol_version: Some(2),
        };
        let (mut auth, supervisor, task) = self.with_private_phased_client_thread_create_inner(
            Some(descriptor.clone()),
            registered_catalog,
        )?;
        auth.phased_discovery = Some(descriptor);
        Ok((auth, supervisor, task))
    }

    /// Separate fixture-only advertisement; never enabled by old callers.
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(crate) fn with_private_registered_stock_cookie_phased_client_thread_create(
        self,
        environment: Uuid,
    ) -> io::Result<(
        Self,
        PhasedClientCreateSupervisor,
        crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateTask,
    )> {
        let (mut auth, supervisor, task) =
            self.with_private_discoverable_phased_client_thread_create_inner(environment, true)?;
        auth.private_stock_cookie_upgrade = true;
        Ok((auth, supervisor, task))
    }

    /// Dedicated generated supervisor handoff. The caller cannot create
    /// the scope from HTTP or compose it with an existing auth mode.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn with_private_original_bound_dispatch(
        self,
        owner: crate::services::orch_engine::bound_acp_actor::BoundAcpOwner,
        scope: crate::services::orch_engine::bound_acp_app_handoff::OriginalDispatchScope,
    ) -> io::Result<Self> {
        self.install_original_bound_dispatch(owner, scope, None)
    }

    /// Explicit generated config opt-in. Preserve the original one-use
    /// session ticket and bind the advertised descriptor to its actual UUID.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn with_private_original_bound_dispatch_configured(
        self,
        owner: crate::services::orch_engine::bound_acp_actor::BoundAcpOwner,
        scope: crate::services::orch_engine::bound_acp_app_handoff::OriginalDispatchScope,
        environment: t3_native_protocol::EnvironmentDescriptor,
    ) -> io::Result<Self> {
        let config = rpc::original_bound_startup::ConfigFixture::new(
            environment,
            scope.bind(),
            scope.startup_shell(),
        )
        .filter(|config| config.matches_cookie(&self.shared.cookie_name))
        .ok_or_else(Self::event_shell_refused)?;
        self.install_original_bound_dispatch(owner, scope, Some(config))
    }

    #[cfg(unix)]
    fn install_original_bound_dispatch(
        mut self,
        owner: crate::services::orch_engine::bound_acp_actor::BoundAcpOwner,
        scope: crate::services::orch_engine::bound_acp_app_handoff::OriginalDispatchScope,
        config: Option<rpc::original_bound_startup::ConfigFixture>,
    ) -> io::Result<Self> {
        self.require_fresh_event_shell()?;
        if scope.bind().to_string() != self.shared.authority || owner.thread() != scope.thread() {
            return Err(Self::event_shell_refused());
        }
        let lane = rpc::original_bound_dispatch::Lane::new(
            owner,
            scope.thread().clone(),
            scope.command().clone(),
        );
        let lane = lane.with_startup_shell(scope.startup_shell().clone());
        let lane = match config {
            Some(config) => lane.with_startup_config(config),
            None => lane,
        };
        let lane = match scope.stop_command() {
            Some(stop) => lane.with_stop_command(stop.clone()),
            None => lane,
        };
        self.project_rpc_event_shell = Some(Arc::new(EventShellLane::BoundDispatch {
            project: scope.project().clone(),
            lane: Box::new(lane),
        }));
        Ok(self)
    }

    fn require_fresh_event_shell(&self) -> io::Result<()> {
        if Arc::strong_count(&self.shared) != 1 {
            return Err(Self::event_shell_refused());
        }
        let fresh = {
            let state = self
                .shared
                .state
                .lock()
                .map_err(|_| Self::event_shell_refused())?;
            state.session.is_none()
                && state
                    .bootstrap
                    .as_ref()
                    .is_some_and(|entry| entry.deadline > Instant::now())
        };
        if !fresh
            || self.project_rpc_event_shell.is_some()
            || self.search_fixture
            || self.config.is_some()
            || self.test_thread.is_some()
            || self.test_dormant_projection.is_some()
            || self.test_acp_drafts.is_some()
            || self.test_acp_chat.is_some()
            || self.test_web_startup
            || self.project_metadata.is_some()
            || self.generated_project_composer.is_some()
            || self.workspace_services.is_some()
            || self.native_keybindings_scratch.is_some()
            || self.project_rpc_metadata_lane.is_some()
            || self.project_rpc_dormant_create.is_some()
        {
            return Err(Self::event_shell_refused());
        }
        Ok(())
    }

    /// Developer-only one-shot lane, with a strictly loopback listener and
    /// no public handoff endpoint. No ordinary server opens this lane.
    #[cfg(all(unix, feature = "private-first-message-fixture"))]
    pub(crate) fn with_private_first_message_fixture(
        mut self,
        expiry: Instant,
        client_allocated_root_launch: bool,
    ) -> io::Result<DeveloperFirstMessageFixture> {
        use std::sync::OnceLock;

        self.require_fresh_event_shell()?;
        let now = Instant::now();
        let address: SocketAddr = self
            .shared
            .authority
            .parse()
            .map_err(|_| Self::event_shell_refused())?;
        if address.ip() != std::net::Ipv4Addr::LOCALHOST
            || address.port() == 0
            || expiry <= now
            || expiry > now + Duration::from_secs(60)
        {
            return Err(Self::event_shell_refused());
        }
        let shared = self.shared.clone();
        let pin = Arc::new(OnceLock::<(Uuid, Instant)>::new());
        let active_pin = pin.clone();
        let is_live = Arc::new(move || {
            shared
                .state
                .lock()
                .is_ok_and(|state| match active_pin.get() {
                    Some((id, deadline)) => state.session.as_ref().is_some_and(|session| {
                        session.id == *id
                            && session.deadline == *deadline
                            && *deadline > Instant::now()
                    }),
                    None => {
                        state.session.is_none()
                            && state
                                .bootstrap
                                .as_ref()
                                .is_some_and(|bootstrap| bootstrap.deadline > Instant::now())
                    }
                })
        });
        let (fixture, supervisor, task) = if client_allocated_root_launch {
            FirstMessageFixture::new_client_allocated_root_launch(expiry, is_live)
        } else {
            FirstMessageFixture::new(expiry, is_live)
        }
        .map_err(|_| Self::event_shell_refused())?;
        let scope = fixture.scope().clone();
        let (close, closed) = tokio::sync::oneshot::channel();
        self.project_rpc_event_shell = Some(Arc::new(EventShellLane::FirstMessageFixture(
            Box::new(fixture.with_authenticated_close(pin, close)),
        )));
        Ok((self, scope, supervisor, task, closed))
    }

    #[cfg(unix)]
    fn uses_developer_first_message_fixture(&self) -> bool {
        #[cfg(any(test, feature = "private-first-message-fixture"))]
        if let Some(EventShellLane::FirstMessageFixture(fixture)) =
            self.project_rpc_event_shell.as_deref()
        {
            return fixture.requires_authenticated_close();
        }
        false
    }

    /// Generated public project ID for a local event-shell handoff. No
    /// ordinary server, session secret, database path or writer is exposed.
    #[doc(hidden)]
    pub fn event_shell_project_id(&self) -> Option<&str> {
        self.project_rpc_event_shell
            .as_ref()
            .map(|lane| lane.project_id())
    }

    /// Generate and own an isolated catalog for one original create-only
    /// admission. The caller cannot supply a catalog, project, model or path.
    pub fn with_project_rpc_dormant_create(mut self) -> io::Result<Self> {
        let fresh = {
            let state = self
                .shared
                .state
                .lock()
                .map_err(|_| dormant_create_refused())?;
            state.session.is_none()
                && state
                    .bootstrap
                    .as_ref()
                    .is_some_and(|entry| entry.deadline > Instant::now())
        };
        if !fresh
            || self.project_rpc_event_shell.is_some()
            || self.search_fixture
            || self.config.is_some()
            || self.test_thread.is_some()
            || self.test_dormant_projection.is_some()
            || self.test_acp_drafts.is_some()
            || self.test_acp_chat.is_some()
            || self.test_web_startup
            || self.project_metadata.is_some()
            || self.generated_project_composer.is_some()
            || self.workspace_services.is_some()
            || self.native_keybindings_scratch.is_some()
            || self.project_rpc_metadata_lane.is_some()
            || self.project_rpc_dormant_create.is_some()
        {
            return Err(dormant_create_refused());
        }
        let directory = tempfile::Builder::new()
            .prefix("t3-dormant-create-")
            .tempdir()
            .map_err(|_| dormant_create_refused())?;
        let store =
            Arc::new(ProjectStore::open(directory.path()).map_err(|_| dormant_create_refused())?);
        let project = Uuid::new_v4();
        store
            .dispatch(CatalogCommand::ProjectCreate {
                command_id: Uuid::new_v4().to_string(),
                project_id: project.to_string(),
                title: "Dormant create scratch project".into(),
            })
            .map_err(|_| dormant_create_refused())?;
        let provider = ProviderInstanceKey::parse(DORMANT_CREATE_INSTANCE)
            .map_err(|_| dormant_create_refused())?;
        let lane = rpc::native_metadata::Lane::new_thread_create(
            store.clone(),
            project,
            provider,
            DORMANT_CREATE_MODEL,
        )
        .map_err(|_| dormant_create_refused())?;
        self.project_metadata = Some(store);
        self.project_rpc_metadata_lane = Some(Arc::new(lane));
        self.project_rpc_dormant_create = Some(Arc::new(directory));
        Ok(self)
    }

    fn enable_project_rpc_metadata_lane(&mut self) -> io::Result<()> {
        let Some(store) = self.project_metadata.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Metadata RPC compatibility requires native metadata.",
            ));
        };
        if self.test_thread.is_some()
            || self.test_acp_drafts.is_some()
            || self.test_acp_chat.is_some()
            || self.test_web_startup
            || self.config.is_some()
            || self.project_rpc_dormant_create.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Metadata RPC compatibility requires a dedicated native metadata server.",
            ));
        }
        self.project_rpc_metadata_lane
            .get_or_insert_with(|| Arc::new(rpc::native_metadata::Lane::new(store.clone())));
        Ok(())
    }

    pub fn with_project_rpc_title_compat(mut self) -> io::Result<Self> {
        self.enable_project_rpc_metadata_lane()?;
        self.project_rpc_title_compat = true;
        Ok(self)
    }

    /// Enable original archive/unarchive RPC for an inactive native catalog.
    pub fn with_project_rpc_archive_compat(mut self) -> io::Result<Self> {
        if self.synthetic_project_chat {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Archive RPC compatibility cannot be combined with synthetic project chat.",
            ));
        }
        self.enable_project_rpc_metadata_lane()?;
        self.project_rpc_archive_compat = true;
        Ok(self)
    }

    /// Enable original pin/unpin RPC for a non-chat native catalog.
    pub fn with_project_rpc_pin_compat(mut self) -> io::Result<Self> {
        if self.synthetic_project_chat {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Pin RPC compatibility cannot be combined with synthetic project chat.",
            ));
        }
        self.enable_project_rpc_metadata_lane()?;
        self.project_rpc_pin_compat = true;
        Ok(self)
    }

    /// Permit private HTTP disclosure of already linked workspace paths for
    /// the limited project-only snapshot, under the native metadata cookie.
    pub fn with_project_rpc_shell_compat(mut self) -> io::Result<Self> {
        let Some(store) = self.project_metadata.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Project shell compatibility requires native metadata.",
            ));
        };
        if self.test_thread.is_some()
            || self.test_acp_drafts.is_some()
            || self.test_acp_chat.is_some()
            || self.test_web_startup
            || self.config.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Project shell compatibility requires a dedicated native metadata server.",
            ));
        }
        self.project_rpc_shell_compat = Some(Arc::new(rpc::native_shell::Lane::new(store.clone())));
        Ok(self)
    }

    pub fn with_project_git_index(mut self) -> io::Result<Self> {
        if self.project_metadata.is_none() || self.test_thread.is_some() || self.config.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Project Git index viewing requires native metadata.",
            ));
        }
        self.project_git_index = true;
        Ok(self)
    }

    /// Enable reading only a linked project's safe symbolic branch label.
    pub fn with_project_git_head(mut self) -> io::Result<Self> {
        if !cfg!(target_os = "linux")
            || self.project_metadata.is_none()
            || self.test_thread.is_some()
            || self.config.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Project Git branch reading requires Linux and native metadata.",
            ));
        }
        self.project_git_head = true;
        Ok(self)
    }

    pub fn with_project_acp_drafts(
        mut self,
        store: crate::acp_instance_store::AcpInstanceStore,
    ) -> io::Result<Self> {
        if self.project_metadata.is_none()
            || self.test_acp_drafts.is_some()
            || self.config.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "ACP drafts require a dedicated native project server.",
            ));
        }
        self.project_acp_drafts = Some(Arc::new(store));
        Ok(self)
    }

    pub fn with_synthetic_project_chat(mut self) -> io::Result<Self> {
        if self.project_rpc_archive_compat {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Synthetic project chat cannot be combined with archive RPC compatibility.",
            ));
        }
        if self.project_rpc_pin_compat {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Synthetic project chat cannot be combined with pin RPC compatibility.",
            ));
        }
        if self.project_metadata.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Synthetic project chat requires native project metadata.",
            ));
        }
        self.synthetic_project_chat = true;
        Ok(self)
    }

    /// Admit one system/server root from a privately seeded fixture store.
    /// The caller must keep this dedicated app-owned store isolated from all
    /// other writers and never create it from a real T3 state directory.
    pub fn with_test_dormant_projection(
        mut self,
        store: crate::native_project_store::ProjectStore,
        thread_id: Uuid,
    ) -> io::Result<Self> {
        let ready = {
            let state =
                self.shared.state.lock().map_err(|_| {
                    io::Error::other("Could not check dormant fixture authentication.")
                })?;
            state.session.is_none()
                && state
                    .bootstrap
                    .as_ref()
                    .is_some_and(|entry| entry.deadline > Instant::now())
        };
        if !ready
            || self.project_rpc_event_shell.is_some()
            || self.search_fixture
            || self.config.is_some()
            || self.test_thread.is_some()
            || self.test_acp_drafts.is_some()
            || self.test_acp_chat.is_some()
            || self.test_web_startup
            || self.project_metadata.is_some()
            || self.generated_project_composer.is_some()
            || self.test_dormant_projection.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Dormant RPC requires its own fresh loopback bootstrap.",
            ));
        }
        let lane = rpc::dormant_projection::DormantLane::new(store, thread_id);
        if !lane.admitted() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Dormant RPC requires one eligible server-owned root.",
            ));
        }
        self.test_dormant_projection = Some(Arc::new(lane));
        Ok(self)
    }

    pub fn with_test_thread_fixture(
        mut self,
        state_dir: &Path,
        writable: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if self.search_fixture
            || self.project_rpc_event_shell.is_some()
            || self.project_metadata.is_some()
            || self.generated_project_composer.is_some()
            || self.test_dormant_projection.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Project metadata or dormant RPC cannot be combined with a test thread.",
            )
            .into());
        }
        self.test_thread = Some(Arc::new(thread_fixture::FixtureStore::open(
            state_dir, writable,
        )?));
        Ok(self)
    }

    pub fn with_test_acp_drafts(mut self) -> io::Result<Self> {
        if self.test_thread.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "ACP drafts require a thread fixture",
            ));
        }
        self.test_acp_drafts = Some(Arc::new(acp_fixture::ScratchDrafts::new()?));
        Ok(self)
    }

    /// Serve the real service families to the one bootstrap session, which
    /// then holds the original local owner's permissions.
    pub fn with_workspace_services(mut self, lane: crate::services::Lane) -> io::Result<Self> {
        let can_bootstrap = self
            .shared
            .state
            .lock()
            .map_err(|_| io::Error::other("Could not check workspace service authentication"))?
            .bootstrap
            .is_some()
            || self.real.is_some();
        if !can_bootstrap
            || self.search_fixture
            || self.project_rpc_event_shell.is_some()
            || self.test_thread.is_some()
            || self.project_metadata.is_some()
            || self.generated_project_composer.is_some()
            || self.test_dormant_projection.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Workspace services need a bootstrap credential and no fixture or project lane.",
            ));
        }
        self.workspace_services = Some(Arc::new(lane));
        Ok(self)
    }

    /// Authenticate with persisted sessions and pairing links in `state_dir`
    /// instead of the single in-memory fixture session. `desktop_credential`
    /// is the launcher's reusable bootstrap credential, if it passed one.
    pub fn with_persisted_sessions(
        mut self,
        state_dir: &Path,
        desktop_credential: Option<&str>,
    ) -> io::Result<Self> {
        if self.search_fixture
            || self.project_rpc_event_shell.is_some()
            || self.test_thread.is_some()
            || self.project_metadata.is_some()
            || self.generated_project_composer.is_some()
            || self.test_dormant_projection.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Persisted sessions cannot be combined with a fixture or project lane.",
            ));
        }
        self.real = Some(Arc::new(real::RealAuth::open(
            state_dir,
            desktop_credential,
            &self.shared.cookie_name,
        )?));
        Ok(self)
    }

    /// The one-time browser pairing URL a server without a desktop launcher
    /// prints at startup (`announceStartupPairingUrl`); `None` when the
    /// launcher already holds a bootstrap credential.
    pub fn startup_pairing_url(&self) -> io::Result<Option<String>> {
        let Some(real) = self
            .real
            .as_ref()
            .filter(|real| real.policy != "desktop-managed-local")
        else {
            return Ok(None);
        };
        let issued = real
            .startup_pairing()
            .map_err(|_| io::Error::other("Could not issue the startup pairing link"))?;
        Ok(Some(format!(
            "{}/pair#token={}",
            self.shared.origin, issued.credential
        )))
    }

    /// Enable local-only trace recording on the explicitly configured workspace owner.
    pub fn with_local_trace_ingest(self) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            if self.workspace_services.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Local trace ingestion requires explicit workspace services.",
                ));
            }
            Ok(Self {
                local_trace_ingest: true,
                ..self
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Local trace ingestion is not supported on this platform.",
            ))
        }
    }

    pub fn with_native_keybindings_scratch(
        mut self,
        admission: NativeKeybindingsScratchAdmission,
    ) -> io::Result<Self> {
        if self.workspace_services.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Scratch keybindings need an explicit workspace-services owner lane.",
            ));
        }
        self.native_keybindings_scratch = Some(admission.0);
        Ok(self)
    }

    pub fn with_test_web_startup(mut self) -> io::Result<Self> {
        let read_only = self
            .test_thread
            .as_ref()
            .is_some_and(|fixture| !fixture.writable)
            && self.test_acp_drafts.is_none()
            && self.test_acp_chat.is_none();
        let can_bootstrap = self
            .shared
            .state
            .lock()
            .map_err(|_| io::Error::other("Could not check browser fixture authentication"))?
            .bootstrap
            .is_some();
        if !read_only
            || !can_bootstrap
            || self
                .config
                .as_ref()
                .and_then(|source| source.environment.orchestration_protocol_version)
                != Some(2)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Web startup requires read-only disposable protocol-2 fixture and bootstrap",
            ));
        }
        self.original_projects = Some(Arc::new(original_projects::StartupProjects::new()?));
        self.test_web_startup = true;
        Ok(self)
    }

    fn local_request(&self, headers: &HeaderMap) -> bool {
        if unique_header(headers, header::HOST) != Some(Some(self.shared.authority.as_str())) {
            return false;
        }

        match unique_header(headers, header::ORIGIN) {
            Some(None) => {
                !self.search_fixture
                    && self.test_dormant_projection.is_none()
                    && self.generated_project_composer.is_none()
            }
            Some(Some(origin)) => origin == self.shared.origin,
            None => false,
        }
    }
}

fn unique_header(headers: &HeaderMap, name: header::HeaderName) -> Option<Option<&str>> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, None) => Some(None),
        (Some(value), None) => Some(Some(value.to_str().ok()?)),
        _ => None,
    }
}

pub fn routes(state: BrowserAuth) -> Router {
    let workspace_reads = cfg!(target_os = "linux")
        && state.workspace_services.is_some()
        && state.original_projects.is_none()
        && state.project_rpc_event_shell.is_none();
    let router = if state.real.is_some() {
        real_http::routes()
    } else {
        Router::new()
            .route(AUTH_SESSION_PATH, get(get_session))
            .route(AUTH_BROWSER_SESSION_PATH, post(create_session))
    };
    let router = if let Some(lane) = state.project_rpc_event_shell.as_ref() {
        #[cfg(unix)]
        let router = if state.phased_discovery.is_some() {
            router.merge(rpc::discoverable_phased_ticket_routes())
        } else if state.uses_developer_first_message_fixture() {
            router.merge(rpc::private_first_message_ticket_routes())
        } else {
            router.merge(rpc::ticket_routes())
        };
        #[cfg(not(unix))]
        let router = router.merge(rpc::ticket_routes());
        if lane.dormant().is_some() {
            router.route(
                "/api/orchestration/shell",
                get(rpc::dormant_shell::http_shell),
            )
        } else {
            #[cfg(unix)]
            {
                let router = router.route(
                    "/api/orchestration/shell",
                    get(bound_dispatch_startup_shell),
                );
                let router = if matches!(lane.as_ref(), EventShellLane::Phased(_)) {
                    router
                        .merge(phased_bound_reads::routes())
                        .merge(phased_project_reads::routes())
                        .merge(phased_project_mutation::routes())
                } else {
                    router
                };
                if state.phased_discovery.is_some() {
                    router.route(
                        t3_native_protocol::ENVIRONMENT_PATH,
                        get(bound_dispatch_environment),
                    )
                } else if matches!(lane.as_ref(), EventShellLane::BoundDispatch { lane, .. } if lane.has_startup_config())
                {
                    router.merge(rpc::original_ticket_compat_routes()).route(
                        t3_native_protocol::ENVIRONMENT_PATH,
                        get(bound_dispatch_environment),
                    )
                } else {
                    router
                }
            }
            #[cfg(not(unix))]
            router
        }
    } else if state.search_fixture {
        router.merge(rpc::search_lane_routes(state.authored_search.is_some()))
    } else if state.generated_project_composer.is_some() {
        let router = router.merge(project_metadata::generated_routes());
        if state.shared_project_history {
            router.merge(shared_history::routes())
        } else {
            router
        }
    } else if state.project_rpc_dormant_create.is_some() {
        router
            .route("/api/native-projects", get(dormant_create_catalog))
            .merge(rpc::ticket_routes())
    } else if state.test_dormant_projection.is_some() {
        router.merge(rpc::ticket_routes())
    } else {
        router
            .merge(rpc::routes(!workspace_reads))
            .merge(acp_fixture::routes())
            .merge(acp_chat::routes())
            .merge(workspace_fixture::routes())
            .merge(project_metadata::routes(
                state.project_metadata.is_some() && !state.synthetic_project_chat,
            ))
            .merge(project_acp_drafts::routes(
                state.project_acp_drafts.is_some(),
            ))
    };
    let router = if state.original_projects.is_some() {
        router.merge(original_projects::routes())
    } else {
        router
    };
    let router = if state.workspace_services.is_some() {
        router
            .merge(project_mutation_http::routes())
            .merge(voice_credential_status_http::routes(cfg!(unix)))
            .merge(voice_cloud_http::routes())
            .merge(original_projects::workspace_snapshot_routes())
    } else {
        router
    };
    let router = if state.real.is_some() && state.workspace_services.is_some() {
        router.merge(real_routes::routes())
    } else {
        router
    };
    // The original thread routes are served by exactly one owner. The
    // normal workspace-service lane never reads either disposable fixture.
    #[cfg(target_os = "linux")]
    let router = if workspace_reads {
        router
            .merge(workspace_thread_reads::routes())
            .merge(workspace_shell_http::routes())
    } else {
        router
    };
    #[cfg(target_os = "linux")]
    let router = if state.local_trace_ingest && state.workspace_services.is_some() {
        router.merge(browser_trace_ingest::routes(|state_dir, body| async move {
            use crate::services::server_misc::{trace_ingest, trace_ingest_store};
            use browser_trace_ingest::TraceIngestError;

            let records = trace_ingest::decode_otlp_trace_records(&body)
                .map_err(|_| TraceIngestError::InvalidPayload)?;
            if records.is_empty() {
                return Err(TraceIngestError::InvalidPayload);
            }
            trace_ingest_store::append_trace_batch(&state_dir, records)
                .await
                .map_err(|_| TraceIngestError::WriteFailed)
        }))
    } else {
        router
    };
    let router = if state.real.is_some() {
        router.layer(axum::middleware::from_fn_with_state(
            state.clone(),
            real_http::authenticate,
        ))
    } else {
        router
    };
    router
        .layer(axum::extract::DefaultBodyLimit::max(1024))
        .with_state(state)
}

/// Public descriptor for the exact configured loopback server. This does not
/// release auth state or workspace paths, and cannot select another tenant.
#[cfg(unix)]
async fn bound_dispatch_environment(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    if uri.query().is_some() || !auth.local_request(&headers) {
        return no_store(StatusCode::FORBIDDEN);
    }
    match auth.project_rpc_event_shell.as_deref() {
        Some(EventShellLane::BoundDispatch { lane, .. }) => match lane.environment() {
            Some(environment) => no_store(Json(environment.clone())),
            None => no_store(StatusCode::NOT_FOUND),
        },
        Some(EventShellLane::Phased(_)) => match &auth.phased_discovery {
            Some(environment) if uri.scheme().is_none() && uri.authority().is_none() => {
                no_store(Json(environment.clone()))
            }
            Some(_) => no_store(StatusCode::FORBIDDEN),
            None => no_store(StatusCode::NOT_FOUND),
        },
        _ => no_store(StatusCode::NOT_FOUND),
    }
}

// An honest single startup read. Admission closes this view before queuing
// Send; it is not a replacement for a changing authenticated shell.
#[cfg(unix)]
async fn bound_dispatch_startup_shell(
    State(auth): State<BrowserAuth>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    if method != axum::http::Method::GET {
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    let origin_allowed = match unique_header(&headers, header::ORIGIN) {
        Some(Some(origin)) => origin == auth.shared.origin,
        // An ordinary same-origin renderer GET may omit Origin. Extend only
        // the configured phased read, not any mutation, ticket or upgrade.
        Some(None) => {
            auth.phased_discovery.is_some()
                && auth
                    .project_rpc_event_shell
                    .as_deref()
                    .is_some_and(|lane| matches!(lane, EventShellLane::Phased(_)))
                && uri.scheme().is_none()
                && uri.authority().is_none()
                && !["forwarded", "x-forwarded-host", "x-forwarded-proto"]
                    .iter()
                    .any(|name| headers.contains_key(*name))
                && unique_header(&headers, header::HeaderName::from_static("sec-fetch-site"))
                    == Some(Some("same-origin"))
        }
        None => false,
    };
    if !auth.local_request(&headers) || !origin_allowed {
        return no_store(StatusCode::FORBIDDEN);
    }
    let Some(event_lane) = auth.project_rpc_event_shell.as_ref() else {
        return no_store(StatusCode::NOT_FOUND);
    };

    if matches!(event_lane.as_ref(), EventShellLane::Phased(_))
        && (headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop"))
    {
        return denied();
    }
    let (session_id, expiry, selected) = {
        let Ok(state) = auth.shared.state.lock() else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        let Some(session) =
            authenticated_session(&state, &headers, &auth.shared.cookie_name, Instant::now())
                .filter(|session| event_lane.allowed_session(session))
        else {
            return denied();
        };
        let Some(selected) = resolve_event_lane(event_lane, &state) else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        (session.id, session.deadline, selected)
    };
    if unique_header(
        &headers,
        axum::http::HeaderName::from_static("x-t3-orchestration-protocol"),
    ) != Some(Some("2"))
    {
        return no_store((
            StatusCode::UPGRADE_REQUIRED,
            Json(serde_json::json!({
                "code":"orchestration_protocol_incompatible",
                "message":"Update this client to one that supports orchestration protocol 2.",
                "orchestrationProtocolVersion":2,
            })),
        ));
    }
    if uri.query().is_some() {
        return no_store(StatusCode::BAD_REQUEST);
    }
    let live = || {
        auth.shared.state.lock().is_ok_and(|state| {
            event_phase_is_current(&state, event_lane, &selected)
                && state.session.as_ref().is_some_and(|session| {
                    session.id == session_id
                        && session.deadline == expiry
                        && expiry > Instant::now()
                        && selected.allowed_session(session)
                })
        })
    };
    match selected.as_ref() {
        EventShellLane::BoundDispatch { lane, .. } if live() => {
            if let Some(bytes) = lane.startup_json() {
                return no_store(([(header::CONTENT_TYPE, "application/json")], bytes.to_vec()));
            }
            if !matches!(event_lane.as_ref(), EventShellLane::Phased(_))
                || auth.phased_discovery.is_none()
            {
                return no_store(StatusCode::CONFLICT);
            }
            let read_deadline = expiry.min(Instant::now() + std::time::Duration::from_secs(2));
            let result = tokio::time::timeout_at(
                read_deadline.into(),
                lane.owner_for_read().original_completed_shell(),
            )
            .await;
            if !live() {
                return denied();
            }
            match result {
                Ok(Ok(Some(snapshot))) => no_store(Json(snapshot)),
                _ => no_store(StatusCode::CONFLICT),
            }
        }
        EventShellLane::ClientCreate(lane) => match lane.snapshot(expiry, live).await {
            Some(snapshot) => no_store(Json(snapshot)),
            None => no_store(StatusCode::SERVICE_UNAVAILABLE),
        },
        EventShellLane::BoundDispatch { .. } | EventShellLane::Phased(_) => {
            no_store(StatusCode::SERVICE_UNAVAILABLE)
        }
        EventShellLane::Dormant(_) => no_store(StatusCode::NOT_FOUND),
        #[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
        EventShellLane::FirstMessageFixture(_) => no_store(StatusCode::NOT_FOUND),
    }
}

fn dormant_create_refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "Dormant create requires a fresh, dedicated loopback bootstrap.",
    )
}

async fn dormant_create_catalog(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    if !auth.local_request(&headers)
        || unique_header(&headers, header::ORIGIN) != Some(Some(auth.shared.origin.as_str()))
    {
        return no_store(StatusCode::FORBIDDEN);
    }
    let Some(store) = auth.project_metadata.as_ref().cloned() else {
        return no_store(StatusCode::NOT_FOUND);
    };
    let session = || {
        let state = auth.shared.state.lock().ok()?;
        authenticated_session(&state, &headers, &auth.shared.cookie_name, Instant::now())
            .filter(|entry| entry.project_metadata_write)
            .map(|entry| entry.id)
    };
    let Some(before) = session() else {
        return denied();
    };
    let snapshot = tokio::task::spawn_blocking(move || store.snapshot()).await;
    if session() != Some(before) {
        return denied();
    }
    match snapshot {
        Ok(Ok(snapshot)) => no_store(Json(snapshot)),
        _ => no_store(StatusCode::SERVICE_UNAVAILABLE),
    }
}

fn no_store<T: IntoResponse>(body: T) -> Response {
    ([(header::CACHE_CONTROL, "private, no-store")], body).into_response()
}

fn denied() -> Response {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Denial {
        #[serde(rename = "_tag")]
        tag: &'static str,
        code: &'static str,
        reason: &'static str,
        trace_id: String,
    }
    no_store((
        StatusCode::UNAUTHORIZED,
        Json(Denial {
            tag: "EnvironmentAuthInvalidError",
            code: "auth_invalid",
            reason: "invalid_credential",
            trace_id: Uuid::new_v4().to_string(),
        }),
    ))
}

fn session_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut selected = None;
    for header in headers.get_all(header::COOKIE) {
        for cookie in header.to_str().ok()?.split(';') {
            if let Some((key, val)) = cookie.trim().split_once('=')
                && key == name
                && selected.replace(val).is_some()
            {
                return None;
            }
        }
    }
    selected
}

fn authenticated_session<'a>(
    state: &'a AuthState,
    headers: &HeaderMap,
    cookie_name: &str,
    now: Instant,
) -> Option<&'a Session> {
    if let Some(found) = real_http::cached(&state.real_sessions, headers, cookie_name, now) {
        return Some(found);
    }
    state.session.as_ref().filter(|entry| {
        entry.deadline > now
            && session_cookie(headers, cookie_name).is_some_and(|cookie| {
                let presented: [u8; 32] = Sha256::digest(cookie).into();
                bool::from(entry.digest.ct_eq(&presented))
            })
    })
}

fn descriptor(state: &AuthState, cookie_name: &str, now: Instant) -> AuthDescriptor {
    AuthDescriptor {
        policy: "desktop-managed-local",
        bootstrap_methods: if state
            .bootstrap
            .as_ref()
            .is_some_and(|entry| entry.deadline > now)
        {
            &["desktop-bootstrap"]
        } else {
            &[]
        },
        session_methods: &[COOKIE_METHOD],
        session_cookie_name: cookie_name.to_owned(),
    }
}

async fn get_session(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    if !auth.local_request(&headers) {
        return no_store(StatusCode::FORBIDDEN);
    }
    let Ok(state) = auth.shared.state.lock() else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let now = Instant::now();
    let descriptor = descriptor(&state, &auth.shared.cookie_name, now);
    let session = authenticated_session(&state, &headers, &auth.shared.cookie_name, now);
    no_store(Json(SessionState {
        auth: descriptor,
        session_id: session.map(|entry| entry.id.to_string()),
        session: session
            .map(|entry| SessionStatus::SignedIn(entry.response()))
            .unwrap_or(SessionStatus::SignedOut {
                authenticated: false,
            }),
    }))
}

async fn create_session(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    Json(input): Json<BrowserSessionRequest>,
) -> Response {
    if !auth.local_request(&headers) {
        return no_store(StatusCode::FORBIDDEN);
    }
    let Ok(mut state) = auth.shared.state.lock() else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let now = Instant::now();
    if auth
        .project_rpc_event_shell
        .as_ref()
        .is_some_and(|lane| lane.dormant().is_none() || !lane.can_operate())
        && unique_header(&headers, header::ORIGIN) != Some(Some(auth.shared.origin.as_str()))
    {
        return no_store(StatusCode::FORBIDDEN);
    }
    #[cfg(unix)]
    if auth.uses_developer_first_message_fixture()
        && (headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop"))
    {
        return denied();
    }
    let submitted: [u8; 32] = Sha256::digest(input.credential.trim()).into();
    if !state
        .bootstrap
        .as_ref()
        .is_some_and(|entry| entry.deadline > now && bool::from(entry.digest.ct_eq(&submitted)))
    {
        return denied();
    }
    let Some(expires_at) = OffsetDateTime::now_utc()
        .checked_add(time::Duration::seconds(SESSION_TTL.as_secs() as i64))
        .and_then(|value| value.format(&Rfc3339).ok())
    else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let cookie = format!(
        "{}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
        auth.shared.cookie_name,
        SESSION_TTL.as_secs()
    );
    let Ok(cookie) = HeaderValue::from_str(&cookie) else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let session = Session {
        id: Uuid::new_v4(),
        digest: Sha256::digest(token).into(),
        deadline: now + SESSION_TTL,
        expires_at,
        fixture_operate: auth
            .project_rpc_event_shell
            .as_ref()
            .is_some_and(|lane| lane.can_operate())
            || auth
                .test_thread
                .as_ref()
                .is_some_and(|store| store.writable),
        fixture_acp_write: auth.test_acp_drafts.is_some(),
        project_metadata_write: auth.project_metadata.is_some(),
        generated_project_composer: auth.generated_project_composer.is_some(),
        project_acp_drafts: auth.project_acp_drafts.is_some(),
        synthetic_project_chat: auth.synthetic_project_chat,
        workspace_services: auth.workspace_services.is_some(),
        granted: None,
    };
    let response = session.response();
    #[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
    if let Some(EventShellLane::FirstMessageFixture(fixture)) =
        auth.project_rpc_event_shell.as_deref()
        && !fixture.pin_session(session.id, session.deadline)
    {
        return denied();
    }
    // Check and consume under the same lock so two requests cannot use one nonce.
    state.bootstrap = None;
    state.session = Some(session);
    state.tickets.clear();
    state.search_tickets.clear();
    let mut response = no_store(Json(response));
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn explicit_phased_discovery_and_original_rpc_mint_follow_the_active_phase() {
        use axum::{
            body::{Body, to_bytes},
            http::{Method, Request},
        };
        use serde_json::{Value, json};
        use tower::ServiceExt;

        let environment = Uuid::new_v4();
        let address: SocketAddr = "127.0.0.1:49123".parse().unwrap();
        let origin = format!("http://{address}");
        let nonce = Uuid::new_v4().simple().to_string().repeat(2);
        let auth = || BrowserAuth::new(address, environment, Some(&nonce)).unwrap();
        assert!(
            auth()
                .with_private_discoverable_phased_client_thread_create(Uuid::nil())
                .is_err()
        );
        assert!(
            auth()
                .with_private_discoverable_phased_client_thread_create(Uuid::new_v4())
                .is_err()
        );
        let (plain, _plain_supervisor, _plain_task) =
            auth().with_private_phased_client_thread_create().unwrap();
        let (configured, _supervisor, _task) = auth()
            .with_private_discoverable_phased_client_thread_create(environment)
            .unwrap();
        let configured_router = routes(configured.clone());
        let plain_router = routes(plain);

        const DISCOVERY: &str = t3_native_protocol::ENVIRONMENT_PATH;
        const DEFAULT_TICKET: &str = "/api/auth/websocket-ticket";
        const RPC_TICKET: &str = "/api/auth/websocket-ticket/rpc";
        const MEDIA_TICKET: &str = "/api/auth/websocket-ticket/media";
        let request = |router: &Router,
                       method: Method,
                       uri: &str,
                       origin: Option<&str>,
                       cookie: Option<&str>,
                       credential: Option<(&str, &str)>,
                       body: Option<Value>| {
            let mut builder = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::HOST, address.to_string());
            if let Some(origin) = origin {
                builder = builder.header(header::ORIGIN, origin);
            }
            if let Some(cookie) = cookie {
                builder = builder.header(header::COOKIE, cookie);
            }
            if let Some((name, value)) = credential {
                builder = builder.header(name, value);
            }
            let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
            router.clone().oneshot(builder.body(body).unwrap())
        };
        assert_eq!(
            request(
                &plain_router,
                Method::GET,
                DISCOVERY,
                None,
                None,
                None,
                None
            )
            .await
            .unwrap()
            .status(),
            StatusCode::NOT_FOUND
        );
        let response = request(
            &configured_router,
            Method::GET,
            DISCOVERY,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        let descriptor: EnvironmentDescriptor =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(
            descriptor.environment_id,
            environment.hyphenated().to_string()
        );
        assert_eq!(descriptor.orchestration_protocol_version, Some(2));
        assert_eq!(
            descriptor.capabilities,
            t3_native_protocol::Capabilities::default()
        );
        assert_eq!(
            request(
                &configured_router,
                Method::GET,
                DISCOVERY,
                Some("https://example.invalid"),
                None,
                None,
                None
            )
            .await
            .unwrap()
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(
                &configured_router,
                Method::POST,
                DEFAULT_TICKET,
                Some(&origin),
                None,
                None,
                None
            )
            .await
            .unwrap()
            .status(),
            StatusCode::UNAUTHORIZED
        );

        let response = request(
            &configured_router,
            Method::POST,
            AUTH_BROWSER_SESSION_PATH,
            Some(&origin),
            None,
            Some(("content-type", "application/json")),
            Some(json!({"credential": nonce})),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let mint = |uri: &str, origin: Option<&str>, explicit: Option<(&str, &str)>| {
            request(
                &configured_router,
                Method::POST,
                uri,
                origin,
                Some(cookie),
                explicit,
                None,
            )
        };
        for ticket_endpoint in [DEFAULT_TICKET, RPC_TICKET] {
            let response = mint(ticket_endpoint, Some(&origin), None).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(body["ticket"].as_str().unwrap().len(), 64);
            assert!(body["expiresAt"].is_string());
            assert_eq!(
                mint(ticket_endpoint, None, None).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                mint(
                    ticket_endpoint,
                    Some(&origin),
                    Some(("authorization", "Bearer unsupported"))
                )
                .await
                .unwrap()
                .status(),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                mint(&format!("{ticket_endpoint}?flag=1"), Some(&origin), None)
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            mint(MEDIA_TICKET, Some(&origin), None)
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_IMPLEMENTED
        );
        // Simulate the locked transition with no active phase: neither
        // alias may mint, even for a previously admitted browser cookie.
        {
            let mut state = configured.shared.state.lock().unwrap();
            state.phased_lane = None;
            state.tickets.clear();
        }
        for ticket_endpoint in [DEFAULT_TICKET, RPC_TICKET, MEDIA_TICKET] {
            assert_eq!(
                mint(ticket_endpoint, Some(&origin), None)
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn archive_rpc_cannot_enable_synthetic_chat_in_either_order() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let base = || {
            let store = crate::native_project_store::ProjectStore::open(directory.path()).unwrap();
            BrowserAuth::new(
                "127.0.0.1:1234".parse().unwrap(),
                Uuid::new_v4(),
                Some(&"a".repeat(64)),
            )
            .unwrap()
            .with_project_metadata(store)
            .unwrap()
        };
        assert!(
            base()
                .with_project_rpc_archive_compat()
                .unwrap()
                .with_synthetic_project_chat()
                .is_err()
        );
        assert!(
            base()
                .with_synthetic_project_chat()
                .unwrap()
                .with_project_rpc_archive_compat()
                .is_err()
        );

        let title = base().with_project_rpc_title_compat().unwrap();
        assert!(!title.project_rpc_archive_compat && !title.project_rpc_pin_compat);
        let lane = title.project_rpc_metadata_lane.clone().unwrap();
        let both = title.with_project_rpc_archive_compat().unwrap();
        assert!(both.project_rpc_title_compat && both.project_rpc_archive_compat);
        assert!(Arc::ptr_eq(
            &lane,
            both.project_rpc_metadata_lane.as_ref().unwrap()
        ));

        let archive = base().with_project_rpc_archive_compat().unwrap();
        assert!(
            archive.project_rpc_archive_compat
                && !archive.project_rpc_title_compat
                && !archive.project_rpc_pin_compat
        );
        assert!(
            base()
                .with_project_rpc_title_compat()
                .unwrap()
                .with_synthetic_project_chat()
                .is_ok()
        );
    }

    #[test]
    fn pin_rpc_is_independent_and_shares_the_metadata_lane() {
        let auth = BrowserAuth::new(
            "127.0.0.1:1234".parse().unwrap(),
            Uuid::new_v4(),
            Some(&"a".repeat(64)),
        )
        .unwrap();
        assert!(auth.clone().with_project_rpc_pin_compat().is_err());
        let directory = tempfile::tempdir().unwrap();
        let base = auth
            .with_project_metadata(
                crate::native_project_store::ProjectStore::open(directory.path()).unwrap(),
            )
            .unwrap();
        assert!(
            base.clone()
                .with_synthetic_project_chat()
                .unwrap()
                .with_project_rpc_pin_compat()
                .is_err()
        );
        let pin = base.with_project_rpc_pin_compat().unwrap();
        assert!(
            pin.project_rpc_pin_compat
                && !pin.project_rpc_title_compat
                && !pin.project_rpc_archive_compat
                && pin.project_rpc_shell_compat.is_none()
        );
        assert!(pin.clone().with_synthetic_project_chat().is_err());
        let lane = pin.project_rpc_metadata_lane.clone().unwrap();
        let combined = pin
            .with_project_rpc_title_compat()
            .unwrap()
            .with_project_rpc_archive_compat()
            .unwrap();
        assert!(
            combined.project_rpc_pin_compat
                && combined.project_rpc_title_compat
                && combined.project_rpc_archive_compat
        );
        assert!(Arc::ptr_eq(
            &lane,
            combined.project_rpc_metadata_lane.as_ref().unwrap()
        ));
    }

    #[test]
    fn dormant_create_builds_its_own_scope_without_normal_metadata_authority() {
        let fresh = || {
            BrowserAuth::new(
                "127.0.0.1:43322".parse().unwrap(),
                Uuid::new_v4(),
                Some(&"a".repeat(64)),
            )
            .unwrap()
        };
        let no_bootstrap =
            BrowserAuth::new("127.0.0.1:43322".parse().unwrap(), Uuid::new_v4(), None).unwrap();
        assert!(no_bootstrap.with_project_rpc_dormant_create().is_err());
        let auth = fresh().with_project_rpc_dormant_create().unwrap();
        let store = auth.project_metadata.as_ref().unwrap();
        let snapshot = store.snapshot().unwrap();
        assert_eq!(snapshot.projects.len(), 1);
        assert!(snapshot.threads.is_empty());
        assert!(auth.project_rpc_metadata_lane.is_some());
        assert!(
            !auth.project_rpc_title_compat
                && !auth.project_rpc_archive_compat
                && !auth.project_rpc_pin_compat
        );
        assert!(auth.clone().with_project_rpc_dormant_create().is_err());
        assert!(auth.clone().with_project_rpc_title_compat().is_err());
        let other = fresh().with_project_rpc_dormant_create().unwrap();
        let other = other.project_metadata.as_ref().unwrap().snapshot().unwrap();
        assert_ne!(snapshot.projects[0].id, other.projects[0].id);
    }

    fn search_fixture_bootstrap() -> (BrowserAuth, String, HeaderMap) {
        let nonce = "f".repeat(64);
        let auth = BrowserAuth::new(
            "127.0.0.1:1234".parse().unwrap(),
            Uuid::new_v4(),
            Some(&nonce),
        )
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1234"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:1234"),
        );
        (auth, nonce, headers)
    }

    #[test]
    fn search_fixture_requires_unshared_fresh_bootstrap() {
        let (base, _, _) = search_fixture_bootstrap();
        assert!(base.clone().with_search_fixture().is_err());
        assert!(
            base.with_search_fixture()
                .unwrap()
                .with_search_fixture()
                .is_err()
        );
    }

    #[tokio::test]
    async fn search_ticket_is_exact_origin_one_use_and_session_bound() {
        let (base, nonce, headers) = search_fixture_bootstrap();
        let auth = base.with_search_fixture().unwrap();
        assert_eq!(
            auth.mint_search_ticket(&headers).unwrap_err().status(),
            StatusCode::UNAUTHORIZED
        );
        let response = create_session(
            State(auth.clone()),
            headers.clone(),
            Json(BrowserSessionRequest { credential: nonce }),
        )
        .await;
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let mut mint = headers.clone();
        mint.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
        let (ticket, expires) = auth.mint_search_ticket(&mint).unwrap();
        assert_eq!(ticket.len(), 64);
        assert!(OffsetDateTime::parse(&expires, &Rfc3339).is_ok());
        let mut missing_origin = headers.clone();
        missing_origin.remove(header::ORIGIN);
        assert_eq!(
            auth.consume_search_ticket(&missing_origin, &ticket)
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );
        let parent = auth.consume_search_ticket(&headers, &ticket).unwrap();
        assert!(auth.search_session_active(parent));
        assert_eq!(
            auth.consume_search_ticket(&headers, &ticket)
                .unwrap_err()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let (next, _) = auth.mint_search_ticket(&mint).unwrap();
        auth.shared
            .state
            .lock()
            .unwrap()
            .session
            .as_mut()
            .unwrap()
            .id = Uuid::new_v4();
        assert!(!auth.search_session_active(parent));
        assert_eq!(
            auth.consume_search_ticket(&headers, &next)
                .unwrap_err()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn private_event_shell_viewer_bootstraps_and_mints_only_an_exact_origin_read_session() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt as _;

        let address = "127.0.0.1:1234".parse().unwrap();
        let nonce = "a".repeat(64);
        let fresh = || BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce)).unwrap();
        assert!(fresh().event_shell_project_id().is_none());
        for (auth, scopes) in [
            (
                fresh().with_private_event_shell_viewer().unwrap(),
                serde_json::json!(["orchestration:read"]),
            ),
            (
                fresh().with_project_rpc_event_shell().unwrap(),
                serde_json::json!(["orchestration:read", "orchestration:operate"]),
            ),
        ] {
            let project = auth.event_shell_project_id().unwrap().to_owned();
            let read_only = scopes.as_array().unwrap().len() == 1;
            let router = routes(auth);
            let send = |method: &'static str,
                        path: &'static str,
                        origin: Option<&'static str>,
                        cookie: Option<&str>,
                        body: Body| {
                let mut request = Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::HOST, "127.0.0.1:1234");
                if let Some(origin) = origin {
                    request = request.header(header::ORIGIN, origin);
                }
                if let Some(cookie) = cookie {
                    request = request.header(header::COOKIE, cookie);
                }
                router.clone().oneshot(
                    request
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("x-t3-orchestration-protocol", "2")
                        .body(body)
                        .unwrap(),
                )
            };
            let body = || Body::from(serde_json::json!({"credential":nonce}).to_string());
            if read_only {
                let refused = send("POST", AUTH_BROWSER_SESSION_PATH, None, None, body())
                    .await
                    .unwrap();
                assert_eq!(refused.status(), StatusCode::FORBIDDEN);
            }
            let origin = Some("http://127.0.0.1:1234");
            let signed = send("POST", AUTH_BROWSER_SESSION_PATH, origin, None, body())
                .await
                .unwrap();
            assert_eq!(signed.status(), StatusCode::OK);
            let cookie = signed.headers()[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_owned();
            let bytes = axum::body::to_bytes(signed.into_body(), 4096)
                .await
                .unwrap();
            let session: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(session["scopes"], scopes);
            assert_eq!(session["permissions"], scopes);

            let snapshot = send(
                "GET",
                "/api/orchestration/shell",
                origin,
                Some(&cookie),
                Body::empty(),
            )
            .await
            .unwrap();
            assert_eq!(snapshot.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(snapshot.into_body(), 16_384)
                .await
                .unwrap();
            let snapshot: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(snapshot["projects"][0]["id"], project);
            assert_eq!(snapshot["threads"], serde_json::json!([]));

            let ticket = "/api/auth/websocket-ticket/rpc";
            let unscoped = send("POST", ticket, None, Some(&cookie), Body::empty())
                .await
                .unwrap();
            assert_eq!(unscoped.status(), StatusCode::FORBIDDEN);
            let scoped = send("POST", ticket, origin, Some(&cookie), Body::empty())
                .await
                .unwrap();
            assert_eq!(scoped.status(), StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn generated_composer_requires_exact_origin_and_never_grants_legacy_permissions() {
        let address: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let nonce = "a".repeat(64);
        let directory = tempfile::tempdir().unwrap();
        let store = || ProjectStore::open(directory.path()).unwrap();
        let actor = PreviewActor::new(Uuid::new_v4(), vec![Uuid::new_v4()])
            .await
            .unwrap();
        let base = BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce)).unwrap();
        assert!(
            base.clone()
                .with_project_metadata(store())
                .unwrap()
                .with_generated_project_composer(store(), actor.clone())
                .is_err()
        );
        let auth = base
            .with_generated_project_composer(store(), actor.clone())
            .unwrap();
        assert!(auth.clone().with_project_metadata(store()).is_err());
        assert!(auth.clone().with_synthetic_project_chat().is_err());
        assert!(auth.clone().with_project_rpc_title_compat().is_err());

        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1234"));
        let bootstrap = |headers| {
            create_session(
                State(auth.clone()),
                headers,
                Json(BrowserSessionRequest {
                    credential: nonce.clone(),
                }),
            )
        };
        assert_eq!(
            bootstrap(headers.clone()).await.status(),
            StatusCode::FORBIDDEN
        );
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:1234"),
        );
        let response = bootstrap(headers).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let signed_in: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let expected =
            serde_json::json!(["orchestration:read", "native-projects:generated-composer"]);
        assert_eq!(signed_in["scopes"], expected);
        assert_eq!(signed_in["permissions"], expected);
        assert!(
            auth.with_generated_project_composer(store(), actor)
                .is_err()
        );
    }

    #[tokio::test]
    async fn expired_bootstrap_nonce_cannot_create_a_session() {
        let address: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let nonce = "a".repeat(64);
        let auth = BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce)).unwrap();
        auth.shared
            .state
            .lock()
            .unwrap()
            .bootstrap
            .as_mut()
            .unwrap()
            .deadline = Instant::now() - Duration::from_secs(1);
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1234"));
        let response = create_session(
            State(auth),
            headers,
            Json(BrowserSessionRequest { credential: nonce }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn expired_session_is_signed_out_even_with_its_real_cookie() {
        let auth =
            BrowserAuth::new("127.0.0.1:1234".parse().unwrap(), Uuid::new_v4(), None).unwrap();
        let token = "expired-token";
        auth.shared.state.lock().unwrap().session = Some(Session {
            id: Uuid::new_v4(),
            digest: Sha256::digest(token).into(),
            deadline: Instant::now() - Duration::from_secs(1),
            expires_at: "1970-01-01T00:00:00Z".into(),
            fixture_operate: false,
            fixture_acp_write: false,
            project_metadata_write: false,
            generated_project_composer: false,
            project_acp_drafts: false,
            synthetic_project_chat: false,
            workspace_services: false,
            granted: None,
        });
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1234"));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{}={token}", auth.shared.cookie_name)).unwrap(),
        );
        let response = get_session(State(auth), headers).await;
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["authenticated"],
            false
        );
    }
}
