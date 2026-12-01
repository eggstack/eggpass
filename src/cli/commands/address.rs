//! Shared path for `eggpass port` and `eggpass host` changes.
//!
//! Validate and check bindability before stopping the daemon. Compare with its
//! live address to avoid needless restarts; restore the old config and daemon
//! if startup fails.

use std::net::TcpListener;

use crate::cli::{CommandError, Context};
use crate::config::Config;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    Port(u16),
    Host(String),
}

#[derive(Debug, Clone)]
pub struct Live {
    pub running: bool,
    pub host: String,
    pub port: u16,
}

pub fn live_address(context: &Context) -> Live {
    match crate::daemon::state(
        &context.paths.pid_file(),
        &context.config.host,
        context.config.port,
    ) {
        crate::daemon::DaemonState::Running { host, port, .. } => Live {
            running: true,
            host,
            port,
        },
        _ => Live {
            running: false,
            host: context.config.host.clone(),
            port: context.config.port,
        },
    }
}

pub fn apply(context: &Context, address: Address) -> Result<(), CommandError> {
    let live = live_address(context);

    let (live_host, live_port) = (live.host.clone(), live.port);

    let (new_host, new_port) = match &address {
        Address::Port(port) => (live_host.clone(), *port),
        Address::Host(host) => (host.clone(), live_port),
    };

    let changes_serving = match &address {
        Address::Port(port) => *port != live_port,
        Address::Host(host) => host != &live_host,
    };

    // Keep config in sync even when the daemon is stopped, so later starts
    // use the requested address.
    let config_differs = match &address {
        Address::Port(port) => *port != context.config.port,
        Address::Host(host) => host != &context.config.host,
    };

    if !changes_serving {
        if config_differs {
            write_config(context, &address)?;
            println!("already serving {}", describe(&address));
            println!("The configuration file was updated to match.");
        } else {
            println!("already serving {}", describe(&address));
        }
        return Ok(());
    }

    // Check bindability before stopping, so a taken port leaves the daemon running.
    if let Some(reason) = unusable(&new_host, new_port) {
        match &address {
            Address::Port(port) => {
                println!("port {port} is taken");
            }
            Address::Host(host) => {
                println!("host {host} is not bindable");
            }
        }
        println!("Nothing was changed. {reason}");
        return Err(CommandError::silent(1));
    }

    if !live.running {
        write_config(context, &address)?;
        println!(
            "{} set to {} — it takes effect at the next start.",
            label(&address),
            describe(&address)
        );
        return Ok(());
    }

    let previous_config = std::fs::read_to_string(context.paths.config_file()).ok();

    println!(
        "restarting on {}…",
        match &address {
            Address::Port(port) => format!("port {port}"),
            Address::Host(host) => host.to_string(),
        }
    );

    crate::cli::commands::run::stop(context)?;

    if let Err(err) = write_config(context, &address) {
        if let Err(restore_err) = restore(context, previous_config) {
            eprintln!("error: could not restore the config file: {restore_err}");
        }
        return Err(err);
    }

    match start(context) {
        Ok(()) => {
            println!("running on {}", base_url(&new_host, new_port));
            Ok(())
        }
        Err(err) => {
            // If the change fails, restore the old config and restart the daemon on its
            // previous address.
            let restored = restore(context, previous_config);
            match restored {
                Ok(()) => {
                    println!("The change failed and was rolled back.");
                    Err(err)
                }
                Err(restore_err) => {
                    eprintln!("error: {restore_err}");
                    Err(err)
                }
            }
        }
    }
}

fn write_config(context: &Context, address: &Address) -> Result<(), CommandError> {
    let result = match address {
        Address::Port(port) => crate::config::set_port(context.paths.config_file(), *port),
        Address::Host(host) => crate::config::set_host(context.paths.config_file(), host),
    };
    result.map_err(|err| CommandError::new(format!("could not update the config file: {err}")))
}

fn restore(context: &Context, previous: Option<String>) -> Result<(), CommandError> {
    if let Some(text) = previous {
        std::fs::write(context.paths.config_file(), text).map_err(|err| {
            CommandError::new(format!("could not restore the config file: {err}"))
        })?;
    }

    if let Ok(config) = Config::load(context.paths.config_file()) {
        let restored = Context {
            paths: context.paths.clone(),
            config,
            cli: context.cli.clone(),
        };
        crate::cli::commands::run::run(&restored, false)?;
    }
    Ok(())
}

fn start(context: &Context) -> Result<(), CommandError> {
    let config = Config::load(context.paths.config_file())
        .map_err(|err| CommandError::new(format!("could not read the config file: {err}")))?;
    let refreshed = Context {
        paths: context.paths.clone(),
        config,
        cli: context.cli.clone(),
    };
    crate::cli::commands::run::run(&refreshed, false)
}

fn unusable(host: &str, port: u16) -> Option<String> {
    match TcpListener::bind((host, port)) {
        Ok(listener) => {
            // The probe socket closes before the server binds, leaving a small race;
            // holding it open would be required to eliminate it.
            drop(listener);
            None
        }
        Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
            Some("Something else is already listening there.".to_string())
        }
        Err(err) => Some(format!("It cannot be bound: {err}")),
    }
}

fn label(address: &Address) -> &'static str {
    match address {
        Address::Port(_) => "port",
        Address::Host(_) => "host",
    }
}

fn describe(address: &Address) -> String {
    match address {
        Address::Port(port) => format!("port {port}"),
        Address::Host(host) => format!("host {host}"),
    }
}

fn base_url(host: &str, port: u16) -> String {
    format!("http://{}:{port}", crate::daemon::probe_host(host))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_label_and_the_description_match_the_setting() {
        assert_eq!(label(&Address::Port(9000)), "port");
        assert_eq!(label(&Address::Host("0.0.0.0".into())), "host");
        assert_eq!(describe(&Address::Port(9000)), "port 9000");
        assert_eq!(describe(&Address::Host("0.0.0.0".into())), "host 0.0.0.0");
    }

    #[test]
    fn a_wildcard_bind_probes_the_loopback_interface() {
        assert_eq!(crate::daemon::probe_host("0.0.0.0"), "127.0.0.1");
        assert_eq!(crate::daemon::probe_host("::"), "127.0.0.1");
        assert_eq!(crate::daemon::probe_host("127.0.0.1"), "127.0.0.1");
        assert_eq!(crate::daemon::probe_host("192.168.1.5"), "192.168.1.5");
    }

    #[test]
    fn a_taken_port_is_detected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(unusable("127.0.0.1", port).is_some());
    }

    #[test]
    fn a_free_port_is_usable() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert!(unusable("127.0.0.1", port).is_none());
    }
}
