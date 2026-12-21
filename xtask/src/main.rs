mod apps;
mod build;
mod capabilities;
mod dist;
mod kit;
mod lint;
mod measure;
mod size;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context as _, Result, anyhow};
use clap::error::ErrorKind;
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "cargo xtask", about = "Development tooling for thinpack.js")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Regenerate capability tables, registry entries, and runtime features from capabilities.toml.
    Gen(capabilities::Args),
    /// Run rustfmt and workspace clippy checks.
    Lint,
    /// Print raw and gzip transfer sizes for one or more executables.
    Size(size::Args),
    /// Build, verify, and archive a release distribution.
    Dist(dist::Args),
    /// Pack benchmark apps and compare artifact sizes against the committed baseline.
    Apps(Box<apps::Args>),
    /// Emit a link-kit capability selection object file.
    #[command(hide = true)]
    LinkSelection {
        target: String,
        output: PathBuf,
        modules: Vec<String>,
    },
    /// Inspect Mach-O dylib imports as JSON.
    #[command(hide = true)]
    MachoImports { path: PathBuf },
    /// Inspect PE DLL imports as JSON.
    #[command(hide = true)]
    PeImports { path: PathBuf },
    /// Print Node-API symbols exported by a linked runtime or executable.
    #[command(hide = true)]
    NapiExports { path: PathBuf },
}

/// The workspace root: the parent directory of the `xtask` package.
///
/// # Panics
///
/// Panics when `xtask` is not nested in a workspace directory.
#[must_use]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask is a workspace member")
        .to_path_buf()
}

fn main() -> ExitCode {
    if let Some(exit) = kit::capture() {
        return exit;
    }

    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let code = if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            };
            let _ = error.print();
            return code;
        }
    };

    let result = match cli.command {
        Command::Gen(args) => capabilities::run(&args),
        Command::Lint => lint::run(),
        Command::Size(args) => size::run(&args),
        Command::Dist(args) => dist::run(&args),
        Command::Apps(args) => apps::run(*args),
        Command::LinkSelection {
            target,
            output,
            modules,
        } => write_selection(&target, &output, &modules),
        Command::MachoImports { path } => kit::macho_imports(&path),
        Command::PeImports { path } => kit::pe_imports(&path),
        Command::NapiExports { path } => kit::napi_exports_command(&path),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn write_selection(triple: &str, output: &Path, names: &[String]) -> Result<()> {
    let target =
        thinpack_link::Target::parse(triple).ok_or_else(|| anyhow!("unknown link kit target"))?;
    let modules = if names.is_empty() {
        thinpack_caps::MODULES.iter().collect()
    } else {
        thinpack_caps::closure(names).map_err(anyhow::Error::msg)?
    };
    fs::write(output, thinpack_link::selection(target, &modules)?)
        .with_context(|| output.display().to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("xtask").chain(args.iter().copied()))
    }

    #[test]
    fn parses_public_and_hidden_subcommands() {
        assert!(matches!(
            parse(&["gen", "--check"]).unwrap().command,
            Command::Gen(capabilities::Args { check: true })
        ));
        assert!(matches!(parse(&["lint"]).unwrap().command, Command::Lint));
        assert!(matches!(
            parse(&["size", "a", "b"]).unwrap().command,
            Command::Size(_)
        ));
        assert!(matches!(
            parse(&["link-selection", "x86_64-unknown-linux-gnu", "sel.o", "fs"])
                .unwrap()
                .command,
            Command::LinkSelection { .. }
        ));
        assert!(matches!(
            parse(&["macho-imports", "app"]).unwrap().command,
            Command::MachoImports { .. }
        ));
        assert!(matches!(
            parse(&["pe-imports", "app.exe"]).unwrap().command,
            Command::PeImports { .. }
        ));
        assert!(matches!(
            parse(&["napi-exports", "app"]).unwrap().command,
            Command::NapiExports { .. }
        ));
    }

    #[test]
    fn rejects_invalid_invocations_and_allows_help() {
        assert_eq!(
            parse(&["--help"]).unwrap_err().kind(),
            ErrorKind::DisplayHelp
        );
        assert_eq!(
            parse(&["lint", "extra"]).unwrap_err().kind(),
            ErrorKind::UnknownArgument
        );
        assert_eq!(
            parse(&["size"]).unwrap_err().kind(),
            ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            parse(&[]).unwrap_err().kind(),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }
}
