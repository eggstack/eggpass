//! `eggpass` is a local OpenAI-compatible proxy for Grok and ChatGPT.
//! It authenticates with a provider over OAuth, then serves clients on loopback.

mod auth;
mod cli;
mod config;
mod daemon;
mod eggpool;
mod inference;
mod keys;
mod logging;
mod migrate;
mod paths;
mod provider;
mod server;
mod timeutil;
mod update;
mod upstream;
mod usage_key;

use cli::args::ParseOutcome;

fn main() {
    restore_default_sigpipe();

    let arguments: Vec<String> = std::env::args().skip(1).collect();

    match cli::args::parse(arguments) {
        Ok(ParseOutcome::Help(text)) => {
            print!("{text}");
        }
        Ok(ParseOutcome::Version(version)) => {
            println!("eggpass {version}");
        }
        Ok(ParseOutcome::Run(parsed)) => {
            std::process::exit(cli::run(parsed));
        }
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("Run `eggpass --help` for usage.");
            std::process::exit(1);
        }
    }
}

/// Restore default `SIGPIPE` behavior. Rust otherwise panics on writes to a
/// closed pipe; command-line tools such as `eggpass status | head -1` exit quietly.
#[cfg(unix)]
fn restore_default_sigpipe() {
    // SAFETY: setting a signal disposition to its default is safe at any time.
    unsafe {
        nix::libc::signal(nix::libc::SIGPIPE, nix::libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn restore_default_sigpipe() {}
