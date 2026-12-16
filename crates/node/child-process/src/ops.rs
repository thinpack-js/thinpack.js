use std::path::{Component, Path, PathBuf};

use thinpack_child::{ChildError, Spawn, Stdio, run_to_completion};
use thinpack_ops::{OpDecl, OpState, OpValue, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_child_spawn(),
    op_child_spawn_sync(),
    op_child_resolve_entry(),
];

/// Resolves a `fork` module path against `cwd` (or the current directory)
/// with Node's lexical normalization, without touching the file system.
#[op2]
#[string]
fn op_child_resolve_entry(#[string] entry: &str, #[string] cwd: &str) -> String {
    let current = std::env::current_dir().unwrap_or_default();
    let base = if cwd.is_empty() {
        normalize(&current)
    } else {
        resolve_against(&current, Path::new(cwd))
    };
    let resolved = resolve_against(&base, Path::new(entry));
    resolved.to_string_lossy().into_owned()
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

/// Spawns the child and returns `[id, pid, channel, fd]`.
///
/// `channel` and `fd` are `-1` when the stdio array has no IPC slot.
#[op2]
fn op_child_spawn(
    state: &OpState,
    #[string] argv: &str,
    #[string] env: &str,
    #[string] cwd: &str,
    #[string] stdio: &str,
    ipc: i32,
) -> Result<OpValue, ChildError> {
    let request = Spawn::parse(argv, env, cwd)?;
    let stdio = Stdio::parse(stdio)?;
    if ipc < 0 {
        let spawned = thinpack_child::spawn(state, &request, stdio, None)?;
        return Ok(OpValue::Array(vec![
            OpValue::Number(f64::from(spawned.id)),
            OpValue::Number(f64::from(spawned.pid)),
            OpValue::Number(-1.0),
            OpValue::Number(-1.0),
        ]));
    }
    let spawned = thinpack_child::channel::spawn_with_channel(state, request, stdio, ipc)?;
    Ok(OpValue::Array(vec![
        OpValue::Number(f64::from(spawned.spawned.id)),
        OpValue::Number(f64::from(spawned.spawned.pid)),
        OpValue::Number(f64::from(spawned.channel)),
        OpValue::Number(f64::from(spawned.fd)),
    ]))
}

/// Runs a child to completion and returns `[code, signal, pid, stdout, stderr]`.
#[op2]
fn op_child_spawn_sync(
    #[string] argv: &str,
    #[string] env: &str,
    #[string] cwd: &str,
    #[string] stdio: &str,
    #[buffer(copy)] input: Vec<u8>,
) -> Result<OpValue, ChildError> {
    let request = Spawn::parse(argv, env, cwd)?;
    let stdio = Stdio::parse(stdio)?;
    let completed = run_to_completion(&request, stdio, input)?;

    Ok(OpValue::Array(vec![
        OpValue::Number(f64::from(completed.exited.code.unwrap_or(-1))),
        OpValue::Number(f64::from(completed.exited.signal)),
        OpValue::Number(f64::from(completed.pid)),
        OpValue::Bytes(completed.stdout),
        OpValue::Bytes(completed.stderr),
    ]))
}
