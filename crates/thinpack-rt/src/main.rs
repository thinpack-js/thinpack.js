#![cfg_attr(
    test,
    allow(
        unused_crate_dependencies,
        reason = "the dev-dependencies belong to the node integration test target"
    )
)]

use std::env;
use std::ffi::OsString;
use std::io::{IsTerminal as _, Read as _, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use thinpack_core::{Assets, BACKEND};
use thinpack_loader::{Main, ModuleFs};
use thinpack_pack::Pack;

mod bootstrap;

mod dotenv;

mod error_format;

mod navigator;

mod registry;

mod runtime;

mod self_exec;

use self_exec::EvalMode;

const USAGE: &str = "\
Usage: thinpack-rt <script.js>
       thinpack-rt [--input-type=<module|commonjs>] -e <javascript>
       thinpack-rt [--input-type=<module|commonjs>] -p <javascript>
       thinpack-rt [--input-type=<module|commonjs>] -
       thinpack-rt --capabilities
       thinpack-rt --template-info
       thinpack-rt --warm-cache <packed-executable>";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    RunFile(PathBuf),
    Eval {
        source: String,
        print: bool,
        input_type: Option<EvalMode>,
    },
    Stdin {
        input_type: Option<EvalMode>,
    },
    WarmCache(PathBuf),
    Capabilities,
    TemplateInfo,
    Help,
    Version,
}

const WAMR_LIBRARY_ENV: &str = "THINPACK_INTERNAL_WAMR_LIB";

fn main() -> ExitCode {
    if let Some(path) = env::var_os(WAMR_LIBRARY_ENV).map(PathBuf::from) {
        // SAFETY: startup is single-threaded and no user code has run yet.
        unsafe {
            env::remove_var(WAMR_LIBRARY_ENV);
        }
        thinpack_core::install_wasm_library_path(path);
    }
    if let Some(raw) = env::var_os(thinpack_loader::HOST_CONDITIONS_ENV) {
        // SAFETY: startup is single-threaded and no user code has run yet.
        unsafe {
            env::remove_var(thinpack_loader::HOST_CONDITIONS_ENV);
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
    thinpack_core::trace::init_from_env();
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let command = if args.is_empty() {
        if std::io::stdin().is_terminal() {
            eprintln!("missing script\n{USAGE}");
            return ExitCode::from(2);
        }
        Command::Stdin { input_type: None }
    } else {
        match parse(args.into_iter(), !std::io::stdin().is_terminal()) {
            Ok(command) => command,
            Err(message) => {
                eprintln!("{message}\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    };

    let code = run_host_command(command);
    thinpack_core::trace::flush();
    code
}

fn run_host_command(command: Command) -> ExitCode {
    match command {
        Command::RunFile(path) => {
            // Host paths from argv become absolute; packed entries are virtual
            // `/__thinpack__/...` paths and must keep their root on Windows too.
            let path = match std::path::absolute(path) {
                Ok(path) => path,
                Err(error) => {
                    eprintln!("{error}");
                    return ExitCode::FAILURE;
                }
            };
            match runtime::run_exit(Main::File(path), ModuleFs::Host, Assets::host(), None) {
                Ok(code) => code,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Eval {
            source,
            print,
            input_type,
        } => self_exec::run_eval(
            source,
            print,
            input_type,
            None,
            ModuleFs::Host,
            Assets::host(),
        ),
        Command::Stdin { input_type } => {
            let mut source = String::new();
            if let Err(error) = std::io::stdin().read_to_string(&mut source) {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
            self_exec::run_eval(
                source,
                false,
                input_type,
                None,
                ModuleFs::Host,
                Assets::host(),
            )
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

fn parse(mut args: impl Iterator<Item = OsString>, stdin_piped: bool) -> Result<Command, String> {
    let mut input_type = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") if input_type.is_none() => return Ok(Command::Help),
            Some("-v" | "--version") if input_type.is_none() => return Ok(Command::Version),
            Some("--capabilities") if input_type.is_none() => return Ok(Command::Capabilities),
            Some("--template-info") if input_type.is_none() => return Ok(Command::TemplateInfo),
            Some("--warm-cache") if input_type.is_none() => {
                let path = args
                    .next()
                    .ok_or_else(|| "missing argument for --warm-cache".to_owned())?;
                if args.next().is_some() {
                    return Err(
                        "unexpected argument after --warm-cache <packed-executable>".to_owned()
                    );
                }
                return Ok(Command::WarmCache(PathBuf::from(path)));
            }
            Some("--input-type") => {
                let value = args
                    .next()
                    .ok_or_else(|| "missing argument for --input-type".to_owned())?;
                input_type = Some(self_exec::parse_eval_mode(&value.to_string_lossy())?);
            }
            Some(flag) if flag.starts_with("--input-type=") => {
                input_type = Some(self_exec::parse_eval_mode(
                    flag.trim_start_matches("--input-type="),
                )?);
            }
            Some("-e" | "--eval") => {
                let code = args
                    .next()
                    .ok_or_else(|| "missing argument for --eval".to_owned())?;
                return Ok(Command::Eval {
                    source: code.to_string_lossy().into_owned(),
                    print: false,
                    input_type,
                });
            }
            Some("-p" | "--print") => {
                let code = args
                    .next()
                    .ok_or_else(|| "missing argument for --print".to_owned())?;
                return Ok(Command::Eval {
                    source: code.to_string_lossy().into_owned(),
                    print: true,
                    input_type,
                });
            }
            Some(flag) if flag.starts_with("--eval=") => {
                return Ok(Command::Eval {
                    source: flag.trim_start_matches("--eval=").to_owned(),
                    print: false,
                    input_type,
                });
            }
            Some(flag) if flag.starts_with("--print=") => {
                return Ok(Command::Eval {
                    source: flag.trim_start_matches("--print=").to_owned(),
                    print: true,
                    input_type,
                });
            }
            Some("-") => return Ok(Command::Stdin { input_type }),
            _ => return Ok(Command::RunFile(PathBuf::from(arg))),
        }
    }

    if stdin_piped && input_type.is_some() {
        Ok(Command::Stdin { input_type })
    } else {
        Err("missing script".to_owned())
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

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::{Command, parse};
    use crate::self_exec::EvalMode;

    fn parse_args(args: &[&str], stdin_piped: bool) -> Result<Command, String> {
        parse(args.iter().map(OsString::from), stdin_piped)
    }

    #[test]
    fn parses_eval_print_input_type_and_stdin_flags() {
        assert_eq!(
            parse_args(&["-e", "1 + 2", "arg"], false),
            Ok(Command::Eval {
                source: "1 + 2".to_owned(),
                print: false,
                input_type: None,
            })
        );
        assert_eq!(
            parse_args(&["--input-type=module", "--eval=export {}"], false),
            Ok(Command::Eval {
                source: "export {}".to_owned(),
                print: false,
                input_type: Some(EvalMode::Module),
            })
        );
        assert_eq!(
            parse_args(&["--input-type", "commonjs", "-p", "2 * 3"], false),
            Ok(Command::Eval {
                source: "2 * 3".to_owned(),
                print: true,
                input_type: Some(EvalMode::CommonJs),
            })
        );
        assert_eq!(
            parse_args(&["--print=42"], false),
            Ok(Command::Eval {
                source: "42".to_owned(),
                print: true,
                input_type: None,
            })
        );
        assert_eq!(
            parse_args(&["-"], false),
            Ok(Command::Stdin { input_type: None })
        );
        assert_eq!(
            parse_args(&["--input-type=module", "-"], false),
            Ok(Command::Stdin {
                input_type: Some(EvalMode::Module),
            })
        );
        assert_eq!(
            parse_args(&["--input-type=module"], true),
            Ok(Command::Stdin {
                input_type: Some(EvalMode::Module),
            })
        );
        assert!(parse_args(&["--input-type=module"], false).is_err());
        assert_eq!(
            parse_args(&["app.js", "-e", "ignored"], false),
            Ok(Command::RunFile(PathBuf::from("app.js")))
        );
    }
}
