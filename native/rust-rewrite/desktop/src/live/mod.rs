//! The desktop as a real client of the Rust server.
//!
//! Only `store` touches GPUI. `connect` turns a server address and an
//! optional pairing link into a signed-in `Client` (persisting the bearer in a
//! client-owned config directory), `ShellModel` and `ThreadModel` fold the
//! server's two live streams into what the sidebar and transcript draw, and
//! `Actions` sends the commands the original web client sends. `store` is the
//! GPUI entity that holds these models and feeds them from `Subscription::next`; the headless
//! tests drive the same models against a real `t3-native-server`.

pub(crate) mod commands;
pub(crate) mod config;
pub(crate) mod connect;
pub(crate) mod drafts;
pub(crate) mod compose;
pub(crate) mod local_server;
pub(crate) mod server_config;
pub(crate) mod shell;
pub(crate) mod store;
pub(crate) mod thread;
pub(crate) mod upload;

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::rpc::{Client, RpcError, StreamEvent, Subscription};

use commands::{
    DEFAULT_THREAD_TITLE, DISPATCH_COMMAND, MUTATE_PROJECT, ThreadAction, ThreadDefaults,
};
use shell::{ShellModel, ShellUpdate};
use thread::{ThreadModel, ThreadUpdate};

pub(crate) const SHELL_STREAM: &str = "orchestration.subscribeShell";
pub(crate) const THREAD_STREAM: &str = "orchestration.subscribeThread";

pub(crate) fn shell_payload() -> Value {
    json!({"requestCompletionMarker": true})
}

pub(crate) fn thread_payload(thread_id: &str) -> Value {
    json!({"threadId": thread_id, "requestCompletionMarker": true})
}

/// Delay before reconnect attempt `attempt` (counting from 0): 1s doubling to 30s.
pub(crate) fn reconnect_delay(attempt: u32) -> Duration {
    Duration::from_secs((1_u64 << attempt.min(5)).min(30))
}

/// Everything a window needs from one connection, driven by polling. A window
/// that prefers to await uses the models and `Subscription::next` directly.
#[cfg(test)]
pub(crate) struct LiveSession {
    pub(crate) client: Client,
    pub(crate) shell: ShellModel,
    shell_stream: Subscription,
    pub(crate) thread: Option<ThreadModel>,
    thread_stream: Option<Subscription>,
    /// Set when a stream ended without being asked to: the socket is gone.
    pub(crate) ended: Option<RpcError>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg(test)]
pub(crate) struct Pumped {
    pub(crate) shell: bool,
    pub(crate) thread: bool,
}

#[cfg(test)]
impl LiveSession {
    pub(crate) fn open(client: Client) -> Self {
        let shell_stream = client.stream(SHELL_STREAM, shell_payload());
        Self {
            client,
            shell: ShellModel::default(),
            shell_stream,
            thread: None,
            thread_stream: None,
            ended: None,
        }
    }

    pub(crate) fn actions(&self) -> Actions {
        Actions::new(self.client.clone())
    }

    /// Show a thread's transcript. The previous thread's stream is dropped,
    /// which interrupts it on the server.
    pub(crate) fn select_thread(&mut self, thread_id: &str) {
        self.thread_stream = Some(self.client.stream(THREAD_STREAM, thread_payload(thread_id)));
        self.thread = Some(ThreadModel::new(thread_id));
    }

    pub(crate) fn deselect_thread(&mut self) {
        self.thread_stream = None;
        self.thread = None;
    }

    /// Apply whatever has already arrived, without waiting.
    pub(crate) fn pump(&mut self) -> Pumped {
        let mut pumped = Pumped::default();
        while let Some(event) = self.shell_stream.try_next() {
            match event {
                StreamEvent::Chunk(item) => match self.shell.apply(&item) {
                    ShellUpdate::Changed => pumped.shell = true,
                    ShellUpdate::Unchanged => {}
                    ShellUpdate::Resubscribe => {
                        self.shell.reset();
                        self.shell_stream = self.client.stream(SHELL_STREAM, shell_payload());
                        pumped.shell = true;
                    }
                },
                StreamEvent::End(end) => {
                    self.ended = Some(end.err().unwrap_or(RpcError::Closed));
                    break;
                }
            }
        }
        let mut resubscribe = None;
        if let (Some(model), Some(stream)) = (self.thread.as_mut(), self.thread_stream.as_ref()) {
            while let Some(event) = stream.try_next() {
                match event {
                    StreamEvent::Chunk(item) => match model.apply(&item) {
                        ThreadUpdate::Changed => pumped.thread = true,
                        ThreadUpdate::Unchanged => {}
                        ThreadUpdate::Resubscribe => {
                            resubscribe = Some(model.thread_id.clone());
                            break;
                        }
                    },
                    StreamEvent::End(end) => {
                        self.ended = Some(end.err().unwrap_or(RpcError::Closed));
                        break;
                    }
                }
            }
        }
        if let Some(id) = resubscribe {
            self.select_thread(&id);
            pumped.thread = true;
        }
        pumped
    }

    /// Pump until `done` holds or the deadline passes. For tests and headless
    /// checks; a window never sleeps.
    pub(crate) fn wait_until(
        &mut self,
        timeout: Duration,
        mut done: impl FnMut(&Self) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump();
            if done(self) {
                return true;
            }
            if Instant::now() >= deadline || self.ended.is_some() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The operations a user triggers, as the original sends them. Each returns
/// the server's confirmation or a sentence for the screen.
#[derive(Clone)]
pub(crate) struct Actions {
    client: Client,
    upload: Option<upload::UploadTarget>,
}

fn failure(error: RpcError) -> String {
    error.message()
}

fn sequence_of(value: &Value) -> u64 {
    value.get("sequence").and_then(Value::as_u64).unwrap_or(0)
}

impl Actions {
    pub(crate) fn new(client: Client) -> Self {
        Self { client, upload: None }
    }

    pub(crate) fn with_upload(mut self, origin: String, bearer: String) -> Self {
        self.upload = Some(upload::UploadTarget { origin, bearer });
        self
    }

    pub(crate) async fn upload_attachments(
        &self,
        items: &[crate::app::logic::attachments::Attachment],
    ) -> Result<Vec<Value>, String> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let target = self.upload.as_ref().ok_or("This session cannot upload files.")?;
        upload::upload_all(&self.client, target, items).await
    }

    pub(crate) async fn dispatch(&self, command: Value) -> Result<u64, String> {
        self.client
            .request(DISPATCH_COMMAND, command)
            .recv()
            .await
            .map(|reply| sequence_of(&reply))
            .map_err(failure)
    }

    pub(crate) async fn mutate_project(&self, mutation: Value) -> Result<Value, String> {
        self.client
            .request(MUTATE_PROJECT, mutation)
            .recv()
            .await
            .map_err(failure)
    }

    /// The model, runtime mode and interaction mode a new thread starts with.
    pub(crate) async fn thread_defaults(
        &self,
        project_default: Option<&Value>,
    ) -> Result<ThreadDefaults, String> {
        let settings = self.client.request("server.getSettings", json!({}));
        let config = self.client.request("server.getConfig", json!({}));
        let settings = settings.recv().await.map_err(failure)?;
        let config = config.recv().await.map_err(failure)?;
        commands::resolve_thread_defaults(project_default, &settings, &config)
            .ok_or_else(|| "The server offers no model to start a thread with.".to_owned())
    }

    /// Create an empty thread in a project and return its id.
    pub(crate) async fn create_thread(
        &self,
        project_id: &str,
        project_default: Option<&Value>,
        title: Option<&str>,
    ) -> Result<String, String> {
        let defaults = self.thread_defaults(project_default).await?;
        let thread_id = commands::new_id();
        self.dispatch(commands::thread_create(
            &commands::new_id(),
            &thread_id,
            project_id,
            title.unwrap_or(DEFAULT_THREAD_TITLE),
            &defaults,
        ))
        .await?;
        Ok(thread_id)
    }

    /// Send a message the way the composer does. `first_message` seeds the
    /// title from the text, which the original does only while the thread
    /// still carries its placeholder title.
    pub(crate) async fn send_message(
        &self,
        thread_id: &str,
        text: &str,
        first_message: bool,
    ) -> Result<u64, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Write a message first.".to_owned());
        }
        let seed = first_message.then(|| commands::title_seed(text)).flatten();
        self.dispatch(commands::message_dispatch(
            &commands::new_id(),
            thread_id,
            &commands::new_id(),
            text,
            seed.as_deref(),
            None,
        ))
        .await
    }

    /// The new-thread composer: create the thread, then send the first message.
    pub(crate) async fn start_thread_with_message(
        &self,
        project_id: &str,
        project_default: Option<&Value>,
        text: &str,
    ) -> Result<String, String> {
        let thread_id = self
            .create_thread(project_id, project_default, None)
            .await?;
        self.send_message(&thread_id, text, true).await?;
        Ok(thread_id)
    }

    pub(crate) async fn thread_action(
        &self,
        action: ThreadAction,
        thread_id: &str,
    ) -> Result<u64, String> {
        self.dispatch(commands::thread_action(
            action,
            &commands::new_id(),
            thread_id,
        ))
        .await
    }

    pub(crate) async fn snooze_thread(
        &self,
        thread_id: &str,
        snoozed_until: Option<&str>,
    ) -> Result<u64, String> {
        let id = commands::new_id();
        self.dispatch(match snoozed_until {
            Some(until) => commands::thread_snooze(&id, thread_id, until),
            None => commands::thread_unsnooze(&id, thread_id),
        })
        .await
    }

    pub(crate) async fn rename_thread(&self, thread_id: &str, title: &str) -> Result<u64, String> {
        let title = title.trim();
        if title.is_empty() {
            return Err("A thread needs a title.".to_owned());
        }
        self.dispatch(commands::thread_rename(
            &commands::new_id(),
            thread_id,
            title,
        ))
        .await
    }

    pub(crate) async fn delete_thread(&self, thread_id: &str) -> Result<u64, String> {
        self.dispatch(commands::thread_delete(&commands::new_id(), thread_id))
            .await
    }

    pub(crate) async fn add_project(
        &self,
        title: &str,
        workspace_root: &str,
    ) -> Result<String, String> {
        let (title, root) = (title.trim(), workspace_root.trim());
        if title.is_empty() || root.is_empty() {
            return Err("A project needs a title and a folder.".to_owned());
        }
        let project_id = commands::new_id();
        self.mutate_project(commands::project_create(
            &commands::new_id(),
            &project_id,
            title,
            root,
        ))
        .await?;
        Ok(project_id)
    }
}

/// Drive a future to completion on this thread. The futures here only wait on
/// channels that a reader thread fills, so parking until woken is enough.
#[cfg(test)]
pub(crate) fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    use std::{
        pin::pin,
        sync::Arc,
        task::{Context, Poll, Wake, Waker},
        thread::{self, Thread},
    };
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        thread::park_timeout(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backs_off_to_thirty_seconds() {
        let delays: Vec<u64> = (0..8).map(|n| reconnect_delay(n).as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn stream_payloads_ask_for_the_completion_marker() {
        assert_eq!(shell_payload(), json!({"requestCompletionMarker": true}));
        assert_eq!(
            thread_payload("t"),
            json!({"threadId": "t", "requestCompletionMarker": true})
        );
    }
}

#[cfg(test)]
mod launch_tests;
#[cfg(test)]
mod server_tests;
