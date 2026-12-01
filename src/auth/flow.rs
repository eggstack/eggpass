//! Browser-loopback and device-code login flows. The loopback port is random
//! and independent of the daemon API port; provider differences live in specs.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use url::Url;

use super::client::{AuthError, OAuthClient, UserInfo};
use super::store::StoredAuth;
use crate::provider::ProviderSpec;
use eggpass_auth::Credentials;

#[derive(Debug)]
pub enum FlowError {
    Auth(AuthError),
    Timeout,
    /// Retained for compatibility; foreign callbacks no longer produce it.
    #[allow(dead_code)]
    StateMismatch,
    Provider {
        error: String,
        description: Option<String>,
    },
    NoCode,
    /// Only the parsed host is retained; a hostile device URL is never printed.
    UntrustedUrl {
        host: Option<String>,
    },
    Unsupported(&'static str),
    /// Missing device-flow support falls back to browser login.
    DeviceUnavailable,
    Io(String),
}

impl std::fmt::Display for FlowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlowError::Auth(err) => write!(f, "{err}"),
            FlowError::Timeout => {
                write!(
                    f,
                    "timed out waiting for the browser callback or a pasted response"
                )
            }
            FlowError::StateMismatch => {
                write!(
                    f,
                    "the callback carried a `state` we did not issue; refusing the login"
                )
            }
            FlowError::Provider { error, description } => match description {
                Some(description) => {
                    write!(f, "the provider refused the login: {error} ({description})")
                }
                None => write!(f, "the provider refused the login: {error}"),
            },
            FlowError::NoCode => write!(f, "the callback did not carry an authorization code"),
            FlowError::UntrustedUrl { host: Some(host) } => {
                write!(f, "refusing to open a verification page on {host}")
            }
            FlowError::UntrustedUrl { host: None } => {
                write!(f, "the verification URL could not be parsed")
            }
            FlowError::Unsupported(what) => {
                write!(f, "{what} is not supported for this provider")
            }
            FlowError::DeviceUnavailable => {
                write!(f, "the provider does not publish a device-code endpoint")
            }
            FlowError::Io(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for FlowError {}

impl From<AuthError> for FlowError {
    fn from(err: AuthError) -> FlowError {
        FlowError::Auth(err)
    }
}

#[derive(Debug)]
pub struct LoginOutcome {
    pub auth: StoredAuth,
}

pub enum Callback {
    Url(String),
    /// Pasted codes require a provider with a fixed client ID.
    Code(String),
}

impl std::fmt::Debug for Callback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Url(_) => f.write_str("Callback::Url(<redacted>)"),
            Self::Code(_) => f.write_str("Callback::Code(<redacted>)"),
        }
    }
}

/// Reuse the stored issued client ID on reauthorization; a first login may
/// register a new one.
pub fn login_loopback(
    spec: &ProviderSpec,
    client: &OAuthClient,
    existing: Option<&StoredAuth>,
) -> Result<LoginOutcome, FlowError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|err| FlowError::Io(format!("could not bind a loopback port: {err}")))?;
    let port = listener
        .local_addr()
        .map_err(|err| FlowError::Io(format!("could not read the loopback address: {err}")))?
        .port();

    // Match the provider's callback allow-list exactly; only the port may vary.
    let redirect_uri = format!("http://127.0.0.1:{port}{}", spec.callback_path);
    let pending = client.begin_authorization(&redirect_uri, existing)?;
    let authorize_url = Url::parse(pending.authorization_url())
        .map_err(|_| FlowError::Auth(AuthError::InvalidResponse))?;
    let mut states = authorize_url
        .query_pairs()
        .filter(|(name, _)| name == "state")
        .map(|(_, value)| value.into_owned());
    let state = states
        .next()
        .filter(|_| states.next().is_none())
        .ok_or(FlowError::Auth(AuthError::InvalidResponse))?;
    let url = pending.authorization_url().to_string();

    // Issued-client providers require the full callback URL, not a pasted code.
    let allow_pasted_code = !spec.issues_client_id;
    let pasted = watch_stdin_for_response();

    println!("Opening your browser to complete the login.");
    println!("If it does not open, visit this URL yourself:\n\n  {url}\n");
    if pasted.is_some() {
        println!(
            "If the browser is on another machine or cannot reach this callback, copy the full callback URL from its address bar and paste it here."
        );
        if allow_pasted_code {
            println!("A standalone authorization code also works for this provider.");
        } else {
            println!("Paste the complete URL, not just the code.");
        }
    }
    let _ = webbrowser::open(&url);

    // Both transports share one PKCE transaction; failed validation leaves it
    // available for another callback or paste.
    let validate_callback_url =
        |callback_url: &str| client.validate_authorization_callback(&pending, callback_url);
    let callback = wait_for_callback(
        listener,
        &state,
        spec.callback_path,
        pasted,
        allow_pasted_code,
        validate_callback_url,
    )?;
    let credentials = match callback {
        Callback::Url(callback_url) => client.complete_authorization(pending, &callback_url)?,
        Callback::Code(code) => client.complete_authorization_with_code(pending, &code)?,
    };

    Ok(finish(spec, client, credentials, existing))
}

pub fn login_device(
    spec: &ProviderSpec,
    client: &OAuthClient,
    existing: Option<&StoredAuth>,
) -> Result<LoginOutcome, FlowError> {
    if !spec.supports_device_flow {
        return Err(FlowError::Unsupported("the device-code flow"));
    }

    let device = match client.request_device_code() {
        Ok(device) => device,
        // xAI's device-endpoint 404 means fall back to browser login.
        Err(AuthError::Http { status: 404 }) => return Err(FlowError::DeviceUnavailable),
        Err(err) => return Err(err.into()),
    };

    // Recheck the library-validated URL before presenting or opening it.
    require_trusted_verification_url(device.verification_uri(), spec.trusted_device_hosts)?;
    if let Some(complete) = device.verification_uri_complete() {
        require_trusted_verification_url(complete, spec.trusted_device_hosts)?;
    }

    let open_url = device
        .verification_uri_complete()
        .unwrap_or_else(|| device.verification_uri());

    println!(
        "Open this page to approve the login:\n\n  {}\n",
        device.verification_uri()
    );
    println!("Your code is: {}\n", device.user_code());
    let _ = webbrowser::open(open_url);

    let credentials = match client.poll_device_authorization(&device, device.expires_in()) {
        Ok(credentials) => credentials,
        Err(AuthError::DeviceExpired) => return Err(FlowError::Timeout),
        Err(AuthError::ProviderDenied(error)) => {
            return Err(FlowError::Provider {
                error,
                description: None,
            });
        }
        Err(err) => return Err(err.into()),
    };
    println!("Approved.");
    Ok(finish(spec, client, credentials, existing))
}

fn finish(
    spec: &ProviderSpec,
    client: &OAuthClient,
    credentials: Credentials,
    existing: Option<&StoredAuth>,
) -> LoginOutcome {
    let mut account = client.userinfo(credentials.access_token()).ok();
    if let Some(id_token) = credentials.id_token() {
        let claims = super::client::claims_from_id_token(id_token);
        let account = account.get_or_insert_with(UserInfo::default);
        if account.email.is_none() {
            account.email = claims.email;
        }
        if account.user_id.is_none() {
            account.user_id = claims.user_id;
        }
    }

    // Use the token response scope; retain the prior value only if omitted.
    let scope = credentials
        .scope()
        .map(str::to_string)
        .or_else(|| existing.and_then(|auth| auth.scope.clone()));
    let ext_agent_host_id = existing
        .and_then(|auth| auth.ext_agent_host_id.clone())
        .or_else(|| {
            spec.extra_authorize_params
                .iter()
                .find(|(name, _)| name == "ext_agent_host_id")
                .map(|(_, value)| value.clone())
        });

    let mut auth = StoredAuth {
        access_token: credentials.access_token().to_string(),
        refresh_token: credentials.refresh_token().map(str::to_string),
        id_token: credentials.id_token().map(str::to_string),
        token_type: credentials.token_type().to_string(),
        scope,
        client_id: credentials.client_id().to_string(),
        issuer: credentials.issuer().to_string(),
        expires_at: credentials.expires_at(),
        obtained_at: credentials.obtained_at(),
        user_id: account.as_ref().and_then(|info| info.user_id.clone()),
        email: account.as_ref().and_then(|info| info.email.clone()),
        ext_agent_host_id,
        plan_enabled: false,
    };

    // ChatGPT plan access requires its granted scope.
    auth.plan_enabled = auth.has_scope(crate::provider::openai::PLAN_SCOPE);

    LoginOutcome { auth }
}

fn wait_for_callback<F>(
    listener: TcpListener,
    state: &str,
    callback_path: &str,
    pasted: Option<mpsc::Receiver<String>>,
    allow_pasted_code: bool,
    validate_callback_url: F,
) -> Result<Callback, FlowError>
where
    F: Fn(&str) -> Result<(), AuthError>,
{
    listener.set_nonblocking(true).map_err(|err| {
        FlowError::Io(format!("could not configure the callback listener: {err}"))
    })?;
    let local_addr = listener
        .local_addr()
        .map_err(|err| FlowError::Io(format!("could not read the callback address: {err}")))?;

    let deadline = Instant::now() + Duration::from_secs(super::CALLBACK_TIMEOUT_SECS);

    loop {
        if Instant::now() >= deadline {
            return Err(FlowError::Timeout);
        }

        // The loop accepts pasted input and browser callbacks concurrently.
        if let Some(pasted) = &pasted
            && let Ok(line) = pasted.try_recv()
        {
            let candidate = line.trim();
            if looks_like_callback_url(candidate) {
                match validate_callback_url(candidate) {
                    Ok(()) => {
                        println!("Using the callback URL you pasted.");
                        return Ok(Callback::Url(candidate.to_string()));
                    }
                    Err(AuthError::ProviderDenied(error)) => {
                        return Err(FlowError::Provider {
                            error,
                            description: None,
                        });
                    }
                    Err(_) => println!(
                        "That callback URL does not match this login. Paste the complete URL from the browser address bar."
                    ),
                }
            } else if allow_pasted_code && looks_like_authorization_code(candidate) {
                println!("Using the code you pasted.");
                return Ok(Callback::Code(candidate.to_string()));
            } else if !allow_pasted_code && looks_like_authorization_code(candidate) {
                println!(
                    "Paste the complete callback URL; the code alone is not enough for this provider."
                );
            } else {
                println!("Paste the full callback URL from the browser address bar.");
            }
        }

        match listener.accept() {
            Ok((mut stream, _)) => {
                let request = read_request(&mut stream)?;
                let Some(target) = request.split_whitespace().nth(1) else {
                    respond(&mut stream, 400, "Bad Request", "malformed request")?;
                    continue;
                };
                let (path, query) = split_target(target);

                if path != callback_path {
                    respond(&mut stream, 404, "Not Found", "not found")?;
                    continue;
                }

                let params = parse_query(&query);

                // Ignore callbacks without our state to prevent local cross-talk.
                if params.get("state").map(String::as_str) != Some(state) {
                    respond(
                        &mut stream,
                        400,
                        "Login failed",
                        "The login could not be verified. You can close this window.",
                    )?;
                    continue;
                }

                if let Some(error) = params.get("error") {
                    let description = params.get("error_description").cloned();
                    respond(
                        &mut stream,
                        400,
                        "Login failed",
                        "The login was refused. You can close this window.",
                    )?;
                    return Err(FlowError::Provider {
                        error: error.clone(),
                        description,
                    });
                }

                let Some(_code) = params.get("code") else {
                    respond(
                        &mut stream,
                        400,
                        "Login failed",
                        "No authorization code was returned. You can close this window.",
                    )?;
                    return Err(FlowError::NoCode);
                };

                let callback_url = format!("http://{local_addr}{target}");
                if validate_callback_url(&callback_url).is_err() {
                    respond(
                        &mut stream,
                        400,
                        "Login failed",
                        "The login could not be verified. You can close this window.",
                    )?;
                    continue;
                }

                respond(
                    &mut stream,
                    200,
                    "Login complete",
                    "You are logged in. You can close this window and return to your terminal.",
                )?;
                return Ok(Callback::Url(callback_url));
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(err) => {
                return Err(FlowError::Io(format!(
                    "could not accept a connection: {err}"
                )));
            }
        }
    }
}

/// Read pasted callbacks only from a terminal; never consume piped input.
fn watch_stdin_for_response() -> Option<mpsc::Receiver<String>> {
    use std::io::IsTerminal;

    if !std::io::stdin().is_terminal() {
        return None;
    }

    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            match std::io::stdin().read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim().to_string();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if sender.send(trimmed).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    Some(receiver)
}

fn looks_like_callback_url(candidate: &str) -> bool {
    candidate.contains("://")
}

/// Authorization codes are opaque; reject only empty, whitespace, or prose.
fn looks_like_authorization_code(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.len() >= 8
        && candidate.len() <= 512
        && !candidate.chars().any(char::is_whitespace)
        && candidate.chars().all(|c| c.is_ascii_graphic())
}

fn read_request(stream: &mut std::net::TcpStream) -> Result<String, FlowError> {
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .map_err(|err| FlowError::Io(format!("could not configure the socket: {err}")))?;

    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream
            .read(&mut chunk)
            .map_err(|err| FlowError::Io(format!("could not read the callback: {err}")))?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") || buffer.len() > 16 * 1024 {
            break;
        }
    }

    Ok(String::from_utf8_lossy(&buffer).to_string())
}

fn split_target(target: &str) -> (String, String) {
    match target.split_once('?') {
        Some((path, query)) => (percent_decode(path), query.to_string()),
        None => (percent_decode(target), String::new()),
    }
}

fn parse_query(query: &str) -> std::collections::HashMap<String, String> {
    let mut params = std::collections::HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = match pair.split_once('=') {
            Some((key, value)) => (key, value),
            None => (pair, ""),
        };
        params.insert(percent_decode(key), percent_decode(value));
    }
    params
}

pub fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = &value[index + 1..index + 3];
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            other => {
                out.push(other);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn respond(
    stream: &mut std::net::TcpStream,
    status: u16,
    title: &str,
    message: &str,
) -> Result<(), FlowError> {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family:system-ui;margin:4rem auto;max-width:32rem\">\
         <h1>{title}</h1><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {length}\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        reason = reason_phrase(status),
        length = body.len(),
        body = body,
    );
    stream
        .write_all(response.as_bytes())
        .map_err(|err| FlowError::Io(format!("could not answer the callback: {err}")))?;
    let _ = stream.flush();
    Ok(())
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Error",
    }
}

enum UrlTrust {
    Trusted,
    /// `host` is present only when WHATWG parsing produced one.
    Refused {
        host: Option<String>,
    },
}

/// Validate the WHATWG host the browser will open. Reject backslashes,
/// whitespace, and control bytes first because browsers may treat backslashes
/// as delimiters and redirect away from an apparently trusted host.
pub fn is_trusted_verification_url(url: &str, trusted_hosts: &[&str]) -> bool {
    matches!(
        classify_verification_url(url, trusted_hosts),
        UrlTrust::Trusted
    )
}

/// Refusals retain only the parsed host, never the raw URL.
fn require_trusted_verification_url(url: &str, trusted_hosts: &[&str]) -> Result<(), FlowError> {
    if is_trusted_verification_url(url, trusted_hosts) {
        return Ok(());
    }
    let host = match classify_verification_url(url, trusted_hosts) {
        UrlTrust::Refused { host } => host,
        UrlTrust::Trusted => None,
    };
    Err(FlowError::UntrustedUrl { host })
}

fn classify_verification_url(url: &str, trusted_hosts: &[&str]) -> UrlTrust {
    if trusted_hosts.is_empty() {
        return UrlTrust::Refused { host: None };
    }
    if url
        .bytes()
        .any(|byte| byte == b'\\' || byte.is_ascii_whitespace() || byte < 0x20)
    {
        return UrlTrust::Refused { host: None };
    }

    let Ok(parsed) = Url::parse(url) else {
        return UrlTrust::Refused { host: None };
    };
    let host = verification_host(&parsed);
    if parsed.scheme() != "https" {
        return UrlTrust::Refused { host };
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return UrlTrust::Refused { host };
    }
    match &host {
        Some(host) if host_is_trusted(host, trusted_hosts) => UrlTrust::Trusted,
        _ => UrlTrust::Refused { host },
    }
}

fn verification_host(parsed: &Url) -> Option<String> {
    let host = parsed.host_str()?;
    Some(host.strip_suffix('.').unwrap_or(host).to_string())
}

fn host_is_trusted(host: &str, trusted_hosts: &[&str]) -> bool {
    trusted_hosts
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(host))
}

#[cfg(test)]
mod tests {
    use super::*;

    const XAI_HOSTS: &[&str] = &["accounts.x.ai", "auth.x.ai", "x.ai"];

    #[test]
    fn trusted_hosts_are_accepted() {
        assert!(is_trusted_verification_url(
            "https://accounts.x.ai/oauth2/device",
            XAI_HOSTS
        ));
        assert!(is_trusted_verification_url(
            "https://accounts.x.ai/oauth2/device?user_code=ABCD-1234",
            XAI_HOSTS
        ));
        assert!(is_trusted_verification_url(
            "https://auth.x.ai/oauth2/device",
            XAI_HOSTS
        ));
        assert!(is_trusted_verification_url(
            "https://Accounts.X.AI/oauth2/device",
            XAI_HOSTS
        ));
        assert!(is_trusted_verification_url(
            "https://accounts.x.ai:443/oauth2/device",
            XAI_HOSTS
        ));
    }

    #[test]
    fn other_hosts_are_refused() {
        assert!(!is_trusted_verification_url(
            "https://evil.example.com/device",
            XAI_HOSTS
        ));
        assert!(!is_trusted_verification_url(
            "https://accounts.x.ai.evil.com/device",
            XAI_HOSTS
        ));
        assert!(!is_trusted_verification_url(
            "http://accounts.x.ai/device",
            XAI_HOSTS
        ));
        assert!(!is_trusted_verification_url("accounts.x.ai", XAI_HOSTS));
        assert!(!is_trusted_verification_url(
            "javascript:alert(1)",
            XAI_HOSTS
        ));
        assert!(!is_trusted_verification_url(
            "https://accounts.x.ai/device path",
            XAI_HOSTS
        ));
        assert!(!is_trusted_verification_url(
            "https://accounts.x.ai/\u{1}device",
            XAI_HOSTS
        ));
    }

    #[test]
    fn a_provider_with_no_trusted_hosts_refuses_everything() {
        assert!(!is_trusted_verification_url(
            "https://auth.openai.com/device",
            &[]
        ));
    }

    #[test]
    fn query_strings_are_parsed() {
        let params = parse_query("code=abc&state=xyz&scope=openid%20email");
        assert_eq!(params.get("code").map(String::as_str), Some("abc"));
        assert_eq!(params.get("state").map(String::as_str), Some("xyz"));
        assert_eq!(
            params.get("scope").map(String::as_str),
            Some("openid email")
        );
    }

    #[test]
    fn request_targets_are_split() {
        let (path, query) = split_target("/callback?code=abc&state=xyz");
        assert_eq!(path, "/callback");
        assert_eq!(query, "code=abc&state=xyz");
    }

    #[test]
    fn percent_decoding_handles_escapes() {
        assert_eq!(percent_decode("a%2Fb"), "a/b");
        assert_eq!(percent_decode("a+b"), "a b");
        assert_eq!(percent_decode("100%"), "100%");
    }

    #[test]
    fn an_authorization_code_is_recognised_by_its_shape() {
        assert!(looks_like_authorization_code("SplxlOBeZQQYbYS6WxSbIA"));
        assert!(looks_like_authorization_code("abc-123_DEF.456"));
        assert!(!looks_like_authorization_code(""));
        assert!(!looks_like_authorization_code("short"));
        assert!(!looks_like_authorization_code("two words here"));
        assert!(!looks_like_authorization_code(&"x".repeat(513)));
    }

    #[test]
    fn a_pasted_code_finishes_the_login_without_a_callback() {
        // x.ai may offer a code instead of redirecting; accept it beside
        // loopback callbacks, as the official CLI does.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (sender, receiver) = mpsc::channel();
        sender.send("SplxlOBeZQQYbYS6WxSbIA".to_string()).unwrap();

        let callback =
            wait_for_callback(listener, "state", "/callback", Some(receiver), true, |_| {
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            callback,
            Callback::Code(code) if code == "SplxlOBeZQQYbYS6WxSbIA"
        ));
    }

    #[test]
    fn a_pasted_line_that_is_not_a_code_is_ignored() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (sender, receiver) = mpsc::channel();
        sender.send("what was that again".to_string()).unwrap();

        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let _ = sender.send("SplxlOBeZQQYbYS6WxSbIA".to_string());
        });

        let callback =
            wait_for_callback(listener, "state", "/callback", Some(receiver), true, |_| {
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            callback,
            Callback::Code(code) if code == "SplxlOBeZQQYbYS6WxSbIA"
        ));
    }

    #[test]
    fn a_full_callback_url_can_be_pasted_and_is_redacted_from_debug() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let callback_url = format!(
            "http://{address}/auth/callback?code=callback-secret&state=issued-state&client_id=issued-client&scope=openid"
        );
        let expected = callback_url.clone();
        let (sender, receiver) = mpsc::channel();
        // OpenAI's issued client ID requires the full callback URL.
        sender.send("SplxlOBeZQQYbYS6WxSbIA".to_string()).unwrap();
        sender.send(callback_url.clone()).unwrap();

        let callback = wait_for_callback(
            listener,
            "issued-state",
            "/auth/callback",
            Some(receiver),
            false,
            |candidate| {
                if candidate == expected {
                    Ok(())
                } else {
                    Err(AuthError::InvalidResponse)
                }
            },
        )
        .unwrap();

        let debug = format!("{callback:?}");
        assert!(!debug.contains("callback-secret"));
        assert!(!debug.contains(&callback_url));
        assert!(matches!(callback, Callback::Url(url) if url == callback_url));
    }

    #[test]
    fn an_invalid_paste_does_not_stop_waiting_for_a_loopback_callback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = "issued-state-9f3c7a1e4b2d";
        let bad_url = format!("http://127.0.0.1:{port}/callback?code=wrong&state=another-login");
        let (sender, receiver) = mpsc::channel();
        sender.send(bad_url).unwrap();

        let target = format!("/callback?code=goodcode12&state={state}");
        let expected_url = format!("http://127.0.0.1:{port}{target}");
        let (response_sender, response_receiver) = mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let response = exchange_callback(port, &target);
            let _ = response_sender.send(response);
        });

        let accepted_url = expected_url.clone();
        let callback = wait_for_callback(
            listener,
            state,
            "/callback",
            Some(receiver),
            false,
            |candidate| {
                if candidate == accepted_url {
                    Ok(())
                } else {
                    Err(AuthError::InvalidResponse)
                }
            },
        )
        .unwrap();
        let response = response_receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the browser callback was handled");
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(matches!(callback, Callback::Url(url) if url == expected_url));
    }

    fn exchange_callback(port: u16, target: &str) -> String {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))
            .unwrap_or_else(|err| panic!("callback connect to {target} failed: {err}"));
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        response
    }

    fn callback_result(target: &str, state: &str) -> Result<Callback, FlowError> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state_owned = state.to_string();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result =
                wait_for_callback(listener, &state_owned, "/callback", None, false, |_| Ok(()));
            let _ = sender.send(result);
        });
        std::thread::sleep(Duration::from_millis(50));
        let _ = exchange_callback(port, target);
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the callback wait finished")
    }

    #[test]
    fn a_foreign_callback_does_not_cancel_the_login() {
        let state = "issued-state-9f3c7a1e4b2d";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected = state.to_string();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result =
                wait_for_callback(listener, &expected, "/callback", None, false, |_| Ok(()));
            let _ = sender.send(result);
        });
        std::thread::sleep(Duration::from_millis(50));

        for target in [
            "/callback?error=access_denied",
            "/callback?error=access_denied&state=wrong",
            "/callback",
            "/nope",
        ] {
            let response = exchange_callback(port, target);
            assert!(
                response.starts_with("HTTP/1.1 400") || response.starts_with("HTTP/1.1 404"),
                "{target}: {response}"
            );
            assert!(!response.contains(state), "{target}: {response}");
        }

        let good = exchange_callback(port, &format!("/callback?code=goodcode12&state={state}"));
        assert!(good.starts_with("HTTP/1.1 200"), "{good}");

        let callback = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the login wait finished")
            .expect("a later callback with the issued state finishes the login");
        assert!(matches!(
            callback,
            Callback::Url(url) if url.ends_with(&format!("/callback?code=goodcode12&state={state}"))
        ));
    }

    #[test]
    fn a_matching_state_still_ends_the_login() {
        match callback_result("/callback?error=access_denied&state=the-state", "the-state") {
            Err(FlowError::Provider { error, .. }) => assert_eq!(error, "access_denied"),
            other => panic!("expected a provider refusal, got {other:?}"),
        }

        match callback_result("/callback?state=the-state", "the-state") {
            Err(FlowError::NoCode) => {}
            other => panic!("expected no code, got {other:?}"),
        }

        let callback = callback_result("/callback?code=goodcode12&state=the-state", "the-state")
            .expect("a code with the issued state finishes the login");
        assert!(matches!(
            callback,
            Callback::Url(url) if url.ends_with("/callback?code=goodcode12&state=the-state")
        ));
    }

    #[test]
    fn an_ignored_callback_does_not_echo_the_state() {
        let state = "issued-state-9f3c7a1e4b2d";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected = state.to_string();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result =
                wait_for_callback(listener, &expected, "/callback", None, false, |_| Ok(()));
            let _ = sender.send(result);
        });
        std::thread::sleep(Duration::from_millis(50));

        // Never echo the callback query, which carries the issued state.
        let response = exchange_callback(port, &format!("/callback?extra={state}&error=nope"));
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        assert!(!response.contains(state), "{response}");

        let _ = exchange_callback(port, &format!("/callback?code=goodcode12&state={state}"));
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the login wait finished")
            .expect("the issued callback still finishes the login");
    }

    #[test]
    fn a_backslash_host_is_not_trusted() {
        for url in [
            r"https://evil.example\@accounts.x.ai/oauth2/device",
            r"https://evil.example\@auth.x.ai/oauth2/device",
            r"https://evil.example\@x.ai/oauth2/device",
        ] {
            assert!(
                !is_trusted_verification_url(url, XAI_HOSTS),
                "{url} must be refused"
            );
        }
    }

    #[test]
    fn a_raw_backslash_is_refused() {
        assert!(!is_trusted_verification_url(
            r"https://accounts.x.ai\@evil.example/oauth2/device",
            XAI_HOSTS
        ));
    }

    #[test]
    fn userinfo_is_refused() {
        assert!(!is_trusted_verification_url(
            "https://user@accounts.x.ai/oauth2/device",
            XAI_HOSTS
        ));
        assert!(!is_trusted_verification_url(
            "https://evil.example%5C@accounts.x.ai/device",
            XAI_HOSTS
        ));
    }

    #[test]
    fn a_trailing_dot_on_a_trusted_host_is_accepted() {
        assert!(is_trusted_verification_url(
            "https://accounts.x.ai./device",
            XAI_HOSTS
        ));
    }

    #[test]
    fn the_untrusted_url_error_does_not_echo_the_url() {
        let raw = r"https://evil.example\@accounts.x.ai/oauth2/device?user_code=SECRET";
        let text = require_trusted_verification_url(raw, XAI_HOSTS)
            .expect_err("a backslash URL is refused")
            .to_string();
        assert!(!text.contains(raw), "{text}");
        assert!(!text.contains("user_code"), "{text}");
        assert!(!text.contains('\\'), "{text}");
        assert!(!text.contains("evil.example"), "{text}");
        assert!(text.contains("could not be parsed"), "{text}");

        let parsed = "https://evil.example/oauth2/device?user_code=SECRET";
        let text = require_trusted_verification_url(parsed, XAI_HOSTS)
            .expect_err("an untrusted host is refused")
            .to_string();
        assert!(text.contains("evil.example"), "{text}");
        assert!(!text.contains(parsed), "{text}");
        assert!(!text.contains("user_code"), "{text}");
        assert!(!text.contains("SECRET"), "{text}");
    }
}
