//! The OAuth HTTP seam over the app's shared egress client (ADR-0139): every
//! OAuth discovery / registration / token request rides the same async
//! reqwest client as the MCP transports and the live providers (redirects
//! pinned off, system-proxy posture).
//!
//! The SDK's `OAuthHttpRedirectPolicy::Follow` is intentionally honored as
//! "do not follow": the egress client cannot follow redirects, so a 3xx
//! surfaces as the raw response and discovery treats it as non-200. That is
//! the app-wide egress posture, not a bug.

use std::time::Duration;

use futures::StreamExt;
use rmcp::transport::auth::{
    AuthError, OAuthAddressPolicy, OAuthHttpClient, OAuthHttpClientError, OAuthHttpClientFuture,
    OAuthHttpRequest,
};
use url::Url;

/// Upper bound matching the SDK's own OAuth response cap.
const MAX_RESPONSE_BODY_BYTES: usize = 1024 * 1024;
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct EgressOAuthHttpClient {
    client: reqwest::Client,
    address_policy: OAuthAddressPolicy,
}

impl EgressOAuthHttpClient {
    pub(crate) fn new(base_url: &Url) -> Result<Self, AuthError> {
        let client = crate::egress::async_client()
            .map_err(|e| AuthError::InternalError(format!("egress client build failed: {e}")))?;
        // The base URL's own loopback/private class is allowed; discovered
        // metadata hosts of another class are refused on IP literals. DNS
        // answers are not filtered (the shared egress client owns DNS).
        Ok(Self {
            client,
            address_policy: OAuthAddressPolicy::new(base_url),
        })
    }
}

impl OAuthHttpClient for EgressOAuthHttpClient {
    fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
        Box::pin(async move {
            let OAuthHttpRequest {
                request, timeout, ..
            } = request;
            let timeout = timeout.unwrap_or(DEFAULT_REQUEST_TIMEOUT);
            let req = reqwest::Request::try_from(request)
                .map_err(|e| Box::new(e) as OAuthHttpClientError)?;
            if !self.address_policy.allows_url(req.url()) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "OAuth request address is not allowed for this resource",
                )) as OAuthHttpClientError);
            }
            let (status, version, headers, body) = tokio::time::timeout(timeout, async move {
                let response = self
                    .client
                    .execute(req)
                    .await
                    .map_err(|e| Box::new(e) as OAuthHttpClientError)?;
                let status = response.status();
                let version = response.version();
                let headers = response.headers().clone();
                let mut stream = response.bytes_stream();
                let mut body = Vec::new();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| Box::new(e) as OAuthHttpClientError)?;
                    if chunk.len() > MAX_RESPONSE_BODY_BYTES.saturating_sub(body.len()) {
                        return Err(Box::new(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "OAuth response body too large",
                        )) as OAuthHttpClientError);
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok::<_, OAuthHttpClientError>((status, version, headers, body))
            })
            .await
            .map_err(|_| {
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "OAuth request timed out",
                )) as OAuthHttpClientError
            })??;

            let mut builder = oauth2::http::Response::builder()
                .status(status)
                .version(version);
            for (name, value) in &headers {
                builder = builder.header(name, value);
            }
            builder
                .body(body)
                .map_err(|e| Box::new(e) as OAuthHttpClientError)
        })
    }
}
