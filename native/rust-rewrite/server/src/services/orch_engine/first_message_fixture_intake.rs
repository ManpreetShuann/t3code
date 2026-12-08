//! Explicit synthetic first-message launch owner. This test boundary is not
//! selected by any ordinary Create lane or router configuration.

use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Instant,
};
use uuid::{Uuid, Variant, Version};

use tokio::{
    sync::{mpsc, oneshot},
    time::timeout_at,
};

use super::{
    super::{
        client_thread_create_intake::ClientThreadCreateScope,
        dormant_shell_owner::root_launch_admission::root_launch_transfer::PreparingRootLaunchSeed,
        ids::MessageId,
    },
    *,
};

pub(crate) type LiveFixtureSession = Arc<dyn Fn() -> bool + Send + Sync>;

pub(crate) struct FirstMessageFixture {
    write: mpsc::Sender<Admit>,
    scope: ClientThreadCreateScope,
    expiry: Instant,
    is_live: LiveFixtureSession,
    developer: Option<DeveloperClose>,
    allocation: RootLaunchAllocation,
}

#[derive(Clone, Copy)]
enum RootLaunchAllocation {
    Offered,
    ClientAllocatedRootLaunch,
}

impl RootLaunchAllocation {
    fn client_allocated(self) -> bool {
        matches!(self, Self::ClientAllocatedRootLaunch)
    }
}

struct DeveloperClose {
    pin: Arc<OnceLock<(Uuid, Instant)>>,
    signal: Mutex<Option<oneshot::Sender<()>>>,
}

/// Neither the wire parser nor the client mailbox has the transfer sender.
pub(crate) struct FirstMessageFixtureSupervisor {
    transfer: oneshot::Sender<oneshot::Sender<Stored<FirstMessageFixtureHandoff>>>,
    expiry: Instant,
    is_live: LiveFixtureSession,
}

pub(crate) struct FirstMessageFixtureHandoff {
    seed: PreparingRootLaunchSeed,
    identity: AdmittedIdentity,
}

struct AdmittedIdentity {
    project: ProjectId,
    thread: ThreadId,
    command: CommandId,
    message: MessageId,
}

impl FirstMessageFixtureHandoff {
    pub(in crate::services::orch_engine) fn into_seed(self) -> PreparingRootLaunchSeed {
        self.seed
    }

    pub(crate) fn admitted_project(&self) -> &ProjectId {
        &self.identity.project
    }

    pub(crate) fn admitted_thread(&self) -> &ThreadId {
        &self.identity.thread
    }

    pub(crate) fn admitted_command(&self) -> &CommandId {
        &self.identity.command
    }

    pub(crate) fn admitted_message(&self) -> &MessageId {
        &self.identity.message
    }

    #[cfg(test)]
    pub(crate) fn assert_preparing_owner(
        self,
        scope: &ClientThreadCreateScope,
        sequence: u64,
        message: &str,
    ) {
        let moved = self.into_seed().into_parts();
        assert_eq!(moved.thread, scope.thread);
        assert_eq!(moved.project, scope.project);
        assert_eq!(moved.sequence, sequence);
        assert_eq!(moved.message.as_str(), message);
        let (facts, effects): (u32, u32) = moved.store.connection().query_row(
            "SELECT (SELECT count(*) FROM orchestration_events), (SELECT count(*) FROM orchestration_v2_effect_outbox)",
            [], |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        assert_eq!((facts, effects), (9, 0));
    }
}

pub(crate) struct FirstMessageFixtureTask {
    owner: PendingClientThreadCreate,
    admit: mpsc::Receiver<Admit>,
    transfer: oneshot::Receiver<oneshot::Sender<Stored<FirstMessageFixtureHandoff>>>,
    allocation: RootLaunchAllocation,
    expiry: Instant,
    is_live: LiveFixtureSession,
}

struct Input {
    command: ServerCommand,
    message: MessageId,
    text: String,
    // Checked original payload, excluding the transport request ID. Keep it
    // before normalization so different aliases/options are not exact retries.
    wire_payload: Option<Value>,
}

impl Input {
    fn same_payload(&self, previous: &Self) -> bool {
        self.command.origin() == previous.command.origin()
            && self.command.type_tag() == previous.command.type_tag()
            && self.command.body() == previous.command.body()
            && self.message == previous.message
            && self.text == previous.text
            && self.wire_payload == previous.wire_payload
    }

    fn allows_client_ids(&self, owner: &PendingClientThreadCreate) -> bool {
        let command = self.command.command_id().as_str();
        let thread = self.command.thread_id().as_str();
        let message = self.message.as_str();
        let project = owner.project().as_str();
        let genesis = owner.owner.project_command_id().as_str();
        let reserved = [
            project,
            genesis,
            genesis.strip_prefix("server:").unwrap_or(genesis),
            owner.instance().as_str(),
            owner.thread().as_str(),
            owner.create_command().as_str(),
            owner.launch_command().as_str(),
        ];
        let payload_matches = self.wire_payload.as_ref().is_some_and(|payload| {
            payload["commandId"].as_str() == Some(command)
                && payload["threadId"].as_str() == Some(thread)
                && payload["projectId"].as_str() == Some(project)
                && payload["initialMessage"]["messageId"].as_str() == Some(message)
                && payload["initialMessage"]["text"].as_str() == Some(self.text.as_str())
                && payload
                    .get("generateTitle")
                    .is_none_or(|value| value.as_bool() == Some(false))
        });
        self.command.origin() == Origin::Client
            && command != thread
            && command != message
            && thread != message
            && [command, thread, message]
                .into_iter()
                .all(|id| canonical_v4(id) && !reserved.contains(&id))
            && payload_matches
    }
}

fn canonical_v4(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|parsed| {
        parsed.get_variant() == Variant::RFC4122
            && parsed.get_version() == Some(Version::Random)
            && parsed.hyphenated().to_string() == value
    })
}

struct Admit {
    input: Input,
    reply: oneshot::Sender<Stored<Value>>,
}

impl FirstMessageFixture {
    pub(crate) fn new(
        expiry: Instant,
        is_live: LiveFixtureSession,
    ) -> Stored<(Self, FirstMessageFixtureSupervisor, FirstMessageFixtureTask)> {
        Self::new_with_allocation(expiry, is_live, RootLaunchAllocation::Offered)
    }

    /// Separate generated fixture opt-in. Never widens an already-created
    /// owner's mode or accepts a caller-selected project, model or path.
    pub(crate) fn new_client_allocated_root_launch(
        expiry: Instant,
        is_live: LiveFixtureSession,
    ) -> Stored<(Self, FirstMessageFixtureSupervisor, FirstMessageFixtureTask)> {
        Self::new_with_allocation(
            expiry,
            is_live,
            RootLaunchAllocation::ClientAllocatedRootLaunch,
        )
    }

    fn new_with_allocation(
        expiry: Instant,
        is_live: LiveFixtureSession,
        allocation: RootLaunchAllocation,
    ) -> Stored<(Self, FirstMessageFixtureSupervisor, FirstMessageFixtureTask)> {
        if !active(expiry, &is_live) {
            return Err(refused());
        }
        let owner = PendingClientThreadCreate::new()?;
        let scope = ClientThreadCreateScope {
            project: owner.project().clone(),
            thread: owner.thread().clone(),
            command: owner.create_command().clone(),
            launch_command: owner.launch_command().clone(),
            instance: owner.instance().clone(),
            model: owner.model(),
        };
        let (write, admit) = mpsc::channel(4);
        let (give, transfer) = oneshot::channel();
        Ok((
            Self {
                write,
                scope,
                expiry,
                is_live: is_live.clone(),
                developer: None,
                allocation,
            },
            FirstMessageFixtureSupervisor {
                transfer: give,
                expiry,
                is_live: is_live.clone(),
            },
            FirstMessageFixtureTask {
                owner,
                admit,
                transfer,
                allocation,
                expiry,
                is_live,
            },
        ))
    }

    #[cfg(feature = "private-first-message-fixture")]
    pub(crate) fn with_authenticated_close(
        mut self,
        pin: Arc<OnceLock<(Uuid, Instant)>>,
        signal: oneshot::Sender<()>,
    ) -> Self {
        self.developer = Some(DeveloperClose {
            pin,
            signal: Mutex::new(Some(signal)),
        });
        self
    }

    pub(crate) fn requires_authenticated_close(&self) -> bool {
        self.developer.is_some()
    }

    /// Called under BrowserAuth's existing session issuance lock; do not
    /// re-enter the auth mutex through the mailbox's liveness closure.
    pub(crate) fn pin_session(&self, id: Uuid, expiry: Instant) -> bool {
        self.developer
            .as_ref()
            .is_none_or(|gate| gate.pin.set((id, expiry)).is_ok())
    }

    pub(crate) fn allows_socket(&self, id: Uuid, expiry: Instant) -> bool {
        self.developer.as_ref().is_none_or(|gate| {
            gate.pin.get() == Some(&(id, expiry))
                && Instant::now() < self.expiry
                && gate.signal.lock().is_ok_and(|signal| signal.is_some())
        })
    }

    /// The authenticated socket invokes this only on an explicit normal Close
    /// after it wrote the successful Preparing response. The sender is taken
    /// once; subsequent minting and any older socket fail closed.
    pub(crate) fn finish_authenticated_socket(&self) {
        if let Some(gate) = self.developer.as_ref() {
            let signal = gate.signal.lock().ok().and_then(|mut signal| signal.take());
            if let Some(signal) = signal {
                let _ = signal.send(());
            }
        }
    }

    pub(crate) fn scope(&self) -> &ClientThreadCreateScope {
        &self.scope
    }

    pub(crate) fn allows_client_allocated_root_launch(&self) -> bool {
        self.allocation.client_allocated()
    }

    pub(crate) fn is_live(&self) -> bool {
        active(self.expiry, &self.is_live)
    }

    pub(crate) async fn admit(
        &self,
        command: ServerCommand,
        message: MessageId,
        text: String,
    ) -> Stored<Value> {
        self.admit_input(Input {
            command,
            message,
            text,
            wire_payload: None,
        })
        .await
    }

    pub(crate) async fn admit_client_allocated_root_launch(
        &self,
        command: ServerCommand,
        message: MessageId,
        text: String,
        wire_payload: Value,
    ) -> Stored<Value> {
        self.admit_input(Input {
            command,
            message,
            text,
            wire_payload: Some(wire_payload),
        })
        .await
    }

    async fn admit_input(&self, input: Input) -> Stored<Value> {
        if !self.is_live()
            || self.allows_client_allocated_root_launch() != input.wire_payload.is_some()
        {
            return Err(refused());
        }
        let (reply, receive) = oneshot::channel();
        self.write
            .try_send(Admit { input, reply })
            .map_err(|_| refused())?;
        let result = timeout_at(self.expiry.into(), receive)
            .await
            .map_err(|_| refused())?
            .map_err(|_| refused())?;
        if !self.is_live() {
            return Err(refused());
        }
        result
    }
}

impl FirstMessageFixtureSupervisor {
    pub(crate) async fn handoff(self) -> Stored<FirstMessageFixtureHandoff> {
        if !active(self.expiry, &self.is_live) {
            return Err(refused());
        }
        let (reply, receive) = oneshot::channel();
        self.transfer.send(reply).map_err(|_| refused())?;
        let result = timeout_at(self.expiry.into(), receive)
            .await
            .map_err(|_| refused())?
            .map_err(|_| refused())?;
        if !active(self.expiry, &self.is_live) {
            return Err(refused());
        }
        result
    }
}

impl FirstMessageFixtureTask {
    pub(crate) async fn run(self) {
        let Self {
            owner,
            mut admit,
            mut transfer,
            allocation,
            expiry,
            is_live,
        } = self;
        let mut accepted: Option<(Input, u64)> = None;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(expiry.into()) => return,
                handoff = &mut transfer => {
                    let Ok(reply) = handoff else { return; };
                    if !active(expiry, &is_live) || reply.is_closed() {
                        let _ = reply.send(Err(refused()));
                        return;
                    }
                    let result = match accepted {
                        Some((Input { command, message, text, .. }, sequence)) => {
                            let identity = AdmittedIdentity {
                                project: owner.project().clone(),
                                thread: command.thread_id().clone(),
                                command: command.command_id().clone(),
                                message: message.clone(),
                            };
                            owner.owner.into_preparing_root_launch_seed(
                                &command, &message, &text, sequence,
                            ).map(|seed| FirstMessageFixtureHandoff { seed, identity })
                        }
                        None => Err(refused()),
                    };
                    let _ = reply.send(if active(expiry, &is_live) {
                        result
                    } else {
                        Err(refused())
                    });
                    return;
                }
                write = admit.recv() => {
                    let Some(Admit { input, reply }) = write else { return; };
                    if !active(expiry, &is_live) || reply.is_closed() {
                        let _ = reply.send(Err(refused()));
                        continue;
                    }
                    let (thread, command) = if allocation.client_allocated() {
                        if !input.allows_client_ids(&owner)
                            || accepted.as_ref().is_some_and(|(previous, _)| !input.same_payload(previous))
                        {
                            let _ = reply.send(Err(refused()));
                            continue;
                        }
                        (input.command.thread_id(), input.command.command_id())
                    } else {
                        (&owner.thread, &owner.launch_command)
                    };
                    let result = owner.owner.admit_private_root_launch(
                        thread, command, &input.command, &input.message, &input.text,
                    ).and_then(|receipt| {
                        if let Some((_, sequence)) = &accepted {
                            if *sequence != receipt.sequence || !receipt.resumed {
                                return Err(refused());
                            }
                        } else {
                            if allocation.client_allocated() && receipt.resumed {
                                return Err(refused());
                            }
                            accepted = Some((input, receipt.sequence));
                        }
                        Ok(receipt.into_original_reply())
                    });
                    let _ = reply.send(if active(expiry, &is_live) {
                        result
                    } else {
                        Err(refused())
                    });
                }
            }
        }
    }
}

fn active(expiry: Instant, is_live: &LiveFixtureSession) -> bool {
    Instant::now() < expiry && is_live()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn client_allocated_root_launch_latches_only_exact_committed_payload() {
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let (fixture, supervisor, actor) =
            FirstMessageFixture::new_client_allocated_root_launch(deadline, Arc::new(|| true))
                .unwrap();
        let scope = fixture.scope().clone();
        let command_id = Uuid::new_v4().to_string();
        let thread_id = Uuid::new_v4().to_string();
        let message_id = MessageId::new(Uuid::new_v4().to_string());
        let text = "A bounded persisted first prompt";
        let command = |command_id: &str, thread_id: &str| {
            ServerCommand::decode_client(&json!({
                "type":"thread.create","commandId":command_id,"threadId":thread_id,
                "projectId":scope.project,"title":"Generated client-allocated root launch",
                "createdBy":"user","creationSource":"web","runtimeMode":"approval-required",
                "interactionMode":"default","branch":null,"worktreePath":null,
                "modelSelection":{"instanceId":scope.instance,"model":scope.model}
            }))
            .unwrap()
        };
        let payload = |command_id: &str, thread_id: &str| {
            json!({
                "commandId":command_id,"threadId":thread_id,"projectId":scope.project,
                "initialMessage":{"messageId":message_id,"text":text,"attachments":[]},
                "workspaceStrategy":{"type":"root"},"generateTitle":false,
            })
        };
        let (_, ()) = tokio::join!(actor.run(), async {
            assert!(fixture.allows_client_allocated_root_launch());
            assert!(
                fixture
                    .admit(
                        command(&command_id, &thread_id),
                        message_id.clone(),
                        text.into()
                    )
                    .await
                    .is_err()
            );
            for (submitted, candidate) in [
                (scope.launch_command.as_str(), thread_id.as_str()),
                (command_id.as_str(), scope.thread.as_str()),
                (command_id.as_str(), command_id.as_str()),
                (command_id.as_str(), "01890f77-655b-7e92-b7b4-4e01ebf46585"),
            ] {
                assert!(
                    fixture
                        .admit_client_allocated_root_launch(
                            command(submitted, candidate),
                            message_id.clone(),
                            text.into(),
                            payload(submitted, candidate),
                        )
                        .await
                        .is_err()
                );
            }
            let sent = command(&command_id, &thread_id);
            let raw = payload(&command_id, &thread_id);
            let mut wrongly_generated = raw.clone();
            wrongly_generated["generateTitle"] = Value::Bool(true);
            assert!(
                fixture
                    .admit_client_allocated_root_launch(
                        sent.clone(),
                        message_id.clone(),
                        text.into(),
                        wrongly_generated,
                    )
                    .await
                    .is_err()
            );
            let first = fixture
                .admit_client_allocated_root_launch(
                    sent.clone(),
                    message_id.clone(),
                    text.into(),
                    raw.clone(),
                )
                .await
                .unwrap();
            assert_eq!(first["threadId"], thread_id);
            assert_eq!(first["resumed"], false);
            assert_eq!(first["projection"]["messages"][0]["text"], text);

            let mut changed_wire = raw.clone();
            changed_wire
                .as_object_mut()
                .unwrap()
                .remove("generateTitle");
            assert!(
                fixture
                    .admit_client_allocated_root_launch(
                        sent.clone(),
                        message_id.clone(),
                        text.into(),
                        changed_wire,
                    )
                    .await
                    .is_err()
            );
            let another_id = Uuid::new_v4().to_string();
            assert!(
                fixture
                    .admit_client_allocated_root_launch(
                        command(&another_id, &thread_id),
                        message_id.clone(),
                        text.into(),
                        payload(&another_id, &thread_id),
                    )
                    .await
                    .is_err()
            );
            let retry = fixture
                .admit_client_allocated_root_launch(sent, message_id.clone(), text.into(), raw)
                .await
                .unwrap();
            assert_eq!(retry["sequence"], first["sequence"]);
            assert_eq!(retry["projection"], first["projection"]);
            assert_eq!(retry["resumed"], true);

            let handoff = supervisor.handoff().await.unwrap();
            assert_eq!(handoff.admitted_project(), &scope.project);
            assert_eq!(handoff.admitted_thread().as_str(), thread_id);
            assert_eq!(handoff.admitted_command().as_str(), command_id);
            assert_eq!(handoff.admitted_message(), &message_id);
            let moved = handoff.into_seed().into_parts();
            assert_eq!(moved.thread.as_str(), thread_id);
            assert_eq!(moved.command.as_str(), command_id);
            assert_eq!(moved.message, message_id);
            assert_eq!(Some(moved.sequence), first["sequence"].as_u64());
            let ledger: (u32, u32) = moved.store.connection().query_row(
                "SELECT (SELECT count(*) FROM orchestration_events), (SELECT count(*) FROM orchestration_v2_effect_outbox)",
                [], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!(ledger, (9, 0));
        });
    }
}
