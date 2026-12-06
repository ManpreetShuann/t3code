//! The provider session manager, and the one call that crosses a slice line.
//!
//! Stage-B stub, owned by ORCH-TURN (`ProviderSessionManager.ts`). ORCH-CORE
//! wrote this file so that the slice's worker edits nothing shared.
//!
//! `tasks/RUST-ORCH-PLAN.md` names two dependency edges inside Stage B, and
//! this is the one that matters: ORCH-OUTBOX's worker dispatches the 11
//! non-provider effect kinds itself and hands the 7 process-bound ones to
//! ORCH-TURN. [`Sessions`] is that hand-off, and [`sessions`] is how the
//! worker reaches it. Both compile now, so ORCH-OUTBOX builds and tests
//! against this stub and the real call lands when both slices are merged,
//! with neither worker editing the other's file.
//!
//! [`sessions`] answers `None` until ORCH-TURN installs a manager, and the
//! worker treats that as "this effect cannot run here", which is exactly the
//! state a server with no registered provider adapter is in anyway.

use std::sync::{Arc, OnceLock, RwLock};

use super::outbox::EffectRow;
use super::store::BoxFut;

/// Why a process-bound effect did not run.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SessionError(pub String);

impl std::fmt::Display for SessionError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

/// What ORCH-OUTBOX's worker needs from ORCH-TURN.
pub trait Sessions: Send + Sync {
    /// Runs one process-bound effect against the provider session it names.
    ///
    /// The row carries its own kind and arguments, so the worker does not
    /// have to know which of the seven it is handing over.
    fn run_effect<'a>(&'a self, row: &'a EffectRow) -> BoxFut<'a, Result<(), SessionError>>;
}

fn installed() -> &'static RwLock<Option<Arc<dyn Sessions>>> {
    static INSTALLED: OnceLock<RwLock<Option<Arc<dyn Sessions>>>> = OnceLock::new();
    INSTALLED.get_or_init(|| RwLock::new(None))
}

/// The session manager, or `None` while ORCH-TURN is a stub.
pub fn sessions() -> Option<Arc<dyn Sessions>> {
    installed().read().ok().and_then(|held| held.clone())
}

/// Installs the manager. Replaces whatever was there, so a restart of the
/// provider layer converges rather than stacking managers.
pub fn install(manager: Arc<dyn Sessions>) {
    if let Ok(mut held) = installed().write() {
        *held = Some(manager);
    }
}

/// Removes the manager, for a test and for a provider layer shutting down.
pub fn uninstall() {
    if let Ok(mut held) = installed().write() {
        *held = None;
    }
}
