//! An inert readiness gate for a disposable local ACP peer.
//!
//! No host probe, executable path, arguments, environment, process, credential
//! or network request is assembled here. There is no production proof source:
//! the current host cannot obtain a plan. The statuses are not an OS sandbox.

use std::fmt;

/// The sandbox's fixed internal cwd, never a path from a user's project.
pub const GENERATED_ACP_WORKDIR: &str = "/work";

/// Expected SHA-256 identities for the immutable agent artifact and its
/// runtime/dependency closure. Knowing a digest does not prove immutability.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct ArtifactDigests {
    pub provider: [u8; 32],
    pub runtime: [u8; 32],
}

/// Opaque generated identities, not filesystem paths or credentials.
/// A workdir instance must belong to the named isolated project instance.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct GeneratedWorkspace {
    pub project_instance: [u8; 16],
    pub workdir_instance: [u8; 16],
}

/// Limits are for the whole disposable run/tree, not per request or child.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResourceCeilings {
    pub wall_ms: u32,
    pub cpu_ms: u32,
    pub processes: u16,
    pub open_files: u16,
    pub memory_bytes: u64,
    pub writable_bytes: u64,
    pub output_bytes: u64,
}

impl ResourceCeilings {
    const MAX: Self = Self {
        wall_ms: 45_000,
        cpu_ms: 20_000,
        processes: 16,
        open_files: 128,
        memory_bytes: 512 * 1024 * 1024,
        writable_bytes: 64 * 1024 * 1024,
        output_bytes: 2 * 1024 * 1024,
    };

    const fn fits(self, requested: Self) -> bool {
        self.wall_ms > 0
            && self.wall_ms <= requested.wall_ms
            && self.cpu_ms > 0
            && self.cpu_ms <= requested.cpu_ms
            && self.processes > 0
            && self.processes <= requested.processes
            && self.open_files > 0
            && self.open_files <= requested.open_files
            && self.memory_bytes > 0
            && self.memory_bytes <= requested.memory_bytes
            && self.writable_bytes > 0
            && self.writable_bytes <= requested.writable_bytes
            && self.output_bytes > 0
            && self.output_bytes <= requested.output_bytes
    }
}

/// A caller can express which isolated assets it wants, not attest that a
/// host has provided those assets or satisfied any policy gate. This is not a
/// request wire type and has no serializer/deserializer.
pub struct DisposableLaunchRequirements {
    artifacts: ArtifactDigests,
    workspace: GeneratedWorkspace,
    limits: ResourceCeilings,
}

impl DisposableLaunchRequirements {
    /// Opaque requested workspace identity, not a host path or proof.
    pub const fn workspace(&self) -> GeneratedWorkspace {
        self.workspace
    }

    pub fn new(
        artifacts: ArtifactDigests,
        workspace: GeneratedWorkspace,
        limits: ResourceCeilings,
    ) -> Result<Self, RequirementsError> {
        if artifacts.provider == [0; 32] || artifacts.runtime == [0; 32] {
            return Err(RequirementsError::MissingArtifactIdentity);
        }
        if workspace.project_instance == [0; 16]
            || workspace.workdir_instance == [0; 16]
            || workspace.project_instance == workspace.workdir_instance
        {
            return Err(RequirementsError::MissingWorkspaceIdentity);
        }
        if !limits.fits(ResourceCeilings::MAX) {
            return Err(RequirementsError::InvalidResourceCeilings);
        }
        Ok(Self {
            artifacts,
            workspace,
            limits,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequirementsError {
    MissingArtifactIdentity,
    MissingWorkspaceIdentity,
    InvalidResourceCeilings,
}

impl fmt::Display for RequirementsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingArtifactIdentity => "An ACP artifact identity is missing.",
            Self::MissingWorkspaceIdentity => {
                "A generated ACP workspace identity is missing or invalid."
            }
            Self::InvalidResourceCeilings => {
                "ACP resource ceilings are outside the disposable limits."
            }
        })
    }
}

impl std::error::Error for RequirementsError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ReadinessGate {
    /// Supervisor reuses the attested artifact, not a mutable path.
    ImmutableProvider,
    /// Dependencies and runtime are sealed as well as the provider.
    ImmutableRuntime,
    /// Separate nonprivileged identity/mount/process scope, bound to project.
    IsolatedProject,
    /// Only a new scratch workdir belongs to the attested project.
    GeneratedWorkdir,
    /// No user paths, host devices, writable system mounts, or inherited FDs.
    HostMountsExcluded,
    /// No credentials, agent config, or uncontrolled inherited environment.
    HostEnvironmentExcluded,
    /// No host sockets or local control-plane connections, including Unix sockets.
    HostSocketsExcluded,
    /// No network egress or host loopback, including DNS or helper processes.
    EgressDenied,
    /// Text-only ACP. No filesystem/terminal/MCP callbacks or unsanctioned
    /// subprocess execution; only verified runtime capabilities are available.
    ExternalToolsDenied,
    /// Backend can reap and verify all descendants on every terminal path.
    WholeTreeReap,
    /// Aggregate ceilings are installed and meet or tighten the request.
    ResourceLimits,
}

impl ReadinessGate {
    const ALL: [Self; 11] = [
        Self::ImmutableProvider,
        Self::ImmutableRuntime,
        Self::IsolatedProject,
        Self::GeneratedWorkdir,
        Self::HostMountsExcluded,
        Self::HostEnvironmentExcluded,
        Self::HostSocketsExcluded,
        Self::EgressDenied,
        Self::ExternalToolsDenied,
        Self::WholeTreeReap,
        Self::ResourceLimits,
    ];

    const fn bit(self) -> u16 {
        1 << self as u8
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum LaunchRefusal {
    UnsupportedHost,
    MissingGates(Vec<ReadinessGate>),
}

impl fmt::Display for LaunchRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedHost => {
                "No independently verified disposable ACP backend is attached."
            }
            Self::MissingGates(_) => {
                "The disposable ACP backend does not meet every readiness requirement."
            }
        })
    }
}

impl std::error::Error for LaunchRefusal {}

/// Only validated, inert data. This is not an authorization token, cannot be
/// loaded from wire input and does not carry an artifact path or spawn handle.
pub struct InertLaunchPlan {
    limits: ResourceCeilings,
    workspace: GeneratedWorkspace,
}

impl fmt::Debug for InertLaunchPlan {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output
            .debug_struct("InertLaunchPlan")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl InertLaunchPlan {
    pub(crate) fn covers_workspace(&self, workspace: GeneratedWorkspace) -> bool {
        self.workspace == workspace
    }

    pub const fn generated_workdir(&self) -> &'static str {
        GENERATED_ACP_WORKDIR
    }

    pub const fn verified_limits(&self) -> ResourceCeilings {
        self.limits
    }
}

// Strictly private to this verifier. In production no setter or constructor
// exists. A later trusted backend must supply independent, same-supervisor
// evidence, bound to these exact assets and workspace generation, including
// all-descendant cleanup and egress canaries verified outside the child.
struct BackendProof {
    artifacts: ArtifactDigests,
    workspace: GeneratedWorkspace,
    enforced: ResourceCeilings,
    gates: u16,
}

/// Fail closed until a real backend supplies independent proof. Installed
/// binaries, environment variables, user assertions, and ACP metadata neither
/// create a proof nor change this result. No host settings are read.
pub fn assess_current_host(
    requirements: &DisposableLaunchRequirements,
) -> Result<InertLaunchPlan, LaunchRefusal> {
    assess(requirements, None)
}

fn assess(
    requirements: &DisposableLaunchRequirements,
    proof: Option<&BackendProof>,
) -> Result<InertLaunchPlan, LaunchRefusal> {
    let proof = proof.ok_or(LaunchRefusal::UnsupportedHost)?;
    let missing = ReadinessGate::ALL
        .into_iter()
        .filter(|gate| !gate_passed(*gate, requirements, proof))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(LaunchRefusal::MissingGates(missing));
    }
    Ok(InertLaunchPlan {
        limits: proof.enforced,
        workspace: proof.workspace,
    })
}

fn gate_passed(
    gate: ReadinessGate,
    requirements: &DisposableLaunchRequirements,
    proof: &BackendProof,
) -> bool {
    proof.gates & gate.bit() != 0
        && match gate {
            ReadinessGate::ImmutableProvider => {
                proof.artifacts.provider == requirements.artifacts.provider
            }
            ReadinessGate::ImmutableRuntime => {
                proof.artifacts.runtime == requirements.artifacts.runtime
            }
            ReadinessGate::IsolatedProject => {
                proof.workspace.project_instance == requirements.workspace.project_instance
            }
            ReadinessGate::GeneratedWorkdir => {
                // A workdir nonce match alone is not authority to cross projects.
                proof.workspace == requirements.workspace
            }
            ReadinessGate::ResourceLimits => proof.enforced.fits(requirements.limits),
            ReadinessGate::HostMountsExcluded
            | ReadinessGate::HostEnvironmentExcluded
            | ReadinessGate::HostSocketsExcluded
            | ReadinessGate::EgressDenied
            | ReadinessGate::ExternalToolsDenied
            | ReadinessGate::WholeTreeReap => true,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requirements() -> DisposableLaunchRequirements {
        DisposableLaunchRequirements::new(
            ArtifactDigests {
                provider: [1; 32],
                runtime: [2; 32],
            },
            GeneratedWorkspace {
                project_instance: [3; 16],
                workdir_instance: [4; 16],
            },
            ResourceCeilings::MAX,
        )
        .unwrap()
    }

    // This manufactures dummy attestations only. It is not a verifier for
    // any actual host, artifact, containment interface, or process.
    fn mock_proof(request: &DisposableLaunchRequirements) -> BackendProof {
        BackendProof {
            artifacts: request.artifacts,
            workspace: request.workspace,
            enforced: ResourceCeilings {
                processes: 2,
                ..request.limits
            },
            gates: ReadinessGate::ALL
                .iter()
                .fold(0, |mask, gate| mask | gate.bit()),
        }
    }

    #[test]
    fn default_host_is_unsupported_even_with_valid_identities_and_limits() {
        assert_eq!(
            assess_current_host(&requirements()).unwrap_err(),
            LaunchRefusal::UnsupportedHost,
        );
    }

    #[test]
    fn full_mock_proof_yields_only_fixed_cwd_and_inert_limits() {
        let request = requirements();
        let proof = mock_proof(&request);
        let plan = assess(&request, Some(&proof)).unwrap();
        assert_eq!(plan.generated_workdir(), "/work");
        assert_eq!(plan.verified_limits(), proof.enforced);
        let debug = format!("{plan:?}");
        assert!(!debug.contains("artifacts"));
        assert!(!debug.contains("workdir_instance"));
    }

    #[test]
    fn every_gate_is_independently_required_and_multiple_absences_are_reported() {
        let request = requirements();
        for gate in ReadinessGate::ALL {
            let mut proof = mock_proof(&request);
            proof.gates &= !gate.bit();
            assert_eq!(
                assess(&request, Some(&proof)).unwrap_err(),
                LaunchRefusal::MissingGates(vec![gate]),
            );
        }
        let mut proof = mock_proof(&request);
        let missing = [
            ReadinessGate::HostMountsExcluded,
            ReadinessGate::HostSocketsExcluded,
            ReadinessGate::EgressDenied,
            ReadinessGate::WholeTreeReap,
        ];
        for gate in missing {
            proof.gates &= !gate.bit();
        }
        assert_eq!(
            assess(&request, Some(&proof)).unwrap_err(),
            LaunchRefusal::MissingGates(missing.to_vec()),
        );
    }

    #[test]
    fn approvals_do_not_transfer_to_other_artifacts_workdirs_or_projects() {
        let request = requirements();
        let mut proof = mock_proof(&request);
        proof.artifacts.provider = [9; 32];
        proof.artifacts.runtime = [8; 32];
        // The workdir ID matches, but came from a distinct project.
        proof.workspace.project_instance = [9; 16];
        assert_eq!(
            assess(&request, Some(&proof)).unwrap_err(),
            LaunchRefusal::MissingGates(vec![
                ReadinessGate::ImmutableProvider,
                ReadinessGate::ImmutableRuntime,
                ReadinessGate::IsolatedProject,
                ReadinessGate::GeneratedWorkdir,
            ]),
        );

        let mut proof = mock_proof(&request);
        proof.workspace.workdir_instance = [10; 16];
        assert_eq!(
            assess(&request, Some(&proof)).unwrap_err(),
            LaunchRefusal::MissingGates(vec![ReadinessGate::GeneratedWorkdir]),
        );
    }

    #[test]
    fn an_exact_dummy_proof_cannot_cover_identical_artifacts_in_another_run_scope() {
        let exact = requirements();
        let proof = mock_proof(&exact);
        assert_eq!(
            assess(&exact, Some(&proof)).unwrap().verified_limits(),
            proof.enforced
        );

        // Neither byte-identical artifacts nor a repeated workdir nonce
        // let an attestation cross a project boundary.
        let foreign_project = DisposableLaunchRequirements::new(
            exact.artifacts,
            GeneratedWorkspace {
                project_instance: [7; 16],
                ..exact.workspace
            },
            exact.limits,
        )
        .unwrap();
        assert_eq!(
            assess(&foreign_project, Some(&proof)).unwrap_err(),
            LaunchRefusal::MissingGates(vec![
                ReadinessGate::IsolatedProject,
                ReadinessGate::GeneratedWorkdir,
            ])
        );

        // Conversely, matching assets and project does not cover a new
        // scratch generation, or a tighter aggregate budget on the same
        // generation. A process ceiling of two cannot attest to one.
        let new_workdir = GeneratedWorkspace {
            workdir_instance: [8; 16],
            ..exact.workspace
        };
        let tighter = ResourceCeilings {
            processes: proof.enforced.processes - 1,
            ..exact.limits
        };
        for (workspace, limits, missing) in [
            (
                exact.workspace,
                tighter,
                vec![ReadinessGate::ResourceLimits],
            ),
            (
                new_workdir,
                tighter,
                vec![
                    ReadinessGate::GeneratedWorkdir,
                    ReadinessGate::ResourceLimits,
                ],
            ),
        ] {
            let next =
                DisposableLaunchRequirements::new(exact.artifacts, workspace, limits).unwrap();
            assert_eq!(
                assess(&next, Some(&proof)).unwrap_err(),
                LaunchRefusal::MissingGates(missing)
            );
            assert_eq!(
                assess_current_host(&next).unwrap_err(),
                LaunchRefusal::UnsupportedHost
            );
        }
        assert_eq!(
            assess(&exact, Some(&proof)).unwrap().verified_limits(),
            proof.enforced
        );
        assert_eq!(
            assess_current_host(&exact).unwrap_err(),
            LaunchRefusal::UnsupportedHost
        );
    }

    #[test]
    fn host_limits_never_weaken_the_request_and_requests_must_be_bounded() {
        let request = requirements();
        for enforce in [
            ResourceCeilings {
                memory_bytes: request.limits.memory_bytes + 1,
                ..request.limits
            },
            ResourceCeilings {
                writable_bytes: 0,
                ..request.limits
            },
            ResourceCeilings {
                output_bytes: request.limits.output_bytes + 1,
                ..request.limits
            },
        ] {
            let mut proof = mock_proof(&request);
            proof.enforced = enforce;
            assert_eq!(
                assess(&request, Some(&proof)).unwrap_err(),
                LaunchRefusal::MissingGates(vec![ReadinessGate::ResourceLimits]),
            );
        }
        assert!(matches!(
            DisposableLaunchRequirements::new(
                request.artifacts,
                request.workspace,
                ResourceCeilings {
                    wall_ms: 0,
                    ..request.limits
                },
            ),
            Err(RequirementsError::InvalidResourceCeilings),
        ));
        assert!(matches!(
            DisposableLaunchRequirements::new(
                ArtifactDigests {
                    provider: [0; 32],
                    ..request.artifacts
                },
                request.workspace,
                request.limits,
            ),
            Err(RequirementsError::MissingArtifactIdentity),
        ));
        assert!(matches!(
            DisposableLaunchRequirements::new(
                request.artifacts,
                GeneratedWorkspace {
                    workdir_instance: request.workspace.project_instance,
                    ..request.workspace
                },
                request.limits,
            ),
            Err(RequirementsError::MissingWorkspaceIdentity),
        ));
    }

    #[cfg(unix)]
    #[test]
    fn prepared_scopes_with_equal_catalog_ids_do_not_share_launch_evidence() {
        use crate::{
            native_project_store::{Command, SupervisorDisposableCatalog},
            services::orch_engine::{
                bound_acp_app_handoff::{BoundAcpAppHost, prepare_selected_bound_acp_app},
                ids::ProviderInstanceId,
            },
        };
        let id = || uuid::Uuid::new_v4().to_string();
        let project = id();
        let thread = id();
        let prepare = || {
            let catalog = SupervisorDisposableCatalog::new().unwrap();
            catalog
                .apply(Command::ProjectCreate {
                    command_id: id(),
                    project_id: project.clone(),
                    title: "Generated project".into(),
                })
                .unwrap();
            catalog
                .apply(Command::ThreadCreate {
                    command_id: id(),
                    project_id: project.clone(),
                    thread_id: thread.clone(),
                    title: "Generated thread".into(),
                })
                .unwrap();
            let selected = catalog.select(&project, &thread).unwrap();
            prepare_selected_bound_acp_app(
                BoundAcpAppHost {
                    bind: "127.0.0.1:40001".parse().unwrap(),
                    instance: ProviderInstanceId::new("probe-acp"),
                    model: "probe-model".into(),
                },
                catalog,
                selected,
            )
            .unwrap()
        };
        let a = prepare();
        let b = prepare();
        let assets = ArtifactDigests {
            provider: [1; 32],
            runtime: [2; 32],
        };
        let ra = a
            .disposable_launch_requirements(assets, ResourceCeilings::MAX)
            .unwrap();
        let rb = b
            .disposable_launch_requirements(assets, ResourceCeilings::MAX)
            .unwrap();
        assert_eq!(a.project(), b.project());
        assert_eq!(a.thread(), b.thread());
        assert_eq!(ra.workspace().workdir_instance, *a.generation().as_bytes());
        assert_eq!(rb.workspace().workdir_instance, *b.generation().as_bytes());
        assert_ne!(
            ra.workspace().project_instance,
            rb.workspace().project_instance
        );
        assert_ne!(
            ra.workspace().workdir_instance,
            rb.workspace().workdir_instance
        );
        let plan = assess(&ra, Some(&mock_proof(&ra))).unwrap();
        let directories = a.checked_directories(&plan).unwrap();
        assert_eq!(directories.host_record_cwd(), a.cwd());
        assert_eq!(directories.peer_session_cwd(), "/work");
        assert_ne!(directories.host_record_cwd(), std::path::Path::new("/work"));
        assert!(b.checked_directories(&plan).is_err());
        assert_eq!(
            assess(&rb, Some(&mock_proof(&ra))).unwrap_err(),
            LaunchRefusal::MissingGates(vec![
                ReadinessGate::IsolatedProject,
                ReadinessGate::GeneratedWorkdir
            ])
        );
        assert_eq!(
            assess_current_host(&rb).unwrap_err(),
            LaunchRefusal::UnsupportedHost
        );
    }
}
