//! User-configured external MCP servers (ADR-0076, issue #301).
//!
//! This module is the domain layer for the app's MCP concerns. The gateway
//! (`crate::session::gateway`) is the single enforcement point for tool-call
//! trust (ADR-0076/0080); this module owns the connection descriptors + the
//! secrets contract that gateway consumes to aggregate an enabled server's
//! tools into the advertised table.
//!
//! Submodules, one per concern, landed slice by slice:
//! - [`config`]: the app-config model for a user-configured server (slice A,
//!   issue #301 AC#1) + the upsert/remove CRUD helpers (slice B).
//! - [`secrets`]: the OS keychain secret store for a server's secret env values
//!   (slice B, issue #301).
//! - [`client`]: the rmcp client (stdio + Streamable HTTP) the gateway drives
//!   per turn (slice C1, issue #301; rmcp core since #1867).
//! - [`framing`]: newline-delimited JSON-RPC read/write (MCP stdio framing),
//!   consumed by the gateway server's serve loop.
//! - [`aggregator`]: the merged tool-surface view + `tools/call` router over
//!   connected external servers (slice C-gw, issue #301).
//! - [`meta_tools`]: the fixed discovery trio (`mcp_list_servers` /
//!   `mcp_search_tools` / `mcp_invoke`) that replaces the flattened
//!   per-tool advertisement (ADR-0105, issue #657).

/// The MCP protocol version the app's own gateway server advertises to its
/// external clients (ADR-0076). The outbound client ([`client`]) negotiates
/// through rmcp instead (Auto: 2026-07-28 preferred, 2025-11-25 legacy
/// fallback, ADR-0166). Pinned in one place so the gateway server's initialize
/// response and its tests never diverge. The `mcp-fake-server` fixture mirrors
/// the legacy version (see `tests/fixtures/mcp_fake_server.rs`) -- it is a
/// separate `[[bin]]` with no lib import.
pub(crate) const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

pub mod aggregator;
pub mod client;
pub mod config;
pub mod connect;
pub(crate) mod framing;
pub mod import;
pub mod lifecycle;
pub mod meta_tools;
pub mod oauth;
pub mod secrets;
pub mod store;

pub use client::McpClient;
