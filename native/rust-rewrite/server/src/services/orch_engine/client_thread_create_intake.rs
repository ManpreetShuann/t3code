//! Local actor boundary for the explicitly generated thread-create lane.
//! This does not authenticate, register a socket, or start a provider.

use std::time::Instant;

use serde_json::Value;
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout_at,
};

use super::{
    bound_acp_original_projects::BoundAcpOriginalProjectSnapshot,
    client_thread_create::PendingClientThreadCreate,
    command::ServerCommand,
    dormant_shell_owner::{
        dormant_project_delete::{EmptyProjectDelete, EmptyProjectDeleteError},
        dormant_project_title::EmptyProjectTitleUpdate,
    },
    dormant_shell_snapshot::DormantShellStream,
    ids::{CommandId, ProjectId, ProviderInstanceId, ThreadId},
    original_thread_labels::ThreadLabels,
};
use crate::services::orchestration::db::{StoreError, Stored};

const MAILBOX_LIMIT: usize = 4;

#[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
pub(crate) use super::client_thread_create::first_message_fixture_intake;

pub use super::client_thread_create::ClientThreadHandoff;

#[derive(Clone)]
pub(crate) struct ClientThreadCreateIntake {
    mailbox: mpsc::Sender<Request>,
    scope: ClientThreadCreateScope,
}

/// Identifiers disclosed only by an authenticated supervisor. They are not
/// a token and do not authorize a socket or new store.
#[derive(Clone)]
pub struct ClientThreadCreateScope {
    pub project: ProjectId,
    pub thread: ThreadId,
    pub command: CommandId,
    pub launch_command: CommandId,
    pub instance: ProviderInstanceId,
    pub model: &'static str,
}

/// Deliberately available only as an in-process return value from the
/// trusted launcher. Nothing on the socket can request this transfer.
pub struct ClientThreadCreateSupervisor(ClientThreadCreateIntake);

impl ClientThreadCreateSupervisor {
    pub(crate) fn new(intake: ClientThreadCreateIntake) -> Self {
        Self(intake)
    }

    pub fn scope(&self) -> &ClientThreadCreateScope {
        self.0.scope()
    }

    /// Opaque setup for the in-process synthetic fixture, never a socket or
    /// filesystem capability. Ask the already-running Create actor for the
    /// verified original project bound to this exact generated supervisor.
    #[cfg(all(
        target_os = "linux",
        any(test, feature = "private-first-message-fixture")
    ))]
    pub(crate) async fn verified_generated_workspace(&self, expiry: Instant) -> Stored<String> {
        let snapshot = self.0.original_projects(expiry).await?;
        let project = self.scope().project.as_str();
        if snapshot.project_id() != project || Instant::now() >= expiry {
            return Err(refused());
        }
        // This typed source contains at most the exact owned active row, or
        // no rows for a verified tombstone; no untrusted JSON enters here.
        let snapshot = serde_json::to_value(snapshot).map_err(|_| refused())?;
        let Some([row]) = snapshot["projects"].as_array().map(Vec::as_slice) else {
            return Err(refused());
        };
        if row["id"].as_str() != Some(project)
            || row.get("archivedAt") != Some(&Value::Null)
            || row.get("deletedAt") != Some(&Value::Null)
        {
            return Err(refused());
        }
        let workspace = row["workspaceRoot"]
            .as_str()
            .filter(|cwd| {
                cwd.len() <= 16 * 1024
                    && !cwd.contains('\0')
                    && std::path::Path::new(cwd).is_absolute()
            })
            .ok_or_else(refused)?;
        if Instant::now() >= expiry {
            return Err(refused());
        }
        Ok(workspace.to_owned())
    }

    pub async fn handoff(self, expiry: Instant) -> Stored<ClientThreadHandoff> {
        self.handoff_claim(expiry).await.map_err(|_| refused())
    }

    /// An early NoAcceptedThread leaves this exact owner in the actor.
    pub async fn handoff_claim(
        self,
        expiry: Instant,
    ) -> Result<ClientThreadHandoff, ClientHandoffError> {
        self.0.handoff_claim(expiry).await
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientHandoffError {
    NoAcceptedThread,
    Refused,
}

pub struct ClientThreadCreateTask {
    pending: Option<PendingClientThreadCreate>,
    accepted: Option<(Box<ServerCommand>, u64)>,
    mailbox: mpsc::Receiver<Request>,
}

type Reply<T, E = StoreError> = oneshot::Sender<Result<T, E>>;

enum Request {
    Snapshot(Instant, Reply<Value>),
    InitialShellStream {
        expiry: Instant,
        after_sequence: Option<u64>,
        http_snapshot_fallback: bool,
        request_completion_marker: bool,
        reply: Reply<DormantShellStream>,
    },
    ShellStreamDeltas(Instant, u64, Reply<DormantShellStream>),
    OriginalProjects(Instant, Reply<BoundAcpOriginalProjectSnapshot>),
    OriginalLabels(Instant, ThreadLabels, Vec<String>, Reply<Value>),
    Admit(Instant, Box<ServerCommand>, Reply<u64>),
    Launch(Instant, Box<ServerCommand>, Reply<Value>),
    DeleteProject(
        Instant,
        ProjectId,
        CommandId,
        Reply<EmptyProjectDelete, EmptyProjectDeleteError>,
    ),
    UpdateProjectTitle(
        Instant,
        ProjectId,
        CommandId,
        String,
        Box<dyn FnOnce() -> bool + Send>,
        Reply<EmptyProjectTitleUpdate>,
    ),
    Handoff(Instant, Reply<ClientThreadHandoff, ClientHandoffError>),
}

impl ClientThreadCreateIntake {
    pub(crate) fn new() -> Stored<(Self, ClientThreadCreateTask)> {
        let pending = PendingClientThreadCreate::new()?;
        let scope = ClientThreadCreateScope {
            project: pending.project().clone(),
            thread: pending.thread().clone(),
            command: pending.create_command().clone(),
            launch_command: pending.launch_command().clone(),
            instance: pending.instance().clone(),
            model: pending.model(),
        };
        let (send, receive) = mpsc::channel(MAILBOX_LIMIT);
        Ok((
            Self {
                mailbox: send,
                scope,
            },
            ClientThreadCreateTask {
                pending: Some(pending),
                accepted: None,
                mailbox: receive,
            },
        ))
    }

    pub(crate) fn scope(&self) -> &ClientThreadCreateScope {
        &self.scope
    }

    /// Requires a live read-capable transport session at the caller. After
    /// handoff, this mailbox will not expose a stale pre-send snapshot.
    pub(crate) async fn snapshot(&self, expiry: Instant) -> Stored<Value> {
        self.call(expiry, |reply| Request::Snapshot(expiry, reply))
            .await
    }

    /// Requires an authenticated live read capability at the caller. This
    /// asks the existing pending owner for one verified transaction, never
    /// opening another database or extending the current phase's authority.
    pub(crate) async fn initial_shell_stream(
        &self,
        expiry: Instant,
        after_sequence: Option<u64>,
        http_snapshot_fallback: bool,
        request_completion_marker: bool,
    ) -> Stored<DormantShellStream> {
        self.call(expiry, |reply| Request::InitialShellStream {
            expiry,
            after_sequence,
            http_snapshot_fallback,
            request_completion_marker,
            reply,
        })
        .await
    }

    pub(crate) async fn shell_stream_deltas(
        &self,
        expiry: Instant,
        after_sequence: u64,
    ) -> Stored<DormantShellStream> {
        self.call(expiry, |reply| {
            Request::ShellStreamDeltas(expiry, after_sequence, reply)
        })
        .await
    }

    pub(crate) async fn original_projects(
        &self,
        expiry: Instant,
    ) -> Stored<BoundAcpOriginalProjectSnapshot> {
        self.call(expiry, |reply| Request::OriginalProjects(expiry, reply))
            .await
    }

    pub(crate) async fn original_labels(
        &self,
        kind: ThreadLabels,
        ids: Vec<String>,
        expiry: Instant,
    ) -> Stored<Value> {
        self.call(expiry, |reply| {
            Request::OriginalLabels(expiry, kind, ids, reply)
        })
        .await
    }

    /// Requires the live operate capability, established by the caller. The
    /// original command receipt is the only success; there is no Send path.
    pub(crate) async fn admit(&self, command: ServerCommand, expiry: Instant) -> Stored<u64> {
        self.call(expiry, |reply| {
            Request::Admit(expiry, Box::new(command), reply)
        })
        .await
    }

    pub(crate) async fn launch(&self, command: ServerCommand, expiry: Instant) -> Stored<Value> {
        self.call(expiry, |reply| {
            Request::Launch(expiry, Box::new(command), reply)
        })
        .await
    }

    /// Transport must prove live operate permission before entering the actor.
    pub(crate) async fn delete_project(
        &self,
        project: ProjectId,
        command: CommandId,
        expiry: Instant,
    ) -> Result<EmptyProjectDelete, EmptyProjectDeleteError> {
        self.call_result(
            expiry,
            || EmptyProjectDeleteError::Refused,
            |reply| Request::DeleteProject(expiry, project, command, reply),
        )
        .await
    }

    /// Recheck the captured phase/session on the serialized owner before writing.
    pub(crate) async fn update_project_title(
        &self,
        project: ProjectId,
        command: CommandId,
        title: String,
        expiry: Instant,
        live: Box<dyn FnOnce() -> bool + Send>,
    ) -> Stored<EmptyProjectTitleUpdate> {
        self.call(expiry, |reply| {
            Request::UpdateProjectTitle(expiry, project, command, title, live, reply)
        })
        .await
    }

    /// Only an in-process engine supervisor can take the actual owner.
    async fn handoff_claim(
        &self,
        expiry: Instant,
    ) -> Result<ClientThreadHandoff, ClientHandoffError> {
        self.call_result(
            expiry,
            || ClientHandoffError::Refused,
            |reply| Request::Handoff(expiry, reply),
        )
        .await
    }

    async fn call<T>(
        &self,
        expiry: Instant,
        request: impl FnOnce(Reply<T>) -> Request,
    ) -> Stored<T> {
        self.call_result(expiry, refused, request).await
    }

    async fn call_result<T, E>(
        &self,
        expiry: Instant,
        error: impl Fn() -> E,
        request: impl FnOnce(Reply<T, E>) -> Request,
    ) -> Result<T, E> {
        if Instant::now() >= expiry {
            return Err(error());
        }
        let (send, receive) = oneshot::channel();
        self.mailbox.try_send(request(send)).map_err(|_| error())?;
        timeout_at(expiry.into(), receive)
            .await
            .map_err(|_| error())?
            .map_err(|_| error())?
    }
}

impl ClientThreadCreateTask {
    /// One serialized owner; no alternate DB handle or borrowed mutable
    /// storage crosses into the authenticated transport's code.
    pub async fn run(mut self) {
        while let Some(request) = self.mailbox.recv().await {
            match request {
                Request::Snapshot(expiry, reply) => {
                    answer(expiry, reply, || {
                        self.pending.as_ref().ok_or_else(refused)?.snapshot()
                    });
                }
                Request::InitialShellStream {
                    expiry,
                    after_sequence,
                    http_snapshot_fallback,
                    request_completion_marker,
                    reply,
                } => {
                    answer(expiry, reply, || {
                        self.pending
                            .as_ref()
                            .ok_or_else(refused)?
                            .initial_shell_stream(
                                after_sequence,
                                http_snapshot_fallback,
                                request_completion_marker,
                            )
                    });
                }
                Request::ShellStreamDeltas(expiry, after_sequence, reply) => {
                    answer(expiry, reply, || {
                        self.pending
                            .as_ref()
                            .ok_or_else(refused)?
                            .shell_stream_deltas(after_sequence)
                    });
                }
                Request::OriginalProjects(expiry, reply) => {
                    answer(expiry, reply, || {
                        self.pending
                            .as_ref()
                            .ok_or_else(refused)?
                            .original_projects()
                    });
                }
                Request::OriginalLabels(expiry, kind, ids, reply) => {
                    answer(expiry, reply, || {
                        self.pending
                            .as_ref()
                            .ok_or_else(refused)?
                            .original_labels(kind, &ids)
                    });
                }
                Request::Admit(expiry, command, reply) => {
                    answer(expiry, reply, || self.admit(command));
                }
                Request::Launch(expiry, command, reply) => {
                    answer(expiry, reply, || {
                        self.pending.as_mut().ok_or_else(refused)?.launch(&command)
                    });
                }
                Request::DeleteProject(expiry, project, command, reply) => {
                    answer_result(expiry, reply, EmptyProjectDeleteError::Refused, || {
                        self.pending
                            .as_ref()
                            .ok_or(EmptyProjectDeleteError::Refused)?
                            .delete_project(&project, &command)
                    });
                }
                Request::UpdateProjectTitle(expiry, project, command, title, live, reply) => {
                    answer(expiry, reply, || {
                        if !live() {
                            return Err(refused());
                        }
                        self.pending
                            .as_ref()
                            .ok_or_else(refused)?
                            .update_project_title(&project, &command, &title)
                    });
                }
                Request::Handoff(expiry, reply) => self.handoff(expiry, reply),
            }
        }
    }

    fn handoff(&mut self, expiry: Instant, reply: Reply<ClientThreadHandoff, ClientHandoffError>) {
        use ClientHandoffError::{NoAcceptedThread, Refused};
        if Instant::now() >= expiry || reply.is_closed() {
            let _ = reply.send(Err(Refused));
            return;
        }
        match self.pending.as_ref() {
            Some(pending) if pending.is_accepted() => {}
            Some(_) => {
                let _ = reply.send(Err(NoAcceptedThread));
                return;
            }
            None => {
                let _ = reply.send(Err(Refused));
                return;
            }
        }
        let Some(pending) = self.pending.take() else {
            let _ = reply.send(Err(Refused));
            return;
        };
        let result = pending.handoff().map_err(|_| Refused);
        let retained = Instant::now() < expiry && result.is_ok();
        let delivered = reply.send(if retained { result } else { Err(Refused) });
        if !retained || delivered.is_err() {
            // The sole writer cannot be recovered after a failed or abandoned
            // transfer. Do not keep issuing success for a dropped ledger.
            self.accepted = None;
        }
    }

    fn admit(&mut self, candidate: Box<ServerCommand>) -> Stored<u64> {
        if let Some((command, sequence)) = self.accepted.as_ref() {
            // The actor only retains the exact payload and sequence after
            // observing the accepted commit. Do not reopen or touch the
            // transferred writer for a retry.
            return if command.type_tag() == candidate.type_tag()
                && command.origin() == candidate.origin()
                && command.body() == candidate.body()
            {
                Ok(*sequence)
            } else {
                Err(refused())
            };
        }
        let sequence = self
            .pending
            .as_mut()
            .ok_or_else(refused)?
            .admit(&candidate)?;
        self.accepted = Some((candidate, sequence));
        Ok(sequence)
    }
}

fn answer<T>(expiry: Instant, reply: Reply<T>, work: impl FnOnce() -> Stored<T>) {
    answer_result(expiry, reply, refused(), work);
}

fn answer_result<T, E>(
    expiry: Instant,
    reply: Reply<T, E>,
    error: E,
    work: impl FnOnce() -> Result<T, E>,
) {
    if Instant::now() >= expiry || reply.is_closed() {
        let _ = reply.send(Err(error));
        return;
    }
    let result = work();
    if Instant::now() >= expiry {
        let _ = reply.send(Err(error));
    } else {
        let _ = reply.send(result);
    }
}

fn refused() -> StoreError {
    StoreError("Generated client thread creation is not available.".into())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use uuid::Uuid;

    use super::*;

    fn command(scope: &ClientThreadCreateScope) -> Value {
        json!({
            "type":"thread.create", "commandId":scope.command,
            "projectId":scope.project, "threadId":scope.thread, "title":"Created by the client",
            "createdBy":"user", "creationSource":"web", "runtimeMode":"approval-required",
            "interactionMode":"default", "branch":null, "worktreePath":null,
            "modelSelection":{"instanceId":scope.instance,"model":scope.model},
        })
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn generated_workspace_comes_from_verified_active_actor() {
        let (intake, actor) = ClientThreadCreateIntake::new().unwrap();
        let supervisor = ClientThreadCreateSupervisor::new(intake.clone());
        tokio::join!(actor.run(), async move {
            let expiry = Instant::now() + Duration::from_secs(2);
            let before = supervisor
                .verified_generated_workspace(expiry)
                .await
                .unwrap();
            let witness = intake.snapshot(expiry).await.unwrap();
            assert_eq!(
                witness["projects"][0]["id"],
                supervisor.scope().project.as_str()
            );
            assert_eq!(
                witness["projects"][0]["workspaceRoot"].as_str(),
                Some(before.as_str())
            );
            assert!(std::path::Path::new(&before).is_absolute());
            assert!(
                supervisor
                    .verified_generated_workspace(Instant::now())
                    .await
                    .is_err()
            );

            let body = command(intake.scope());
            intake
                .admit(ServerCommand::decode_client(&body).unwrap(), expiry)
                .await
                .unwrap();
            assert_eq!(
                supervisor
                    .verified_generated_workspace(expiry)
                    .await
                    .unwrap(),
                before
            );
            let handoff = intake.handoff_claim(expiry).await.unwrap();
            assert_eq!(handoff.owned.cwd().to_str(), Some(before.as_str()));
            assert!(
                supervisor
                    .verified_generated_workspace(expiry)
                    .await
                    .is_err()
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn generated_workspace_will_not_disclose_a_deleted_project() {
        let (intake, actor) = ClientThreadCreateIntake::new().unwrap();
        let supervisor = ClientThreadCreateSupervisor::new(intake.clone());
        tokio::join!(actor.run(), async move {
            let expiry = Instant::now() + Duration::from_secs(2);
            assert!(
                supervisor
                    .verified_generated_workspace(expiry)
                    .await
                    .is_ok()
            );
            intake
                .delete_project(
                    supervisor.scope().project.clone(),
                    CommandId::new(Uuid::new_v4().to_string()),
                    expiry,
                )
                .await
                .unwrap();
            assert!(
                supervisor
                    .verified_generated_workspace(expiry)
                    .await
                    .is_err()
            );
        });
    }

    #[tokio::test]
    async fn thread_create_mailbox_serializes_admission_and_transfers_only_once() {
        let (intake, actor) = ClientThreadCreateIntake::new().unwrap();
        tokio::join!(actor.run(), async move {
            let expiry = Instant::now() + Duration::from_secs(2);
            let body = command(intake.scope());
            let exact = || ServerCommand::decode_client(&body).unwrap();
            let mut foreign = body.clone();
            foreign["commandId"] = json!(Uuid::new_v4().to_string());
            assert!(intake.handoff_claim(expiry).await.is_err());
            assert!(intake.admit(exact(), Instant::now()).await.is_err());
            let pristine = intake.snapshot(expiry).await.unwrap();
            assert_eq!(pristine["threads"], json!([]));
            assert!(
                intake
                    .admit(ServerCommand::decode_client(&foreign).unwrap(), expiry)
                    .await
                    .is_err()
            );
            assert_eq!(intake.snapshot(expiry).await.unwrap(), pristine);
            let (a, b) = tokio::join!(intake.admit(exact(), expiry), intake.admit(exact(), expiry));
            let sequence = a.unwrap();
            assert_eq!(b.unwrap(), sequence);
            let accepted = intake.snapshot(expiry).await.unwrap();
            assert_eq!(accepted["snapshotSequence"], sequence);
            assert_eq!(accepted["threads"][0]["id"], intake.scope().thread.as_str());
            let (a, b) = tokio::join!(intake.handoff_claim(expiry), intake.handoff_claim(expiry));
            let handoff = match (a, b) {
                (Ok(only), Err(_)) | (Err(_), Ok(only)) => only,
                _ => panic!("expected exactly one transfer"),
            };
            assert_eq!(handoff.create_sequence, sequence);
            assert_eq!(handoff.owned.project(), &intake.scope().project);
            assert_eq!(handoff.owned.thread(), &intake.scope().thread);
            assert_eq!(intake.admit(exact(), expiry).await.unwrap(), sequence);
            assert!(intake.snapshot(expiry).await.is_err());
        });
    }
    #[tokio::test]
    async fn shell_replay_uses_the_pending_owner_and_refuses_after_handoff() {
        let (intake, actor) = ClientThreadCreateIntake::new().unwrap();
        tokio::join!(actor.run(), async move {
            let expiry = Instant::now() + Duration::from_secs(2);
            let prior = intake
                .initial_shell_stream(expiry, None, false, true)
                .await
                .unwrap();
            assert_eq!(prior.items[0]["kind"], "snapshot");
            assert_eq!(
                prior.items[0]["snapshot"]["projects"][0]["id"],
                intake.scope().project.as_str()
            );
            assert_eq!(prior.items[1], json!({"kind":"synchronized"}));
            assert!(!prior.finish_after_ack);
            let body = command(intake.scope());
            let sequence = intake
                .admit(ServerCommand::decode_client(&body).unwrap(), expiry)
                .await
                .unwrap();
            let delta = intake
                .shell_stream_deltas(expiry, prior.head)
                .await
                .unwrap();
            assert_eq!(delta.head, sequence);
            assert_eq!(delta.items.len(), 1);
            assert_eq!(delta.items[0]["kind"], "thread.updated");
            assert_eq!(delta.items[0]["sequence"], sequence);
            assert_eq!(
                delta.items[0]["thread"]["id"],
                intake.scope().thread.as_str()
            );
            let replay = intake
                .initial_shell_stream(expiry, Some(prior.head), true, true)
                .await
                .unwrap();
            assert_eq!(replay.head, sequence);
            assert_eq!(
                replay.items,
                vec![delta.items[0].clone(), json!({"kind":"synchronized"})]
            );
            let missing = intake
                .initial_shell_stream(expiry, Some(sequence + 1), true, true)
                .await
                .unwrap();
            assert!(missing.finish_after_ack);
            assert_eq!(missing.items, vec![json!({"kind":"snapshot-required"})]);
            assert!(
                intake
                    .shell_stream_deltas(Instant::now(), sequence)
                    .await
                    .is_err()
            );
            let handoff = intake.handoff_claim(expiry).await.unwrap();
            assert_eq!(handoff.create_sequence, sequence);
            assert!(
                intake
                    .initial_shell_stream(expiry, Some(sequence), true, true)
                    .await
                    .is_err()
            );
            assert!(intake.shell_stream_deltas(expiry, sequence).await.is_err());
        });
    }

    #[tokio::test]
    async fn deleted_project_preserves_exact_retry_after_denied_handoff() {
        let (intake, actor) = ClientThreadCreateIntake::new().unwrap();
        tokio::join!(actor.run(), async move {
            let expiry = Instant::now() + Duration::from_secs(2);
            let project = intake.scope().project.clone();
            let delete_id = CommandId::new(Uuid::new_v4().to_string());
            assert!(matches!(
                intake
                    .delete_project(ProjectId::new("foreign"), delete_id.clone(), expiry)
                    .await,
                Err(EmptyProjectDeleteError::Refused)
            ));
            let deleted = intake
                .delete_project(project.clone(), delete_id.clone(), expiry)
                .await
                .unwrap();
            assert!(matches!(
                intake.handoff_claim(expiry).await,
                Err(ClientHandoffError::NoAcceptedThread)
            ));
            let retried = intake
                .delete_project(project, delete_id, expiry)
                .await
                .unwrap();
            assert_eq!(retried.sequence, deleted.sequence);
            assert_eq!(retried.deleted_at, deleted.deleted_at);
            let body = command(intake.scope());
            assert!(
                intake
                    .admit(ServerCommand::decode_client(&body).unwrap(), expiry)
                    .await
                    .is_err()
            );
            let snapshot = intake.snapshot(expiry).await.unwrap();
            assert_eq!(snapshot["snapshotSequence"], deleted.sequence);
            assert_eq!(snapshot["projects"], json!([]));
            assert_eq!(snapshot["threads"], json!([]));
        });
    }

    #[tokio::test]
    async fn create_winner_prevents_delete_and_handoff_leaves_no_mutation_owner() {
        let (intake, actor) = ClientThreadCreateIntake::new().unwrap();
        tokio::join!(actor.run(), async move {
            let expiry = Instant::now() + Duration::from_secs(2);
            let body = command(intake.scope());
            let exact = || ServerCommand::decode_client(&body).unwrap();
            let delete_id = CommandId::new(Uuid::new_v4().to_string());
            let project = intake.scope().project.clone();
            let seq = intake.admit(exact(), expiry).await.unwrap();
            assert!(matches!(
                intake
                    .delete_project(project.clone(), delete_id.clone(), expiry)
                    .await,
                Err(EmptyProjectDeleteError::NotEmpty)
            ));
            let handoff = intake.handoff_claim(expiry).await.unwrap();
            assert_eq!(handoff.create_sequence, seq);
            assert!(matches!(
                intake.delete_project(project, delete_id, expiry).await,
                Err(EmptyProjectDeleteError::Refused)
            ));
        });
    }
}
