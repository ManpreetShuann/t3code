//! Where the poller's commands go: `engine.dispatch` of the original, the
//! engine's own write path here.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use super::super::orch_engine::command::ServerCommand;
use super::super::orch_engine::store::BoxFut;
use super::super::orch_engine::{self, decide_thread, decider, effect_worker, sqlite_store};

/// One server-internal command through the write path. The error is what the
/// original's dispatch would fail with, as text.
pub trait CommandSink: Send + Sync {
    fn dispatch<'a>(&'a self, command: Value) -> BoxFut<'a, Result<(), String>>;
}

/// Decides and commits through `orch_engine::execute`, as the effect worker
/// dispatches its follow-up commands, and wakes the outbox worker when the
/// commit left effects behind.
pub struct EngineSink {
    pub state_dir: PathBuf,
}

impl CommandSink for EngineSink {
    fn dispatch<'a>(&'a self, command: Value) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            let command = ServerCommand::decode_internal(&command)
                .map_err(|invalid| invalid.to_wire().to_string())?;
            let store: Arc<sqlite_store::SqliteEngineStore> =
                sqlite_store::shared(&self.state_dir).map_err(|error| error.to_string())?;
            let projects = decide_thread::project_rows(store.as_ref(), &command)
                .map_err(|error| error.to_string())?;
            let policy = decider::RuntimePolicy {
                projects,
                ..decider::RuntimePolicy::default()
            };
            let outcome = orch_engine::execute(store.as_ref(), &command, &policy)
                .await
                .map_err(|rejection| {
                    rejection
                        .to_dispatch_error(command.command_id(), command.type_tag())
                        .to_string()
                })?;
            if !outcome.replayed {
                effect_worker::wake(&self.state_dir);
            }
            Ok(())
        })
    }
}
