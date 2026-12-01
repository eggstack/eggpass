use crate::cli::commands::address::{self, Address};
use crate::cli::{CommandError, Context};

pub fn host(context: &Context, requested: Option<String>) -> Result<(), CommandError> {
    let Some(requested) = requested else {
        return show(context);
    };

    // A name that is not an address is refused rather than resolved: a bind
    // address has to name a local interface.
    let normalized = crate::config::normalize_host(&requested).map_err(CommandError::new)?;

    // Binding off loopback exposes the proxy and the user's paid subscription
    // to the network, so require a key to avoid an open proxy.
    if !crate::config::is_loopback_host(&normalized) && !has_key(context) {
        return Err(CommandError::new(format!(
            "refusing to bind {normalized}: issue a key with `eggpass key add` first, so that the proxy is not open to the network"
        )));
    }

    let result = address::apply(context, Address::Host(normalized.clone()));

    if result.is_ok() && !crate::config::is_loopback_host(&normalized) {
        println!("warning: the proxy is now reachable from the network");
    }

    result
}

fn show(context: &Context) -> Result<(), CommandError> {
    let live = address::live_address(context);

    println!("{}", context.config.host);
    println!("{}", crate::config::Config::api_base_url(&context.config));

    if live.running && live.host != context.config.host {
        println!("(the running server is still bound to {})", live.host);
    }
    Ok(())
}

fn has_key(context: &Context) -> bool {
    if !context.config.api_key.is_empty() {
        return true;
    }

    match crate::keys::KeyStore::open(context.paths.key_store_file()) {
        Ok(store) => !store.is_empty(),
        Err(_) => false,
    }
}
