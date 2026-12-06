//! Turn-contract vocabulary shared by the runtime and session domains.
//!
//! Everything here is pure vocabulary or a pure utility: data shapes, their
//! display projections, and the small shared helpers the execution machinery
//! consumes. The module deliberately owns no domain state.
//!
//! Dependency rule: this module may read from `model`, `approval`,
//! `analysis_tools`, `cancel`, `util`, and its own siblings; it must NOT
//! depend on `session`, `runtime`, or `persistence`. The direction is
//! `contracts <- runtime` and `contracts <- session`, so the contract layer
//! stays a leaf a future core / edition / mobile split can relocate without a
//! second pass.

pub mod loop_contract;
pub(crate) mod naming;
pub mod outcome;
pub(crate) mod panic;
pub(crate) mod progress;

/// The MCP server name advertised in the bridge descriptor (the CLI sees this
/// as the MCP server's `name`). Load-bearing beyond trace clarity: the
/// claude-code adapter's `--allowedTools` value and the ACP engine's gateway
/// tool-name prefix both derive from it (issue #800) — literal copies guarded
/// by tests.
pub(crate) const GATEWAY_SERVER_NAME: &str = "toptopduck-gateway";
