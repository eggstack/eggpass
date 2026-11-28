//! Measuring a provider media endpoint directly, outside the proxy.
//!
//! `scripts/probe-media-endpoints.sh` asks the running daemon, so it measures
//! the proxy's own enablement: a path that no provider spec declares is
//! answered with the proxy's `404` before any upstream request is made. That
//! answers "is the route on?" and never "will the provider serve it".
//!
//! This module asks the provider. It sends one request through the same
//! UpstreamClient and the same token manager the daemon uses, then records the
//! status, the content type, the byte count, and — from a JSON body — only
//! `error.type` and `error.code`. The body itself is dropped and scrubbed: a
//! successful image answer carries the generated image, and an error body can
//! carry account detail, so neither is printed, stored, or serialized.
//!
//! The candidates live here rather than in a provider spec's declared route
//! list, so building this subcommand cannot enable a route.

use serde::Serialize;
use zeroize::Zeroize;

use crate::provider::{ProviderId, content_type_matches};
use crate::upstream::{Method, TokenProvider, UpstreamClient, UpstreamError, send_with_auth};

/// A provider endpoint that may be enabled once a probe confirms it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    /// The provider that serves the endpoint.
    pub provider: ProviderId,
    /// The HTTP method the endpoint takes.
    pub method: Method,
    /// The path, including the `/v1` prefix.
    pub path: &'static str,
    /// The content types a usable answer is expected to carry.
    pub response_types: &'static [&'static str],
}

impl Candidate {
    /// The smallest request the endpoint accepts.
    ///
    /// The model is the only field that varies, and it has already been
    /// checked against valid_model_slug, so it needs no escaping. The shape is
    /// per provider because the two documents differ: x.ai's image guide shows
    /// `model` and `prompt` and answers `400` to an OpenAI-shaped `size`, which is
    /// how the first live probe of that endpoint was misread.
    fn default_body(&self, model: &str) -> Vec<u8> {
        let body = match self.provider {
            ProviderId::Xai => serde_json::json!({
                "model": model,
                "prompt": "a white 1x1 square",
                "n": 1,
            }),
            ProviderId::OpenAi => serde_json::json!({
                "model": model,
                "prompt": "a white 1x1 square",
                "n": 1,
                "size": "1024x1024",
            }),
        };
        body.to_string().into_bytes()
    }
}

/// The media candidate for a provider.
///
/// One candidate per provider. A candidate that a probe does not confirm stays
/// here; it never reaches a provider spec.
pub fn candidate(provider: ProviderId) -> Candidate {
    Candidate {
        provider,
        method: Method::Post,
        path: "/v1/images/generations",
        response_types: &["application/json"],
    }
}

/// Whether an explicit path flag names the provider's candidate.
pub fn matches_path(candidate: Candidate, path: &str) -> bool {
    crate::upstream::normalize_path(path) == crate::upstream::normalize_path(candidate.path)
}

/// Whether a model slug is safe to place in a request body.
///
/// The rule the probe script applies: letters, digits, dot, underscore, and
/// hyphen. The slug is interpolated into a JSON document, so a quote, a space,
/// or a brace is refused rather than escaped.
pub fn valid_model_slug(model: &str) -> bool {
    !model.is_empty()
        && model.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
}

/// The request body to send: the caller's, with the named model enforced, or
/// the candidate's smallest valid request.
pub fn request_body(
    candidate: Candidate,
    model: &str,
    supplied: Option<&[u8]>,
) -> Result<Vec<u8>, ProbeError> {
    if !valid_model_slug(model) {
        return Err(ProbeError::InvalidModel(model.to_string()));
    }

    let Some(supplied) = supplied else {
        return Ok(candidate.default_body(model));
    };

    let value: serde_json::Value = serde_json::from_slice(supplied)
        .map_err(|err| ProbeError::InvalidBody(format!("the request body is not JSON ({err})")))?;
    let serde_json::Value::Object(mut object) = value else {
        return Err(ProbeError::InvalidBody(
            "the request body must be a JSON object".to_string(),
        ));
    };

    // One source of truth for the model: the report names what was sent, so
    // the body cannot disagree with it.
    object.insert(
        "model".to_string(),
        serde_json::Value::String(model.to_string()),
    );
    serde_json::to_vec(&serde_json::Value::Object(object))
        .map_err(|err| ProbeError::InvalidBody(err.to_string()))
}

/// Why a probe could not produce a report.
#[derive(Debug)]
pub enum ProbeError {
    /// No usable credential for this provider on this machine.
    NotSignedIn(String),
    /// The request did not complete.
    Transport {
        /// Which upstream error variant this was.
        variant: &'static str,
        /// The error's own description, with no body and no token.
        detail: String,
    },
    /// The connection completed but the response body could not be read.
    UnreadableBody(String),
    /// The model slug is not a slug, so it was not placed in a body.
    InvalidModel(String),
    /// A supplied request body is not a JSON object.
    InvalidBody(String),
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProbeError::NotSignedIn(detail) => {
                write!(f, "no credential is available for this provider ({detail})")
            }
            ProbeError::Transport { variant, detail } => {
                write!(f, "the provider request failed ({variant}): {detail}")
            }
            ProbeError::UnreadableBody(detail) => {
                write!(f, "the provider response body could not be read ({detail})")
            }
            ProbeError::InvalidModel(model) => write!(
                f,
                "the model slug {model:?} may contain only letters, digits, dot, underscore, and hyphen"
            ),
            ProbeError::InvalidBody(detail) => write!(f, "{detail}"),
        }
    }
}

impl std::error::Error for ProbeError {}

impl From<UpstreamError> for ProbeError {
    fn from(err: UpstreamError) -> ProbeError {
        match err {
            UpstreamError::Token(err) => ProbeError::NotSignedIn(err.to_string()),
            UpstreamError::Network(detail) => ProbeError::Transport {
                variant: "network",
                detail,
            },
            UpstreamError::Protocol(detail) => ProbeError::Transport {
                variant: "protocol",
                detail,
            },
        }
    }
}

/// What a probe measured.
///
/// Every field is metadata. There is no request body, response body, prompt,
/// token, or header here, and there is no field that would hold one.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// The provider the request was sent to.
    pub provider: ProviderId,
    /// The path that was sent.
    pub candidate_path: &'static str,
    /// How the measurement was obtained.
    pub probe_method: &'static str,
    /// The model slug that was sent.
    pub request_model: String,
    /// The configured upstream, for a provider that has one.
    pub auth_mode: Option<String>,
    /// The origin the request went to, as the client holds it.
    pub upstream_origin: String,
    /// The HTTP status the provider answered with.
    pub http_status: u16,
    /// The provider's content type, when it sent one.
    pub content_type: Option<String>,
    /// How many bytes the provider answered with.
    pub response_bytes: u64,
    /// Whether a 2xx answer carried a content type the route would accept.
    pub content_type_accepted: Option<bool>,
    /// `error.type` from a JSON body, when there was one.
    pub upstream_error_type: Option<String>,
    /// `error.code` from a JSON body, when there was one.
    pub upstream_error_code: Option<String>,
    /// Where the result came from. Always the provider: nothing is proxied.
    pub signal_source: &'static str,
    /// What the result measures.
    pub measured: &'static str,
    /// Whether the result is a provider-side signal.
    pub provider_signal: bool,
    /// Whether an upstream was contacted at all.
    pub upstream_contacted: bool,
    /// The UTC date the probe ran.
    pub captured_on: String,
}

/// The JSON keys a Report produces.
///
/// The fixture's closed key allowlist is checked against this list, so a new
/// report field cannot reach the record without a reviewed schema edit.
pub const REPORT_KEYS: &[&str] = &[
    "provider",
    "candidate_path",
    "probe_method",
    "request_model",
    "auth_mode",
    "upstream_origin",
    "http_status",
    "content_type",
    "response_bytes",
    "content_type_accepted",
    "upstream_error_type",
    "upstream_error_code",
    "signal_source",
    "measured",
    "provider_signal",
    "upstream_contacted",
    "captured_on",
];

/// Send one probe request and report what came back.
pub fn probe(
    client: &UpstreamClient,
    tokens: &dyn TokenProvider,
    candidate: Candidate,
    model: &str,
    auth_mode: Option<&str>,
    supplied_body: Option<&[u8]>,
) -> Result<Report, ProbeError> {
    let payload = request_body(candidate, model, supplied_body)?;
    let headers = [("Content-Type".to_string(), "application/json".to_string())];

    let mut response = send_with_auth(
        client,
        tokens,
        candidate.method,
        candidate.path,
        &headers,
        Some(&payload),
    )
    .map_err(ProbeError::from)?;

    let http_status = response.status;
    let content_type = response.header("Content-Type").map(str::to_string);
    let mut body = response
        .read_to_vec()
        .map_err(|err| ProbeError::UnreadableBody(err.to_string()))?;

    let (upstream_error_type, upstream_error_code) = error_fields(&body);
    let response_bytes = body.len() as u64;
    // Only the two error fields survive. Nothing else in the body is kept,
    // printed, or serialized, and the bytes are scrubbed before the buffer is
    // released.
    body.zeroize();

    let content_type_accepted = (200..300)
        .contains(&http_status)
        .then(|| content_type_matches(candidate.response_types, content_type.as_deref()));

    Ok(Report {
        provider: candidate.provider,
        candidate_path: candidate.path,
        probe_method: "cli_direct",
        request_model: model.to_string(),
        auth_mode: auth_mode.map(str::to_string),
        upstream_origin: client.base_url().to_string(),
        http_status,
        content_type,
        response_bytes,
        content_type_accepted,
        upstream_error_type,
        upstream_error_code,
        signal_source: "provider",
        measured: "provider_media_endpoint",
        provider_signal: true,
        upstream_contacted: true,
        captured_on: today(),
    })
}

/// The two error fields a JSON body may carry.
///
/// Two shapes are read. OpenAI nests them under an `error` object. The x.ai API
/// puts a `code` at the top level beside a string `error`, which the first live
/// probe showed: reading only the nested shape reported nothing for a refusal
/// that did name its reason. A null now means neither shape carried the field,
/// not that the body was unread.
fn error_fields(body: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return (None, None);
    };
    let text = |node: Option<&serde_json::Value>, name: &str| {
        node.and_then(|node| node.get(name))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let error = value.get("error");
    (
        text(error, "type").or_else(|| text(Some(&value), "type")),
        text(error, "code").or_else(|| text(Some(&value), "code")),
    )
}

/// How a content-type verdict reads in the table.
fn accepted_text(accepted: Option<bool>) -> &'static str {
    match accepted {
        Some(true) => "yes",
        Some(false) => "no (content type mismatch)",
        None => "-",
    }
}

/// Render a report as an aligned label/value table.
pub fn render(report: &Report) -> String {
    let text = |value: &Option<String>| value.clone().unwrap_or_else(|| "-".to_string());
    let rows: [(&str, String); 17] = [
        ("provider", report.provider.as_str().to_string()),
        ("candidate_path", report.candidate_path.to_string()),
        ("probe_method", report.probe_method.to_string()),
        ("request_model", report.request_model.clone()),
        ("auth_mode", text(&report.auth_mode)),
        ("upstream_origin", report.upstream_origin.clone()),
        ("http_status", report.http_status.to_string()),
        ("content_type", text(&report.content_type)),
        ("response_bytes", report.response_bytes.to_string()),
        (
            "content_type_accepted",
            accepted_text(report.content_type_accepted).to_string(),
        ),
        ("upstream_error_type", text(&report.upstream_error_type)),
        ("upstream_error_code", text(&report.upstream_error_code)),
        ("signal_source", report.signal_source.to_string()),
        ("measured", report.measured.to_string()),
        ("provider_signal", report.provider_signal.to_string()),
        ("upstream_contacted", report.upstream_contacted.to_string()),
        ("captured_on", report.captured_on.clone()),
    ];

    // The table and the JSON must name the same fields, or a reader of one
    // form would learn less than a reader of the other.
    debug_assert_eq!(
        rows.iter().map(|(label, _)| *label).collect::<Vec<_>>(),
        REPORT_KEYS.to_vec(),
        "every report field needs a table row"
    );

    let mut out = format!("{:<22}{}\n", "FIELD", "VALUE");
    for (label, value) in rows {
        out.push_str(&format!("{label:<22}{value}\n"));
    }
    out
}

/// The UTC date, for the record.
fn today() -> String {
    crate::timeutil::format_rfc3339(crate::timeutil::now_unix())[..10].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    use crate::auth::refresh::TokenError;
    use crate::config::Timeouts;

    /// A request the stub provider received.
    #[derive(Debug, Clone)]
    struct Seen {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }
    }

    /// A stub provider listening on loopback.
    ///
    /// Every probe here points at this stub, so no test touches a real
    /// provider, a real credential, or the network.
    struct Stub {
        port: u16,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    impl Stub {
        fn start(status: u16, content_type: Option<&'static str>, body: &'static str) -> Stub {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("the stub binds");
            let port = listener.local_addr().expect("the stub address").port();
            let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&seen);

            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    let sink = Arc::clone(&sink);
                    std::thread::spawn(move || {
                        let _ = serve(stream, sink, status, content_type, body);
                    });
                }
            });

            Stub { port, seen }
        }

        fn base_url(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        fn client(&self) -> UpstreamClient {
            UpstreamClient::for_endpoint(&self.base_url(), &[], Timeouts::default())
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().expect("the stub sink").clone()
        }
    }

    /// Serve one request and answer with the fixed reply.
    fn serve(
        mut stream: std::net::TcpStream,
        sink: Arc<Mutex<Vec<Seen>>>,
        status: u16,
        content_type: Option<&'static str>,
        body: &'static str,
    ) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut request_line = String::new();
        reader.read_line(&mut request_line)?;
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let path = parts.next().unwrap_or_default().to_string();

        let mut headers: Vec<(String, String)> = Vec::new();
        let mut length = 0usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                let name = name.trim().to_string();
                let value = value.trim().to_string();
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.parse().unwrap_or(0);
                }
                headers.push((name, value));
            }
        }

        let mut request_body = vec![0u8; length];
        if length > 0 {
            reader.read_exact(&mut request_body)?;
        }
        sink.lock().expect("the stub sink").push(Seen {
            method,
            path,
            headers,
            body: String::from_utf8_lossy(&request_body).to_string(),
        });

        let mut reply = format!(
            "HTTP/1.1 {status} STATUS\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        if let Some(content_type) = content_type {
            reply.push_str(&format!("Content-Type: {content_type}\r\n"));
        }
        reply.push_str("\r\n");
        reply.push_str(body);
        stream.write_all(reply.as_bytes())?;
        stream.flush()
    }

    /// A token provider that always hands out a token.
    struct FixedToken(&'static str);

    impl TokenProvider for FixedToken {
        fn token(&self) -> Result<String, TokenError> {
            Ok(self.0.to_string())
        }

        fn refresh(&self, _failed: &str) -> Result<String, TokenError> {
            Ok(self.0.to_string())
        }
    }

    /// A token provider for a machine with no credential.
    struct NoToken;

    impl TokenProvider for NoToken {
        fn token(&self) -> Result<String, TokenError> {
            Err(TokenError::NotLoggedIn)
        }

        fn refresh(&self, _failed: &str) -> Result<String, TokenError> {
            Err(TokenError::NotLoggedIn)
        }
    }

    fn probe_xai(stub: &Stub, model: &str) -> Result<Report, ProbeError> {
        probe(
            &stub.client(),
            &FixedToken("test-token"),
            candidate(ProviderId::Xai),
            model,
            Some("api"),
            None,
        )
    }

    #[test]
    fn a_200_json_answer_is_a_provider_signal_with_no_body_text() {
        let body = r#"{"created":1,"data":[{"url":"https://example.invalid/synthetic.png"}],"marker":"BODYTEXTMARKER"}"#;
        let stub = Stub::start(200, Some("application/json"), body);
        let report = probe_xai(&stub, "grok-imagine-image-2.0").expect("the probe reports");

        assert_eq!(report.signal_source, "provider");
        assert!(report.provider_signal);
        assert!(report.upstream_contacted);
        assert_eq!(report.probe_method, "cli_direct");
        assert_eq!(report.measured, "provider_media_endpoint");
        assert_eq!(report.http_status, 200);
        assert_eq!(report.response_bytes, body.len() as u64);
        assert_eq!(report.content_type.as_deref(), Some("application/json"));
        assert_eq!(report.content_type_accepted, Some(true));
        assert_eq!(report.upstream_origin, stub.base_url());
        assert_eq!(report.request_model, "grok-imagine-image-2.0");
        assert_eq!(report.candidate_path, "/v1/images/generations");
        assert_eq!(report.auth_mode.as_deref(), Some("api"));

        let table = render(&report);
        let json = serde_json::to_string(&report).expect("the report serializes");
        for text in [&table, &json] {
            assert!(
                !text.contains("BODYTEXTMARKER"),
                "the body text reached the output: {text}"
            );
            assert!(
                !text.contains("synthetic.png"),
                "the body text reached the output: {text}"
            );
        }

        let seen = stub.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/v1/images/generations");
        assert_eq!(seen[0].header("authorization"), Some("Bearer test-token"));
        assert_eq!(
            seen[0].header("content-type"),
            Some("application/json"),
            "the probe must send the content type the endpoint expects"
        );
        let sent: serde_json::Value =
            serde_json::from_str(&seen[0].body).expect("the request body is JSON");
        assert_eq!(sent["model"], "grok-imagine-image-2.0");
    }

    #[test]
    fn a_401_keeps_the_error_type_and_code_without_the_body() {
        let body = r#"{"error":{"type":"invalid_request_error","code":"invalid_api_key","message":"SECRETMESSAGE"}}"#;
        let stub = Stub::start(401, Some("application/json"), body);
        let report = probe_xai(&stub, "grok-imagine-image-2.0").expect("the probe reports");

        assert_eq!(report.http_status, 401);
        assert_eq!(
            report.upstream_error_type.as_deref(),
            Some("invalid_request_error")
        );
        assert_eq!(
            report.upstream_error_code.as_deref(),
            Some("invalid_api_key")
        );
        assert_eq!(
            report.content_type_accepted, None,
            "a non-2xx answer has no content-type verdict"
        );

        let table = render(&report);
        let json = serde_json::to_string(&report).expect("the report serializes");
        for text in [&table, &json] {
            assert!(
                !text.contains("SECRETMESSAGE"),
                "the error message reached the output: {text}"
            );
        }

        // The auth helper refreshes once after a 401 and sends again.
        assert_eq!(stub.seen().len(), 2);
    }

    #[test]
    fn a_top_level_code_is_read_when_the_error_is_a_string() {
        // x.ai answers with a top-level `code` beside a string `error`. Reading
        // only a nested `error.type`/`error.code` left a live 400 unattributable.
        let body = r#"{"code":"invalid_request_error","error":"SECRETMESSAGE"}"#;
        let stub = Stub::start(400, Some("application/json"), body);
        let report = probe_xai(&stub, "grok-imagine-image-2.0").expect("the probe reports");

        assert_eq!(report.http_status, 400);
        assert_eq!(
            report.upstream_error_code.as_deref(),
            Some("invalid_request_error")
        );
        assert_eq!(report.upstream_error_type, None);

        let table = render(&report);
        let json = serde_json::to_string(&report).expect("the report serializes");
        for text in [&table, &json] {
            assert!(!text.contains("SECRETMESSAGE"), "{text}");
        }
    }

    #[test]
    fn a_404_records_the_status_and_the_code_without_concluding_anything() {
        let body = r#"{"error":{"type":"invalid_request_error","code":"model_not_found"}}"#;
        let stub = Stub::start(404, Some("application/json"), body);
        let report = probe_xai(&stub, "not-a-model").expect("the probe reports");

        assert_eq!(report.http_status, 404);
        assert_eq!(
            report.upstream_error_code.as_deref(),
            Some("model_not_found")
        );
        assert_eq!(report.content_type_accepted, None);

        // A 404 names either the model or the path. The report says which
        // model was sent and stops there; it does not turn the status into a
        // claim about the endpoint.
        assert_eq!(report.request_model, "not-a-model");
        let table = render(&report).to_ascii_lowercase();
        assert!(!table.contains("unsupported"), "{table}");
        assert!(!table.contains("not available"), "{table}");
    }

    #[test]
    fn a_200_with_the_wrong_content_type_is_a_mismatch_not_a_success() {
        let stub = Stub::start(200, Some("text/html"), "<html>BODYTEXTMARKER</html>");
        let report = probe_xai(&stub, "grok-imagine-image-2.0").expect("the probe reports");

        assert_eq!(report.http_status, 200);
        assert_eq!(report.content_type.as_deref(), Some("text/html"));
        assert_eq!(report.content_type_accepted, Some(false));

        let table = render(&report);
        assert!(table.contains("content type mismatch"), "{table}");
        assert!(!table.contains("BODYTEXTMARKER"), "{table}");
    }

    #[test]
    fn a_missing_token_is_a_named_error_rather_than_a_zeroed_report() {
        let stub = Stub::start(200, Some("application/json"), "{}");
        let err = probe(
            &stub.client(),
            &NoToken,
            candidate(ProviderId::OpenAi),
            "gpt-image-2.5-sunburst",
            None,
            None,
        )
        .expect_err("a probe with no credential fails");

        assert!(matches!(err, ProbeError::NotSignedIn(_)), "{err:?}");
        assert!(err.to_string().contains("not logged in"), "{err}");
        assert!(
            stub.seen().is_empty(),
            "no request may reach the provider without a credential"
        );
    }

    #[test]
    fn the_default_body_is_the_shape_each_provider_documents() {
        let payload = request_body(candidate(ProviderId::Xai), "grok-imagine-image-2.0", None)
            .expect("a body");
        let value: serde_json::Value = serde_json::from_slice(&payload).expect("the body is JSON");
        assert_eq!(value["model"], "grok-imagine-image-2.0");
        assert_eq!(value["n"], 1);
        assert!(value["prompt"].is_string());
        assert!(
            value.get("size").is_none(),
            "x.ai answers 400 to an OpenAI-shaped `size`, which is not a verdict on the model"
        );

        let payload = request_body(
            candidate(ProviderId::OpenAi),
            "gpt-image-2.5-sunburst",
            None,
        )
        .expect("a body");
        let value: serde_json::Value = serde_json::from_slice(&payload).expect("the body is JSON");
        assert_eq!(value["model"], "gpt-image-2.5-sunburst");
        assert_eq!(value["size"], "1024x1024");
    }

    #[test]
    fn a_supplied_body_keeps_its_fields_and_takes_the_named_model() {
        let supplied = br#"{"prompt":"a synthetic request","model":"stale-model","n":2}"#;
        let payload = request_body(
            candidate(ProviderId::OpenAi),
            "gpt-image-2.5-sunburst",
            Some(supplied),
        )
        .expect("a body");
        let value: serde_json::Value = serde_json::from_slice(&payload).expect("the body is JSON");
        assert_eq!(value["model"], "gpt-image-2.5-sunburst");
        assert_eq!(value["prompt"], "a synthetic request");
        assert_eq!(value["n"], 2);
    }

    #[test]
    fn a_supplied_body_that_is_not_an_object_is_refused() {
        for supplied in [&b"[1,2]"[..], &b"not json"[..]] {
            let err = request_body(
                candidate(ProviderId::Xai),
                "grok-imagine-image-2.0",
                Some(supplied),
            )
            .expect_err("a non-object body is refused");
            assert!(matches!(err, ProbeError::InvalidBody(_)), "{err:?}");
        }
    }

    #[test]
    fn a_model_slug_with_a_quote_or_a_space_never_reaches_a_body() {
        for model in ["grok 2", "grok\"2", "grok;2", "grok{2}", ""] {
            let err = request_body(candidate(ProviderId::Xai), model, None)
                .expect_err("the slug is refused");
            assert!(
                matches!(err, ProbeError::InvalidModel(_)),
                "{model}: {err:?}"
            );
        }
    }

    #[test]
    fn an_explicit_path_must_name_the_candidate() {
        let route = candidate(ProviderId::Xai);
        assert!(matches_path(route, "/v1/images/generations"));
        assert!(matches_path(route, "/images/generations"));
        assert!(!matches_path(route, "/v1/images/edits"));
    }

    #[test]
    fn the_report_produces_exactly_the_declared_keys() {
        let report = Report {
            provider: ProviderId::Xai,
            candidate_path: "/v1/images/generations",
            probe_method: "cli_direct",
            request_model: "fixture-model".to_string(),
            auth_mode: Some("api".to_string()),
            upstream_origin: "https://example.invalid".to_string(),
            http_status: 200,
            content_type: Some("application/json".to_string()),
            response_bytes: 2,
            content_type_accepted: Some(true),
            upstream_error_type: None,
            upstream_error_code: None,
            signal_source: "provider",
            measured: "provider_media_endpoint",
            provider_signal: true,
            upstream_contacted: true,
            captured_on: "2026-11-27".to_string(),
        };

        let value = serde_json::to_value(&report).expect("the report serializes");
        let mut reported: Vec<&str> = value
            .as_object()
            .expect("the report is an object")
            .keys()
            .map(String::as_str)
            .collect();
        let mut declared: Vec<&str> = REPORT_KEYS.to_vec();
        reported.sort_unstable();
        declared.sort_unstable();
        assert_eq!(
            reported, declared,
            "REPORT_KEYS must name every field the report serializes"
        );
    }
}
