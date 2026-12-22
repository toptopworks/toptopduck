//! MCP hang server fixture (issue #392).
//!
//! A stdio process that spawns successfully but NEVER responds to any
//! JSON-RPC request. The probe timeout integration test spawns it,
//! verifies the deadline fires, and confirms the child is killed + reaped.
//!
//! The process reads stdin (to keep the pipe open so the parent sees a
//! live process, not a crash) but writes nothing to stdout. The rmcp client
//! blocks forever waiting for the handshake response, simulating a broken
//! MCP server that accepts the connection but never sends a reply. Set
//! `MCP_HANG_PID_FILE` to have the fixture write its own pid there (the
//! timeout-kill test asserts the process is gone afterwards).
//!
//! The process exits when stdin closes (the probe kills the child) or on
//! any read error. Pure std — no serde, no lib import — self-contained like
//! the sibling `mcp_fake_server` fixture.

use std::io::{self, BufRead, BufReader};

fn main() {
    if let Ok(path) = std::env::var("MCP_HANG_PID_FILE") {
        let _ = std::fs::write(path, std::process::id().to_string());
    }
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break, // stdin closed (probe killed the child)
            Ok(_) => {}              // discard — never respond
        }
    }
}
