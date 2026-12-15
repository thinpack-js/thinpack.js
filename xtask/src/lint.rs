use std::env;
use std::process::{Command, ExitCode};

const USAGE: &str = "Usage: cargo xtask lint";

pub(crate) fn run(args: &[String]) -> ExitCode {
    if !args.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }

    match check_all() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn check_all() -> Result<(), String> {
    cargo("rustfmt", &["fmt", "--all", "--check"])?;
    println!("rustfmt: ok");

    // The default feature set is the release template: QuickJS backend plus every built-in module.
    cargo(
        "clippy (quickjs)",
        &["clippy", "--workspace", "--all-targets"],
    )?;
    println!("clippy (quickjs): ok");

    Ok(())
}

fn cargo(step: &str, args: &[&str]) -> Result<(), String> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let status = Command::new(cargo)
        .args(args)
        .current_dir(crate::repo_root())
        .status()
        .map_err(|error| format!("{step}: cannot run cargo: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{step}: failed ({status})"))
    }
}
