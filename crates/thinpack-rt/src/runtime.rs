use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

use thinpack_core::worker::{WorkerContext, WorkerEntry};
use thinpack_core::{
    Assets, BACKEND, BuiltinSources, Error, Invocation, IsMainIsolate, IsolateInputs, Runtime,
};
use thinpack_loader::{Main, ModuleFs};
use thinpack_pack::Pack;
use thinpack_resolve::FileSystem;
use thinpack_vfs::Vfs;

use crate::{bootstrap, registry};

/// Checks that this build can execute or warm `pack`.
///
/// A packed executable and the host `warm-cache` command both use this check, so a
/// payload is never warmed by a template other than the one that produced it.
fn validate_pack(pack: &Pack) -> Result<(), String> {
    let mut enabled = registry::enabled();
    enabled.sort_unstable();
    let template = &pack.manifest.template;
    let own_hash = thinpack_caps::capabilities_hash(&enabled);
    if template.version != env!("CARGO_PKG_VERSION")
        || template.backend != BACKEND
        || template.capabilities_hash != own_hash
    {
        return Err(format!(
            "this payload was packed for template {}/{}#{} but the running build is {}/{}#{}; \
             re-pack with the matching template",
            template.version,
            template.backend,
            template.capabilities_hash,
            env!("CARGO_PKG_VERSION"),
            BACKEND,
            own_hash,
        ));
    }

    let mut missing = Vec::new();
    for capability in &pack.manifest.capabilities {
        if enabled.binary_search(&capability.as_str()).is_err() {
            missing.push(capability.as_str());
        }
    }

    if !missing.is_empty() {
        return Err(format!(
            "this build is missing required capabilities: {}\n\
             pack with a runtime that provides them",
            missing.join(", ")
        ));
    }
    Ok(())
}

/// Matches `process.version` in `crates/node/process/src/process.js`.
const NODE_VERSION: &str = "v26.13.1";
/// Environment keys the packed runtime consumes and removes before user code runs.
const FORK_ENTRY_ENV: &str = "THINPACK_INTERNAL_FORK_ENTRY";
const FORK_ARGV0_ENV: &str = "THINPACK_INTERNAL_FORK_ARGV0";
const FORK_EXEC_ARGV_ENV: &str = "THINPACK_INTERNAL_FORK_EXEC_ARGV";
const NODE_QUERY_ENV: &str = "THINPACK_INTERNAL_NODE_QUERY";
const SELF_EXEC_ENV: &str = "THINPACK_INTERNAL_SELF_EXEC";
const SELF_SCRIPT_ENV: &str = "THINPACK_INTERNAL_SELF_SCRIPT";
/// One self-exec carrying Node CLI options is indistinguishable from an app's
/// own leading `--require`/`--import` option; a second nested one is re-execution
/// and is rejected before the app can spawn again.
const SELF_EXEC_DEPTH_LIMIT: u32 = 2;

#[derive(Debug, PartialEq, Eq)]
struct EnvFile {
    path: String,
    optional: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EvalMode {
    CommonJs,
    Module,
}

#[derive(Debug, PartialEq, Eq)]
enum SelfExecAction {
    Version,
    Eval {
        source: String,
        print: bool,
        input_type: Option<EvalMode>,
        consumed: u8,
    },
}

fn read_env_files(
    node_options: Option<&str>,
    fork_exec_argv: &[String],
    handle_self_exec: bool,
) -> Result<(Option<SelfExecAction>, Vec<EnvFile>), String> {
    let mut env_files = Vec::new();
    if let Some(options) = node_options {
        let tokens = tokenize_node_options(options);
        collect_env_file_flags(&tokens, &mut env_files);
    }
    collect_env_file_flags(fork_exec_argv, &mut env_files);

    let self_action = if handle_self_exec {
        let args: Vec<String> = std::env::args_os()
            .skip(1)
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let (action, self_env_files) = parse_self_exec_args(&args)?;
        env_files.extend(self_env_files);
        action
    } else {
        None
    };
    Ok((self_action, env_files))
}

fn run_self_exec_eval(
    source: String,
    print: bool,
    input_type: Option<EvalMode>,
    consumed: u8,
    self_exec_depth: u32,
    fs: ModuleFs,
    assets: Assets,
) -> ExitCode {
    if print && input_type == Some(EvalMode::Module) {
        eprintln!("Error [ERR_EVAL_ESM_CANNOT_PRINT]: --print cannot be used with ESM input");
        return ExitCode::FAILURE;
    }
    let invocation = Invocation {
        script: "[eval]".to_owned(),
        argv0: None,
        exec_argv: Vec::new(),
        self_exec_depth,
        script_argv_consumed: consumed,
    };
    let effective_mode = if input_type.is_none() && !print && is_esm_source(&source) {
        Some(EvalMode::Module)
    } else {
        input_type
    };
    let result = if effective_mode == Some(EvalMode::Module) {
        run_eval_module(&source, fs, assets, Some(invocation))
    } else {
        let code = if print {
            wrap_print_eval(&source)
        } else {
            source
        };
        run(Main::Eval(code), fs, assets, Some(invocation))
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

struct StartupEnv {
    fork_entry: Option<PathBuf>,
    fork_argv0: Option<String>,
    fork_exec_argv: Vec<String>,
    node_query: Option<String>,
    node_options: Option<String>,
    self_script: bool,
    self_exec_depth: u32,
}

fn take_startup_env() -> StartupEnv {
    // `child_process.fork` and script-target self-spawns ask the same executable
    // to run a different module. Read the request before the pack is validated
    // and remove it so user code never observes the runtime's internal variables.
    let env = StartupEnv {
        fork_entry: std::env::var_os(FORK_ENTRY_ENV).map(PathBuf::from),
        fork_argv0: std::env::var(FORK_ARGV0_ENV).ok(),
        fork_exec_argv: std::env::var(FORK_EXEC_ARGV_ENV)
            .ok()
            .map_or_default(|value| value.split('\0').map(str::to_owned).collect()),
        node_query: std::env::var(NODE_QUERY_ENV).ok(),
        node_options: std::env::var("NODE_OPTIONS").ok(),
        self_script: std::env::var_os(SELF_SCRIPT_ENV).is_some(),
        self_exec_depth: std::env::var(SELF_EXEC_ENV)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
    };
    // SAFETY: startup is single-threaded and no user code has run yet.
    unsafe {
        std::env::remove_var(FORK_ENTRY_ENV);
        std::env::remove_var(FORK_ARGV0_ENV);
        std::env::remove_var(FORK_EXEC_ARGV_ENV);
        std::env::remove_var(NODE_QUERY_ENV);
        std::env::remove_var(SELF_EXEC_ENV);
        std::env::remove_var(SELF_SCRIPT_ENV);
    }
    env
}

fn resolve_packed_entry(pack: &Pack, fs: &ModuleFs, startup: StartupEnv) -> (Main, Invocation) {
    let StartupEnv {
        fork_entry,
        fork_argv0,
        fork_exec_argv,
        self_script,
        self_exec_depth,
        ..
    } = startup;
    fork_entry.map_or_else(
        || {
            script_argument(fs, self_script).map_or_else(
                || {
                    (
                        Main::File(PathBuf::from(&pack.manifest.entry)),
                        Invocation {
                            self_exec_depth,
                            ..Invocation::new(pack.manifest.entry.clone())
                        },
                    )
                },
                |script| {
                    let ScriptArgument {
                        path,
                        label,
                        consumed,
                    } = script;
                    (
                        Main::File(path),
                        Invocation {
                            script: label,
                            argv0: None,
                            exec_argv: Vec::new(),
                            self_exec_depth,
                            script_argv_consumed: consumed,
                        },
                    )
                },
            )
        },
        |entry| {
            let script = entry.to_string_lossy().into_owned();
            (
                Main::File(entry),
                Invocation {
                    script,
                    argv0: fork_argv0,
                    exec_argv: fork_exec_argv,
                    self_exec_depth,
                    script_argv_consumed: 0,
                },
            )
        },
    )
}

pub(crate) fn run_packed(pack: &Arc<Pack>) -> ExitCode {
    let startup = take_startup_env();

    if let Err(error) = validate_pack(pack) {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }

    if let Some(code) = handle_node_query(startup.node_query.as_deref()) {
        return code;
    }

    if startup.self_exec_depth >= SELF_EXEC_DEPTH_LIMIT {
        eprintln!(
            "packed executable cannot start: nested self-re-exec through process.execPath \
             with Node CLI options (--require, --import, --loader) is not supported; \
             the runtime does not interpret Node CLI options"
        );
        return ExitCode::FAILURE;
    }

    let (self_action, env_files) = match read_env_files(
        startup.node_options.as_deref(),
        &startup.fork_exec_argv,
        startup.fork_entry.is_none() && startup.self_script,
    ) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };

    if matches!(self_action, Some(SelfExecAction::Version)) {
        println!("{NODE_VERSION}");
        return ExitCode::SUCCESS;
    }

    if let Err(error) = load_env_files(&env_files) {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }

    if let Some(library) = pack.asset(thinpack_pack::WASM_LIBRARY_ASSET) {
        thinpack_core::install_wasm_library(library.into_owned());
    }

    let (fs, assets) = match packed_parts(pack) {
        Ok(parts) => parts,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(SelfExecAction::Eval {
        source,
        print,
        input_type,
        consumed,
    }) = self_action
    {
        return run_self_exec_eval(
            source,
            print,
            input_type,
            consumed,
            startup.self_exec_depth,
            fs,
            assets,
        );
    }

    let (input, invocation) = resolve_packed_entry(pack, &fs, startup);
    match run(input, fs, assets, Some(invocation)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn handle_node_query(query: Option<&str>) -> Option<ExitCode> {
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

/// Tokenizes `NODE_OPTIONS` following Node's `ParseNodeOptionsEnvVariable`:
/// ASCII whitespace separates arguments, double quotes group spaces, and `\`
/// escapes the following character inside double quotes.
fn tokenize_node_options(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch.is_ascii_whitespace() {
            continue;
        }
        let mut token = String::new();
        let mut current = Some(ch);
        let mut in_quotes = false;
        while let Some(c) = current {
            if c == '"' {
                in_quotes = !in_quotes;
            } else if in_quotes && c == '\\' {
                if let Some(escaped) = chars.next() {
                    token.push(escaped);
                }
            } else if !in_quotes && c.is_ascii_whitespace() {
                break;
            } else {
                token.push(c);
            }
            current = chars.next();
        }
        if token == "--" {
            break;
        }
        tokens.push(token);
    }
    tokens
}

fn collect_env_file_flags(args: &[String], out: &mut Vec<EnvFile>) {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            break;
        }
        if let Some(path) = arg.strip_prefix("--env-file=") {
            out.push(EnvFile {
                path: path.to_owned(),
                optional: false,
            });
        } else if arg == "--env-file" {
            if let Some(path) = args.get(index + 1) {
                out.push(EnvFile {
                    path: path.clone(),
                    optional: false,
                });
                index += 1;
            }
        } else if let Some(path) = arg.strip_prefix("--env-file-if-exists=") {
            out.push(EnvFile {
                path: path.to_owned(),
                optional: true,
            });
        } else if arg == "--env-file-if-exists"
            && let Some(path) = args.get(index + 1)
        {
            out.push(EnvFile {
                path: path.clone(),
                optional: true,
            });
            index += 1;
        }
        index += 1;
    }
}

/// Parses `.env` entries following Node's `src/node_dotenv.cc` rules: `#`
/// comments, optional `export ` prefix, single-quoted literal values,
/// double-quoted values with `\n`/`\r`/`\t`/`\\`/`\"` escapes, and inline `#`
/// comments on unquoted values.
fn parse_dotenv(content: &str) -> Vec<(String, String)> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut entries = Vec::new();
    let bytes = content.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos] == b'#' {
            skip_to_eol(bytes, &mut pos);
            continue;
        }
        if content[pos..].starts_with("export") && matches!(bytes.get(pos + 6), Some(b' ' | b'\t'))
        {
            pos += 6;
            skip_horizontal_ws(bytes, &mut pos);
        }

        let key_start = pos;
        while pos < bytes.len() && !matches!(bytes[pos], b'=' | b'\r' | b'\n') {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] != b'=' {
            skip_to_eol(bytes, &mut pos);
            continue;
        }
        let key = content[key_start..pos].trim_end();
        pos += 1;
        if key.is_empty() {
            skip_to_eol(bytes, &mut pos);
            continue;
        }
        skip_horizontal_ws(bytes, &mut pos);

        let value = if let Some(quote @ (b'"' | b'\'' | b'`')) = bytes.get(pos).copied() {
            parse_quoted_value(content, &mut pos, quote)
        } else {
            let value_start = pos;
            while pos < bytes.len() && !matches!(bytes[pos], b'#' | b'\r' | b'\n') {
                pos += 1;
            }
            let value = content[value_start..pos].trim_end().to_owned();
            skip_to_eol(bytes, &mut pos);
            value
        };
        entries.push((key.to_owned(), value));
    }

    entries
}

const fn skip_horizontal_ws(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && matches!(bytes[*pos], b' ' | b'\t') {
        *pos += 1;
    }
}

const fn skip_to_eol(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && bytes[*pos] != b'\n' {
        *pos += 1;
    }
}

fn parse_quoted_value(content: &str, pos: &mut usize, quote: u8) -> String {
    let bytes = content.as_bytes();
    let start = *pos;
    *pos += 1;
    let mut value = String::new();
    let mut closed = false;
    while *pos < bytes.len() {
        let byte = bytes[*pos];
        if byte == quote {
            *pos += 1;
            closed = true;
            break;
        }
        if quote == b'"' && byte == b'\\' && *pos + 1 < bytes.len() {
            *pos += 1;
            match bytes[*pos] {
                b'n' => {
                    value.push('\n');
                    *pos += 1;
                }
                b'r' => {
                    value.push('\r');
                    *pos += 1;
                }
                b't' => {
                    value.push('\t');
                    *pos += 1;
                }
                _ => push_next_char(content, pos, &mut value),
            }
            continue;
        }
        push_next_char(content, pos, &mut value);
    }
    if closed {
        skip_to_eol(bytes, pos);
        return value;
    }
    *pos = start;
    let fallback_start = *pos;
    while *pos < bytes.len() && !matches!(bytes[*pos], b'#' | b'\r' | b'\n') {
        *pos += 1;
    }
    let fallback = content[fallback_start..*pos].trim_end().to_owned();
    skip_to_eol(bytes, pos);
    fallback
}

fn push_next_char(content: &str, pos: &mut usize, out: &mut String) {
    if let Some(ch) = content[*pos..].chars().next() {
        out.push(ch);
        *pos += ch.len_utf8();
    }
}

fn load_env_files(files: &[EnvFile]) -> Result<(), String> {
    for file in files {
        let content = match std::fs::read_to_string(&file.path) {
            Ok(content) => content,
            Err(error) if file.optional && error.kind() == std::io::ErrorKind::NotFound => {
                continue;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("{}: not found", file.path));
            }
            Err(error) => return Err(format!("{}: {error}", file.path)),
        };
        for (key, value) in parse_dotenv(&content) {
            if key.contains('\0') || value.contains('\0') {
                continue;
            }
            if std::env::var_os(&key).is_none() {
                // SAFETY: startup is single-threaded and no user code or worker threads run yet.
                unsafe {
                    std::env::set_var(&key, &value);
                }
            }
        }
    }
    Ok(())
}

fn parse_eval_mode(value: &str) -> Result<EvalMode, String> {
    match value {
        "module" => Ok(EvalMode::Module),
        "commonjs" => Ok(EvalMode::CommonJs),
        _ => Err(format!(
            "ERR_INPUT_TYPE_NOT_ALLOWED: unsupported --input-type: {value}"
        )),
    }
}

/// Parses safe Node runtime flags for self-spawned invocations only. Stops at
/// `--`, a positional argument, or any unrecognized option so ordinary script
/// dispatch and user arguments remain untouched.
fn parse_self_exec_args(args: &[String]) -> Result<(Option<SelfExecAction>, Vec<EnvFile>), String> {
    let mut env_files = Vec::new();
    let mut input_type = None;
    let mut index = 0;

    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" || !arg.starts_with('-') {
            break;
        }
        match arg {
            "-v" | "--version" => return Ok((Some(SelfExecAction::Version), env_files)),
            "-e" | "--eval" | "-p" | "--print" => {
                let print = matches!(arg, "-p" | "--print");
                let source = args
                    .get(index + 1)
                    .ok_or_else(|| format!("missing argument for {arg}"))?
                    .clone();
                let consumed =
                    u8::try_from(index + 2).map_err(|_| "too many runtime flags".to_owned())?;
                return Ok((
                    Some(SelfExecAction::Eval {
                        source,
                        print,
                        input_type,
                        consumed,
                    }),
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
            "--env-file" | "--env-file-if-exists" => {
                let optional = arg == "--env-file-if-exists";
                let path = args
                    .get(index + 1)
                    .ok_or_else(|| format!("missing argument for {arg}"))?
                    .clone();
                env_files.push(EnvFile { path, optional });
                index += 2;
            }
            _ => {
                if let Some(source) = arg.strip_prefix("--eval=") {
                    let consumed =
                        u8::try_from(index + 1).map_err(|_| "too many runtime flags".to_owned())?;
                    return Ok((
                        Some(SelfExecAction::Eval {
                            source: source.to_owned(),
                            print: false,
                            input_type,
                            consumed,
                        }),
                        env_files,
                    ));
                }
                if let Some(source) = arg.strip_prefix("--print=") {
                    let consumed =
                        u8::try_from(index + 1).map_err(|_| "too many runtime flags".to_owned())?;
                    return Ok((
                        Some(SelfExecAction::Eval {
                            source: source.to_owned(),
                            print: true,
                            input_type,
                            consumed,
                        }),
                        env_files,
                    ));
                }
                if let Some(value) = arg.strip_prefix("--input-type=") {
                    input_type = Some(parse_eval_mode(value)?);
                    index += 1;
                } else if let Some(path) = arg.strip_prefix("--env-file=") {
                    env_files.push(EnvFile {
                        path: path.to_owned(),
                        optional: false,
                    });
                    index += 1;
                } else if let Some(path) = arg.strip_prefix("--env-file-if-exists=") {
                    env_files.push(EnvFile {
                        path: path.to_owned(),
                        optional: true,
                    });
                    index += 1;
                } else {
                    break;
                }
            }
        }
    }

    Ok((None, env_files))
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

struct ScriptArgument {
    /// The resolved script file the runtime executes as the main module.
    path: PathBuf,
    /// The script path as Node exposes it at `process.argv[1]`.
    label: String,
    /// Leading OS arguments consumed from `process.argv`: 1 for `app script`,
    /// 2 for `app -- script`.
    consumed: u8,
}

/// Resolves the first OS argument as a JavaScript script target, matching
/// Node's `node script.js` and `node -- script.js` file-as-script behavior.
///
/// Direct invocation only recognizes payload scripts (`/app/...`) so ordinary
/// app arguments such as host `.js` files stay arguments. A self-spawn marked
/// by `child_process` through `SELF_SCRIPT_ENV` may also name a host file.
fn script_argument(fs: &ModuleFs, self_script: bool) -> Option<ScriptArgument> {
    let mut arguments = std::env::args_os().skip(1);
    let first = arguments.next()?;
    let (argument, consumed) = if first.to_str() == Some("--") {
        (arguments.next()?, 2)
    } else {
        (first, 1)
    };
    let argument = argument.to_str()?;
    if argument.is_empty() || (consumed == 1 && argument.starts_with('-')) {
        return None;
    }
    let base = payload_script_path(argument).or_else(|| {
        if !self_script {
            return None;
        }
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

/// Normalizes Windows spellings of payload paths (`C:\app\...`, `\app\...`)
/// to the POSIX `/app/...` namespace, like the payload executable staging path.
#[cfg(any(windows, test))]
fn payload_script_path(argument: &str) -> Option<PathBuf> {
    thinpack_vfs::normalize_windows_payload_path(argument, true).map(PathBuf::from)
}

pub(crate) fn warm_from_executable(path: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    let pack = thinpack_pack::read_from_executable(path)?
        .ok_or_else(|| format!("{} is not a packed executable", path.display()))?;
    warm(&Arc::new(pack))
}

pub(crate) fn warm(pack: &Arc<Pack>) -> Result<usize, Box<dyn std::error::Error>> {
    validate_pack(pack)?;
    crate::cache::prepare_bytecode_cache();
    let input = Main::File(PathBuf::from(&pack.manifest.entry));
    let (fs, assets) = packed_parts(pack)?;
    let mut scripts = Vec::new();
    let mut modules = Vec::new();
    for file in &pack.manifest.files {
        let path = PathBuf::from(&file.path);
        if !thinpack_resolve::is_javascript(&path) {
            continue;
        }
        let contents = pack.slice_of(file).ok_or_else(|| {
            thinpack_pack::Error::Invalid(format!("{}: cannot read payload contents", file.path))
        })?;
        let Ok(source) = std::str::from_utf8(contents.as_ref()) else {
            continue;
        };
        if thinpack_loader::is_esm(&path, &fs) {
            modules.push(path);
        } else if let Some(script) = thinpack_loader::commonjs_script(&path, source) {
            scripts.push(script);
        }
    }

    let compiled = scripts.len() + modules.len();
    event_loop(false)?.block_on(async move {
        let mut runtime = isolate_runtime(input, &fs, assets, false, false, None, None)?;
        for (name, source) in scripts {
            runtime.execute_script(&name, &source)?;
        }
        for path in modules {
            runtime.precompile_esm(&path)?;
        }
        Ok::<(), Error>(())
    })?;
    Ok(compiled)
}

fn prepare_run(fs: &ModuleFs, assets: &Assets) {
    crate::cache::prepare_bytecode_cache();
    #[cfg(feature = "node-worker-threads")]
    if registry::selected("worker_threads") {
        let worker_fs = fs.clone();
        let worker_assets = assets.clone();
        thinpack_core::worker::install_boot(move |spec| {
            run_worker(spec, worker_fs.clone(), worker_assets.clone())
        });
    }
    #[cfg(not(feature = "node-worker-threads"))]
    let _ = (fs, assets);
}

pub(crate) fn run(
    input: Main,
    fs: ModuleFs,
    assets: Assets,
    invocation: Option<Invocation>,
) -> Result<(), Box<dyn std::error::Error>> {
    prepare_run(&fs, &assets);
    let entry = match &input {
        Main::File(path) => Some((path.clone(), thinpack_loader::is_esm(path, &fs))),
        Main::Eval(_) | Main::WorkerEval(_) => None,
    };
    event_loop(registry::needs_io())?.block_on(async move {
        let mut runtime = isolate_runtime(input, &fs, assets, true, true, invocation, None)?;
        execute(&mut runtime, entry).await
    })?;
    Ok(())
}

fn run_eval_module(
    source: &str,
    fs: ModuleFs,
    assets: Assets,
    invocation: Option<Invocation>,
) -> Result<(), Box<dyn std::error::Error>> {
    prepare_run(&fs, &assets);
    let source = source.to_owned();
    event_loop(registry::needs_io())?.block_on(async move {
        let mut runtime = isolate_runtime(
            Main::Eval(source.clone()),
            &fs,
            assets,
            true,
            true,
            invocation,
            None,
        )?;
        let specifier = eval_module_specifier();
        runtime.run_esm_source(&specifier, &source).await?;
        runtime.execute_script("<finish>", "__thinpack_finish()")?;
        Ok::<(), Error>(())
    })?;
    Ok(())
}

fn event_loop(enable_io: bool) -> Result<tokio::runtime::Runtime, std::io::Error> {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    builder.enable_time();
    #[cfg(any(
        feature = "node-net",
        feature = "node-dgram",
        feature = "node-dns",
        feature = "node-tls",
        feature = "node-http2",
        feature = "node-child-process",
        feature = "node-cluster",
    ))]
    if enable_io {
        builder.enable_io();
    }
    #[cfg(not(any(
        feature = "node-net",
        feature = "node-dgram",
        feature = "node-dns",
        feature = "node-tls",
        feature = "node-http2",
        feature = "node-child-process",
        feature = "node-cluster",
    )))]
    let _ = enable_io;
    builder.build()
}

fn isolate_runtime(
    input: Main,
    fs: &ModuleFs,
    assets: Assets,
    is_main: bool,
    allow_hooks: bool,
    invocation: Option<Invocation>,
    worker: Option<WorkerContext>,
) -> Result<Runtime, Error> {
    let files = payload_files(fs);
    let (extensions, builtins, loader) = isolate_parts(input, fs, &assets, allow_hooks);
    Runtime::with_state_init(extensions, builtins, loader.clone(), move |state| {
        state.put(assets);
        state.put(IsMainIsolate(is_main));
        state.put(loader);
        if let Some(files) = files {
            state.put(files);
        }
        if let Some(invocation) = invocation {
            state.put(invocation);
        }
        if let Some(worker) = worker {
            state.put(worker);
        }
    })
}

async fn execute(
    runtime: &mut Runtime,
    entry: Option<(PathBuf, bool)>,
) -> Result<(), thinpack_core::Error> {
    if let Some((path, true)) = entry {
        runtime.run_esm_file(&path).await?;
    } else {
        thinpack_loader::run(runtime)?;
        runtime.run_event_loop().await?;
    }
    runtime.execute_script("<finish>", "__thinpack_finish()")?;
    Ok(())
}

type RuntimeParts = (
    Vec<thinpack_engine::Extension>,
    BuiltinSources,
    Rc<thinpack_loader::EsmLoader>,
);

fn payload_files(fs: &ModuleFs) -> Option<thinpack_core::VirtualFilesRef> {
    match fs {
        ModuleFs::Host => None,
        ModuleFs::Packed(vfs) => Some(vfs.clone()),
    }
}

fn isolate_parts(main: Main, fs: &ModuleFs, assets: &Assets, allow_hooks: bool) -> RuntimeParts {
    let isolate = IsolateInputs::new(payload_files(fs));
    let mut extensions = vec![
        thinpack_loader::init(main, fs.clone()),
        thinpack_core::io::init(),
        thinpack_node_internals::init(),
        bootstrap::init(),
    ];
    extensions.extend(registry::extensions(&isolate));
    let builtins = BuiltinSources::collect(&mut extensions);
    let loader = isolate_loader(fs, assets, allow_hooks, &builtins);
    (extensions, builtins, loader)
}

fn isolate_loader(
    fs: &ModuleFs,
    assets: &Assets,
    allow_hooks: bool,
    builtins: &BuiltinSources,
) -> Rc<thinpack_loader::EsmLoader> {
    #[cfg(feature = "node-module")]
    if allow_hooks && registry::selected("module") {
        let fs = fs.clone();
        let assets = assets.clone();
        return thinpack_loader::esm_loader_with_hooks(
            fs.clone(),
            builtins.clone(),
            Box::new(move || Ok(hook_parts(&fs, &assets))),
        );
    }
    #[cfg(not(feature = "node-module"))]
    let _ = (assets, allow_hooks);
    thinpack_loader::esm_loader(fs.clone(), builtins.clone())
}

#[cfg(feature = "node-module")]
fn hook_parts(fs: &ModuleFs, assets: &Assets) -> thinpack_loader::HookRuntimeParts {
    let (extensions, builtins, loader) =
        isolate_parts(Main::Eval(String::new()), fs, assets, false);
    thinpack_loader::HookRuntimeParts {
        extensions,
        builtins,
        assets: assets.clone(),
        loader,
    }
}

fn eval_module_specifier() -> String {
    // Node's getEvalModuleUrl names eval modules file://<cwd>/[evalN]
    // (`lib/internal/process/execution.js`); each isolate starts at 1.
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let base =
        thinpack_core::file_url(&cwd).map_or_else(|| "file:///".to_owned(), |url| url.to_string());
    if base.ends_with('/') {
        format!("{base}[eval1]")
    } else {
        format!("{base}/[eval1]")
    }
}

fn contains_keyword(source: &str, keyword: &str) -> bool {
    let bytes = source.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let mut start = 0;
    while let Some(offset) = source[start..].find(keyword) {
        let pos = start + offset;
        let end = pos + keyword.len();
        let before_ok = pos == 0 || !is_ident(bytes[pos - 1]);
        let after_ok = end == bytes.len() || !is_ident(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

/// Detects ESM syntax (`import`/`export` declarations, `import.meta`, or
/// top-level `await`) by probing `QuickJS`'s own compile-only parser: valid CJS
/// wrapper syntax stays `CommonJS`, and syntax that only parses as a module runs
/// as ESM.
fn is_esm_source(source: &str) -> bool {
    use std::borrow::Cow;
    use std::ffi::CString;
    use thinpack_engine::rquickjs::qjs;

    struct RawContext {
        rt: *mut qjs::JSRuntime,
        ctx: *mut qjs::JSContext,
    }
    impl Drop for RawContext {
        fn drop(&mut self) {
            // SAFETY: `ctx` belongs to `rt` and both are uniquely owned here.
            unsafe {
                if !self.ctx.is_null() {
                    qjs::JS_FreeContext(self.ctx);
                }
                if !self.rt.is_null() {
                    qjs::JS_FreeRuntime(self.rt);
                }
            }
        }
    }

    if !contains_keyword(source, "import")
        && !contains_keyword(source, "export")
        && !contains_keyword(source, "await")
    {
        return false;
    }
    let stripped = source
        .strip_prefix("#!")
        .map_or(Cow::Borrowed(source), |rest| {
            Cow::Owned(format!("//{rest}"))
        });
    let wrapped =
        format!("(function (exports, require, module, __filename, __dirname) {{{stripped}\n}})");
    let (Ok(cjs), Ok(esm)) = (CString::new(wrapped), CString::new(stripped.as_ref())) else {
        return false;
    };

    // SAFETY: mirrors QuickJS-NG's `JS_DetectModule` with an isolated raw
    // runtime/context for compile-only parsing; `RawContext` frees both on drop.
    unsafe {
        let rt = qjs::JS_NewRuntime();
        if rt.is_null() {
            return false;
        }
        let ctx = qjs::JS_NewContextRaw(rt);
        let guard = RawContext { rt, ctx };
        if guard.ctx.is_null() {
            return false;
        }
        if qjs::JS_AddIntrinsicEval(guard.ctx) < 0 {
            return false;
        }
        qjs::JS_AddIntrinsicRegExpCompiler(guard.ctx);

        let (Ok(cjs_len), Ok(esm_len)) = (
            qjs::size_t::try_from(cjs.as_bytes().len()),
            qjs::size_t::try_from(esm.as_bytes().len()),
        ) else {
            return false;
        };
        let filename = c"[worker eval]";
        let cjs_flags = (qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY).cast_signed();
        let cjs_val = qjs::JS_Eval(
            guard.ctx,
            cjs.as_ptr(),
            cjs_len,
            filename.as_ptr(),
            cjs_flags,
        );
        let cjs_failed = qjs::JS_IsException(cjs_val);
        qjs::JS_FreeValue(guard.ctx, cjs_val);
        if !cjs_failed {
            return false;
        }
        qjs::JS_FreeValue(guard.ctx, qjs::JS_GetException(guard.ctx));

        let esm_flags = (qjs::JS_EVAL_TYPE_MODULE | qjs::JS_EVAL_FLAG_COMPILE_ONLY).cast_signed();
        let esm_val = qjs::JS_Eval(
            guard.ctx,
            esm.as_ptr(),
            esm_len,
            filename.as_ptr(),
            esm_flags,
        );
        if !qjs::JS_IsException(esm_val) {
            qjs::JS_FreeValue(guard.ctx, esm_val);
            return true;
        }
        qjs::JS_FreeValue(guard.ctx, esm_val);
        let exc = qjs::JS_GetException(guard.ctx);
        let mut len: qjs::size_t = 0;
        let msg_ptr = qjs::JS_ToCStringLen2(guard.ctx, &raw mut len, exc, false);
        let is_esm = if msg_ptr.is_null() {
            false
        } else {
            let detected = usize::try_from(len).is_ok_and(|byte_len| {
                let bytes = std::slice::from_raw_parts(msg_ptr.cast::<u8>(), byte_len);
                std::str::from_utf8(bytes)
                    .is_ok_and(|msg| msg.contains("ReferenceError: could not load module"))
            });
            qjs::JS_FreeCString(guard.ctx, msg_ptr);
            detected
        };
        qjs::JS_FreeValue(guard.ctx, exc);
        is_esm
    }
}

#[cfg(feature = "node-worker-threads")]
fn run_worker(
    spec: thinpack_core::worker::WorkerSpec,
    fs: ModuleFs,
    assets: Assets,
) -> Result<(), Error> {
    let (entry, context) = spec.into_parts();
    let (input, entry, module_eval) = match entry {
        WorkerEntry::File(path) => {
            let esm = thinpack_loader::is_esm(&path, &fs);
            (Main::File(path.clone()), Some((path, esm)), None)
        }
        WorkerEntry::Eval(source) => (Main::WorkerEval(source), None, None),
        WorkerEntry::ModuleEval(source) => (Main::WorkerEval(source.clone()), None, Some(source)),
        WorkerEntry::AutoEval(source) => {
            if is_esm_source(&source) {
                (Main::WorkerEval(source.clone()), None, Some(source))
            } else {
                (Main::WorkerEval(source), None, None)
            }
        }
    };

    event_loop(registry::needs_io())?.block_on(async move {
        let mut runtime = isolate_runtime(input, &fs, assets, false, true, None, Some(context))?;
        if let Some(source) = module_eval {
            let specifier = eval_module_specifier();
            runtime.run_esm_source(&specifier, &source).await?;
            runtime.execute_script("<finish>", "__thinpack_finish()")?;
            Ok(())
        } else {
            execute(&mut runtime, entry).await
        }
    })
}

fn packed_parts(pack: &Arc<Pack>) -> Result<(ModuleFs, Assets), thinpack_pack::Error> {
    let assets = Assets::from_pack(Arc::clone(pack))?;
    let fs = ModuleFs::Packed(Arc::new(Vfs::from_shared(Arc::clone(pack))?));
    Ok((fs, assets))
}

#[cfg(test)]
mod tests {
    use super::{
        EnvFile, EvalMode, SelfExecAction, collect_env_file_flags, is_esm_source, load_env_files,
        parse_dotenv, parse_self_exec_args, tokenize_node_options,
    };

    #[test]
    fn tokenizes_node_options_with_quotes_and_escapes() {
        let tokens = tokenize_node_options(
            r#"--no-warnings  --env-file="/tmp/my dir/.env"  "--env-file-if-exists=/tmp/a\"b.env" -- --env-file=ignored"#,
        );
        assert_eq!(
            tokens,
            vec![
                "--no-warnings",
                "--env-file=/tmp/my dir/.env",
                r#"--env-file-if-exists=/tmp/a"b.env"#,
            ]
        );
    }

    #[test]
    fn collects_env_file_flags_and_ignores_unrelated_options() {
        let args: Vec<String> = [
            "--max-old-space-size=4096",
            "--env-file=.env",
            "--env-file",
            "second.env",
            "--env-file-if-exists=opt.env",
            "--env-file-if-exists",
            "opt2.env",
            "--",
            "--env-file=after-sep.env",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let mut files = Vec::new();
        collect_env_file_flags(&args, &mut files);
        assert_eq!(
            files,
            vec![
                EnvFile {
                    path: ".env".to_owned(),
                    optional: false,
                },
                EnvFile {
                    path: "second.env".to_owned(),
                    optional: false,
                },
                EnvFile {
                    path: "opt.env".to_owned(),
                    optional: true,
                },
                EnvFile {
                    path: "opt2.env".to_owned(),
                    optional: true,
                },
            ]
        );
    }

    #[test]
    fn parses_dotenv_matching_node_rules() {
        let content = "\
# comment\r\n\
  # indented\n\
SIMPLE=hello\n\
SPACED =  trimmed value  \n\
export EXPORTED=yes\n\
export=literal-key\n\
SINGLE='a # b\\nc'\n\
DOUBLE=\"a\\nb\\rc\\td\\\"e\\\\f\"\n\
MULTI=\"line1\nline2\"\n\
INLINE=foo # trailing\n\
INLINE_TIGHT=foo#bar\n\
EMPTY=\n\
EQ=a=b=c\n\
INVALID_NO_EQ\n\
UNCLOSED=\"raw # comment\n\
";
        assert_eq!(
            parse_dotenv(content),
            vec![
                ("SIMPLE".to_owned(), "hello".to_owned()),
                ("SPACED".to_owned(), "trimmed value".to_owned()),
                ("EXPORTED".to_owned(), "yes".to_owned()),
                ("export".to_owned(), "literal-key".to_owned()),
                ("SINGLE".to_owned(), r"a # b\nc".to_owned()),
                ("DOUBLE".to_owned(), "a\nb\rc\td\"e\\f".to_owned()),
                ("MULTI".to_owned(), "line1\nline2".to_owned()),
                ("INLINE".to_owned(), "foo".to_owned()),
                ("INLINE_TIGHT".to_owned(), "foo".to_owned()),
                ("EMPTY".to_owned(), String::new()),
                ("EQ".to_owned(), "a=b=c".to_owned()),
                ("UNCLOSED".to_owned(), "\"raw".to_owned()),
            ]
        );
    }

    #[test]
    fn loads_env_files_without_overwriting_existing_vars() {
        let dir = std::env::temp_dir().join(format!("thinpack-dotenv-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).expect("temp dir");
        let path = dir.join(".env");
        let existing = "THINPACK_DOTENV_TEST_EXISTING";
        let fresh = "THINPACK_DOTENV_TEST_FRESH";
        std::fs::write(&path, format!("{existing}=from_file\n{fresh}=from_file\n"))
            .expect("write env file");

        // SAFETY: unique variable names scoped to this unit test.
        unsafe {
            std::env::set_var(existing, "keep");
            std::env::remove_var(fresh);
        }

        let missing = dir.join("missing.env");
        let optional_missing = EnvFile {
            path: missing.to_string_lossy().into_owned(),
            optional: true,
        };
        load_env_files(&[optional_missing]).expect("optional missing succeeds");

        let required_missing = EnvFile {
            path: missing.to_string_lossy().into_owned(),
            optional: false,
        };
        assert!(load_env_files(&[required_missing]).is_err());

        let present = EnvFile {
            path: path.to_string_lossy().into_owned(),
            optional: false,
        };
        load_env_files(&[present]).expect("load existing env file");
        assert_eq!(std::env::var(existing).as_deref(), Ok("keep"));
        assert_eq!(std::env::var(fresh).as_deref(), Ok("from_file"));

        // SAFETY: clean up unique variable names scoped to this unit test.
        unsafe {
            std::env::remove_var(existing);
            std::env::remove_var(fresh);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn parses_self_exec_flags_without_stealing_script_args() {
        assert_eq!(
            parse_self_exec_args(&owned(&["-v"])),
            Ok((Some(SelfExecAction::Version), vec![]))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["--version"])),
            Ok((Some(SelfExecAction::Version), vec![]))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["-e", "1 + 2", "arg"])),
            Ok((
                Some(SelfExecAction::Eval {
                    source: "1 + 2".to_owned(),
                    print: false,
                    input_type: None,
                    consumed: 2,
                }),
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
            Ok((
                Some(SelfExecAction::Eval {
                    source: "export {}".to_owned(),
                    print: false,
                    input_type: Some(EvalMode::Module),
                    consumed: 4,
                }),
                vec![EnvFile {
                    path: ".env".to_owned(),
                    optional: false,
                }],
            ))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["--input-type", "commonjs", "--print=2 * 3"])),
            Ok((
                Some(SelfExecAction::Eval {
                    source: "2 * 3".to_owned(),
                    print: true,
                    input_type: Some(EvalMode::CommonJs),
                    consumed: 3,
                }),
                vec![],
            ))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["-p", "42"])),
            Ok((
                Some(SelfExecAction::Eval {
                    source: "42".to_owned(),
                    print: true,
                    input_type: None,
                    consumed: 2,
                }),
                vec![],
            ))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["--", "-v"])),
            Ok((None, vec![]))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["./sub.cjs", "-v"])),
            Ok((None, vec![]))
        );
        assert_eq!(
            parse_self_exec_args(&owned(&["--require", "child-owned"])),
            Ok((None, vec![]))
        );
        assert!(parse_self_exec_args(&owned(&["-e"])).is_err());
        assert!(parse_self_exec_args(&owned(&["--input-type=yaml", "-e", "1"])).is_err());
    }

    #[test]
    fn detects_esm_syntax_in_eval_sources() {
        assert!(!is_esm_source("const x = require('node:path');"));
        assert!(!is_esm_source("import('node:path').then(console.log);"));
        assert!(!is_esm_source(
            "(async () => { await Promise.resolve(1); })();"
        ));
        assert!(!is_esm_source("const s = \"import x from 'y'\";"));
        assert!(!is_esm_source(
            "/* import 'node:fs' */ const r = /export default/;"
        ));
        assert!(!is_esm_source("const await = 7; const o = { import: 1 };"));
        assert!(!is_esm_source("const x = 1; // trailing comment"));
        assert!(!is_esm_source("import {;"));

        assert!(is_esm_source(
            "import { parentPort } from 'node:worker_threads';"
        ));
        assert!(is_esm_source("export const answer = 42;"));
        assert!(is_esm_source("console.log(import.meta.url);"));
        assert!(is_esm_source("function f() { return import.meta.url; }"));
        assert!(is_esm_source("const value = await Promise.resolve(42);"));
        assert!(is_esm_source("for await (const item of [1, 2]) {}"));
        assert!(is_esm_source("await import('node:path');"));
        assert!(is_esm_source("#!/usr/bin/env node\nimport 'node:fs';"));
    }
}
