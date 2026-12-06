//! What a scheduled run needs from the rest of the server. The original asks
//! its orchestration services (thread launch, thread management) and secret
//! requests; the port has neither yet, so the default host refuses as the
//! original does when a dispatch cannot start, and the integrator supplies a
//! real host once orchestration lands.

use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

pub type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A run for a task with no bound thread: launch one with this first message.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchRequest {
    pub command_id: String,
    pub project_id: String,
    pub title: String,
    pub model_selection: Value,
    pub runtime_mode: String,
    pub interaction_mode: String,
    pub workspace_strategy: Value,
    pub message_id: String,
    pub scheduled_task_id: String,
    pub text: String,
    pub created_by: String,
    pub creation_source: String,
}

/// A run for a bound thread: queue this message there.
#[derive(Clone, Debug, PartialEq)]
pub struct SendRequest {
    pub project_id: String,
    pub command_id: String,
    pub thread_id: String,
    pub message_id: String,
    pub scheduled_task_id: String,
    pub text: String,
    /// `fresh_session` tasks start each later run in a new provider session.
    pub fresh_context: bool,
    pub created_by: String,
    pub creation_source: String,
}

/// What a save needs to know of a destination thread.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadShell {
    pub project_id: String,
    pub archived: bool,
    pub deleted: bool,
}

/// Why a message did not reach a bound thread.
#[derive(Clone, Debug, PartialEq)]
pub enum SendFailure {
    /// The original's `ThreadManagementThreadNotFoundError`: the thread is
    /// not in that project, so a run follows a thread that moved.
    ThreadNotFound(String),
    Refused(String),
}

impl SendFailure {
    pub fn into_message(self) -> String {
        match self {
            SendFailure::ThreadNotFound(message) | SendFailure::Refused(message) => message,
        }
    }
}

/// Every refusal is a user-facing message, recorded as the run's error.
pub trait RunHost: Send + Sync {
    /// The launched thread's id.
    fn launch_thread(&self, request: LaunchRequest) -> HostFuture<'_, Result<String, String>>;
    fn send_to_thread(&self, request: SendRequest) -> HostFuture<'_, Result<(), SendFailure>>;
    /// `Ok(None)` when no such thread exists.
    fn thread_shell(
        &self,
        thread_id: String,
    ) -> HostFuture<'_, Result<Option<ThreadShell>, String>>;
    /// Spends a one-use secret reference for `project_id` and returns its value.
    fn consume_secret_ref(
        &self,
        secret_ref: String,
        project_id: String,
    ) -> HostFuture<'_, Result<String, String>>;
}

pub const NO_ORCHESTRATION: &str =
    "This server cannot start scheduled runs yet: it has no orchestration engine.";
/// The original's `ref_unavailable`: this server holds no secret references.
pub const SECRET_REF_UNAVAILABLE: &str =
    "That secretRef was already used or does not exist. Ask the user again with request_secret.";

/// The port's host until orchestration exists: no thread can start or be
/// found, and no secret reference exists.
pub struct NoOrchestration;

impl RunHost for NoOrchestration {
    fn launch_thread(&self, _: LaunchRequest) -> HostFuture<'_, Result<String, String>> {
        Box::pin(async { Err(NO_ORCHESTRATION.to_owned()) })
    }

    fn send_to_thread(&self, _: SendRequest) -> HostFuture<'_, Result<(), SendFailure>> {
        Box::pin(async { Err(SendFailure::Refused(NO_ORCHESTRATION.to_owned())) })
    }

    fn thread_shell(&self, _: String) -> HostFuture<'_, Result<Option<ThreadShell>, String>> {
        Box::pin(async { Err(NO_ORCHESTRATION.to_owned()) })
    }

    fn consume_secret_ref(&self, _: String, _: String) -> HostFuture<'_, Result<String, String>> {
        Box::pin(async { Err(SECRET_REF_UNAVAILABLE.to_owned()) })
    }
}
