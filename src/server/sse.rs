//! Forward event-stream chunks without buffering; the HTTP server flushes each chunk.

use std::io::Read;

use super::Response;

pub fn stream(
    mut headers: Vec<(String, String)>,
    body: Box<dyn Read + Send + 'static>,
) -> Response {
    // Override the upstream type so clients recognize the event stream.
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
    headers.push((
        "Content-Type".to_string(),
        "text/event-stream; charset=utf-8".to_string(),
    ));
    headers.push(("Cache-Control".to_string(), "no-cache".to_string()));
    headers.push(("X-Accel-Buffering".to_string(), "no".to_string()));

    Response::stream(200, headers, body)
}
