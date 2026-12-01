//! Process-local inference status for `eggpass usage`; it is discarded at shutdown.
//! The route is unauthenticated because local commands cannot present client keys,
//! which are stored only as salted hashes. The authority guard blocks DNS rebinding,
//! and responses expose only status codes without CORS headers.

use serde_json::json;

use super::{Response, ServerContext};

/// Handle `GET /v1/last-inference`.
pub fn handle(context: &ServerContext) -> Response {
    let mut providers = serde_json::Map::new();
    for (provider, status) in context.inferences.snapshot() {
        providers.insert(provider.as_str().to_string(), json!(status));
    }
    let body = json!({ "providers": providers });
    Response::json(200, body.to_string())
}
