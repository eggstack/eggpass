use std::collections::HashMap;
use std::sync::Arc;

use crate::cli::{CommandError, Context};
use crate::daemon::{self, DaemonState, SpawnOutcome};
use crate::provider::{ProviderId, ProviderRuntime};
use crate::server::{ProviderHandle, Server, ServerContext};

pub fn run(context: &Context, foreground: bool) -> Result<(), CommandError> {
    require_key(context)?;

    match daemon::state(
        &context.paths.pid_file(),
        &context.config.host,
        context.config.port,
    ) {
        DaemonState::Running { pid, host, port } => {
            println!(
                "Already running (pid {pid}) at http://{}:{port}/v1",
                daemon::probe_host(&host)
            );
            return Ok(());
        }
        DaemonState::Stale { pid } => {
            daemon::clear(&context.paths.pid_file());
            crate::logging::info(&format!("removed a stale pid file for {pid}"));
        }
        DaemonState::Stopped => {}
    }

    check_port_allowed(context)?;

    if foreground {
        return serve(context);
    }

    start_daemon(context, false)
}

pub fn stop(context: &Context) -> Result<(), CommandError> {
    let pid_file = context.paths.pid_file();
    match daemon::state(&pid_file, &context.config.host, context.config.port) {
        DaemonState::Stopped => {
            println!("Not running.");
        }
        DaemonState::Stale { pid } => {
            daemon::clear(&pid_file);
            println!("Not running (removed a stale pid file for {pid}).");
        }
        DaemonState::Running { pid, .. } => {
            let stopped = daemon::stop(pid, daemon::STOP_TIMEOUT)
                .map_err(|err| CommandError::new(err.to_string()))?;
            daemon::clear(&pid_file);
            if stopped {
                println!("Stopped (pid {pid}).");
            } else {
                println!("Not running.");
            }
        }
    }
    Ok(())
}

pub fn restart(context: &Context) -> Result<(), CommandError> {
    // Check for a key before stopping, so a failed restart does not leave the endpoint down.
    require_key(context)?;
    stop(context)?;
    run(context, false)
}

/// The caller stops the daemon before revocation; leave it stopped if the revoked
/// key was the last one.
pub fn start_after_revoke(context: &Context) -> Result<(), CommandError> {
    if has_a_key(&context.config.api_key, &context.paths.key_store_file())? {
        run(context, false)
    } else {
        Ok(())
    }
}

/// Keep croncheck silent so a crontab does not mail the user; write events
/// to the log instead.
pub fn croncheck(context: &Context) -> Result<(), CommandError> {
    require_key(context)?;

    let pid_file = context.paths.pid_file();
    let state = daemon::state(&pid_file, &context.config.host, context.config.port);
    if state.is_running() {
        crate::logging::debug("croncheck: the daemon is already running");
        return Ok(());
    }

    if let DaemonState::Stale { pid } = state {
        daemon::clear(&pid_file);
        crate::logging::info(&format!("croncheck: removed a stale pid file for {pid}"));
    }

    start_daemon(context, true)
}

/// A loopback listener is reachable from web pages, so it is not a security boundary.
/// Require a client key even when bound locally.
fn require_key(context: &Context) -> Result<(), CommandError> {
    ensure_a_key_exists(&context.config.api_key, &context.paths.key_store_file())
}

fn ensure_a_key_exists(api_key: &str, store: &std::path::Path) -> Result<(), CommandError> {
    if has_a_key(api_key, store)? {
        Ok(())
    } else {
        Err(no_key())
    }
}

fn has_a_key(api_key: &str, store: &std::path::Path) -> Result<bool, CommandError> {
    if !api_key.is_empty() {
        return Ok(true);
    }

    match crate::keys::KeyStore::open(store) {
        Ok(keys) => Ok(!keys.is_empty()),
        Err(err) => Err(CommandError::new(format!(
            "the key store at {} could not be read ({err}); run `eggpass key add` to issue a key",
            store.display()
        ))),
    }
}

fn no_key() -> CommandError {
    CommandError::new(
        "refusing to run: no client key is configured; run `eggpass key add` first \
         (or set `api_key` in the config file)",
    )
}

fn start_daemon(context: &Context, quiet: bool) -> Result<(), CommandError> {
    check_port_allowed(context)?;

    match daemon::spawn(
        &context.paths.log_file(),
        context.paths.config_file(),
        context.cli.verbose,
    )
    .map_err(|err| CommandError::new(err.to_string()))?
    {
        SpawnOutcome::Child => {
            let result = serve(context);
            std::process::exit(match result {
                Ok(()) => 0,
                Err(err) => {
                    crate::logging::error(&err.to_string());
                    1
                }
            });
        }
        SpawnOutcome::Parent => {
            if daemon::wait_for_health(
                &context.config.host,
                context.config.port,
                daemon::START_TIMEOUT,
            ) {
                let info = daemon::read_info(&context.paths.pid_file());
                if !quiet {
                    if let Some(info) = info {
                        println!("eggpass is running (pid {}).", info.pid);
                    }
                    println!(
                        "Point your client at http://{}:{}/v1",
                        daemon::probe_host(&context.config.host),
                        context.config.port
                    );
                }
                Ok(())
            } else {
                let tail = daemon::log_tail(&context.paths.log_file(), 20);
                crate::logging::error("the daemon did not answer /health in time");
                if !quiet {
                    eprintln!(
                        "eggpass did not start within {} seconds.",
                        daemon::START_TIMEOUT.as_secs()
                    );
                    if !tail.is_empty() {
                        eprintln!("--- last log lines ---\n{tail}");
                    }
                }
                Err(CommandError::new("the daemon failed to start"))
            }
        }
    }
}

fn serve(context: &Context) -> Result<(), CommandError> {
    if context.config.eggpool.enabled && !crate::config::is_loopback_host(&context.config.host) {
        return Err(CommandError::new(
            "EggPool requires the EggPass HTTP listener to bind only to loopback",
        ));
    }

    let server = Server::bind_with_limits(
        &context.config.host,
        context.config.port,
        context.config.server,
    )
    .map_err(|err| CommandError::new(err.to_string()))?;

    let mut eggpool_runtime = if context.config.eggpool.enabled {
        Some(
            crate::eggpool::start_runtime(
                &context.config.eggpool,
                context.paths.eggpool_secret_file(),
                context.paths.eggpool_status_file(),
                context.config.host.clone(),
                context.config.port,
            )
            .map_err(CommandError::new)?,
        )
    } else {
        None
    };
    let eggpool_enrollment = eggpool_runtime
        .as_ref()
        .map(crate::eggpool::TunnelRuntime::enrollment_store);

    let mut providers: HashMap<ProviderId, ProviderHandle> = HashMap::new();
    for id in ProviderId::all() {
        if !context.config.providers.get(id).enabled {
            continue;
        }
        let runtime = ProviderRuntime::new(id, &context.config, &context.paths);
        let upstream =
            crate::upstream::UpstreamClient::with_timeouts(&runtime.spec, context.config.timeouts);
        let catalogue_upstream = crate::upstream::UpstreamClient::with_timeouts(
            &runtime.spec,
            crate::server::models::CATALOGUE_TIMEOUTS,
        );
        providers.insert(
            id,
            ProviderHandle {
                spec: runtime.spec,
                upstream,
                catalogue_upstream,
                tokens: std::sync::Arc::new(runtime.tokens),
            },
        );
    }

    let default_provider = context
        .config
        .routing
        .default_provider
        .unwrap_or(ProviderId::Xai);

    // The server reloads issued keys when the store changes, so add and revoke
    // take effect without a restart.
    let keys = Arc::new(
        crate::keys::KeyStore::open(context.paths.key_store_file())
            .map_err(|err| CommandError::new(err.to_string()))?,
    );

    let usage_provider_ids: Vec<ProviderId> = ProviderId::all()
        .into_iter()
        .filter(|provider| providers.contains_key(provider))
        .collect();
    let usage_tokens: HashMap<ProviderId, std::sync::Arc<crate::auth::refresh::TokenManager>> =
        providers
            .iter()
            .map(|(provider, handle)| (*provider, std::sync::Arc::clone(&handle.tokens)))
            .collect();
    let usage_xai_upstream = context.config.providers.xai.upstream;
    let usage_timeouts = crate::provider::usage::report::bounded_timeouts(context.config.timeouts);
    let usage_cache = std::sync::Arc::new(crate::server::usage::UsageCache::new(
        usage_provider_ids,
        move |provider| {
            let tokens = usage_tokens
                .get(&provider)
                .expect("the usage provider is enabled in the daemon");
            let codex = (provider == ProviderId::OpenAi)
                .then(crate::provider::usage::codex_app_server::collect_detailed);
            crate::provider::usage::report::collect_entry(
                provider,
                usage_xai_upstream,
                tokens,
                usage_timeouts,
                codex,
                crate::provider::usage::xai::BILLING_BASE_URL,
            )
        },
    ));

    let usage_key =
        crate::usage_key::UsageKey::create(context.paths.usage_key_file()).map_err(|err| {
            CommandError::new(format!(
                "could not create the private daemon usage credential: {err}"
            ))
        })?;

    let server_context = Arc::new(ServerContext {
        host: context.config.host.clone(),
        port: context.config.port,
        api_key: context.config.api_key.clone(),
        usage_key: usage_key.token().to_string(),
        eggpool_enrollment,
        keys,
        providers,
        default_provider,
        routing: context.config.routing.clone(),
        upstream_in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        max_upstream_requests: crate::server::DEFAULT_MAX_UPSTREAM_REQUESTS,
        // Keep each provider's last inference status in memory for `eggpass usage`.
        inferences: Arc::new(crate::inference::InferenceState::new()),
        usage_cache,
        catalogue_cache: crate::server::models::CatalogueCache::new(),
    });

    daemon::write_info(
        &context.paths.pid_file(),
        std::process::id() as i32,
        &context.config.host,
        context.config.port,
    )
    .map_err(|err| CommandError::new(err.to_string()))?;

    crate::logging::info(&format!(
        "listening on http://{} ({} provider(s) configured)",
        server.address(),
        server_context.providers.len()
    ));

    server.clone().serve(server_context);

    if let Some(runtime) = &mut eggpool_runtime {
        runtime.shutdown();
    }
    daemon::clear(&context.paths.pid_file());
    crate::logging::info("shut down");
    Ok(())
}

fn check_port_allowed(context: &Context) -> Result<(), CommandError> {
    if context.config.port < 1024 && !context.config.allow_privileged_port {
        return Err(CommandError::new(format!(
            "port {} is privileged; set `allow_privileged_port = true` in the config file to use it",
            context.config.port
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_api_key_needs_no_store() {
        let path = std::path::Path::new("/nonexistent/keys.json");
        assert!(ensure_a_key_exists("secret", path).is_ok());
    }

    #[test]
    fn an_empty_store_is_refused_with_a_pointer_to_the_command() {
        let directory = tempfile::tempdir().expect("temp dir");
        let err = ensure_a_key_exists("", &directory.path().join("keys.json"))
            .expect_err("a server with no key is refused");
        let message = err.message.unwrap_or_default();
        assert!(message.contains("eggpass key add"), "{message}");
        assert!(message.contains("refusing to run"), "{message}");
    }

    #[test]
    fn an_issued_key_is_enough() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("keys.json");
        let store = crate::keys::KeyStore::open(&path).expect("key store");
        store.add(None).expect("key");

        assert!(ensure_a_key_exists("", &path).is_ok());
    }

    #[test]
    fn revoking_the_only_key_leaves_the_daemon_stopped() {
        let directory = tempfile::tempdir().expect("temp dir");
        let context = Context {
            paths: crate::paths::Paths::in_directory(directory.path()),
            config: crate::config::Config::default(),
            cli: crate::cli::args::Cli {
                command: crate::cli::args::Command::Eggpool {
                    action: crate::cli::args::EggpoolAction::Revoke,
                },
                config_path: None,
                verbose: false,
            },
        };

        assert!(start_after_revoke(&context).is_ok());
    }

    #[test]
    fn a_broken_store_is_reported() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("keys.json");
        std::fs::write(&path, "{not json").expect("write");

        let err = ensure_a_key_exists("", &path).expect_err("a broken store is refused");
        let message = err.message.unwrap_or_default();
        assert!(message.contains("could not be read"), "{message}");
    }
}
