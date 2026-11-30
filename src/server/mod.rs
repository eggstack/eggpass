//! The local HTTP server.
//!
//! The server binds to loopback and nothing else, by default. It speaks the
//! OpenAI-compatible subset that clients actually use, forwards every request
//! to the provider that serves the requested model, and never lets a client's
//! own credentials reach the provider.

pub mod aggregator;
pub mod chat;
pub mod guard;
pub mod health;
pub mod http;
pub mod inference;
pub mod media;
pub mod models;
pub mod parts;
pub mod router;
pub mod sse;
pub mod translate;
pub mod usage;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod keep_body_tests {
    use super::keep_body_for;

    #[test]
    fn health_does_not_keep_a_body() {
        assert!(!keep_body_for("/health"));
        assert!(!keep_body_for("/healthz"));
        assert!(!keep_body_for("/v1/usage"));
        assert!(keep_body_for(crate::eggpool::ENROLLMENT_PATH));
        assert!(keep_body_for("/v1/chat/completions"));
        assert!(keep_body_for("/v1/models"));
    }
}

pub use chat::forwarded_headers;
pub use http::{HttpServer, Request, Response};

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::auth::refresh::{TokenError, TokenManager};
use crate::config::Routing;
use crate::provider::{ProviderId, ProviderSpec};
use crate::upstream::UpstreamClient;

/// The largest number of simultaneous upstream requests.
pub const DEFAULT_MAX_UPSTREAM_REQUESTS: usize = 64;
/// One provider, ready to serve requests.
pub struct ProviderHandle {
    /// What the provider is and how it behaves.
    pub spec: ProviderSpec,
    /// The client the requests go out through.
    pub upstream: UpstreamClient,
    /// Hands out access tokens, refreshing them when needed.
    pub tokens: Arc<TokenManager>,
}

/// Everything a request handler needs.
pub struct ServerContext {
    /// The address the server is bound to.
    ///
    /// The authority guard uses it, along with `port`, to name the host the
    /// server answers to.
    pub host: String,
    /// The port the server is listening on.
    pub port: u16,
    /// A key clients may present, taken from the configuration file.
    ///
    /// Empty means there is no such key. The keys `eggpass` issued are
    /// accepted as well.
    pub api_key: String,
    /// The exact runtime bearer secret authorized only for bodyless `GET /v1/usage`.
    ///
    /// This is never counted as a configured client key.
    pub usage_key: String,
    /// The one-time EggPool enrollment callback, when the integration is enabled.
    pub eggpool_enrollment: Option<Arc<crate::eggpool::EnrollmentStore>>,
    /// The keys `eggpass` issued to its clients.
    pub keys: Arc<crate::keys::KeyStore>,
    /// The providers that are available.
    pub providers: HashMap<ProviderId, ProviderHandle>,
    /// The provider used when no prefix matches the model.
    pub default_provider: ProviderId,
    /// The routing table.
    pub routing: Routing,
    /// The number of upstream requests in flight.
    ///
    /// This is shared, because a streaming request holds its slot until the
    /// stream has finished, which is after the handler has returned.
    pub upstream_in_flight: Arc<AtomicUsize>,
    /// The largest number of simultaneous upstream requests.
    pub max_upstream_requests: usize,
    /// The status of the last inference to each provider.
    ///
    /// It is kept in memory and nowhere else: `eggpass usage` reports it for
    /// a provider that does not publish a quota of its own.
    pub inferences: Arc<crate::inference::InferenceState>,
    /// One in-memory on-demand usage snapshot and its refresh coordinator.
    pub usage_cache: Arc<usage::UsageCache>,
}

impl ServerContext {
    /// The provider that serves a model.
    pub fn provider_for(&self, model: &str) -> ProviderId {
        self.routing.provider_for(model, self.default_provider)
    }

    /// Take an upstream slot, or refuse when there are too many requests.
    pub fn take_upstream_slot(&self) -> bool {
        let mut current = self.upstream_in_flight.load(Ordering::SeqCst);
        loop {
            if current >= self.max_upstream_requests {
                return false;
            }
            match self.upstream_in_flight.compare_exchange(
                current,
                current + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    /// Give an upstream slot back.
    pub fn release_upstream_slot(&self) {
        self.upstream_in_flight.fetch_sub(1, Ordering::SeqCst);
    }

    /// Record what an inference to a provider was answered with.
    ///
    /// The status is the one the proxy answered the client with.
    pub fn record_inference(&self, provider: ProviderId, status: u16) {
        self.inferences.record(provider, status);
    }
}

/// Errors raised while starting the server.
#[derive(Debug)]
pub enum ServerError {
    /// The address could not be bound.
    Bind {
        /// The address that was tried.
        address: String,
        /// The underlying error.
        source: std::io::Error,
    },
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServerError::Bind { address, source } => {
                write!(f, "could not bind {address}: {source}")
            }
        }
    }
}

impl std::error::Error for ServerError {}

/// The running server.
pub struct Server {
    http: Arc<HttpServer>,
    shutdown: Arc<AtomicBool>,
}

impl Server {
    /// Bind the server to an address, with explicit limits.
    pub fn bind_with_limits(
        host: &str,
        port: u16,
        limits: crate::config::ServerLimits,
    ) -> Result<Arc<Server>, ServerError> {
        let address = format!("{host}:{port}");
        let http = HttpServer::bind(&address)
            .map_err(|source| ServerError::Bind {
                address: address.clone(),
                source,
            })?
            .with_limits(
                limits.max_connections,
                Duration::from_secs(limits.idle_timeout_seconds),
                Duration::from_secs(limits.write_timeout_seconds),
            )
            .with_request_timeouts(
                Duration::from_secs(limits.head_timeout_seconds),
                Duration::from_secs(limits.body_stall_timeout_seconds),
            )
            .with_max_body_bytes(limits.max_body_bytes);

        Ok(Arc::new(Server {
            http: Arc::new(http),
            shutdown: Arc::new(AtomicBool::new(false)),
        }))
    }

    /// The address the server is listening on.
    pub fn address(&self) -> std::net::SocketAddr {
        self.http
            .local_addr()
            .unwrap_or_else(|_| std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
    }

    /// Serve requests until the server is asked to stop.
    pub fn serve(self: Arc<Self>, context: Arc<ServerContext>) {
        // A SIGTERM asks for a graceful shutdown: stop accepting, let the
        // in-flight requests finish, then exit.
        let flag = self.shutdown.clone();
        let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, flag.clone());
        let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, flag.clone());

        // Keep each signed-in provider's access token fresh even when no
        // clients are sending requests. A failed check is retried next tick.
        let refresh_workers = spawn_token_refresh_workers(&context);

        // The gate sees the request head before the body is read. A refusal
        // is written without retaining the body. Health stays unauthenticated
        // and does not retain one either: the probe does not read it.
        // The handler checks again. The discard flag is not an auth decision,
        // so a bug in it cannot skip the key check.
        let gate = {
            let context = Arc::clone(&context);
            Arc::new(move |request: &Request| gate_decision(request, &context)) as http::Gate
        };

        let handler = {
            let context = Arc::clone(&context);
            Arc::new(move |request: Request| handle_request(request, &context)) as http::Handler
        };

        // The server waits for the in-flight connections itself, so a stream
        // that is halfway out when the signal arrives still finishes.
        Arc::clone(&self.http).serve(self.shutdown.clone(), gate, handler);

        // Let an in-flight refresh finish, but don't leave a worker behind
        // once the listener has stopped. OAuth requests have finite deadlines.
        for (stop, _) in &refresh_workers {
            let _ = stop.send(());
        }
        for (_, worker) in refresh_workers {
            if worker.join().is_err() {
                crate::logging::warn("a background token refresher stopped unexpectedly");
            }
        }
    }
}

const TOKEN_REFRESH_CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// Start one periodic refresh worker for each provider enabled in this server.
fn spawn_token_refresh_workers(context: &ServerContext) -> Vec<(mpsc::Sender<()>, JoinHandle<()>)> {
    let mut workers = Vec::new();
    for (provider, handle) in &context.providers {
        let provider = *provider;
        let tokens = Arc::clone(&handle.tokens);
        let (stop, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name(format!("eggpass-{}-token-refresh", provider.as_str()))
            .spawn(move || {
                let mut failed = false;
                run_refresh_worker(receiver, TOKEN_REFRESH_CHECK_INTERVAL, || {
                    match tokens.refresh_if_needed() {
                        Ok(()) => {
                            if failed {
                                crate::logging::info(&format!(
                                    "{} background credential refresh recovered",
                                    provider.display_name()
                                ));
                                failed = false;
                            }
                        }
                        Err(error) => {
                            if !failed {
                                let reason = match error {
                                    TokenError::NotLoggedIn => "credentials unavailable",
                                    TokenError::Store(_) => "credential store error",
                                    TokenError::Lock(_) => "credential refresh lock error",
                                    TokenError::Auth(_) => "OAuth refresh error",
                                    TokenError::NoRefreshToken => "no refresh token",
                                };
                                crate::logging::warn(&format!(
                                    "{} background credential refresh failed ({reason}); will retry",
                                    provider.display_name()
                                ));
                                failed = true;
                            }
                        }
                    }
                });
            });

        match worker {
            Ok(worker) => workers.push((stop, worker)),
            Err(_) => crate::logging::warn(&format!(
                "could not start the {} background token refresher; request-triggered refresh remains active",
                provider.display_name()
            )),
        }
    }
    workers
}

/// Run checks immediately, then on each interval, until the owner asks us to stop.
fn run_refresh_worker<F>(stop: mpsc::Receiver<()>, interval: Duration, mut check: F)
where
    F: FnMut(),
{
    loop {
        match stop.try_recv() {
            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {}
        }

        check();
        match stop.recv_timeout(interval) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The gate's view of a request: refuse, or proceed and say whether to keep
/// the body.
///
/// Health proceeds without a key and without retaining a body. The discard
/// is not the auth decision — [`pre_authorize`] still runs in the handler,
/// and [`handle_request`] calls it again.
fn gate_decision(request: &Request, context: &ServerContext) -> http::GateDecision {
    if let Some(refusal) = pre_authorize(request, context) {
        return http::GateDecision::Refuse(refusal);
    }
    http::GateDecision::Proceed {
        keep_body: keep_body_for(request.path()),
    }
}

/// Whether the handler reads the body. Health does not.
///
/// The last-inference route does not either: it answers a question, and a
/// question carries no body.
fn keep_body_for(path: &str) -> bool {
    !matches!(
        router::route(path),
        router::Route::Health | router::Route::LastInference | router::Route::Usage
    )
}

/// Decide whether a request may proceed, from its head and the context.
///
/// Returns the refusal when it may not. The HTTP gate calls this before the
/// body is read, and [`handle_request`] calls it again. The second call is
/// the authority: the gate's discard flag is not an auth decision.
fn pre_authorize(request: &Request, context: &ServerContext) -> Option<Response> {
    if let Some(refusal) = guard::check(request, &context.host, context.port) {
        return Some(refusal);
    }

    // Enrollment is authorized by the short-lived, one-time bearer token, not
    // by an ordinary EggPass API key. It is accepted only on the exact callback
    // route and only while private state says enrollment is still pending.
    if router::route(request.path()) == router::Route::EggpoolEnrollment {
        if request.method != "POST" {
            return None;
        }
        let Some(store) = &context.eggpool_enrollment else {
            return Some(openai_error(
                404,
                "unknown endpoint",
                "invalid_request_error",
            ));
        };
        let authorized = crate::eggpool::enrollment_bearer(request.header("authorization"))
            .is_some_and(|token| store.authorizes(token));
        if !authorized {
            return Some(openai_error(
                401,
                "invalid or expired EggPool enrollment token",
                "invalid_request_error",
            ));
        }
        return None;
    }

    // The health probe is never authenticated: `status` and `croncheck` use
    // it, and it carries nothing but a version string.
    //
    // The last-inference route is unauthenticated for the same reason: the
    // local command that reads it holds no key material, and the answer is an
    // HTTP status code and nothing else.
    if matches!(
        router::route(request.path()),
        router::Route::Health | router::Route::LastInference
    ) {
        return None;
    }

    // A server with no key at all refuses everything. `eggpass run` will not
    // start in this state, but the keys can be revoked while it runs.
    if !keys_configured(context) {
        return Some(openai_error_with_code(
            401,
            "no client key is configured on this server; run `eggpass key add`",
            "invalid_request_error",
            Some("no_api_key"),
        ));
    }

    if !is_authorized(context, request) {
        return Some(openai_error(
            401,
            "missing or invalid API key",
            "invalid_request_error",
        ));
    }

    None
}

/// Route a request and produce a response.
fn handle_request(mut request: Request, context: &ServerContext) -> Response {
    if let Some(refusal) = pre_authorize(&request, context) {
        if router::route(request.path()) == router::Route::EggpoolEnrollment {
            crate::eggpool::scrub_enrollment_request(&mut request);
        }
        return refusal;
    }

    let path = request.path().to_string();
    let route = router::route(&path);
    let method_text = request.method.clone();
    let method = method_text.as_str();

    // The method is matched *after* the route, so an endpoint that exists and
    // takes a different method answers `405` rather than claiming not to
    // exist. A `404` there sends the user looking for a typo in the path.
    match route {
        router::Route::Health => match method {
            "GET" => health::handle(),
            _ => method_not_allowed(method, "GET"),
        },
        router::Route::LastInference => match method {
            "GET" => inference::handle(context),
            _ => method_not_allowed(method, "GET"),
        },
        router::Route::Usage => match method {
            "GET" => usage::handle(context),
            _ => method_not_allowed(method, "GET"),
        },
        router::Route::EggpoolEnrollment => match method {
            "POST" => match &context.eggpool_enrollment {
                Some(store) => crate::eggpool::handle_enrollment(request, store),
                None => {
                    crate::eggpool::scrub_enrollment_request(&mut request);
                    openai_error(404, "unknown endpoint", "invalid_request_error")
                }
            },
            _ => {
                crate::eggpool::scrub_enrollment_request(&mut request);
                method_not_allowed(method, "POST")
            }
        },
        router::Route::Models => match method {
            "GET" => models::list(&request, context),
            _ => method_not_allowed(method, "GET"),
        },
        router::Route::Model(id) => match method {
            "GET" => models::single(&request, context, &id),
            _ => method_not_allowed(method, "GET"),
        },
        router::Route::ChatCompletions | router::Route::Responses => match method {
            "POST" => chat::complete(&request, context),
            _ => method_not_allowed(method, "POST"),
        },
        router::Route::NotFound => media::handle(&request, context).unwrap_or_else(|| {
            openai_error(
                404,
                &format!("unknown endpoint `{path}`"),
                "invalid_request_error",
            )
        }),
    }
}

/// The route exists but does not serve this method.
///
/// RFC 9110 requires the `Allow` header on a `405`, and a client that reads it
/// can correct itself without being told again.
fn method_not_allowed(method: &str, allowed: &str) -> Response {
    let mut response = openai_error_with_code(
        405,
        &format!("`{method}` is not allowed here; this endpoint takes `{allowed}`"),
        "invalid_request_error",
        Some("method_not_allowed"),
    );
    response
        .headers
        .push(("Allow".to_string(), allowed.to_string()));
    response
}

/// Whether any client key is configured at all.
pub fn keys_configured(context: &ServerContext) -> bool {
    !context.api_key.is_empty() || !context.keys.is_empty()
}

/// Whether the request carries a key we accept.
///
/// A key may arrive as `Authorization: Bearer`, as `X-Api-Key`, or as a `key`
/// query parameter, and may be one of the keys `eggpass` issued or the one
/// written in the configuration file.
///
/// A server with no key configured accepts nothing. The loopback exception
/// that used to live here was not a boundary — a web page can reach loopback,
/// so "open on loopback" meant "open to any page the user visits".
pub fn is_authorized(context: &ServerContext, request: &Request) -> bool {
    if !keys_configured(context) {
        return false;
    }

    for candidate in presented_keys(request) {
        if !context.api_key.is_empty()
            && crate::keys::constant_time_eq(candidate.as_bytes(), context.api_key.as_bytes())
        {
            return true;
        }
        if context.keys.verify(&candidate) {
            return true;
        }
    }

    usage_key_authorized(context, request)
}

/// Whether the dedicated runtime secret is presented for its sole allowed request.
fn usage_key_authorized(context: &ServerContext, request: &Request) -> bool {
    if context.usage_key.is_empty()
        || request.method != "GET"
        || request.target != "/v1/usage"
        || !request.body.is_empty()
        || request
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("transfer-encoding"))
    {
        return false;
    }

    if request
        .headers
        .iter()
        .any(|(name, value)| name.eq_ignore_ascii_case("content-length") && value.trim() != "0")
    {
        return false;
    }

    request.headers.iter().any(|(name, value)| {
        if !name.eq_ignore_ascii_case("authorization") {
            return false;
        }
        let Some(token) = strip_bearer(value.trim()) else {
            return false;
        };
        crate::keys::constant_time_eq(token.as_bytes(), context.usage_key.as_bytes())
    })
}

/// The keys a request presents.
///
/// A request may present more than one — a header and a query parameter, say
/// — and any one of them being right is enough.
fn presented_keys(request: &Request) -> Vec<String> {
    let mut candidates = Vec::new();

    for (name, value) in &request.headers {
        let lowered = name.to_ascii_lowercase();
        let value = value.trim();
        match lowered.as_str() {
            "authorization" => {
                if let Some(token) = strip_bearer(value) {
                    let token = token.trim();
                    if !token.is_empty() {
                        candidates.push(token.to_string());
                    }
                }
            }
            "x-api-key" if !value.is_empty() => {
                candidates.push(value.to_string());
            }
            _ => {}
        }
    }

    for pair in request.query().split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if name.eq_ignore_ascii_case("key") {
            let value = value.trim();
            if !value.is_empty() {
                candidates.push(value.to_string());
            }
        }
    }

    candidates
}

/// The token of a `Bearer` authorization header.
fn strip_bearer(value: &str) -> Option<&str> {
    let (scheme, token) = value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        Some(token)
    } else {
        None
    }
}

/// An error in the OpenAI error shape.
pub fn openai_error(status: u16, message: &str, kind: &str) -> Response {
    openai_error_with_code(status, message, kind, None)
}

/// An error in the OpenAI error shape, carrying the provider's own code.
///
/// The code is what tells a client what actually went wrong — `model_not_found`
/// says one thing and `subscription_sharing_usage_limit_exceeded` says another
/// — so the upstream's code is passed through rather than flattened away.
pub fn openai_error_with_code(
    status: u16,
    message: &str,
    kind: &str,
    code: Option<&str>,
) -> Response {
    let body = serde_json::json!({
        "error": {
            "message": message,
            "type": kind,
            "code": code,
        }
    });
    Response::json(status, body.to_string())
}

#[cfg(test)]
mod refresh_worker_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn refresh_worker_checks_immediately_and_stops_on_request() {
        let (stop_tx, stop_rx) = mpsc::channel();
        let checks = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&checks);

        run_refresh_worker(stop_rx, Duration::from_secs(60), move || {
            observed.fetch_add(1, Ordering::SeqCst);
            stop_tx.send(()).unwrap();
        });

        assert_eq!(checks.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn refresh_worker_rechecks_after_the_interval() {
        let (stop_tx, stop_rx) = mpsc::channel();
        let checks = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&checks);

        run_refresh_worker(stop_rx, Duration::from_millis(1), move || {
            if observed.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
                stop_tx.send(()).unwrap();
            }
        });

        assert_eq!(checks.load(Ordering::SeqCst), 2);
    }
}

#[cfg(test)]
mod authorisation_tests {
    use super::*;

    fn empty_store() -> Arc<crate::keys::KeyStore> {
        let directory = tempfile::tempdir().expect("temp dir");
        // The directory is kept alive by the store's own path, and the file is
        // only read, so dropping the directory handle here is harmless.
        let path = directory.keep().join("keys.json");
        Arc::new(crate::keys::KeyStore::open(path).expect("key store"))
    }

    fn context_with_key(key: &str) -> ServerContext {
        ServerContext {
            host: "127.0.0.1".to_string(),
            port: 8484,
            api_key: key.to_string(),
            usage_key: "usage-only-secret".to_string(),
            eggpool_enrollment: None,
            keys: empty_store(),
            providers: HashMap::new(),
            default_provider: ProviderId::Xai,
            routing: Routing::default(),
            upstream_in_flight: Arc::new(AtomicUsize::new(0)),
            max_upstream_requests: DEFAULT_MAX_UPSTREAM_REQUESTS,
            inferences: Arc::new(crate::inference::InferenceState::new()),
            usage_cache: Arc::new(usage::UsageCache::new(Vec::new(), |_| {
                unreachable!("no providers")
            })),
        }
    }

    fn request_with(headers: Vec<(&str, &str)>, query: &str) -> Request {
        Request {
            method: "GET".to_string(),
            target: format!("/v1/models?{query}"),
            version: "HTTP/1.1".to_string(),
            headers: headers
                .into_iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: Vec::new(),
        }
    }

    fn request_at(method: &str, target: &str, headers: Vec<(&str, &str)>, body: &[u8]) -> Request {
        Request {
            method: method.to_string(),
            target: target.to_string(),
            version: "HTTP/1.1".to_string(),
            headers: headers
                .into_iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: body.to_vec(),
        }
    }

    fn health_request() -> Request {
        Request {
            method: "GET".to_string(),
            target: "/health".to_string(),
            version: "HTTP/1.1".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    #[test]
    fn eggpool_enrollment_uses_the_one_time_token_without_an_api_key() {
        let directory = tempfile::tempdir().expect("temp dir");
        let state_path = directory.path().join("eggpool.json");
        let state = serde_json::json!({
            "version": 1,
            "agent": "test-agent",
            "api_key_id": 1,
            "ca_sha256": "pin",
            "enroll_token": "one-time-secret",
            "expires_at": crate::timeutil::now_unix() + 60
        });
        std::fs::write(&state_path, state.to_string()).expect("write pending enrollment");
        let store = Arc::new(crate::eggpool::EnrollmentStore::new(
            state_path,
            Vec::new(),
            "pool.example".to_string(),
        ));
        let mut context = context_with_key("");
        context.eggpool_enrollment = Some(store);

        let invalid_token = request_at(
            "POST",
            crate::eggpool::ENROLLMENT_PATH,
            vec![
                ("Host", "127.0.0.1:8484"),
                ("Authorization", "Bearer wrong"),
            ],
            b"{}",
        );
        assert_eq!(handle_request(invalid_token, &context).status, 401);

        let valid_token = request_at(
            "POST",
            crate::eggpool::ENROLLMENT_PATH,
            vec![
                ("Host", "127.0.0.1:8484"),
                ("Authorization", "Bearer one-time-secret"),
            ],
            b"{}",
        );
        // The pending token passed authorization (the body is then rejected),
        // even though this context has no ordinary API key.
        assert_eq!(handle_request(valid_token, &context).status, 400);
    }

    #[test]
    fn the_usage_secret_is_limited_to_the_exact_bearer_usage_get() {
        let context = context_with_key("regular-secret");
        let valid = request_at(
            "GET",
            "/v1/usage",
            vec![("Authorization", "Bearer usage-only-secret")],
            &[],
        );
        assert!(is_authorized(&context, &valid));

        for request in [
            request_at(
                "POST",
                "/v1/usage",
                vec![("Authorization", "Bearer usage-only-secret")],
                &[],
            ),
            request_at("GET", "/v1/usage?key=usage-only-secret", vec![], &[]),
            request_at(
                "GET",
                "/usage",
                vec![("Authorization", "Bearer usage-only-secret")],
                &[],
            ),
            request_at(
                "GET",
                "/v1/models",
                vec![("Authorization", "Bearer usage-only-secret")],
                &[],
            ),
            request_at(
                "GET",
                "/v1/usage",
                vec![("X-Api-Key", "usage-only-secret")],
                &[],
            ),
            request_at(
                "GET",
                "/v1/usage",
                vec![("Authorization", "Bearer usage-only-secretx")],
                &[],
            ),
            request_at(
                "GET",
                "/v1/usage",
                vec![("Authorization", "Bearer sage-only-secret")],
                &[],
            ),
            request_at(
                "GET",
                "/v1/usage",
                vec![
                    ("Authorization", "Bearer usage-only-secret"),
                    ("Content-Length", "1"),
                ],
                &[],
            ),
            request_at(
                "GET",
                "/v1/usage",
                vec![
                    ("Authorization", "Bearer usage-only-secret"),
                    ("Transfer-Encoding", "chunked"),
                ],
                &[],
            ),
            request_at(
                "GET",
                "/v1/usage",
                vec![("Authorization", "Bearer usage-only-secret")],
                b"body",
            ),
        ] {
            assert!(
                !is_authorized(&context, &request),
                "scoped credential accepted an out-of-scope request"
            );
        }

        // The same regular key keeps its existing full route scope and accepted presentations.
        assert!(is_authorized(
            &context,
            &request_at(
                "GET",
                "/v1/models",
                vec![("Authorization", "Bearer regular-secret")],
                &[]
            ),
        ));
    }

    #[test]
    fn the_usage_secret_does_not_count_as_a_configured_client_key() {
        let context = context_with_key("");
        let request = request_at(
            "GET",
            "/v1/usage",
            vec![("Authorization", "Bearer usage-only-secret")],
            &[],
        );
        assert!(!keys_configured(&context));
        assert!(!is_authorized(&context, &request));
        assert_eq!(
            pre_authorize(&request, &context)
                .expect("no regular key")
                .status,
            401
        );
        assert!(context.keys.is_empty());
    }

    #[test]
    fn a_server_with_no_key_refuses_everything() {
        let context = context_with_key("");

        assert!(!is_authorized(&context, &request_with(vec![], "")));
        assert!(!is_authorized(
            &context,
            &request_with(vec![("Authorization", "Bearer anything")], "")
        ));

        let refusal = pre_authorize(&request_with(vec![], ""), &context).expect("refused");
        assert_eq!(refusal.status, 401);
    }

    #[test]
    fn the_health_probe_needs_no_key() {
        let context = context_with_key("");
        assert!(pre_authorize(&health_request(), &context).is_none());
    }

    #[test]
    fn the_key_is_accepted_in_any_of_the_three_places() {
        let context = context_with_key("secret");
        assert!(is_authorized(
            &context,
            &request_with(vec![("Authorization", "Bearer secret")], "")
        ));
        assert!(is_authorized(
            &context,
            &request_with(vec![("X-Api-Key", "secret")], "")
        ));
        assert!(is_authorized(&context, &request_with(vec![], "key=secret")));
    }

    #[test]
    fn a_wrong_key_is_rejected() {
        let context = context_with_key("secret");
        assert!(!is_authorized(
            &context,
            &request_with(vec![("Authorization", "Bearer wrong")], "")
        ));
        assert!(!is_authorized(&context, &request_with(vec![], "")));
    }

    #[test]
    fn an_issued_key_is_accepted() {
        let context = context_with_key("");
        let (_, plain) = context.keys.add(None).expect("key");

        assert!(is_authorized(
            &context,
            &request_with(vec![("Authorization", &format!("Bearer {plain}"))], "")
        ));
        assert!(is_authorized(
            &context,
            &request_with(vec![("X-Api-Key", &plain)], "")
        ));
        assert!(!is_authorized(
            &context,
            &request_with(vec![("Authorization", "Bearer sk-eggpass-nope")], "")
        ));
    }

    #[test]
    fn a_revoked_key_stops_working() {
        let context = context_with_key("");
        let (_, first) = context.keys.add(None).expect("key");
        let (_, second) = context.keys.add(None).expect("key");

        context.keys.revoke(1).expect("revoke");

        assert!(!is_authorized(
            &context,
            &request_with(vec![("Authorization", &format!("Bearer {first}"))], "")
        ));
        assert!(is_authorized(
            &context,
            &request_with(vec![("Authorization", &format!("Bearer {second}"))], "")
        ));
    }

    #[test]
    fn revoking_the_last_key_closes_the_endpoint() {
        let context = context_with_key("");
        let (_, plain) = context.keys.add(None).expect("key");
        assert!(is_authorized(
            &context,
            &request_with(vec![("Authorization", &format!("Bearer {plain}"))], "")
        ));

        context.keys.revoke(1).expect("revoke");

        // Nothing is configured now, so the running server refuses every
        // request rather than reopening the loopback socket.
        assert!(!is_authorized(
            &context,
            &request_with(vec![("Authorization", &format!("Bearer {plain}"))], "")
        ));
        let refusal = pre_authorize(&request_with(vec![], ""), &context).expect("refused");
        assert_eq!(refusal.status, 401);
    }

    #[test]
    fn a_foreign_host_is_refused_before_the_key_is_considered() {
        let context = context_with_key("secret");
        let request = request_with(vec![("Host", "evil.example:8484")], "");

        let refusal = pre_authorize(&request, &context).expect("refused");
        assert_eq!(refusal.status, 421);
    }

    #[test]
    fn a_loopback_host_is_accepted() {
        let context = context_with_key("secret");
        let request = request_with(
            vec![
                ("Host", "127.0.0.1:8484"),
                ("Authorization", "Bearer secret"),
            ],
            "",
        );

        assert!(pre_authorize(&request, &context).is_none());
    }

    #[test]
    fn a_server_off_loopback_without_a_key_refuses_everything() {
        let mut context = context_with_key("");
        context.host = "0.0.0.0".to_string();

        assert!(!is_authorized(&context, &request_with(vec![], "")));
        assert!(!is_authorized(
            &context,
            &request_with(vec![("Authorization", "Bearer anything")], "")
        ));
    }

    #[test]
    fn a_server_off_loopback_with_a_key_serves() {
        let mut context = context_with_key("secret");
        context.host = "0.0.0.0".to_string();

        assert!(is_authorized(
            &context,
            &request_with(vec![("Authorization", "Bearer secret")], "")
        ));
        assert!(!is_authorized(&context, &request_with(vec![], "")));
    }

    #[test]
    fn the_upstream_slots_are_bounded() {
        let context = ServerContext {
            host: "127.0.0.1".to_string(),
            port: 8484,
            api_key: String::new(),
            usage_key: String::new(),
            eggpool_enrollment: None,
            keys: empty_store(),
            providers: HashMap::new(),
            default_provider: ProviderId::Xai,
            routing: Routing::default(),
            upstream_in_flight: Arc::new(AtomicUsize::new(0)),
            max_upstream_requests: 2,
            inferences: Arc::new(crate::inference::InferenceState::new()),
            usage_cache: Arc::new(usage::UsageCache::new(Vec::new(), |_| {
                unreachable!("no providers")
            })),
        };

        assert!(context.take_upstream_slot());
        assert!(context.take_upstream_slot());
        assert!(!context.take_upstream_slot());
        context.release_upstream_slot();
        assert!(context.take_upstream_slot());
    }
}
