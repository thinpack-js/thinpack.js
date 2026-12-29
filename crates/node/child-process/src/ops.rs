use std::path::{Component, Path, PathBuf};

use thinpack_child::{ChildError, Spawn, Stdio, run_to_completion};
use thinpack_core::internal_env::StartupIntent;
use thinpack_ops::{OpDecl, OpState, OpValue, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_child_spawn(),
    op_child_spawn_sync(),
    op_child_resolve_entry(),
];

/// Resolves a `fork` module path against `cwd` (or the current directory)
/// with Node's lexical normalization, without touching the file system.
///
/// A packed payload is rooted at the POSIX `/__thinpack__` path on every
/// platform. Win32 path resolution would rebase `/__thinpack__/worker.cjs` onto
/// the current drive (`C:\__thinpack__\worker.cjs`), which the virtual file
/// system never holds, so payload paths keep their POSIX spelling.
#[op2]
#[string]
fn op_child_resolve_entry(#[string] entry: &str, #[string] cwd: &str, packed: bool) -> String {
    let resolved = resolve_entry(entry, cwd, packed);
    if thinpack_core::trace::is_enabled() {
        let path = Path::new(&resolved);
        if path.is_file() {
            thinpack_core::trace::record_module(path);
        }
    }
    resolved
}

fn resolve_entry(entry: &str, cwd: &str, packed: bool) -> String {
    if packed && entry.starts_with('/') {
        let normalized = normalize_posix(entry);
        if thinpack_vfs::is_virtual_path(&normalized) {
            return normalized;
        }
    }
    let current = std::env::current_dir().unwrap_or_default();
    let base = if cwd.is_empty() {
        normalize(&current)
    } else {
        resolve_against(&current, Path::new(cwd))
    };
    let resolved = resolve_against(&base, Path::new(entry));
    resolved.to_string_lossy().into_owned()
}

fn normalize_posix(path: &str) -> String {
    let mut segments = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    let mut normalized = String::with_capacity(path.len());
    for segment in segments {
        normalized.push('/');
        normalized.push_str(segment);
    }
    if normalized.is_empty() {
        normalized.push('/');
    }
    normalized
}

fn resolve_against(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize(path)
    } else {
        normalize(&base.join(path))
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => result.push(prefix.as_os_str()),
            Component::RootDir => result.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !result.pop() && !result.has_root() {
                    result.push(component.as_os_str());
                }
            }
            Component::Normal(part) => result.push(part),
        }
    }
    result
}

fn trace_spawn_executable(program: Option<&str>, cwd: &str) {
    let Some(program) = program else {
        return;
    };
    if !program.contains('/') && !program.contains('\\') {
        return;
    }
    let path = Path::new(program);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else if !cwd.is_empty() {
        Path::new(cwd).join(path)
    } else {
        path.to_path_buf()
    };
    if !resolved.is_file() {
        return;
    }
    if std::env::current_exe()
        .ok()
        .and_then(|exe| std::fs::canonicalize(exe).ok())
        .zip(std::fs::canonicalize(&resolved).ok())
        .is_some_and(|(exe, target)| exe == target)
    {
        return;
    }
    thinpack_core::trace::record_asset(&resolved);
}

/// Spawns the child and returns `[id, pid, channel, fd]`.
///
/// `channel` and `fd` are `-1` when the stdio array has no IPC slot.
#[expect(
    clippy::too_many_arguments,
    reason = "op2 binds JS spawn arguments positionally without extra wrapper object allocation"
)]
#[op2]
fn op_child_spawn(
    state: &OpState,
    #[serde] argv: Vec<String>,
    #[serde] env: Option<Vec<String>>,
    #[string] cwd: &str,
    #[string] stdio: &str,
    ipc: i32,
    #[string] serialization: &str,
    verbatim: bool,
    #[serde] intent: Option<StartupIntent>,
) -> Result<OpValue, ChildError> {
    let traced_program = thinpack_core::trace::is_enabled()
        .then(|| argv.first().cloned())
        .flatten();
    let request = Spawn::parse(argv, env, cwd)?
        .with_windows_verbatim_arguments(verbatim)
        .with_startup_intent(intent);
    let stdio = Stdio::parse(stdio)?;
    if ipc < 0 {
        let spawned = thinpack_child::spawn(state, &request, &stdio, None)?;
        trace_spawn_executable(traced_program.as_deref(), cwd);
        return Ok(OpValue::Array(vec![
            OpValue::Number(f64::from(spawned.id)),
            OpValue::Number(f64::from(spawned.pid)),
            OpValue::Number(-1.0),
            OpValue::Number(-1.0),
        ]));
    }
    let spawned =
        thinpack_child::channel::spawn_with_channel(state, request, &stdio, ipc, serialization)?;
    trace_spawn_executable(traced_program.as_deref(), cwd);
    Ok(OpValue::Array(vec![
        OpValue::Number(f64::from(spawned.spawned.id)),
        OpValue::Number(f64::from(spawned.spawned.pid)),
        OpValue::Number(f64::from(spawned.channel)),
        OpValue::Number(f64::from(spawned.fd)),
    ]))
}

/// Runs a child to completion and returns `[code, signal, pid, stdout, stderr, extra]`,
/// where `extra` pairs each captured extra pipe's descriptor number with its bytes.
#[expect(
    clippy::too_many_arguments,
    reason = "op2 binds JS spawnSync arguments positionally without extra wrapper object allocation"
)]
#[op2]
fn op_child_spawn_sync(
    state: &OpState,
    #[serde] argv: Vec<String>,
    #[serde] env: Option<Vec<String>>,
    #[string] cwd: &str,
    #[string] stdio: &str,
    #[buffer(copy)] input: Vec<u8>,
    verbatim: bool,
    #[serde] intent: Option<StartupIntent>,
) -> Result<OpValue, ChildError> {
    let traced_program = thinpack_core::trace::is_enabled()
        .then(|| argv.first().cloned())
        .flatten();
    let request = Spawn::parse(argv, env, cwd)?
        .with_windows_verbatim_arguments(verbatim)
        .with_startup_intent(intent);
    let stdio = Stdio::parse(stdio)?;
    let completed = run_to_completion(state, &request, &stdio, input)?;
    trace_spawn_executable(traced_program.as_deref(), cwd);
    let extra = completed
        .extra
        .into_iter()
        .map(|(slot, bytes)| {
            OpValue::Array(vec![
                OpValue::Number(f64::from(slot)),
                OpValue::Bytes(bytes),
            ])
        })
        .collect();

    Ok(OpValue::Array(vec![
        OpValue::Number(f64::from(completed.exited.code.unwrap_or(-1))),
        OpValue::Number(f64::from(completed.exited.signal)),
        OpValue::Number(f64::from(completed.pid)),
        OpValue::Bytes(completed.stdout),
        OpValue::Bytes(completed.stderr),
        OpValue::Array(extra),
    ]))
}

#[cfg(test)]
mod tests {
    use super::resolve_entry;

    #[test]
    fn resolve_entry_preserves_virtual_root_without_intercepting_app() {
        assert_eq!(
            resolve_entry("/__thinpack__/sub/../worker.cjs", "", true),
            "/__thinpack__/worker.cjs"
        );
        assert_eq!(resolve_entry("/__thinpack__", "", true), "/__thinpack__");
        assert!(thinpack_vfs::is_virtual_path("/__thinpack__/worker.cjs"));
        assert!(!thinpack_vfs::is_virtual_path("/app/worker.cjs"));
    }
}
