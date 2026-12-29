mod bundle;
mod cache;
mod capabilities;
mod commands;
mod config;
mod link_kit;
mod options;
mod root;
mod secure_cache;
mod templates;
mod trace;

use std::fmt;
use std::io::{self, Write as _};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU8, Ordering};

use anyhow::Result;
use clap::Parser as _;
use clap::error::ErrorKind;
use serde::Serialize;
#[cfg(test)]
use {flate2 as _, object as _, sha2 as _, tar as _};

use crate::options::{Cli, Command};

const VERBOSITY_NORMAL: u8 = 0;
const VERBOSITY_QUIET: u8 = 1;
const VERBOSITY_VERBOSE: u8 = 2;

static VERBOSITY: AtomicU8 = AtomicU8::new(VERBOSITY_NORMAL);

pub(crate) fn set_verbosity(quiet: bool, verbose: bool) {
    let mode = if quiet {
        VERBOSITY_QUIET
    } else if verbose {
        VERBOSITY_VERBOSE
    } else {
        VERBOSITY_NORMAL
    };
    VERBOSITY.store(mode, Ordering::Relaxed);
}

pub(crate) fn is_quiet() -> bool {
    VERBOSITY.load(Ordering::Relaxed) == VERBOSITY_QUIET
}

pub(crate) fn is_verbose() -> bool {
    VERBOSITY.load(Ordering::Relaxed) == VERBOSITY_VERBOSE
}

/// Writes a pretty-printed JSON document followed by a newline to stdout.
pub(crate) fn write_json(value: &impl Serialize) -> Result<()> {
    let mut rendered = serde_json::to_string_pretty(value)?;
    rendered.push('\n');
    write_stdout(&rendered)
}

/// Writes text to stdout without panicking on `BrokenPipe` or `ENOSPC`.
///
/// `BrokenPipe` is treated as a clean early exit (e.g. `thinpack capabilities | head -n 1`);
/// other I/O errors (such as `ENOSPC` on `/dev/full`) are returned as errors so the CLI
/// exits cleanly with a non-zero status instead of aborting.
pub(crate) fn write_stdout(text: &str) -> Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn write_stdout_line(value: impl fmt::Display) -> Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match writeln!(out, "{value}").and_then(|()| out.flush()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn write_stderr(text: &str) {
    let stderr = io::stderr();
    let mut err = stderr.lock();
    let _ = err.write_all(text.as_bytes());
    let _ = err.flush();
}

pub(crate) fn write_stderr_line(value: impl fmt::Display) {
    let stderr = io::stderr();
    let mut err = stderr.lock();
    let _ = writeln!(err, "{value}");
    let _ = err.flush();
}

fn main() -> ExitCode {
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
        Command::Pack(args) => {
            let options = args.into_options();
            set_verbosity(options.quiet, options.verbose);
            commands::pack_command(options).map(|()| ExitCode::SUCCESS)
        }
        Command::Run(args) => commands::run_command(args.into_options())
            .map(|code| ExitCode::from(u8::try_from(code).unwrap_or(1))),
        Command::Trace(args) => commands::trace_command(args.into_options())
            .map(|code| ExitCode::from(u8::try_from(code).unwrap_or(1))),
        Command::WarmCache(args) => {
            set_verbosity(args.quiet, args.verbose);
            commands::warm_cache_command(&args.packed)
                .map(|code| ExitCode::from(u8::try_from(code).unwrap_or(1)))
        }
        Command::Cache(args) => cache::cache_command(args).map(|()| ExitCode::SUCCESS),
        Command::Target(args) => commands::target_command(args).map(|()| ExitCode::SUCCESS),
        Command::Templates(args) => {
            commands::templates_command(args.json).map(|()| ExitCode::SUCCESS)
        }
        Command::Capabilities(args) => {
            commands::capabilities_command(args.json).map(|()| ExitCode::SUCCESS)
        }
    };

    match result {
        Ok(code) => code,
        Err(error) => {
            write_stderr_line(format_args!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}
