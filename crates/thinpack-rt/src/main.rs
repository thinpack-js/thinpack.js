#![cfg_attr(
    test,
    allow(
        unused_crate_dependencies,
        reason = "the dev-dependencies belong to the node integration test target"
    )
)]

use std::env;
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use thinpack_core::{Assets, BACKEND};
use thinpack_loader::{Main, ModuleFs};
use thinpack_pack::Pack;

mod bootstrap;

mod cache;

mod dotenv;

mod error_format;

mod esm_detect;

mod intl;

mod navigator;

mod registry;

mod runtime;

mod self_exec;

const USAGE: &str = "\
Usage: thinpack-rt <script.js>
       thinpack-rt -e <javascript>
       thinpack-rt --capabilities
       thinpack-rt --template-info
       thinpack-rt --warm-cache <packed-executable>";

enum Command {
    Run(Main),
    WarmCache(PathBuf),
    Capabilities,
    TemplateInfo,
    Help,
    Version,
}

const WAMR_LIBRARY_ENV: &str = "THINPACK_INTERNAL_WAMR_LIB";
const CONDITIONS_ENV: &str = "THINPACK_INTERNAL_CONDITIONS";

fn main() -> ExitCode {
    if let Some(path) = env::var_os(WAMR_LIBRARY_ENV).map(PathBuf::from) {
        // SAFETY: startup is single-threaded and no user code has run yet.
        unsafe {
            env::remove_var(WAMR_LIBRARY_ENV);
        }
        thinpack_core::install_wasm_library_path(path);
    }
    if let Some(raw) = env::var_os(CONDITIONS_ENV) {
        // SAFETY: startup is single-threaded and no user code has run yet.
        unsafe {
            env::remove_var(CONDITIONS_ENV);
        }
        let conditions = raw
            .to_string_lossy()
            .split(',')
            .filter(|condition| !condition.is_empty())
            .map(str::to_owned)
            .collect();
        thinpack_loader::install_host_conditions(conditions);
    }
    let packed = match packed_payload() {
        Ok(packed) => packed.map(Arc::new),
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    // A packed executable always runs its app: no argument is reserved for the
    // runtime's own commands. Warming is a separate invocation of the template.
    if let Some(pack) = packed {
        return runtime::run_packed(&pack);
    }
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    if args.is_empty() {
        eprintln!("missing script\n{USAGE}");
        return ExitCode::from(2);
    }

    let command = match parse(args.into_iter()) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    match command {
        Command::Run(main) => {
            // Host paths from argv become absolute; packed entries are virtual
            // `/app/...` paths and must keep their root on Windows too.
            let main = match main {
                Main::File(path) => match std::path::absolute(path) {
                    Ok(path) => Main::File(path),
                    Err(error) => {
                        eprintln!("{error}");
                        return ExitCode::FAILURE;
                    }
                },
                Main::Eval(source) => Main::Eval(source),
                Main::WorkerEval(source) => Main::WorkerEval(source),
            };
            match runtime::run(main, ModuleFs::Host, Assets::host(), None) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::WarmCache(packed) => match runtime::warm_from_executable(&packed) {
            Ok(compiled) => {
                println!("warmed {compiled} modules");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        },
        Command::Capabilities => {
            print_capabilities();
            ExitCode::SUCCESS
        }
        Command::TemplateInfo => {
            print_template_info();
            ExitCode::SUCCESS
        }
        Command::Help => {
            let _ = writeln!(std::io::stdout(), "{USAGE}");
            ExitCode::SUCCESS
        }
        Command::Version => {
            let _ = writeln!(
                std::io::stdout(),
                "thinpack-rt {} ({})",
                env!("CARGO_PKG_VERSION"),
                BACKEND.engine()
            );
            ExitCode::SUCCESS
        }
    }
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let Some(first) = args.next() else {
        return Err("missing script".to_owned());
    };

    match first.to_str() {
        Some("-h" | "--help") => Ok(Command::Help),
        Some("-v" | "--version") => Ok(Command::Version),
        Some("--capabilities") => Ok(Command::Capabilities),
        Some("--warm-cache") => {
            let path = args
                .next()
                .ok_or_else(|| "missing argument for --warm-cache".to_owned())?;
            if args.next().is_some() {
                return Err("unexpected argument after --warm-cache <packed-executable>".to_owned());
            }
            Ok(Command::WarmCache(PathBuf::from(path)))
        }
        Some("--template-info") => Ok(Command::TemplateInfo),
        Some("-e" | "--eval") => {
            let code = args
                .next()
                .ok_or_else(|| "missing argument for --eval".to_owned())?;
            Ok(Command::Run(Main::Eval(
                code.to_string_lossy().into_owned(),
            )))
        }
        _ => Ok(Command::Run(Main::File(PathBuf::from(first)))),
    }
}

fn packed_payload() -> Result<Option<Pack>, Box<dyn std::error::Error>> {
    Ok(thinpack_pack::read_from_executable(&env::current_exe()?)?)
}

fn print_template_info() {
    let hash = thinpack_caps::capabilities_hash(&registry::enabled());
    println!("version {}", env!("CARGO_PKG_VERSION"));
    println!("backend {BACKEND}");
    println!("template-api {}", thinpack_pack::TEMPLATE_API);
    println!("capabilities-hash {hash:#018x}");
}

fn print_capabilities() {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if writeln!(out, "backend {BACKEND}").is_err() {
        return;
    }
    for name in registry::enabled() {
        if writeln!(out, "module {name}").is_err() {
            return;
        }
        let builtins = thinpack_caps::module_builtins(name)
            .expect("registry names come from the builtin catalog");
        for builtin in builtins {
            if writeln!(out, "builtin {builtin}").is_err() {
                return;
            }
        }
    }
}
