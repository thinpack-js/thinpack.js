mod id_counter;
mod error;
mod spawn;
mod table;

use std::{cell::RefCell, rc::Rc, sync::Arc};
use deno_error::JsErrorBox;
use rquickjs::{Ctx, Exception, Function, Object, TypedArray, function::Func};
use crate::{OpDecl, OpState, SharedState, Extension, op2};
pub use error::ChildError;
use spawn::{Spawn, Stdio, run_to_completion};
pub(crate) use table::ChildTable;
use table::Stream;

fn error(ctx: &Ctx<'_>, error: ChildError) -> rquickjs::Error {
    Exception::throw_message(ctx, &error.to_wire())
}

pub fn install<'js>(ctx: &Ctx<'js>, state: SharedState) -> rquickjs::Result<()> {
    let core: Object = ctx.eval("__thinpack")?;
    let ops: Object = core.get("ops")?;
    let table = state.borrow().children.clone();
    let children = table.clone();
    ops.set("op_child_spawn", Func::from(move |ctx: Ctx<'_>, args: String, env: String, cwd: String, stdio: String, ipc: i32| {
        if ipc >= 0 {return Err(Exception::throw_message(&ctx, "prototype: IPC is not supported"));}
        let request = Spawn::parse(&args, &env, &cwd).map_err(|e|error(&ctx,e))?;
        let stdio = Stdio::parse(&stdio).map_err(|e|error(&ctx,e))?;
        let child = spawn::spawn(&children, &request, stdio, None).map_err(|e|error(&ctx,e))?;
        Ok(format!("{}\0{}\0-1\0-1", child.id, child.pid))
    }))?;
    ops.set("op_child_spawn_sync", Function::new(ctx.clone(), spawn_sync)?)?;
    let children = table.clone();
    ops.set("op_child_kill", Func::from(move |ctx: Ctx<'_>, id: u32, signal: i32| {
        table::kill_in_table(&children,id,signal).map_err(|e|error(&ctx,e))
    }))
}

extension!(ops, ops = [op_child_read, op_child_write, op_child_close_stdin, op_child_wait]);
pub(super) const ASYNC_OPS: &Extension = &ops::EXTENSION;

fn wire_error(error: ChildError) -> JsErrorBox {
    JsErrorBox::generic(error.to_wire())
}

#[op2(async(lazy), fast)]
#[buffer]
async fn op_child_read(state: Rc<RefCell<OpState>>, id: u32, which: u32) -> Result<Box<[u8]>, JsErrorBox> {
    let children = state.borrow().children.clone();
    let stream = if which == 1 { Stream::Stdout } else { Stream::Stderr };
    table::read(&children, id, stream).await.map_err(wire_error)
}

#[op2(async(lazy), fast)]
async fn op_child_write(state: Rc<RefCell<OpState>>, id: u32, #[buffer(copy)] data: Vec<u8>) -> Result<u32, JsErrorBox> {
    let children = state.borrow().children.clone();
    table::write(&children, id, &data).await.map_err(wire_error)
}

#[op2(async(lazy), fast)]
async fn op_child_close_stdin(state: Rc<RefCell<OpState>>, id: u32) -> Result<(), JsErrorBox> {
    let children = state.borrow().children.clone();
    table::close_stdin(&children, id).await.map_err(wire_error)
}

#[op2(async(lazy), fast)]
#[string]
async fn op_child_wait(state: Rc<RefCell<OpState>>, id: u32) -> Result<String, JsErrorBox> {
    let children = state.borrow().children.clone();
    table::wait(&children, id).await.map(|exit| exit.to_wire()).map_err(wire_error)
}

fn spawn_sync<'js>(ctx: Ctx<'js>, argv: String, env: String, cwd: String, stdio: String, input: TypedArray<'js,u8>) -> rquickjs::Result<TypedArray<'js,u8>> {
    let input=unsafe{input.as_bytes()}.ok_or_else(||Exception::throw_type(&ctx,"detached buffer"))?.to_vec();
    let request = Spawn::parse(&argv, &env, &cwd).map_err(|e|error(&ctx,e))?;
    let stdio = Stdio::parse(&stdio).map_err(|e|error(&ctx,e))?;
    let completed = run_to_completion(&request, stdio, input).map_err(|e|error(&ctx,e))?;
    let mut payload = Vec::with_capacity(20 + completed.stdout.len() + completed.stderr.len());
    payload.extend_from_slice(&completed.exited.code.unwrap_or(-1).to_le_bytes());
    payload.extend_from_slice(&completed.exited.signal.to_le_bytes());
    payload.extend_from_slice(&completed.pid.to_le_bytes());
    payload.extend_from_slice(&(completed.stdout.len() as u32).to_le_bytes());
    payload.extend_from_slice(&(completed.stderr.len() as u32).to_le_bytes());
    payload.extend_from_slice(&completed.stdout);
    payload.extend_from_slice(&completed.stderr);
    TypedArray::new(ctx,payload)
}
