//! Explicit synthetic first-message launch owner. This test boundary is not
//! selected by any ordinary Create lane or router configuration.

use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Instant,
};
use uuid::Uuid;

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

pub(crate) struct FirstMessageFixtureHandoff(PreparingRootLaunchSeed);

impl FirstMessageFixtureHandoff {
    pub(in crate::services::orch_engine) fn into_seed(self) -> PreparingRootLaunchSeed {
        self.0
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
    expiry: Instant,
    is_live: LiveFixtureSession,
}

struct Input {
    command: ServerCommand,
    message: MessageId,
    text: String,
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

    pub(crate) fn is_live(&self) -> bool {
        active(self.expiry, &self.is_live)
    }

    pub(crate) async fn admit(
        &self,
        command: ServerCommand,
        message: MessageId,
        text: String,
    ) -> Stored<Value> {
        if !self.is_live() {
            return Err(refused());
        }
        let (reply, receive) = oneshot::channel();
        self.write
            .try_send(Admit {
                input: Input {
                    command,
                    message,
                    text,
                },
                reply,
            })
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
            expiry,
            is_live,
        } = self;
        let mut accepted = None;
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
                        Some((Input { command, message, text }, sequence)) => {
                            owner.owner.into_preparing_root_launch_seed(
                                &command, &message, &text, sequence,
                            ).map(FirstMessageFixtureHandoff)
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
                    let result = owner.owner.admit_private_root_launch(
                        &owner.thread, &owner.launch_command, &input.command,
                        &input.message, &input.text,
                    ).and_then(|receipt| {
                        if let Some((_, sequence)) = &accepted {
                            if *sequence != receipt.sequence || !receipt.resumed {
                                return Err(refused());
                            }
                        } else {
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
