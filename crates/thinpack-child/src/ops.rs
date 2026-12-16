use std::{cell::RefCell, rc::Rc, sync::Arc};

use thinpack_ops::{OpDecl, OpState, op2};

use crate::ChildError;
use crate::table::{self, Stream};

pub(crate) const OPS: &[OpDecl] = &[
    op_child_read(),
    op_child_write(),
    op_child_close_stdin(),
    op_child_wait(),
    op_child_kill(),
];

#[op2(async(lazy), fast)]
#[buffer]
async fn op_child_read(
    state: Rc<RefCell<OpState>>,
    id: u32,
    which: u32,
) -> Result<Vec<u8>, ChildError> {
    let table = Arc::clone(table::children(&state.borrow()));
    let stream = if which == 1 {
        Stream::Stdout
    } else {
        Stream::Stderr
    };
    table::read(&table, id, stream).await
}

#[op2(async(lazy), fast)]
async fn op_child_write(
    state: Rc<RefCell<OpState>>,
    id: u32,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<u32, ChildError> {
    let table = Arc::clone(table::children(&state.borrow()));
    table::write(&table, id, &data).await
}

#[op2(async(lazy), fast)]
async fn op_child_close_stdin(state: Rc<RefCell<OpState>>, id: u32) -> Result<(), ChildError> {
    let table = Arc::clone(table::children(&state.borrow()));
    table::close_stdin(&table, id).await
}

#[op2(async(lazy), fast)]
#[string]
async fn op_child_wait(state: Rc<RefCell<OpState>>, id: u32) -> Result<String, ChildError> {
    let table = Arc::clone(table::children(&state.borrow()));
    table::wait(&table, id).await.map(|exited| exited.to_wire())
}

#[op2(fast)]
fn op_child_kill(state: &OpState, id: u32, signal: i32) -> Result<(), ChildError> {
    table::kill(state, id, signal)
}
