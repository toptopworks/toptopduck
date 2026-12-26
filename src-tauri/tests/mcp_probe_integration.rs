//! Probe timeout + child-kill integration (issue #392, rmcp core #1867).
//!
//! Tests the rmcp connect building blocks `probe_mcp_server` composes:
//!
//! 1. **Responsive server** (`mcp-fake-server`): connect + list completes;
//!    the client drop tears the child down.
//! 2. **Hanging server** (`mcp-hang-server`): connect parks on the handshake;
//!    the kill slot cancels it, and the task settles instead of leaking.
//! 3. **Paginated server** (`mcp-paginated-server`): `list_tools` folds a
//!    two-page answer joined by `nextCursor` (issue #900).
//! 4. **Process tree** (`cli-fake-tool --orphan`): cancelling a stdio
//!    session takes the grandchild down with it (rmcp's Windows job object /
//!    Unix process group cleanup).
//! 5. **Drop teardown** (`mcp-fake-server` + `FAKE_ORPHAN_PID_FILE`):
//!    dropping a CONNECTED client (no explicit kill) takes the spawned
//!    grandchild down too -- the turn-end teardown half of the tree
//!    contract.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use toptopduck_lib::mcp::client::{
    block_on, connect_transport, spawn_transport_task, ClientError, ConnectKill, ConnectRequest,
    KillSlot,
};
use toptopduck_lib::mcp::config::{McpServerConfig, McpServerId, McpTransport};
use toptopduck_lib::mcp::connect::{probe, ConnectDeps};
use toptopduck_lib::mcp::McpClient;
use toptopduck_lib::provider::keychain::KeychainStore;

/// Path to the compiled fake MCP server (responsive fixture).
const FAKE_BIN: &str = env!("CARGO_BIN_EXE_mcp-fake-server");

/// Path to the compiled hang MCP server (never-responds fixture).
const HANG_BIN: &str = env!("CARGO_BIN_EXE_mcp-hang-server");

/// Path to the compiled paginated MCP server fixture (issue #900).
const PAGINATED_BIN: &str = env!("CARGO_BIN_EXE_mcp-paginated-server");

/// Path to the CLI fake-tool fixture (its `--orphan` mode spawns a grandchild
/// that inherits stdout and outlives it).
const CLI_TOOL_BIN: &str = env!("CARGO_BIN_EXE_cli-fake-tool");

fn stdio_config(id: &str, bin: &str, args: Vec<String>) -> McpServerConfig {
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: id.into(),
        transport: McpTransport::stdio(bin, args),
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    }
}

fn slot() -> KillSlot {
    Arc::new(ConnectKill::default())
}

/// Issue #1880: `connect::probe` is the end-to-end probe entry (deadline,
/// secret resolution, tool projection); a responsive server reports
/// connected with its tools.
#[test]
fn connect_probe_reports_connected_with_tools_on_responsive_server() {
    let config = stdio_config("connect-probe-ok", FAKE_BIN, Vec::new());
    let keychain = KeychainStore::new();
    let deps = ConnectDeps {
        keychain: &keychain,
        oauth_store: None,
    };
    let result = probe(&config, &deps);
    assert!(
        result.connected,
        "expected connected, error: {:?}",
        result.error
    );
    assert!(result.error.is_none());
    assert!(
        !result.tools.is_empty(),
        "fake server should advertise tools, got {:?}",
        result.tools
    );
}

/// Issue #1880: a hanging server trips the configured `timeout_ms` and maps
/// to the disconnected timeout shape with the probe deadline message.
#[test]
fn connect_probe_reports_timeout_on_hanging_server() {
    let mut config = stdio_config("connect-probe-hang", HANG_BIN, Vec::new());
    config.timeout_ms = Some(300);
    let keychain = KeychainStore::new();
    let deps = ConnectDeps {
        keychain: &keychain,
        oauth_store: None,
    };
    let result = probe(&config, &deps);
    assert!(!result.connected);
    assert!(result.tools.is_empty());
    let error = result.error.expect("timeout produces an error");
    assert!(
        error.contains("probe timed out after") && error.contains("300 ms"),
        "error should carry the probe timeout deadline, got: {error}"
    );
}

#[test]
fn probe_succeeds_on_responsive_server() {
    let config = stdio_config("test-ok", FAKE_BIN, Vec::new());
    let mut client = block_on(connect_transport(
        &config,
        &ConnectRequest {
            kill_slot: Some(slot()),
            ..Default::default()
        },
    ))
    .expect("connect fake server");
    let tools = block_on(client.list_tools("test-ok")).expect("list tools");
    assert!(
        !tools.is_empty(),
        "fake server should advertise tools, got {tools:?}"
    );
}

/// Issue #900: `list_tools` folds the whole multi-page answer -- the page-2
/// tool (`fetch_page2`) is only reachable via the cursor.
#[test]
fn probe_lists_all_tools_across_pages() {
    let config = stdio_config("test-pages", PAGINATED_BIN, Vec::new());
    let mut client = block_on(connect_transport(
        &config,
        &ConnectRequest {
            kill_slot: Some(slot()),
            ..Default::default()
        },
    ))
    .expect("connect paginated server");
    let tools = block_on(client.list_tools("test-pages")).expect("list tools");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names,
        vec!["echo", "add", "fetch_page2"],
        "both pages' tools listed, got {tools:?}"
    );
}

#[test]
fn probe_times_out_and_kills_child_when_server_hangs() {
    let pid_file = tempfile::NamedTempFile::new().expect("pid file");
    let pid_path = pid_file.path().to_string_lossy().into_owned();
    let mut config = stdio_config("test-hang", HANG_BIN, Vec::new());
    config
        .env
        .insert("MCP_HANG_PID_FILE".into(), pid_path.clone());
    let kill_slot = slot();
    let slot_for_task = Arc::clone(&kill_slot);
    let mut task = spawn_transport_task(async move {
        connect_transport(
            &config,
            &ConnectRequest {
                kill_slot: Some(slot_for_task),
                ..Default::default()
            },
        )
        .await
        .map(|_| ())
    });

    let pid = wait_for_pid(&pid_path);
    assert!(
        process_exists(pid),
        "hang child is alive before the deadline"
    );
    thread::sleep(Duration::from_millis(500));
    assert!(
        !task.is_finished(),
        "the hang server never answers the handshake"
    );
    kill_slot.expire();

    let settled = block_on(async {
        tokio::time::timeout(Duration::from_secs(5), &mut task)
            .await
            .expect("the cancelled connect settles promptly")
            .expect("the connect task joins")
    });
    assert!(
        matches!(settled, Err(ClientError::ServerClosed)),
        "a cancelled connect fails instead of hanging, got {settled:?}"
    );
    wait_for_process_exit(pid);
}

fn wait_for_process_exit(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while process_exists(pid) {
        assert!(Instant::now() < deadline, "the timed-out child exited");
        thread::sleep(Duration::from_millis(50));
    }
}

/// Cancel takes the whole stdio process tree down: the fixture's direct child
/// exits on its own after its short sleep while the grandchild (30 s sleep)
/// keeps the inherited stdout pipe open. Cancelling the rmcp session must
/// terminate the JobObject / process group, so the grandchild disappears.
#[test]
fn cancel_takes_the_spawned_grandchild_down_with_the_tree() {
    let pid_file = tempfile::NamedTempFile::new().expect("pid file");
    let pid_path = pid_file.path().to_string_lossy().into_owned();
    let config = stdio_config(
        "test-tree",
        CLI_TOOL_BIN,
        vec![
            "--orphan".into(),
            "--orphan-pid".into(),
            pid_path.clone(),
            "--sleep".into(),
            "500".into(),
        ],
    );
    let kill_slot = slot();
    let slot_for_task = Arc::clone(&kill_slot);
    let mut task = spawn_transport_task(async move {
        connect_transport(
            &config,
            &ConnectRequest {
                kill_slot: Some(slot_for_task),
                ..Default::default()
            },
        )
        .await
        .map(|_| ())
    });

    let pid = wait_for_pid(&pid_path);
    assert!(process_exists(pid), "grandchild is alive before the kill");

    kill_slot.expire();
    block_on(async {
        let _ = tokio::time::timeout(Duration::from_secs(10), &mut task).await;
    });

    wait_for_process_exit(pid);
}

/// Dropping the connected client without any explicit kill still takes the
/// stdio process tree down: the rmcp session's DropGuard cancels the
/// lifecycle and the transport close runs the process-tree cleanup (the
/// turn-end teardown half of the tree-kill contract; the tests above cover
/// the explicit deadline/cancel legs).
#[test]
fn dropping_the_client_takes_the_tree_down_without_an_explicit_kill() {
    let pid_file = tempfile::NamedTempFile::new().expect("pid file");
    let pid_path = pid_file.path().to_string_lossy().into_owned();
    let mut config = stdio_config("test-drop-tree", FAKE_BIN, Vec::new());
    config
        .env
        .insert("FAKE_ORPHAN_PID_FILE".into(), pid_path.clone());
    let client = block_on(connect_transport(
        &config,
        &ConnectRequest {
            kill_slot: Some(slot()),
            ..Default::default()
        },
    ))
    .expect("connect the orphan-spawning server");

    let pid = wait_for_pid(&pid_path);
    assert!(process_exists(pid), "grandchild is alive before the drop");

    drop(client);
    wait_for_process_exit(pid);
}

fn wait_for_pid(path: &str) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                return pid;
            }
        }
        assert!(Instant::now() < deadline, "grandchild pid written");
        thread::sleep(Duration::from_millis(25));
    }
}

fn process_exists(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        const STILL_ACTIVE: u32 = 259;
        // SAFETY: OpenProcess/GetExitCodeProcess/CloseHandle are called with
        // a checked handle; a failed open means the process is gone.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            ok != 0 && code == STILL_ACTIVE
        }
    }
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only probes existence/permission.
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[test]
fn kill_handle_is_idempotent() {
    let config = stdio_config("test-idem", FAKE_BIN, Vec::new());
    let client = block_on(connect_transport(
        &config,
        &ConnectRequest {
            kill_slot: Some(slot()),
            ..Default::default()
        },
    ))
    .expect("connect fake server");
    let kill = client.kill_handle();
    kill.kill();
    kill.kill();
}
