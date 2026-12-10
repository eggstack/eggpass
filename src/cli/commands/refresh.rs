//! `eggpass refresh` bypasses expiry checks for manual credential recovery.

use crate::auth::refresh::TokenError;
use crate::cli::prompt::{self, Choice};
use crate::cli::{CommandError, Context};
use crate::provider::{ProviderId, ProviderRuntime};

pub fn refresh(context: &Context, provider: Option<ProviderId>) -> Result<(), CommandError> {
    let signed_in: Vec<ProviderId> = ProviderId::all()
        .into_iter()
        .filter(|id| super::login::is_signed_in(context, *id))
        .collect();

    if provider.is_none() && signed_in.is_empty() {
        println!("Not logged in.");
        return Ok(());
    }

    let provider = match provider {
        Some(provider) => provider,
        None => {
            let choices: Vec<Choice> = signed_in
                .iter()
                .map(|id| Choice::new(id.as_str(), id.display_name()))
                .collect();
            match prompt::select("Select a provider to refresh:", &choices)
                .map_err(|err| CommandError::new(err.to_string()))?
            {
                Some(id) => match ProviderId::parse(&id) {
                    Some(provider) => provider,
                    None => return Ok(()),
                },
                None => return Ok(()),
            }
        }
    };

    let runtime = ProviderRuntime::new(provider, &context.config, &context.paths);
    runtime.tokens.refresh_now().map_err(|error| {
        let provider_name = provider.display_name();
        let login_command = format!("eggpass login --provider {}", provider.as_str());
        let message = match error {
            // Keep CLI failures free of response bodies and credential values.
            TokenError::NotLoggedIn => {
                format!("not logged in to {provider_name}; run {login_command}")
            }
            TokenError::NoRefreshToken => format!(
                "the stored {provider_name} credentials have no refresh token; run {login_command}"
            ),
            TokenError::Store(_) => {
                format!("could not read or write the stored {provider_name} credentials")
            }
            TokenError::NotSaved(error) => format!(
                "the refreshed {provider_name} credentials could not be saved ({error}); run {login_command}"
            ),
            TokenError::Lock(_) => {
                format!("could not acquire the {provider_name} credential refresh lock")
            }
            TokenError::Auth(_) => {
                format!(
                    "could not refresh the stored {provider_name} credentials; run {login_command}"
                )
            }
        };
        CommandError::new(message)
    })?;

    println!("Credentials refreshed for {}.", provider.display_name());
    Ok(())
}

/// A short reason for a credential that could not be refreshed.
pub(super) fn short_reason(error: &TokenError) -> &'static str {
    match error {
        TokenError::NotLoggedIn => "run `eggpass login`",
        TokenError::NoRefreshToken => {
            "the stored credentials carry no refresh token; run `eggpass login`"
        }
        TokenError::Store(_) => {
            "the stored credentials could not be read or written; run `eggpass login`"
        }
        TokenError::NotSaved(_) => {
            "the refreshed credentials could not be saved; run `eggpass login`"
        }
        TokenError::Lock(_) => {
            "the credential refresh lock could not be taken; run `eggpass refresh`"
        }
        TokenError::Auth(_) => "the stored credentials could not be refreshed; run `eggpass login`",
    }
}
