//! One upstream client per provider uses its specification for URLs and headers.
//! Model lists are fetched live from signed-in providers for each `GET /v1/models`.

use std::io::Read;
use std::time::Duration;

use crate::auth::refresh::TokenError;
use crate::provider::ProviderSpec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

/// Errors raised while talking to the upstream.
#[derive(Debug)]
pub enum UpstreamError {
    /// The request never reached the upstream.
    Network(String),
    /// The upstream could not be reached or the response was malformed.
    Protocol(String),
    /// No usable access token is available.
    Token(TokenError),
}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpstreamError::Network(message) => write!(f, "upstream request failed: {message}"),
            UpstreamError::Protocol(message) => {
                write!(f, "upstream response was malformed: {message}")
            }
            UpstreamError::Token(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for UpstreamError {}

impl From<TokenError> for UpstreamError {
    fn from(err: TokenError) -> UpstreamError {
        UpstreamError::Token(err)
    }
}

pub trait TokenProvider {
    fn token(&self) -> Result<String, TokenError>;
    fn refresh(&self, failed_token: &str) -> Result<String, TokenError>;
}

pub struct UpstreamResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send + 'static>,
}

impl UpstreamResponse {
    /// The value of a header, looked up case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn read_to_vec(&mut self) -> std::io::Result<Vec<u8>> {
        let mut buffer = Vec::new();
        self.body.read_to_end(&mut buffer)?;
        Ok(buffer)
    }
}

fn add_headers<B>(
    mut request: ureq::RequestBuilder<B>,
    headers: &[(String, String)],
    token: &str,
    extra: &[(&'static str, String)],
) -> ureq::RequestBuilder<B> {
    for (name, value) in headers {
        if let Ok(header_name) = ureq::http::header::HeaderName::from_bytes(name.as_bytes())
            && let Ok(header_value) = ureq::http::header::HeaderValue::from_str(value)
        {
            request = request.header(header_name, header_value);
        }
    }

    request = request.header("Authorization", format!("Bearer {token}"));
    for (name, value) in extra {
        request = request.header(*name, value.clone());
    }
    request
}

#[derive(Debug, Clone)]
pub struct UpstreamClient {
    base_url: String,
    extra: Vec<(&'static str, String)>,
    agent: ureq::Agent,
}

impl UpstreamClient {
    pub fn new(spec: &ProviderSpec) -> UpstreamClient {
        UpstreamClient::with_timeouts(spec, crate::config::Timeouts::default())
    }

    pub fn with_timeouts(spec: &ProviderSpec, timeouts: crate::config::Timeouts) -> UpstreamClient {
        UpstreamClient::for_endpoint(&spec.base_url, &spec.extra_headers, timeouts)
    }

    /// Some endpoints use a different origin or headers. x.ai billing always
    /// uses the CLI proxy regardless of configured upstream; provider specs stay
    /// unchanged.
    pub fn for_endpoint(
        base_url: &str,
        extra: &[(&'static str, String)],
        timeouts: crate::config::Timeouts,
    ) -> UpstreamClient {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(timeouts.connect_seconds)))
            .timeout_global(Some(Duration::from_secs(timeouts.global_seconds)))
            .timeout_recv_body(Some(Duration::from_secs(timeouts.body_seconds)))
            .user_agent(format!("eggpass/{}", env!("CARGO_PKG_VERSION")))
            .build();

        UpstreamClient {
            base_url: base_url.trim_end_matches('/').to_string(),
            extra: extra.to_vec(),
            agent: ureq::Agent::new_with_config(config),
        }
    }

    /// Reports use the actual origin, not the configured value, to identify
    /// which origin answered.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Send a request to the upstream.
    pub fn send(
        &self,
        method: Method,
        path: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
        token: &str,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let url = format!("{}{}", self.base_url, path);

        let extra = &self.extra;

        let response = match method {
            Method::Get => add_headers(self.agent.get(&url), headers, token, extra).call(),
            Method::Post => {
                let body = body.unwrap_or(b"");
                add_headers(self.agent.post(&url), headers, token, extra).send(body)
            }
        }
        .map_err(|err| match err {
            ureq::Error::StatusCode(status) => {
                UpstreamError::Protocol(format!("upstream returned HTTP {status}"))
            }
            other => UpstreamError::Network(other.to_string()),
        })?;

        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect();

        let body = response.into_body().into_reader();

        Ok(UpstreamResponse {
            status,
            headers,
            body: Box::new(body),
        })
    }
}

/// Refresh the token and retry once if the upstream rejects it.
pub fn send_with_auth(
    upstream: &UpstreamClient,
    tokens: &dyn TokenProvider,
    method: Method,
    path: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
) -> Result<UpstreamResponse, UpstreamError> {
    let token = tokens.token()?;
    let mut response = upstream.send(method, path, headers, body, &token)?;

    if response.status != 401 {
        return Ok(response);
    }

    // Drain the failed response so the connection can be reused.
    let _ = response.read_to_vec();

    let refreshed = tokens.refresh(&token)?;
    upstream.send(method, path, headers, body, &refreshed)
}

/// Never forward client credentials or provider-owned identity headers.
/// Otherwise a client could make the proxy impersonate another client.
pub const STRIPPED_HEADERS: &[&str] = &[
    "authorization",
    "x-api-key",
    "host",
    "content-length",
    "accept-encoding",
    "connection",
    "transfer-encoding",
    "upgrade",
    "forwarded",
    "x-real-ip",
    "cdn-loop",
    "x-xai-token-auth",
    "x-grok-client-version",
    "x-grok-client-identifier",
];

pub const STRIPPED_HEADER_PREFIXES: &[&str] = &["x-api-key-", "x-forwarded-", "cf-"];

pub fn sanitize_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| !is_stripped(name))
        .cloned()
        .collect()
}

pub fn is_stripped(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    if STRIPPED_HEADERS.contains(&lowered.as_str()) {
        return true;
    }
    STRIPPED_HEADER_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
}

/// Accept unprefixed or `/v1/...` paths and drop the local `key` query parameter.
pub fn normalize_target(target: &str) -> (String, String) {
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    };

    let path = normalize_path(path);
    let query = strip_key_parameter(query);
    (path, query)
}

pub fn normalize_path(path: &str) -> String {
    let trimmed = path.trim_start_matches('/');
    let trimmed = match trimmed.strip_prefix("v1") {
        // Only a real `/v1` prefix is stripped; `/v1beta` is not one.
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest.trim_start_matches('/'),
        _ => trimmed,
    };
    format!("/v1/{trimmed}")
}

pub fn strip_key_parameter(query: &str) -> String {
    if query.is_empty() {
        return String::new();
    }
    query
        .split('&')
        .filter(|pair| {
            let name = pair.split('=').next().unwrap_or_default();
            !name.eq_ignore_ascii_case("key")
        })
        .collect::<Vec<_>>()
        .join("&")
}

pub fn build_path(path: &str, query: &str) -> String {
    if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{query}")
    }
}

pub fn version_is_at_least(version: &str, floor: &str) -> bool {
    fn parts(value: &str) -> Vec<u32> {
        value
            .split('.')
            .map(|part| part.parse::<u32>().unwrap_or(0))
            .collect()
    }
    parts(version) >= parts(floor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_advertised_client_version_is_above_the_floor() {
        // The Grok Build proxy answers 426 below 1.0.13.
        assert!(
            version_is_at_least(
                crate::provider::xai::GROK_BUILD_CLIENT_VERSION,
                crate::provider::xai::GROK_BUILD_MINIMUM_VERSION
            ),
            "the advertised version is below the floor the proxy enforces"
        );
        assert!(!version_is_at_least("1.0.12", "1.0.13"));
        assert!(version_is_at_least("1.0.13", "1.0.13"));
    }

    #[test]
    fn client_credentials_are_stripped() {
        let headers = vec![
            ("Authorization".to_string(), "Bearer client-key".to_string()),
            ("X-Api-Key".to_string(), "client-key".to_string()),
            ("X-Api-Key-Secret".to_string(), "x".to_string()),
            ("Host".to_string(), "127.0.0.1:8484".to_string()),
            ("CF-Ray".to_string(), "abc".to_string()),
            ("X-Forwarded-For".to_string(), "1.2.3.4".to_string()),
            ("Content-Type".to_string(), "application/json".to_string()),
        ];
        let kept = sanitize_headers(&headers);
        let names: Vec<String> = kept.iter().map(|(name, _)| name.clone()).collect();
        assert!(names.contains(&"Content-Type".to_string()), "{names:?}");
        for gone in [
            "Authorization",
            "X-Api-Key",
            "X-Api-Key-Secret",
            "Host",
            "CF-Ray",
            "X-Forwarded-For",
        ] {
            assert!(!names.iter().any(|name| name == gone), "{gone} survived");
        }
    }

    #[test]
    fn paths_are_normalised() {
        assert_eq!(normalize_path("/chat/completions"), "/v1/chat/completions");
        assert_eq!(
            normalize_path("/v1/chat/completions"),
            "/v1/chat/completions"
        );
        assert_eq!(normalize_path("/v1"), "/v1/");
        assert_eq!(normalize_path("/v1beta/models"), "/v1/v1beta/models");
        assert_eq!(normalize_path("/models"), "/v1/models");
    }

    #[test]
    fn the_key_parameter_is_removed() {
        let (path, query) = normalize_target("/v1/chat/completions?key=secret&stream=true");
        assert_eq!(path, "/v1/chat/completions");
        assert_eq!(query, "stream=true");
        assert!(!query.contains("secret"));
    }

    #[test]
    fn the_key_parameter_is_removed_on_its_own() {
        let (_, query) = normalize_target("/v1/models?key=secret");
        assert_eq!(query, "");
    }
}
