//! `eggpass probe` measures provider endpoints outside the proxy.
//!
//! The proxy rejects undeclared paths before contacting an upstream, so probing
//! through it would measure the proxy's own 404.

use std::path::Path;

use crate::cli::args::ProbeAction;
use crate::cli::{CommandError, Context};
use crate::daemon::{self, DaemonState};
use crate::provider::{ProviderId, ProviderRuntime, media_probe};
use crate::upstream::UpstreamClient;

pub fn probe(context: &Context, action: &ProbeAction) -> Result<(), CommandError> {
    match action {
        ProbeAction::Media {
            provider,
            model,
            path,
            body,
            json,
        } => media(
            context,
            *provider,
            model,
            path.as_deref(),
            body.as_deref(),
            *json,
        ),
    }
}

fn media(
    context: &Context,
    provider: ProviderId,
    model: &str,
    path: Option<&str>,
    body: Option<&Path>,
    json: bool,
) -> Result<(), CommandError> {
    if !context.config.providers.get(provider).enabled {
        return Err(CommandError::new(format!(
            "provider {} is disabled in configuration",
            provider.as_str()
        )));
    }

    let candidate = media_probe::candidate(provider);
    if let Some(path) = path
        && !media_probe::matches_path(candidate, path)
    {
        return Err(CommandError::new(format!(
            "`{path}` is not the {} media candidate; the candidate path is `{}`",
            provider.display_name(),
            candidate.path
        )));
    }

    let supplied = match body {
        Some(path) => Some(std::fs::read(path).map_err(|err| {
            CommandError::new(format!(
                "could not read the request body from {} ({err})",
                path.display()
            ))
        })?),
        None => None,
    };

    // Two processes must not refresh the same token concurrently; warn when the
    // daemon shares these credentials.
    if matches!(
        daemon::state(
            &context.paths.pid_file(),
            &context.config.host,
            context.config.port
        ),
        DaemonState::Running { .. }
    ) {
        eprintln!(
            "warning: the eggpass daemon is running and shares these credentials; \
             stop it with `eggpass stop` so two processes never refresh one token"
        );
    }

    let runtime = ProviderRuntime::new(provider, &context.config, &context.paths);
    let client = UpstreamClient::with_timeouts(&runtime.spec, context.config.timeouts);

    let report = media_probe::probe(
        &client,
        &runtime.tokens,
        candidate,
        model,
        auth_mode(context, provider).as_deref(),
        supplied.as_deref(),
    )
    .map_err(|err| CommandError::new(err.to_string()))?;

    if json {
        let text = serde_json::to_string_pretty(&report)
            .unwrap_or_else(|err| format!("{{\"error\":\"{err}\"}}"));
        println!("{text}");
    } else {
        print!("{}", media_probe::render(&report));
    }

    Ok(())
}

/// x.ai has separate origins; OpenAI's origin comes from its OAuth resource, so
/// the report records the origin that answered for OpenAI.
fn auth_mode(context: &Context, provider: ProviderId) -> Option<String> {
    match provider {
        ProviderId::Xai => Some(
            match context.config.providers.xai.upstream {
                crate::config::Upstream::Api => "api",
                crate::config::Upstream::Build => "build",
            }
            .to_string(),
        ),
        ProviderId::OpenAi => None,
    }
}
