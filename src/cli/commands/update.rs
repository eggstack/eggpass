//! `eggpass update` uses Eggup for self-managed installs and delegates only
//! verifiably Cargo-managed installs to Cargo.
//!
//! SHA-256 verifies integrity, not publisher authenticity.
//! A running daemon is not restarted, to avoid cutting live streams.

use crate::cli::{CommandError, Context};

pub fn update(context: &Context, version: Option<String>, check: bool) -> Result<(), CommandError> {
    let plan = crate::update::update(&context.config.update, version.as_deref(), check)
        .map_err(|err| CommandError::new(err.to_string()))?;

    if check {
        println!(
            "eggpass {} is installed; {} is published.",
            plan.from_version, plan.to_version
        );
        println!("  target: {}", plan.target);
        println!("  asset:  {}", plan.asset);
        println!("  owner:  {}", plan.provenance.code());
        return Ok(());
    }

    println!(
        "Updated eggpass {} to {}.",
        plan.from_version, plan.to_version
    );
    println!("  target: {}", plan.target);
    println!("  asset:  {}", plan.asset);
    match &plan.provenance {
        crate::update::Provenance::CargoManaged { .. } => {
            println!("  method: Cargo-managed install")
        }
        crate::update::Provenance::SelfManaged { .. } => {
            println!("  method: verified Eggup transaction")
        }
        crate::update::Provenance::Unprovable { .. } => {}
    }

    let running = crate::daemon::state(
        &context.paths.pid_file(),
        &context.config.host,
        context.config.port,
    );
    if matches!(running, crate::daemon::DaemonState::Running { .. }) {
        println!("The running server still has the old binary until it is restarted.");
        println!("Run `eggpass restart` when you are ready.");
    }

    Ok(())
}
