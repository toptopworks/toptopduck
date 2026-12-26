//! End-to-end OAuth 2.1 MCP integration (issue #1868).
//!
//! A local fake OAuth 2.1 authorization server + Streamable HTTP MCP endpoint
//! (RFC 9728 protected resource metadata, RFC 8414 metadata, dynamic client
//! registration, PKCE S256, `resource` binding, rotating refresh tokens,
//! ~45-minute access tokens) backs the full explicit sign-in flow, the
//! keychain record lifecycle, the `AuthClient` connection and the aggregator's
//! typed authorization-required surface. No external network or real browser
//! is involved: the injected browser opener simulates the user's browser.

mod common;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use common::drive;
use oauth2::TokenResponse;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use toptopduck_lib::mcp::aggregator::McpAggregator;
use toptopduck_lib::mcp::client::{connect_transport, ClientError, ConnectRequest};
use toptopduck_lib::mcp::config::{McpServerConfig, McpServerId, McpTransport};
use toptopduck_lib::mcp::connect::{probe, ConnectDeps};
use toptopduck_lib::mcp::oauth::{
    self, BrowserOpener, McpAuthStatus, MemorySecretStore, OAuthFlowError, SecretStore,
    SignInOptions,
};
use toptopduck_lib::mcp::McpClient;
use toptopduck_lib::provider::keychain::KeychainStore;
use toptopduck_lib::LiveProviderConfig;
use url::Url;

fn flow_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn pick_free_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind random port");
    listener.local_addr().unwrap().port()
}

// ---------------------------------------------------------------------------
// Fake OAuth 2.1 MCP server
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Registration {
    client_id: String,
    client_name: Option<String>,
    redirect_uris: Vec<String>,
}

#[derive(Clone)]
struct PendingCode {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    resource: String,
}

#[derive(Clone, Debug)]
struct TokenRequestRecord {
    grant_type: String,
    resource: Option<String>,
    pkce_verified: bool,
    refresh_token: Option<String>,
}

struct OAuthServerState {
    shutdown: AtomicBool,
    base_origin: String,
    resource_url: String,
    registrations: Mutex<Vec<Registration>>,
    next_client: AtomicU32,
    next_code: AtomicU32,
    pending_codes: Mutex<HashMap<String, PendingCode>>,
    valid_access: Mutex<HashSet<String>>,
    valid_refresh: Mutex<Option<String>>,
    reject_refresh: AtomicBool,
    token_requests: Mutex<Vec<TokenRequestRecord>>,
    next_token: AtomicU32,
}

struct FakeOAuthMcpServer {
    state: Arc<OAuthServerState>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FakeOAuthMcpServer {
    fn spawn() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind fake server");
        let port = listener.local_addr().unwrap().port();
        let base_origin = format!("http://127.0.0.1:{port}");
        let resource_url = format!("{base_origin}/mcp");
        let state = Arc::new(OAuthServerState {
            shutdown: AtomicBool::new(false),
            base_origin,
            resource_url,
            registrations: Mutex::new(Vec::new()),
            next_client: AtomicU32::new(0),
            next_code: AtomicU32::new(0),
            pending_codes: Mutex::new(HashMap::new()),
            valid_access: Mutex::new(HashSet::new()),
            valid_refresh: Mutex::new(None),
            reject_refresh: AtomicBool::new(false),
            token_requests: Mutex::new(Vec::new()),
            next_token: AtomicU32::new(0),
        });
        listener.set_nonblocking(true).expect("nonblocking");
        let state_for_thread = state.clone();
        let handle = thread::spawn(move || run_server(listener, state_for_thread));
        Self {
            state,
            handle: Some(handle),
        }
    }

    fn base_origin(&self) -> &str {
        &self.state.base_origin
    }

    fn resource_url(&self) -> &str {
        &self.state.resource_url
    }

    fn registrations(&self) -> Vec<Registration> {
        self.state.registrations.lock().unwrap().clone()
    }

    fn token_requests(&self) -> Vec<TokenRequestRecord> {
        self.state.token_requests.lock().unwrap().clone()
    }

    fn revoke_access_tokens(&self) {
        self.state.valid_access.lock().unwrap().clear();
    }

    fn set_reject_refresh(&self, reject: bool) {
        self.state.reject_refresh.store(reject, Ordering::SeqCst);
    }
}

impl Drop for FakeOAuthMcpServer {
    fn drop(&mut self) {
        self.state.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_server(listener: TcpListener, state: Arc<OAuthServerState>) {
    while !state.shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let state = state.clone();
                thread::spawn(move || handle_connection(stream, state));
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
}

fn read_line(reader: &mut impl BufRead) -> Option<String> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).ok()?;
    if n == 0 {
        return None;
    }
    Some(line.trim_end_matches(['\r', '\n']).to_string())
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: &str,
) {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn write_json(stream: &mut TcpStream, status: u16, reason: &str, value: &Value) {
    write_response(
        stream,
        status,
        reason,
        &[("Content-Type", "application/json")],
        &value.to_string(),
    );
}

fn handle_connection(mut stream: TcpStream, state: Arc<OAuthServerState>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let Some(request_line) = read_line(&mut reader) else {
        return;
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let path = target.split('?').next().unwrap_or("").to_string();

    let mut content_length = 0usize;
    let mut headers = HashMap::new();
    loop {
        let Some(line) = read_line(&mut reader) else {
            return;
        };
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "content-length" {
                content_length = value.parse().unwrap_or(0);
            }
            headers.insert(name, value);
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        return;
    }

    match (method.as_str(), path.as_str()) {
        ("POST", "/mcp") => {
            if !request_is_authorized(&headers, &state) {
                let challenge = format!(
                    "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\", scope=\"mcp:tools\"",
                    state.base_origin
                );
                write_response(
                    &mut stream,
                    401,
                    "Unauthorized",
                    &[
                        ("Content-Type", "application/json"),
                        ("WWW-Authenticate", &challenge),
                    ],
                    "{\"error\":\"unauthorized\"}",
                );
                return;
            }
            handle_mcp_post(&mut stream, &body);
        }
        ("GET", "/.well-known/oauth-protected-resource")
        | ("GET", "/.well-known/oauth-protected-resource/mcp") => {
            write_json(
                &mut stream,
                200,
                "OK",
                &json!({
                    "resource": state.resource_url,
                    "authorization_servers": [state.base_origin],
                    "scopes_supported": ["mcp:tools"]
                }),
            );
        }
        ("GET", "/.well-known/oauth-authorization-server")
        | ("GET", "/.well-known/openid-configuration") => {
            write_json(
                &mut stream,
                200,
                "OK",
                &json!({
                    "issuer": state.base_origin,
                    "authorization_endpoint": format!("{}/authorize", state.base_origin),
                    "token_endpoint": format!("{}/token", state.base_origin),
                    "registration_endpoint": format!("{}/register", state.base_origin),
                    "response_types_supported": ["code"],
                    "code_challenge_methods_supported": ["S256"],
                    "token_endpoint_auth_methods_supported": ["none"],
                    "scopes_supported": ["mcp:tools"],
                    "authorization_response_iss_parameter_supported": true
                }),
            );
        }
        ("POST", "/register") => handle_register(&mut stream, &body, &state),
        ("POST", "/token") => handle_token(&mut stream, &body, &state),
        _ => write_response(
            &mut stream,
            404,
            "Not Found",
            &[("Content-Type", "text/plain")],
            "not found",
        ),
    }
}

fn request_is_authorized(headers: &HashMap<String, String>, state: &OAuthServerState) -> bool {
    let Some(value) = headers.get("authorization") else {
        return false;
    };
    let Some(token) = value.strip_prefix("Bearer ") else {
        return false;
    };
    state.valid_access.lock().unwrap().contains(token.trim())
}

fn handle_mcp_post(stream: &mut TcpStream, body: &[u8]) {
    let request: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => {
            write_response(
                stream,
                400,
                "Bad Request",
                &[("Content-Type", "text/plain")],
                "bad json",
            );
            return;
        }
    };
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    if id.is_none() {
        write_response(stream, 202, "Accepted", &[], "");
        return;
    }
    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "serverInfo": {"name": "oauth-mcp", "version": "0.0.0"}
            }
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [
                    {
                        "name": "search_capabilities",
                        "description": "Search available capabilities",
                        "inputSchema": {"type": "object"}
                    },
                    {
                        "name": "execute_capability",
                        "description": "Execute a capability by name",
                        "inputSchema": {"type": "object"}
                    }
                ]
            }
        }),
        "tools/call" => {
            let name = request
                .get("params")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let text = if name == "execute_capability" {
                "Executed capability: quarterly-report"
            } else {
                "capability: quarterly-report"
            };
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{"type": "text", "text": text}],
                    "isError": false
                }
            })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": "method not found"}
        }),
    };
    write_json(stream, 200, "OK", &response);
}

fn handle_register(stream: &mut TcpStream, body: &[u8], state: &OAuthServerState) {
    let request: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => {
            write_json(
                stream,
                400,
                "Bad Request",
                &json!({"error": "invalid_client_metadata"}),
            );
            return;
        }
    };
    let redirect_uris: Vec<String> = request
        .get("redirect_uris")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let client_name = request
        .get("client_name")
        .and_then(Value::as_str)
        .map(str::to_string);
    let client_id = format!(
        "client-{}",
        state.next_client.fetch_add(1, Ordering::SeqCst) + 1
    );
    state.registrations.lock().unwrap().push(Registration {
        client_id: client_id.clone(),
        client_name,
        redirect_uris: redirect_uris.clone(),
    });
    write_json(
        stream,
        200,
        "OK",
        &json!({
            "client_id": client_id,
            "redirect_uris": redirect_uris
        }),
    );
}

fn pkce_s256(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn issue_token_pair(state: &OAuthServerState) -> (String, String) {
    let n = state.next_token.fetch_add(1, Ordering::SeqCst) + 1;
    let access = format!("access-{n}");
    let refresh = format!("refresh-{n}");
    *state.valid_access.lock().unwrap() = HashSet::from([access.clone()]);
    *state.valid_refresh.lock().unwrap() = Some(refresh.clone());
    (access, refresh)
}

fn handle_token(stream: &mut TcpStream, body: &[u8], state: &OAuthServerState) {
    let params: HashMap<String, String> = url::form_urlencoded::parse(body).into_owned().collect();
    let grant_type = params.get("grant_type").cloned().unwrap_or_default();
    let resource = params.get("resource").cloned();
    match grant_type.as_str() {
        "authorization_code" => {
            let code = params.get("code").cloned().unwrap_or_default();
            let client_id = params.get("client_id").cloned().unwrap_or_default();
            let redirect_uri = params.get("redirect_uri").cloned().unwrap_or_default();
            let verifier = params.get("code_verifier").cloned().unwrap_or_default();
            let pending = state.pending_codes.lock().unwrap().remove(&code);
            let pkce_verified = pending.as_ref().is_some_and(|pending| {
                pkce_s256(&verifier) == pending.code_challenge
                    && pending.client_id == client_id
                    && pending.redirect_uri == redirect_uri
                    && pending.resource == state.resource_url
            });
            let resource_ok = resource.as_deref() == Some(state.resource_url.as_str());
            state
                .token_requests
                .lock()
                .unwrap()
                .push(TokenRequestRecord {
                    grant_type: grant_type.clone(),
                    resource: resource.clone(),
                    pkce_verified,
                    refresh_token: None,
                });
            if !pkce_verified || !resource_ok || code.is_empty() {
                write_json(
                    stream,
                    400,
                    "Bad Request",
                    &json!({"error": "invalid_grant"}),
                );
                return;
            }
            let (access, refresh) = issue_token_pair(state);
            write_json(
                stream,
                200,
                "OK",
                &json!({
                    "access_token": access,
                    "token_type": "Bearer",
                    "expires_in": 2700,
                    "refresh_token": refresh,
                    "scope": "mcp:tools"
                }),
            );
        }
        "refresh_token" => {
            let refresh_token = params.get("refresh_token").cloned().unwrap_or_default();
            state
                .token_requests
                .lock()
                .unwrap()
                .push(TokenRequestRecord {
                    grant_type: grant_type.clone(),
                    resource: resource.clone(),
                    pkce_verified: false,
                    refresh_token: Some(refresh_token.clone()),
                });
            let expected = state.valid_refresh.lock().unwrap().clone();
            let rejected = state.reject_refresh.load(Ordering::SeqCst)
                || expected.as_deref() != Some(refresh_token.as_str())
                || resource.as_deref() != Some(state.resource_url.as_str());
            if rejected {
                write_json(
                    stream,
                    400,
                    "Bad Request",
                    &json!({"error": "invalid_grant"}),
                );
                return;
            }
            let (access, refresh) = issue_token_pair(state);
            write_json(
                stream,
                200,
                "OK",
                &json!({
                    "access_token": access,
                    "token_type": "Bearer",
                    "expires_in": 2700,
                    "refresh_token": refresh,
                    "scope": "mcp:tools"
                }),
            );
        }
        _ => write_json(
            stream,
            400,
            "Bad Request",
            &json!({"error": "unsupported_grant_type"}),
        ),
    }
}

// ---------------------------------------------------------------------------
// Test browser opener
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowserMode {
    Normal,
    WrongState,
    WrongIssuer,
    NoCallback,
}

type SharedStrings = Arc<Mutex<Vec<String>>>;

struct TestBrowser {
    state: Arc<OAuthServerState>,
    mode: BrowserMode,
    auth_urls: SharedStrings,
    callback_pages: SharedStrings,
}

impl TestBrowser {
    fn new(
        server: &FakeOAuthMcpServer,
        mode: BrowserMode,
    ) -> (Arc<Self>, SharedStrings, SharedStrings) {
        let auth_urls = Arc::new(Mutex::new(Vec::new()));
        let callback_pages = Arc::new(Mutex::new(Vec::new()));
        let browser = Arc::new(Self {
            state: server.state.clone(),
            mode,
            auth_urls: auth_urls.clone(),
            callback_pages: callback_pages.clone(),
        });
        (browser, auth_urls, callback_pages)
    }
}

impl BrowserOpener for TestBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        self.auth_urls.lock().unwrap().push(url.to_string());
        if self.mode == BrowserMode::NoCallback {
            return Ok(());
        }
        let auth_url = Url::parse(url).map_err(|e| e.to_string())?;
        let params: HashMap<String, String> = auth_url.query_pairs().into_owned().collect();
        let redirect_uri = params
            .get("redirect_uri")
            .cloned()
            .ok_or_else(|| "auth URL missing redirect_uri".to_string())?;
        let state_param = params
            .get("state")
            .cloned()
            .ok_or_else(|| "auth URL missing state".to_string())?;
        let code = format!(
            "code-{}",
            self.state.next_code.fetch_add(1, Ordering::SeqCst) + 1
        );
        self.state.pending_codes.lock().unwrap().insert(
            code.clone(),
            PendingCode {
                client_id: params.get("client_id").cloned().unwrap_or_default(),
                redirect_uri: redirect_uri.clone(),
                code_challenge: params.get("code_challenge").cloned().unwrap_or_default(),
                resource: params.get("resource").cloned().unwrap_or_default(),
            },
        );
        let callback_state = if self.mode == BrowserMode::WrongState {
            "wrong-state".to_string()
        } else {
            state_param
        };
        let issuer = if self.mode == BrowserMode::WrongIssuer {
            "https://evil.example".to_string()
        } else {
            self.state.base_origin.clone()
        };
        let mut callback_url = Url::parse(&redirect_uri).map_err(|e| e.to_string())?;
        callback_url
            .query_pairs_mut()
            .append_pair("code", &code)
            .append_pair("state", &callback_state)
            .append_pair("iss", &issuer);
        let port: u16 = callback_url
            .port()
            .ok_or_else(|| "redirect_uri missing port".to_string())?;
        let target = format!(
            "{}?{}",
            callback_url.path(),
            callback_url.query().unwrap_or_default()
        );
        let pages = self.callback_pages.clone();
        thread::spawn(move || {
            if let Ok(mut stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
                let request = format!(
                    "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(request.as_bytes());
                let mut response = String::new();
                let _ = stream.read_to_string(&mut response);
                pages.lock().unwrap().push(response);
            }
        });
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn server_config(id: &str, display: &str, url: &str) -> McpServerConfig {
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: display.into(),
        transport: McpTransport::Http {
            url: url.into(),
            headers: BTreeMap::new(),
        },
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: Some(10_000),
        enabled: true,
    }
}

fn sign_in_options(
    browser: Arc<TestBrowser>,
    preferred_port: u16,
    timeout: Duration,
) -> SignInOptions {
    SignInOptions {
        opener: browser,
        timeout,
        preferred_port,
    }
}

fn wait_for<F: FnMut() -> bool>(mut predicate: F, timeout: Duration, what: &str) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for: {what}");
}

fn redirect_port_from_auth_url(auth_url: &str) -> u16 {
    let url = Url::parse(auth_url).expect("auth URL parses");
    let redirect: String = url
        .query_pairs()
        .find_map(|(k, v)| (k == "redirect_uri").then(|| v.into_owned()))
        .expect("redirect_uri param");
    Url::parse(&redirect)
        .unwrap()
        .port()
        .expect("redirect port")
}

fn wait_until_port_closed(port: u16) {
    wait_for(
        || TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err(),
        Duration::from_secs(2),
        "loopback callback listener closes",
    );
}

fn first_text(envelope: &Value) -> String {
    envelope
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string()
}

fn credential_tokens(record: &oauth::McpOAuthRecord) -> (String, String) {
    let credentials = record.credentials.as_ref().expect("credentials present");
    let token = credentials.token_response.as_ref().expect("token response");
    (
        token.access_token().secret().clone(),
        token
            .refresh_token()
            .map(|r| r.secret().clone())
            .unwrap_or_default(),
    )
}

fn binding(store: Arc<dyn SecretStore>, id: &McpServerId, url: &str) -> oauth::OAuthBinding {
    oauth::OAuthBinding::new(store, id.clone(), url.to_string())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn sign_in_flow_persists_record_and_connects_with_tools_and_call() {
    let _guard = flow_lock();
    let server = FakeOAuthMcpServer::spawn();
    let (browser, auth_urls, callback_pages) = TestBrowser::new(&server, BrowserMode::Normal);
    let store = Arc::new(MemorySecretStore::default());
    let id = McpServerId("oauth-srv".into());

    drive(oauth::sign_in(
        store.clone(),
        &id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser, 0, Duration::from_secs(10)),
    ))
    .expect("sign-in completes");

    // The record holds credentials, cached metadata, client registration and
    // the bound server URL.
    let record = oauth::load_record(store.as_ref(), &id)
        .unwrap()
        .expect("record stored");
    assert_eq!(record.server_url, server.resource_url());
    assert!(record.credentials.is_some());
    let metadata = record.metadata.as_ref().expect("metadata cached");
    assert_eq!(metadata.issuer.as_deref(), Some(server.base_origin()));
    let client = record.client.as_ref().expect("client registration kept");
    assert!(client.redirect_uri.starts_with("http://127.0.0.1:"));
    assert!(client.redirect_uri.ends_with("/oauth/callback"));
    assert_eq!(
        binding(store.clone(), &id, server.resource_url())
            .status()
            .unwrap(),
        Some(McpAuthStatus::Authorized)
    );

    // DCR used client_name "toptopduck"; the auth URL carried PKCE S256, the
    // resource parameter, auto-selected scopes from the challenge/metadata.
    let registrations = server.registrations();
    assert_eq!(registrations.len(), 1);
    assert_eq!(registrations[0].client_name.as_deref(), Some("toptopduck"));
    assert_eq!(
        registrations[0].redirect_uris,
        vec![client.redirect_uri.clone()]
    );
    assert_eq!(registrations[0].client_id, client.client_id);

    let auth_url = Url::parse(&auth_urls.lock().unwrap()[0]).expect("auth URL parses");
    let params: HashMap<String, String> = auth_url.query_pairs().into_owned().collect();
    assert_eq!(
        params.get("response_type").map(String::as_str),
        Some("code")
    );
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert!(!params
        .get("code_challenge")
        .unwrap_or(&String::new())
        .is_empty());
    assert_eq!(
        params.get("resource").map(String::as_str),
        Some(server.resource_url())
    );
    assert_eq!(
        params.get("redirect_uri").map(String::as_str),
        Some(client.redirect_uri.as_str())
    );
    assert!(
        params
            .get("scope")
            .is_some_and(|scope| scope.split_whitespace().any(|s| s == "mcp:tools")),
        "challenge scope auto-selected, got {:?}",
        params.get("scope")
    );

    // Token endpoint verified PKCE S256 and the resource binding.
    let token_requests = server.token_requests();
    assert_eq!(token_requests.len(), 1);
    assert_eq!(token_requests[0].grant_type, "authorization_code");
    assert!(token_requests[0].pkce_verified, "PKCE S256 verified");
    assert_eq!(
        token_requests[0].resource.as_deref(),
        Some(server.resource_url())
    );

    // Static bilingual callback page, no query parameters echoed.
    wait_for(
        || !callback_pages.lock().unwrap().is_empty(),
        Duration::from_secs(2),
        "callback page response",
    );
    let page = callback_pages.lock().unwrap()[0].clone();
    assert!(page.contains("Authorization complete"));
    assert!(page.contains("授权完成"));
    assert!(!page.contains("code-"));

    // Connect through the SDK AuthClient transport and exercise the tools.
    let config = server_config("oauth-srv", "OAuthMCP", server.resource_url());
    let mut client = drive(connect_transport(
        &config,
        &ConnectRequest {
            oauth_store: Some(store.clone() as Arc<dyn SecretStore>),
            ..Default::default()
        },
    ))
    .expect("connect with stored grant");
    let tools = drive(client.list_tools("OAuthMCP")).expect("tools/list");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names, vec!["search_capabilities", "execute_capability"]);
    let result = drive(client.call("execute_capability", &json!({"name": "quarterly-report"})))
        .expect("tools/call");
    assert!(first_text(&result).contains("quarterly-report"));
}

#[test]
fn expired_or_rejected_token_refreshes_with_rotation_and_persists_new_grant() {
    let _guard = flow_lock();
    let server = FakeOAuthMcpServer::spawn();
    let (browser, _, _) = TestBrowser::new(&server, BrowserMode::Normal);
    let store = Arc::new(MemorySecretStore::default());
    let id = McpServerId("oauth-refresh".into());
    drive(oauth::sign_in(
        store.clone(),
        &id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser, 0, Duration::from_secs(10)),
    ))
    .expect("sign-in completes");
    let config = server_config("oauth-refresh", "RefreshMCP", server.resource_url());

    // Revoke the access token server-side: the next connect sends the stored
    // token, gets 401, refreshes once through the refresh token and retries.
    server.revoke_access_tokens();
    let mut client = drive(connect_transport(
        &config,
        &ConnectRequest {
            oauth_store: Some(store.clone() as Arc<dyn SecretStore>),
            ..Default::default()
        },
    ))
    .expect("connect refreshes the rejected access token");
    let tools = drive(client.list_tools("RefreshMCP")).expect("tools/list after refresh");
    assert_eq!(tools.len(), 2);

    let requests = server.token_requests();
    let refresh = requests
        .iter()
        .find(|request| request.grant_type == "refresh_token")
        .expect("refresh request recorded");
    assert_eq!(refresh.resource.as_deref(), Some(server.resource_url()));
    assert_eq!(refresh.refresh_token.as_deref(), Some("refresh-1"));

    let record = oauth::load_record(store.as_ref(), &id).unwrap().unwrap();
    let (access, refresh) = credential_tokens(&record);
    assert_eq!(access, "access-2");
    assert_eq!(refresh, "refresh-2", "rotated refresh token persisted");

    // A definitive refresh rejection (invalid_grant) flips the status to
    // rejected and surfaces a typed authorization-required error.
    server.revoke_access_tokens();
    server.set_reject_refresh(true);
    let err = match drive(connect_transport(
        &config,
        &ConnectRequest {
            oauth_store: Some(store.clone() as Arc<dyn SecretStore>),
            ..Default::default()
        },
    )) {
        Ok(_) => panic!("rejected refresh must fail the connect"),
        Err(error) => error,
    };
    match err {
        ClientError::AuthorizationRequired { status } => {
            assert_eq!(status, McpAuthStatus::Rejected);
        }
        other => panic!("expected typed authorization required, got {other:?}"),
    }
    let record = oauth::load_record(store.as_ref(), &id).unwrap().unwrap();
    assert!(record.refresh_rejected);
    assert_eq!(
        binding(store.clone(), &id, server.resource_url())
            .status()
            .unwrap(),
        Some(McpAuthStatus::Rejected)
    );
}

#[test]
fn sign_out_keeps_client_registration_and_next_sign_in_reuses_it() {
    let _guard = flow_lock();
    let server = FakeOAuthMcpServer::spawn();
    let store = Arc::new(MemorySecretStore::default());
    let id = McpServerId("oauth-reuse".into());
    let port = pick_free_port();

    let (browser_one, _, _) = TestBrowser::new(&server, BrowserMode::Normal);
    drive(oauth::sign_in(
        store.clone(),
        &id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser_one, port, Duration::from_secs(10)),
    ))
    .expect("first sign-in");
    let first_record = oauth::load_record(store.as_ref(), &id).unwrap().unwrap();
    let first_client = first_record.client.clone().unwrap();

    binding(store.clone(), &id, server.resource_url())
        .sign_out()
        .expect("sign out");
    let after_sign_out = oauth::load_record(store.as_ref(), &id).unwrap().unwrap();
    assert!(after_sign_out.credentials.is_none());
    assert_eq!(after_sign_out.client, Some(first_client.clone()));
    assert!(after_sign_out.metadata.is_some());
    assert_eq!(
        binding(store.clone(), &id, server.resource_url())
            .status()
            .unwrap(),
        Some(McpAuthStatus::Unauthorized)
    );

    // Same redirect URI + same issuer: the stored client registration is
    // reused instead of registering a second client.
    let (browser_two, _, _) = TestBrowser::new(&server, BrowserMode::Normal);
    drive(oauth::sign_in(
        store.clone(),
        &id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser_two, port, Duration::from_secs(10)),
    ))
    .expect("second sign-in");
    assert_eq!(
        server.registrations().len(),
        1,
        "re-sign-in reuses the stored client registration"
    );
    let second_record = oauth::load_record(store.as_ref(), &id).unwrap().unwrap();
    assert_eq!(
        second_record.client.unwrap().client_id,
        first_client.client_id
    );
    assert!(second_record.credentials.is_some());

    // A record re-bound to a stale URL is not a cache for this URL: the next
    // sign-in skips its client registration and metadata and registers fresh.
    let mut stale_bound = oauth::load_record(store.as_ref(), &id).unwrap().unwrap();
    stale_bound.server_url = "https://stale.example.test/mcp".into();
    oauth::write_record(store.as_ref(), &id, &stale_bound).unwrap();
    let (browser_three, _, _) = TestBrowser::new(&server, BrowserMode::Normal);
    drive(oauth::sign_in(
        store.clone(),
        &id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser_three, port, Duration::from_secs(10)),
    ))
    .expect("third sign-in over a stale-bound record");
    assert_eq!(
        server.registrations().len(),
        2,
        "a stale-bound record forces a fresh dynamic registration"
    );
    let third_record = oauth::load_record(store.as_ref(), &id).unwrap().unwrap();
    assert_ne!(
        third_record.client.as_ref().unwrap().client_id,
        first_client.client_id
    );
    assert_eq!(third_record.server_url, server.resource_url());
    assert!(third_record.credentials.is_some());
}

#[test]
fn occupied_preferred_port_falls_back_and_re_registers_with_new_redirect_uri() {
    let _guard = flow_lock();
    let server = FakeOAuthMcpServer::spawn();
    let store = Arc::new(MemorySecretStore::default());
    let id = McpServerId("oauth-fallback".into());
    let preferred_port = pick_free_port();

    let (browser_one, _, _) = TestBrowser::new(&server, BrowserMode::Normal);
    drive(oauth::sign_in(
        store.clone(),
        &id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser_one, preferred_port, Duration::from_secs(10)),
    ))
    .expect("first sign-in on the preferred port");
    let first_client = oauth::load_record(store.as_ref(), &id)
        .unwrap()
        .unwrap()
        .client
        .unwrap();
    assert!(first_client
        .redirect_uri
        .contains(&format!(":{preferred_port}/oauth/callback")));

    // Occupy the preferred port: the next sign-in must bind an ephemeral port,
    // discover the redirect URI changed, and dynamically register a new client.
    let _occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, preferred_port)).expect("occupy port");
    let (browser_two, _, _) = TestBrowser::new(&server, BrowserMode::Normal);
    drive(oauth::sign_in(
        store.clone(),
        &id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser_two, preferred_port, Duration::from_secs(10)),
    ))
    .expect("fallback sign-in");
    let second_client = oauth::load_record(store.as_ref(), &id)
        .unwrap()
        .unwrap()
        .client
        .unwrap();
    assert_ne!(second_client.redirect_uri, first_client.redirect_uri);
    assert!(!second_client
        .redirect_uri
        .contains(&format!(":{preferred_port}/")));
    assert!(second_client.redirect_uri.ends_with("/oauth/callback"));
    let registrations = server.registrations();
    assert_eq!(registrations.len(), 2, "new redirect URI re-registers");
    assert_eq!(
        registrations[1].redirect_uris,
        vec![second_client.redirect_uri.clone()]
    );
    assert_ne!(registrations[1].client_id, first_client.client_id);
}

#[test]
fn callback_state_and_issuer_mismatches_are_rejected() {
    let _guard = flow_lock();
    let server = FakeOAuthMcpServer::spawn();
    let store = Arc::new(MemorySecretStore::default());
    let id = McpServerId("oauth-bad-state".into());
    let (browser, _, pages) = TestBrowser::new(&server, BrowserMode::WrongState);
    let err = drive(oauth::sign_in(
        store.clone(),
        &id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser, 0, Duration::from_secs(10)),
    ))
    .expect_err("wrong state must fail");
    assert_eq!(err, OAuthFlowError::StateMismatch);
    let record = oauth::load_record(store.as_ref(), &id).unwrap().unwrap();
    assert!(record.credentials.is_none());
    wait_for(
        || !pages.lock().unwrap().is_empty(),
        Duration::from_secs(2),
        "failure callback page",
    );
    let page = pages.lock().unwrap()[0].clone();
    assert!(page.contains("Authorization failed"));
    assert!(!page.contains("wrong-state"));

    let server_two = FakeOAuthMcpServer::spawn();
    let store_two = Arc::new(MemorySecretStore::default());
    let id_two = McpServerId("oauth-bad-iss".into());
    let (browser_two, _, _) = TestBrowser::new(&server_two, BrowserMode::WrongIssuer);
    let err = drive(oauth::sign_in(
        store_two.clone(),
        &id_two,
        server_two.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser_two, 0, Duration::from_secs(10)),
    ))
    .expect_err("wrong issuer must fail");
    assert_eq!(err, OAuthFlowError::IssuerMismatch);
    let record = oauth::load_record(store_two.as_ref(), &id_two)
        .unwrap()
        .unwrap();
    assert!(record.credentials.is_none());
}

#[test]
fn sign_in_cancel_and_timeout_close_the_loopback_listener() {
    let _guard = flow_lock();
    let server = FakeOAuthMcpServer::spawn();
    let store = Arc::new(MemorySecretStore::default());
    let id = McpServerId("oauth-cancel".into());
    let (browser, auth_urls, _) = TestBrowser::new(&server, BrowserMode::NoCallback);
    let store_for_task = store.clone();
    let id_for_task = id.clone();
    let url = server.resource_url().to_string();
    let mut task = toptopduck_lib::mcp::client::spawn_transport_task(async move {
        oauth::sign_in(
            store_for_task,
            &id_for_task,
            &url,
            &BTreeMap::new(),
            sign_in_options(browser, 0, Duration::from_secs(30)),
        )
        .await
    });
    wait_for(
        || !auth_urls.lock().unwrap().is_empty(),
        Duration::from_secs(3),
        "browser opened",
    );
    let port = redirect_port_from_auth_url(&auth_urls.lock().unwrap()[0]);
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok(),
        "listener is live during the attempt"
    );
    oauth::cancel_sign_in(&id);
    let result = drive(async {
        tokio::time::timeout(Duration::from_secs(5), &mut task)
            .await
            .expect("cancelled flow returns promptly")
            .expect("task joins")
    });
    assert_eq!(result, Err(OAuthFlowError::Cancelled));
    wait_until_port_closed(port);

    // Timeout path: no callback arrives within the short attempt budget.
    let server_two = FakeOAuthMcpServer::spawn();
    let store_two = Arc::new(MemorySecretStore::default());
    let id_two = McpServerId("oauth-timeout".into());
    let (browser_two, auth_urls_two, _) = TestBrowser::new(&server_two, BrowserMode::NoCallback);
    let err = drive(oauth::sign_in(
        store_two,
        &id_two,
        server_two.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser_two, 0, Duration::from_millis(200)),
    ))
    .expect_err("timeout must fail");
    assert_eq!(err, OAuthFlowError::TimedOut);
    let timeout_port = redirect_port_from_auth_url(&auth_urls_two.lock().unwrap()[0]);
    wait_until_port_closed(timeout_port);
}

#[test]
fn aggregator_marks_authorization_required_without_blocking_and_connects_after_sign_in() {
    let _guard = flow_lock();
    let server = FakeOAuthMcpServer::spawn();
    let store = Arc::new(MemorySecretStore::default());
    let config = server_config("agg-oauth", "AggOAuth", server.resource_url());
    let keychain = common::keychain();

    // Before sign-in: no grant -> the server is skipped with a typed reason
    // pointing the user at Settings, and a minimal record marks the status.
    let mut agg = McpAggregator::empty().with_oauth_store(store.clone() as Arc<dyn SecretStore>);
    let results = agg.connect_all(std::slice::from_ref(&config), &keychain);
    assert_eq!(results.len(), 1);
    assert!(!results[0].connected);
    let error = results[0].error.as_deref().unwrap_or("");
    assert!(
        error.contains("authorization required") && error.contains("Settings"),
        "typed auth-required hint, got: {error}"
    );
    assert_eq!(
        binding(store.clone(), &config.id, server.resource_url())
            .status()
            .unwrap(),
        Some(McpAuthStatus::Unauthorized)
    );

    // After sign-in: the same aggregator path connects and routes tools.
    let (browser, _, _) = TestBrowser::new(&server, BrowserMode::Normal);
    drive(oauth::sign_in(
        store.clone(),
        &config.id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser, 0, Duration::from_secs(10)),
    ))
    .expect("sign-in completes");
    let mut agg = McpAggregator::empty().with_oauth_store(store.clone() as Arc<dyn SecretStore>);
    let results = agg.connect_all(std::slice::from_ref(&config), &keychain);
    assert!(results[0].connected, "connected after sign-in: {results:?}");
    assert_eq!(results[0].tool_count, 2);
    let result = agg
        .route(
            "mcp__aggoauth__execute_capability",
            &json!({"name": "quarterly-report"}),
        )
        .expect("route capability tool");
    assert!(first_text(&result).contains("quarterly-report"));
}

#[test]
fn save_validation_rejects_static_authorization_with_grant_and_lifecycle_cleans_up() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(MemorySecretStore::default());
    let live = LiveProviderConfig::new_with_oauth_store(
        KeychainStore::new(),
        dir.path().join("app-config.json"),
        store.clone(),
    );
    let id = McpServerId("lifecycle-srv".into());
    let old_url = "https://old.example.test/mcp";
    let new_url = "https://new.example.test/mcp";
    let make = |url: &str| McpServerConfig {
        id: id.clone(),
        display_name: "Lifecycle".into(),
        transport: McpTransport::Http {
            url: url.into(),
            headers: BTreeMap::new(),
        },
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    };
    live.upsert_mcp_server(make(old_url))
        .expect("initial upsert");

    let make_credentials = || {
        let token: rmcp::transport::auth::OAuthTokenResponse = serde_json::from_value(json!({
            "access_token": "access-token",
            "token_type": "Bearer",
            "expires_in": 2700,
            "refresh_token": "refresh-token"
        }))
        .unwrap();
        rmcp::transport::auth::StoredCredentials::new(
            "client-1".into(),
            Some(token),
            vec!["mcp:tools".into()],
            Some(1),
        )
        .with_issuer(Some("https://auth.example.test".into()))
    };
    oauth::write_record(
        store.as_ref(),
        &id,
        &oauth::McpOAuthRecord {
            credentials: Some(make_credentials()),
            metadata: None,
            client: None,
            server_url: old_url.into(),
            refresh_rejected: false,
        },
    )
    .unwrap();

    // A static Authorization header on the same URL cannot coexist with the
    // stored OAuth grant.
    let mut with_static_auth = make(old_url);
    with_static_auth.keychain_header_keys = vec!["Authorization".into()];
    let err = live
        .upsert_mcp_server(with_static_auth)
        .expect_err("static Authorization + grant must be refused");
    assert!(
        err.to_string().contains("coexist"),
        "refusal names mutual exclusion, got: {err}"
    );

    // A record bound to another URL is not a valid grant for the new URL:
    // changing the URL while adding a static Authorization header saves, and
    // the URL-change transition then resets the old record to a needs-auth
    // marker.
    assert!(binding(store.clone(), &id, old_url).has_grant().unwrap());
    assert!(!binding(store.clone(), &id, new_url).has_grant().unwrap());
    let mut moved_with_static_auth = make(new_url);
    moved_with_static_auth.keychain_header_keys = vec!["Authorization".into()];
    live.upsert_mcp_server(moved_with_static_auth)
        .expect("URL change + static Authorization must not be blocked by the old grant");
    let record = oauth::load_record(store.as_ref(), &id)
        .unwrap()
        .expect("record kept as needs-auth marker");
    assert!(record.credentials.is_none());
    assert_eq!(record.server_url, new_url);
    assert_eq!(
        binding(store.clone(), &id, new_url).status().unwrap(),
        Some(McpAuthStatus::Unauthorized)
    );

    // Deleting the server clears the whole OAuth account.
    live.remove_mcp_server(&id).expect("delete server");
    assert!(oauth::load_record(store.as_ref(), &id).unwrap().is_none());

    // Leaving HTTP for stdio also clears the whole account: a stored grant
    // must not outlive the server's HTTP face (after the switch no UI path
    // could remove it).
    live.upsert_mcp_server(make(new_url))
        .expect("re-add http server");
    oauth::write_record(
        store.as_ref(),
        &id,
        &oauth::McpOAuthRecord {
            credentials: Some(make_credentials()),
            metadata: None,
            client: None,
            server_url: new_url.into(),
            refresh_rejected: false,
        },
    )
    .unwrap();
    assert!(
        oauth::load_record(store.as_ref(), &id).unwrap().is_some(),
        "precondition: the re-added server holds a record"
    );
    let mut stdio_version = make(new_url);
    stdio_version.transport = McpTransport::stdio("/bin/echo", Vec::new());
    live.upsert_mcp_server(stdio_version)
        .expect("stdio switch upsert");
    assert!(
        oauth::load_record(store.as_ref(), &id).unwrap().is_none(),
        "switching the server to stdio clears the OAuth account"
    );
}

#[test]
fn declared_keychain_authorization_header_keeps_the_static_path_without_oauth() {
    let server = FakeOAuthMcpServer::spawn();
    let store = Arc::new(MemorySecretStore::default());
    let mut config = server_config("static-auth", "StaticAuth", server.resource_url());
    config.keychain_header_keys = vec!["Authorization".into()];
    // The keychain header secret is missing: the server stays a static-auth
    // server (probe/list use the declared config face), so the turn path must
    // not flip it to OAuth or create an OAuth record.
    let err = match drive(connect_transport(
        &config,
        &ConnectRequest {
            oauth_store: Some(store.clone() as Arc<dyn SecretStore>),
            ..Default::default()
        },
    )) {
        Ok(_) => panic!("missing static Authorization fails the connect"),
        Err(error) => error,
    };
    assert!(
        !matches!(err, ClientError::AuthorizationRequired { .. }),
        "must stay on the static path, got: {err:?}"
    );
    assert!(
        oauth::load_record(store.as_ref(), &config.id)
            .unwrap()
            .is_none(),
        "no OAuth record is created for a static-auth server"
    );
}

/// Issue #1880: `connect::probe` reports a connected OAuth server with its
/// success auth status -- the enrichment's connected arm (the mutation that
/// inverts the early return or drops this branch goes red here, not in the
/// stdio suites where every branch yields `None`).
#[test]
fn probe_reports_success_status_for_connected_oauth_server() {
    let _guard = flow_lock();
    let server = FakeOAuthMcpServer::spawn();
    let (browser, _, _) = TestBrowser::new(&server, BrowserMode::Normal);
    let store = Arc::new(MemorySecretStore::default());
    let id = McpServerId("oauth-probe-ok".into());
    drive(oauth::sign_in(
        store.clone(),
        &id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser, 0, Duration::from_secs(10)),
    ))
    .expect("sign-in completes");

    let config = server_config("oauth-probe-ok", "ProbeOAuthMCP", server.resource_url());
    let keychain = KeychainStore::new();
    let deps = ConnectDeps {
        keychain: &keychain,
        oauth_store: Some(store.clone() as Arc<dyn SecretStore>),
    };
    let result = probe(&config, &deps);
    assert!(
        result.connected,
        "expected connected, error: {:?}",
        result.error
    );
    assert_eq!(
        result.auth_status,
        Some(McpAuthStatus::Authorized),
        "the connected OAuth server reports its success status"
    );
    assert!(
        !result.tools.is_empty(),
        "the fake server advertises tools, got {:?}",
        result.tools
    );
}

/// Issue #1880: a failed OAuth server falls back to the STORED status -- the
/// enrichment's failure arm. The server is dropped (listener closed, thread
/// joined) while the binding still holds the signed-in record, so the row
/// keeps reporting the state it had.
#[test]
fn probe_falls_back_to_stored_status_when_oauth_server_is_unreachable() {
    let _guard = flow_lock();
    let server = FakeOAuthMcpServer::spawn();
    let (browser, _, _) = TestBrowser::new(&server, BrowserMode::Normal);
    let store = Arc::new(MemorySecretStore::default());
    let id = McpServerId("oauth-probe-down".into());
    drive(oauth::sign_in(
        store.clone(),
        &id,
        server.resource_url(),
        &BTreeMap::new(),
        sign_in_options(browser, 0, Duration::from_secs(10)),
    ))
    .expect("sign-in completes");
    let config = server_config("oauth-probe-down", "ProbeDownMCP", server.resource_url());
    drop(server); // Drop shuts the listener down and joins the server thread.

    let keychain = KeychainStore::new();
    let deps = ConnectDeps {
        keychain: &keychain,
        oauth_store: Some(store.clone() as Arc<dyn SecretStore>),
    };
    let result = probe(&config, &deps);
    assert!(!result.connected, "the server is down");
    assert!(
        result.error.is_some(),
        "the failure carries an error message"
    );
    assert_eq!(
        result.auth_status,
        Some(McpAuthStatus::Authorized),
        "the stored status survives the dead server"
    );
}
