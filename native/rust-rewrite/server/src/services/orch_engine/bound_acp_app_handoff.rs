//! Trusted provisioning for one ephemeral, text-only ACP application scope.
//!
//! Never called by a public route. The host supplies an already connected,
//! independently isolated peer and is responsible for any process, listener,
//! authorization of the recipient, or secure delivery channel. This creates
//! neither a process nor a listener and is not the regular project catalog.

use std::{
    future::Future,
    net::SocketAddr,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{Router, http::HeaderValue};
use serde_json::{Map, json};
use tokio::io::{AsyncRead, AsyncWrite};

#[cfg(unix)]
use super::{
    bound_acp_actor::{
        BoundAcpOwner, new_original_dispatch_event_shell_owner,
        new_original_dispatch_literal_event_shell_owner,
        new_original_dispatch_stoppable_event_shell_owner,
        new_original_dispatch_stopped_event_shell_owner,
    },
    bound_acp_http::bound_acp_generated_two_turn_history_router,
};

use super::{
    bound_acp_actor::{
        new_bound_acp_owner, new_retained_bound_acp_owner, new_selected_natural_two_slot_owner,
        new_selected_retained_bound_acp_owner, new_selected_second_stoppable_two_slot_owner,
        new_two_slot_bound_acp_owner, new_two_slot_stoppable_bound_acp_owner,
    },
    bound_acp_http::{
        BoundAcpHttpConfig, BoundAcpTwoSlotHttpConfig, BoundAcpTwoSlotStoppableHttpConfig,
        bound_acp_http_router_with_catalog, bound_acp_selected_natural_two_slot_router,
        bound_acp_selected_second_stoppable_two_slot_router,
        bound_acp_two_slot_http_router_with_catalog,
        bound_acp_two_slot_stoppable_http_router_with_catalog,
    },
    bound_acp_http_intake::BoundAcpHttpIntake,
    bound_acp_model_policy::{
        BoundAcpModelPreference, authorize_first_model, valid as valid_model_literal,
    },
    bound_acp_original_projects::read_bound_acp_original_projects,
    bound_acp_owned_store::{
        BoundAcpOwnedStore, BoundAcpRetainedArtifact, SelectedRetiredArtifact,
    },
    bound_acp_start::BoundAcpStart,
    ids::{CommandId, ProjectId, ProviderInstanceId, ProviderSessionId, ThreadId, Timestamp},
    provider::{
        AdapterError, EnsureThreadInput, ModelSelection, OpenSessionInput, ProviderAdapter,
        ProviderSession,
    },
};
use crate::{
    acp_launch_contract::{
        ArtifactDigests, DisposableLaunchRequirements, GeneratedWorkspace, InertLaunchPlan,
        RequirementsError, ResourceCeilings,
    },
    acp_provider_adapter::{AcpProviderAdapter, BoundLiteralSource},
    acp_transport::ProtocolGeneration,
    native_project_store::{SelectedActiveCatalogThread, SupervisorDisposableCatalog},
    services::orchestration::db::{StoreError, Stored},
};

const STARTUP_LIMIT: Duration = Duration::from_secs(25);
type OwnerTask = Pin<Box<dyn Future<Output = ()>>>;
type RetainedOwnerTask = Pin<Box<dyn Future<Output = Stored<BoundAcpRetainedArtifact>>>>;
type SelectedRetainedOwnerTask = Pin<Box<dyn Future<Output = Stored<SelectedRetiredArtifact>>>>;

#[cfg(unix)]
pub type EventShellReopenTask = Pin<
    Box<
        dyn Future<
            Output = Stored<super::bound_acp_event_shell_reopen::EventShellReopenedTranscript>,
        >,
    >,
>;

#[cfg(unix)]
pub type EventShellStoppedReopenTask = Pin<
    Box<dyn Future<Output = Stored<super::bound_acp_stopped_reopen_proof::StoppedReopenProof>>>,
>;

enum ProvisionedOwner {
    Temporary(OwnerTask),
    Retained(RetainedOwnerTask),
    SelectedRetained(SelectedRetainedOwnerTask),
    #[cfg(unix)]
    EventShellReopen(EventShellReopenTask),
}

enum ProvisionMode {
    Native,
    OriginalProjects,
    Retained,
    TwoSlot,
    TwoSlotStoppable,
    Selected(Box<BoundAcpOwnedStore>),
    SelectedNaturalTwoSlot(Box<BoundAcpOwnedStore>),
    SelectedSecondStoppable(Box<BoundAcpOwnedStore>),
    GeneratedEventShell(Box<BoundAcpOwnedStore>),
    #[cfg(unix)]
    GeneratedEventShellTwoSlot(Box<BoundAcpOwnedStore>),
    #[cfg(unix)]
    GeneratedEventShellTwoSlotStoppable(Box<BoundAcpOwnedStore>),
    #[cfg(unix)]
    GeneratedEventShellTwoSlotStoppableWithHistory(Box<BoundAcpOwnedStore>),
    #[cfg(unix)]
    ReopeningEventShell(Box<BoundAcpOwnedStore>, tokio::sync::oneshot::Receiver<()>),
    SelectedRetained(Box<BoundAcpOwnedStore>),
}

/// Trusted host data; never populate it from HTTP headers or a request body.
/// Bind is the exact nonzero loopback endpoint the caller plans to serve.
pub struct BoundAcpAppHost {
    pub bind: SocketAddr,
    pub instance: ProviderInstanceId,
    pub model: String,
}

/// Linear ownership of a prepared disposable scope. The private cwd and
/// generation are supervisor facts, not proof of OS isolation or permission
/// to run a provider, open a user workspace, or grant listener access.
pub struct PreparedSelectedAcp {
    host: BoundAcpAppHost,
    owned: Box<BoundAcpOwnedStore>,
    project_namespace: uuid::Uuid,
    generation: Arc<uuid::Uuid>,
    witness_issued: bool,
}

/// One in-process witness for activation of a prepared scope. Not serializable
/// and not a provider or OS capability.
pub struct SelectedAcpActivationWitness(Arc<uuid::Uuid>);

/// Read-only path pairing for a matching inert plan. Never accepted as
/// transport authority or supplied to an activation API.
pub struct PreparedAcpDirectories<'a> {
    host_record_cwd: &'a Path,
    peer_session_cwd: &'static str,
}

impl<'a> PreparedAcpDirectories<'a> {
    pub fn host_record_cwd(&self) -> &'a Path {
        self.host_record_cwd
    }
    pub fn peer_session_cwd(&self) -> &'static str {
        self.peer_session_cwd
    }
}

impl PreparedSelectedAcp {
    pub fn project(&self) -> &ProjectId {
        self.owned.project()
    }
    pub fn thread(&self) -> &ThreadId {
        self.owned.thread()
    }
    pub fn instance(&self) -> &ProviderInstanceId {
        self.owned.instance()
    }
    pub fn model(&self) -> &str {
        &self.host.model
    }
    pub fn cwd(&self) -> &Path {
        self.owned.cwd()
    }
    pub fn generation(&self) -> uuid::Uuid {
        *self.generation
    }

    /// Bind the inert readiness request to this actual prepared scope,
    /// not to reusable catalog IDs. This exports no host path, attestation,
    /// provider access, or authority to activate.
    pub fn disposable_launch_requirements(
        &self,
        artifacts: ArtifactDigests,
        limits: ResourceCeilings,
    ) -> Result<DisposableLaunchRequirements, RequirementsError> {
        DisposableLaunchRequirements::new(artifacts, self.generated_workspace(), limits)
    }

    fn generated_workspace(&self) -> GeneratedWorkspace {
        GeneratedWorkspace {
            project_instance: *self.project_namespace.as_bytes(),
            workdir_instance: *self.generation.as_bytes(),
        }
    }

    /// Keep the host-owned cwd and peer namespace distinct only after the
    /// inert plan proves this exact prepared scope; neither path authorizes
    /// an attached stream. No process or peer call happens here.
    pub fn checked_directories(
        &self,
        plan: &InertLaunchPlan,
    ) -> Stored<PreparedAcpDirectories<'_>> {
        if !plan.covers_workspace(self.generated_workspace()) {
            return Err(refused());
        }
        Ok(PreparedAcpDirectories {
            host_record_cwd: self.owned.cwd(),
            peer_session_cwd: plan.generated_workdir(),
        })
    }

    pub fn activation_witness(&mut self) -> Stored<SelectedAcpActivationWitness> {
        if self.witness_issued {
            return Err(refused());
        }
        self.witness_issued = true;
        Ok(SelectedAcpActivationWitness(Arc::clone(&self.generation)))
    }

    /// Test-only activation: a matching inert plan and the one-use owned
    /// witness must describe exactly this generated scope before consuming
    /// the in-memory peer. There is no process, live provider, or router.
    #[cfg(all(test, unix))]
    pub(crate) fn into_simulated_prepared_namespace(
        self,
        witness: SelectedAcpActivationWitness,
        plan: &InertLaunchPlan,
        open: impl FnOnce() -> tokio::io::DuplexStream + Send + 'static,
    ) -> Stored<(AcpProviderAdapter, Box<BoundAcpOwnedStore>)> {
        let peer_session_cwd = self.checked_directories(plan)?.peer_session_cwd();
        let (host, owned) = self.into_parts(witness)?;
        let instance = host.instance;
        let adapter = AcpProviderAdapter::with_simulated_prepared_namespace(
            instance,
            &host.model,
            PreparedAcpDirectories {
                host_record_cwd: owned.cwd(),
                peer_session_cwd,
            },
            open,
        )
        .map_err(|_| refused())?;
        Ok((adapter, owned))
    }

    fn into_parts(
        self,
        witness: SelectedAcpActivationWitness,
    ) -> Stored<(BoundAcpAppHost, Box<BoundAcpOwnedStore>)> {
        if !self.witness_issued || !Arc::ptr_eq(&self.generation, &witness.0) {
            return Err(refused());
        }
        Ok((self.host, self.owned))
    }
}

/// Allocate and verify the exact selected local scope before the trusted
/// supervisor connects any peer. No process, token, or router is created.
pub fn prepare_selected_bound_acp_app(
    host: BoundAcpAppHost,
    catalog: SupervisorDisposableCatalog,
    selected: SelectedActiveCatalogThread,
) -> Stored<PreparedSelectedAcp> {
    if !host.bind.ip().is_loopback() || host.bind.port() == 0 || !valid_model_literal(&host.model) {
        return Err(refused());
    }
    let owned = BoundAcpOwnedStore::new_selected(
        catalog,
        selected,
        host.instance.clone(),
        &host.model,
        Timestamp::now(),
    )?;
    let project_namespace = uuid::Uuid::new_v4();
    let generation = uuid::Uuid::new_v4();
    if project_namespace == generation {
        return Err(refused());
    }
    Ok(PreparedSelectedAcp {
        host,
        owned: Box::new(owned),
        project_namespace,
        generation: Arc::new(generation),
        witness_issued: false,
    })
}

/// Scoped capability for the independently authorized local client. Do not
/// persist it, include it in a URI, or render it in a UI. The authorization
/// header is marked sensitive, so standard HTTP Debug formatting redacts it.
pub struct BoundAcpAppAccess {
    pub origin: String,
    pub project: ProjectId,
    pub thread: ThreadId,
    pub command: CommandId,
    /// Present only in the separately trusted two-slot scratch provision.
    pub second_command: Option<CommandId>,
    authorization: HeaderValue,
}

impl BoundAcpAppAccess {
    pub fn authorization(&self) -> &HeaderValue {
        &self.authorization
    }
}

/// Open and verify exactly one session over an already injected peer, and
/// build the isolated router. The trusted callback receives the capability
/// only after the router and owner are ready to run. Drive the returned owner
/// future on a LocalSet (or join it locally); it owns the scratch DB and peer.
/// This function does not start the owner's run loop or serve the router.
pub async fn provision_bound_acp_app<T>(
    host: BoundAcpAppHost,
    peer: T,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (router, owner) = provision(host, peer, deliver, ProvisionMode::Native).await?;
    let ProvisionedOwner::Temporary(owner) = owner else {
        return Err(refused());
    };
    Ok((router, owner))
}

/// Trusted opt-in transfer of an already selected active thread from the
/// supervisor's disposable native catalog. This owns precisely that private
/// selection and the supplied peer; it does not open an ordinary catalog,
/// expose original or two-slot routes, or permit retained operation.
pub async fn provision_selected_bound_acp_app<T>(
    host: BoundAcpAppHost,
    catalog: SupervisorDisposableCatalog,
    selected: SelectedActiveCatalogThread,
    peer: T,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut prepared = prepare_selected_bound_acp_app(host, catalog, selected)?;
    let witness = prepared.activation_witness()?;
    activate_selected_bound_acp_app(prepared, witness, peer, deliver).await
}

/// Bind exactly one supplied peer after preparation. The trusted caller
/// still owns the actual process and its independent authorization.
pub async fn activate_selected_bound_acp_app<T>(
    prepared: PreparedSelectedAcp,
    witness: SelectedAcpActivationWitness,
    peer: T,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (host, owned) = prepared.into_parts(witness)?;
    let (router, owner) = provision(host, peer, deliver, ProvisionMode::Selected(owned)).await?;
    let ProvisionedOwner::Temporary(owner) = owner else {
        return Err(refused());
    };
    Ok((router, owner))
}

/// Activate one prepared disposable selection on one injected in-memory
/// peer. Both ordered Sends may complete naturally; no Stop is exposed.
pub async fn activate_selected_natural_two_slot_bound_acp_app(
    prepared: PreparedSelectedAcp,
    witness: SelectedAcpActivationWitness,
    peer: tokio::io::DuplexStream,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)> {
    let (host, owned) = prepared.into_parts(witness)?;
    let (router, owner) = provision(
        host,
        peer,
        deliver,
        ProvisionMode::SelectedNaturalTwoSlot(owned),
    )
    .await?;
    let ProvisionedOwner::Temporary(owner) = owner else {
        return Err(refused());
    };
    Ok((router, owner))
}

/// Activate one prepared disposable selection on one injected in-memory
/// peer. Only the second ordered Send has a preissued Stop.
pub async fn activate_selected_second_stoppable_bound_acp_app(
    prepared: PreparedSelectedAcp,
    witness: SelectedAcpActivationWitness,
    peer: tokio::io::DuplexStream,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)> {
    let (host, owned) = prepared.into_parts(witness)?;
    let (router, owner) = provision(
        host,
        peer,
        deliver,
        ProvisionMode::SelectedSecondStoppable(owned),
    )
    .await?;
    let ProvisionedOwner::Temporary(owner) = owner else {
        return Err(refused());
    };
    Ok((router, owner))
}

/// Separate trusted opt-in to retire the selected one-turn scope as a
/// provider-free artifact after a verified terminal owner exit. The live
/// routes are identical to the selected temporary mode; neither original
/// project routes nor a second command is enabled.
pub async fn provision_selected_retained_bound_acp_app<T>(
    host: BoundAcpAppHost,
    catalog: SupervisorDisposableCatalog,
    selected: SelectedActiveCatalogThread,
    peer: T,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, SelectedRetainedOwnerTask)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut prepared = prepare_selected_bound_acp_app(host, catalog, selected)?;
    let witness = prepared.activation_witness()?;
    activate_selected_retained_bound_acp_app(prepared, witness, peer, deliver).await
}

/// Bind exactly one supplied peer after preparation. The trusted caller
/// still owns the actual process and its independent authorization.
pub async fn activate_selected_retained_bound_acp_app<T>(
    prepared: PreparedSelectedAcp,
    witness: SelectedAcpActivationWitness,
    peer: T,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, SelectedRetainedOwnerTask)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (host, owned) = prepared.into_parts(witness)?;
    let (router, owner) =
        provision(host, peer, deliver, ProvisionMode::SelectedRetained(owned)).await?;
    let ProvisionedOwner::SelectedRetained(owner) = owner else {
        return Err(refused());
    };
    Ok((router, owner))
}

/// Separate opt-in for a host that wants the pinned original read-only
/// project snapshot. The authorized client may see this owner's disposable
/// workspace path; select this only for that intended audience.
pub async fn provision_bound_acp_app_with_original_projects<T>(
    host: BoundAcpAppHost,
    peer: T,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (router, owner) = provision(host, peer, deliver, ProvisionMode::OriginalProjects).await?;
    let ProvisionedOwner::Temporary(owner) = owner else {
        return Err(refused());
    };
    Ok((router, owner))
}

/// Separately chosen generated scratch retention. The returned opaque
/// artifact requires a clean terminal owner exit and carries no transport.
pub async fn provision_retained_bound_acp_app<T>(
    host: BoundAcpAppHost,
    peer: T,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, RetainedOwnerTask)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (router, owner) = provision(host, peer, deliver, ProvisionMode::Retained).await?;
    let ProvisionedOwner::Retained(owner) = owner else {
        return Err(refused());
    };
    Ok((router, owner))
}

/// Independently chosen two-Send, non-retained private scratch mode.
/// Exactly one injected ACP session; no pinned original or default routes.
pub async fn provision_two_slot_bound_acp_app<T>(
    host: BoundAcpAppHost,
    peer: T,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (router, owner) = provision(host, peer, deliver, ProvisionMode::TwoSlot).await?;
    let ProvisionedOwner::Temporary(owner) = owner else {
        return Err(refused());
    };
    Ok((router, owner))
}

/// Explicit additional opt-in for Stop on the second synthetic scratch
/// Send. Both Sends remain bound to the same already injected in-memory peer.
/// The Stop command is generated here, not supplied or delivered to the client.
/// No ordinary catalog, retained artifact, process, or listener is opened.
pub async fn provision_two_slot_stoppable_bound_acp_app(
    host: BoundAcpAppHost,
    peer: tokio::io::DuplexStream,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)> {
    let (router, owner) = provision(host, peer, deliver, ProvisionMode::TwoSlotStoppable).await?;
    let ProvisionedOwner::Temporary(owner) = owner else {
        return Err(refused());
    };
    Ok((router, owner))
}

/// The sole user input for a generated original-thread launcher. A checked
/// title cannot carry project, workspace, provider, command, or thread IDs.
pub struct EventShellPreviewTitle(String);

impl EventShellPreviewTitle {
    pub fn new(title: &str) -> Stored<Self> {
        if !super::dormant_shell_owner::plain_title(title) {
            return Err(refused());
        }
        Ok(Self(title.to_owned()))
    }
}

/// Only a newly generated Event Shell owner and in-memory ACP V2 peer are
/// accepted. This consumes the event owner before provisioning the native
/// bound router; no ordinary event-shell reader or workspace can be enrolled.
pub async fn provision_generated_event_shell_bound_acp_app(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)> {
    provision_titled_event_shell_bound_acp_app(
        bind,
        peer,
        EventShellPreviewTitle::new("Original Rust thread")?,
        deliver,
    )
    .await
}

pub async fn provision_titled_event_shell_bound_acp_app(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    title: EventShellPreviewTitle,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)> {
    let (host, owned) = generate_event_shell_thread_with_title(bind, title)?;
    let (router, task) = provision(
        host,
        peer,
        deliver,
        ProvisionMode::GeneratedEventShell(Box::new(owned)),
    )
    .await?;
    let ProvisionedOwner::Temporary(task) = task else {
        return Err(refused());
    };
    Ok((router, task))
}

/// A fresh generated original Event Shell thread and one injected in-memory
/// peer with exactly two ordered Send capabilities, never a default route.
#[cfg(unix)]
pub async fn provision_generated_event_shell_two_slot_app(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)> {
    let (host, owned) = generate_event_shell_thread(bind)?;
    let (router, owner) = provision(
        host,
        peer,
        deliver,
        ProvisionMode::GeneratedEventShellTwoSlot(Box::new(owned)),
    )
    .await?;
    let ProvisionedOwner::Temporary(task) = owner else {
        return Err(refused());
    };
    Ok((router, task))
}

/// Explicit in-memory original-thread fixture with one generated second Stop
/// capability. The ordinary generated two-Send supervisor still cannot Stop
/// its second slot; neither variant participates in default startup.
#[cfg(unix)]
pub async fn provision_generated_event_shell_two_slot_stoppable_app(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)> {
    provision_titled_event_shell_two_slot_stoppable_app(
        bind,
        peer,
        EventShellPreviewTitle::new("Original Rust thread")?,
        deliver,
    )
    .await
}

/// Only this dedicated preview accepts a checked title before generating
/// the store and applying the original thread.create receipt.
#[cfg(unix)]
pub async fn provision_titled_event_shell_two_slot_stoppable_app(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    title: EventShellPreviewTitle,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)> {
    let (host, owned) = generate_event_shell_thread_with_title(bind, title)?;
    let (router, owner) = provision(
        host,
        peer,
        deliver,
        ProvisionMode::GeneratedEventShellTwoSlotStoppable(Box::new(owned)),
    )
    .await?;
    let ProvisionedOwner::Temporary(task) = owner else {
        return Err(refused());
    };
    Ok((router, task))
}

/// Opt in to original-format cursor history for two naturally settled turns
/// on a fresh disposable Event Shell owner with an injected in-memory peer.
/// This does not mount original project/detail/bounded routes.
#[cfg(unix)]
pub async fn provision_generated_event_shell_two_slot_history_app(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, OwnerTask)> {
    let (host, owned) = generate_event_shell_thread(bind)?;
    let (router, owner) = provision(
        host,
        peer,
        deliver,
        ProvisionMode::GeneratedEventShellTwoSlotStoppableWithHistory(Box::new(owned)),
    )
    .await?;
    let ProvisionedOwner::Temporary(task) = owner else {
        return Err(refused());
    };
    Ok((router, task))
}

/// One-shot fresh SQLite read-only reopen after the exact in-memory peer
/// and live writer have both ended. The trusted supervisor sends peer_eof
/// only after observing the one correct prompt and a clean transport EOF.
#[cfg(unix)]
pub async fn provision_generated_event_shell_reopen_app(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    peer_eof: tokio::sync::oneshot::Receiver<()>,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
) -> Stored<(Router, EventShellReopenTask)> {
    let (host, owned) = generate_event_shell_thread(bind)?;
    let (router, owner) = provision(
        host,
        peer,
        deliver,
        ProvisionMode::ReopeningEventShell(Box::new(owned), peer_eof),
    )
    .await?;
    let ProvisionedOwner::EventShellReopen(owner) = owner else {
        return Err(refused());
    };
    Ok((router, owner))
}

/// Verified original shell captured before moving the dormant writer. Clones
/// share a one-way startup gate: the signed socket closes it before admitting
/// an eligible Send; the HTTP handler checks it before returning the bytes.
/// This is never a live catalog or authority to read another store.
#[cfg(unix)]
#[derive(Clone)]
pub struct OriginalDispatchStartupShell(Arc<OriginalStartupShellState>);

#[cfg(unix)]
struct OriginalStartupShellState {
    json: Vec<u8>,
    open: std::sync::atomic::AtomicBool,
}

#[cfg(unix)]
impl OriginalDispatchStartupShell {
    pub(super) fn capture(
        owner: &super::dormant_shell_owner::DormantShellOwner,
        thread: &ThreadId,
    ) -> Stored<Self> {
        let view = super::dormant_shell_snapshot::read_dormant_shell(owner)?;
        let projects = view["projects"].as_array().ok_or_else(refused)?;
        let threads = view["threads"].as_array().ok_or_else(refused)?;
        if !matches!(projects.as_slice(), [project]
            if project["id"].as_str() == Some(owner.project_id().as_str()))
            || !matches!(threads.as_slice(), [row]
                if row["id"].as_str() == Some(thread.as_str())
                   && row["projectId"].as_str() == Some(owner.project_id().as_str()))
            || !view["archivedThreads"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            return Err(refused());
        }
        let json = serde_json::to_vec(&view).map_err(|_| refused())?;
        if json.len() > 128 * 1024 {
            return Err(refused());
        }
        Ok(Self(Arc::new(OriginalStartupShellState {
            json,
            open: std::sync::atomic::AtomicBool::new(true),
        })))
    }

    /// The caller still needs to prove the exact active signed session.
    pub fn json_if_open(&self) -> Option<&[u8]> {
        self.0
            .open
            .load(std::sync::atomic::Ordering::Acquire)
            .then_some(self.0.json.as_slice())
    }

    /// Retire for all copies before Send, even if delivery is unconfirmed.
    pub fn close(&self) {
        self.0
            .open
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Immutable exact scope for an already generated one-thread owner. None of
/// these IDs grants authority; a separate supervisor signs/authenticates the
/// client and binds the listener at the pre-agreed address.
#[cfg(unix)]
pub struct OriginalDispatchScope {
    bind: SocketAddr,
    project: ProjectId,
    thread: ThreadId,
    command: CommandId,
    stop_command: Option<CommandId>,
    startup_shell: OriginalDispatchStartupShell,
}

#[cfg(unix)]
impl OriginalDispatchScope {
    pub fn bind(&self) -> SocketAddr {
        self.bind
    }

    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    pub fn thread(&self) -> &ThreadId {
        &self.thread
    }

    pub fn command(&self) -> &CommandId {
        &self.command
    }

    pub fn stop_command(&self) -> Option<&CommandId> {
        self.stop_command.as_ref()
    }

    pub fn startup_shell(&self) -> &OriginalDispatchStartupShell {
        &self.startup_shell
    }
}

/// Activate the client-created ledger transferred by the trusted local
/// supervisor. No second project/thread is seeded, no listener is opened,
/// and only one injected in-process peer may be opened. A new Send ID is
/// independent of the real Create receipt. The returned retirement task is
/// natural-completion only, even when the optional signed Stop is enabled.
#[cfg(unix)]
pub async fn activate_generated_client_thread_dispatch(
    bind: SocketAddr,
    handoff: super::client_thread_create_intake::ClientThreadHandoff,
    peer: tokio::io::DuplexStream,
    peer_eof: tokio::sync::oneshot::Receiver<()>,
    stoppable: bool,
) -> Stored<(BoundAcpOwner, OriginalDispatchScope, EventShellReopenTask)> {
    let PreparedOriginalDispatch {
        owned,
        binding,
        adapter,
        live,
        scope,
        model,
        source,
    } = prepare_authored_original_dispatch(bind, handoff, peer, stoppable, true).await?;
    let source = source.ok_or_else(refused)?;
    let (owner, task) = new_original_dispatch_literal_event_shell_owner(
        owned,
        binding,
        adapter,
        live,
        peer_eof,
        (
            scope.command.clone(),
            model,
            scope.stop_command.clone(),
            source,
        ),
    )?;
    Ok((owner, scope, Box::pin(task)))
}

/// Activate the exact client-authored ledger for one discarded-prefix Stop.
/// Unlike the literal-streaming path, this injected peer never exposes a live
/// replay prefix. Retirement only yields a stopped proof for the original
/// Send and Stop, after witnessed peer EOF and read-only reopening.
#[cfg(unix)]
pub async fn activate_generated_client_thread_stopped_reopen_dispatch(
    bind: SocketAddr,
    handoff: super::client_thread_create_intake::ClientThreadHandoff,
    peer: tokio::io::DuplexStream,
    peer_eof: tokio::sync::oneshot::Receiver<()>,
) -> Stored<(
    BoundAcpOwner,
    OriginalDispatchScope,
    EventShellStoppedReopenTask,
)> {
    let PreparedOriginalDispatch {
        owned,
        binding,
        adapter,
        live,
        scope,
        model,
        source,
    } = prepare_authored_original_dispatch(bind, handoff, peer, true, false).await?;
    if source.is_some() {
        return Err(refused());
    }
    let stop = scope.stop_command.clone().ok_or_else(refused)?;
    let (owner, task) = new_original_dispatch_stopped_event_shell_owner(
        owned,
        binding,
        adapter,
        live,
        peer_eof,
        (scope.command.clone(), stop, model),
    )?;
    Ok((owner, scope, Box::pin(task)))
}

#[cfg(unix)]
async fn prepare_authored_original_dispatch(
    bind: SocketAddr,
    handoff: super::client_thread_create_intake::ClientThreadHandoff,
    peer: tokio::io::DuplexStream,
    stoppable: bool,
    literal: bool,
) -> Stored<PreparedOriginalDispatch> {
    let super::client_thread_create_intake::ClientThreadHandoff {
        owned,
        create_sequence,
        create_command,
        model,
        startup_shell,
    } = handoff;
    if !bind.ip().is_loopback() || bind.port() == 0 {
        return Err(refused());
    }
    verify_client_create_activation(&owned, &startup_shell, &create_command, create_sequence)?;
    let host = BoundAcpAppHost {
        bind,
        instance: owned.instance().clone(),
        model: model.to_owned(),
    };
    let model = bound_model(&host);
    let session = ProviderSessionId::new(uuid::Uuid::new_v4().to_string());
    let (adapter, live, idle, source) =
        open_bound_peer_inner(&host, &owned, &session, &model, peer, literal).await?;
    let scope = OriginalDispatchScope {
        bind,
        project: owned.project().clone(),
        thread: owned.thread().clone(),
        command: CommandId::new(uuid::Uuid::new_v4().to_string()),
        stop_command: stoppable.then(|| CommandId::new(uuid::Uuid::new_v4().to_string())),
        startup_shell,
    };
    if scope.command == create_command
        || scope.stop_command.as_ref() == Some(&create_command)
        || scope.stop_command.as_ref() == Some(&scope.command)
    {
        return Err(refused());
    }
    let binding = BoundAcpStart::capture(
        &scope.project,
        &scope.thread,
        &session,
        &host.instance,
        owned.cwd(),
        live.provider_session(),
        &idle,
    )?;
    Ok(PreparedOriginalDispatch {
        source,
        owned,
        binding,
        adapter,
        live,
        scope,
        model,
    })
}

#[cfg(unix)]
fn verify_client_create_activation(
    owned: &BoundAcpOwnedStore,
    shell: &OriginalDispatchStartupShell,
    command: &CommandId,
    sequence: u64,
) -> Stored<()> {
    use crate::services::orchestration::events::EventStore;

    if !(1..=9_007_199_254_740_991).contains(&sequence) {
        return Err(refused());
    }
    let sequence_i64 = i64::try_from(sequence).map_err(|_| refused())?;
    let view: serde_json::Value =
        serde_json::from_slice(shell.json_if_open().ok_or_else(refused)?).map_err(|_| refused())?;
    let project = owned.project().as_str();
    let thread = owned.thread().as_str();
    if view["snapshotSequence"].as_u64() != Some(sequence)
        || view["projects"][0]["workspaceRoot"].as_str() != owned.cwd().to_str()
        || view["projects"][0]["id"].as_str() != Some(project)
        || view["threads"][0]["id"].as_str() != Some(thread)
        || view["threads"][0]["projectId"].as_str() != Some(project)
        || EventStore::new(owned.store()).latest_application_sequence()? != sequence_i64
    {
        return Err(refused());
    }

    let exact: bool = owned.store().connection().query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_command_receipts r
            JOIN orchestration_events e ON e.sequence=r.result_sequence
            JOIN orchestration_v2_projection_threads t ON t.thread_id=e.stream_id
            WHERE r.command_id=?1 AND r.result_sequence=?2
              AND r.aggregate_kind='thread' AND r.aggregate_id=?3
              AND r.command_type='thread.create' AND r.status='accepted' AND r.error IS NULL
              AND e.aggregate_kind='thread' AND e.stream_id=?3 AND e.stream_version=0
              AND e.event_type='thread.created' AND e.application_event_version=2
              AND e.command_id=?1 AND e.correlation_id=?1 AND e.causation_event_id IS NULL
              AND r.accepted_at=e.occurred_at
              AND t.project_id=?4 AND t.provider_instance_id=?5
              AND t.created_at=e.occurred_at AND t.updated_at=e.occurred_at
              AND t.active_provider_thread_id IS NULL AND t.archived_at IS NULL AND t.deleted_at IS NULL
              AND t.payload_json=e.payload_json
         )",
        rusqlite::params![command.as_str(), sequence_i64, thread, project, owned.instance().as_str()],
        |row| row.get(0),
    )?;
    if !exact {
        return Err(refused());
    }
    Ok(())
}

/// Provision the single original Dispatch owner before any HTTP or socket
/// route exists. Only an injected in-process ACP peer is accepted. As with
/// the existing generated reopen owner, the trusted caller reports peer EOF,
/// releases every mailbox handle, and drives the returned local task once.
/// No listener, authentication token, provider process, or route is created.
#[cfg(unix)]
pub async fn provision_generated_original_dispatch(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    peer_eof: tokio::sync::oneshot::Receiver<()>,
) -> Stored<(BoundAcpOwner, OriginalDispatchScope, EventShellReopenTask)> {
    provision_generated_original_dispatch_inner(bind, peer, peer_eof, false).await
}

/// Separate generated, exact one-Stop opt-in. A stopped result is not a
/// completed reopen artifact, and a fresh site or production scope is not
/// implied by the returned capability.
#[cfg(unix)]
pub async fn provision_generated_original_stoppable_dispatch(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    peer_eof: tokio::sync::oneshot::Receiver<()>,
) -> Stored<(BoundAcpOwner, OriginalDispatchScope, EventShellReopenTask)> {
    provision_generated_original_dispatch_inner(bind, peer, peer_eof, true).await
}

/// Explicitly select interruption-only read-only reopen for the exact
/// generated original Send and bare Stop. The returned owner and scope can
/// use the existing signed original RPC lane. Only the task can produce the
/// stopped proof, after exact interrupted settlement and trusted peer EOF.
/// This creates neither a listener nor a reusable transcript or provider.
#[cfg(unix)]
pub async fn provision_generated_original_stopped_reopen_dispatch(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    peer_eof: tokio::sync::oneshot::Receiver<()>,
) -> Stored<(
    BoundAcpOwner,
    OriginalDispatchScope,
    EventShellStoppedReopenTask,
)> {
    let PreparedOriginalDispatch {
        owned,
        binding,
        adapter,
        live,
        scope,
        model,
        source: _,
    } = prepare_original_dispatch(bind, peer, true, false).await?;
    let stop = scope.stop_command.clone().ok_or_else(refused)?;
    let (owner, task) = new_original_dispatch_stopped_event_shell_owner(
        owned,
        binding,
        adapter,
        live,
        peer_eof,
        (scope.command.clone(), stop, model),
    )?;
    Ok((owner, scope, Box::pin(task)))
}

/// Exact generated literal-streaming lane. The external caller cannot supply
/// a reader, provider process or ledger path.
#[cfg(unix)]
pub async fn provision_generated_original_literal_dispatch(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    peer_eof: tokio::sync::oneshot::Receiver<()>,
    stoppable: bool,
) -> Stored<(BoundAcpOwner, OriginalDispatchScope, EventShellReopenTask)> {
    let PreparedOriginalDispatch {
        owned,
        binding,
        adapter,
        live,
        scope,
        model,
        source,
    } = prepare_original_dispatch(bind, peer, stoppable, true).await?;
    let source = source.ok_or_else(refused)?;
    let (owner, task) = new_original_dispatch_literal_event_shell_owner(
        owned,
        binding,
        adapter,
        live,
        peer_eof,
        (
            scope.command.clone(),
            model,
            scope.stop_command.clone(),
            source,
        ),
    )?;
    Ok((owner, scope, Box::pin(task)))
}

#[cfg(unix)]
async fn provision_generated_original_dispatch_inner(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    peer_eof: tokio::sync::oneshot::Receiver<()>,
    stoppable: bool,
) -> Stored<(BoundAcpOwner, OriginalDispatchScope, EventShellReopenTask)> {
    let PreparedOriginalDispatch {
        owned,
        binding,
        adapter,
        live,
        scope,
        model,
        source: _,
    } = prepare_original_dispatch(bind, peer, stoppable, false).await?;
    let (owner, task): (BoundAcpOwner, EventShellReopenTask) =
        if let Some(stop) = scope.stop_command.clone() {
            let (owner, task) = new_original_dispatch_stoppable_event_shell_owner(
                owned,
                binding,
                adapter,
                live,
                peer_eof,
                (scope.command.clone(), stop, model),
            )?;
            (owner, Box::pin(task))
        } else {
            let (owner, task) = new_original_dispatch_event_shell_owner(
                owned,
                binding,
                adapter,
                live,
                peer_eof,
                (scope.command.clone(), model),
            )?;
            (owner, Box::pin(task))
        };
    Ok((owner, scope, task))
}

#[cfg(unix)]
struct PreparedOriginalDispatch {
    source: Option<BoundLiteralSource>,
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    scope: OriginalDispatchScope,
    model: ModelSelection,
}

#[cfg(unix)]
async fn prepare_original_dispatch(
    bind: SocketAddr,
    peer: tokio::io::DuplexStream,
    stoppable: bool,
    literal: bool,
) -> Stored<PreparedOriginalDispatch> {
    // Capture the verified dormant shell before the handoff; no additional
    // readable database handle outlives that exclusive owner.
    let (host, owned, startup_shell) = generate_event_shell_thread_observed(
        bind,
        EventShellPreviewTitle::new("Original Rust thread")?,
        OriginalDispatchStartupShell::capture,
    )?;
    let model = bound_model(&host);
    let session = ProviderSessionId::new(uuid::Uuid::new_v4().to_string());
    let (adapter, live, idle, source) =
        open_bound_peer_inner(&host, &owned, &session, &model, peer, literal).await?;
    let scope = OriginalDispatchScope {
        bind: host.bind,
        project: owned.project().clone(),
        thread: owned.thread().clone(),
        command: CommandId::new(uuid::Uuid::new_v4().to_string()),
        stop_command: stoppable.then(|| CommandId::new(uuid::Uuid::new_v4().to_string())),
        startup_shell,
    };
    let binding = BoundAcpStart::capture(
        &scope.project,
        &scope.thread,
        &session,
        &host.instance,
        owned.cwd(),
        live.provider_session(),
        &idle,
    )?;
    Ok(PreparedOriginalDispatch {
        source,
        owned,
        binding,
        adapter,
        live,
        scope,
        model,
    })
}

fn generate_event_shell_thread(bind: SocketAddr) -> Stored<(BoundAcpAppHost, BoundAcpOwnedStore)> {
    generate_event_shell_thread_with_title(
        bind,
        EventShellPreviewTitle::new("Original Rust thread")?,
    )
}

fn generate_event_shell_thread_with_title(
    bind: SocketAddr,
    title: EventShellPreviewTitle,
) -> Stored<(BoundAcpAppHost, BoundAcpOwnedStore)> {
    let (host, owned, ()) = generate_event_shell_thread_observed(bind, title, |_, _| Ok(()))?;
    Ok((host, owned))
}

fn generate_event_shell_thread_observed<T>(
    bind: SocketAddr,
    title: EventShellPreviewTitle,
    observe: impl FnOnce(&super::dormant_shell_owner::DormantShellOwner, &ThreadId) -> Stored<T>,
) -> Stored<(BoundAcpAppHost, BoundAcpOwnedStore, T)> {
    use super::{command::ServerCommand, dormant_shell_owner::DormantShellOwner};

    if !bind.ip().is_loopback() || bind.port() == 0 {
        return Err(refused());
    }
    let owner = DormantShellOwner::new()?;
    let project = owner.project_id().clone();
    let host = BoundAcpAppHost {
        bind,
        instance: owner.provider_instance().clone(),
        model: owner.model().to_owned(),
    };
    let thread = ThreadId::new(uuid::Uuid::new_v4().to_string());
    let command = ServerCommand::decode_client(&json!({
        "type": "thread.create",
        "commandId": uuid::Uuid::new_v4().to_string(),
        "threadId": thread.as_str(),
        "projectId": project.as_str(),
        "title": title.0,
        "createdBy": "user",
        "creationSource": "web",
        "modelSelection": {"instanceId": host.instance.as_str(), "model": &host.model},
        "runtimeMode": "approval-required",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null
    }))
    .map_err(|_| refused())?;
    owner.dispatch_thread_create(&command)?;
    let observed = observe(&owner, &thread)?;
    let seed = owner.into_bound_seed(&thread)?;
    if seed.model() != host.model {
        return Err(refused());
    }
    let owned = BoundAcpOwnedStore::from_event_shell_seed(seed)?;
    if owned.project() != &project
        || owned.thread() != &thread
        || owned.instance() != &host.instance
    {
        return Err(refused());
    }
    Ok((host, owned, observed))
}

async fn provision<T>(
    host: BoundAcpAppHost,
    peer: T,
    deliver: impl FnOnce(BoundAcpAppAccess) -> Stored<()>,
    mode: ProvisionMode,
) -> Stored<(Router, ProvisionedOwner)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    if !host.bind.ip().is_loopback() || host.bind.port() == 0 {
        return Err(refused());
    }
    let preference = BoundAcpModelPreference::Exact(&host.model);
    authorize_first_model(preference, Some(&host.model), true).map_err(|_| refused())?;

    let mut token_bytes = [0u8; 32];
    getrandom::fill(&mut token_bytes).map_err(|_| refused())?;
    let token = hex::encode(token_bytes);
    let mut authorization =
        HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| refused())?;
    authorization.set_sensitive(true);
    let command = CommandId::new(uuid::Uuid::new_v4().to_string());
    let stop_command = CommandId::new(uuid::Uuid::new_v4().to_string());
    let (generated_two_slots, generated_second_stop) = match &mode {
        #[cfg(unix)]
        ProvisionMode::GeneratedEventShellTwoSlot(_) => (true, false),
        #[cfg(unix)]
        ProvisionMode::GeneratedEventShellTwoSlotStoppable(_)
        | ProvisionMode::GeneratedEventShellTwoSlotStoppableWithHistory(_) => (true, true),
        _ => (false, false),
    };
    let selected_natural_two_slot = matches!(mode, ProvisionMode::SelectedNaturalTwoSlot(_));
    let selected_second_stoppable = matches!(mode, ProvisionMode::SelectedSecondStoppable(_));
    let second_command = (generated_two_slots
        || selected_natural_two_slot
        || selected_second_stoppable
        || matches!(
            mode,
            ProvisionMode::TwoSlot | ProvisionMode::TwoSlotStoppable
        ))
    .then(|| CommandId::new(uuid::Uuid::new_v4().to_string()));
    let second_stop_command = (generated_second_stop
        || selected_second_stoppable
        || matches!(mode, ProvisionMode::TwoSlotStoppable))
    .then(|| CommandId::new(uuid::Uuid::new_v4().to_string()));
    if second_command
        .as_ref()
        .is_some_and(|second| second == &command || second == &stop_command)
        || second_stop_command.as_ref().is_some_and(|stop| {
            stop == &command || stop == &stop_command || Some(stop) == second_command.as_ref()
        })
    {
        return Err(refused());
    }
    #[cfg(unix)]
    let generated_two_turn_history = matches!(
        mode,
        ProvisionMode::GeneratedEventShellTwoSlotStoppableWithHistory(_)
    );
    let retain = matches!(mode, ProvisionMode::Retained);
    let selected_retain = matches!(mode, ProvisionMode::SelectedRetained(_));
    let original_projects = matches!(
        mode,
        ProvisionMode::OriginalProjects | ProvisionMode::Retained
    );
    let session = ProviderSessionId::new(uuid::Uuid::new_v4().to_string());
    let origin = format!("http://{}", host.bind);

    #[cfg(unix)]
    let mut event_shell_eof = None;
    let mut owned = match mode {
        ProvisionMode::Selected(owned)
        | ProvisionMode::SelectedNaturalTwoSlot(owned)
        | ProvisionMode::SelectedSecondStoppable(owned)
        | ProvisionMode::SelectedRetained(owned)
        | ProvisionMode::GeneratedEventShell(owned) => *owned,
        #[cfg(unix)]
        ProvisionMode::GeneratedEventShellTwoSlot(owned)
        | ProvisionMode::GeneratedEventShellTwoSlotStoppable(owned)
        | ProvisionMode::GeneratedEventShellTwoSlotStoppableWithHistory(owned) => *owned,
        #[cfg(unix)]
        ProvisionMode::ReopeningEventShell(owned, eof) => {
            event_shell_eof = Some(eof);
            *owned
        }
        _ => BoundAcpOwnedStore::new(host.instance.clone(), Timestamp::now())?,
    };
    if retain {
        owned.begin_retention()?;
    }
    let catalog = owned.catalog()?;
    // No HTTP request can select or populate this immutable snapshot. Capture
    // it from the exact owned store, before moving the DB into the actor.
    let original_snapshot = original_projects
        .then(|| read_bound_acp_original_projects(&owned))
        .transpose()?;
    let project = owned.project().clone();
    let thread = owned.thread().clone();
    let model = bound_model(&host);
    let (adapter, live, idle) = open_bound_peer(&host, &owned, &session, &model, peer).await?;

    if original_projects
        || (second_command.is_some()
            && !generated_two_slots
            && !selected_natural_two_slot
            && !selected_second_stoppable)
    {
        let verified = authorize_first_model(preference, live.confirmed_startup_model(), true)
            .map_err(|_| refused())?;
        if second_command.is_some() {
            owned.seal_two_slot_model(verified)?;
        } else {
            owned.seal_original_model(verified)?;
        }
    }
    let binding = BoundAcpStart::capture(
        &project,
        &thread,
        &session,
        &host.instance,
        owned.cwd(),
        live.provider_session(),
        &idle,
    )?;
    let config = BoundAcpHttpConfig {
        bind: host.bind,
        origin: origin.clone(),
        token,
        command: command.clone(),
        stop_command,
        intake: BoundAcpHttpIntake::new(thread.clone(), model),
    };
    if let Some(enrollment) = owned.selected_enrollment_mut() {
        enrollment.confirm_live(&binding, live.as_ref())?;
    }
    #[cfg(unix)]
    if let Some(eof) = event_shell_eof {
        let (owner, task) = super::bound_acp_actor::new_event_shell_reopen_owner(
            owned, binding, adapter, live, eof,
        )?;
        let router = bound_acp_http_router_with_catalog(owner, config, catalog, None)?;
        deliver(BoundAcpAppAccess {
            origin,
            project,
            thread,
            command,
            second_command,
            authorization,
        })
        .map_err(|_| refused())?;
        return Ok((router, ProvisionedOwner::EventShellReopen(Box::pin(task))));
    }
    let (router, actor) = if selected_natural_two_slot {
        let second = second_command.as_ref().ok_or_else(refused)?;
        let (owner, task) = new_selected_natural_two_slot_owner(
            owned,
            binding,
            adapter,
            live,
            command.clone(),
            second.clone(),
        )?;
        let router = bound_acp_selected_natural_two_slot_router(
            owner,
            BoundAcpTwoSlotHttpConfig {
                first: config,
                second_command: second.clone(),
            },
            catalog,
        )?;
        (router, ProvisionedOwner::Temporary(Box::pin(task)))
    } else if selected_second_stoppable {
        let second = second_command.as_ref().ok_or_else(refused)?;
        let second_stop = second_stop_command.ok_or_else(refused)?;
        let (owner, task) = new_selected_second_stoppable_two_slot_owner(
            owned,
            binding,
            adapter,
            live,
            command.clone(),
            second.clone(),
            second_stop.clone(),
        )?;
        let router = bound_acp_selected_second_stoppable_two_slot_router(
            owner,
            BoundAcpTwoSlotStoppableHttpConfig {
                two_slot: BoundAcpTwoSlotHttpConfig {
                    first: config,
                    second_command: second.clone(),
                },
                second_stop_command: second_stop,
            },
            catalog,
        )?;
        (router, ProvisionedOwner::Temporary(Box::pin(task)))
    } else if let Some(second_stop) = second_stop_command {
        let second = second_command.as_ref().ok_or_else(refused)?;
        let (owner, task): (_, OwnerTask) = if generated_second_stop {
            #[cfg(unix)]
            {
                let (owner, task) =
                    super::bound_acp_actor::new_generated_event_shell_two_slot_owner(
                        owned,
                        binding,
                        adapter,
                        live,
                        command.clone(),
                        second.clone(),
                        Some(second_stop.clone()),
                    )?;
                (owner, Box::pin(task))
            }
            #[cfg(not(unix))]
            return Err(refused());
        } else {
            let (owner, task) = new_two_slot_stoppable_bound_acp_owner(
                owned,
                binding,
                adapter,
                live,
                command.clone(),
                second.clone(),
                second_stop.clone(),
            )?;
            (owner, Box::pin(task))
        };
        let http = BoundAcpTwoSlotStoppableHttpConfig {
            two_slot: BoundAcpTwoSlotHttpConfig {
                first: config,
                second_command: second.clone(),
            },
            second_stop_command: second_stop,
        };
        let build = bound_acp_two_slot_stoppable_http_router_with_catalog;
        #[cfg(unix)]
        let build = if generated_two_turn_history {
            bound_acp_generated_two_turn_history_router
        } else {
            build
        };
        let router = build(owner, http, catalog)?;
        (router, ProvisionedOwner::Temporary(task))
    } else if let Some(second) = &second_command {
        let (owner, task): (_, OwnerTask) = if generated_two_slots {
            #[cfg(unix)]
            {
                let (owner, task) =
                    super::bound_acp_actor::new_generated_event_shell_two_slot_owner(
                        owned,
                        binding,
                        adapter,
                        live,
                        command.clone(),
                        second.clone(),
                        None,
                    )?;
                (owner, Box::pin(task))
            }
            #[cfg(not(unix))]
            return Err(refused());
        } else {
            let (owner, task) = new_two_slot_bound_acp_owner(
                owned,
                binding,
                adapter,
                live,
                command.clone(),
                second.clone(),
            )?;
            (owner, Box::pin(task))
        };
        let router = bound_acp_two_slot_http_router_with_catalog(
            owner,
            BoundAcpTwoSlotHttpConfig {
                first: config,
                second_command: second.clone(),
            },
            catalog,
        )?;
        (router, ProvisionedOwner::Temporary(task))
    } else if retain {
        let (owner, task) = new_retained_bound_acp_owner(owned, binding, adapter, live)?;
        let router = bound_acp_http_router_with_catalog(owner, config, catalog, original_snapshot)?;
        (router, ProvisionedOwner::Retained(Box::pin(task)))
    } else if selected_retain {
        let (owner, task) = new_selected_retained_bound_acp_owner(owned, binding, adapter, live)?;
        let router = bound_acp_http_router_with_catalog(owner, config, catalog, None)?;
        (router, ProvisionedOwner::SelectedRetained(Box::pin(task)))
    } else {
        let (owner, task) = new_bound_acp_owner(owned, binding, adapter, live)?;
        let router = bound_acp_http_router_with_catalog(owner, config, catalog, original_snapshot)?;
        (router, ProvisionedOwner::Temporary(Box::pin(task)))
    };
    deliver(BoundAcpAppAccess {
        origin,
        project,
        thread,
        command,
        second_command,
        authorization,
    })
    .map_err(|_| refused())?;
    Ok((router, actor))
}

fn bound_model(host: &BoundAcpAppHost) -> ModelSelection {
    Map::from_iter([
        ("instanceId".to_owned(), json!(host.instance.as_str())),
        ("model".to_owned(), json!(host.model.as_str())),
    ])
}

// Shared single-peer startup, separate from any listener, HTTP config or
// owner task. No launch factory can reconnect or access a real provider.
async fn open_bound_peer<T>(
    host: &BoundAcpAppHost,
    owned: &BoundAcpOwnedStore,
    session: &ProviderSessionId,
    model: &ModelSelection,
    peer: T,
) -> Stored<(
    AcpProviderAdapter,
    Arc<dyn ProviderSession>,
    serde_json::Value,
)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (adapter, live, idle, _) =
        open_bound_peer_inner(host, owned, session, model, peer, false).await?;
    Ok((adapter, live, idle))
}

async fn open_bound_peer_inner<T>(
    host: &BoundAcpAppHost,
    owned: &BoundAcpOwnedStore,
    session: &ProviderSessionId,
    model: &ModelSelection,
    peer: T,
    literal: bool,
) -> Stored<(
    AcpProviderAdapter,
    Arc<dyn ProviderSession>,
    serde_json::Value,
    Option<BoundLiteralSource>,
)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let preference = BoundAcpModelPreference::Exact(&host.model);
    authorize_first_model(preference, Some(&host.model), true).map_err(|_| refused())?;
    let wire = Mutex::new(Some(peer));
    let adapter = AcpProviderAdapter::with_bound_transport(
        host.instance.clone(),
        &host.model,
        ProtocolGeneration::V2,
        owned.cwd(),
        move || {
            let unavailable =
                || AdapterError::new("AcpScratchWire", "ACP scratch wire unavailable.");
            wire.lock()
                .map_err(|_| unavailable())?
                .take()
                .ok_or_else(unavailable)
        },
    )
    .map_err(|_| refused())?;

    let (adapter, source) = if literal {
        let (adapter, source) = adapter
            .with_generated_literal_revisions()
            .map_err(|_| refused())?;
        (adapter, Some(source))
    } else {
        (adapter, None)
    };
    let (live, idle) = tokio::time::timeout(STARTUP_LIMIT, async {
        let live = adapter
            .open_session(OpenSessionInput {
                thread_id: owned.thread().clone(),
                provider_session_id: session.clone(),
                model_selection: model.clone(),
                runtime_policy: Map::new(),
                rest: Map::new(),
            })
            .await
            .map_err(|_| refused())?;
        authorize_first_model(preference, live.confirmed_startup_model(), true)
            .map_err(|_| refused())?;
        let idle = live
            .ensure_thread(EnsureThreadInput {
                thread_id: owned.thread().clone(),
                model_selection: model.clone(),
                runtime_policy: Map::new(),
                rest: Map::new(),
            })
            .await
            .map_err(|_| refused())?;
        Ok::<_, StoreError>((live, idle))
    })
    .await
    .map_err(|_| refused())??;
    Ok((adapter, live, idle, source))
}

fn refused() -> StoreError {
    StoreError("ACP scratch application provisioning refused".into())
}

#[cfg(all(test, unix))]
mod original_provision_tests {
    use super::*;

    use crate::acp_transport::{AcpTransport, Frame};
    use serde_json::json;
    use tokio::{
        io::{BufReader, duplex, split},
        sync::oneshot,
        time::timeout,
    };

    fn client_created_ledger() -> (
        super::super::client_thread_create_intake::ClientThreadHandoff,
        u64,
    ) {
        use super::super::{
            client_thread_create::PendingClientThreadCreate, command::ServerCommand,
        };
        let mut pending = PendingClientThreadCreate::new().unwrap();
        let command = ServerCommand::decode_client(&json!({
            "type":"thread.create","projectId":pending.project(),"threadId":pending.thread(),
            "commandId":pending.create_command(),"title":"Client created","createdBy":"user",
            "creationSource":"web","runtimeMode":"approval-required","interactionMode":"default",
            "branch":null,"worktreePath":null,
            "modelSelection":{"instanceId":pending.instance(),"model":pending.model()},
        }))
        .unwrap();
        let sequence = pending.admit(&command).unwrap();
        (pending.handoff().unwrap(), sequence)
    }

    #[tokio::test]
    async fn client_created_activation_rejects_changed_receipt_before_peer_start() {
        let (handoff, _) = client_created_ledger();
        handoff
            .owned
            .store()
            .connection()
            .execute(
                "UPDATE orchestration_command_receipts SET status='rejected' WHERE command_id=?1",
                [handoff.create_command.as_str()],
            )
            .unwrap();
        let (wire, other) = duplex(4096);
        let (_eof, closed) = oneshot::channel();
        let bind = "127.0.0.1:12345".parse().unwrap();
        assert!(
            activate_generated_client_thread_dispatch(bind, handoff, wire, closed, false)
                .await
                .is_err()
        );
        let (read, write) = split(other);
        let mut peer = AcpTransport::new(BufReader::new(read), write);
        assert!(peer.read_frame().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn client_created_activation_opens_peer_on_exact_existing_ledger() {
        timeout(Duration::from_secs(5), async {
            let (handoff, sequence) = client_created_ledger();
            let project = handoff.owned.project().clone();
            let thread = handoff.owned.thread().clone();
            let create = handoff.create_command.clone();
            let workspace = handoff.owned.cwd().to_str().unwrap().to_owned();
            let (wire, other) = duplex(4096);
            let (eof, closed) = oneshot::channel();
            let expected_workspace = workspace.clone();
            let fixture = tokio::spawn(async move {
                let (read, write) = split(other);
                let mut peer = AcpTransport::new(BufReader::new(read), write);
                for (expected, response) in [
                    (
                        "initialize",
                        json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"}}),
                    ),
                    (
                        "session/new",
                        json!({"sessionId":"same-ledger-fixture","configOptions":[{
                            "configId":"model","name":"Fixture","category":"model","type":"select",
                            "currentValue":"inert-dormant-model",
                            "options":[{"value":"inert-dormant-model","name":"Fixture"}]
                        }]}),
                    ),
                ] {
                    let Some(Frame::Request {
                        id,
                        method,
                        params: Some(params),
                    }) = peer.read_frame().await.unwrap()
                    else {
                        panic!("missing ACP startup frame")
                    };
                    assert_eq!(method, expected);
                    if method == "session/new" {
                        assert_eq!(params["cwd"], expected_workspace);
                        assert_eq!(params["mcpServers"], json!([]));
                    }
                    peer.write_frame(&Frame::Success {
                        id,
                        result: response,
                    })
                    .await
                    .unwrap();
                }
                assert!(peer.read_frame().await.unwrap().is_none());
                let _ = eof.send(());
            });
            let bind = "127.0.0.1:12345".parse().unwrap();
            let (owner, scope, task) =
                activate_generated_client_thread_dispatch(bind, handoff, wire, closed, true)
                    .await
                    .unwrap();
            assert_eq!(scope.project(), &project);
            assert_eq!(scope.thread(), &thread);
            assert_eq!(owner.thread(), &thread);
            assert_ne!(scope.command(), &create);
            assert_ne!(scope.stop_command(), Some(&create));
            let view: serde_json::Value =
                serde_json::from_slice(scope.startup_shell().json_if_open().unwrap()).unwrap();
            assert_eq!(view["snapshotSequence"], sequence);
            assert_eq!(view["projects"][0]["workspaceRoot"], workspace);
            assert_eq!(view["threads"][0]["title"], "Client created");
            drop(owner);
            // Nothing dispatched Send, so no completed retirement is minted.
            assert!(task.await.is_err());
            fixture.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn original_provision_admits_only_a_private_loopback_and_one_injected_peer() {
        for nonlocal in ["192.0.2.1:12345", "127.0.0.1:0"] {
            let (wire, _untouched) = duplex(4096);
            let (_eof, closed) = oneshot::channel();
            assert!(
                provision_generated_original_dispatch(nonlocal.parse().unwrap(), wire, closed)
                    .await
                    .is_err()
            );
        }
        timeout(Duration::from_secs(5), async {
            let (wire, other) = duplex(4096);
            let (eof, closed) = oneshot::channel();
            let fixture = tokio::spawn(async move {
                let (read, write) = split(other);
                let mut peer = AcpTransport::new(BufReader::new(read), write);
                for (expected, response) in [
                    (
                        "initialize",
                        json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"}}),
                    ),
                    (
                        "session/new",
                        json!({"sessionId":"signed-original-fixture","configOptions":[{
                            "configId":"model","name":"Fixture","category":"model","type":"select",
                            "currentValue":"inert-dormant-model",
                            "options":[{"value":"inert-dormant-model","name":"Fixture"}]
                        }]}),
                    ),
                ] {
                    let Some(Frame::Request {
                        id,
                        method,
                        params: Some(params),
                    }) = peer.read_frame().await.unwrap()
                    else {
                        panic!("expected exactly one synthetic startup frame");
                    };
                    assert_eq!(method, expected);
                    if method == "session/new" {
                        assert_eq!(params["mcpServers"], json!([]));
                    }
                    peer.write_frame(&Frame::Success {
                        id,
                        result: response,
                    })
                    .await
                    .unwrap();
                }
                // Provisioning itself cannot dispatch a prompt or start
                // another peer. No signed lane or listener was opened.
                assert!(peer.read_frame().await.unwrap().is_none());
                let _ = eof.send(());
            });
            let bind = "127.0.0.1:12345".parse().unwrap();
            let (owner, scope, task) = provision_generated_original_dispatch(bind, wire, closed)
                .await
                .unwrap();
            assert_eq!(scope.bind(), bind);
            assert_eq!(scope.thread(), owner.thread());
            assert_ne!(scope.thread().as_str(), scope.project().as_str());
            assert_ne!(scope.thread().as_str(), scope.command().as_str());
            let initial = scope.startup_shell();
            let view: serde_json::Value =
                serde_json::from_slice(initial.json_if_open().unwrap()).unwrap();
            assert_eq!(view["schemaVersion"], 2);
            assert_eq!(view["snapshotSequence"], 2);
            let [project] = view["projects"].as_array().unwrap().as_slice() else {
                panic!("one authored project");
            };
            let [thread] = view["threads"].as_array().unwrap().as_slice() else {
                panic!("one authored thread");
            };
            assert_eq!(project["id"], scope.project().as_str());
            assert_eq!(thread["id"], scope.thread().as_str());
            assert_eq!(thread["projectId"], scope.project().as_str());
            assert_eq!(thread["title"], "Original Rust thread");
            assert!(
                view["projectIdentities"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
            );
            assert_eq!(view["archivedThreads"], json!([]));

            let shared = initial.clone();
            shared.close();
            assert!(initial.json_if_open().is_none());
            assert!(shared.json_if_open().is_none());
            drop(owner);
            assert!(
                task.await.is_err(),
                "no Send occurred, so there is no retained reply"
            );
            fixture.await.unwrap();
        })
        .await
        .expect("bounded synthetic supervisor cleanup");
    }
}
