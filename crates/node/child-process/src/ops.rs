use thinpack_child::{ChildError, Spawn, Stdio, run_to_completion};
use thinpack_ops::{OpDecl, OpState, OpValue, op2};

pub(crate) const OPS: &[OpDecl] = &[op_child_spawn(), op_child_spawn_sync()];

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
