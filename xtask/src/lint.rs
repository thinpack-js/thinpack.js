use std::env;
use std::process::Command;

use anyhow::Result;

use crate::build;

pub(crate) fn run() -> Result<()> {
    cargo("rustfmt", &["fmt", "--all", "--check"])?;
    println!("rustfmt: ok");

    crate::version_sync::check(&crate::repo_root())?;
    println!("version-sync: ok");

    // The default feature set is the release template: QuickJS backend plus every built-in module.
    cargo(
        "clippy (quickjs)",
        &["clippy", "--workspace", "--all-targets"],
    )?;
    println!("clippy (quickjs): ok");

    Ok(())
}

fn cargo(step: &str, args: &[&str]) -> Result<()> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    build::run_status(
        Command::new(cargo)
            .args(args)
            .current_dir(crate::repo_root()),
        step,
    )
}
