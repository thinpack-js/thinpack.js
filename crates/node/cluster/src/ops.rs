//! The cluster primary's spawn op.
//!
//! The worker process itself — its pid, stdio pipes, wait, kill and IPC channel — lives
//! in the shared `thinpack-child` layer. This module only adds the cluster-specific
//! environment and started id.

use thinpack_child::{ChildError, Spawn, Stdio};
use thinpack_core::uv::io_error_to_uv;
use thinpack_ops::{JsErrorBox, OpDecl, OpState, OpValue, op2};

/// The descriptor the child side of the channel is moved to before `exec`.
const CHANNEL_FD: i32 = 3;

pub(crate) const OPS: &[OpDecl] = &[
    op_cluster_spawn(),
    op_cluster_clear_env(),
    op_cluster_allocate_port(),
];

#[op2]
fn op_cluster_spawn(
    state: &OpState,
    #[serde] argv: Vec<String>,
    #[serde] env: Option<Vec<String>>,
    #[string] cwd: &str,
    silent: bool,
    worker_id: u32,
) -> Result<OpValue, ChildError> {
    let request = Spawn::parse(argv, env, cwd)?.with_env("NODE_UNIQUE_ID", worker_id);
    let stdio = if silent {
        Stdio::PIPED
    } else {
        Stdio::INHERITED
    };
    let spawned =
        thinpack_child::channel::spawn_with_channel(state, request, &stdio, CHANNEL_FD, "json")?;
    Ok(OpValue::Array(vec![
        OpValue::Number(f64::from(spawned.spawned.id)),
        OpValue::Number(f64::from(spawned.spawned.pid)),
        OpValue::Number(f64::from(spawned.channel)),
    ]))
}

#[op2(fast)]
fn op_cluster_clear_env() {
    // SAFETY: a cluster worker calls this once during startup, before user code can spawn
    // children. These variables belong to the worker bootstrap and are not read afterward.
    unsafe {
        std::env::remove_var("NODE_UNIQUE_ID");
        std::env::remove_var("NODE_CHANNEL_FD");
        std::env::remove_var("NODE_CHANNEL_PORT");
        std::env::remove_var("NODE_CHANNEL_SERIALIZATION_MODE");
    }
}

#[op2(fast)]
fn op_cluster_allocate_port(#[string] host: &str) -> Result<u16, JsErrorBox> {
    let uv_error = |error: std::io::Error| JsErrorBox::coded(io_error_to_uv(&error), error);
    let bind = |host: &str| std::net::TcpListener::bind((host, 0));
    let listener = if host.is_empty() {
        bind("::").or_else(|_| bind("0.0.0.0")).map_err(uv_error)?
    } else {
        bind(host).map_err(uv_error)?
    };
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(uv_error)
}
