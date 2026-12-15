use std::cell::RefCell;
use std::rc::Rc;

use thinpack_engine::OpState;
use thinpack_ops::{JsErrorBox, op2};

use crate::callbacks;
use crate::resources::Resources;
use crate::values::SqlArgument;

#[op2(nofast)]
pub(crate) fn op_sqlite_create_function(
    state: Rc<RefCell<OpState>>,
    #[smi] database: u32,
    #[string] name: &str,
    #[smi] arguments: i32,
    #[smi] kind: u32,
    deterministic: bool,
    direct_only: bool,
    big_int: bool,
    #[smi] callback: u32,
    #[smi] result: u32,
    #[smi] inverse: u32,
    #[serde] start: SqlArgument,
) -> Result<(), JsErrorBox> {
    Resources::create_function(
        &state,
        database,
        name,
        arguments,
        kind,
        deterministic,
        direct_only,
        big_int,
        callback,
        result,
        inverse,
        start,
    )
}

#[op2]
pub(crate) fn op_sqlite_take_callback_error(state: Rc<RefCell<OpState>>) -> Result<(), JsErrorBox> {
    callbacks::take_pending(&state).map_or(Ok(()), Err)
}
