//! External runtime (ADR-0076 / ADR-0081, issue #299).
//!
//! The external runtime is the second of the two coexisting runtimes (the built-in is
//! the loop runtime, [`crate::session::loop_runtime`]). The app spawns a third-party CLI
//! agent process and drives it over stdio: the ACP adapters (antigravity-cli,
//! qwen-code, opencode) speak ACP v1 JSON-RPC; codex speaks its native
//! `codex app-server` protocol (ADR-0162); claude-code drives its headless
//! stream-json surface (ADR-0097). The engine here is the **generic,
//! data-driven**
//! half of ADR-0081 Decision: every CLI is a pure data definition
//! ([`acp::adapter::AdapterSpec`]); the engine does detection / launch / parse
//! with zero per-CLI code branches.
//!
//! The app-side MCP gateway the bridge connects back to lives in
//! [`crate::session::gateway`]: it borrows the session's live resources, so it
//! belongs to the session domain rather than the adapter layer.
//!
//! Statelessness (ADR-0076): each turn starts a fresh CLI conversation with
//! the full windowed context -- ACP: `session/new` + `session/prompt`; codex:
//! an ephemeral `thread/start` + `turn/start` (ADR-0162). `session/load`
//! (upstream-persistent sessions) is deliberately NOT used -- the app owns
//! all authoritative state.

pub mod acp;
