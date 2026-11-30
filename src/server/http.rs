//! A minimal HTTP/1.1 server.
//!
//! `eggpass` used `tiny_http`, but its response writer wraps the socket in a
//! one-kilobyte `BufWriter` that is only flushed when the response ends. That
//! is fine for ordinary responses and fatal for server-sent events: a
//! streaming client would receive the tokens in one-kilobyte bursts, and the
//! first token would be withheld until a kilobyte had accumulated.
//!
//! So the server is here: about three hundred lines, no dependency, and — the
//! point of the exercise — a flush after every chunk.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The largest request head we accept.
const MAX_HEAD_BYTES: usize = 64 * 1024;

/// The request-body cap used by default, including inline media.
pub const DEFAULT_MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

/// The smallest useful request-body cap, so a bad value cannot disable the bound.
pub const MIN_BODY_LIMIT_BYTES: usize = 1024 * 1024;

/// The ceiling keeps a configured cap from permitting unbounded buffering.
pub const MAX_BODY_CEILING_BYTES: usize = 256 * 1024 * 1024;

/// The largest chunk-size, trailer, or chunk-ending line we retain.
///
/// A client that never sends a newline would otherwise grow the line until
/// allocation fails. The idle timeout is not this bound: it fires only when
/// a read blocks.
const MAX_LINE_BYTES: usize = 8 * 1024;

/// How long in-flight requests are given to finish during shutdown.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// How long a kept-alive connection may sit idle before it is closed.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a single write may stall before the connection is dropped.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(600);

/// How long the whole request head may take, measured from its first byte.
///
/// The idle timeout cannot bound this: it resets on every read, so a peer
/// that keeps sending one byte at a time never trips it.
pub const DEFAULT_HEAD_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a body read may make no progress before the connection is dropped.
///
/// This is a no-progress budget, not a total: a multi-megabyte upload on a slow
/// link legitimately takes longer than any fixed total while still progressing.
pub const DEFAULT_BODY_STALL_TIMEOUT: Duration = Duration::from_secs(120);

/// The floor for a request deadline: zero would close every request on arrival.
const MIN_TIMEOUT: Duration = Duration::from_millis(1);

/// How many connections may be handled at once.
pub const DEFAULT_MAX_CONNECTIONS: usize = 256;

/// A parsed request.
#[derive(Debug, Clone)]
pub struct Request {
    /// The HTTP method.
    pub method: String,
    /// The request target, including any query string.
    pub target: String,
    /// The HTTP version the client used.
    pub version: String,
    /// The request headers, in the order they were sent.
    pub headers: Vec<(String, String)>,
    /// The request body.
    pub body: Vec<u8>,
}

impl Request {
    /// The value of a header, looked up case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The path, without the query string.
    pub fn path(&self) -> &str {
        match self.target.split_once('?') {
            Some((path, _)) => path,
            None => &self.target,
        }
    }

    /// The query string, without the `?`.
    pub fn query(&self) -> &str {
        match self.target.split_once('?') {
            Some((_, query)) => query,
            None => "",
        }
    }
}

/// The body of a response.
pub enum Body {
    /// A complete body, sent with a `Content-Length`.
    Bytes(Vec<u8>),
    /// A body that arrives over time, sent with chunked transfer encoding.
    Stream(Box<dyn Read + Send + 'static>),
}

/// A response to send back.
pub struct Response {
    /// The HTTP status code.
    pub status: u16,
    /// The response headers.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Body,
}

impl Response {
    /// A response with a complete body.
    pub fn bytes(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Response {
        Response {
            status,
            headers,
            body: Body::Bytes(body),
        }
    }

    /// A response whose body arrives over time.
    pub fn stream(
        status: u16,
        headers: Vec<(String, String)>,
        body: Box<dyn Read + Send + 'static>,
    ) -> Response {
        Response {
            status,
            headers,
            body: Body::Stream(body),
        }
    }

    /// A JSON response.
    pub fn json(status: u16, body: impl Into<String>) -> Response {
        Response::bytes(
            status,
            vec![("Content-Type".to_string(), "application/json".to_string())],
            body.into().into_bytes(),
        )
    }
}

/// What the gate decided from the request head, before the body is read.
pub enum GateDecision {
    /// The handler may run. `keep_body` is false for a probe that does not
    /// read the body; the bytes are discarded in the fixed drain buffer.
    Proceed { keep_body: bool },
    /// Write this and do not run the handler.
    Refuse(Response),
}

/// A hook that may refuse a request from its head, before the body is read.
pub type Gate = Arc<dyn Fn(&Request) -> GateDecision + Send + Sync + 'static>;

/// The function that turns a request into a response.
pub type Handler = Arc<dyn Fn(Request) -> Response + Send + Sync + 'static>;

/// The HTTP server.
pub struct HttpServer {
    listener: TcpListener,
    /// The number of connections currently being handled.
    ///
    /// The count is decremented only after the response body has been written,
    /// so a streaming answer still counts as in flight while it is going out.
    active: Arc<AtomicUsize>,
    /// The largest number of simultaneous connections.
    max_connections: usize,
    /// The largest request body, including inline media.
    max_body_bytes: usize,
    /// How long a kept-alive connection may sit idle.
    idle_timeout: Duration,
    /// How long a single write may stall.
    write_timeout: Duration,
    /// How long the whole request head may take, from its first byte.
    head_timeout: Duration,
    /// How long a body read may make no progress.
    body_stall_timeout: Duration,
}

impl HttpServer {
    /// Bind to an address.
    pub fn bind(address: &str) -> std::io::Result<HttpServer> {
        let listener = TcpListener::bind(address)?;
        Ok(HttpServer {
            listener,
            active: Arc::new(AtomicUsize::new(0)),
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            head_timeout: DEFAULT_HEAD_TIMEOUT,
            body_stall_timeout: DEFAULT_BODY_STALL_TIMEOUT,
        })
    }

    /// Set the limits the server works within.
    pub fn with_limits(
        mut self,
        max_connections: usize,
        idle_timeout: Duration,
        write_timeout: Duration,
    ) -> HttpServer {
        self.max_connections = max_connections.max(1);
        self.idle_timeout = idle_timeout;
        self.write_timeout = write_timeout;
        self
    }

    /// Set the body cap without permitting a low or unbounded value.
    pub fn with_max_body_bytes(mut self, max_body_bytes: usize) -> HttpServer {
        self.max_body_bytes = max_body_bytes.clamp(MIN_BODY_LIMIT_BYTES, MAX_BODY_CEILING_BYTES);
        self
    }

    /// Set how long a request head and a stalled body may take.
    ///
    /// The head budget is absolute, measured from the head's first byte; the
    /// body budget is a no-progress budget that resets on every read, so a
    /// slow but steady upload still finishes.
    pub fn with_request_timeouts(mut self, head: Duration, body_stall: Duration) -> HttpServer {
        self.head_timeout = head.max(MIN_TIMEOUT);
        self.body_stall_timeout = body_stall.max(MIN_TIMEOUT);
        self
    }

    /// The address the server listens on.
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Accept connections until the shutdown flag is set.
    ///
    /// Each connection is handled on its own thread. When the server is asked
    /// to stop, the in-flight connections are given the grace window to
    /// finish before this returns.
    pub fn serve(self: Arc<Self>, shutdown: Arc<AtomicBool>, gate: Gate, handler: Handler) {
        let address = self.local_addr().ok();

        // A watcher that wakes the accept loop up when the server is asked to
        // stop, so a shutdown does not have to wait for the next connection.
        if let Some(address) = address {
            let flag = Arc::clone(&shutdown);
            std::thread::spawn(move || {
                while !flag.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                // Connecting once is enough to wake `accept` up.
                let _ = TcpStream::connect(address);
            });
        }

        for stream in self.listener.incoming() {
            if shutdown.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else {
                continue;
            };

            // The cap keeps the thread count bounded. A connection over the
            // limit is refused rather than queued.
            if self.active.load(Ordering::SeqCst) >= self.max_connections {
                let _ = refuse(stream);
                continue;
            }

            self.active.fetch_add(1, Ordering::SeqCst);
            let gate = Arc::clone(&gate);
            let handler = Arc::clone(&handler);
            let active = Arc::clone(&self.active);
            let limits = ConnectionLimits {
                max_body_bytes: self.max_body_bytes,
                idle_timeout: self.idle_timeout,
                write_timeout: self.write_timeout,
                head_timeout: self.head_timeout,
                body_stall_timeout: self.body_stall_timeout,
            };
            std::thread::spawn(move || {
                let _ = handle_connection(stream, gate, handler, limits);
                // The count drops only now: the response body has been
                // written, so a stream that was cut short by a shutdown was
                // still counted as in flight.
                active.fetch_sub(1, Ordering::SeqCst);
            });
        }

        // Let the in-flight connections finish, but not forever.
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        while self.active.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Refuse a connection that is over the limit.
fn refuse(mut stream: TcpStream) -> std::io::Result<()> {
    let body = r#"{"error":{"message":"too many connections","type":"server_error","code":null}}"#;
    let response = format!(
        "HTTP/1.1 503 Service Unavailable\r\n\
         Server: eggpass\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    let _ = stream.flush();
    Ok(())
}

/// The limits one connection is served within.
#[derive(Debug, Clone, Copy)]
struct ConnectionLimits {
    /// The largest body accepted.
    max_body_bytes: usize,
    /// How long a kept-alive connection may sit idle before its first byte.
    idle_timeout: Duration,
    /// How long a single write may stall.
    write_timeout: Duration,
    /// How long the whole head may take, measured from its first byte.
    head_timeout: Duration,
    /// How long a body read may make no progress.
    body_stall_timeout: Duration,
}

/// Handle one connection, serving requests until it is closed.
fn handle_connection(
    stream: TcpStream,
    gate: Gate,
    handler: Handler,
    limits: ConnectionLimits,
) -> std::io::Result<()> {
    // Small responses should go out immediately.
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(limits.write_timeout));

    let mut reader = SocketReader::new(stream.try_clone()?, limits.idle_timeout);
    let mut writer = stream;

    loop {
        // The reader arms its own budget before every read: `SO_RCVTIMEO`
        // belongs to the socket, and the writer is a dup of it, so a value set
        // here would be overwritten by the next body read anyway.
        let request = match read_request(&mut reader, &mut writer, gate.as_ref(), &limits) {
            Ok(Some(request)) => request,
            Ok(None) => return Ok(()),
            Err(err) if is_idle_timeout(&err) => return Ok(()),
            Err(_) => return Ok(()),
        };

        let keep_alive = wants_keep_alive(&request);
        let response = handler(request);
        write_response(&mut writer, response, keep_alive)?;

        if !keep_alive {
            return Ok(());
        }
    }
}

/// Whether an error is the idle timeout firing.
fn is_idle_timeout(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::InvalidInput
    )
}

/// A buffered reader over a socket.
///
/// The buffer is kept between reads so that the bytes of a request body that
/// arrived in the same packet as the request head are not lost.
struct SocketReader {
    stream: TcpStream,
    buffer: Vec<u8>,
    position: usize,
    /// The read timeout applied before each read from the socket.
    ///
    /// `SO_RCVTIMEO` belongs to the socket rather than to this handle, and the
    /// writer is a dup of the same socket. Arming it immediately before every
    /// read is what keeps a head budget, a body stall budget, and the idle
    /// timeout from overwriting each other.
    read_timeout: Duration,
}

impl SocketReader {
    fn new(stream: TcpStream, read_timeout: Duration) -> SocketReader {
        SocketReader {
            stream,
            buffer: Vec::new(),
            position: 0,
            read_timeout,
        }
    }

    /// Use this budget for the next read.
    fn arm(&mut self, read_timeout: Duration) {
        self.read_timeout = read_timeout;
    }

    /// Read more bytes into the buffer. Returns the number of new bytes.
    fn fill(&mut self) -> std::io::Result<usize> {
        self.stream.set_read_timeout(Some(self.read_timeout))?;
        let mut chunk = [0u8; 8192];
        let count = self.stream.read(&mut chunk)?;
        if count > 0 {
            self.buffer.extend_from_slice(&chunk[..count]);
        }
        Ok(count)
    }

    /// The bytes that have been read but not yet consumed.
    fn pending(&self) -> &[u8] {
        &self.buffer[self.position..]
    }

    /// Read one line, without its line ending.
    ///
    /// The cap is applied before any byte is copied onto the line, including
    /// a remainder `read_head` already buffered. A pending slice with no
    /// newline that would cross the cap is rejected without being copied.
    /// The idle timeout does not bound this: it fires only when a read
    /// blocks, and a client that keeps sending never blocks.
    fn read_line(&mut self) -> Result<String, LineError> {
        let mut line = Vec::new();
        loop {
            let newline_at = self.pending().iter().position(|byte| *byte == b'\n');
            if let Some(index) = newline_at {
                if line.len().saturating_add(index) > MAX_LINE_BYTES {
                    return Err(LineError::TooLong);
                }
                line.extend_from_slice(&self.pending()[..index + 1]);
                self.position += index + 1;
                break;
            }
            let rest = self.pending().len();
            if line.len().saturating_add(rest) > MAX_LINE_BYTES {
                return Err(LineError::TooLong);
            }
            line.extend_from_slice(self.pending());
            self.position += rest;
            if self.position == self.buffer.len() {
                self.buffer.clear();
                self.position = 0;
            }
            if self.fill()? == 0 {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "the connection ended in the middle of a line",
                )
                .into());
            }
        }
        while line.last() == Some(&b'\n') || line.last() == Some(&b'\r') {
            line.pop();
        }
        Ok(String::from_utf8_lossy(&line).to_string())
    }
}

/// Why reading a chunked line failed.
enum LineError {
    /// The connection ended, or the read failed.
    Io(std::io::Error),
    /// The line would exceed [`MAX_LINE_BYTES`].
    TooLong,
}

impl From<std::io::Error> for LineError {
    fn from(err: std::io::Error) -> LineError {
        LineError::Io(err)
    }
}

impl Read for SocketReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.position >= self.buffer.len() {
            self.buffer.clear();
            self.position = 0;
            if self.fill()? == 0 {
                return Ok(0);
            }
        }

        let available = self.buffer.len() - self.position;
        let count = available.min(buffer.len());
        buffer[..count].copy_from_slice(&self.buffer[self.position..self.position + count]);
        self.position += count;
        if self.position == self.buffer.len() {
            self.buffer.clear();
            self.position = 0;
        }
        Ok(count)
    }
}

/// An error raised while reading a request body.
enum BodyError {
    /// The connection ended or the framing was malformed.
    Io(std::io::Error),
    /// The body is larger than the configured cap.
    TooLarge,
    /// A chunked line exceeded [`MAX_LINE_BYTES`].
    Malformed,
}

impl From<std::io::Error> for BodyError {
    fn from(err: std::io::Error) -> BodyError {
        BodyError::Io(err)
    }
}

/// Read one request. `Ok(None)` means the connection is finished.
///
/// The head is parsed first and handed to the gate before a body byte is
/// read or allocated. A refusal is written and the connection closed; the
/// handler never runs. When the client is not waiting on `100 Continue`, the
/// body is then drained, because closing on a half-read body sends a reset
/// that can discard the response before the client reads it. An allow may
/// still discard the body: a probe that does not read it proceeds with
/// `keep_body: false`.
fn read_request(
    reader: &mut SocketReader,
    writer: &mut TcpStream,
    gate: &dyn Fn(&Request) -> GateDecision,
    limits: &ConnectionLimits,
) -> std::io::Result<Option<Request>> {
    let Some(head) = read_head(reader, limits)? else {
        return Ok(None);
    };

    let request = parse_head(&head);

    let keep_body = match gate(&request) {
        GateDecision::Refuse(refusal) => {
            write_response(writer, refusal, false)?;
            if !expects_continue(&request.headers) {
                let _ = read_body(reader, writer, &request.headers, false, limits);
            }
            return Ok(None);
        }
        GateDecision::Proceed { keep_body } => keep_body,
    };

    match read_body(reader, writer, &request.headers, keep_body, limits) {
        Ok(body) => Ok(Some(Request { body, ..request })),
        Err(BodyError::TooLarge) => {
            write_response(writer, payload_too_large(limits.max_body_bytes), false)?;
            Ok(None)
        }
        Err(BodyError::Malformed) => {
            write_response(writer, malformed_body(), false)?;
            Ok(None)
        }
        Err(BodyError::Io(err)) => Err(err),
    }
}

/// Parse a request head into a request with no body.
fn parse_head(head: &[u8]) -> Request {
    let text = String::from_utf8_lossy(head).to_string();
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    Request {
        method,
        target,
        version,
        headers,
        body: Vec::new(),
    }
}

/// Whether the client is waiting for `100 Continue` before sending the body.
fn expects_continue(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("expect") && value.eq_ignore_ascii_case("100-continue")
    })
}

/// The `400` body for a chunked line that exceeds [`MAX_LINE_BYTES`].
fn malformed_body() -> Response {
    Response::json(
        400,
        r#"{"error":{"message":"the request body is malformed","type":"invalid_request_error","code":"malformed_body"}}"#,
    )
}

/// The `413` body for a request that is too large.
fn payload_too_large(limit: usize) -> Response {
    let mib = limit / (1024 * 1024);
    Response::json(
        413,
        format!(
            r#"{{"error":{{"message":"the request body is larger than {limit} bytes ({mib} MiB); inline media such as base64 images, audio, and files counts toward this limit. Raise `server.max_body_bytes` in the configuration to allow more.","type":"invalid_request_error","code":"body_too_large"}}}}"#
        ),
    )
}

/// Read the request head, up to the blank line.
///
/// The idle timeout bounds the wait for the first byte. Once a byte has
/// arrived, the head gets one absolute budget: the idle timeout alone resets on
/// every read, so a peer that keeps dribbling never trips it.
fn read_head(
    reader: &mut SocketReader,
    limits: &ConnectionLimits,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut deadline: Option<Instant> = None;
    loop {
        if let Some(index) = find_subslice(reader.pending(), b"\r\n\r\n") {
            let head = reader.pending()[..index + 4].to_vec();
            reader.position += index + 4;
            if reader.position == reader.buffer.len() {
                reader.buffer.clear();
                reader.position = 0;
            }
            return Ok(Some(head));
        }

        if reader.pending().len() > MAX_HEAD_BYTES {
            return Err(std::io::Error::new(
                ErrorKind::InvalidData,
                "the request head is too large",
            ));
        }

        // The budget starts at the head's first byte. An idle keep-alive
        // connection is still governed by the idle timeout, so a long-lived
        // connection is not closed merely for sitting still.
        if deadline.is_none() && !reader.pending().is_empty() {
            deadline = Some(Instant::now() + limits.head_timeout);
        }
        let wait = match deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(std::io::Error::new(
                        ErrorKind::TimedOut,
                        "the request head did not finish within its budget",
                    ));
                }
                remaining
            }
            None => limits.idle_timeout,
        };
        reader.arm(wait);

        if reader.fill()? == 0 {
            if reader.pending().is_empty() {
                return Ok(None);
            }
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "the connection ended in the middle of a request",
            ));
        }
    }
}

/// Find a byte sequence inside another.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// How a request body is framed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    /// The head announced no body.
    None,
    /// A body of exactly this many bytes.
    Length(usize),
    /// A chunked body.
    Chunked,
}

/// Every value of a header, in the order the client sent them.
fn all_values<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
        .collect()
}

/// Decide how the body is framed, or refuse a head this server cannot agree on.
///
/// Guessing here is what let an unread body prefix the next request: an
/// unparseable `Content-Length` used to mean "no body", so its bytes were read
/// as the next request line. A shape a proxy in front of this server could
/// have framed differently is refused instead of resolved.
fn framing(headers: &[(String, String)]) -> Result<Framing, BodyError> {
    let lengths = all_values(headers, "content-length");
    let encodings = all_values(headers, "transfer-encoding");

    // A proxy may have honoured either header. The server cannot tell which,
    // so it must not pick one.
    if !encodings.is_empty() && !lengths.is_empty() {
        return Err(BodyError::Malformed);
    }

    if !encodings.is_empty() {
        // RFC 9112 §6.1: combine the field lines, in order, into one list.
        let combined = encodings.join(",");
        let mut codings = combined.split(',').map(str::trim);
        let only = codings.next().unwrap_or_default();
        // The only framing implemented here is a single `chunked`. This also
        // rejects `xchunked`, `gzip, chunked`, and an empty list.
        if codings.next().is_some() || !only.eq_ignore_ascii_case("chunked") {
            return Err(BodyError::Malformed);
        }
        return Ok(Framing::Chunked);
    }

    let mut length = None;
    for value in &lengths {
        // `str::parse` would accept a leading `+`, which is not
        // `Content-Length` syntax and may be framed differently by a proxy.
        let value = value.trim();
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(BodyError::Malformed);
        }
        let Ok(parsed) = value.parse::<usize>() else {
            return Err(BodyError::Malformed);
        };
        match length {
            // Equal duplicates come from header rewriting and frame the same
            // message; a difference means the sender and this server disagree.
            Some(previous) if previous != parsed => return Err(BodyError::Malformed),
            _ => length = Some(parsed),
        }
    }

    Ok(match length {
        Some(length) => Framing::Length(length),
        None => Framing::None,
    })
}

/// Read the request body, collecting it when `keep` is true.
///
/// The framing is decided before anything is written or read: a malformed
/// announcement must not be answered with `100 Continue`, and its bytes must
/// not be left in the socket for the next request to parse.
///
/// With `keep` false the bytes are read and thrown away in a fixed-size
/// buffer, so a refusal can consume what the client is still sending without
/// allocating the body.
fn read_body(
    reader: &mut SocketReader,
    writer: &mut TcpStream,
    headers: &[(String, String)],
    keep: bool,
    limits: &ConnectionLimits,
) -> Result<Vec<u8>, BodyError> {
    let framing = framing(headers)?;

    if keep && !matches!(framing, Framing::None) && expects_continue(headers) {
        writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        writer.flush()?;
    }

    match framing {
        Framing::None => Ok(Vec::new()),
        Framing::Chunked => {
            reader.arm(limits.body_stall_timeout);
            read_chunked_body(reader, keep, limits.max_body_bytes)
        }
        Framing::Length(length) => {
            if length > limits.max_body_bytes {
                return Err(BodyError::TooLarge);
            }

            reader.arm(limits.body_stall_timeout);
            if !keep {
                discard(reader, length)?;
                return Ok(Vec::new());
            }

            read_exact_incremental(reader, length)
        }
    }
}

/// Read exactly `length` bytes, growing with the bytes that arrive.
///
/// A declared length is not a reason to reserve that much before any of it has
/// been sent, so the buffer follows the received bytes rather than the
/// announcement. `read_to_end` reports success at a short end-of-file, so the
/// length is checked rather than assumed.
fn read_exact_incremental(reader: &mut SocketReader, length: usize) -> Result<Vec<u8>, BodyError> {
    let mut bytes = Vec::with_capacity(length.min(64 * 1024));
    reader
        .by_ref()
        .take(length as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() != length {
        return Err(BodyError::from(std::io::Error::new(
            ErrorKind::UnexpectedEof,
            "the request body ended before its declared length",
        )));
    }
    Ok(bytes)
}

/// Read and throw away exactly `length` bytes.
fn discard(reader: &mut SocketReader, length: usize) -> std::io::Result<()> {
    let mut buffer = [0u8; 8192];
    let mut remaining = length;
    while remaining > 0 {
        let take = remaining.min(buffer.len());
        reader.read_exact(&mut buffer[..take])?;
        remaining -= take;
    }
    Ok(())
}

/// Read a chunked request body.
fn read_chunked_body(
    reader: &mut SocketReader,
    keep: bool,
    max_body_bytes: usize,
) -> Result<Vec<u8>, BodyError> {
    let mut body = Vec::new();

    loop {
        let line = read_chunk_line(reader)?;
        let size_text = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| std::io::Error::new(ErrorKind::InvalidData, "malformed chunk size"))?;

        if size == 0 {
            // Consume the trailer section. A client that closes after the
            // last chunk used to end it; keep that. An overlong line is not
            // a close.
            loop {
                match read_chunk_line(reader) {
                    Ok(trailer) if trailer.trim().is_empty() => break,
                    Ok(_) => {}
                    Err(BodyError::Io(_)) => break,
                    Err(err) => return Err(err),
                }
            }
            return Ok(body);
        }

        // Bound the size before using it. Subtraction follows the first
        // check, so a huge chunk header cannot wrap into an allocation.
        if size > max_body_bytes || body.len() > max_body_bytes - size {
            return Err(BodyError::TooLarge);
        }

        if keep {
            // Append from the socket rather than reserving the declared size:
            // a chunk header is a claim, and the bytes may never arrive.
            let before = body.len();
            reader.by_ref().take(size as u64).read_to_end(&mut body)?;
            if body.len() - before != size {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "a chunk ended before its declared size",
                )
                .into());
            }
        } else {
            discard(reader, size)?;
        }

        // The CRLF that closes the chunk.
        read_chunk_line(reader)?;
    }
}

/// Read one chunked line, mapping an overlong line to [`BodyError::Malformed`].
fn read_chunk_line(reader: &mut SocketReader) -> Result<String, BodyError> {
    match reader.read_line() {
        Ok(line) => Ok(line),
        Err(LineError::TooLong) => Err(BodyError::Malformed),
        Err(LineError::Io(err)) => Err(err.into()),
    }
}

/// Whether the connection should be kept open after this request.
fn wants_keep_alive(request: &Request) -> bool {
    let connection = request.header("connection").unwrap_or_default();
    if connection.eq_ignore_ascii_case("close") {
        return false;
    }
    if request.version.eq_ignore_ascii_case("HTTP/1.0") {
        return connection.eq_ignore_ascii_case("keep-alive");
    }
    true
}

/// Write a response.
fn write_response(
    writer: &mut TcpStream,
    response: Response,
    keep_alive: bool,
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        reason_phrase(response.status)
    );
    head.push_str("Server: eggpass\r\n");
    head.push_str(&format!("Date: {}\r\n", http_date()));
    head.push_str(if keep_alive {
        "Connection: keep-alive\r\n"
    } else {
        "Connection: close\r\n"
    });

    match response.body {
        Body::Bytes(bytes) => {
            head.push_str(&format!("Content-Length: {}\r\n", bytes.len()));
            for (name, value) in &response.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            writer.write_all(head.as_bytes())?;
            writer.write_all(&bytes)?;
        }
        Body::Stream(mut body) => {
            head.push_str("Transfer-Encoding: chunked\r\n");
            for (name, value) in &response.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            writer.write_all(head.as_bytes())?;
            // Flush the head so the client starts reading straight away.
            writer.flush()?;

            let mut buffer = [0u8; 8192];
            loop {
                let count = body.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                writer.write_all(format!("{count:x}\r\n").as_bytes())?;
                writer.write_all(&buffer[..count])?;
                writer.write_all(b"\r\n")?;
                // Flush every chunk: this is the whole point.
                writer.flush()?;
            }

            writer.write_all(b"0\r\n\r\n")?;
        }
    }

    writer.flush()?;
    Ok(())
}

/// The reason phrase for a status code.
pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        421 => "Misdirected Request",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

/// The current time in the HTTP date format.
fn http_date() -> String {
    // RFC 7231 dates are always in GMT.
    let now = crate::timeutil::now_unix();
    let days = now.div_euclid(86_400);
    let rest = now.rem_euclid(86_400);
    let (year, month, day) = crate::timeutil::civil_from_days(days);
    let weekday = ((days + 4).rem_euclid(7)) as usize;
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[weekday],
        day,
        MONTHS[(month - 1) as usize],
        year,
        rest / 3_600,
        (rest % 3_600) / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tcp_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let server = listener.accept().unwrap().0;
        (client, server)
    }

    #[test]
    fn an_oversized_body_error_names_the_configured_inline_media_limit() {
        let response = payload_too_large(64 * 1024 * 1024);
        assert_eq!(response.status, 413);
        let Body::Bytes(body) = response.body else {
            panic!("the 413 diagnostic is a complete response");
        };
        let body = String::from_utf8(body).unwrap();
        assert!(
            body.contains("the request body is larger than 67108864 bytes (64 MiB)"),
            "{body}"
        );
        assert!(
            body.contains(
                "inline media such as base64 images, audio, and files counts toward this limit"
            ),
            "{body}"
        );
        assert!(
            body.contains("Raise `server.max_body_bytes` in the configuration to allow more."),
            "{body}"
        );
        assert!(body.contains("body_too_large"), "{body}");
    }

    /// Limits for a unit test that only cares about one of them.
    fn test_limits(max_body_bytes: usize) -> ConnectionLimits {
        ConnectionLimits {
            max_body_bytes,
            idle_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
            head_timeout: Duration::from_secs(5),
            body_stall_timeout: Duration::from_secs(5),
        }
    }

    #[test]
    fn content_length_checks_use_the_configured_limit() {
        let (mut writer, server) = tcp_pair();
        let limits = test_limits(8);
        let mut reader = SocketReader::new(server, Duration::from_secs(5));
        let error = read_body(
            &mut reader,
            &mut writer,
            &[("content-length".to_string(), "9".to_string())],
            true,
            &limits,
        )
        .unwrap_err();
        assert!(matches!(error, BodyError::TooLarge));
    }

    /// The framing decision for a head written as name/value pairs.
    fn framing_of(headers: &[(&str, &str)]) -> Result<Framing, BodyError> {
        let headers: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        framing(&headers)
    }

    #[test]
    fn framing_decisions_are_table_driven() {
        use Framing::{Chunked, Length, None as NoBody};

        assert_eq!(framing_of(&[]).ok(), Some(NoBody));
        assert_eq!(framing_of(&[("Content-Length", "5")]).ok(), Some(Length(5)));
        assert_eq!(
            framing_of(&[("Content-Length", "0")]).ok(),
            Some(Length(0)),
            "an explicit empty body is still a length"
        );
        assert_eq!(
            framing_of(&[("content-length", "5"), ("Content-Length", "5")]).ok(),
            Some(Length(5)),
            "equal duplicates are accepted"
        );
        assert_eq!(
            framing_of(&[("Content-Length", "5"), ("Content-Length", "05")]).ok(),
            Some(Length(5)),
            "equal values written differently still agree"
        );
        assert_eq!(
            framing_of(&[("Transfer-Encoding", "chunked")]).ok(),
            Some(Chunked)
        );
        assert_eq!(
            framing_of(&[("Transfer-Encoding", "Chunked")]).ok(),
            Some(Chunked),
            "the coding name is case-insensitive"
        );

        for headers in [
            vec![("Content-Length", "5"), ("Content-Length", "6")],
            vec![("Content-Length", "abc")],
            vec![("Content-Length", "")],
            vec![("Content-Length", "-1")],
            vec![("Content-Length", "+5")],
            vec![("Content-Length", "5 5")],
            vec![("Content-Length", "99999999999999999999999999")],
            vec![("Content-Length", "5"), ("Transfer-Encoding", "chunked")],
            vec![("Transfer-Encoding", "gzip, chunked")],
            vec![("Transfer-Encoding", "chunked, gzip")],
            vec![("Transfer-Encoding", "xchunked")],
            vec![("Transfer-Encoding", "")],
            vec![
                ("Transfer-Encoding", "chunked"),
                ("Transfer-Encoding", "chunked"),
            ],
        ] {
            assert!(
                matches!(framing_of(&headers), Err(BodyError::Malformed)),
                "{headers:?} must be refused"
            );
        }
    }

    #[test]
    fn chunked_checks_use_the_configured_limit() {
        let (mut client, server) = tcp_pair();
        client.write_all(b"9\r\n").unwrap();
        let mut reader = SocketReader::new(server, Duration::from_secs(5));
        let error = read_chunked_body(&mut reader, true, 8).unwrap_err();
        assert!(matches!(error, BodyError::TooLarge));
    }

    #[test]
    fn reason_phrases_cover_the_codes_we_use() {
        assert_eq!(reason_phrase(200), "OK");
        assert_eq!(reason_phrase(401), "Unauthorized");
        assert_eq!(reason_phrase(502), "Bad Gateway");
    }

    #[test]
    fn the_http_date_is_well_formed() {
        let date = http_date();
        assert!(date.ends_with(" GMT"), "{date}");
        assert_eq!(date.split(' ').count(), 6, "{date}");
    }

    #[test]
    fn subslices_are_found() {
        assert_eq!(find_subslice(b"abc\r\n\r\ndef", b"\r\n\r\n"), Some(3));
        assert_eq!(find_subslice(b"abc", b"\r\n\r\n"), None);
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;

    fn start(handler: Handler) -> u16 {
        start_with_gate(
            Arc::new(|_: &Request| GateDecision::Proceed { keep_body: true }),
            handler,
        )
    }

    /// Start a server with an explicit gate.
    fn start_with_gate(gate: Gate, handler: Handler) -> u16 {
        let server = Arc::new(HttpServer::bind("127.0.0.1:0").unwrap());
        let port = server.local_addr().unwrap().port();
        let shutdown = Arc::new(AtomicBool::new(false));
        let running = Arc::clone(&server);
        std::thread::spawn(move || running.serve(shutdown, gate, handler));
        std::thread::sleep(Duration::from_millis(50));
        port
    }

    #[test]
    fn a_gate_sees_the_head_before_the_body() {
        // A gate that refuses everything: the handler must never run, the
        // body must never be read, and the client must not be told to
        // continue.
        let gate =
            Arc::new(|_: &Request| GateDecision::Refuse(Response::json(401, r#"{"error":"no"}"#)));
        let handler = Arc::new(|_: Request| -> Response { panic!("the handler must not run") });
        let port = start_with_gate(gate, handler);

        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "POST /v1/chat/completions HTTP/1.1\r\n\
             Host: 127.0.0.1\r\n\
             Content-Length: 100\r\n\
             Expect: 100-continue\r\n\r\n"
        )
        .unwrap();

        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        assert!(response.starts_with("HTTP/1.1 401"), "{response}");
        assert!(!response.contains("100 Continue"), "{response}");
    }

    #[test]
    fn a_refusal_survives_a_body_the_client_already_sent() {
        let gate =
            Arc::new(|_: &Request| GateDecision::Refuse(Response::json(401, r#"{"error":"no"}"#)));
        let handler = Arc::new(|_: Request| -> Response { panic!("the handler must not run") });
        let port = start_with_gate(gate, handler);

        // Larger than one read, so the drain path is exercised: closing with
        // the body unread sends a reset that can discard the response.
        let body = "x".repeat(64 * 1024);
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "POST /v1/chat/completions HTTP/1.1\r\n\
             Host: 127.0.0.1\r\n\
             Content-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();

        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    }

    /// A head whose framing is refused answers one `400` and closes.
    ///
    /// The gate proceeds and the handler panics, so a `400` here can only come
    /// from the framing decision. The request is followed by a complete second
    /// request in the same write: the failure this guards against is the first
    /// body's bytes being parsed as the next request line.
    fn assert_framing_refused(head: &str) {
        let gate = Arc::new(|_: &Request| GateDecision::Proceed { keep_body: true });
        let handler = Arc::new(|_: Request| -> Response {
            panic!("a request with malformed framing must not reach the handler")
        });
        let port = start_with_gate(gate, handler);

        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let request = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\n{head}\r\nGET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();

        // Reading to `Ok(0)` is the close: a read that timed out instead would
        // return an error here, and a second response would break the count.
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("the connection closes after the refusal");
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        assert!(response.contains("malformed_body"), "{response}");
        assert_eq!(
            response.matches("HTTP/1.1 ").count(),
            1,
            "one refusal and then a close: {response}"
        );
    }

    #[test]
    fn a_malformed_content_length_cannot_prefix_the_next_request() {
        assert_framing_refused("Content-Length: abc");
    }

    #[test]
    fn a_conflicting_content_length_is_refused() {
        assert_framing_refused("Content-Length: 5\r\nContent-Length: 6");
    }

    #[test]
    fn content_length_alongside_chunked_is_refused() {
        assert_framing_refused("Content-Length: 5\r\nTransfer-Encoding: chunked");
    }

    #[test]
    fn an_oversized_chunk_is_refused_and_the_server_survives() {
        let port = start(Arc::new(|_: Request| Response::json(200, "{}")));

        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "POST /v1/chat/completions HTTP/1.1\r\n\
             Host: 127.0.0.1\r\n\
             Transfer-Encoding: chunked\r\n\r\n"
        )
        .unwrap();
        write!(stream, "1\r\nA\r\nffffffffffffffff\r\n").unwrap();

        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 413"), "{response}");

        // The server is still serving.
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(5)))
            .build();
        let agent = ureq::Agent::new_with_config(config);
        let response = agent
            .get(&format!("http://127.0.0.1:{port}/health"))
            .call()
            .expect("the server still answers");
        assert_eq!(response.status().as_u16(), 200);
    }

    #[test]
    fn a_post_with_a_body_is_answered() {
        let port = start(Arc::new(|request: Request| {
            Response::json(
                200,
                format!(
                    "{{\"method\":\"{}\",\"len\":{},\"target\":\"{}\"}}",
                    request.method,
                    request.body.len(),
                    request.target
                ),
            )
        }));

        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(5)))
            .build();
        let agent = ureq::Agent::new_with_config(config);

        let response = agent
            .post(&format!("http://127.0.0.1:{port}/v1/chat/completions"))
            .header("Content-Type", "application/json")
            .send("{\"hello\":\"world\"}")
            .expect("the server answers");
        let body = response.into_body().read_to_string().unwrap();
        assert!(body.contains("\"len\":17"), "{body}");
    }

    /// Read whatever the server wrote, until it closes or the timeout fires.
    fn read_response(stream: &mut std::net::TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        response
    }

    fn probe_health(port: u16) -> u16 {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(5)))
            .build();
        let agent = ureq::Agent::new_with_config(config);
        agent
            .get(&format!("http://127.0.0.1:{port}/health"))
            .call()
            .expect("the server still answers")
            .status()
            .as_u16()
    }

    /// A chunk-size line of the cap plus one byte, and no newline.
    fn overlong_chunk_line() -> Vec<u8> {
        let mut line = Vec::with_capacity(MAX_LINE_BYTES + 1);
        line.resize(MAX_LINE_BYTES + 1, b'A');
        line
    }

    #[test]
    fn an_overlong_chunk_line_does_not_abort() {
        // Cap plus a small overshoot, and nothing more. Do not aim an
        // unbounded line at the server.
        let handler = Arc::new(|request: Request| {
            assert_eq!(
                request.path(),
                "/health",
                "the overlong request must not be handled"
            );
            Response::json(200, r#"{"status":"ok"}"#)
        });
        let port = start(handler);

        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut request = b"POST /v1/chat/completions HTTP/1.1\r\n\
             Host: 127.0.0.1\r\n\
             Transfer-Encoding: chunked\r\n\r\n"
            .to_vec();
        request.extend(overlong_chunk_line());
        stream.write_all(&request).unwrap();

        let response = read_response(&mut stream);
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        assert!(response.contains("malformed_body"), "{response}");
        assert_eq!(probe_health(port), 200);
    }

    #[test]
    fn a_refused_chunk_line_still_returns_the_refusal() {
        let gate = Arc::new(|request: &Request| {
            if request.path() == "/health" {
                GateDecision::Proceed { keep_body: false }
            } else {
                GateDecision::Refuse(Response::json(401, r#"{"error":"no"}"#))
            }
        });
        let handler = Arc::new(|request: Request| {
            assert_eq!(request.path(), "/health");
            Response::json(200, r#"{"status":"ok"}"#)
        });
        let port = start_with_gate(gate, handler);

        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut request = b"POST /v1/chat/completions HTTP/1.1\r\n\
             Host: 127.0.0.1\r\n\
             Transfer-Encoding: chunked\r\n\r\n"
            .to_vec();
        request.extend(overlong_chunk_line());
        stream.write_all(&request).unwrap();

        let response = read_response(&mut stream);
        assert!(response.starts_with("HTTP/1.1 401"), "{response}");
        assert!(!response.contains("malformed_body"), "{response}");
        assert_eq!(probe_health(port), 200);
    }

    /// Start a server with explicit request deadlines.
    fn start_with_timeouts(handler: Handler, head: Duration, body_stall: Duration) -> u16 {
        let gate: Gate = Arc::new(|_: &Request| GateDecision::Proceed { keep_body: true });
        let server = Arc::new(
            HttpServer::bind("127.0.0.1:0")
                .unwrap()
                .with_request_timeouts(head, body_stall),
        );
        let port = server.local_addr().unwrap().port();
        let shutdown = Arc::new(AtomicBool::new(false));
        let running = Arc::clone(&server);
        std::thread::spawn(move || running.serve(shutdown, gate, handler));
        std::thread::sleep(Duration::from_millis(50));
        port
    }

    #[test]
    fn a_stalled_head_is_closed_at_the_head_deadline() {
        let port = start_with_timeouts(
            Arc::new(|_: Request| Response::json(200, "{}")),
            Duration::from_millis(150),
            Duration::from_secs(5),
        );

        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // A request line and one header, then silence: the head never reaches
        // its blank line, and no single read blocks long enough for the idle
        // timeout to be what closes it.
        write!(stream, "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n").unwrap();

        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("the server closes a stalled head");
        assert!(
            response.is_empty(),
            "a stalled head must not be answered: {response}"
        );
    }

    #[test]
    fn a_stalled_body_is_closed_at_the_stall_deadline() {
        let port = start_with_timeouts(
            Arc::new(|_: Request| Response::json(200, "{}")),
            Duration::from_secs(5),
            Duration::from_millis(150),
        );

        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 10\r\n\r\nX"
        )
        .unwrap();

        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("the server closes a stalled body");
        assert!(
            response.is_empty(),
            "a stalled body must not be answered: {response}"
        );
    }

    #[test]
    fn a_slow_but_progressing_body_is_accepted() {
        // The head budget is far shorter than the body takes in total: only a
        // no-progress budget lets this through. A total body deadline would
        // fail here, which is why there is not one.
        let port = start_with_timeouts(
            Arc::new(|request: Request| {
                Response::json(200, format!("{{\"len\":{}}}", request.body.len()))
            }),
            Duration::from_millis(100),
            Duration::from_millis(400),
        );

        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: 12\r\n\r\n"
        )
        .unwrap();
        // Six writes 150 ms apart: 900 ms in total, nine times the head
        // budget, with no gap longer than the 400 ms body budget.
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(150));
            stream.write_all(b"ab").unwrap();
            stream.flush().unwrap();
        }

        let response = read_response(&mut stream);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("\"len\":12"), "{response}");
    }

    #[test]
    fn a_short_chunked_body_still_arrives() {
        let port = start(Arc::new(|request: Request| {
            Response::bytes(200, Vec::new(), request.body)
        }));

        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            stream,
            "POST /v1/chat/completions HTTP/1.1\r\n\
             Host: 127.0.0.1\r\n\
             Transfer-Encoding: chunked\r\n\r\n\
             5\r\nhello\r\n0\r\n\r\n"
        )
        .unwrap();

        let response = read_response(&mut stream);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("hello"), "{response}");
    }

    #[test]
    fn a_health_request_does_not_keep_its_body() {
        let gate = Arc::new(|request: &Request| GateDecision::Proceed {
            keep_body: request.path() != "/health" && request.path() != "/healthz",
        });
        let handler = Arc::new(|request: Request| {
            assert!(
                request.body.is_empty(),
                "{} retained {} body bytes",
                request.path(),
                request.body.len()
            );
            crate::server::health::handle()
        });
        let port = start_with_gate(gate, handler);

        for path in ["/health", "/healthz"] {
            let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(
                stream,
                "GET {path} HTTP/1.1\r\n\
                 Host: 127.0.0.1\r\n\
                 Content-Length: 5\r\n\
                 Connection: close\r\n\r\n\
                 hello"
            )
            .unwrap();
            let response = read_response(&mut stream);
            assert!(response.starts_with("HTTP/1.1 200"), "{path}: {response}");
            assert!(response.contains(r#""status":"ok""#), "{path}: {response}");
            assert!(
                response.contains(r#""service":"eggpass""#),
                "{path}: {response}"
            );
        }
    }
}
