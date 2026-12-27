use std::path::{Path, PathBuf};
use std::process::ExitCode;

use thinpack_core::{Assets, Invocation};
use thinpack_loader::{Main, ModuleFs};
use thinpack_resolve::FileSystem;

use crate::dotenv::{EnvFile, parse_env_file_flag};
use crate::runtime::{NODE_VERSION, run, run_eval_module, run_print_eval};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EvalMode {
    CommonJs,
    Module,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SelfExecAction {
    Version,
    Eval {
        source: String,
        print: bool,
        input_type: Option<EvalMode>,
        consumed: u8,
    },
}

pub(crate) fn run_eval(
    source: String,
    print: bool,
    input_type: Option<EvalMode>,
    invocation: Option<Invocation>,
    fs: ModuleFs,
    assets: Assets,
) -> ExitCode {
    if print && input_type == Some(EvalMode::Module) {
        eprintln!("Error [ERR_EVAL_ESM_CANNOT_PRINT]: --print cannot be used with ESM input");
        return ExitCode::FAILURE;
    }
    let effective_mode =
        if input_type.is_none() && !print && thinpack_engine::is_esm_syntax(&source) {
            Some(EvalMode::Module)
        } else {
            input_type
        };
    let result = if effective_mode == Some(EvalMode::Module) {
        run_eval_module(&source, fs, assets, invocation)
    } else if print {
        run_print_eval(wrap_print_eval(&source), fs, assets, invocation)
    } else {
        run(Main::Eval(source), fs, assets, invocation)
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn run_self_exec_eval(
    source: String,
    print: bool,
    input_type: Option<EvalMode>,
    consumed: u8,
    self_exec_depth: u32,
    fs: ModuleFs,
    assets: Assets,
) -> ExitCode {
    let invocation = Invocation {
        script: String::new(),
        argv0: None,
        exec_argv: Vec::new(),
        self_exec_depth,
        script_argv_consumed: consumed,
    };
    run_eval(source, print, input_type, Some(invocation), fs, assets)
}

pub(crate) fn handle_node_query(query: Option<&str>) -> Option<ExitCode> {
    match query {
        Some("--v8-options") => {
            // v8flags calls `process.execPath --v8-options` to discover flags. The
            // runtime has no V8, so report an empty option table with the section
            // marker that parser searches for; allowedNodeEnvironmentFlags still
            // supplies Node's policy flags.
            println!("The following syntax for options is accepted (both '-' and '--' are ok):");
            println!();
            println!("Options:");
            Some(ExitCode::SUCCESS)
        }
        Some("-v" | "--version") => {
            println!("{NODE_VERSION}");
            Some(ExitCode::SUCCESS)
        }
        _ => None,
    }
}

pub(crate) fn parse_eval_mode(value: &str) -> Result<EvalMode, String> {
    match value {
        "module" => Ok(EvalMode::Module),
        "commonjs" => Ok(EvalMode::CommonJs),
        _ => Err(format!(
            "ERR_INPUT_TYPE_NOT_ALLOWED: unsupported --input-type: {value}"
        )),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ParsedSelfExec {
    pub(crate) action: Option<SelfExecAction>,
    pub(crate) env_files: Vec<EnvFile>,
    pub(crate) script_offset: usize,
}

impl ParsedSelfExec {
    const fn action(action: SelfExecAction, env_files: Vec<EnvFile>) -> Self {
        Self {
            action: Some(action),
            env_files,
            script_offset: 0,
        }
    }
}

/// Parses safe Node runtime flags for self-spawned invocations only. Stops at
/// `--`, a positional argument, or any unrecognized option so ordinary script
/// dispatch and user arguments remain untouched.
pub(crate) fn parse_self_exec_args(args: &[String]) -> Result<ParsedSelfExec, String> {
    let mut env_files = Vec::new();
    let mut input_type = None;
    let mut index = 0;

    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" || !arg.starts_with('-') {
            break;
        }
        if let Some((file, consumed)) = parse_env_file_flag(args, index)
            .map_err(|flag| format!("missing argument for {flag}"))?
        {
            env_files.push(file);
            index += consumed;
            continue;
        }
        match arg {
            "-v" | "--version" => {
                return Ok(ParsedSelfExec::action(SelfExecAction::Version, env_files));
            }
            "-e" | "--eval" | "-p" | "--print" => {
                let print = matches!(arg, "-p" | "--print");
                let source = args
                    .get(index + 1)
                    .ok_or_else(|| format!("missing argument for {arg}"))?
                    .clone();
                let consumed =
                    u8::try_from(index + 2).map_err(|_| "too many runtime flags".to_owned())?;
                return Ok(ParsedSelfExec::action(
                    SelfExecAction::Eval {
                        source,
                        print,
                        input_type,
                        consumed,
                    },
                    env_files,
                ));
            }
            "--input-type" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing argument for --input-type".to_owned())?;
                input_type = Some(parse_eval_mode(value)?);
                index += 2;
            }
            _ => {
                if let Some((print, source)) = arg
                    .strip_prefix("--eval=")
                    .map(|source| (false, source))
                    .or_else(|| arg.strip_prefix("--print=").map(|source| (true, source)))
                {
                    let consumed =
                        u8::try_from(index + 1).map_err(|_| "too many runtime flags".to_owned())?;
                    return Ok(ParsedSelfExec::action(
                        SelfExecAction::Eval {
                            source: source.to_owned(),
                            print,
                            input_type,
                            consumed,
                        },
                        env_files,
                    ));
                }
                if let Some(value) = arg.strip_prefix("--input-type=") {
                    input_type = Some(parse_eval_mode(value)?);
                    index += 1;
                } else {
                    break;
                }
            }
        }
    }

    Ok(ParsedSelfExec {
        action: None,
        env_files,
        script_offset: index,
    })
}

fn wrap_print_eval(source: &str) -> String {
    let literal = thinpack_core::js_string_literal(source);
    format!(
        "const __thinpack_print__ = eval({literal});\n\
         if (globalThis.__thinpack_builtin_modules?.includes('node:util')) {{\n\
           globalThis.__thinpack.core.ops.op_thinpack_io_write(\n\
             `${{globalThis.__thinpack_require__('node:util').inspect(__thinpack_print__)}}\\n`,\n\
             false,\n\
           );\n\
         }} else if (typeof globalThis.console?.log === 'function') {{\n\
           globalThis.console.log(__thinpack_print__);\n\
         }} else {{\n\
           globalThis.__thinpack.core.ops.op_thinpack_io_write(`${{__thinpack_print__}}\\n`, false);\n\
         }}"
    )
}

pub(crate) struct ScriptArgument {
    /// The resolved script file the runtime executes as the main module.
    pub(crate) path: PathBuf,
    /// The script path as Node exposes it at `process.argv[1]`.
    pub(crate) label: String,
    /// Leading OS arguments consumed from `process.argv`: 1 for `app script`,
    /// 2 for `app -- script`.
    pub(crate) consumed: u8,
}

/// Resolves the first OS argument as a JavaScript script target for
/// self-spawned invocations (`child_process.spawn(process.execPath, ...)`),
/// matching Node's `node script.js` and `node -- script.js` behavior.
///
/// Direct external invocations never dispatch script arguments: even paths
/// under `/__thinpack__/` remain ordinary CLI arguments for the packed app's
/// entry module so callers cannot hijack execution to another bundled script.
pub(crate) fn script_argument(
    fs: &ModuleFs,
    self_script: bool,
    offset: usize,
) -> Option<ScriptArgument> {
    if !self_script {
        return None;
    }
    script_argument_from(
        fs,
        self_script,
        std::env::args_os().skip(1 + offset),
        offset,
    )
}

fn script_argument_from(
    fs: &ModuleFs,
    self_script: bool,
    mut arguments: impl Iterator<Item = std::ffi::OsString>,
    offset: usize,
) -> Option<ScriptArgument> {
    if !self_script {
        return None;
    }
    let first = arguments.next()?;
    let (argument, extra_consumed) = if first.to_str() == Some("--") {
        (arguments.next()?, 2usize)
    } else {
        (first, 1usize)
    };
    let consumed = u8::try_from(offset.checked_add(extra_consumed)?).ok()?;
    let argument = argument.to_str()?;
    if argument.is_empty() || (extra_consumed == 1 && argument.starts_with('-')) {
        return None;
    }
    let base = payload_script_path(argument).or_else(|| {
        let path = Path::new(argument);
        if path.is_absolute() {
            return Some(thinpack_resolve::normalize(path));
        }
        std::env::current_dir()
            .ok()
            .map(|cwd| thinpack_resolve::normalize(&cwd.join(path)))
    })?;
    let path = resolve_script_file(fs, &base)?;
    Some(ScriptArgument {
        path,
        label: fs.js_path(&base),
        consumed,
    })
}

/// Resolves an entry path the way Node does: the exact file first, then
/// `.js`, `.json`, and `.node` in order. Only JavaScript entries dispatch;
/// other existing payload files remain app arguments.
fn resolve_script_file(fs: &ModuleFs, base: &Path) -> Option<PathBuf> {
    if fs.is_file(base) {
        return thinpack_resolve::is_javascript(base).then(|| base.to_path_buf());
    }
    for extension in ["js", "json", "node"] {
        let mut name = base.as_os_str().to_os_string();
        name.push(".");
        name.push(extension);
        let candidate = PathBuf::from(name);
        if fs.is_file(&candidate) {
            return thinpack_resolve::is_javascript(&candidate).then_some(candidate);
        }
    }
    None
}

#[cfg(not(any(windows, test)))]
fn payload_script_path(argument: &str) -> Option<PathBuf> {
    let path = Path::new(argument);
    if !path.starts_with(thinpack_vfs::ROOT) {
        return None;
    }
    let normalized = thinpack_resolve::normalize(path);
    normalized
        .starts_with(thinpack_vfs::ROOT)
        .then_some(normalized)
}

/// Normalizes Windows spellings of payload paths (`C:\__thinpack__\...`,
/// `\__thinpack__\...`) to the POSIX `/__thinpack__/...` namespace, like the
/// payload executable staging path.
#[cfg(any(windows, test))]
fn payload_script_path(argument: &str) -> Option<PathBuf> {
    thinpack_vfs::normalize_windows_payload_path(argument, true).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::{
        EvalMode, ParsedSelfExec, SelfExecAction, parse_self_exec_args, script_argument_from,
    };
    use crate::dotenv::EnvFile;
    use thinpack_loader::ModuleFs;

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn parses_self_exec_flags_without_stealing_script_args() {
        assert_eq!(
            parse_self_exec_args(&owned(&["-v"])),
            Ok(ParsedSelfExec::action(SelfExecAction::Version, vec![]))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["--version"])),
            Ok(ParsedSelfExec::action(SelfExecAction::Version, vec![]))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["-e", "1 + 2", "arg"])),
            Ok(ParsedSelfExec::action(
                SelfExecAction::Eval {
                    source: "1 + 2".to_owned(),
                    print: false,
                    input_type: None,
                    consumed: 2,
                },
                vec![],
            ))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&[
                "--env-file=.env",
                "--input-type=module",
                "-e",
                "export {}"
            ])),
            Ok(ParsedSelfExec::action(
                SelfExecAction::Eval {
                    source: "export {}".to_owned(),
                    print: false,
                    input_type: Some(EvalMode::Module),
                    consumed: 4,
                },
                vec![EnvFile {
                    path: ".env".to_owned(),
                    optional: false,
                }],
            ))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["--input-type", "commonjs", "--print=2 * 3"])),
            Ok(ParsedSelfExec::action(
                SelfExecAction::Eval {
                    source: "2 * 3".to_owned(),
                    print: true,
                    input_type: Some(EvalMode::CommonJs),
                    consumed: 3,
                },
                vec![],
            ))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["-p", "42"])),
            Ok(ParsedSelfExec::action(
                SelfExecAction::Eval {
                    source: "42".to_owned(),
                    print: true,
                    input_type: None,
                    consumed: 2,
                },
                vec![],
            ))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["--", "-v"])),
            Ok(ParsedSelfExec {
                action: None,
                env_files: vec![],
                script_offset: 0,
            })
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["./sub.cjs", "-v"])),
            Ok(ParsedSelfExec {
                action: None,
                env_files: vec![],
                script_offset: 0,
            })
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["--require", "child-owned"])),
            Ok(ParsedSelfExec {
                action: None,
                env_files: vec![],
                script_offset: 0,
            })
        );
        assert!(parse_self_exec_args(&owned(&["-e"])).is_err());
        assert!(parse_self_exec_args(&owned(&["--input-type=yaml", "-e", "1"])).is_err());
    }

    #[test]
    fn parses_self_exec_script_offset_after_env_files() {
        assert_eq!(
            parse_self_exec_args(&owned(&["--env-file=.env", "./sub.js"])),
            Ok(ParsedSelfExec {
                action: None,
                env_files: vec![EnvFile {
                    path: ".env".to_owned(),
                    optional: false,
                }],
                script_offset: 1,
            })
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["--env-file", ".env", "--", "./sub.js"])),
            Ok(ParsedSelfExec {
                action: None,
                env_files: vec![EnvFile {
                    path: ".env".to_owned(),
                    optional: false,
                }],
                script_offset: 2,
            })
        );
    }

    #[test]
    fn script_argument_respects_consumed_self_exec_flag_offset() {
        let dir =
            std::env::temp_dir().join(format!("thinpack-self-exec-offset-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let script = dir.join("sub.js");
        std::fs::write(&script, "module.exports = 1;\n").expect("write script");
        let fs = ModuleFs::Host;
        let script_arg = script.to_string_lossy().into_owned();

        let args = [script_arg.clone()];
        let resolved =
            script_argument_from(&fs, true, args.iter().map(std::ffi::OsString::from), 1)
                .expect("script after --env-file=.env");
        assert_eq!(resolved.path, thinpack_resolve::normalize(&script));
        assert_eq!(resolved.label, script_arg);
        assert_eq!(resolved.consumed, 2);

        let args_with_sep = ["--".to_owned(), script_arg];
        let resolved_sep = script_argument_from(
            &fs,
            true,
            args_with_sep.iter().map(std::ffi::OsString::from),
            2,
        )
        .expect("script after --env-file .env --");
        assert_eq!(resolved_sep.path, thinpack_resolve::normalize(&script));
        assert_eq!(resolved_sep.consumed, 4);

        let flag_after_env = ["--require".to_owned()];
        assert!(
            script_argument_from(
                &fs,
                true,
                flag_after_env.iter().map(std::ffi::OsString::from),
                1,
            )
            .is_none()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_invocation_never_dispatches_scripts_while_self_spawn_dispatches_virtual_root() {
        use std::sync::Arc;
        use thinpack_pack::{Backend, Compression, FileRecord, Manifest, Pack, Template};
        use thinpack_vfs::Vfs;

        let source = b"module.exports = 'sub';\n";
        let manifest = Manifest {
            entry: "/__thinpack__/main.js".to_owned(),
            capabilities: Vec::new(),
            conditions: Vec::new(),
            template: Template {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                backend: Backend::QuickJs,
                capabilities_hash: 0,
            },
            files: vec![FileRecord {
                path: "/__thinpack__/sub.js".to_owned(),
                offset: 0,
                length: u32::try_from(source.len()).expect("len fits u32"),
            }],
            formats: Vec::new(),
            assets: Vec::new(),
            symlinks: Vec::new(),
            bytecode: Vec::new(),
            bytecode_cache: true,
        };
        let payload =
            thinpack_pack::assemble(&manifest, source, Compression::None).expect("assemble");
        let pack = Arc::new(Pack::read(&payload).expect("read pack"));
        let fs = ModuleFs::Packed(Arc::new(Vfs::from_shared(pack).expect("build vfs")));

        // Direct external invocation must NEVER hijack any argument — including
        // `/__thinpack__/...`, `-- /__thinpack__/...`, Windows spellings, or `/app/...`.
        for direct_args in [
            vec!["/app/sub.js", "--extra"],
            vec!["/app/foo.js", "--extra"],
            vec![r"C:\app\sub.js", "--extra"],
            vec!["/__thinpack__/../app/sub.js", "--extra"],
            vec!["/__thinpack__/sub.js", "--extra"],
            vec!["--", "/__thinpack__/sub.js", "--extra"],
            vec![r"C:\__thinpack__\sub.js", "--extra"],
        ] {
            assert!(
                script_argument_from(
                    &fs,
                    false,
                    direct_args.iter().map(std::ffi::OsString::from),
                    0
                )
                .is_none(),
                "{direct_args:?} must not be dispatched on direct invocation"
            );
        }

        // Self-spawned invocation (`self_script = true`) still dispatches packed virtual scripts.
        let vfs_args = ["/__thinpack__/sub.js".to_owned(), "--extra".to_owned()];
        let resolved =
            script_argument_from(&fs, true, vfs_args.iter().map(std::ffi::OsString::from), 0)
                .expect("self-spawned packed virtual script dispatches");
        assert_eq!(
            resolved.path,
            std::path::PathBuf::from("/__thinpack__/sub.js")
        );
        assert_eq!(resolved.label, "/__thinpack__/sub.js");
        assert_eq!(resolved.consumed, 1);

        let dash_vfs_args = ["--".to_owned(), "/__thinpack__/sub.js".to_owned()];
        let dash_resolved = script_argument_from(
            &fs,
            true,
            dash_vfs_args.iter().map(std::ffi::OsString::from),
            0,
        )
        .expect("self-spawned packed virtual script after -- dispatches");
        assert_eq!(
            dash_resolved.path,
            std::path::PathBuf::from("/__thinpack__/sub.js")
        );
        assert_eq!(dash_resolved.consumed, 2);

        let win_vfs_args = [r"C:\__thinpack__\sub.js".to_owned()];
        let win_resolved = script_argument_from(
            &fs,
            true,
            win_vfs_args.iter().map(std::ffi::OsString::from),
            0,
        )
        .expect("Windows-spelled self-spawned packed virtual script dispatches");
        assert_eq!(
            win_resolved.path,
            std::path::PathBuf::from("/__thinpack__/sub.js")
        );
    }
}
