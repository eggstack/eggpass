//! Translating between the Chat Completions and Responses shapes.
//!
//! Sign in with ChatGPT serves the **Responses** API only, and its
//! conversation has to arrive as an `input` array. A client that speaks Chat
//! Completions — which is most of them — therefore needs its request
//! translated on the way in and its answer translated on the way out.
//!
//! x.ai speaks both natively, so nothing is translated for it.

use super::parts::{self, Role};
use serde_json::{Value, json};
use std::fmt;
use std::io::{Read, Result as IoResult};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslateError {
    message: String,
    code: &'static str,
}
impl TranslateError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
    pub fn code(&self) -> &'static str {
        self.code
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}
impl fmt::Display for TranslateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

const CARRIED: &[&str] = &[
    "model",
    "tool_choice",
    "parallel_tool_calls",
    "reasoning",
    "max_output_tokens",
    "stream",
    "store",
    "service_tier",
];

pub fn chat_request_to_responses(body: &[u8]) -> Result<Vec<u8>, TranslateError> {
    let value: Value = serde_json::from_slice(body).map_err(|err| {
        TranslateError::new(
            "unsupported_parameter",
            format!("the request is not JSON: {err}"),
        )
    })?;
    let Some(object) = value.as_object() else {
        return Err(TranslateError::new(
            "unsupported_parameter",
            "the request body is not a JSON object",
        ));
    };
    let mut output = serde_json::Map::new();
    for (field, value) in object {
        if matches!(field.as_str(), "modalities" | "audio") && value.is_null() {
            // Optional output configuration serialized as null is unset.
            continue;
        }
        if field == "modalities" {
            let Some(modalities) = value.as_array() else {
                return Err(unsupported_parameter(
                    "modalities",
                    "must be an array containing only text for the translated path",
                ));
            };
            if modalities.is_empty() {
                return Err(unsupported_parameter(
                    "modalities",
                    "must contain text or use the native Responses API for other modalities",
                ));
            }
            if modalities
                .iter()
                .all(|modality| modality.as_str() == Some("text"))
            {
                // Text is the translated path's only output modality. It is
                // the default, so omit the Chat-only field rather than pass
                // it through to the Responses endpoint.
                continue;
            }
            if modalities
                .iter()
                .any(|modality| modality.as_str() == Some("audio"))
            {
                return Err(TranslateError::new(
                    "audio_requires_responses",
                    "audio output modalities require the native Responses API",
                ));
            }
            if modalities
                .iter()
                .any(|modality| modality.as_str() == Some("image"))
            {
                return Err(TranslateError::new(
                    "image_requires_responses",
                    "image output modalities require the native Responses API",
                ));
            }
            return Err(unsupported_parameter(
                "modalities",
                "contains a modality with no translated Chat Completions mapping",
            ));
        }
        if field == "audio" {
            return Err(TranslateError::new(
                "audio_requires_responses",
                "Chat audio output configuration requires the native Responses API",
            ));
        }
        if crate::provider::openai::REJECTED_FIELDS.contains(&field.as_str()) {
            // This is provider policy from the live route, not an omission; passing these through makes the upstream reject the whole request.
            continue;
        }
        if CARRIED.contains(&field.as_str()) {
            output.insert(
                field.clone(),
                if field == "tool_choice" {
                    flatten_tool_choice(value)
                } else {
                    value.clone()
                },
            );
            continue;
        }
        if !matches!(
            field.as_str(),
            "messages"
                | "tools"
                | "reasoning_effort"
                | "max_tokens"
                | "max_completion_tokens"
                | "response_format"
                | "n"
                | "stream_options"
                | "stop"
                | "seed"
                | "logit_bias"
                | "prediction"
                | "web_search_options"
                | "function_call"
                | "functions"
                | "logprobs"
                | "presence_penalty"
                | "frequency_penalty"
        ) {
            return Err(unsupported_parameter(
                field,
                "has no known Responses API mapping",
            ));
        }
    }
    if let Some(format) = object.get("response_format") {
        output.insert(
            "text".into(),
            json!({"format":map_response_format(format)?}),
        );
    }
    // A float 1.0 names the same single choice as the integer 1; anything
    // else has no Responses equivalent. `as_u64` returns `None` for floats,
    // so both spellings are checked.
    if let Some(n) = object.get("n").filter(|value| !value.is_null())
        && n.as_u64() != Some(1)
        && n.as_f64() != Some(1.0)
    {
        return Err(unsupported_parameter(
            "n",
            "Responses returns one choice per request",
        ));
    }
    if let Some(options) = object
        .get("stream_options")
        .filter(|value| !value.is_null())
    {
        let Some(options) = options.as_object() else {
            return Err(unsupported_parameter(
                "stream_options",
                "must be an object containing only include_usage",
            ));
        };
        for key in options.keys() {
            if key != "include_usage" {
                return Err(unsupported_parameter(
                    key,
                    "is not supported in stream_options",
                ));
            }
        }
    }
    for field in [
        "stop",
        "seed",
        "logit_bias",
        "prediction",
        "web_search_options",
        "function_call",
        "functions",
    ] {
        if object.contains_key(field) {
            let reason = match field {
                "stop" => "Responses has no stop-sequence equivalent",
                "seed" => "Responses does not accept a deterministic seed",
                "logit_bias" => "Responses has no token-bias equivalent",
                "prediction" => "Responses has no prediction parameter equivalent",
                "web_search_options" => "Responses web-search options are not Chat parameters",
                _ => "use the tools and tool_choice parameters instead",
            };
            return Err(unsupported_parameter(field, reason));
        }
    }
    if let Some(value) = object.get("logprobs").filter(|value| !value.is_null()) {
        match value.as_bool() {
            Some(false) => {}
            Some(true) => {
                return Err(unsupported_parameter(
                    "logprobs",
                    "Responses has no logprobs equivalent",
                ));
            }
            None => return Err(unsupported_parameter("logprobs", "must be a boolean")),
        }
    }
    for field in ["presence_penalty", "frequency_penalty"] {
        if let Some(value) = object.get(field).filter(|value| !value.is_null()) {
            let Some(value) = value.as_f64() else {
                return Err(unsupported_parameter(
                    field,
                    "must be zero because Responses has no penalty equivalent",
                ));
            };
            if value != 0.0 {
                return Err(unsupported_parameter(
                    field,
                    "Responses has no non-zero penalty equivalent",
                ));
            }
        }
    }
    if !output.contains_key("reasoning")
        && let Some(effort) = object.get("reasoning_effort")
    {
        let Some(effort) = effort.as_str() else {
            return Err(unsupported_parameter(
                "reasoning_effort",
                "must be a string",
            ));
        };
        output.insert(
            "reasoning".into(),
            json!({"effort":effort,"summary":"auto"}),
        );
    }
    if !output.contains_key("max_output_tokens")
        && let Some(limit) = object
            .get("max_completion_tokens")
            .or_else(|| object.get("max_tokens"))
    {
        let Some(limit) = limit.as_u64() else {
            return Err(unsupported_parameter(
                "max_tokens",
                "must be a non-negative integer",
            ));
        };
        output.insert("max_output_tokens".into(), json!(limit));
    }
    let mut instructions = Vec::new();
    let mut input = Vec::new();
    if let Some(messages_value) = object.get("messages") {
        let Some(messages) = messages_value.as_array() else {
            return Err(unsupported_parameter("messages", "must be an array"));
        };
        for message in messages {
            if !message.is_object() {
                return Err(unsupported_parameter(
                    "messages",
                    "each message must be an object",
                ));
            }
            let role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user");
            let content = message.get("content");
            match role {
                "system" => {
                    if let Some(text) = parts::content_text(content)? {
                        instructions.push(text);
                    }
                }
                "developer" => {
                    let content = parts::to_responses_parts(Role::Developer, content)?;
                    if !content.is_empty() {
                        input.push(json!({"role":"developer","content":content}));
                    }
                }
                "tool" => {
                    let call_id = message
                        .get("tool_call_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let output_text = parts::content_text(content)?.unwrap_or_default();
                    input.push(json!({"type":"function_call_output","call_id":call_id,"output":output_text}));
                }
                "assistant" => {
                    let content = parts::to_responses_parts(Role::Assistant, content)?;
                    let only_empty_text = !content.is_empty()
                        && content.iter().all(|part| {
                            part.get("type").and_then(Value::as_str) == Some("output_text")
                                && part.get("text").and_then(Value::as_str) == Some("")
                        });
                    if !content.is_empty() && !only_empty_text {
                        input.push(json!({"role":"assistant","content":content}));
                    }
                    if let Some(calls) = message.get("tool_calls") {
                        let Some(calls) = calls.as_array() else {
                            return Err(unsupported_parameter("tool_calls", "must be an array"));
                        };
                        for call in calls {
                            input.push(convert_tool_call(call)?);
                        }
                    }
                }
                _ => {
                    let content = parts::to_responses_parts(Role::User, content)?;
                    if !content.is_empty() {
                        input.push(json!({"role":"user","content":content}));
                    }
                }
            }
        }
    }
    if !instructions.is_empty() {
        output.insert("instructions".into(), json!(instructions.join("\n\n")));
    }
    output.insert("input".into(), Value::Array(input));
    if let Some(tools) = object.get("tools") {
        let Some(tools) = tools.as_array() else {
            return Err(unsupported_parameter("tools", "must be an array"));
        };
        let converted = tools
            .iter()
            .map(convert_tool)
            .collect::<Result<Vec<_>, _>>()?;
        if !converted.is_empty() {
            output.insert("tools".into(), Value::Array(converted));
        }
    }
    serde_json::to_vec(&Value::Object(output))
        .map_err(|err| TranslateError::new("unsupported_parameter", err.to_string()))
}

fn unsupported_parameter(field: &str, reason: &str) -> TranslateError {
    TranslateError::new(
        "unsupported_parameter",
        format!("unsupported parameter {field}: {reason}"),
    )
}
fn map_response_format(value: &Value) -> Result<Value, TranslateError> {
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return Err(unsupported_parameter(
            "response_format",
            "requires a string type",
        ));
    };
    match kind {
        "json_object" | "text" => Ok(json!({"type":kind})),
        "json_schema" => {
            let Some(schema) = value.get("json_schema").and_then(Value::as_object) else {
                return Err(unsupported_parameter(
                    "response_format.json_schema",
                    "must be an object",
                ));
            };
            let mut mapped = json!({"type":"json_schema"});
            for key in ["name", "schema", "strict", "description"] {
                if let Some(value) = schema.get(key) {
                    mapped[key] = value.clone();
                }
            }
            Ok(mapped)
        }
        other => Err(unsupported_parameter(
            "response_format.type",
            &format!("unknown type {other}"),
        )),
    }
}
fn flatten_tool_choice(value: &Value) -> Value {
    if value.get("type").and_then(Value::as_str) == Some("function")
        && let Some(name) = value
            .get("function")
            .and_then(|function| function.get("name"))
    {
        return json!({"type":"function","name":name});
    }
    value.clone()
}
fn convert_tool(tool: &Value) -> Result<Value, TranslateError> {
    let Some(kind) = tool.get("type").and_then(Value::as_str) else {
        return Ok(tool.clone());
    };
    if kind == "image_generation" {
        return Err(TranslateError::new(
            "image_requires_responses",
            "image_generation tools require the native Responses API",
        ));
    }
    if kind.starts_with("audio") {
        return Err(TranslateError::new(
            "audio_requires_responses",
            format!("{kind} tools require the native Responses API"),
        ));
    }
    if kind != "function" {
        return Ok(tool.clone());
    }
    let Some(function) = tool.get("function") else {
        return Err(unsupported_parameter(
            "tools.function",
            "function definition is missing",
        ));
    };
    let Some(name) = function.get("name").and_then(Value::as_str) else {
        return Err(unsupported_parameter(
            "tools.function.name",
            "function name is required",
        ));
    };
    let mut converted = json!({"type":"function","name":name});
    if let Some(description) = function.get("description") {
        converted["description"] = description.clone();
    }
    if let Some(parameters) = function.get("parameters") {
        converted["parameters"] = parameters.clone();
    }
    if let Some(strict) = function.get("strict") {
        converted["strict"] = strict.clone();
    }
    Ok(converted)
}

/// Convert one Chat Completions tool call into the Responses shape.
/// The Responses API uses call_id to match a tool result to this call.
fn convert_tool_call(call: &Value) -> Result<Value, TranslateError> {
    let Some(function) = call.get("function") else {
        return Err(unsupported_parameter(
            "tool_calls.function",
            "function call data is missing",
        ));
    };
    let Some(name) = function.get("name").and_then(Value::as_str) else {
        return Err(unsupported_parameter(
            "tool_calls.function.name",
            "function name is required",
        ));
    };
    let arguments = function
        .get("arguments")
        .and_then(Value::as_str)
        .unwrap_or("{}");
    let call_id = call.get("id").and_then(Value::as_str).unwrap_or_default();
    Ok(json!({"type":"function_call","call_id":call_id,"name":name,"arguments":arguments}))
}

/// Convert a Responses response into a Chat Completions response.
pub fn responses_to_chat_completion(body: &[u8]) -> Result<Vec<u8>, TranslateError> {
    let value: Value = serde_json::from_slice(body).map_err(|err| {
        TranslateError::new(
            "unmappable_output_item",
            format!("the response is not JSON: {err}"),
        )
    })?;
    let text = response_text(&value);
    let mut content = Value::String(text);
    let mut parts = Vec::new();
    if let Some(output) = value.get("output").and_then(Value::as_array) {
        for item in output {
            let kind = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let id = item.get("id").and_then(Value::as_str).unwrap_or("unknown");
            if kind == "function_call" || kind == "reasoning" {
                // Tool calls and thinking are projected separately via
                // response_tool_calls / response_reasoning below.
                continue;
            }
            if kind != "message" {
                return Err(TranslateError::new(
                    "unmappable_output_item",
                    format!(
                        "Responses output item {kind} (id {id}) has no Chat Completions equivalent"
                    ),
                ));
            }
            for part in item
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                match part.get("type").and_then(Value::as_str).unwrap_or("unknown") {
                    "output_text" => {
                        // Web-search citations arrive as `annotations` on the text part. The Chat
                        // Completions string shape has nowhere to carry them, so a populated
                        // list is named rather than stripped.
                        if part.get("annotations").and_then(Value::as_array).is_some_and(|list| !list.is_empty()) {
                            return Err(TranslateError::new("unmappable_output_item", format!("Responses output content part output_text in item {id} carries annotations with no Chat Completions equivalent")));
                        }
                        parts.push(json!({"type":"text","text":part.get("text").and_then(Value::as_str).unwrap_or("")}));
                    }
                    "refusal" => parts.push(json!({"type":"refusal","refusal":part.get("refusal").and_then(Value::as_str).unwrap_or("")})),
                    other => return Err(TranslateError::new("unmappable_output_item", format!("Responses output content part {other} in item {id} has no Chat Completions equivalent"))),
                }
            }
        }
    }
    if parts
        .iter()
        .any(|part| part.get("type").and_then(Value::as_str) == Some("refusal"))
    {
        content = Value::Array(parts);
    }
    let tool_calls = response_tool_calls(&value)?;
    let mut reason = finish_reason(&value);
    if !tool_calls.is_empty() {
        reason = "tool_calls";
    }
    let mut choices = vec![
        json!({"index":0,"message":{"role":"assistant","content":content},"finish_reason":reason}),
    ];
    if !tool_calls.is_empty() {
        choices[0]["message"]["tool_calls"] = Value::Array(tool_calls);
    }
    let reasoning = response_reasoning(&value);
    if !reasoning.is_empty() {
        choices[0]["message"]["reasoning_content"] = json!(reasoning);
    }
    let upstream_error = value.get("error").filter(|error| !error.is_null());
    if upstream_error.is_some() {
        choices[0]["message"] = json!({"role":"assistant","content":Value::Null});
        choices[0]["finish_reason"] = json!("error");
    }
    let mut output = json!({"id":chat_id(value.get("id").and_then(Value::as_str)),"object":"chat.completion","created":now_unix(),"model":value.get("model").and_then(Value::as_str).unwrap_or(""),"choices":choices});
    if let Some(error) = upstream_error {
        let mut mapped = json!({
            "message": error.get("message").and_then(Value::as_str).unwrap_or("the request failed"),
            "type": error.get("type").and_then(Value::as_str).unwrap_or("server_error"),
        });
        if let Some(code) = error.get("code").and_then(Value::as_str) {
            mapped["code"] = json!(code);
        }
        output["error"] = mapped;
    }
    if let Some(usage) = responses_usage_to_chat(value.get("usage")) {
        output["usage"] = usage;
    }
    serde_json::to_vec(&output)
        .map_err(|err| TranslateError::new("unmappable_output_item", err.to_string()))
}

/// The tool calls in a Responses object.
///
/// The Responses API carries a tool call as an output item of type
/// `function_call`: the tool's name, the arguments it was given, and the
/// `call_id` that ties the call to the tool's answer. The Chat Completions
/// shape asks for the same thing in `message.tool_calls`.
///
/// The `call_id` is the client's handle on the call, so it is preferred over
/// the item's own id.
///
/// A call without a name is a named error, not a drop: an empty function name
/// is not a call a client can make, and omitting the item would turn a failed
/// answer into an empty success.
fn response_tool_calls(value: &Value) -> Result<Vec<Value>, TranslateError> {
    let Some(output) = value.get("output").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };

    let mut calls = Vec::new();
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            continue;
        }
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            return Err(nameless_function_call_error(item));
        };
        let arguments = item
            .get("arguments")
            .and_then(Value::as_str)
            .unwrap_or("{}");
        let id = item
            .get("call_id")
            .and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str))
            .unwrap_or_default();

        calls.push(json!({
            "id": id,
            "type": "function",
            "function": { "name": name, "arguments": arguments },
        }));
    }
    Ok(calls)
}

/// The named error for a `function_call` with no usable name.
fn nameless_function_call_error(item: &Value) -> TranslateError {
    let id = item
        .get("call_id")
        .and_then(Value::as_str)
        .or_else(|| item.get("id").and_then(Value::as_str))
        .unwrap_or("unknown");
    TranslateError::new(
        "unmappable_output_item",
        format!(
            "Responses output item function_call (id {id}) has no function name and cannot be mapped to a Chat Completions tool call"
        ),
    )
}

/// The assistant text in a Responses object.
pub fn response_text(value: &Value) -> String {
    let Some(output) = value.get("output").and_then(Value::as_array) else {
        return String::new();
    };

    let mut parts: Vec<String> = Vec::new();
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let Some(content) = item.get("content").and_then(Value::as_array) else {
            continue;
        };
        for part in content {
            if part.get("type").and_then(Value::as_str) == Some("output_text")
                && let Some(text) = part.get("text").and_then(Value::as_str)
            {
                parts.push(text.to_string());
            }
        }
    }
    parts.join("")
}

/// The thinking text in a Responses object.
///
/// The reasoning items carry a `summary` — a list of `summary_text` parts —
/// rather than the reasoning itself. The summary is what the upstream is
/// willing to hand over, so it is what a client is shown.
fn response_reasoning(value: &Value) -> String {
    let Some(output) = value.get("output").and_then(Value::as_array) else {
        return String::new();
    };

    let mut parts: Vec<String> = Vec::new();
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("reasoning") {
            continue;
        }
        let Some(summary) = item.get("summary").and_then(Value::as_array) else {
            continue;
        };
        for part in summary {
            if part.get("type").and_then(Value::as_str) == Some("summary_text")
                && let Some(text) = part.get("text").and_then(Value::as_str)
            {
                parts.push(text.to_string());
            }
        }
    }
    parts.join("\n\n")
}

/// The finish reason of a Responses object.
fn finish_reason(value: &Value) -> &'static str {
    match value.get("status").and_then(Value::as_str) {
        Some("incomplete") => "length",
        Some("failed") | Some("cancelled") => "error",
        _ => "stop",
    }
}

/// The usage of a Responses object, in the Chat Completions shape.
fn responses_usage_to_chat(usage: Option<&Value>) -> Option<Value> {
    let usage = usage?;
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let total = usage
        .get("total_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(input + output);

    Some(json!({
        "prompt_tokens": input,
        "completion_tokens": output,
        "total_tokens": total,
    }))
}

/// Turn a Responses id into a Chat Completions id.
fn chat_id(id: Option<&str>) -> String {
    match id {
        Some(id) => format!("chatcmpl-{}", id.trim_start_matches("resp_")),
        None => "chatcmpl-unknown".to_string(),
    }
}

/// The current time, in seconds since the unix epoch.
fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// A tool call the model asked for.
///
/// The upstream tells the story of a tool call across several events: the call
/// is announced, its arguments arrive in pieces, and the call is completed.
/// The pieces are tied together by the upstream's item id.
struct ToolCall {
    /// The upstream's item id, which its argument events name.
    item_id: String,
    /// The id the client matches the tool's answer against.
    call_id: String,
    /// The tool's name.
    name: String,
    /// The arguments seen so far.
    arguments: String,
    /// Whether the client has been told about this call.
    announced: bool,
}

/// Rewrites a Responses event stream into Chat Completions chunks.
///
/// The event stream is read a chunk at a time and rewritten on the way
/// through, so the client sees the chunks as they arrive rather than after
/// the whole answer has been received.
pub struct ResponsesToChatStream<R> {
    source: R,
    /// Bytes that have arrived but do not yet form a complete event.
    ///
    /// A buffer of *bytes* rather than a `String`, because a read boundary
    /// falls wherever the socket puts it and a multi-byte character can
    /// straddle one. Decoding per read would replace half a character with
    /// `U+FFFD`; the buffer is decoded only up to a blank line, which is an
    /// ASCII boundary and therefore a whole-character one.
    buffer: Vec<u8>,
    pending: Vec<u8>,
    finished: bool,
    id: String,
    model: String,
    created: i64,
    usage: Option<Value>,
    tool_calls: Vec<ToolCall>,
    emitted_answer: bool,
    unmappable_item: Option<String>,
    refusal_deltas: Vec<String>,
}

/// Detect annotations anywhere in a final/done stream event. Provider versions
/// may expose them on the annotation event, a completed content part, an item,
/// or the terminal response object.
fn has_populated_annotations(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, nested)| {
            (key == "annotations"
                && nested
                    .as_array()
                    .is_some_and(|annotations| !annotations.is_empty()))
                || has_populated_annotations(nested)
        }),
        Value::Array(values) => values.iter().any(has_populated_annotations),
        _ => false,
    }
}

impl<R: Read> ResponsesToChatStream<R> {
    /// Wrap an upstream event stream.
    pub fn new(source: R) -> ResponsesToChatStream<R> {
        ResponsesToChatStream {
            source,
            buffer: Vec::new(),
            pending: Vec::new(),
            finished: false,
            id: "chatcmpl-unknown".to_string(),
            model: String::new(),
            created: now_unix(),
            usage: None,
            tool_calls: Vec::new(),
            emitted_answer: false,
            unmappable_item: None,
            refusal_deltas: Vec::new(),
        }
    }

    /// One Chat Completions chunk.
    fn chunk(&self, delta: Value, finish_reason: Value) -> Vec<u8> {
        let chunk = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }],
        });
        encode_event(&chunk)
    }

    /// The tool call with this item id, if there is one.
    fn tool_call_index(&self, item_id: Option<&str>) -> Option<usize> {
        let item_id = item_id?;
        self.tool_calls
            .iter()
            .position(|call| call.item_id == item_id)
    }

    /// Note a tool call, and answer the index it is known by.
    ///
    /// A call that has not been seen before is given the next index; the
    /// Chat Completions shape numbers the calls in the order they arrive.
    fn register_tool_call(&mut self, item_id: &str, call_id: &str, name: &str) -> usize {
        if let Some(index) = self.tool_call_index(Some(item_id)) {
            return index;
        }
        self.tool_calls.push(ToolCall {
            item_id: item_id.to_string(),
            call_id: call_id.to_string(),
            name: name.to_string(),
            arguments: String::new(),
            announced: false,
        });
        self.tool_calls.len() - 1
    }

    /// Tell the client about a tool call, once.
    ///
    /// The client needs the call's id and name before the arguments, so the
    /// first chunk carries those and the arguments follow in their own chunks.
    fn announce_tool_call(&mut self, index: usize) -> Vec<u8> {
        let Some(call) = self.tool_calls.get(index) else {
            return Vec::new();
        };
        if call.announced {
            return Vec::new();
        }
        let delta = json!({
            "tool_calls": [{
                "index": index,
                "id": call.call_id,
                "type": "function",
                "function": { "name": call.name, "arguments": "" },
            }],
        });
        if let Some(call) = self.tool_calls.get_mut(index) {
            call.announced = true;
        }
        self.emitted_answer = true;
        self.chunk(delta, Value::Null)
    }

    /// Carry the arguments of a tool call across.
    ///
    /// The upstream sends the arguments twice: in pieces, and once whole. The
    /// pieces are sent on as they arrive; the whole copy is only sent when
    /// something is missing, so the client is not given the same arguments
    /// twice.
    fn carry_arguments(&mut self, index: usize, arguments: &str) -> Vec<u8> {
        if arguments.is_empty() {
            return Vec::new();
        }

        let seen = self
            .tool_calls
            .get(index)
            .map(|call| call.arguments.clone())
            .unwrap_or_default();

        // What the client still needs to see.
        let missing = if seen.is_empty() {
            arguments.to_string()
        } else if arguments.starts_with(&seen) {
            arguments[seen.len()..].to_string()
        } else {
            // The upstream changed its mind about the arguments. There is no
            // way to take the first copy back, so the first copy stands.
            String::new()
        };

        if missing.is_empty() {
            return Vec::new();
        }

        if let Some(call) = self.tool_calls.get_mut(index) {
            call.arguments.push_str(&missing);
        }

        let delta = json!({
            "tool_calls": [{
                "index": index,
                "function": { "arguments": missing },
            }],
        });
        self.emitted_answer = true;
        self.chunk(delta, Value::Null)
    }

    /// Translate one Responses event into the chunks it produces.
    fn translate_event(&mut self, event: &Value) -> Vec<u8> {
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");

        // The first event carries the response, and with it the id and model.
        if let Some(response) = event.get("response") {
            if let Some(id) = response.get("id").and_then(Value::as_str) {
                self.id = chat_id(Some(id));
            }
            if let Some(model) = response.get("model").and_then(Value::as_str) {
                self.model = model.to_string();
            }
        }

        if has_populated_annotations(event) {
            let item_id = event
                .get("item_id")
                .or_else(|| event.pointer("/item/id"))
                .and_then(Value::as_str);
            self.unmappable_item = Some(match item_id {
                Some(id) => format!(
                    "Responses stream event {kind} for item {id} carries annotations with no Chat Completions equivalent"
                ),
                None => format!(
                    "Responses stream event {kind} carries annotations with no Chat Completions equivalent"
                ),
            });
            // Let terminal events reach the terminal-error/suppression logic.
            if !matches!(kind, "response.completed" | "response.incomplete") {
                return Vec::new();
            }
        }
        if kind.starts_with("response.image_generation_call.") {
            let id = event
                .get("item_id")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            self.unmappable_item = Some(format!(
                "Responses output item image_generation_call (id {id}) has no Chat Completions equivalent"
            ));
            return Vec::new();
        }
        // Annotation events have nowhere to go in the Chat shape: a populated
        // annotation list is named rather than stripped.
        if kind == "response.output_text.annotation.added" {
            let id = event
                .get("item_id")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            self.unmappable_item = Some(format!(
                "Responses output content part output_text in item {id} carries annotations with no Chat Completions equivalent"
            ));
            return Vec::new();
        }
        if matches!(
            kind,
            "response.output_item.added" | "response.output_item.done"
        ) && let Some(item) = event.get("item")
        {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            // Function calls are announced by the arms below, reasoning arrives
            // as summary deltas, and message text arrives as output deltas.
            // Anything else has no Chat Completions equivalent and must fail
            // loud rather than vanish.
            if item_type != "function_call" && item_type != "reasoning" && item_type != "message" {
                let id = item.get("id").and_then(Value::as_str).unwrap_or("unknown");
                self.unmappable_item = Some(format!(
                    "Responses output item {item_type} (id {id}) has no Chat Completions equivalent"
                ));
                return Vec::new();
            }
        }
        match kind {
            "response.output_item.added" => {
                // A tool call starts. The name and the id come with it; the
                // arguments arrive as their own events.
                let Some(item) = event.get("item") else {
                    return Vec::new();
                };
                if item.get("type").and_then(Value::as_str) != Some("function_call") {
                    return Vec::new();
                }
                let item_id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                let call_id = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Some(name) = item.get("name").and_then(Value::as_str) else {
                    self.unmappable_item =
                        Some(nameless_function_call_error(item).message().to_string());
                    return Vec::new();
                };
                let index = self.register_tool_call(item_id, call_id, name);
                self.announce_tool_call(index)
            }
            "response.function_call_arguments.delta" => {
                let Some(delta) = event.get("delta").and_then(Value::as_str) else {
                    return Vec::new();
                };
                if delta.is_empty() {
                    return Vec::new();
                }
                let Some(index) =
                    self.tool_call_index(event.get("item_id").and_then(Value::as_str))
                else {
                    return Vec::new();
                };
                if let Some(call) = self.tool_calls.get_mut(index) {
                    call.arguments.push_str(delta);
                }
                let chunk = json!({
                    "tool_calls": [{
                        "index": index,
                        "function": { "arguments": delta },
                    }],
                });
                self.emitted_answer = true;
                self.chunk(chunk, Value::Null)
            }
            "response.function_call_arguments.done" => {
                let Some(arguments) = event.get("arguments").and_then(Value::as_str) else {
                    return Vec::new();
                };
                let Some(index) =
                    self.tool_call_index(event.get("item_id").and_then(Value::as_str))
                else {
                    return Vec::new();
                };
                self.carry_arguments(index, arguments)
            }
            "response.output_item.done" => {
                // The whole of a tool call.
                //
                // The upstream may finish a call without ever announcing it,
                // so the call is registered here as well.
                let Some(item) = event.get("item") else {
                    return Vec::new();
                };
                if item.get("type").and_then(Value::as_str) != Some("function_call") {
                    return Vec::new();
                }
                let item_id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                let call_id = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Some(name) = item.get("name").and_then(Value::as_str) else {
                    self.unmappable_item =
                        Some(nameless_function_call_error(item).message().to_string());
                    return Vec::new();
                };
                let index = self.register_tool_call(item_id, call_id, name);
                let mut out = self.announce_tool_call(index);
                let arguments = item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                out.extend_from_slice(&self.carry_arguments(index, arguments));
                out
            }
            "response.output_text.delta" => {
                let delta = event.get("delta").and_then(Value::as_str).unwrap_or("");
                if delta.is_empty() {
                    return Vec::new();
                }
                let chunk = json!({
                    "id": self.id,
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model,
                    "choices": [{
                        "index": 0,
                        "delta": { "content": delta },
                        "finish_reason": Value::Null,
                    }],
                });
                self.emitted_answer = true;
                encode_event(&chunk)
            }
            "response.refusal.delta" => {
                let delta = event.get("delta").and_then(Value::as_str).unwrap_or("");
                if delta.is_empty() {
                    return Vec::new();
                }
                let item_id = event
                    .get("item_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if !self.refusal_deltas.contains(&item_id) {
                    self.refusal_deltas.push(item_id);
                }
                self.emitted_answer = true;
                self.chunk(json!({"refusal":delta}), Value::Null)
            }
            "response.refusal.done" => {
                let item_id = event
                    .get("item_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if self.refusal_deltas.iter().any(|id| id == item_id) {
                    return Vec::new();
                }
                let refusal = event
                    .get("refusal")
                    .or_else(|| event.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if refusal.is_empty() {
                    return Vec::new();
                }
                self.emitted_answer = true;
                self.chunk(json!({"refusal":refusal}), Value::Null)
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                // The thinking text arrives as its own events, ahead of the
                // answer. It goes out in `reasoning_content`, the field x.ai's
                // Chat Completions answer uses for the same thing.
                let delta = event.get("delta").and_then(Value::as_str).unwrap_or("");
                if delta.is_empty() {
                    return Vec::new();
                }
                let chunk = json!({
                    "id": self.id,
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model,
                    "choices": [{
                        "index": 0,
                        "delta": { "reasoning_content": delta },
                        "finish_reason": Value::Null,
                    }],
                });
                encode_event(&chunk)
            }
            "response.completed" | "response.incomplete" => {
                let response = event.get("response");
                if let Some(response) = response {
                    if let Some(id) = response.get("id").and_then(Value::as_str) {
                        self.id = chat_id(Some(id));
                    }
                    if let Some(model) = response.get("model").and_then(Value::as_str) {
                        self.model = model.to_string();
                    }
                    self.usage = responses_usage_to_chat(response.get("usage"));
                }
                if !self.emitted_answer
                    && let Some(message) = self.unmappable_item.take()
                {
                    let chunk = json!({
                        "id": self.id,
                        "object": "chat.completion.chunk",
                        "created": self.created,
                        "model": self.model,
                        "choices": [{"index":0,"delta":{},"finish_reason":"error"}],
                        "error": {"message":message,"type":"server_error","code":"unmappable_output_item"},
                    });
                    let mut out = encode_event(&chunk);
                    out.extend_from_slice(b"data: [DONE]\n\n");
                    return out;
                }
                let finish = if kind == "response.incomplete" {
                    "length"
                } else if self.tool_calls.is_empty() {
                    "stop"
                } else {
                    "tool_calls"
                };
                let mut chunk = json!({
                    "id": self.id,
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model,
                    "choices": [{
                        "index": 0,
                        "delta": {},
                        "finish_reason": finish,
                    }],
                });
                if let Some(usage) = &self.usage {
                    chunk["usage"] = usage.clone();
                }
                let mut out = encode_event(&chunk);
                out.extend_from_slice(b"data: [DONE]\n\n");
                out
            }
            "response.failed" => {
                let upstream_error = event
                    .get("response")
                    .and_then(|response| response.get("error"));
                let message = upstream_error
                    .and_then(|error| error.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("the request failed");
                let error_type = upstream_error
                    .and_then(|error| error.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("server_error");
                let mut error = json!({"message":message,"type":error_type});
                if let Some(code) = upstream_error
                    .and_then(|error| error.get("code"))
                    .and_then(Value::as_str)
                {
                    error["code"] = json!(code);
                }
                let mut chunk = json!({
                    "id": self.id,
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model,
                    "choices": [{
                        "index": 0,
                        "delta": {},
                        "finish_reason": "error",
                    }],
                });
                chunk["error"] = error;
                let mut out = encode_event(&chunk);
                out.extend_from_slice(b"data: [DONE]\n\n");
                out
            }
            // Everything else is bookkeeping the client does not need.
            _ => Vec::new(),
        }
    }
}

impl<R: Read> Read for ResponsesToChatStream<R> {
    fn read(&mut self, buf: &mut [u8]) -> IoResult<usize> {
        loop {
            if !self.pending.is_empty() {
                let count = self.pending.len().min(buf.len());
                buf[..count].copy_from_slice(&self.pending[..count]);
                self.pending.drain(..count);
                return Ok(count);
            }

            if self.finished {
                return Ok(0);
            }

            // Pull more of the upstream stream.
            let mut chunk = [0u8; 4096];
            let read = self.source.read(&mut chunk)?;
            if read == 0 {
                self.finished = true;
                // Flush whatever is left: it is a final event that never got
                // its trailing blank line. `split_events` yields it as one
                // event, so it is translated exactly once.
                let rest = std::mem::take(&mut self.buffer);
                if !rest.is_empty() {
                    let text = String::from_utf8_lossy(&rest);
                    for event in split_events(&text) {
                        if let Some(value) = parse_event(&event) {
                            let out = self.translate_event(&value);
                            self.pending.extend_from_slice(&out);
                        }
                    }
                }
                if self.pending.is_empty() {
                    return Ok(0);
                }
                continue;
            }

            self.buffer.extend_from_slice(&chunk[..read]);

            // Translate every complete event we have.
            let mut events: Vec<String> = Vec::new();
            while let Some(index) = blank_line(&self.buffer) {
                let event: Vec<u8> = self.buffer.drain(..index + 2).collect();
                events.push(String::from_utf8_lossy(&event).into_owned());
            }

            for event in &events {
                if let Some(value) = parse_event(event) {
                    let out = self.translate_event(&value);
                    self.pending.extend_from_slice(&out);
                }
            }

            if self.pending.is_empty() {
                continue;
            }
        }
    }
}

/// Encode one event as a server-sent event.
fn encode_event(value: &Value) -> Vec<u8> {
    format!("data: {value}\n\n").into_bytes()
}

/// The offset of the first blank line in a byte buffer.
///
/// A complete server-sent event ends with `\n\n`. Because `\n` cannot appear
/// inside a multi-byte character, a region ending at one is whole UTF-8 and
/// can be decoded without splitting a character.
fn blank_line(buffer: &[u8]) -> Option<usize> {
    buffer.windows(2).position(|pair| pair == b"\n\n")
}

/// Split a buffer into complete server-sent events.
fn split_events(buffer: &str) -> Vec<String> {
    let mut events = Vec::new();
    let mut rest = buffer;
    while let Some(index) = rest.find("\n\n") {
        let event: String = rest[..index + 2].to_string();
        events.push(event);
        rest = &rest[index + 2..];
    }
    if !rest.trim().is_empty() {
        events.push(rest.to_string());
    }
    events
}

/// Read the JSON payload of a server-sent event.
fn parse_event(event: &str) -> Option<Value> {
    let payload: String = event
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|line| line.trim_start())
        .collect::<Vec<_>>()
        .join("\n");
    let payload = payload.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return None;
    }
    serde_json::from_str(payload).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that hands back `size` bytes at a time, so the read boundary
    /// falls wherever the test wants it.
    struct Trickle {
        data: Vec<u8>,
        at: usize,
        size: usize,
    }

    impl std::io::Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let left = self.data.len() - self.at;
            let take = left.min(buf.len()).min(self.size);
            buf[..take].copy_from_slice(&self.data[self.at..self.at + take]);
            self.at += take;
            Ok(take)
        }
    }

    /// Run a stream through the translator and return what the client sees.
    fn translate(stream: &str, read_size: usize) -> String {
        let data = stream.as_bytes().to_vec();
        let mut subject = ResponsesToChatStream::new(Trickle {
            data,
            at: 0,
            size: read_size,
        });
        let mut out = Vec::new();
        subject.read_to_end(&mut out).expect("the stream reads");
        String::from_utf8(out).expect("the output is UTF-8")
    }

    #[test]
    fn a_multibyte_character_split_across_a_read_keeps_its_bytes() {
        // One byte per read puts the boundary between the two bytes of every
        // `é`. Decoding each read on its own would replace each half with
        // U+FFFD, which is what this test exists to prevent.
        let stream = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ééé\"}\n\n";

        for read_size in [1, 2, 3, 5, 7, 11] {
            let text = translate(stream, read_size);
            assert!(
                !text.contains('\u{FFFD}'),
                "read size {read_size} corrupted the text: {text}"
            );
            assert!(
                text.contains("ééé"),
                "read size {read_size} lost the text: {text}"
            );
        }
    }

    #[test]
    fn a_final_event_without_a_blank_line_is_translated_once() {
        // The stream ends without its trailing blank line. `split_events`
        // yields the leftover as one event, so it must not be parsed twice.
        let stream = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}";
        let text = translate(stream, 4096);

        assert_eq!(
            text.matches("\"content\":\"hi\"").count(),
            1,
            "the tail was translated more than once: {text}"
        );
    }

    #[test]
    fn a_chat_request_becomes_a_responses_request() {
        let body = br#"{
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": "hi"}
            ],
            "temperature": 0.7,
            "max_tokens": 100
        }"#;

        let converted = chat_request_to_responses(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["model"], "gpt-5");
        assert_eq!(value["instructions"], "be brief");
        assert_eq!(value["input"][0]["role"], "user");
        assert_eq!(value["input"][0]["content"][0]["type"], "input_text");
        assert_eq!(value["input"][0]["content"][0]["text"], "hello");
        assert_eq!(value["input"][1]["role"], "assistant");
        assert_eq!(value["input"][1]["content"][0]["type"], "output_text");

        // The rejected fields are not carried over.
        assert!(value.get("temperature").is_none());
        assert!(value.get("max_tokens").is_none());
    }

    #[test]
    fn the_thinking_level_is_renamed_for_the_responses_api() {
        // A Chat Completions client names the thinking level with
        // `reasoning_effort`. The Responses API rejects that spelling
        // outright, so it is renamed rather than dropped.
        let body = br#"{
            "model": "gpt-6.1-sol",
            "messages": [{"role": "user", "content": "hello"}],
            "reasoning_effort": "xhigh"
        }"#;

        let converted = chat_request_to_responses(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["reasoning"]["effort"], "xhigh");
        // The summary is asked for, because the Chat Completions shape has
        // nowhere else to carry the thinking.
        assert_eq!(value["reasoning"]["summary"], "auto");
        // The Chat Completions spelling is never forwarded.
        assert!(value.get("reasoning_effort").is_none());
    }

    #[test]
    fn a_responses_shaped_thinking_level_is_left_alone() {
        // A client that already speaks the Responses shape keeps its own
        // parameters.
        let body = br#"{
            "model": "gpt-6.1-sol",
            "messages": [{"role": "user", "content": "hello"}],
            "reasoning": {"effort": "low", "summary": "detailed"}
        }"#;

        let converted = chat_request_to_responses(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["reasoning"]["effort"], "low");
        assert_eq!(value["reasoning"]["summary"], "detailed");
    }

    #[test]
    fn the_token_limit_is_renamed_for_the_responses_api() {
        let body = br#"{
            "model": "gpt-6.1-sol",
            "messages": [{"role": "user", "content": "hello"}],
            "max_tokens": 100
        }"#;

        let converted = chat_request_to_responses(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["max_output_tokens"], 100);
        assert!(value.get("max_tokens").is_none());
    }

    #[test]
    fn the_newer_token_limit_wins() {
        let body = br#"{
            "model": "gpt-6.1-sol",
            "messages": [{"role": "user", "content": "hello"}],
            "max_tokens": 100,
            "max_completion_tokens": 250
        }"#;

        let converted = chat_request_to_responses(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["max_output_tokens"], 250);
    }

    #[test]
    fn a_responses_shaped_token_limit_is_carried() {
        // A client that already uses the Responses spelling must keep its
        // limit; the field is Responses-valid, so there is nothing to rename.
        let body = br#"{
            "model": "gpt-6.1-sol",
            "messages": [{"role": "user", "content": "hello"}],
            "max_output_tokens": 300
        }"#;

        let converted = chat_request_to_responses(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["max_output_tokens"], 300);
    }

    #[test]
    fn the_thinking_text_is_carried_in_the_chat_completions_answer() {
        // x.ai's Chat Completions answer carries the thinking in
        // `reasoning_content`, so the same field is used here.
        let body = br#"{
            "id": "resp_1",
            "model": "gpt-6.1-sol",
            "status": "completed",
            "output": [
                {"type": "reasoning", "summary": [{"type": "summary_text", "text": "Thinking."}]},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]}
            ]
        }"#;

        let converted = responses_to_chat_completion(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["choices"][0]["message"]["content"], "Done.");
        assert_eq!(
            value["choices"][0]["message"]["reasoning_content"],
            "Thinking."
        );
    }

    #[test]
    fn an_answer_without_thinking_carries_no_thinking_field() {
        let body = br#"{
            "id": "resp_1",
            "model": "gpt-6.1-sol",
            "status": "completed",
            "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]}]
        }"#;

        let converted = responses_to_chat_completion(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert!(
            value["choices"][0]["message"]
                .get("reasoning_content")
                .is_none()
        );
    }

    #[test]
    fn the_thinking_text_is_streamed_as_it_arrives() {
        let stream = concat!(
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"Think\"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Done\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\"}}\n\n",
        );

        let mut translated = ResponsesToChatStream::new(stream.as_bytes());
        let mut out = String::new();
        let mut buffer = [0u8; 4096];
        while let Ok(count) = translated.read(&mut buffer) {
            if count == 0 {
                break;
            }
            out.push_str(&String::from_utf8_lossy(&buffer[..count]));
        }

        assert!(out.contains(r#""reasoning_content":"Think""#), "{out}");
        assert!(out.contains(r#""content":"Done""#), "{out}");
    }

    #[test]
    fn a_tool_message_becomes_a_function_call_output() {
        let body = br#"{
            "model": "gpt-5",
            "messages": [
                {"role": "tool", "tool_call_id": "call_1", "content": "42"}
            ]
        }"#;
        let converted = chat_request_to_responses(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();
        assert_eq!(value["input"][0]["type"], "function_call_output");
        assert_eq!(value["input"][0]["call_id"], "call_1");
        assert_eq!(value["input"][0]["output"], "42");
    }

    #[test]
    fn a_chat_tool_is_flattened() {
        let body = br#"{
            "model": "gpt-5",
            "messages": [],
            "tools": [{"type": "function", "function": {"name": "get_weather", "parameters": {"type": "object"}, "strict": true}}]
        }"#;
        let converted = chat_request_to_responses(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();
        assert_eq!(value["tools"][0]["type"], "function");
        assert_eq!(value["tools"][0]["name"], "get_weather");
        assert_eq!(value["tools"][0]["strict"], true);
    }

    #[test]
    fn a_responses_response_becomes_a_chat_completion() {
        let body = br#"{
            "id": "resp_abc",
            "object": "response",
            "status": "completed",
            "model": "gpt-5",
            "output": [
                {"type": "reasoning", "summary": []},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "hello"}]}
            ],
            "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}
        }"#;

        let converted = responses_to_chat_completion(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();
        assert_eq!(value["object"], "chat.completion");
        assert_eq!(value["id"], "chatcmpl-abc");
        assert_eq!(value["choices"][0]["message"]["content"], "hello");
        assert_eq!(value["choices"][0]["finish_reason"], "stop");
        assert_eq!(value["usage"]["prompt_tokens"], 10);
        assert_eq!(value["usage"]["completion_tokens"], 5);
    }

    #[test]
    fn an_incomplete_response_finishes_with_length() {
        let body = br#"{"id":"resp_1","status":"incomplete","model":"gpt-5","output":[]}"#;
        let converted = responses_to_chat_completion(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();
        assert_eq!(value["choices"][0]["finish_reason"], "length");
    }

    #[test]
    fn a_tool_call_becomes_a_chat_tool_call() {
        // The upstream's own shape for a tool call, taken from a live answer.
        let body = br#"{
            "id": "resp_1",
            "object": "response",
            "status": "completed",
            "model": "gpt-6-luna",
            "output": [
                {
                    "type": "function_call",
                    "id": "fc_00e0bbfd9f990eb1016af7e06f7b5887d1bbb0b1e181f9fe40",
                    "call_id": "call_6738e7ba38504b03a7da80b2893ed7b6",
                    "name": "get_weather",
                    "arguments": "{\"city\":\"Paris\"}",
                    "status": "completed"
                }
            ]
        }"#;

        let converted = responses_to_chat_completion(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        let call = &value["choices"][0]["message"]["tool_calls"][0];
        assert_eq!(call["id"], "call_6738e7ba38504b03a7da80b2893ed7b6");
        assert_eq!(call["type"], "function");
        assert_eq!(call["function"]["name"], "get_weather");
        assert_eq!(call["function"]["arguments"], "{\"city\":\"Paris\"}");
        assert_eq!(value["choices"][0]["finish_reason"], "tool_calls");
    }

    #[test]
    fn an_answer_with_no_tool_call_carries_no_tool_calls() {
        let body = br#"{"id":"resp_1","status":"completed","model":"gpt-5","output":[]}"#;
        let converted = responses_to_chat_completion(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();
        assert!(value["choices"][0]["message"].get("tool_calls").is_none());
        assert_eq!(value["choices"][0]["finish_reason"], "stop");
    }

    #[test]
    fn the_tool_call_is_carried_back_into_the_conversation() {
        // The client sends the model's own tool call back with the tool's
        // answer. The Responses API expects the call to be in the conversation
        // before the answer, matched by their `call_id`.
        let body = br#"{
            "model": "gpt-6-luna",
            "messages": [
                {"role": "user", "content": "What is the weather in Paris?"},
                {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call_6738e7ba38504b03a7da80b2893ed7b6",
                        "type": "function",
                        "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}
                    }]
                },
                {"role": "tool", "tool_call_id": "call_6738e7ba38504b03a7da80b2893ed7b6", "content": "18C"}
            ]
        }"#;

        let converted = chat_request_to_responses(body).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        let call = &value["input"][1];
        assert_eq!(call["type"], "function_call");
        assert_eq!(call["call_id"], "call_6738e7ba38504b03a7da80b2893ed7b6");
        assert_eq!(call["name"], "get_weather");
        assert_eq!(call["arguments"], "{\"city\":\"Paris\"}");

        // The tool's answer follows it.
        let output = &value["input"][2];
        assert_eq!(output["type"], "function_call_output");
        assert_eq!(output["call_id"], "call_6738e7ba38504b03a7da80b2893ed7b6");
        assert_eq!(output["output"], "18C");
    }

    #[test]
    fn a_tool_call_is_streamed_as_it_arrives() {
        // The upstream's own events for a tool call, taken from a live answer.
        let events = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-6-luna\"}}\n\n",
            "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"get_weather\",\"arguments\":\"\",\"status\":\"in_progress\"}}\n\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"{\\\"city\\\":\"}\n\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"\\\"Paris\\\"}\"}\n\n",
            "data: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"fc_1\",\"arguments\":\"{\\\"city\\\":\\\"Paris\\\"}\"}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\\\"Paris\\\"}\",\"status\":\"completed\"}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-6-luna\",\"output\":[{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\\\"Paris\\\"}\"}]}}\n\n",
        );

        let mut translator = ResponsesToChatStream::new(events.as_bytes());
        let mut out = String::new();
        translator.read_to_string(&mut out).unwrap();

        // The call is announced with its id and name.
        assert!(out.contains("\"id\":\"call_1\""), "{out}");
        assert!(out.contains("\"name\":\"get_weather\""), "{out}");
        assert!(out.contains("\"type\":\"function\""), "{out}");

        // The arguments arrive in pieces, and are not sent twice: the upstream
        // sends them once in pieces and once whole.
        assert!(out.contains("\"arguments\":\"{\\\"city\\\":\""), "{out}");
        assert!(out.contains("\"arguments\":\"\\\"Paris\\\"}\""), "{out}");
        assert_eq!(out.matches("city").count(), 1, "{out}");
        assert_eq!(out.matches("Paris").count(), 1, "{out}");

        assert!(out.contains("\"finish_reason\":\"tool_calls\""), "{out}");
        assert!(out.contains("data: [DONE]"), "{out}");
    }

    #[test]
    fn a_tool_call_that_never_announced_itself_still_arrives() {
        // Some upstreams finish a call without announcing it first.
        let events = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\"}}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\\\"Paris\\\"}\",\"status\":\"completed\"}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\"}}\n\n",
        );

        let mut translator = ResponsesToChatStream::new(events.as_bytes());
        let mut out = String::new();
        translator.read_to_string(&mut out).unwrap();

        assert!(out.contains("\"id\":\"call_1\""), "{out}");
        assert!(out.contains("\"name\":\"get_weather\""), "{out}");
        assert!(out.contains("Paris"), "{out}");
        assert!(out.contains("\"finish_reason\":\"tool_calls\""), "{out}");
    }

    #[test]
    fn an_ordinary_answer_still_finishes_with_stop() {
        // A message that also names a tool is not a tool call.
        let events = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\"}}\n\n",
            "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"message\",\"role\":\"assistant\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\"}}\n\n",
        );

        let mut translator = ResponsesToChatStream::new(events.as_bytes());
        let mut out = String::new();
        translator.read_to_string(&mut out).unwrap();

        assert!(out.contains("\"finish_reason\":\"stop\""), "{out}");
        assert!(!out.contains("tool_calls"), "{out}");
    }

    #[test]
    fn the_event_stream_becomes_chat_chunks() {
        let events = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"he\"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"llo\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}}\n\n",
        );

        let mut translator = ResponsesToChatStream::new(events.as_bytes());
        let mut out = String::new();
        translator.read_to_string(&mut out).unwrap();

        // Two content chunks and a final one with the finish reason.
        assert_eq!(out.matches("chat.completion.chunk").count(), 3, "{out}");
        assert!(out.contains("\"content\":\"he\""), "{out}");
        assert!(out.contains("\"content\":\"llo\""), "{out}");
        assert!(out.contains("\"finish_reason\":\"stop\""), "{out}");
        assert!(out.contains("data: [DONE]"), "{out}");
    }

    #[test]
    fn a_failed_event_becomes_an_error_chunk() {
        let events = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\"}}\n\n",
            "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"type\":\"rate_limit_error\",\"code\":\"quota_fixture\",\"message\":\"nope\"}}}\n\n",
        );

        let mut translator = ResponsesToChatStream::new(events.as_bytes());
        let mut out = String::new();
        translator.read_to_string(&mut out).unwrap();

        assert!(out.contains("\"finish_reason\":\"error\""), "{out}");
        assert!(out.contains("\"type\":\"rate_limit_error\""), "{out}");
        assert!(out.contains("\"code\":\"quota_fixture\""), "{out}");
        assert!(out.contains("nope"), "{out}");
    }

    #[test]
    fn a_successful_response_with_a_null_error_is_an_answer() {
        // The Responses object always carries an `error` key, and it is `null`
        // on success. Treating a present-but-null error as a failure turned
        // every successful ChatGPT answer into `content: null`.
        let body = br#"{
            "id": "resp_1",
            "model": "gpt-5.6-sol",
            "status": "completed",
            "error": null,
            "output": [{
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "chatgpt works"}]
            }]
        }"#;

        let bytes = responses_to_chat_completion(body).expect("a chat completion");
        let value: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["object"], "chat.completion", "{value}");
        assert_eq!(
            value["choices"][0]["message"]["content"], "chatgpt works",
            "{value}"
        );
        assert_eq!(value["choices"][0]["finish_reason"], "stop", "{value}");
    }

    #[test]
    fn a_failed_response_is_an_error() {
        let body = br#"{
            "id": "resp_2",
            "status": "failed",
            "error": {"code": "server_error", "message": "it broke"}
        }"#;

        let bytes = responses_to_chat_completion(body).expect("a chat completion");
        let value: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["choices"][0]["finish_reason"], "error", "{value}");
        assert_eq!(
            value["choices"][0]["message"]["content"],
            Value::Null,
            "{value}"
        );
        assert_eq!(value["error"]["message"], "it broke", "{value}");
        assert_eq!(value["error"]["code"], "server_error", "{value}");
        assert_eq!(value["error"]["type"], "server_error", "{value}");
    }

    #[test]
    fn documented_fixture_image_is_preserved_and_image_only_messages_survive() {
        let body = include_str!("../../tests/fixtures/media/chat-completions-image.json");
        let converted = chat_request_to_responses(body.as_bytes()).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();
        assert_eq!(value["input"][0]["content"][0]["type"], "input_image");
        assert_eq!(value["input"][0]["content"][0]["detail"], "high");
        assert_eq!(
            value["input"][0]["content"][0]["image_url"],
            "https://example.invalid/fixture.png"
        );
    }

    #[test]
    fn response_format_is_mapped_to_text_format() {
        for (input, expected) in [
            (json!({"type":"json_object"}), json!({"type":"json_object"})),
            (json!({"type":"text"}), json!({"type":"text"})),
            (
                json!({"type":"json_schema","json_schema":{"name":"answer","schema":{"type":"object"},"strict":true,"description":"fixture"}}),
                json!({"type":"json_schema","name":"answer","schema":{"type":"object"},"strict":true,"description":"fixture"}),
            ),
        ] {
            let request = json!({"model":"fixture","messages":[],"response_format":input});
            let bytes = chat_request_to_responses(&serde_json::to_vec(&request).unwrap()).unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["text"]["format"], expected);
        }
    }

    #[test]
    fn an_unknown_response_format_type_is_named() {
        let request = br#"{"model":"fixture","messages":[],"response_format":{"type":"yaml"}}"#;
        let error = chat_request_to_responses(request).unwrap_err();
        assert_eq!(error.code(), "unsupported_parameter");
        assert!(error.message().contains("yaml"));
    }

    #[test]
    fn unsupported_fields_are_named_and_provider_rejected_fields_stay_stripped() {
        for (field, value) in [("n", json!(2)), ("stop", json!(["x"])), ("seed", json!(1))] {
            let request = json!({"model":"fixture","messages":[],(field):value});
            let error =
                chat_request_to_responses(&serde_json::to_vec(&request).unwrap()).unwrap_err();
            assert_eq!(error.code(), "unsupported_parameter");
            assert!(error.message().contains(field), "{}", error.message());
        }
        let request = br#"{"model":"fixture","messages":[],"temperature":0.2,"logprobs":false,"presence_penalty":0}"#;
        let value: Value =
            serde_json::from_slice(&chat_request_to_responses(request).unwrap()).unwrap();
        assert!(value.get("temperature").is_none());
        assert!(value.get("logprobs").is_none());
        for value in [json!(true), json!("yes")] {
            let request = json!({"model":"fixture","messages":[],"logprobs":value});
            let error =
                chat_request_to_responses(&serde_json::to_vec(&request).unwrap()).unwrap_err();
            assert_eq!(error.code(), "unsupported_parameter");
        }
    }

    #[test]
    fn generation_tools_require_the_native_responses_path() {
        for (kind, code) in [
            ("image_generation", "image_requires_responses"),
            ("audio_generation", "audio_requires_responses"),
        ] {
            let request = json!({"model":"fixture","messages":[],"tools":[{"type":kind}]});
            let error =
                chat_request_to_responses(&serde_json::to_vec(&request).unwrap()).unwrap_err();
            assert_eq!(error.code(), code);
        }
    }

    #[test]
    fn non_function_tools_are_carried_unchanged() {
        let request = br#"{"model":"fixture","messages":[],"tools":[{"type":"web_search","search_context_size":"low"}]}"#;
        let value: Value =
            serde_json::from_slice(&chat_request_to_responses(request).unwrap()).unwrap();
        assert_eq!(
            value["tools"][0],
            json!({"type":"web_search","search_context_size":"low"})
        );
    }

    #[test]
    fn refusal_fixture_is_projected_as_ordered_content_parts() {
        let fixture = include_str!("../../tests/fixtures/media/responses-refusal.json");
        let value: Value =
            serde_json::from_slice(&responses_to_chat_completion(fixture.as_bytes()).unwrap())
                .unwrap();
        assert_eq!(
            value["choices"][0]["message"]["content"][0],
            json!({"type":"text","text":"I cannot help with that request."})
        );
        assert_eq!(
            value["choices"][0]["message"]["content"][1],
            json!({"type":"refusal","refusal":"The request is not supported."})
        );
    }

    #[test]
    fn image_generation_output_returns_a_named_translation_error() {
        let fixture = include_str!("../../tests/fixtures/media/responses-image-generation.json");
        let error = responses_to_chat_completion(fixture.as_bytes()).unwrap_err();
        assert_eq!(error.code(), "unmappable_output_item");
        assert!(error.message().contains("image_generation_call"));
        assert!(error.message().contains("ig_fixture_1"));
    }

    #[test]
    fn text_only_output_remains_a_string() {
        let bytes = responses_to_chat_completion(br#"{"id":"resp_1","status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}]}"#).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["choices"][0]["message"]["content"], "hello");
    }

    #[test]
    fn refusal_stream_fixture_emits_refusal_deltas_once() {
        let fixture = include_str!("../../tests/fixtures/media/responses-stream-refusal.txt");
        let output = translate(fixture, 3);
        assert_eq!(
            output.matches(r#""refusal":"I cannot help""#).count(),
            1,
            "{output}"
        );
        assert_eq!(
            output.matches("I cannot help with that request.").count(),
            0,
            "{output}"
        );
        assert!(output.contains("data: [DONE]"), "{output}");
    }

    #[test]
    fn refusal_done_is_emitted_when_no_delta_was_seen() {
        let stream = concat!(
            "data: {\"type\":\"response.refusal.done\",\"item_id\":\"m1\",\"refusal\":\"No.\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
        );
        let output = translate(stream, 4096);
        assert!(output.contains(r#""refusal":"No.""#), "{output}");
    }

    #[test]
    fn unmappable_stream_with_no_chat_content_emits_named_error() {
        let stream = concat!(
            "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"audio\",\"id\":\"audio_1\"}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
        );
        let output = translate(stream, 4096);
        assert!(output.contains(r#""finish_reason":"error""#), "{output}");
        assert!(
            output.contains(r#""code":"unmappable_output_item""#),
            "{output}"
        );
        assert!(output.contains("audio_1"), "{output}");
        assert!(output.contains("data: [DONE]"), "{output}");
    }

    #[test]
    fn a_nameless_function_call_fails_loud_before_content() {
        let stream = concat!(
            "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"id\":\"call_fixture\",\"arguments\":\"\"}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
        );
        let output = translate(stream, 4096);
        assert!(output.contains(r#""finish_reason":"error""#), "{output}");
        assert!(
            output.contains(r#""code":"unmappable_output_item""#),
            "{output}"
        );
        assert!(output.contains("call_fixture"), "{output}");
        assert!(!output.contains("\"tool_calls\""), "{output}");
        assert!(output.contains("data: [DONE]"), "{output}");
    }

    #[test]
    fn carried_request_field_decisions_are_pinned_table_driven() {
        let cases = [
            ("model", json!("fixture"), "model", json!("fixture")),
            (
                "tool_choice",
                json!({"type":"function","function":{"name":"lookup"}}),
                "tool_choice",
                json!({"type":"function","name":"lookup"}),
            ),
            (
                "parallel_tool_calls",
                json!(true),
                "parallel_tool_calls",
                json!(true),
            ),
            (
                "reasoning",
                json!({"effort":"low"}),
                "reasoning",
                json!({"effort":"low"}),
            ),
            (
                "max_output_tokens",
                json!(40),
                "max_output_tokens",
                json!(40),
            ),
            ("stream", json!(false), "stream", json!(false)),
            ("store", json!(false), "store", json!(false)),
            (
                "service_tier",
                json!("priority"),
                "service_tier",
                json!("priority"),
            ),
        ];
        assert_eq!(
            cases.len(),
            CARRIED.len(),
            "every carried field needs a case"
        );
        for field in CARRIED {
            let (_, input, output_field, expected) = cases
                .iter()
                .find(|(candidate, _, _, _)| candidate == field)
                .unwrap_or_else(|| panic!("missing carried-field case for {field}"));
            let mut request = json!({"model":"fixture","messages":[]});
            request[*field] = input.clone();
            let output: Value = serde_json::from_slice(
                &chat_request_to_responses(&serde_json::to_vec(&request).unwrap()).unwrap(),
            )
            .unwrap();
            assert_eq!(output.get(*output_field), Some(expected), "field {field}");
        }
    }

    #[test]
    fn refusal_arms_are_named_and_mappings_are_pinned_table_driven() {
        let refused = [
            ("stop", json!(["stop"]), "unsupported_parameter", "stop"),
            ("seed", json!(7), "unsupported_parameter", "seed"),
            (
                "logit_bias",
                json!({"1":1}),
                "unsupported_parameter",
                "logit_bias",
            ),
            (
                "prediction",
                json!({"type":"content"}),
                "unsupported_parameter",
                "prediction",
            ),
            (
                "web_search_options",
                json!({}),
                "unsupported_parameter",
                "web_search_options",
            ),
            (
                "function_call",
                json!("auto"),
                "unsupported_parameter",
                "function_call",
            ),
            ("functions", json!([]), "unsupported_parameter", "functions"),
            ("logprobs", json!(true), "unsupported_parameter", "logprobs"),
            (
                "presence_penalty",
                json!(0.5),
                "unsupported_parameter",
                "presence_penalty",
            ),
            (
                "frequency_penalty",
                json!(-0.5),
                "unsupported_parameter",
                "frequency_penalty",
            ),
            ("n", json!(2), "unsupported_parameter", "n"),
            ("n", json!("1"), "unsupported_parameter", "n"),
            (
                "stream_options",
                json!({"unsupported_key":true}),
                "unsupported_parameter",
                "unsupported_key",
            ),
            (
                "modalities",
                json!(["image"]),
                "image_requires_responses",
                "modalities",
            ),
            (
                "modalities",
                json!(["audio"]),
                "audio_requires_responses",
                "modalities",
            ),
            (
                "audio",
                json!({"voice":"alloy"}),
                "audio_requires_responses",
                "audio",
            ),
            (
                "modalities",
                json!(["text", "image"]),
                "image_requires_responses",
                "modalities",
            ),
            (
                "modalities",
                json!(["text", "audio"]),
                "audio_requires_responses",
                "modalities",
            ),
            (
                "modalities",
                json!("text"),
                "unsupported_parameter",
                "must be an array containing only text",
            ),
            (
                "modalities",
                json!([]),
                "unsupported_parameter",
                "must contain text",
            ),
            (
                "modalities",
                json!(["video"]),
                "unsupported_parameter",
                "no translated Chat Completions mapping",
            ),
            (
                "modalities",
                json!([1]),
                "unsupported_parameter",
                "no translated Chat Completions mapping",
            ),
            (
                "stream_options",
                json!("include_usage"),
                "unsupported_parameter",
                "must be an object containing only include_usage",
            ),
            (
                "reasoning_effort",
                json!(1),
                "unsupported_parameter",
                "must be a string",
            ),
            (
                "max_tokens",
                json!("40"),
                "unsupported_parameter",
                "must be a non-negative integer",
            ),
            (
                "presence_penalty",
                json!("x"),
                "unsupported_parameter",
                "must be zero",
            ),
            (
                "logprobs",
                json!("yes"),
                "unsupported_parameter",
                "must be a boolean",
            ),
            (
                "response_format",
                json!({}),
                "unsupported_parameter",
                "requires a string type",
            ),
            (
                "response_format",
                json!({"type":"json_schema"}),
                "unsupported_parameter",
                "must be an object",
            ),
            (
                "response_format",
                json!({"type":"bogus"}),
                "unsupported_parameter",
                "unknown type",
            ),
            (
                "unlisted_option",
                json!(true),
                "unsupported_parameter",
                "unlisted_option",
            ),
        ];
        for (field, input, code, named) in refused {
            let mut request = json!({"model":"fixture","messages":[]});
            request[field] = input;
            let error = chat_request_to_responses(&serde_json::to_vec(&request).unwrap())
                .expect_err("field must be refused by name");
            assert_eq!(error.code(), code, "field {field}: {}", error.message());
            assert!(
                error.message().contains(named),
                "field {field}: {}",
                error.message()
            );
        }

        // Text-only modalities are the default and therefore an intentional
        // no-op; stream_options.include_usage is also validated then omitted.
        let request = br#"{"model":"fixture","messages":[],"modalities":["text"],"stream_options":{"include_usage":true}}"#;
        let output: Value =
            serde_json::from_slice(&chat_request_to_responses(request).unwrap()).unwrap();
        assert!(output.get("modalities").is_none());
        assert!(output.get("stream_options").is_none());

        for field in ["modalities", "audio"] {
            let request = json!({"model":"fixture","messages":[],(field):Value::Null});
            let output: Value = serde_json::from_slice(
                &chat_request_to_responses(&serde_json::to_vec(&request).unwrap()).unwrap(),
            )
            .unwrap();
            assert!(
                output.get(field).is_none(),
                "null {field} should be treated as unset"
            );
        }

        let request = json!({
            "model":"fixture",
            "messages":[],
            "response_format":{"type":"json_object"},
            "reasoning_effort":"high",
            "max_completion_tokens":31
        });
        let output: Value = serde_json::from_slice(
            &chat_request_to_responses(&serde_json::to_vec(&request).unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(output["text"]["format"]["type"], "json_object");
        assert_eq!(output["reasoning"]["effort"], "high");
        assert_eq!(output["max_output_tokens"], 31);
        assert!(output.get("max_completion_tokens").is_none());
    }

    #[test]
    fn n_integer_one_and_float_one_are_no_ops() {
        for n in [json!(1), json!(1.0)] {
            let request = json!({"model":"fixture","messages":[],"n":n});
            let output: Value = serde_json::from_slice(
                &chat_request_to_responses(&serde_json::to_vec(&request).unwrap()).unwrap(),
            )
            .unwrap();
            assert!(output.get("n").is_none());
        }
    }

    #[test]
    fn multiple_text_parts_remain_separate_responses_parts() {
        let request = br#"{"model":"fixture","messages":[{"role":"user","content":[{"type":"text","text":"first"},{"type":"text","text":"second"}]}]}"#;
        let output: Value =
            serde_json::from_slice(&chat_request_to_responses(request).unwrap()).unwrap();
        assert_eq!(output["input"][0]["content"].as_array().unwrap().len(), 2);
        assert_eq!(
            output["input"][0]["content"][0],
            json!({"type":"input_text","text":"first"})
        );
        assert_eq!(
            output["input"][0]["content"][1],
            json!({"type":"input_text","text":"second"})
        );
    }

    #[test]
    fn non_message_output_items_fail_loud_with_their_kind_and_id() {
        for kind in ["web_search_call", "file_search_call", "mcp_call", "audio"] {
            let response = json!({
                "id":"resp_fixture",
                "status":"completed",
                "output":[{"type":kind,"id":"item_fixture"}]
            });
            let error = responses_to_chat_completion(&serde_json::to_vec(&response).unwrap())
                .expect_err("unmappable output must not become empty content");
            assert_eq!(error.code(), "unmappable_output_item");
            assert!(error.message().contains(kind), "{}", error.message());
            assert!(
                error.message().contains("item_fixture"),
                "{}",
                error.message()
            );
        }
    }

    #[test]
    fn a_nameless_function_call_is_named_not_dropped() {
        let response = json!({
            "id":"resp_fixture",
            "status":"completed",
            "output":[{"type":"function_call","id":"item_fixture","call_id":"call_fixture","arguments":"{}"}]
        });
        let error = responses_to_chat_completion(&serde_json::to_vec(&response).unwrap())
            .expect_err("a nameless function call must not become an empty success");
        assert_eq!(error.code(), "unmappable_output_item");
        assert!(
            error.message().contains("call_fixture"),
            "{}",
            error.message()
        );
    }

    #[test]
    fn populated_output_text_annotations_fail_loud() {
        let response = br#"{"id":"resp_fixture","status":"completed","output":[{"type":"message","id":"msg_fixture","content":[{"type":"output_text","text":"cited","annotations":[{"type":"url_citation"}]}]}]}"#;
        let error =
            responses_to_chat_completion(response).expect_err("annotations cannot be dropped");
        assert_eq!(error.code(), "unmappable_output_item");
        assert!(error.message().contains("annotations"));
        assert!(error.message().contains("msg_fixture"));
    }

    #[test]
    fn a_late_unmappable_item_keeps_the_existing_stream_terminal_semantics() {
        let stream = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"already sent\"}\n\n",
            "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"file_search_call\",\"id\":\"late_item\"}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
        );
        let output = translate(stream, 4096);
        assert!(output.contains("already sent"), "{output}");
        assert!(!output.contains("unmappable_output_item"), "{output}");
        assert!(output.contains(r#""finish_reason":"stop""#), "{output}");
        assert!(output.contains("data: [DONE]"), "{output}");
    }

    #[test]
    fn an_annotation_stream_event_fails_loud_when_no_chat_text_was_emitted() {
        let stream = concat!(
            "data: {\"type\":\"response.output_text.annotation.added\",\"item_id\":\"msg_fixture\",\"annotation\":{\"type\":\"url_citation\"}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
        );
        let output = translate(stream, 4096);
        assert!(output.contains(r#""finish_reason":"error""#), "{output}");
        assert!(
            output.contains(r#""code":"unmappable_output_item""#),
            "{output}"
        );
        assert!(output.contains("msg_fixture"), "{output}");
        assert!(output.contains("data: [DONE]"), "{output}");
    }

    #[test]
    fn final_stream_events_with_annotations_fail_loud_before_chat_text() {
        let annotated_content = json!({
            "type":"output_text",
            "text":"cited",
            "annotations":[{"type":"url_citation"}]
        });
        let cases = [
            json!({
                "type":"response.output_text.done",
                "item_id":"msg_fixture",
                "text":"cited",
                "annotations":[{"type":"url_citation"}]
            }),
            json!({
                "type":"response.output_item.done",
                "item":{"type":"message","id":"msg_fixture","content":[annotated_content.clone()]}
            }),
            json!({
                "type":"response.completed",
                "response":{
                    "id":"resp_fixture",
                    "status":"completed",
                    "output":[{"type":"message","id":"msg_fixture","content":[annotated_content]}]
                }
            }),
        ];

        for event in cases {
            let kind = event["type"].as_str().unwrap();
            let mut stream = format!("data: {}\n\n", serde_json::to_string(&event).unwrap());
            if kind != "response.completed" {
                stream.push_str("data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n");
            }
            let output = translate(&stream, 4096);
            assert!(
                output.contains(r#""finish_reason":"error""#),
                "{kind}: {output}"
            );
            assert!(
                output.contains(r#""code":"unmappable_output_item""#),
                "{kind}: {output}"
            );
            assert!(output.contains("annotations"), "{kind}: {output}");
            assert!(output.contains("data: [DONE]"), "{kind}: {output}");
        }
    }

    /// Every key a recorded probe may carry.
    ///
    /// A closed list is the point: a field that is not here cannot reach the
    /// fixture by accident, so a body, a prompt, or a credential cannot slip
    /// in under a new name. A legitimate new metadata field extends this list
    /// deliberately.
    const ALLOWED_METADATA_KEYS: &[&str] = &[
        "record_type",
        "captured_on",
        "retained_material",
        "probes",
        "provider_media_probes",
        "case",
        "request_shape",
        "http_status",
        "content_type",
        "response_bytes",
        "error_type",
        "error_code",
        "classification",
        "response_content_shape",
        "finish_reason",
        "content_part_type",
        "text_part_count",
        "field",
        "values",
        "value_shape",
        "candidates",
        "provider",
        "enabled",
        // What a direct provider probe reports. These come from
        // `eggpass probe media`, so a recorded row is produced by the tool
        // rather than transcribed by hand.
        "candidate_path",
        "probe_method",
        "request_model",
        "auth_mode",
        "upstream_origin",
        "content_type_accepted",
        "upstream_error_type",
        "upstream_error_code",
        "signal_source",
        "measured",
        "provider_signal",
        "upstream_contacted",
    ];

    /// Reject any key that is not in the reviewed list, at any depth.
    fn assert_only_allowlisted_metadata_keys(value: &Value, path: &str) {
        match value {
            Value::Object(object) => {
                for (key, nested) in object {
                    assert!(
                        ALLOWED_METADATA_KEYS.contains(&key.as_str()),
                        "{path}.{key} is not a reviewed metadata field"
                    );
                    assert_only_allowlisted_metadata_keys(nested, &format!("{path}.{key}"));
                }
            }
            Value::Array(values) => {
                for (index, nested) in values.iter().enumerate() {
                    assert_only_allowlisted_metadata_keys(nested, &format!("{path}[{index}]"));
                }
            }
            _ => {}
        }
    }

    #[test]
    fn l1_probe_fixture_contains_only_sanitized_metadata() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/media/l1-live-probe-metadata.json"
        ))
        .unwrap();
        assert_eq!(fixture["record_type"], "sanitized_live_probe_metadata");
        assert_only_allowlisted_metadata_keys(&fixture, "l1");
        let probes = fixture["probes"].as_array().expect("probe list");
        for probe in probes {
            assert!(probe.get("request_body").is_none());
            assert!(probe.get("response_body").is_none());
            assert!(probe.get("prompt").is_none());
            assert!(probe.get("response_text").is_none());
            assert!(
                probe["probe_method"].is_string(),
                "{}: every record says how it was measured",
                probe["case"]
            );
        }
        assert!(
            probes
                .iter()
                .any(|probe| probe["case"] == "translated_chat_input_audio")
        );
        assert!(
            probes
                .iter()
                .any(|probe| probe["case"] == "chat_modalities_text_only")
        );
        let disabled = probes
            .iter()
            .find(|probe| probe["case"] == "disabled_media_routes")
            .expect("the disabled-route record");
        assert_eq!(disabled["measured"], "proxy_route_enablement");
        assert_eq!(disabled["provider_signal"], serde_json::json!(false));
        assert_eq!(disabled["upstream_contacted"], serde_json::json!(false));
        assert_eq!(
            disabled["classification"], "historical_proxy_state_not_a_provider_measurement",
            "a proxy-state row must say it is not a provider measurement"
        );

        // A direct provider measurement is the only recorded row that may
        // claim a provider signal, and it may never have travelled through the
        // proxy or kept a body.
        let provider_probes = fixture["provider_media_probes"]
            .as_array()
            .expect("the direct provider probe list");
        assert!(!provider_probes.is_empty());
        for probe in provider_probes {
            assert_eq!(
                probe["probe_method"], "cli_direct",
                "a direct provider probe never travels through the proxy"
            );
            assert_eq!(probe["signal_source"], "provider");
            assert_eq!(probe["upstream_contacted"], serde_json::json!(true));
            assert!(probe.get("response_body").is_none());
        }
        let confirmed = provider_probes
            .iter()
            .find(|probe| probe["http_status"] == 200)
            .expect("the confirmed x.ai probe");
        assert_eq!(confirmed["provider"], "xai");
        assert_eq!(confirmed["content_type"], "application/json");
        assert_eq!(confirmed["content_type_accepted"], serde_json::json!(true));
    }

    #[test]
    fn every_reported_probe_field_is_an_allowlisted_metadata_field() {
        for key in crate::provider::media_probe::REPORT_KEYS {
            assert!(
                ALLOWED_METADATA_KEYS.contains(key),
                "{key} is reported by the provider probe but is not an allowlisted metadata field"
            );
        }
    }

    #[test]
    #[should_panic(expected = "reviewed metadata field")]
    fn a_metadata_key_outside_the_allowlist_is_rejected() {
        let value = serde_json::json!({
            "probes": [{ "case": "fixture", "response_body": "not reviewed" }],
        });
        assert_only_allowlisted_metadata_keys(&value, "l1");
    }

    #[test]
    fn documented_stripped_fields_match_the_provider_policy() {
        let docs = include_str!("../../docs/how-it-works.md");
        let section = docs
            .split_once("<!-- REJECTED_FIELDS:START -->")
            .and_then(|(_, rest)| rest.split_once("<!-- REJECTED_FIELDS:END -->"))
            .map(|(section, _)| section)
            .expect("the stripped-field list has sync-guard markers");
        let documented: Vec<&str> = section.split(char::from(96)).skip(1).step_by(2).collect();
        assert_eq!(documented, crate::provider::openai::REJECTED_FIELDS);
    }

    #[test]
    fn every_advertised_image_model_is_accepted_for_every_provider_spec() {
        let catalogue: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/media/chatgpt-models.json"
        ))
        .unwrap();
        let models: Vec<Value> = catalogue["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|model| {
                model["input_modalities"]
                    .as_array()
                    .is_some_and(|modalities| modalities.iter().any(|value| value == "image"))
            })
            .cloned()
            .collect();
        assert!(
            models.len() >= 2,
            "tests/fixtures/media/chatgpt-models.json must advertise at least two image models; otherwise this invariant is vacuous"
        );
        for provider in crate::provider::ProviderId::all() {
            let spec = crate::provider::spec_for(provider, &crate::config::Config::default());
            let expected_paths = match provider {
                crate::provider::ProviderId::Xai => crate::provider::NativePaths::Both,
                crate::provider::ProviderId::OpenAi => crate::provider::NativePaths::ResponsesOnly,
            };
            assert_eq!(
                spec.native_paths,
                expected_paths,
                "provider spec drift for {}",
                provider.as_str()
            );
            for model in &models {
                let slug = model["slug"].as_str().unwrap();
                let request = json!({"model":slug,"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.invalid/image.png"}}]}]});
                let translated = chat_request_to_responses(&serde_json::to_vec(&request).unwrap())
                    .unwrap_or_else(|err| {
                        panic!("provider {} model {slug}: {err}", provider.as_str())
                    });
                let translated: Value = serde_json::from_slice(&translated).unwrap();
                assert_eq!(
                    translated["input"][0]["content"][0]["type"],
                    "input_image",
                    "provider {} model {slug}",
                    provider.as_str()
                );
            }
        }
    }
}
