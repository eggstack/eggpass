//! Some providers force streaming or expose only the Responses API,
//! so Chat Completions requests need stream aggregation or translation.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use serde_json::{Value, json};

use crate::provider::NativePaths;
use crate::upstream::{self, Method, UpstreamError};

use super::{
    Request, Response, ServerContext, aggregator,
    aggregator::Aggregated,
    openai_error, openai_error_with_code, sse,
    translate::{self, ResponsesToChatStream},
};

/// Handle `POST /v1/chat/completions` and `POST /v1/responses`.
pub fn complete(request: &Request, context: &ServerContext) -> Response {
    let model = extract_model(&request.body);
    if model.is_empty() {
        return missing_model_error();
    }

    let provider_id = context.provider_for(&model);
    let Some(handle) = context.providers.get(&provider_id) else {
        return openai_error(
            404,
            &format!("no provider is signed in for model `{model}`"),
            "invalid_request_error",
        );
    };

    let (path, query) = upstream::normalize_target(&request.target);
    let forwarded = upstream::sanitize_headers(&request.headers);

    // Translate only when the provider and client API shapes differ; a Responses-only
    // provider must receive native `/v1/responses` requests unchanged.
    let native = match handle.spec.native_paths {
        NativePaths::Both => true,
        NativePaths::ResponsesOnly => path == "/v1/responses",
    };
    let upstream_path = if native {
        path.clone()
    } else {
        "/v1/responses".to_string()
    };

    let wants_stream = body_wants_stream(&request.body);

    let body = if native {
        request.body.clone()
    } else {
        match translate::chat_request_to_responses(&request.body) {
            Ok(body) => body,
            Err(err) => {
                return openai_error_with_code(
                    400,
                    err.message(),
                    "invalid_request_error",
                    Some(err.code()),
                );
            }
        }
    };

    let body = apply_policy(&body, &handle.spec.policy);

    let target = upstream::build_path(&upstream_path, &query);

    if !context.take_upstream_slot() {
        return openai_error(
            503,
            "too many requests are in flight; try again in a moment",
            "server_error",
        );
    }

    let mut response = match upstream::send_with_auth(
        &handle.upstream,
        handle.tokens.as_ref(),
        Method::Post,
        &target,
        &forwarded,
        Some(&body),
    ) {
        Ok(response) => response,
        Err(UpstreamError::Token(err)) => {
            context.release_upstream_slot();
            context.record_inference(provider_id, 401);
            return openai_error(
                401,
                &format!("{}: {err}", handle.spec.display_name),
                "invalid_request_error",
            );
        }
        Err(err) => {
            context.release_upstream_slot();
            context.record_inference(provider_id, 502);
            return openai_error(502, &err.to_string(), "server_error");
        }
    };

    let status = response.status;
    let content_type = response
        .header("Content-Type")
        .unwrap_or("application/json")
        .to_string();
    let headers = super::forwarded_headers(&response.headers);

    // Rejected requests can be plain JSON even when streaming is forced; parse them as
    // errors or upstream 4xx responses would be misreported as server errors.
    if status >= 400 {
        context.release_upstream_slot();
        let bytes = match response.read_to_vec() {
            Ok(bytes) => bytes,
            Err(err) => {
                context.record_inference(provider_id, 502);
                return openai_error(
                    502,
                    &format!("could not read the upstream response: {err}"),
                    "server_error",
                );
            }
        };
        let response = upstream_error(status, &bytes);
        context.record_inference(provider_id, response.status);
        return response;
    }

    // Responses streams may omit Content-Type; forced streaming also identifies the
    // expected stream when headers are absent, while unforced streams rely on the header.
    let is_event_stream =
        content_type.starts_with("text/event-stream") || handle.spec.policy.force_stream;

    if is_event_stream {
        let body = response.body;

        if wants_stream {
            // Keep the upstream slot until the client stream ends; it remains in flight.
            let inner: Box<dyn Read + Send + 'static> = if native {
                body
            } else {
                Box::new(ResponsesToChatStream::new(body))
            };
            let stream = ReleasingStream::new(inner, context.upstream_in_flight.clone());
            // Record upstream success before streaming; later downstream read failures do not
            // change the response the provider answered.
            context.record_inference(provider_id, status);
            return sse::stream(headers, Box::new(stream));
        }

        let aggregated = match aggregator::aggregate_responses(body) {
            Ok(aggregated) => aggregated,
            Err(err) => {
                context.release_upstream_slot();
                context.record_inference(provider_id, 502);
                return openai_error(502, &err, "server_error");
            }
        };
        context.release_upstream_slot();

        return match aggregated {
            Aggregated::Completed(value) => {
                let bytes = serde_json::to_vec(&value).unwrap_or_default();
                let bytes = if native {
                    bytes
                } else {
                    match translate::responses_to_chat_completion(&bytes) {
                        Ok(bytes) => bytes,
                        Err(err) => {
                            context.record_inference(provider_id, 502);
                            return openai_error_with_code(
                                502,
                                err.message(),
                                "server_error",
                                Some(err.code()),
                            );
                        }
                    }
                };
                context.record_inference(provider_id, 200);
                Response::bytes(200, headers, bytes)
            }
            Aggregated::Failed { code, message } => {
                let failure = upstream_failure(code.as_deref(), &message);
                context.record_inference(provider_id, failure.status);
                failure
            }
            Aggregated::Incomplete => {
                context.record_inference(provider_id, 502);
                openai_error(
                    502,
                    "the upstream stream ended without a completed response",
                    "server_error",
                )
            }
        };
    }

    let bytes = match response.read_to_vec() {
        Ok(bytes) => bytes,
        Err(err) => {
            context.release_upstream_slot();
            context.record_inference(provider_id, 502);
            return openai_error(
                502,
                &format!("could not read the upstream response: {err}"),
                "server_error",
            );
        }
    };
    context.release_upstream_slot();

    // Preserve successful native responses byte-for-byte; classify only translated bodies
    // so native error payloads remain in the client's provider-specific shape.
    if !native
        && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
        && let Aggregated::Failed { code, message } = aggregator::classify_plain(&value)
    {
        let failure = upstream_failure(code.as_deref(), &message);
        context.record_inference(provider_id, failure.status);
        return failure;
    }

    let bytes = if native {
        bytes
    } else {
        match translate::responses_to_chat_completion(&bytes) {
            Ok(bytes) => bytes,
            Err(err) => {
                context.record_inference(provider_id, 502);
                return openai_error_with_code(
                    502,
                    err.message(),
                    "server_error",
                    Some(err.code()),
                );
            }
        }
    };

    // Record the status the client received, including translation failures.
    context.record_inference(provider_id, status);
    Response::bytes(status, headers, bytes)
}

/// Map upstream Responses errors consistently for plain and aggregated responses.
fn upstream_failure(code: Option<&str>, message: &str) -> Response {
    let (status, kind) = aggregator::status_for_code(code);
    openai_error_with_code(status, message, kind, code)
}

/// Preserve upstream status, type, and code so permanent errors such as model-not-found
/// are not misreported as retryable server failures.
pub(crate) fn upstream_error(status: u16, body: &[u8]) -> Response {
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let error = parsed.as_ref().and_then(|value| value.get("error"));

    let code = error
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let message = error
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            // Rejected parameters may use `detail` without an `error` object.
            parsed
                .as_ref()
                .and_then(|value| value.get("detail"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("the upstream answered with HTTP {status}"));

    let kind = match error
        .and_then(|error| error.get("type"))
        .and_then(Value::as_str)
    {
        Some("invalid_request_error") => "invalid_request_error",
        Some("rate_limit_error") => "rate_limit_error",
        Some("authentication_error") => "authentication_error",
        Some("permission_error") => "permission_error",
        Some("server_error") => "server_error",
        _ => match status {
            401 => "authentication_error",
            403 => "permission_error",
            429 => "rate_limit_error",
            400..=499 => "invalid_request_error",
            _ => "server_error",
        },
    };

    let status = match status {
        400..=599 => status,
        _ => 502,
    };

    openai_error_with_code(status, &message, kind, code.as_deref())
}

fn apply_policy(body: &[u8], policy: &crate::provider::RequestPolicy) -> Vec<u8> {
    if policy.strip_fields.is_empty()
        && !policy.force_stream
        && !policy.force_store_false
        && !policy.require_input_array
    {
        return body.to_vec();
    }

    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(object) = value.as_object_mut() else {
        return body.to_vec();
    };

    for field in policy.strip_fields {
        object.remove(*field);
    }
    if policy.force_stream {
        object.insert("stream".to_string(), json!(true));
    }
    if policy.force_store_false {
        object.insert("store".to_string(), json!(false));
    }
    if policy.require_input_array {
        // ChatGPT expects an input array; convert string-form conversations to that shape.
        if let Some(input) = object.get("input")
            && let Some(text) = input.as_str()
        {
            let message = json!({ "role": "user", "content": text });
            object.insert("input".to_string(), json!([message]));
        }
    }

    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

/// Answer before provider routing when the caller omitted a usable model.
fn missing_model_error() -> Response {
    openai_error_with_code(
        400,
        "the request body must be a JSON object with a model string",
        "invalid_request_error",
        Some("missing_model"),
    )
}

fn extract_model(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

fn body_wants_stream(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| value.get("stream").and_then(Value::as_bool))
        .unwrap_or(false)
}

pub fn forwarded_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    const SKIPPED: &[&str] = &[
        "transfer-encoding",
        "connection",
        "content-length",
        "keep-alive",
        "upgrade",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
    ];

    headers
        .iter()
        .filter(|(name, _)| !SKIPPED.contains(&name.to_ascii_lowercase().as_str()))
        .cloned()
        .collect()
}

/// Holds an upstream slot until its response stream ends.
pub(crate) struct ReleasingStream {
    inner: Box<dyn Read + Send + 'static>,
    counter: Option<Arc<AtomicUsize>>,
}

impl ReleasingStream {
    pub(crate) fn new(
        inner: Box<dyn Read + Send + 'static>,
        counter: Arc<AtomicUsize>,
    ) -> ReleasingStream {
        ReleasingStream {
            inner,
            counter: Some(counter),
        }
    }
}

impl Drop for ReleasingStream {
    fn drop(&mut self) {
        if let Some(counter) = self.counter.take() {
            counter.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

impl Read for ReleasingStream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::http::Body;

    fn body_bytes(response: &Response) -> &[u8] {
        match &response.body {
            Body::Bytes(bytes) => bytes,
            Body::Stream(_) => panic!("expected a complete body"),
        }
    }

    #[test]
    fn an_upstream_error_keeps_its_status_type_and_code() {
        // Preserve the provider's 400 model_not_found response; rewriting it to 502 would
        // invite retries for a model it cannot serve.
        let body = br#"{
            "detail": "The 'gpt-5-codex' model is not supported when using Codex with a ChatGPT account.",
            "error": {
                "type": "invalid_request_error",
                "code": "model_not_found",
                "message": "The 'gpt-5-codex' model is not supported when using Codex with a ChatGPT account."
            }
        }"#;

        let response = upstream_error(400, body);
        assert_eq!(response.status, 400);
        let value: Value = serde_json::from_slice(body_bytes(&response)).unwrap();
        assert_eq!(value["error"]["type"], "invalid_request_error");
        assert_eq!(value["error"]["code"], "model_not_found");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("not supported when using Codex")
        );
    }

    #[test]
    fn an_upstream_error_without_an_error_object_uses_its_detail() {
        let body = br#"{"detail":"Unsupported parameter: background"}"#;

        let response = upstream_error(400, body);
        assert_eq!(response.status, 400);
        let value: Value = serde_json::from_slice(body_bytes(&response)).unwrap();
        assert_eq!(value["error"]["type"], "invalid_request_error");
        assert_eq!(
            value["error"]["message"],
            "Unsupported parameter: background"
        );
    }

    #[test]
    fn an_upstream_error_keeps_a_rate_limit() {
        let body =
            br#"{"error":{"type":"rate_limit_error","code":"tokens","message":"slow down"}}"#;

        let response = upstream_error(429, body);
        assert_eq!(response.status, 429);
        let value: Value = serde_json::from_slice(body_bytes(&response)).unwrap();
        assert_eq!(value["error"]["type"], "rate_limit_error");
        assert_eq!(value["error"]["code"], "tokens");
    }

    #[test]
    fn the_model_is_read_out_of_the_body() {
        assert_eq!(
            extract_model(br#"{"model":"grok-4.7","messages":[]}"#),
            "grok-4.7"
        );
        assert_eq!(extract_model(b"not json"), "");
        assert_eq!(extract_model(br#"{"messages":[]}"#), "");
    }

    #[test]
    fn the_stream_flag_is_read_out_of_the_body() {
        assert!(body_wants_stream(br#"{"stream":true}"#));
        assert!(!body_wants_stream(br#"{"stream":false}"#));
        assert!(!body_wants_stream(br#"{}"#));
    }

    #[test]
    fn the_rejected_fields_are_stripped_and_the_required_ones_added() {
        let policy = crate::provider::RequestPolicy {
            strip_fields: crate::provider::openai::REJECTED_FIELDS,
            force_stream: true,
            force_store_false: true,
            require_input_array: true,
        };

        let body =
            br#"{"model":"gpt-5","temperature":0.7,"max_output_tokens":10,"metadata":{"a":1}}"#;
        let applied = apply_policy(body, &policy);
        let value: Value = serde_json::from_slice(&applied).unwrap();

        assert_eq!(value["model"], "gpt-5");
        assert!(value.get("temperature").is_none());
        assert!(value.get("metadata").is_none());
        assert_eq!(value["stream"], json!(true));
        assert_eq!(value["store"], json!(false));

        // Preserve client token limits; this route accepts `max_output_tokens`.
        assert_eq!(value["max_output_tokens"], 10);
    }

    #[test]
    fn the_rejected_fields_are_the_ones_the_route_rejects() {
        // Rejected fields must match the route; listing an accepted field would silently
        // alter client requests.
        for field in crate::provider::openai::REJECTED_FIELDS {
            assert!(
                !matches!(*field, "max_output_tokens"),
                "{field} is accepted by the route"
            );
        }
    }

    #[test]
    fn a_permissive_policy_leaves_the_body_alone() {
        let policy = crate::provider::RequestPolicy::default();
        let body = br#"{"model":"grok-4.7","temperature":0.7}"#;
        assert_eq!(apply_policy(body, &policy), body);
    }
    #[test]
    fn an_unmappable_output_is_a_502_with_its_translation_code() {
        let fixture = include_str!("../../tests/fixtures/media/responses-image-generation.json");
        let error = translate::responses_to_chat_completion(fixture.as_bytes()).unwrap_err();
        let response =
            openai_error_with_code(502, error.message(), "server_error", Some(error.code()));
        assert_eq!(response.status, 502);
        let value: Value = serde_json::from_slice(body_bytes(&response)).unwrap();
        assert_eq!(value["error"]["type"], "server_error");
        assert_eq!(value["error"]["code"], "unmappable_output_item");
    }

    #[test]
    fn a_missing_model_is_a_named_bad_request() {
        let response = missing_model_error();
        assert_eq!(response.status, 400);
        let value: Value = serde_json::from_slice(body_bytes(&response)).unwrap();
        assert_eq!(value["error"]["type"], "invalid_request_error");
        assert_eq!(value["error"]["code"], "missing_model");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("JSON object with a model string")
        );
    }
}
