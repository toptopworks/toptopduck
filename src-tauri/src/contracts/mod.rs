//! Turn-contract vocabulary shared by the runtime and session domains.
//!
//! Everything here is turn-contract vocabulary: data shapes, their display
//! projections, the small shared helpers the execution machinery consumes,
//! and the no-progress watchdog (`progress`) -- the one deliberately stateful
//! piece, a clock and freeze guard both domains arm and read. The module owns
//! no session or turn-record state.
//!
//! Dependency rule: this module may read from `model`, `approval`, `cancel`,
//! `util`, and its own siblings; it must NOT depend on `session`, `runtime`,
//! or `persistence`. The direction is `contracts <- runtime` and
//! `contracts <- session` -- no outbound edge into those domains (the cancel
//! clock slot and `contracts::progress` point at each other by design) -- so
//! a future core / edition / mobile split can relocate the layer without a
//! second pass.

pub mod loop_contract;
pub(crate) mod naming;
pub mod outcome;
pub(crate) mod panic;
pub(crate) mod progress;

/// The MCP server name advertised in the bridge descriptor (the CLI sees this
/// as the MCP server's `name`). Load-bearing beyond trace clarity (issue
/// #800): the ACP engine's gateway tool-name prefix composes from this
/// constant at runtime, while the claude-code adapter's `--allowedTools`
/// value is a hand-written literal the drift-guard tests pin to it.
pub(crate) const GATEWAY_SERVER_NAME: &str = "toptopduck-gateway";

#[cfg(test)]
mod leaf_rule_tests {
    // The dependency rule in the module docs is otherwise doc-only: nothing
    // fails when it erodes. These compile-time snapshots make a forbidden
    // import red under `cargo test`. Adding a file to contracts? Add its
    // snapshot here too.
    #[test]
    fn contracts_never_import_the_execution_domains() {
        for (file, source) in [
            ("mod.rs", include_str!("mod.rs")),
            ("loop_contract.rs", include_str!("loop_contract.rs")),
            ("naming.rs", include_str!("naming.rs")),
            ("outcome.rs", include_str!("outcome.rs")),
            ("outcome/tests.rs", include_str!("outcome/tests.rs")),
            ("panic.rs", include_str!("panic.rs")),
            ("progress.rs", include_str!("progress.rs")),
        ] {
            // The prefix is assembled at runtime so this test's own source
            // (which names the forbidden domains) never trips the mod.rs
            // snapshot.
            for domain in ["session", "runtime", "persistence"] {
                let forbidden = format!("crate::{domain}");
                assert!(
                    !source.contains(&forbidden),
                    "{file} reaches into {domain}: the contract layer must stay a leaf"
                );
            }
        }
    }
}
