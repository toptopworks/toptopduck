//! The external-runtime MCP gateway (ADR-0085).
//!
//! The gateway is the app-side aggregation point an external CLI's bridge
//! connects back to over localhost TCP. It advertises the built-in DuckDB tool
//! table plus the enabled CLI registrations (`tools/list`, one tool plane --
//! issue #673, ADR-0108 Decision 6) and routes every `tools/call` through the
//! approval gate into [`crate::analysis_tools::dispatch`] or the shared CLI spawn
//! engine -- the same path the built-in agent loop takes, so approval, audit,
//! and materialization are enforced identically for both runtimes
//! (ADR-0076 single enforcement point).
//!
//! One submodule, one ADR-0085 concern:
//! - [`server`]: the per-bridge-connection listener + MCP handler
//!   ([`server::bind_gateway`] + [`server::serve_connection`]).
//!
//! The MCP stdio framing codec lives in [`crate::mcp::framing`] -- it carries
//! no gateway state, so it belongs to the MCP protocol domain.

pub mod server;

// No re-exports: [`server::bind_gateway`] / [`server::serve_connection`] have
// real callers (the turn runner), so call paths are pinned and consumers import
// them directly from [`server`].
