//! MCP transport clients -- the gateway's per-turn client for ONE
//! user-configured external MCP server (ADR-0076, ADR-0166, issue #1867).
//!
//! The protocol core is the official `rmcp` SDK: stdio rides
//! [`TokioChildProcess`] (process-tree cleanup defaults on: Unix process
//! group / Windows job object), remote servers ride Streamable HTTP backed by
//! the app's shared egress client. The lifecycle is `Auto`: `server/discover`
//! at 2026-07-28 first, falling back to the legacy `initialize` handshake at
//! 2025-11-25. The retired legacy SSE transport has no client here.
//!
//! Turn-local (issue #301 Q2): the gateway constructs one client per
//! configured server at turn start and drops it at turn end. Per-call
//! timeouts stay one layer up (the aggregator races the call against the
//! server's budget and fires [`TransportKill`] on expiry).
//!
//! The remaining sync seams (the dispatch core's route path and the gateway
//! serve spine) bridge onto the module's dedicated runtime through
//! [`block_on`], and each stdio child / rmcp worker task is created and
//! polled on that same runtime.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::io;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use http::{HeaderName, HeaderValue};
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation,
    PaginatedRequestParams, ProtocolVersion,
};
use rmcp::service::{
    serve_client_with_lifecycle_and_ct, ClientInitializeError, RoleClient, RunningService,
    ServiceError,
};
use rmcp::transport::child_process::process_wrap::tokio::CommandWrap;
#[cfg(windows)]
use rmcp::transport::child_process::process_wrap::tokio::CreationFlags;
use rmcp::transport::child_process::TokioChildProcess;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use rmcp::transport::IntoTransport;
use rmcp::ClientLifecycleMode;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::mcp::config::{McpServerConfig, McpTransport};

/// The `tools/list` pagination guardrails (issue #900): at most
/// [`TOOLS_LIST_PAGE_CAP`] pages, and no further page is fetched once the
/// folded count reaches [`TOOLS_LIST_TOOL_CAP`] while a cursor remains.
const TOOLS_LIST_PAGE_CAP: usize = 32;
const TOOLS_LIST_TOOL_CAP: usize = 2048;

/// Bound on the probe's post-kill settle wait (#1456 review): a healthy kill
/// settles well under a second; a child that somehow survives both kill legs
/// must not park the probe command forever.
pub(crate) const PROBE_REAP_TIMEOUT: Duration = Duration::from_secs(5);

/// The transport-side tokio runtime (ADR-0139, #1455): hosts the rmcp worker
/// tasks and the stdio children, and the one-shot [`block_on`] drives the
/// sync seams perform per call. Two parked workers when idle.
static TRANSPORT_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// Drive one transport future on the bridge runtime from a plain thread.
/// Never called from an async context -- nesting `Runtime::block_on` inside a
/// runtime panics, which is exactly what keeps this seam honest.
pub fn block_on<T>(fut: impl Future<Output = T>) -> T {
    transport_runtime().block_on(fut)
}

/// Spawn a detached task on the bridge runtime (the gateway's keep-alive
/// companion, the probe's transport cycle). Callable from plain threads,
/// unlike the async-context-only `tokio::spawn`.
pub fn spawn_transport_task<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    transport_runtime().spawn(fut)
}

fn transport_runtime() -> &'static tokio::runtime::Runtime {
    TRANSPORT_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("the transport bridge runtime builds")
    })
}

/// One keychain-backed env value the gateway injects at spawn. The gateway
/// resolves these from the OS keychain via
/// [`crate::mcp::secrets::get_mcp_secret`] (ADR-0029) BEFORE constructing the
/// client, then passes the resolved `(env_key, value)` pairs in.
pub type SecretEnv = (String, String);

/// A cross-thread kill handle for one transport (issue #889): cloned from
/// the owning client, [`TransportKill::kill`] cancels the rmcp service
/// lifecycle. Cancelling closes the transport, which for stdio terminates the
/// whole process tree (rmcp's Unix process group / Windows job object
/// cleanup) and unblocks any parked request. Idempotent.
#[derive(Clone)]
pub enum TransportKill {
    /// Cancel the running rmcp service (stdio or Streamable HTTP).
    Cancel(CancellationToken),
    /// Nothing to terminate (the test-only unreachable stand-in).
    Http,
}

impl TransportKill {
    pub fn kill(&self) {
        match self {
            Self::Cancel(token) => token.cancel(),
            Self::Http => {}
        }
    }
}

/// The shared deadline-vs-spawn rendezvous for one connect (issue #889).
/// The transport `publish`es its [`TransportKill`] the moment the killable
/// resource exists; the deadline side `expire`s on timeout. The two
/// directions race: expiry may land before spawn finishes, so publish
/// re-checks the expired flag and self-terminates.
#[derive(Default)]
pub struct ConnectKill {
    handle: Mutex<Option<TransportKill>>,
    expired: AtomicBool,
}

impl ConnectKill {
    pub(crate) fn publish(&self, kill: TransportKill) {
        *self.handle.lock().expect("kill slot poisoned") = Some(kill.clone());
        if self.expired.load(Ordering::SeqCst) {
            kill.kill();
        }
    }

    /// The deadline side: mark the connect expired and kill whatever is
    /// published (a later [`Self::publish`] honors the flag).
    pub fn expire(&self) {
        self.expired.store(true, Ordering::SeqCst);
        if let Some(kill) = self.handle.lock().expect("kill slot poisoned").as_ref() {
            kill.kill();
        }
    }
}

/// The shared handle form passed into a `_with_kill` connect.
pub type KillSlot = Arc<ConnectKill>;

/// An unfilled [`KillSlot`] -- the no-kill default for the plain `connect`
/// entry (tests and callers that do not need deadline cancellation).
fn empty_kill_slot() -> KillSlot {
    Arc::new(ConnectKill::default())
}

// ---------------------------------------------------------------------------
// McpClient trait
// ---------------------------------------------------------------------------

/// The MCP conversation contract the gateway and probe drive (`list_tools` /
/// `call`). Protocol negotiation, framing, sessions and cancellation live
/// inside rmcp; this trait exposes only the two operations the app performs.
#[allow(async_fn_in_trait)]
pub trait McpClient {
    /// List the server's tools, following `nextCursor` pagination (issue
    /// #900). `server` is the configured display name, carried for log / error
    /// attribution. Returns the `tools` array entries as reconstructed
    /// through rmcp's typed `Tool` model (the known-field subset: `name`,
    /// `description`, `inputSchema`; unknown extension fields are dropped,
    /// and an entry missing a spec-required field fails the whole page); the
    /// gateway namespaces them (`mcp__<server_slug>__<tool>`) at aggregation
    /// time.
    ///
    /// Deduplicates by tool name (first sight wins) and bounds the traversal:
    /// a server still paging at the page cap, or at the tool cap with a
    /// cursor outstanding, fails with [`ClientError::PageCap`] /
    /// [`ClientError::ToolCap`] so the connect paths record an explicit
    /// failure instead of mounting a silently partial catalog.
    async fn list_tools(&mut self, server: &str) -> Result<Vec<Value>, ClientError>;

    /// Call one tool by its server-native name (the gateway already stripped
    /// the `mcp__<server_slug>__` prefix). Returns the `tools/call` result
    /// envelope (`content` / `isError` / `structuredContent`) as a faithful
    /// reconstruction through rmcp's typed `CallToolResult`: the standard
    /// fields round-trip losslessly, unknown extension fields are dropped,
    /// and a content block the typed model cannot decode fails the call.
    async fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, ClientError>;
}

// ---------------------------------------------------------------------------
// Live session (rmcp RunningService)
// ---------------------------------------------------------------------------

/// One connected rmcp client session plus the cancellation token shared with
/// the kill handle.
struct LiveClient {
    service: RunningService<RoleClient, ClientConfig>,
    token: CancellationToken,
    is_http: bool,
}

impl LiveClient {
    fn kill_handle(&self) -> TransportKill {
        TransportKill::Cancel(self.token.clone())
    }

    /// The server's negotiated MCP protocol version (`None` before peer info
    /// lands; always present once the handshake returned).
    fn negotiated_protocol_version(&self) -> Option<String> {
        self.service
            .peer_info()
            .map(|info| info.protocol_version.to_string())
    }
}

impl McpClient for LiveClient {
    async fn list_tools(&mut self, server: &str) -> Result<Vec<Value>, ClientError> {
        let mut tools: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut cursor: Option<String> = None;
        for page in 1..=TOOLS_LIST_PAGE_CAP {
            let params = PaginatedRequestParams::default().with_cursor(cursor.clone());
            let result = self
                .service
                .peer()
                .list_tools(Some(params))
                .await
                .map_err(|e| map_service_error(e, self.is_http))?;
            for tool in result.tools {
                let value = serde_json::to_value(&tool).map_err(json_framing_error)?;
                match value.get("name").and_then(Value::as_str) {
                    Some(name) if seen.insert(name.to_string()) => tools.push(value),
                    Some(name) => log::debug!(
                        target: "toptopduck::mcp",
                        "MCP server `{server}` re-listed tool `{name}` on tools/list \
                         page {page}; keeping the first-seen entry"
                    ),
                    None => tools.push(value),
                }
            }
            let next = match result.next_cursor {
                None => return Ok(tools),
                Some(cursor) => cursor,
            };
            if tools.len() >= TOOLS_LIST_TOOL_CAP {
                return Err(ClientError::ToolCap {
                    server: server.to_string(),
                    pages: page,
                    tools: tools.len(),
                });
            }
            log::debug!(
                target: "toptopduck::mcp",
                "MCP server `{server}` tools/list page {page}: {} tools so far, cursor \
                 present -- continuing",
                tools.len()
            );
            cursor = Some(next);
        }
        Err(ClientError::PageCap {
            server: server.to_string(),
            tools: tools.len(),
        })
    }

    async fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, ClientError> {
        let arguments = match arguments {
            Value::Object(map) => map.clone(),
            Value::Null => serde_json::Map::new(),
            _ => {
                return Err(ClientError::Framing(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "tools/call arguments must be a JSON object",
                )))
            }
        };
        let params = CallToolRequestParams::new(name.to_string()).with_arguments(arguments);
        let result = self
            .service
            .peer()
            .call_tool(params)
            .await
            .map_err(|e| map_service_error(e, self.is_http))?;
        serde_json::to_value(&result).map_err(json_framing_error)
    }
}

// ---------------------------------------------------------------------------
// Transport construction + lifecycle
// ---------------------------------------------------------------------------

/// The `Auto` lifecycle (ADR-0166): prefer 2026-07-28 via `server/discover`,
/// fall back to the 2025-11-25 `initialize` handshake for legacy servers.
fn lifecycle_mode() -> ClientLifecycleMode {
    ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        legacy_version: Some(ProtocolVersion::V_2025_11_25),
    }
}

/// The env var name the gateway injects so an external MCP tool knows where
/// to write its output files (ADR-0087 Decision 3). Only injected for stdio
/// servers (local subprocesses).
pub const TOOL_OUTPUT_ENV: &str = "TOPTOPDUCK_TOOL_OUTPUT_DIR";

/// Build the stdio transport for a configured server: command + args, env +
/// keychain secrets, cwd, tool-output dir, no console window on Windows, and
/// rmcp's default process-tree cleanup (Unix process group / Windows job
/// object).
fn stdio_transport(
    config: &McpServerConfig,
    secrets: &[SecretEnv],
    tool_output_dir: Option<&str>,
) -> Result<TokioChildProcess, ClientError> {
    let (command, args, cwd) = match &config.transport {
        McpTransport::Stdio { command, args, cwd } => (command.clone(), args.clone(), cwd.clone()),
        McpTransport::Http { .. } => {
            return Err(ClientError::UnsupportedTransport(transport_label(
                &config.transport,
            )))
        }
    };
    let envs: Vec<(String, String)> = config
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .chain(secrets.iter().cloned())
        .collect();
    if tool_output_dir.is_some()
        && (config.env.contains_key(TOOL_OUTPUT_ENV)
            || secrets.iter().any(|(k, _)| k == TOOL_OUTPUT_ENV))
    {
        log::warn!(
            target: "toptopduck::mcp",
            "MCP server {}: user-configured {TOOL_OUTPUT_ENV} overridden by \
             session tool-output dir (ADR-0087 gateway is path authority)",
            config.id
        );
    }
    let tool_output_dir = tool_output_dir.map(str::to_string);
    let wrap = CommandWrap::with_new(&command, |cmd| {
        cmd.args(&args)
            .envs(envs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(dir) = &cwd {
            cmd.current_dir(dir);
        }
        if let Some(dir) = &tool_output_dir {
            cmd.env(TOOL_OUTPUT_ENV, dir);
        }
    });
    #[cfg(windows)]
    let wrap = {
        let mut wrap = wrap;
        // process-wrap's CreationFlags wrapper composes with its JobObject
        // wrapper; setting creation_flags directly on the command would be
        // overwritten when the job object's pre_spawn runs.
        wrap.wrap(CreationFlags(
            windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
        ));
        wrap
    };
    let (transport, _stderr) = TokioChildProcess::builder(wrap)
        .process_tree_cleanup(true)
        .spawn()?;
    Ok(transport)
}

/// Build the Streamable HTTP transport over the shared egress client
/// (redirects pinned off, system-proxy posture) with every configured header
/// attached to each request.
fn http_transport(
    url: &str,
    headers: &BTreeMap<String, String>,
) -> Result<StreamableHttpClientTransport<reqwest::Client>, ClientError> {
    let client = crate::egress::async_client()
        .map_err(|e| ClientError::Http(format!("egress client construction failed: {e}")))?;
    let mut custom_headers = HashMap::with_capacity(headers.len());
    for (name, value) in headers {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|e| ClientError::Http(format!("invalid header name {name:?}: {e}")))?;
        let header_value = HeaderValue::from_str(value)
            .map_err(|e| ClientError::Http(format!("invalid header value for {name:?}: {e}")))?;
        custom_headers.insert(header_name, header_value);
    }
    let config = StreamableHttpClientTransportConfig::with_uri(url).custom_headers(custom_headers);
    Ok(StreamableHttpClientTransport::with_client(client, config))
}

/// Run one rmcp client lifecycle on a freshly built transport. The kill
/// handle is published before the handshake so deadline expiry / cancel
/// teardown can abort a parked connect.
async fn serve_live<T, E, A>(
    transport: T,
    is_http: bool,
    kill_slot: &KillSlot,
) -> Result<LiveClient, ClientError>
where
    T: IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let token = CancellationToken::new();
    kill_slot.publish(TransportKill::Cancel(token.clone()));
    let client_config = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("toptopduck-gateway", env!("CARGO_PKG_VERSION")),
    );
    let service = serve_client_with_lifecycle_and_ct(
        client_config,
        transport,
        lifecycle_mode(),
        token.clone(),
    )
    .await
    .map_err(|e| map_init_error(e, is_http))?;
    Ok(LiveClient {
        service,
        token,
        is_http,
    })
}

/// A connected stdio MCP client (ADR-0076, issue #301 C1; rmcp core since
/// #1867). Owns the rmcp session; dropping it cancels the service, which
/// terminates the child's process tree.
pub struct StdioClient {
    inner: LiveClient,
}

impl StdioClient {
    /// Spawn the configured stdio server, negotiate the MCP lifecycle, and
    /// return the connected client. `secrets` are the keychain-resolved
    /// `(env_key, value)` pairs injected into the child env alongside
    /// [`McpServerConfig::env`].
    pub async fn connect_with_kill(
        config: &McpServerConfig,
        secrets: &[SecretEnv],
        tool_output_dir: Option<&str>,
        kill_slot: &KillSlot,
    ) -> Result<Self, ClientError> {
        let transport = stdio_transport(config, secrets, tool_output_dir)?;
        let inner = serve_live(transport, false, kill_slot).await?;
        Ok(Self { inner })
    }

    pub fn kill_handle(&self) -> TransportKill {
        self.inner.kill_handle()
    }

    pub fn negotiated_protocol_version(&self) -> Option<String> {
        self.inner.negotiated_protocol_version()
    }

    fn live(&mut self) -> Result<&mut LiveClient, ClientError> {
        Ok(&mut self.inner)
    }
}

impl McpClient for StdioClient {
    async fn list_tools(&mut self, server: &str) -> Result<Vec<Value>, ClientError> {
        self.live()?.list_tools(server).await
    }

    async fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, ClientError> {
        self.live()?.call(name, arguments).await
    }
}

/// A connected Streamable HTTP MCP client (ADR-0166; rmcp core since #1867).
pub struct HttpClient {
    inner: Option<LiveClient>,
    #[cfg(test)]
    url: String,
}

impl HttpClient {
    /// Connect to the HTTP endpoint and negotiate the MCP lifecycle.
    pub async fn connect(
        url: &str,
        headers: &BTreeMap<String, String>,
    ) -> Result<Self, ClientError> {
        Self::connect_with_kill(url, headers, &empty_kill_slot()).await
    }

    /// [`Self::connect`] with a [`KillSlot`] (issue #889).
    pub async fn connect_with_kill(
        url: &str,
        headers: &BTreeMap<String, String>,
        kill_slot: &KillSlot,
    ) -> Result<Self, ClientError> {
        let transport = http_transport(url, headers)?;
        let inner = serve_live(transport, true, kill_slot).await?;
        Ok(Self {
            inner: Some(inner),
            #[cfg(test)]
            url: url.to_string(),
        })
    }

    /// Test-only: an unconnected stand-in whose calls fail with an HTTP
    /// transport error. The aggregator's catalog / resolve paths never touch
    /// the transport; routing against this client exercises the failure shape.
    #[cfg(test)]
    pub(crate) fn unreachable_for_test(url: &str) -> Self {
        Self {
            inner: None,
            url: url.to_string(),
        }
    }

    pub fn kill_handle(&self) -> TransportKill {
        self.inner
            .as_ref()
            .map(LiveClient::kill_handle)
            .unwrap_or(TransportKill::Http)
    }

    pub fn negotiated_protocol_version(&self) -> Option<String> {
        self.inner
            .as_ref()
            .and_then(LiveClient::negotiated_protocol_version)
    }

    fn unreachable_error(&self) -> ClientError {
        #[cfg(test)]
        {
            ClientError::Http(format!(
                "HTTP transport error: nothing listens at {}",
                self.url
            ))
        }
        #[cfg(not(test))]
        {
            ClientError::ServerClosed
        }
    }

    fn live(&mut self) -> Result<&mut LiveClient, ClientError> {
        if self.inner.is_none() {
            return Err(self.unreachable_error());
        }
        Ok(self.inner.as_mut().expect("checked live"))
    }
}

impl McpClient for HttpClient {
    async fn list_tools(&mut self, server: &str) -> Result<Vec<Value>, ClientError> {
        self.live()?.list_tools(server).await
    }

    async fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, ClientError> {
        self.live()?.call(name, arguments).await
    }
}

// ---------------------------------------------------------------------------
// Dispatcher
// ---------------------------------------------------------------------------

/// The connected MCP client for one server, specialized by transport. The
/// aggregator holds one [`TransportClient`] per connected server; the
/// [`McpClient`] trait methods dispatch to the concrete transport client.
pub enum TransportClient {
    Stdio(StdioClient),
    Http(HttpClient),
}

impl TransportClient {
    /// The cross-thread kill handle for the concrete transport (issue #889).
    pub fn kill_handle(&self) -> TransportKill {
        match self {
            Self::Stdio(c) => c.kill_handle(),
            Self::Http(c) => c.kill_handle(),
        }
    }

    pub fn negotiated_protocol_version(&self) -> Option<String> {
        match self {
            Self::Stdio(c) => c.negotiated_protocol_version(),
            Self::Http(c) => c.negotiated_protocol_version(),
        }
    }
}

impl McpClient for TransportClient {
    async fn list_tools(&mut self, server: &str) -> Result<Vec<Value>, ClientError> {
        match self {
            Self::Stdio(c) => c.list_tools(server).await,
            Self::Http(c) => c.list_tools(server).await,
        }
    }

    async fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, ClientError> {
        match self {
            Self::Stdio(c) => c.call(name, arguments).await,
            Self::Http(c) => c.call(name, arguments).await,
        }
    }
}

/// Connect to a configured MCP server, dispatching to the transport-specific
/// client. No kill slot; the aggregator and probe deadline paths use
/// [`connect_transport_with_kill`].
pub async fn connect_transport(
    config: &McpServerConfig,
    secrets: &[SecretEnv],
    header_secrets: &[SecretEnv],
    tool_output_dir: Option<&str>,
) -> Result<TransportClient, ClientError> {
    connect_transport_with_kill(
        config,
        secrets,
        header_secrets,
        tool_output_dir,
        &empty_kill_slot(),
    )
    .await
}

/// [`connect_transport`] with a [`KillSlot`] the caller reads on deadline
/// expiry (issue #889): the rmcp lifecycle token is published before the
/// handshake, so expiry aborts a parked connect too.
///
/// `header_secrets` are the keychain-resolved `(header_name, value)` pairs
/// (issue #901), merged over the transport's configured non-secret `headers`
/// at this one composition point.
pub async fn connect_transport_with_kill(
    config: &McpServerConfig,
    secrets: &[SecretEnv],
    header_secrets: &[SecretEnv],
    tool_output_dir: Option<&str>,
    kill_slot: &KillSlot,
) -> Result<TransportClient, ClientError> {
    match &config.transport {
        McpTransport::Stdio { .. } => {
            StdioClient::connect_with_kill(config, secrets, tool_output_dir, kill_slot)
                .await
                .map(TransportClient::Stdio)
        }
        McpTransport::Http { url, headers } => {
            HttpClient::connect_with_kill(url, &merged_headers(headers, header_secrets), kill_slot)
                .await
                .map(TransportClient::Http)
        }
    }
}

/// Merge a transport's configured non-secret headers with its keychain
/// resolved secret values (issue #901).
fn merged_headers(
    configured: &BTreeMap<String, String>,
    secrets: &[SecretEnv],
) -> BTreeMap<String, String> {
    let mut merged = configured.clone();
    merged.extend(secrets.iter().cloned());
    merged
}

/// The short label for a transport in an error message (`"stdio"` / `"http"`).
fn transport_label(t: &McpTransport) -> String {
    match t {
        McpTransport::Stdio { .. } => "stdio",
        McpTransport::Http { .. } => "http",
    }
    .to_string()
}

/// Whether a transport error message names a closed connection / EOF (the
/// dead-server shape the aggregator latches on as [`ClientError::ServerClosed`]).
fn is_closed_transport_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    [
        "closed",
        "early eof",
        "unexpected eof",
        "broken pipe",
        "end of file",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn json_framing_error(e: serde_json::Error) -> ClientError {
    ClientError::Framing(io::Error::new(io::ErrorKind::InvalidData, e))
}

fn error_data_value(data: &rmcp::model::ErrorData) -> Value {
    match serde_json::to_value(data) {
        Ok(value) => value,
        Err(e) => {
            log::warn!(
                target: "toptopduck::mcp",
                "failed to serialize MCP error data ({e}); falling back to its text form"
            );
            Value::String(data.to_string())
        }
    }
}

/// Map one transport-error message onto the closed-connection / HTTP / generic
/// vocabulary shared by the initialize and post-handshake error paths.
fn classify_transport_message(msg: String, is_http: bool) -> ClientError {
    if is_closed_transport_message(&msg) {
        ClientError::ServerClosed
    } else if is_http {
        ClientError::Http(msg)
    } else {
        ClientError::Transport(msg)
    }
}

/// Map an rmcp post-handshake service error onto the gateway's [`ClientError`].
fn map_service_error(e: ServiceError, is_http: bool) -> ClientError {
    match e {
        ServiceError::McpError(data) => ClientError::ServerError(error_data_value(&data)),
        ServiceError::TransportClosed | ServiceError::Cancelled { .. } => ClientError::ServerClosed,
        ServiceError::TransportSend(err) => classify_transport_message(err.to_string(), is_http),
        other => ClientError::Transport(other.to_string()),
    }
}

/// Map an rmcp initialize/lifecycle error onto the gateway's [`ClientError`].
fn map_init_error(e: ClientInitializeError, is_http: bool) -> ClientError {
    match e {
        ClientInitializeError::Cancelled => ClientError::ServerClosed,
        ClientInitializeError::ConnectionClosed(msg) => {
            ClientError::Framing(io::Error::new(io::ErrorKind::UnexpectedEof, msg))
        }
        ClientInitializeError::JsonRpcError(data) => {
            ClientError::ServerError(error_data_value(&data))
        }
        ClientInitializeError::TransportError { error, .. } => {
            classify_transport_message(error.to_string(), is_http)
        }
        ClientInitializeError::LegacyFallbackFailed { discover, fallback } => {
            let mapped = map_init_error(*fallback, is_http);
            log::warn!(
                target: "toptopduck::mcp",
                "server/discover probe failed ({discover}); the legacy initialize fallback \
                 failed too (its error is returned)"
            );
            mapped
        }
        other => {
            if is_http {
                ClientError::Http(other.to_string())
            } else {
                ClientError::Transport(other.to_string())
            }
        }
    }
}

/// A client-side failure: a bad transport, a spawn fault, a wire error, or a
/// server-reported JSON-RPC error. The gateway maps these to a tool-level
/// error the agent self-corrects from (ADR-0077) plus a trace entry.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("unsupported transport: {0}")]
    UnsupportedTransport(String),
    #[error("failed to spawn MCP server: {0}")]
    Spawn(#[from] std::io::Error),
    // No `#[from]`: would conflict with `Spawn`'s `#[from] std::io::Error`.
    #[error("framing error on the server transport: {0}")]
    Framing(std::io::Error),
    #[error("server closed the connection before responding")]
    ServerClosed,
    #[error("server returned a JSON-RPC error: {0}")]
    ServerError(Value),
    #[error("HTTP transport error: {0}")]
    Http(String),
    #[error("MCP transport error: {0}")]
    Transport(String),
    /// The per-call deadline expired (issue #889): `server` names the
    /// configured server, `call` the protocol step that hung
    /// (`connect (initialize/tools/list)` for the connect phase -- one
    /// shared budget, issue #892 -- or the `tools/call` tool name), and
    /// `timeout_ms` the effective budget. The transport was terminated --
    /// subsequent calls to this server fail fast for the rest of the turn.
    #[error("MCP server `{server}` {call} timed out after {timeout_ms}ms; the server is unavailable for the rest of the turn")]
    Timeout {
        server: String,
        call: String,
        timeout_ms: u64,
    },
    /// The `tools/list` traversal tripped the page cap (issue #900).
    #[error("MCP server `{server}` tools/list still returned a cursor after {} pages (the page cap, {} tools folded); the server is not mounted -- no partial catalog", TOOLS_LIST_PAGE_CAP, tools)]
    PageCap { server: String, tools: usize },
    /// The `tools/list` traversal tripped the tool cap (issue #900).
    #[error("MCP server `{server}` tools/list folded {tools} tools (the tool cap is {}), on page {pages}, still paging; the server is not mounted -- no partial catalog", TOOLS_LIST_TOOL_CAP)]
    ToolCap {
        server: String,
        pages: usize,
        tools: usize,
    },
}
