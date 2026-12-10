//! The seam to the host: how the poller reads a pull request's summary and
//! stack. The real implementation asks this server's own `pullRequests.*`
//! family, which already holds the GitHub, GitLab and Bitbucket drivers, so
//! the poller reads exactly what a client's own read would.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::super::orch_engine::store::BoxFut;
use super::super::{Dispatch, Lane, OWNER_PERMISSIONS, pull_requests};

/// `referenceOf`: the project and the pull request a read names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeRef {
    pub project_id: String,
    pub host: String,
    pub repository: String,
    pub number: u64,
}

impl ForgeRef {
    fn payload(&self) -> Value {
        json!({
            "projectId": self.project_id,
            "host": self.host,
            "repository": self.repository,
            "number": self.number,
        })
    }
}

/// Why a read failed, as far as the schedule cares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForgeFailure {
    /// The host has no such pull request (`reason: "not-found"`).
    NotFound(String),
    /// A host this server cannot read: no CLI, signed out, unsupported
    /// (`PullRequestUnavailableError`).
    Unavailable(String),
    /// The host asked for a pause. Without `retry_at_ms` it counts as any
    /// other failure, as the original's `rateLimitRetryAt` finds none.
    RateLimited {
        retry_at_ms: Option<i64>,
        message: String,
    },
    Failed(String),
}

impl ForgeFailure {
    pub fn message(&self) -> &str {
        match self {
            Self::NotFound(message) | Self::Unavailable(message) | Self::Failed(message) => message,
            Self::RateLimited { message, .. } => message,
        }
    }

    pub fn retry_at_ms(&self) -> Option<i64> {
        match self {
            Self::RateLimited { retry_at_ms, .. } => *retry_at_ms,
            _ => None,
        }
    }

    /// Reads a typed `pullRequests.*` error as the original tags it.
    pub fn from_wire(error: &Value) -> Self {
        let message = ["detail", "requirement", "message", "reason"]
            .iter()
            .find_map(|key| error.get(*key).and_then(Value::as_str))
            .unwrap_or("the host read failed")
            .to_owned();
        let reason = error.get("reason").and_then(Value::as_str);
        if error.get("_tag").and_then(Value::as_str) == Some("PullRequestUnavailableError") {
            return Self::Unavailable(message);
        }
        match reason {
            Some("not-found") => Self::NotFound(message),
            Some("rate-limited") => Self::RateLimited {
                retry_at_ms: error
                    .get("retryAt")
                    .and_then(Value::as_f64)
                    .map(|at| at as i64),
                message,
            },
            _ => Self::Failed(message),
        }
    }
}

pub type ForgeRead<'a, T> = BoxFut<'a, Result<T, ForgeFailure>>;

/// What the poller needs from the host. Nothing here is called in tests: a
/// fake answers.
pub trait Forge: Send + Sync {
    /// `pullRequests.invalidate`: the next read goes to the host.
    fn invalidate<'a>(&'a self, reference: &'a ForgeRef) -> BoxFut<'a, ()>;

    /// `PullRequestService.summary`, a `PullRequestSummary`.
    fn summary<'a>(&'a self, reference: &'a ForgeRef) -> ForgeRead<'a, Value>;

    /// `PullRequestService.stack` without details: the host's stack for the
    /// pull request, or none.
    fn stack<'a>(&'a self, reference: &'a ForgeRef) -> ForgeRead<'a, Option<Value>>;
}

/// The host read through this server's own `pullRequests.summary` and
/// `pullRequests.stack`. This port keeps no read cache, so there is nothing
/// to invalidate.
pub struct ServerForge {
    pub state_dir: PathBuf,
}

impl ServerForge {
    async fn read(&self, tag: &str, reference: &ForgeRef) -> Result<Value, ForgeFailure> {
        let ctx = Lane {
            state_dir: self.state_dir.clone(),
            workspace_root: self.state_dir.clone(),
        }
        .context(OWNER_PERMISSIONS);
        match pull_requests::dispatch(&ctx, tag, &reference.payload()).await {
            Some(Dispatch::Success(value)) => Ok(value),
            Some(Dispatch::Failure(error)) => Err(ForgeFailure::from_wire(&error)),
            _ => Err(ForgeFailure::Failed(format!("{tag} went unanswered"))),
        }
    }
}

impl Forge for ServerForge {
    fn invalidate<'a>(&'a self, _reference: &'a ForgeRef) -> BoxFut<'a, ()> {
        Box::pin(async {})
    }

    fn summary<'a>(&'a self, reference: &'a ForgeRef) -> ForgeRead<'a, Value> {
        Box::pin(self.read("pullRequests.summary", reference))
    }

    fn stack<'a>(&'a self, reference: &'a ForgeRef) -> ForgeRead<'a, Option<Value>> {
        Box::pin(async move {
            let stack = self.read("pullRequests.stack", reference).await?;
            Ok((!stack.is_null()).then_some(stack))
        })
    }
}
