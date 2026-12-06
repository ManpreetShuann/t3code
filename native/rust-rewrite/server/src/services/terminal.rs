//! The original `terminal.*` methods and `subscribeTerminalMetadata`.
//!
//! Sessions are per-server state: one [`TerminalManager`] per state directory,
//! created on first use and kept in a process-wide registry until
//! [`shutdown`] removes it. Dropping a manager ends every process it started.

mod history;
mod manager;
mod pty;
mod wire;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
};

use serde_json::Value;

pub use manager::{TerminalManager, TerminalOptions};

use super::{Dispatch, ServiceContext, missing_scope};

/// The viewer that plain [`dispatch`] calls act as. Every connection that uses
/// it shares one attachment, so split pastes and grid sharing see one client.
pub const DEFAULT_VIEWER: &str = "default";

const OPERATE: &str = "terminal:operate";
const READ: &str = "terminal:read";

static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, TerminalManager>>> = OnceLock::new();

fn registry() -> MutexGuard<'static, HashMap<PathBuf, TerminalManager>> {
    REGISTRY
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// The manager for `state_dir`, created with default options on first use.
pub fn manager_for(state_dir: &Path) -> TerminalManager {
    registry()
        .entry(state_dir.to_path_buf())
        .or_insert_with(|| TerminalManager::new(state_dir, TerminalOptions::default()))
        .clone()
}

/// Installs a manager with `options` for `state_dir`, replacing (and so
/// ending) any earlier one.
pub fn configure(state_dir: &Path, options: TerminalOptions) -> TerminalManager {
    let manager = TerminalManager::new(state_dir, options);
    let previous = registry().insert(state_dir.to_path_buf(), manager.clone());
    drop(previous);
    manager
}

/// Removes the manager for `state_dir`; its processes end once no in-flight
/// call holds it. Returns whether there was one.
pub fn shutdown(state_dir: &Path) -> bool {
    let removed = registry().remove(state_dir);
    removed.is_some()
}

#[derive(Clone, Copy)]
enum Method {
    Open,
    Attach,
    Observe,
    Write,
    Resize,
    Clear,
    Close,
    SubscribeMetadata,
}

impl Method {
    fn from_tag(tag: &str) -> Option<Self> {
        Some(match tag {
            "terminal.open" => Self::Open,
            "terminal.attach" => Self::Attach,
            "terminal.observe" => Self::Observe,
            "terminal.write" => Self::Write,
            "terminal.resize" => Self::Resize,
            "terminal.clear" => Self::Clear,
            "terminal.close" => Self::Close,
            "subscribeTerminalMetadata" => Self::SubscribeMetadata,
            _ => return None,
        })
    }

    /// The original `RpcAuthorization` scope for each method.
    fn scope(self) -> &'static str {
        match self {
            Self::Observe | Self::SubscribeMetadata => READ,
            _ => OPERATE,
        }
    }
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    dispatch_for_viewer(ctx, DEFAULT_VIEWER, tag, payload).await
}

/// Like [`dispatch`], for a caller that knows which connection is asking.
/// The original keys attachments, grid sharing and split pastes by viewer.
pub async fn dispatch_for_viewer(
    ctx: &ServiceContext,
    viewer: &str,
    tag: &str,
    payload: &Value,
) -> Option<Dispatch> {
    let method = Method::from_tag(tag)?;
    Some(run(ctx, viewer, method, tag, payload).await)
}

fn finish(outcome: Result<Value, Value>) -> Dispatch {
    match outcome {
        Ok(value) => Dispatch::Success(value),
        Err(error) => Dispatch::Failure(error),
    }
}

async fn run(
    ctx: &ServiceContext,
    viewer: &str,
    method: Method,
    tag: &str,
    payload: &Value,
) -> Dispatch {
    // The original decodes the payload before its authorization middleware runs.
    macro_rules! decode {
        ($decoder:path) => {{
            let input = match $decoder(payload) {
                Ok(input) => input,
                Err(message) => return Dispatch::Failure(wire::invalid_payload(tag, &message)),
            };
            if !ctx.has_scope(method.scope()) {
                return missing_scope(method.scope());
            }
            input
        }};
    }
    match method {
        Method::Open => {
            let input = decode!(wire::open);
            finish(manager_for(&ctx.state_dir).inner().open(input))
        }
        Method::Attach => {
            let input = decode!(wire::attach);
            manager_for(&ctx.state_dir).inner().attach(input, viewer)
        }
        Method::Observe => {
            let input = decode!(wire::observe);
            manager_for(&ctx.state_dir).inner().observe(input)
        }
        Method::Write => {
            let input = decode!(wire::write);
            let manager = manager_for(&ctx.state_dir);
            finish(manager.inner().write(input, Some(viewer)).await)
        }
        Method::Resize => {
            let input = decode!(wire::resize);
            finish(
                manager_for(&ctx.state_dir)
                    .inner()
                    .resize(input, Some(viewer)),
            )
        }
        Method::Clear => {
            let input = decode!(wire::clear);
            finish(manager_for(&ctx.state_dir).inner().clear(input))
        }
        Method::Close => {
            let input = decode!(wire::close);
            finish(manager_for(&ctx.state_dir).inner().close(input))
        }
        Method::SubscribeMetadata => {
            decode!(wire::subscribe_metadata);
            manager_for(&ctx.state_dir).inner().subscribe_metadata()
        }
    }
}
