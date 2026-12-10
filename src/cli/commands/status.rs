use std::time::Duration;

use crate::auth::refresh::TokenError;
use crate::auth::store;
use crate::cli::Context;
use crate::daemon::{self, DaemonState};
use crate::provider::{ProviderId, ProviderRuntime};
use crate::timeutil;
use crate::upstream::Method;

/// Keep both sections in the output so status stays easy to grep.
pub fn status(context: &Context) -> Result<(), crate::cli::CommandError> {
    print_accounts(context);
    println!();
    print_server(context);
    Ok(())
}

fn print_accounts(context: &Context) {
    println!("Accounts:");

    for provider in ProviderId::all() {
        let label = format!("  {:<8}", provider.display_name());
        let path = context.paths.credential_file(provider.as_str());

        let auth = match store::load(&path) {
            Ok(auth) => auth,
            Err(err) => {
                println!("{label}error reading the credential file: {err}");
                continue;
            }
        };

        let Some(auth) = auth else {
            println!("{label}logged out");
            continue;
        };

        println!("{label}logged in");
        println!(
            "    email:    {}",
            auth.email.clone().unwrap_or_else(|| "-".to_string())
        );
        println!(
            "    user id:  {}",
            auth.user_id.clone().unwrap_or_else(|| "-".to_string())
        );

        if provider == ProviderId::OpenAi {
            println!(
                "    plan:     {}",
                if auth.plan_enabled {
                    "ChatGPT plan usage enabled"
                } else {
                    "ChatGPT plan usage not granted"
                }
            );
        }

        let expires_at = auth.effective_expires_at();
        let remaining = expires_at - timeutil::now_unix();
        if remaining <= 0 {
            if auth.refresh_token.is_some() {
                // Refresh now. A promise of a later refresh is what leaves a
                // dead credential looking alive.
                match refresh_expired(context, provider) {
                    Ok(Some(refreshed)) => {
                        let remaining = refreshed.effective_expires_at() - timeutil::now_unix();
                        println!(
                            "    token:    valid, expires in {}",
                            timeutil::humanize_duration(remaining)
                        );
                    }
                    Ok(None) => println!("    token:    expired — run `eggpass login`"),
                    Err(error) => println!(
                        "    token:    expired — {}",
                        super::refresh::short_reason(&error)
                    ),
                }
            } else {
                println!("    token:    expired — run `eggpass login`");
            }
        } else {
            println!(
                "    token:    valid, expires in {}",
                timeutil::humanize_duration(remaining)
            );
        }
    }
}

/// How long the status command waits for an expired credential to be
/// refreshed. A refresh that another process holds is reported rather than
/// waited on.
const STATUS_REFRESH_TIMEOUT: Duration = Duration::from_secs(10);

/// Refresh an expired credential now, so the status line reports the truth.
fn refresh_expired(
    context: &Context,
    provider: ProviderId,
) -> Result<Option<store::StoredAuth>, TokenError> {
    refresh_expired_within(context, provider, STATUS_REFRESH_TIMEOUT)
}

/// Refresh an expired credential within a deadline.
fn refresh_expired_within(
    context: &Context,
    provider: ProviderId,
    timeout: Duration,
) -> Result<Option<store::StoredAuth>, TokenError> {
    let runtime = ProviderRuntime::new(provider, &context.config, &context.paths);
    runtime.tokens.refresh_now_with_timeout(timeout)?;
    let path = context.paths.credential_file(provider.as_str());
    store::load(&path).map_err(TokenError::Store)
}

fn print_server(context: &Context) {
    let state = daemon::state(
        &context.paths.pid_file(),
        &context.config.host,
        context.config.port,
    );

    match state {
        DaemonState::Running { pid, host, port } => {
            println!("Server:   running");
            println!("  pid:       {pid}");
            println!(
                "  url:       http://{}:{port}/v1",
                daemon::probe_host(&host)
            );
            println!("  host:      {host}");
            println!("  port:      {port}");
            println!("  auth:      {}", auth_summary(context));
            println!("  upstream:  {}", context.config.upstream.display_name());
            println!("  models:    {}", model_count(context));
            println!(
                "  eggpool:   {}",
                crate::eggpool::status_summary(&context.config.eggpool, &context.paths, true)
            );
        }
        DaemonState::Stale { pid } => {
            println!("Server:   stopped");
            println!("  pid:       {pid} (stale)");
            println!("  url:       {}", context.config.api_base_url());
            println!("  auth:      {}", auth_summary(context));
            println!(
                "  eggpool:   {}",
                crate::eggpool::status_summary(&context.config.eggpool, &context.paths, false)
            );
        }
        DaemonState::Stopped => {
            println!("Server:   stopped");
            println!("  url:       {}", context.config.api_base_url());
            println!("  auth:      {}", auth_summary(context));
            println!(
                "  eggpool:   {}",
                crate::eggpool::status_summary(&context.config.eggpool, &context.paths, false)
            );
        }
    }
}

/// Report issued keys separately from a key set in the config file.
fn auth_summary(context: &Context) -> String {
    let issued = crate::keys::KeyStore::open(context.paths.key_store_file())
        .map(|store| store.len())
        .unwrap_or(0);
    let configured = !context.config.api_key.is_empty();

    match (issued, configured) {
        (0, false) => "open — no key configured".to_string(),
        (0, true) => "the key from the configuration file".to_string(),
        (issued, false) => format!("{issued} key(s)"),
        (issued, true) => format!("{issued} key(s), plus the one from the configuration file"),
    }
}

/// Network or token failures are best-effort and do not fail status.
fn model_count(context: &Context) -> String {
    let mut total = 0usize;
    let mut counted = false;

    for provider in ProviderId::all() {
        let path = context.paths.credential_file(provider.as_str());
        let Ok(Some(auth)) = store::load(&path) else {
            continue;
        };
        if !auth.is_fresh(timeutil::now_unix(), 0) {
            continue;
        }

        let spec = crate::provider::spec_for(provider, &context.config);
        let client = crate::upstream::UpstreamClient::new(&spec);
        let Ok(mut response) =
            client.send(Method::Get, "/v1/models", &[], None, &auth.access_token)
        else {
            continue;
        };
        if response.status != 200 {
            continue;
        }
        let Ok(bytes) = response.read_to_vec() else {
            continue;
        };

        let ids = crate::provider::catalogue_ids(spec.catalogue, &bytes);
        total += ids.len();
        counted = true;
    }

    if !counted {
        return "unavailable".to_string();
    }
    format!("{total} available")
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Command};

    /// A loopback OAuth stub that answers one refresh request.
    fn oauth_stub() -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("local OAuth stub binds");
        let address = listener.local_addr().expect("local OAuth stub address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("refresh request connects");
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = stream.read(&mut chunk).expect("refresh request reads");
                assert_ne!(read, 0, "client closed before sending request headers");
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }

            let body = br#"{"access_token":"fresh-access","refresh_token":"rotated-refresh","token_type":"Bearer","expires_in":3600}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .expect("response headers write");
            stream.write_all(body).expect("response body write");
        });

        (format!("http://{address}"), server)
    }

    #[test]
    fn an_expired_token_is_refreshed_immediately() {
        let directory = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths::in_directory(directory.path());
        let credential = paths.credential_file(ProviderId::OpenAi.as_str());
        let now = timeutil::now_unix();
        let auth = store::StoredAuth {
            access_token: "old-access".to_string(),
            refresh_token: Some("old-refresh".to_string()),
            id_token: None,
            token_type: "Bearer".to_string(),
            scope: None,
            client_id: "client".to_string(),
            issuer: "https://auth.openai.com".to_string(),
            expires_at: Some(now - 60),
            obtained_at: now - 3600,
            user_id: Some("user".to_string()),
            email: Some("a@b.c".to_string()),
            ext_agent_host_id: None,
            plan_enabled: false,
        };
        store::save(&credential, &auth).unwrap();

        let (issuer, server) = oauth_stub();
        let mut config = crate::config::Config::default();
        config.oauth.openai.issuer = issuer;
        let context = Context {
            paths,
            config,
            cli: Cli {
                command: Command::Status,
                config_path: None,
                verbose: false,
            },
        };

        let refreshed =
            refresh_expired(&context, ProviderId::OpenAi).expect("the expired token is refreshed");
        server.join().expect("OAuth stub finishes");

        let refreshed = refreshed.expect("a refreshed credential");
        assert_eq!(refreshed.access_token, "fresh-access");
        assert_eq!(refreshed.refresh_token.as_deref(), Some("rotated-refresh"));
        // The refreshed credential is on disk, so the next run sees it too.
        let stored = store::load(&credential).unwrap().unwrap();
        assert_eq!(stored.access_token, "fresh-access");
    }

    /// The sidecar lock the token manager takes for a credential.
    fn refresh_lock_path(credential: &std::path::Path) -> std::path::PathBuf {
        let mut name = credential.file_name().unwrap().to_os_string();
        name.push(".refresh.lock");
        credential.parent().unwrap().join(name)
    }

    #[test]
    fn a_busy_refresh_lock_does_not_hold_status_open() {
        let directory = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths::in_directory(directory.path());
        let credential = paths.credential_file(ProviderId::OpenAi.as_str());
        let now = timeutil::now_unix();
        let auth = store::StoredAuth {
            access_token: "old-access".to_string(),
            refresh_token: Some("old-refresh".to_string()),
            id_token: None,
            token_type: "Bearer".to_string(),
            scope: None,
            client_id: "client".to_string(),
            issuer: "http://127.0.0.1:9".to_string(),
            expires_at: Some(now - 60),
            obtained_at: now - 3600,
            user_id: Some("user".to_string()),
            email: Some("a@b.c".to_string()),
            ext_agent_host_id: None,
            plan_enabled: false,
        };
        store::save(&credential, &auth).unwrap();

        // Another process holds the refresh lock.
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let lock_path = refresh_lock_path(&credential);
        let holder = std::thread::spawn(move || {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)
                .expect("the lock file opens");
            file.lock().expect("the refresh lock is taken");
            locked_tx.send(()).expect("the holder reports the lock");
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            drop(file);
        });
        locked_rx.recv().expect("the holder took the lock");

        let mut config = crate::config::Config::default();
        config.oauth.openai.issuer = "http://127.0.0.1:9".to_string();
        let context = Context {
            paths,
            config,
            cli: Cli {
                command: Command::Status,
                config_path: None,
                verbose: false,
            },
        };

        let started = std::time::Instant::now();
        let result =
            refresh_expired_within(&context, ProviderId::OpenAi, Duration::from_millis(200));
        let elapsed = started.elapsed();

        assert!(
            matches!(result, Err(TokenError::Lock(_))),
            "the busy lock is reported"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "status waited for the lock ({elapsed:?})"
        );

        release_tx.send(()).unwrap();
        holder.join().expect("the lock holder finishes");
    }
}
