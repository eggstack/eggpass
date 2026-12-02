pub mod args;
pub mod commands;
pub mod prompt;

use crate::config::Config;
use crate::paths::Paths;

pub use args::{Cli, Command};

#[derive(Debug)]
pub struct Context {
    pub paths: Paths,
    pub config: Config,
    pub cli: Cli,
}

#[derive(Debug)]
pub struct CommandError {
    pub message: Option<String>,
    pub code: i32,
}

impl CommandError {
    pub fn new(message: impl Into<String>) -> CommandError {
        CommandError {
            message: Some(message.into()),
            code: 1,
        }
    }

    pub fn silent(code: i32) -> CommandError {
        CommandError {
            message: None,
            code,
        }
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.message {
            Some(message) => write!(f, "{message}"),
            None => Ok(()),
        }
    }
}

pub fn run(cli: Cli) -> i32 {
    // `croncheck` runs from a crontab, so it must stay off standard output and
    // standard error.
    let quiet = matches!(cli.command, Command::Croncheck);

    let paths = match Paths::resolve(cli.config_path.as_deref()) {
        Ok(paths) => paths,
        Err(err) => {
            eprintln!("error: {err}");
            return 1;
        }
    };

    // Copy the old config directory before reading config; leave the original in place.
    match crate::migrate::migrate(&paths) {
        Ok(migration) => {
            if migration.did_migrate() && !quiet {
                let crate::migrate::Migration::Migrated { from, moved } = &migration else {
                    unreachable!("did_migrate is only true for Migrated")
                };
                println!(
                    "Moved the configuration from {} into {}.",
                    from.display(),
                    paths.dir().display()
                );
                for name in moved {
                    println!("  {name}");
                }
                println!("The old directory was left in place; nothing was deleted.");
            }
        }
        Err(err) => {
            eprintln!("error: could not migrate the configuration directory: {err}");
            return 1;
        }
    }

    // Write defaults on first run, but leave an existing config untouched.
    match crate::config::ensure_config_file(paths.config_file()) {
        Ok(true) => {
            if !quiet {
                println!(
                    "Wrote a default configuration to {}.",
                    paths.config_file().display()
                );
            }
        }
        Ok(false) => {}
        Err(err) => {
            eprintln!("error: could not write the configuration file: {err}");
            return 1;
        }
    }

    let config = match Config::load(paths.config_file()) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("error: {err}");
            return 1;
        }
    };

    // The log file is best-effort: a read-only home directory must not stop
    // the user from running a command.
    crate::logging::init(
        Some(&paths.log_file()),
        config.log_level,
        cli.verbose,
        !quiet,
    );

    if let Err(err) = paths.ensure_dir() {
        eprintln!("error: {err}");
        return 1;
    }

    let context = Context { paths, config, cli };

    match dispatch(&context) {
        Ok(()) => 0,
        Err(err) => {
            if let Some(message) = &err.message {
                crate::logging::warn(message);
                eprintln!("error: {message}");
            }
            err.code
        }
    }
}

fn dispatch(context: &Context) -> Result<(), CommandError> {
    match &context.cli.command {
        Command::Login {
            device,
            oauth,
            provider,
        } => commands::login::login(context, *device, *oauth, *provider),
        Command::Logout { provider } => commands::login::logout(context, *provider),
        Command::Refresh { provider } => commands::refresh::refresh(context, *provider),
        Command::Status => commands::status::status(context),
        Command::Models { provider, json } => commands::models::models(context, *provider, *json),
        Command::Usage { provider, json } => commands::usage::usage(context, *provider, *json),
        Command::Probe { action } => commands::probe::probe(context, action),
        Command::Run { foreground } => commands::run::run(context, *foreground),
        Command::Stop => commands::run::stop(context),
        Command::Restart => commands::run::restart(context),
        Command::Port { port } => commands::port::port(context, *port),
        Command::Host { host } => commands::host::host(context, host.clone()),
        Command::Edit => commands::edit::edit(context),
        Command::Croncheck => commands::run::croncheck(context),
        Command::Update { version, check } => {
            commands::update::update(context, version.clone(), *check)
        }
        Command::Key { action } => commands::key::key(context, action.clone()),
        Command::Eggpool { action } => commands::eggpool::eggpool(context, action.clone()),
    }
}
