use std::path::PathBuf;

use thinpack_core::worker::{self, WorkerContext, WorkerEntry, WorkerSpec};
use thinpack_ops::{JsErrorBox, OpDecl, OpState, OpValue, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_worker_channel(),
    op_worker_spawn(),
    op_worker_terminate(),
    op_worker_exit(),
    op_worker_context(),
    op_worker_data(),
    op_worker_environment_data(),
    op_worker_env(),
    op_port_send(),
    op_port_take(),
    op_port_wait(),
    op_port_finish(),
    op_port_close(),
    op_broadcast_open(),
    op_broadcast_post(),
    op_broadcast_close(),
];

#[op2]
fn op_worker_channel() -> OpValue {
    let (a, b) = worker::channel();
    OpValue::Array(vec![
        OpValue::Number(f64::from(a)),
        OpValue::Number(f64::from(b)),
    ])
}

#[op2]
#[expect(
    clippy::too_many_arguments,
    reason = "the op ABI passes worker spawn fields positionally"
)]
fn op_worker_spawn(
    #[string] script: String,
    #[string] eval_source: Option<String>,
    eval_module: Option<bool>,
    #[serde] argv: Vec<String>,
    #[buffer(copy)] data: Vec<u8>,
    #[buffer(copy)] environment_data: Vec<u8>,
    #[string] env: String,
    parent_port: u32,
    parent_peer: u32,
) -> Result<u32, JsErrorBox> {
    let entry = match (eval_source, eval_module) {
        (Some(source), Some(true)) => WorkerEntry::ModuleEval(source),
        (Some(source), Some(false)) => WorkerEntry::Eval(source),
        (Some(source), None) => WorkerEntry::AutoEval(source),
        (None, _) => WorkerEntry::File(PathBuf::from(&script)),
    };
    let spec = WorkerSpec {
        entry,
        argv: std::iter::once(script).chain(argv).collect(),
        data,
        environment_data,
        env,
        parent_port,
        parent_peer,
        thread_id: worker::next_thread_id(),
    };
    worker::spawn(spec).map_err(|error| JsErrorBox::generic(error.to_string()))
}

#[op2]
fn op_worker_terminate(id: u32) {
    worker::terminate(id);
}

#[derive(thinpack_ops::serde::Serialize)]
#[serde(crate = "thinpack_ops::serde")]
struct WorkerExit {
    code: u32,
    error: Option<worker::WorkerError>,
}

#[op2(async(lazy))]
#[serde]
async fn op_worker_exit(id: u32) -> WorkerExit {
    let (code, error) = match worker::wait_outcome(id).await {
        Some(Ok(())) => (0, None),
        Some(Err(error)) => (1, Some(error)),
        None => (1, None),
    };
    WorkerExit { code, error }
}

#[op2]
fn op_worker_context(state: &OpState) -> OpValue {
    state
        .try_borrow::<WorkerContext>()
        .map_or(OpValue::Null, |context| {
            OpValue::Array(vec![
                OpValue::Number(f64::from(context.thread_id)),
                OpValue::Number(f64::from(context.port)),
                OpValue::Number(f64::from(context.peer)),
            ])
        })
}

#[op2]
#[buffer]
fn op_worker_data(state: &mut OpState) -> Vec<u8> {
    state
        .try_borrow_mut::<WorkerContext>()
        .map_or_else(Vec::new, |context| std::mem::take(&mut context.data))
}

#[op2]
#[buffer]
fn op_worker_environment_data(state: &mut OpState) -> Vec<u8> {
    state
        .try_borrow_mut::<WorkerContext>()
        .map_or_else(Vec::new, |context| {
            std::mem::take(&mut context.environment_data)
        })
}

#[op2]
#[string]
fn op_worker_env(state: &mut OpState) -> String {
    state
        .try_borrow_mut::<WorkerContext>()
        .map_or_else(String::new, |context| std::mem::take(&mut context.env))
}

#[op2]
fn op_port_send(destination: u32, #[buffer(copy)] data: Vec<u8>) {
    worker::send(destination, data);
}

#[op2]
#[buffer]
fn op_port_take(port: u32) -> Vec<u8> {
    worker::try_take(port).unwrap_or_default()
}

#[op2(async(lazy))]
#[buffer]
async fn op_port_wait(port: u32) -> Vec<u8> {
    worker::wait(port).await.unwrap_or_default()
}

#[op2]
fn op_port_finish(port: u32) {
    worker::finish(port);
}

#[op2]
fn op_port_close(port: u32) {
    worker::close(port);
}

#[op2]
fn op_broadcast_open(#[string] name: &str) -> u32 {
    worker::broadcast_open(name)
}

#[op2]
fn op_broadcast_post(source: u32, #[string] name: &str, #[buffer] data: &[u8]) {
    worker::broadcast_post(source, name, data);
}

#[op2]
fn op_broadcast_close(id: u32, #[string] name: &str) {
    worker::broadcast_close(id, name);
}
