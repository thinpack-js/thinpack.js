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
use std::sync::atomic::{AtomicU8, Ordering};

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

const WAMR_LIBRARY_ENV: &str = thinpack_core::internal_env::WAMR_LIB;

/// Lives in a non-strippable `.data` loadable segment (`AtomicU8` prevents LLVM
/// from placing it in read-only memory or constant-folding reads). Unpacked
/// templates carry state byte `0`; `thinpack-pack::write_artifact` flips index
/// 31 to `1` when packing so a stripped or truncated packed binary fails closed
/// instead of silently degrading into an arbitrary JS interpreter.
#[used]
static PACKED_MODE_MARKER: [AtomicU8; 32] = [
    AtomicU8::new(b'T'),
    AtomicU8::new(b'H'),
    AtomicU8::new(b'I'),
    AtomicU8::new(b'N'),
    AtomicU8::new(b'P'),
    AtomicU8::new(b'A'),
    AtomicU8::new(b'C'),
    AtomicU8::new(b'K'),
    AtomicU8::new(b'_'),
    AtomicU8::new(b'P'),
    AtomicU8::new(b'A'),
    AtomicU8::new(b'C'),
    AtomicU8::new(b'K'),
    AtomicU8::new(b'E'),
    AtomicU8::new(b'D'),
    AtomicU8::new(b'_'),
    AtomicU8::new(b'M'),
    AtomicU8::new(b'O'),
    AtomicU8::new(b'D'),
    AtomicU8::new(b'E'),
    AtomicU8::new(b'_'),
    AtomicU8::new(b'M'),
    AtomicU8::new(b'A'),
    AtomicU8::new(b'R'),
    AtomicU8::new(b'K'),
    AtomicU8::new(b'E'),
    AtomicU8::new(b'R'),
    AtomicU8::new(b'_'),
    AtomicU8::new(b'V'),
    AtomicU8::new(b'1'),
    AtomicU8::new(0),
    AtomicU8::new(0),
];

fn is_packed_executable_marked() -> bool {
    let _ = std::hint::black_box(&PACKED_MODE_MARKER);
    PACKED_MODE_MARKER[31].load(Ordering::Acquire) != 0
}

pub(crate) fn write_stderr_line(message: impl std::fmt::Display) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

pub(crate) fn write_stdout_line(message: impl std::fmt::Display) -> ExitCode {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    match writeln!(out, "{message}").and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(error) => {
            write_stderr_line(error);
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let packed = match packed_payload() {
        Ok(packed) => packed.map(Arc::new),
        Err(error) => {
            write_stderr_line(error);
            return ExitCode::FAILURE;
        }
    };
    // A packed executable always runs its app: no argument is reserved for the
    // runtime's own commands, and host-only internal variables (`WAMR_LIB`,
    // `CONDITIONS`, `TRACE`) are never honored. Warming is a separate invocation
    // of the template.
    if let Some(pack) = packed {
        return runtime::run_packed(&pack);
    }
    if is_packed_executable_marked() {
        write_stderr_line(
            "thinpack: packed executable is missing its embedded payload \
             (the binary may have been stripped or truncated)",
        );
        return ExitCode::FAILURE;
    }
    let secure_exec = thinpack_core::internal_env::is_secure_execution();
    if let Some(path) = env::var_os(WAMR_LIBRARY_ENV).map(PathBuf::from) {
        // SAFETY: startup is single-threaded and no user code has run yet.
        unsafe {
            env::remove_var(WAMR_LIBRARY_ENV);
        }
        if !secure_exec {
            thinpack_core::install_wasm_library_path(path);
        }
    }
    if let Some(raw) = env::var_os(thinpack_loader::HOST_CONDITIONS_ENV) {
        // SAFETY: startup is single-threaded and no user code has run yet.
        unsafe {
            env::remove_var(thinpack_loader::HOST_CONDITIONS_ENV);
        }
        if !secure_exec {
            let conditions = raw
                .to_string_lossy()
                .split(',')
                .filter(|condition| !condition.is_empty())
                .map(str::to_owned)
                .collect();
            thinpack_loader::install_host_conditions(conditions);
        }
    }
    if !secure_exec {
        thinpack_core::trace::init_from_env();
    }
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let command = if args.is_empty() {
        if std::io::stdin().is_terminal() {
            write_stderr_line(format_args!("missing script\n{USAGE}"));
            return ExitCode::from(2);
        }
        Command::Stdin { input_type: None }
    } else {
        match parse(args.into_iter(), !std::io::stdin().is_terminal()) {
            Ok(command) => command,
            Err(message) => {
                write_stderr_line(format_args!("{message}\n{USAGE}"));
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
                    write_stderr_line(error);
                    return ExitCode::FAILURE;
                }
            };
            match runtime::run_exit(Main::File(path), ModuleFs::Host, Assets::host(), None) {
                Ok(code) => code,
                Err(error) => {
                    write_stderr_line(error);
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
                write_stderr_line(error);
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
            Ok(compiled) => write_stdout_line(format_args!("warmed {compiled} modules")),
            Err(error) => {
                write_stderr_line(error);
                ExitCode::FAILURE
            }
        },
        Command::Capabilities => print_capabilities(),
        Command::TemplateInfo => print_template_info(),
        Command::Help => write_stdout_line(USAGE),
        Command::Version => write_stdout_line(format_args!(
            "thinpack-rt {} ({})",
            env!("CARGO_PKG_VERSION"),
            BACKEND.engine()
        )),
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
            Some(flag) if let Some(value) = flag.strip_prefix("--input-type=") => {
                input_type = Some(self_exec::parse_eval_mode(value)?);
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
            Some(flag) if let Some(source) = flag.strip_prefix("--eval=") => {
                return Ok(Command::Eval {
                    source: source.to_owned(),
                    print: false,
                    input_type,
                });
            }
            Some(flag) if let Some(source) = flag.strip_prefix("--print=") => {
                return Ok(Command::Eval {
                    source: source.to_owned(),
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
    Ok(thinpack_pack::read_from_current_executable()?)
}

fn print_template_info() -> ExitCode {
    let hash = thinpack_caps::capabilities_hash(&registry::enabled());
    write_stdout_line(format_args!(
        "version {}\nbackend {BACKEND}\ntemplate-api {}\ncapabilities-hash {hash:#018x}",
        env!("CARGO_PKG_VERSION"),
        thinpack_pack::TEMPLATE_API,
    ))
}

fn print_capabilities() -> ExitCode {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut write_all = || -> std::io::Result<()> {
        writeln!(out, "backend {BACKEND}")?;
        for name in registry::enabled() {
            writeln!(out, "module {name}")?;
            let builtins = thinpack_caps::module_builtins(name)
                .expect("registry names come from the builtin catalog");
            for builtin in builtins {
                writeln!(out, "builtin {builtin}")?;
            }
        }
        out.flush()
    };
    match write_all() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(error) => {
            write_stderr_line(error);
            ExitCode::FAILURE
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
