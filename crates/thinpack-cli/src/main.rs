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

use std::process::ExitCode;

use clap::Parser as _;
use clap::error::ErrorKind;
#[cfg(test)]
use {flate2 as _, object as _, sha2 as _, tar as _};

use crate::options::{Cli, Command};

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
            commands::pack_command(args.into_options()).map(|()| ExitCode::SUCCESS)
        }
        Command::Run(args) => commands::run_command(args.into_options())
            .map(|code| ExitCode::from(u8::try_from(code).unwrap_or(1))),
        Command::Trace(args) => commands::trace_command(args.into_options())
            .map(|code| ExitCode::from(u8::try_from(code).unwrap_or(1))),
        Command::WarmCache(args) => commands::warm_cache_command(&args.packed)
            .map(|code| ExitCode::from(u8::try_from(code).unwrap_or(1))),
        Command::Cache(args) => cache::cache_command(args).map(|()| ExitCode::SUCCESS),
        Command::Target(args) => commands::target_command(args).map(|()| ExitCode::SUCCESS),
        Command::Templates => commands::templates_command().map(|()| ExitCode::SUCCESS),
        Command::Capabilities => {
            for module in thinpack_caps::MODULES {
                println!("{}", module.name);
            }
            Ok(ExitCode::SUCCESS)
        }
    };

    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
