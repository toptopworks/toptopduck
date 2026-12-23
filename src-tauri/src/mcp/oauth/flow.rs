//! The explicit OAuth sign-in flow (ADR-0166 Decision 4): a loopback
//! callback listener that exists only for one authorization attempt, the
//! system-browser hand-off, and the token exchange through rmcp's
//! `AuthorizationSession`.
//!
//! Fixed port preference: `127.0.0.1:47821` with path `/oauth/callback`. If
//! that port is taken, an ephemeral port is used instead; the redirect URI
//! changes, so no stored client registration can be reused and the flow
//! dynamically registers a new client for the new redirect URI.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession, InMemoryStateStore,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::mcp::config::McpServerId;
use crate::mcp::oauth::http::EgressOAuthHttpClient;
use crate::mcp::oauth::record::{
    load_record, update_record, KeychainCredentialStore, McpOAuthRecord, SecretStore,
    StoredOAuthClient,
};
use crate::mcp::oauth::sanitize_auth_error;

/// Preferred loopback callback port (ADR-0166 Decision 4).
pub(crate) const OAUTH_CALLBACK_PORT: u16 = 47821;
/// Callback path served by the loopback listener.
pub(crate) const OAUTH_CALLBACK_PATH: &str = "/oauth/callback";
/// Abandoned sign-in attempts time out after ten minutes.
pub(crate) const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(600);
/// The dynamic-client-registration client name.
const OAUTH_CLIENT_NAME: &str = "toptopduck";

/// Opens the system browser for the authorization URL. Injected so tests can
/// simulate the browser without launching one.
pub trait BrowserOpener: Send + Sync {
    fn open(&self, url: &str) -> Result<(), String>;
}

/// Production opener: hands the URL to the OS default browser through the
/// Tauri opener plugin.
pub struct SystemBrowser;

impl BrowserOpener for SystemBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        tauri_plugin_opener::open_url(url, None::<&str>)
            .map_err(|e| format!("failed to open system browser: {e}"))
    }
}

/// Tunables for one sign-in attempt (production uses [`Default`]).
pub struct SignInOptions {
    pub opener: Arc<dyn BrowserOpener>,
    pub timeout: Duration,
    pub preferred_port: u16,
}

impl Default for SignInOptions {
    fn default() -> Self {
        Self {
            opener: Arc::new(SystemBrowser),
            timeout: SIGN_IN_TIMEOUT,
            preferred_port: OAUTH_CALLBACK_PORT,
        }
    }
}

/// Sign-in failures. Every variant is a fixed category or a sanitized detail
/// -- credentials and tokens never appear in these strings.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OAuthFlowError {
    #[error("OAuth sign-in is already in progress for this server")]
    AlreadyInProgress,
    #[error("OAuth sign-in was cancelled")]
    Cancelled,
    #[error("OAuth sign-in timed out waiting for the browser callback")]
    TimedOut,
    #[error("failed to start the OAuth callback listener: {0}")]
    Listener(String),
    #[error("failed to open the system browser: {0}")]
    Browser(String),
    #[error("OAuth discovery failed: {0}")]
    Discovery(String),
    #[error("OAuth client registration failed: {0}")]
    Registration(String),
    #[error("OAuth authorization failed: {0}")]
    Authorization(String),
    #[error("OAuth callback state did not match")]
    StateMismatch,
    #[error("OAuth callback issuer did not match")]
    IssuerMismatch,
    #[error("OAuth callback failed: {0}")]
    Callback(String),
    #[error("OAuth credential store failed: {0}")]
    Store(String),
}

// ---------------------------------------------------------------------------
// Active-flow registry (cancel support)
// ---------------------------------------------------------------------------

struct FlowRegistration {
    id: String,
    token: CancellationToken,
}

impl FlowRegistration {
    fn begin(id: &McpServerId) -> Result<Self, OAuthFlowError> {
        let map = active_flows();
        let mut map = map.lock().unwrap_or_else(|e| e.into_inner());
        if map.contains_key(id.as_str()) {
            return Err(OAuthFlowError::AlreadyInProgress);
        }
        let token = CancellationToken::new();
        map.insert(id.as_str().to_string(), token.clone());
        Ok(Self {
            id: id.as_str().to_string(),
            token,
        })
    }

    fn token(&self) -> CancellationToken {
        self.token.clone()
    }
}

impl Drop for FlowRegistration {
    fn drop(&mut self) {
        let map = active_flows();
        let mut map = map.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&self.id);
    }
}

fn active_flows() -> &'static StdMutex<std::collections::HashMap<String, CancellationToken>> {
    static FLOWS: OnceLock<StdMutex<std::collections::HashMap<String, CancellationToken>>> =
        OnceLock::new();
    FLOWS.get_or_init(|| StdMutex::new(std::collections::HashMap::new()))
}

/// Cancel an in-flight sign-in attempt for `id` (closes its loopback
/// listener). Idempotent; a no-op when nothing is active.
pub fn cancel_sign_in(id: &McpServerId) {
    let map = active_flows();
    let map = map.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(token) = map.get(id.as_str()) {
        token.cancel();
    }
}

// ---------------------------------------------------------------------------
// Loopback listener
// ---------------------------------------------------------------------------

/// Bind the callback listener: prefer `preferred_port` on `127.0.0.1`, fall
/// back to an ephemeral port when it is in use. Returns the listener and its
/// actual port; the redirect URI is `http://127.0.0.1:<port>` plus
/// [`OAUTH_CALLBACK_PATH`], composed by the caller (the changed URI is what
/// forces a fresh dynamic registration on fallback -- no stored client can
/// be reused).
async fn bind_callback_listener(preferred_port: u16) -> io::Result<(TcpListener, u16)> {
    let listener = match TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, preferred_port)).await {
        Ok(listener) => listener,
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?
        }
        Err(e) => return Err(e),
    };
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

async fn read_request_head(stream: &mut tokio::net::TcpStream) -> io::Result<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16 * 1024 {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

const CALLBACK_SUCCESS_HTML: &str =
    "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>Authorization complete</title></head><body>\
<h1>Authorization complete</h1>\
<p>You can close this window and return to TopTopDuck.</p>\
<hr><h1>授权完成</h1><p>可以关闭此窗口并返回应用。</p></body></html>";

const CALLBACK_FAILURE_HTML: &str =
    "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>Authorization failed</title></head><body>\
<h1>Authorization failed</h1>\
<p>Return to TopTopDuck and try signing in again.</p>\
<hr><h1>授权失败</h1><p>请返回应用并重试登录。</p></body></html>";

/// A transient accept failure (a browser's speculative preconnect reset, fd
/// exhaustion) must not kill an in-flight sign-in: the listener keeps
/// accepting until this many consecutive failures.
const MAX_CONSECUTIVE_ACCEPT_ERRORS: usize = 8;

/// Spawn the one-shot loopback listener task. The task accepts connections
/// until the callback path arrives (other paths get 404), forwards the
/// callback URL to the flow, waits for the exchange verdict, writes a static
/// result page (never echoing query parameters), then exits and closes the
/// socket. Cancellation drops the listener immediately.
fn spawn_listener_task(
    listener: TcpListener,
    port: u16,
    cancel: CancellationToken,
) -> (
    tokio::task::JoinHandle<()>,
    oneshot::Receiver<String>,
    oneshot::Sender<bool>,
) {
    let (url_tx, url_rx) = oneshot::channel::<String>();
    let (verdict_tx, verdict_rx) = oneshot::channel::<bool>();
    let task = tokio::spawn(async move {
        let mut url_tx = Some(url_tx);
        let mut verdict_rx = Some(verdict_rx);
        let mut accept_errors: usize = 0;
        loop {
            let accepted = tokio::select! {
                _ = cancel.cancelled() => break,
                res = listener.accept() => res,
            };
            let (mut stream, _) = match accepted {
                Ok(connection) => {
                    accept_errors = 0;
                    connection
                }
                Err(error) => {
                    accept_errors += 1;
                    if accept_errors >= MAX_CONSECUTIVE_ACCEPT_ERRORS {
                        log::warn!(
                            target: "toptopduck::mcp",
                            "MCP OAuth callback listener stopped after repeated accept errors: {error}"
                        );
                        break;
                    }
                    continue;
                }
            };
            let head =
                match tokio::time::timeout(Duration::from_secs(5), read_request_head(&mut stream))
                    .await
                {
                    Ok(Ok(head)) => head,
                    _ => continue,
                };
            let first_line = head.lines().next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let target = parts.next().unwrap_or("");
            let (path, query) = match target.split_once('?') {
                Some((path, query)) => (path, Some(query)),
                None => (target, None),
            };
            if method != "GET" || path != OAUTH_CALLBACK_PATH {
                write_http_response(
                    &mut stream,
                    "404 Not Found",
                    "text/plain; charset=utf-8",
                    "Not found",
                )
                .await;
                continue;
            }
            let callback_url = match query {
                Some(query) => format!("http://127.0.0.1:{port}{path}?{query}"),
                None => format!("http://127.0.0.1:{port}{path}"),
            };
            if let Some(tx) = url_tx.take() {
                let _ = tx.send(callback_url);
            }
            let ok = match verdict_rx.take() {
                Some(rx) => tokio::select! {
                    _ = cancel.cancelled() => false,
                    res = rx => res.unwrap_or(false),
                },
                None => false,
            };
            let body = if ok {
                CALLBACK_SUCCESS_HTML
            } else {
                CALLBACK_FAILURE_HTML
            };
            write_http_response(&mut stream, "200 OK", "text/html; charset=utf-8", body).await;
            break;
        }
    });
    (task, url_rx, verdict_tx)
}

// ---------------------------------------------------------------------------
// Challenge fetch (best-effort 401 WWW-Authenticate)
// ---------------------------------------------------------------------------

/// Probe the MCP endpoint once without credentials to read its 401 Bearer
/// challenge (the reactive discovery seed). Any failure returns `None`;
/// sign-in then falls back to well-known discovery.
async fn fetch_auth_challenge(
    server_url: &str,
    headers: &BTreeMap<String, String>,
) -> Option<String> {
    let client = crate::egress::async_client().ok()?;
    let mut request = client
        .post(server_url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::ACCEPT,
            "application/json, text/event-stream",
        );
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "toptopduck", "version": env!("CARGO_PKG_VERSION")}
        }
    });
    let response = tokio::time::timeout(Duration::from_secs(15), request.json(&body).send())
        .await
        .ok()?
        .ok()?;
    if response.status() != reqwest::StatusCode::UNAUTHORIZED {
        return None;
    }
    response
        .headers()
        .get(reqwest::header::WWW_AUTHENTICATE)?
        .to_str()
        .ok()
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// Sign-in flow
// ---------------------------------------------------------------------------

fn map_auth_error(stage: Stage, error: AuthError) -> OAuthFlowError {
    match stage {
        Stage::Discovery => OAuthFlowError::Discovery(sanitize_auth_error(&error)),
        Stage::Registration => OAuthFlowError::Registration(sanitize_auth_error(&error)),
        Stage::Authorization => OAuthFlowError::Authorization(sanitize_auth_error(&error)),
        Stage::Callback => match &error {
            AuthError::AuthorizationServerMismatch { .. }
            | AuthError::AuthorizationServerMissingIssuer { .. } => OAuthFlowError::IssuerMismatch,
            AuthError::InternalError(message)
                if message.contains("Authorization state not found") =>
            {
                OAuthFlowError::StateMismatch
            }
            _ => OAuthFlowError::Callback(sanitize_auth_error(&error)),
        },
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Discovery,
    Registration,
    Authorization,
    Callback,
}

fn persist_binding(
    store: &dyn SecretStore,
    server_id: &McpServerId,
    server_url: &str,
    metadata: &rmcp::transport::auth::AuthorizationMetadata,
    client: StoredOAuthClient,
) -> Result<(), OAuthFlowError> {
    let url = server_url.to_string();
    let metadata = metadata.clone();
    update_record(store, server_id, move |current| {
        // A record bound to a different URL belongs to an old grant: reset
        // it. A matching record keeps its credentials until the new token
        // exchange replaces them, unless the client registration itself
        // changed (e.g. the fallback port forced a new DCR client): those
        // credentials belong to the old client and must not linger.
        let mut record = match current {
            Some(record) if record.server_url == url => record,
            _ => McpOAuthRecord::default(),
        };
        let client_changed = record
            .client
            .as_ref()
            .is_some_and(|old| old.client_id != client.client_id);
        if client_changed {
            record.credentials = None;
            record.refresh_rejected = false;
        }
        record.server_url = url;
        record.metadata = Some(metadata);
        record.client = Some(client);
        Some(record)
    })
    .map_err(OAuthFlowError::Store)
}

/// Run one explicit sign-in attempt. On success a fresh grant is stored in
/// `mcp-<id>-oauth` and the caller reconnects.
pub async fn sign_in(
    store: Arc<dyn SecretStore>,
    server_id: &McpServerId,
    server_url: &str,
    headers: &BTreeMap<String, String>,
    options: SignInOptions,
) -> Result<(), OAuthFlowError> {
    let registration = FlowRegistration::begin(server_id)?;
    let cancel = registration.token();
    let base_url = Url::parse(server_url).map_err(|e| OAuthFlowError::Discovery(e.to_string()))?;
    let (listener, port) = bind_callback_listener(options.preferred_port)
        .await
        .map_err(|e| OAuthFlowError::Listener(e.to_string()))?;
    let redirect_uri = format!("http://127.0.0.1:{port}{OAUTH_CALLBACK_PATH}");

    let http_client = Arc::new(
        EgressOAuthHttpClient::new(&base_url).map_err(|e| map_auth_error(Stage::Discovery, e))?,
    );
    let mut manager = AuthorizationManager::new_with_oauth_http_client(base_url, http_client)
        .await
        .map_err(|e| map_auth_error(Stage::Discovery, e))?;
    manager.set_credential_store(KeychainCredentialStore::new(
        store.clone(),
        server_id.clone(),
        server_url.to_string(),
    ));
    manager.set_state_store(InMemoryStateStore::new());

    let challenge = fetch_auth_challenge(server_url, headers).await;
    let cached = load_record(store.as_ref(), server_id).map_err(OAuthFlowError::Store)?;
    let metadata = match manager
        .resolve_metadata_from_challenge(challenge.as_deref())
        .await
    {
        Ok(resolution) => resolution.metadata,
        Err(error) => match cached.as_ref().and_then(|r| r.metadata.clone()) {
            Some(metadata) => {
                log::warn!(
                    target: "toptopduck::mcp",
                    "MCP server {} OAuth discovery failed ({}); using cached metadata",
                    server_id,
                    sanitize_auth_error(&error)
                );
                metadata
            }
            None => return Err(map_auth_error(Stage::Discovery, error)),
        },
    };
    manager.set_metadata(metadata.clone());

    let stored_client = cached.as_ref().and_then(|record| {
        let same_server = record.metadata.as_ref().is_some_and(|cached_meta| {
            cached_meta.issuer == metadata.issuer
                && cached_meta.token_endpoint == metadata.token_endpoint
        });
        record
            .client
            .clone()
            .filter(|client| client.redirect_uri == redirect_uri && same_server)
    });

    let mut request =
        AuthorizationRequest::new(redirect_uri.clone()).with_client_name(OAUTH_CLIENT_NAME);
    if let Some(client) = &stored_client {
        request = request.with_preregistered_client(client.client_id.clone());
        if let Some(secret) = &client.client_secret {
            request = request.with_client_secret(secret.clone());
        }
    }
    let session = match AuthorizationSession::new(manager, request).await {
        Ok(session) => session,
        Err((_manager, error)) => {
            return Err(map_auth_error(Stage::Registration, error));
        }
    };
    let (client_id, _) = session
        .get_credentials()
        .await
        .map_err(|e| map_auth_error(Stage::Authorization, e))?;
    let client_secret = stored_client
        .as_ref()
        .filter(|c| c.client_id == client_id)
        .and_then(|c| c.client_secret.clone());
    persist_binding(
        store.as_ref(),
        server_id,
        server_url,
        &metadata,
        StoredOAuthClient {
            client_id,
            client_secret,
            redirect_uri,
        },
    )?;

    let auth_url = session.get_authorization_url().to_string();
    let (listener_task, mut url_rx, verdict_tx) =
        spawn_listener_task(listener, port, cancel.clone());

    if let Err(error) = options.opener.open(&auth_url) {
        listener_task.abort();
        return Err(OAuthFlowError::Browser(error));
    }

    let callback_url = tokio::select! {
        _ = cancel.cancelled() => {
            listener_task.abort();
            return Err(OAuthFlowError::Cancelled);
        }
        result = tokio::time::timeout(options.timeout, &mut url_rx) => match result {
            Err(_) => {
                listener_task.abort();
                return Err(OAuthFlowError::TimedOut);
            }
            Ok(Err(_)) => {
                listener_task.abort();
                // The listener died on its own (repeated accept errors), not
                // by user cancel: keep the cancelled verdict (the flow is
                // over either way) but leave a trace so the category is not
                // silently misread.
                log::warn!(
                    target: "toptopduck::mcp",
                    "MCP OAuth callback listener closed before the browser callback arrived"
                );
                return Err(OAuthFlowError::Cancelled);
            }
            Ok(Ok(url)) => url,
        }
    };

    let exchange = session.handle_callback_url(&callback_url).await;
    let ok = exchange.is_ok();
    let _ = verdict_tx.send(ok);
    let _ = tokio::time::timeout(Duration::from_secs(2), listener_task).await;
    match exchange {
        Ok(_) => Ok(()),
        Err(error) => Err(map_auth_error(Stage::Callback, error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    async fn http_get(port: u16, target: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .expect("connect listener");
        let request = format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    }

    #[test]
    fn default_sign_in_options_prefer_the_fixed_callback_port() {
        let options = SignInOptions::default();
        assert_eq!(OAUTH_CALLBACK_PORT, 47821);
        assert_eq!(options.preferred_port, OAUTH_CALLBACK_PORT);
        assert_eq!(options.timeout, SIGN_IN_TIMEOUT);
        assert_eq!(SIGN_IN_TIMEOUT, Duration::from_secs(600));
        assert_eq!(OAUTH_CALLBACK_PATH, "/oauth/callback");
    }

    #[tokio::test]
    async fn bind_callback_listener_prefers_the_fixed_port_and_falls_back_when_busy() {
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let occupied_port = occupied.local_addr().unwrap().port();
        let (_listener, fallback_port) = bind_callback_listener(occupied_port)
            .await
            .expect("falls back to an ephemeral port");
        assert_ne!(fallback_port, occupied_port);
        drop(occupied);

        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let free_port = free.local_addr().unwrap().port();
        drop(free);
        let (_listener, preferred_port) = bind_callback_listener(free_port)
            .await
            .expect("binds the preferred free port");
        assert_eq!(preferred_port, free_port);
    }

    #[tokio::test]
    async fn loopback_listener_serves_static_pages_and_never_echoes_params() {
        let (listener, port) = bind_callback_listener(0).await.unwrap();
        let cancel = CancellationToken::new();
        let (task, url_rx, verdict_tx) = spawn_listener_task(listener, port, cancel);

        let not_found = http_get(port, "/favicon.ico").await;
        assert!(not_found.starts_with("HTTP/1.1 404"), "got: {not_found}");

        let port_for_get = port;
        let callback_get = tokio::spawn(async move {
            http_get(port_for_get, "/oauth/callback?code=topsecret&state=xyz").await
        });
        let callback_url = url_rx.await.expect("callback URL forwarded");
        assert!(callback_url.contains("code=topsecret"));
        verdict_tx.send(false).expect("verdict sent");
        let page = callback_get.await.unwrap();
        assert!(page.contains("Authorization failed"));
        assert!(page.contains("授权失败"));
        assert!(!page.contains("topsecret"), "params must not be echoed");
        assert!(!page.contains("xyz"), "params must not be echoed");
        task.await.unwrap();
    }

    #[test]
    fn flow_registration_blocks_concurrent_attempts_and_cancel_marks_the_token() {
        let id = McpServerId("srv-flow".into());
        let first = FlowRegistration::begin(&id).expect("first flow");
        assert_eq!(
            FlowRegistration::begin(&id).err(),
            Some(OAuthFlowError::AlreadyInProgress)
        );
        cancel_sign_in(&id);
        assert!(first.token().is_cancelled());
        drop(first);
        let second = FlowRegistration::begin(&id);
        assert!(second.is_ok(), "registration clears when the flow drops");
    }
}
