use std::{cell::RefCell, rc::Rc, sync::Arc};

use thinpack_ops::{OpDecl, OpState, op2};

use crate::ChildError;
use crate::table;

pub(crate) const OPS: &[OpDecl] = &[
    op_child_read(),
    op_child_write(),
    op_child_close_write(),
    op_child_wait(),
    op_child_kill(),
];

#[op2(async(lazy), fast)]
#[buffer]
async fn op_child_read(
    state: Rc<RefCell<OpState>>,
    id: u32,
    slot: u32,
) -> Result<Vec<u8>, ChildError> {
    let table = Arc::clone(table::children(&state.borrow()));
    table::read(&table, id, slot).await
}

#[op2(async(lazy), fast)]
async fn op_child_write(
    state: Rc<RefCell<OpState>>,
    id: u32,
    slot: u32,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<u32, ChildError> {
    let table = Arc::clone(table::children(&state.borrow()));
    table::write(&table, id, slot, &data).await
}

#[op2(async(lazy), fast)]
async fn op_child_close_write(
    state: Rc<RefCell<OpState>>,
    id: u32,
    slot: u32,
) -> Result<(), ChildError> {
    let table = Arc::clone(table::children(&state.borrow()));
    table::close_write(&table, id, slot).await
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
