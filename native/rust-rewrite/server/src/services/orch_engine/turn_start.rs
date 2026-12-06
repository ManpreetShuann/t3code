//! Starting a provider turn (`ProviderTurnStartService.ts`). Reached
//! through `session.rs`, so it answers no RPC tag of its own.
//!
//! Stage-B stub, owned by ORCH-TURN. ORCH-CORE wrote this file so that the
//! slice's worker edits nothing shared: the module is declared, the routing
//! already points here, and every signature compiles. Until the worker fills
//! it in, it answers nothing and the existing lane keeps the behaviour it has.
