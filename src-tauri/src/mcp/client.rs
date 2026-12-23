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
use rmcp::transport::auth::{AuthClient, AuthError};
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
use crate::mcp::oauth::{self, AuthFailure, SecretStore};

/// The `tools/list` pagination guardrails (issue #900): at most
/// [`TOOLS_LIST_PAGE_CAP`] pages, and no further page is fetched once the
/// folded count reaches [`TOOLS_LIST_TOOL_CAP`] while a cursor remains.
const TOOLS_LIST_PAGE_CAP: usize = 32;
const TOOLS_LIST_TOOL_CAP: usize = 2048;

/// How long the deadline side waits after the kill for the call to unwind
/// before dropping it (issue #889 review). The kill unwinds a
/// stdio child and an rmcp session immediately (the lifecycle cancellation
/// closes the transport) -- but shapes the kill cannot reach (a wrapper stdio shim
/// whose grandchild inherits the stdout pipe) would otherwise park the call
/// forever, and waiting for it would re-wedge the turn on the join, the
/// exact state this deadline exists to close. Dropping the call (and with
/// it, at the caller's frame, the transport whose `Drop` re-kills
/// idempotently) trades one transport for a bounded turn.
const KILL_JOIN_GRACE: Duration = Duration::from_secs(5);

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
/// companion and the sign-in flow's transport cycle). Callable from plain
/// threads, unlike the async-context-only `tokio::spawn`.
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

/// The shared handle form a connect publishes its kill handle into.
pub type KillSlot = Arc<ConnectKill>;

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
    oauth_ctx: Option<oauth::OAuthBinding>,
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

impl LiveClient {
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
                .map_err(|e| map_service_error(e, self.is_http, self.oauth_ctx.as_ref()))?;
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
            .map_err(|e| map_service_error(e, self.is_http, self.oauth_ctx.as_ref()))?;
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

/// Convert configured header pairs into the rmcp `custom_headers` map.
fn custom_headers(
    headers: &BTreeMap<String, String>,
) -> Result<HashMap<HeaderName, HeaderValue>, ClientError> {
    let mut custom_headers = HashMap::with_capacity(headers.len());
    for (name, value) in headers {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|e| ClientError::Http(format!("invalid header name {name:?}: {e}")))?;
        let header_value = HeaderValue::from_str(value)
            .map_err(|e| ClientError::Http(format!("invalid header value for {name:?}: {e}")))?;
        custom_headers.insert(header_name, header_value);
    }
    Ok(custom_headers)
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
    let config =
        StreamableHttpClientTransportConfig::with_uri(url).custom_headers(custom_headers(headers)?);
    Ok(StreamableHttpClientTransport::with_client(client, config))
}

/// Build the OAuth-aware Streamable HTTP transport: the SDK's `AuthClient`
/// supplies the bearer token from the keychain-backed manager and reacts to a
/// 401 by refreshing once before surfacing the challenge. The transport
/// itself adds no static `Authorization` header (mutual exclusion).
async fn http_transport_oauth(
    headers: &BTreeMap<String, String>,
    binding: &oauth::OAuthBinding,
) -> Result<StreamableHttpClientTransport<AuthClient<reqwest::Client>>, ClientError> {
    let url = binding.server_url();
    let client = crate::egress::async_client()
        .map_err(|e| ClientError::Http(format!("egress client construction failed: {e}")))?;
    let manager = oauth::build_authorization_manager(binding)
        .await
        .map_err(|e| ClientError::OAuth(oauth::sanitize_auth_error(&e)))?;
    let config =
        StreamableHttpClientTransportConfig::with_uri(url).custom_headers(custom_headers(headers)?);
    Ok(StreamableHttpClientTransport::with_client(
        AuthClient::new(client, manager),
        config,
    ))
}

/// Run one rmcp client lifecycle on a freshly built transport. The kill
/// handle is published before the handshake so deadline expiry / cancel
/// teardown can abort a parked connect.
async fn serve_live<T, E, A>(
    transport: T,
    is_http: bool,
    kill_slot: &KillSlot,
    oauth_ctx: Option<&oauth::OAuthBinding>,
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
    .map_err(|e| map_init_error(e, is_http, oauth_ctx))?;
    Ok(LiveClient {
        service,
        token,
        is_http,
        oauth_ctx: oauth_ctx.cloned(),
    })
}

/// A connected MCP client (stdio or Streamable HTTP). Owns the rmcp session;
/// dropping it cancels the service, which terminates a stdio child's process
/// tree. `None` is the test-only unreachable stand-in.
pub struct TransportClient {
    inner: Option<LiveClient>,
    #[cfg(test)]
    url: String,
}

impl TransportClient {
    /// Spawn the configured stdio server, negotiate the MCP lifecycle, and
    /// return the connected client.
    async fn connect_stdio(
        config: &McpServerConfig,
        secrets: &[SecretEnv],
        tool_output_dir: Option<&str>,
        kill_slot: &KillSlot,
    ) -> Result<Self, ClientError> {
        let transport = stdio_transport(config, secrets, tool_output_dir)?;
        let inner = serve_live(transport, false, kill_slot, None).await?;
        Ok(Self {
            inner: Some(inner),
            #[cfg(test)]
            url: String::new(),
        })
    }

    /// Connect to the HTTP endpoint and negotiate the MCP lifecycle. With an
    /// OAuth binding the transport is the SDK's `AuthClient` (bearer from the
    /// keychain record + automatic refresh); without one the plain transport
    /// carries the configured headers only (static-auth path).
    async fn connect_http(
        url: &str,
        headers: &BTreeMap<String, String>,
        kill_slot: &KillSlot,
        oauth_ctx: Option<&oauth::OAuthBinding>,
    ) -> Result<Self, ClientError> {
        let inner = match oauth_ctx {
            Some(ctx) => {
                let transport = http_transport_oauth(headers, ctx).await?;
                serve_live(transport, true, kill_slot, Some(ctx)).await?
            }
            None => {
                let transport = http_transport(url, headers)?;
                serve_live(transport, true, kill_slot, None).await?
            }
        };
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

    /// The cross-thread kill handle for the live transport (issue #889).
    pub fn kill_handle(&self) -> TransportKill {
        self.inner
            .as_ref()
            .map(LiveClient::kill_handle)
            .unwrap_or(TransportKill::Http)
    }

    /// The server's negotiated MCP protocol version (`None` before the
    /// handshake returned or for the test-only stand-in).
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

impl McpClient for TransportClient {
    async fn list_tools(&mut self, server: &str) -> Result<Vec<Value>, ClientError> {
        self.live()?.list_tools(server).await
    }

    async fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, ClientError> {
        self.live()?.call(name, arguments).await
    }
}

/// Everything a connect needs besides the server config. `Default` covers the
/// plain case (no secrets, no tool-output dir, no kill slot, no OAuth store).
#[derive(Default)]
pub struct ConnectRequest {
    /// Keychain-resolved env values injected into a stdio child's env.
    pub secrets: Vec<SecretEnv>,
    /// Keychain-resolved header values merged onto an HTTP transport's headers.
    pub header_secrets: Vec<SecretEnv>,
    /// Session tool-output directory (`TOPTOPDUCK_TOOL_OUTPUT_DIR`, stdio only).
    pub tool_output_dir: Option<String>,
    /// Deadline-side kill slot the connect publishes its handle into (issue
    /// #889). `None` uses a private unfilled slot.
    pub kill_slot: Option<KillSlot>,
    /// Optional OAuth secret store: Streamable HTTP servers without a static
    /// `Authorization` header connect through the SDK's `AuthClient`
    /// (ADR-0166 Decision 4). `None` keeps the plain static path.
    pub oauth_store: Option<Arc<dyn SecretStore>>,
}

/// The one connect entry for a configured MCP server. Dispatches on the
/// configured transport; for Streamable HTTP without a static `Authorization`
/// header and with an OAuth store, connects through the SDK's `AuthClient`
/// (a static header and OAuth are mutually exclusive, so the static face wins
/// and OAuth is never attempted for it).
pub async fn connect_transport(
    config: &McpServerConfig,
    request: &ConnectRequest,
) -> Result<TransportClient, ClientError> {
    let kill_slot = request.kill_slot.clone().unwrap_or_default();
    match &config.transport {
        McpTransport::Stdio { .. } => {
            TransportClient::connect_stdio(
                config,
                &request.secrets,
                request.tool_output_dir.as_deref(),
                &kill_slot,
            )
            .await
        }
        McpTransport::Http { url, headers } => {
            let merged = merged_headers(headers, &request.header_secrets);
            // Decide from the CONFIG (header + keychain header names), not the
            // resolved values: a declared keychain `Authorization` whose secret
            // is missing/read-failed stays a static-auth server (probe/list use
            // the same rule), never silently flipping to OAuth.
            let oauth_ctx = match &request.oauth_store {
                Some(store) => match oauth::McpAuthMode::of(config) {
                    oauth::McpAuthMode::Oauth(url) => Some(oauth::OAuthBinding::new(
                        Arc::clone(store),
                        config.id.clone(),
                        url.to_string(),
                    )),
                    oauth::McpAuthMode::Static | oauth::McpAuthMode::NotApplicable => None,
                },
                None => None,
            };
            TransportClient::connect_http(url, &merged, &kill_slot, oauth_ctx.as_ref()).await
        }
    }
}

/// Connect + negotiate the lifecycle + list tools under one deadline, with the
/// deadline -> kill -> grace-reap protocol shared by the turn gateway and the
/// settings probe (issue #889 / #892 / #1878).
///
/// Synchronous: drives the async connect on the transport runtime through
/// [`block_on`], so an async caller (the probe) wraps it in `spawn_blocking`.
/// `request.kill_slot` being `Some` reuses the caller's pre-registered slot
/// (the aggregator's cancel-teardown watcher expires it mid-handshake);
/// `None` mints a private slot. Expiry is normalized to
/// [`ClientError::Timeout`] for the connect phase.
pub(crate) fn connect_bounded(
    config: &McpServerConfig,
    mut request: ConnectRequest,
    timeout: Duration,
) -> Result<(TransportClient, Vec<Value>), ClientError> {
    let kill_slot = request.kill_slot.clone().unwrap_or_default();
    request.kill_slot = Some(Arc::clone(&kill_slot));
    let outcome = block_on(with_deadline(timeout, move || kill_slot.expire(), async {
        let mut client = connect_transport(config, &request).await?;
        let tools = client.list_tools(&config.display_name).await?;
        Ok::<(TransportClient, Vec<Value>), ClientError>((client, tools))
    }));
    match outcome {
        Some(result) => result,
        None => Err(ClientError::Timeout {
            server: config.display_name.clone(),
            call: "connect (initialize/tools/list)".into(),
            timeout_ms: timeout.as_millis() as u64,
        }),
    }
}

/// Race `fut` against `timeout` and enforce the per-call deadline natively
/// (issue #889; async since #1457, ADR-0139). The transports are async reads
/// with no per-call deadline of their own; this wrapper races the call
/// against `tokio::time::timeout`. On expiry `kill` terminates the
/// transport, which USUALLY makes the parked read complete -- but a
/// kill-resistant server shape (a wrapper stdio shim whose grandchild
/// inherits the stdout pipe) can outlive the kill, and waiting for such a call forever
/// would re-wedge the turn. So after the kill the face waits
/// [`KILL_JOIN_GRACE`] for the same future to complete and then DROPS it:
/// a dropped future releases its borrow -- on the call face the caller
/// keeps its client, on the connect face the client dies with the future --
/// and the transport's `Drop` (the rmcp lifecycle cancellation / stdio tree
/// kill) re-kills idempotently -- the retired worker-thread design instead
/// leaked a parked thread + transport, a shape the async face cannot
/// reproduce. A result that lands inside the grace is discarded -- an
/// in-flight response is invalidated by the kill (deadline-abort
/// convention, see the aggregator's `route`). A
/// panic inside the call propagates inline to the bridging thread (the
/// retired design caught it on a worker and resumed it here; one thread
/// fewer, the same propagation semantics).
pub(crate) async fn with_deadline<T>(
    timeout: Duration,
    kill: impl FnOnce(),
    fut: impl Future<Output = T>,
) -> Option<T> {
    with_deadline_in(timeout, KILL_JOIN_GRACE, kill, fut).await
}

/// The test seam under [`with_deadline`] (#1457 review): the grace bound
/// is injectable so the unwind stage's own semantics -- the bound exists,
/// an in-grace result is discarded, a kill-resistant call drops at the
/// bound -- can be pinned without sleeping the production 5 s.
async fn with_deadline_in<T>(
    timeout: Duration,
    grace: Duration,
    kill: impl FnOnce(),
    fut: impl Future<Output = T>,
) -> Option<T> {
    // `pin!` + `as_mut` so the budget-stage timeout consumes only a
    // reborrow: on expiry the future itself survives (Pin's drop does not
    // drop the pointee) and the grace stage re-awaits the SAME call.
    let mut fut = std::pin::pin!(fut);
    match tokio::time::timeout(timeout, fut.as_mut()).await {
        Ok(value) => Some(value),
        Err(_expired) => {
            kill();
            // Bounded unwind wait: a kill that lands completes the call well
            // inside the grace (the lifecycle cancellation closes the
            // transport and unblocks the read); one that cannot land leaves
            // it parked, and dropping it beats re-wedging the turn.
            match tokio::time::timeout(grace, fut).await {
                Ok(_) => None,
                Err(_) => {
                    log::warn!(
                        target: "toptopduck::mcp",
                        "deadline kill failed to unwind the MCP call within \
                         {grace:?}; dropping the call and its transport \
                         (a server shape defeated the kill)"
                    );
                    None
                }
            }
        }
    }
}

/// Merge a transport's configured non-secret headers with its keychain
/// resolved secret values (issue #901).
pub(crate) fn merged_headers(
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

fn find_auth_error_in_chain<'a>(
    mut current: Option<&'a (dyn std::error::Error + 'static)>,
) -> Option<&'a AuthError> {
    while let Some(error) = current {
        if let Some(auth) = error.downcast_ref::<AuthError>() {
            return Some(auth);
        }
        current = error.source();
    }
    None
}

fn boxed_auth_error<'a>(
    error: &'a (dyn std::error::Error + Send + Sync + 'static),
) -> Option<&'a AuthError> {
    let source: &(dyn std::error::Error + 'static) = error;
    find_auth_error_in_chain(Some(source))
}

fn init_error_auth_error(e: &ClientInitializeError) -> Option<&AuthError> {
    match e {
        ClientInitializeError::TransportError { error, .. } => {
            boxed_auth_error(error.error.as_ref())
        }
        ClientInitializeError::LegacyFallbackFailed { fallback, .. } => {
            init_error_auth_error(fallback)
        }
        _ => None,
    }
}

/// Turn an OAuth verdict into the typed [`ClientError`] when the connect had
/// an OAuth context. `None` leaves the existing static-transport mapping.
fn oauth_failure(
    oauth_ctx: Option<&oauth::OAuthBinding>,
    challenge: Option<&str>,
    auth_error: Option<&AuthError>,
) -> Option<ClientError> {
    let binding = oauth_ctx?;
    match oauth::classify_auth_failure(binding, challenge, auth_error) {
        Some(AuthFailure::Required(status)) => Some(ClientError::AuthorizationRequired { status }),
        Some(AuthFailure::Other(message)) => Some(ClientError::OAuth(message)),
        None => None,
    }
}

/// Map an rmcp post-handshake service error onto the gateway's [`ClientError`].
fn map_service_error(
    e: ServiceError,
    is_http: bool,
    oauth_ctx: Option<&oauth::OAuthBinding>,
) -> ClientError {
    if oauth_ctx.is_some() {
        let challenge = e.auth_challenge();
        let auth_error = match &e {
            ServiceError::TransportSend(err) => boxed_auth_error(err.error.as_ref()),
            _ => None,
        };
        if let Some(mapped) = oauth_failure(oauth_ctx, challenge, auth_error) {
            return mapped;
        }
    }
    match e {
        ServiceError::McpError(data) => ClientError::ServerError(error_data_value(&data)),
        ServiceError::TransportClosed | ServiceError::Cancelled { .. } => ClientError::ServerClosed,
        ServiceError::TransportSend(err) => classify_transport_message(err.to_string(), is_http),
        other => ClientError::Transport(other.to_string()),
    }
}

/// Map an rmcp initialize/lifecycle error onto the gateway's [`ClientError`].
fn map_init_error(
    e: ClientInitializeError,
    is_http: bool,
    oauth_ctx: Option<&oauth::OAuthBinding>,
) -> ClientError {
    if oauth_ctx.is_some() {
        let challenge = e.auth_challenge();
        if let Some(mapped) = oauth_failure(oauth_ctx, challenge, init_error_auth_error(&e)) {
            return mapped;
        }
    }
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
            let mapped = map_init_error(*fallback, is_http, oauth_ctx);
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
    /// The server requires OAuth authorization (issue #1868). Carries the
    /// typed reason so the probe result / settings row can render it.
    #[error("MCP server authorization required ({status}); open Settings -> MCP Servers and click Sign in")]
    AuthorizationRequired { status: oauth::McpAuthStatus },
    /// A non-authorization OAuth fault (sanitized message; never a token).
    #[error("MCP OAuth error: {0}")]
    OAuth(String),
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

#[cfg(test)]
mod tests {
    use super::*;

    // --- with_deadline grace stage (#1457 review) ------------------------------

    /// A kill that lands on nothing (the kill-resistant wrapper shape)
    /// must still end the call: the grace bound drops it, not never. The
    /// drive sits on a worker behind a bounded receive -- under a
    /// deleted-grace mutation the failure shape is a park, which must
    /// land as a red at the bound, not a hung suite.
    #[test]
    fn with_deadline_drops_a_kill_resistant_call_at_the_grace_bound() {
        let (tx, rx) = std::sync::mpsc::channel::<Option<()>>();
        let start = std::time::Instant::now();
        std::thread::spawn(move || {
            let outcome = block_on(with_deadline_in(
                Duration::from_millis(20),
                Duration::from_millis(80),
                || {},
                std::future::pending::<()>(),
            ));
            let _ = tx.send(outcome);
        });
        let outcome = rx.recv_timeout(Duration::from_secs(2)).expect(
            "the grace bound dropped the parked call (a park past 2s is the grace stage gone)",
        );
        assert!(outcome.is_none(), "the grace bound drops the parked call");
        assert!(
            start.elapsed() >= Duration::from_millis(80),
            "the drop waited out the grace, not an instant return"
        );
    }

    /// A call the kill releases but which completes inside the grace is
    /// discarded -- an in-flight response is invalidated by the kill (the
    /// deadline-abort convention `route` records).
    #[test]
    fn with_deadline_discards_a_call_that_lands_inside_the_grace() {
        let released = std::sync::Arc::new(tokio::sync::Notify::new());
        let released_for_kill = std::sync::Arc::clone(&released);
        let outcome = block_on(with_deadline_in(
            Duration::from_millis(20),
            Duration::from_secs(2),
            move || released_for_kill.notify_one(),
            async move {
                released.notified().await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                "landed"
            },
        ));
        assert!(
            outcome.is_none(),
            "an in-grace result is discarded, not returned"
        );
    }

    /// A call that lands inside the budget passes through untouched -- the
    /// kill must not even fire.
    #[test]
    fn with_deadline_returns_a_call_that_lands_inside_the_budget() {
        let outcome = block_on(with_deadline_in(
            Duration::from_secs(5),
            Duration::from_millis(50),
            || panic!("the kill must not fire inside the budget"),
            async { "landed" },
        ));
        assert_eq!(outcome, Some("landed"));
    }

    /// A panicking call propagates inline through the bridge (the retired
    /// worker caught and resumed it; the async face must keep the same
    /// propagation).
    #[test]
    fn with_deadline_propagates_a_call_panic_inline() {
        let result = std::panic::catch_unwind(|| {
            block_on(with_deadline_in(
                Duration::from_secs(5),
                Duration::from_millis(50),
                || {},
                async { panic!("the server call panicked") },
            ))
        });
        let payload = result.expect_err("the panic crosses the block_on boundary");
        assert_eq!(
            payload.downcast_ref::<&str>(),
            Some(&"the server call panicked"),
        );
    }

    // --- merged_headers (issue #901 / #1880) ---------------------------------

    #[test]
    fn merged_headers_keychain_secrets_override_static_headers() {
        let configured = BTreeMap::from([
            ("X-Client".into(), "static".into()),
            ("Authorization".into(), "Bearer static".into()),
        ]);
        let secrets = vec![
            ("X-API-Key".to_string(), "secret-key".to_string()),
            ("Authorization".to_string(), "Bearer secret".to_string()),
        ];
        let merged = merged_headers(&configured, &secrets);
        assert_eq!(merged.get("X-Client").map(String::as_str), Some("static"));
        assert_eq!(
            merged.get("X-API-Key").map(String::as_str),
            Some("secret-key")
        );
        assert_eq!(
            merged.get("Authorization").map(String::as_str),
            Some("Bearer secret"),
            "a keychain secret overrides the static header of the same name"
        );
    }
}
