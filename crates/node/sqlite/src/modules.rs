use std::cell::RefCell;
use std::rc::Rc;

use thinpack_engine::OpState;
use thinpack_ops::{JsErrorBox, op2};

use crate::resources::Resources;

#[op2(nofast)]
pub(crate) fn op_sqlite_create_module(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[string] name: &str,
    #[string] declaration: &str,
    #[smi] rows: u32,
) -> Result<(), JsErrorBox> {
    Resources::create_module(&state, id, name, declaration, rows)
}
