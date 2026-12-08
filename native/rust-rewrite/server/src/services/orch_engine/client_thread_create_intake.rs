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

    pub async fn handoff(self, expiry: Instant) -> Stored<ClientThreadHandoff> {
        self.0.handoff(expiry).await
    }
}

pub struct ClientThreadCreateTask {
    pending: Option<PendingClientThreadCreate>,
    accepted: Option<(Box<ServerCommand>, u64)>,
    mailbox: mpsc::Receiver<Request>,
}

type Reply<T> = oneshot::Sender<Stored<T>>;

enum Request {
    Snapshot(Instant, Reply<Value>),
    OriginalProjects(Instant, Reply<BoundAcpOriginalProjectSnapshot>),
    OriginalLabels(Instant, ThreadLabels, Vec<String>, Reply<Value>),
    Admit(Instant, Box<ServerCommand>, Reply<u64>),
    Launch(Instant, Box<ServerCommand>, Reply<Value>),
    Handoff(Instant, Reply<ClientThreadHandoff>),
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

    pub(crate) async fn original_projects(
        &self,
        expiry: Instant,
    ) -> Stored<BoundAcpOriginalProjectSnapshot> {
        self.call(expiry, |reply| Request::OriginalProjects(expiry, reply))
            .await
    }

    pub(crate) async fn original_labels(
        &self, kind: ThreadLabels, ids: Vec<String>, expiry: Instant,
    ) -> Stored<Value> {
        self.call(expiry, |reply| Request::OriginalLabels(expiry, kind, ids, reply))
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

    /// Only an in-process engine supervisor can take the actual owner.
    pub(super) async fn handoff(&self, expiry: Instant) -> Stored<ClientThreadHandoff> {
        self.call(expiry, |reply| Request::Handoff(expiry, reply))
            .await
    }

    async fn call<T>(
        &self,
        expiry: Instant,
        request: impl FnOnce(Reply<T>) -> Request,
    ) -> Stored<T> {
        if Instant::now() >= expiry {
            return Err(refused());
        }
        let (send, receive) = oneshot::channel();
        self.mailbox
            .try_send(request(send))
            .map_err(|_| refused())?;
        timeout_at(expiry.into(), receive)
            .await
            .map_err(|_| refused())?
            .map_err(|_| refused())?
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
                        self.pending.as_ref().ok_or_else(refused)?.original_labels(kind, &ids)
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
                Request::Handoff(expiry, reply) => self.handoff(expiry, reply),
            }
        }
    }

    fn handoff(&mut self, expiry: Instant, reply: Reply<ClientThreadHandoff>) {
        if Instant::now() >= expiry || reply.is_closed() {
            let _ = reply.send(Err(refused()));
            return;
        }
        if !self
            .pending
            .as_ref()
            .is_some_and(PendingClientThreadCreate::is_accepted)
        {
            let _ = reply.send(Err(refused()));
            return;
        }
        let Some(pending) = self.pending.take() else {
            let _ = reply.send(Err(refused()));
            return;
        };
        let result = pending.handoff();
        let retained = Instant::now() < expiry && result.is_ok();
        let delivered = reply.send(if retained { result } else { Err(refused()) });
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
    if Instant::now() >= expiry || reply.is_closed() {
        let _ = reply.send(Err(refused()));
        return;
    }
    let result = work();
    if Instant::now() >= expiry {
        let _ = reply.send(Err(refused()));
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

    #[tokio::test]
    async fn thread_create_mailbox_serializes_admission_and_transfers_only_once() {
        let (intake, actor) = ClientThreadCreateIntake::new().unwrap();
        tokio::join!(actor.run(), async move {
            let expiry = Instant::now() + Duration::from_secs(2);
            let body = command(intake.scope());
            let exact = || ServerCommand::decode_client(&body).unwrap();
            let mut foreign = body.clone();
            foreign["commandId"] = json!(Uuid::new_v4().to_string());
            assert!(intake.handoff(expiry).await.is_err());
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
            let (a, b) = tokio::join!(intake.handoff(expiry), intake.handoff(expiry));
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
}
