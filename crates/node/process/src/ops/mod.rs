mod platform;
mod report;
mod signals;
mod tty;

use thinpack_core::Invocation;
use thinpack_core::uv::io_error_to_uv;
use thinpack_core::worker::WorkerContext;
use thinpack_ops::{JsErrorBox, OpDecl, OpState, OpValue, op2};

use report::{op_process_report_metadata, op_process_report_write};
use signals::{op_process_signal_close, op_process_signal_open, op_process_signal_wait};

pub(crate) const OPS: &[OpDecl] = &[
    op_process_argv(),
    op_process_env(),
    op_process_env_get(),
    op_process_cwd(),
    op_process_chdir(),
    op_process_info(),
    op_process_exit(),
    op_process_set_exit_code(),
    op_process_read_env_file(),
    op_process_kill(),
    op_process_umask(),
    op_process_ids(),
    op_process_rss(),
    op_process_total_memory(),
    op_process_cpu_usage(),
    op_process_resource_usage(),
    op_process_tty_size(),
    op_process_set_raw_mode(),
    op_process_signal_open(),
    op_process_signal_wait(),
    op_process_signal_close(),
    op_process_report_metadata(),
    op_process_report_write(),
];

fn host_runtime_flag_prefix_len(args: &[String]) -> usize {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--input-type" {
            index = (index + 2).min(args.len());
            continue;
        }
        if arg.starts_with("--input-type=") {
            index += 1;
            continue;
        }
        if matches!(arg, "-e" | "--eval" | "-p" | "--print") {
            return (index + 2).min(args.len());
        }
        if arg == "-" || arg.starts_with("--eval=") || arg.starts_with("--print=") {
            return index + 1;
        }
        break;
    }
    index
}

fn resolve_exec_path(raw_argv0: &str) -> String {
    std::env::current_exe().map_or_else(
        |_| raw_argv0.to_owned(),
        |path| {
            // macOS `_NSGetExecutablePath` does not resolve symlinks; Node.js
            // (`uv_exepath`) calls `realpath` so `process.execPath` is canonical.
            #[cfg(target_os = "macos")]
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            path.to_string_lossy().into_owned()
        },
    )
}

#[op2]
#[string]
pub(crate) fn op_process_argv(state: &OpState) -> String {
    let mut arguments = std::env::args_os().map(|arg| arg.to_string_lossy().into_owned());
    let raw_argv0 = arguments.next().unwrap_or_default();
    let executable = resolve_exec_path(&raw_argv0);
    // Element 0 carries the original raw OS `argv[0]` for `process.argv0`;
    // element 1 onward is `process.argv` with the resolved executable path at
    // `process.argv[0]` (and `process.execPath`), matching Node.js semantics.
    if let Some(context) = state.try_borrow::<WorkerContext>() {
        let mut fields = vec![raw_argv0, executable];
        fields.extend(context.argv.iter().cloned());
        return fields.join("\0");
    }
    let (packed, script_argv_consumed) = state
        .try_borrow::<Invocation>()
        .map_or((false, 0), |invocation| {
            (true, usize::from(invocation.script_argv_consumed))
        });

    // Unpacked host runs (`thinpack-rt -e <code> [args]`, `-p`, `--eval=...`,
    // `--print=...`, `--input-type ...`) hide the runtime flags from
    // `process.argv`. A packed executable always has its own Invocation and
    // every OS argument belongs to the app, except the leading arguments the
    // runtime consumed for the script being executed.
    let rest: Vec<String> = arguments.skip(script_argv_consumed).collect();
    let skip = if packed {
        0
    } else {
        host_runtime_flag_prefix_len(&rest)
    };
    let fields: Vec<String> = [raw_argv0, executable]
        .into_iter()
        .chain(rest.into_iter().skip(skip))
        .collect();
    fields.join("\0")
}

#[op2]
pub(crate) fn op_process_env() -> OpValue {
    let entries = std::env::vars_os()
        .filter_map(|(key, value)| {
            let key = key.to_string_lossy().into_owned();
            if key.is_empty() || key.starts_with('=') {
                return None;
            }
            Some((key, OpValue::Text(value.to_string_lossy().into_owned())))
        })
        .collect();
    OpValue::Object(entries)
}

#[op2]
#[string]
pub(crate) fn op_process_env_get(state: &OpState, #[string] key: &str) -> Option<String> {
    if state.try_borrow::<WorkerContext>().is_some() {
        // Defer to `process.env` inside workers so isolated snapshots (including
        // Windows case-insensitivity and post-take reads) stay authoritative.
        return Some("\0worker".to_owned());
    }
    std::env::var_os(key).map(|value| value.to_string_lossy().into_owned())
}

#[op2]
#[string]
pub(crate) fn op_process_cwd() -> String {
    std::env::current_dir().map_or_default(|directory| directory.display().to_string())
}

#[op2]
pub(crate) fn op_process_chdir(#[string] path: &str) -> Result<(), JsErrorBox> {
    std::env::set_current_dir(path)
        .map_err(|error| JsErrorBox::generic(io_error_to_uv(&error).to_string()))
}

#[op2]
#[string]
pub(crate) fn op_process_info() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    // Node's names differ from `std::env::consts::OS` for two targets.
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    format!("{platform}\0{arch}\0{}", std::process::id())
}

#[op2]
pub(crate) fn op_process_exit(code: i32) {
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let _ = std::io::Write::flush(&mut std::io::stderr());
    // Node restores the terminal from its exit path; the local terminal registry
    // owns the saved mode.
    tty::reset_mode();
    thinpack_core::run_exit_hooks();
    std::process::exit(code);
}

#[op2]
pub(crate) fn op_process_set_exit_code(state: &mut OpState, code: i32) {
    state.put(thinpack_core::ProcessExitCode(Some(code)));
}

#[op2]
#[string]
pub(crate) fn op_process_read_env_file(#[string] path: &str) -> Result<String, JsErrorBox> {
    let bytes =
        std::fs::read(path).map_err(|error| JsErrorBox::coded(io_error_to_uv(&error), error))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[op2]
pub(crate) fn op_process_kill(pid: i32, signal: i32) -> Result<(), JsErrorBox> {
    thinpack_core::kill_process(pid, signal).map_err(|error| {
        // Match libuv's `uv_kill`: `OpenProcess` (and our `STILL_ACTIVE` check)
        // reports a missing or already-exited pid as `ERROR_INVALID_PARAMETER` (87).
        #[cfg(windows)]
        let uv = if error.raw_os_error() == Some(87) {
            thinpack_core::uv::UV_ESRCH
        } else {
            io_error_to_uv(&error)
        };
        #[cfg(not(windows))]
        let uv = io_error_to_uv(&error);
        JsErrorBox::coded(uv, error)
    })
}

#[op2]
pub(crate) fn op_process_umask(#[smi] mask: i32) -> i32 {
    platform::umask(mask)
}

#[op2]
pub(crate) fn op_process_ids() -> OpValue {
    platform::ids()
}

#[op2]
pub(crate) fn op_process_rss() -> u64 {
    platform::rss()
}

#[op2]
pub(crate) fn op_process_total_memory() -> u64 {
    platform::total_memory()
}

#[op2]
#[string]
pub(crate) fn op_process_cpu_usage() -> Result<String, JsErrorBox> {
    platform::cpu_usage()
}

#[op2]
pub(crate) fn op_process_resource_usage() -> Result<OpValue, JsErrorBox> {
    platform::resource_usage()
}

/// Map Node's `setRawMode` argument to the terminal mode it selects.
fn tty_mode(mode: &str) -> tty::Mode {
    match mode {
        "io" => tty::Mode::Io,
        // Node's raw mode asks the Windows console for VT input, so key presses
        // arrive as escape sequences; on Unix the two raw modes are the same.
        "raw" => tty::Mode::RawVt,
        _ => tty::Mode::Normal,
    }
}

#[op2]
#[string]
pub(crate) fn op_process_tty_size(#[smi] fd: i32) -> String {
    let (columns, rows) = tty::size(fd);
    format!("{columns}\0{rows}")
}

#[op2]
pub(crate) fn op_process_set_raw_mode(
    #[smi] fd: i32,
    #[string] mode: &str,
) -> Result<(), JsErrorBox> {
    match tty::set_mode(fd, tty_mode(mode)) {
        0 => Ok(()),
        status => Err(JsErrorBox::generic(status.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::host_runtime_flag_prefix_len;

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn strips_host_eval_print_and_input_type_flags() {
        assert_eq!(host_runtime_flag_prefix_len(&owned(&["-e", "1", "a"])), 2);
        assert_eq!(host_runtime_flag_prefix_len(&owned(&["--eval", "1"])), 2);
        assert_eq!(host_runtime_flag_prefix_len(&owned(&["-p", "1", "a"])), 2);
        assert_eq!(host_runtime_flag_prefix_len(&owned(&["--print", "1"])), 2);
        assert_eq!(host_runtime_flag_prefix_len(&owned(&["--eval=1", "a"])), 1);
        assert_eq!(host_runtime_flag_prefix_len(&owned(&["--print=1", "a"])), 1);
        assert_eq!(
            host_runtime_flag_prefix_len(&owned(&["--input-type", "module", "-e", "1", "a"])),
            4,
        );
        assert_eq!(
            host_runtime_flag_prefix_len(&owned(&["--input-type=module", "--print=1", "a"])),
            2,
        );
        assert_eq!(
            host_runtime_flag_prefix_len(&owned(&["--input-type", "module", "script.js", "a"])),
            2,
        );
        assert_eq!(
            host_runtime_flag_prefix_len(&owned(&["script.js", "-e", "foo"])),
            0,
        );
    }
}
