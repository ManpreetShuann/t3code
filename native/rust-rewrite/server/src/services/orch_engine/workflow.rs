//! `workflows.answer`, `.resume`, `.cancel`, `orchestration.stopWorkflow`
//! and the workflow run store.
//!
//! Stage-B stub, owned by ORCH-WORKFLOW. ORCH-CORE wrote this file so that the
//! slice's worker edits nothing shared: the module is declared, the routing
//! already points here, and every signature compiles. Until the worker fills
//! it in, it answers nothing and the existing lane keeps the behaviour it has.

use serde_json::Value;

use super::super::{Dispatch, ServiceContext};

/// The RPC tags this slice answers. Empty while it is a stub, so
/// `orch_engine::owns` claims none of them and the existing lane keeps
/// answering. The slice's worker fills this in and implements [`handle`].
///
/// When ready: `&["orchestration.stopWorkflow", "workflows.answer", "workflows.resume", "workflows.cancel"]`.
pub const OWNED_TAGS: &[&str] = &[];

pub async fn handle(_ctx: &ServiceContext, _tag: &str, _payload: &Value) -> Option<Dispatch> {
    None
}
