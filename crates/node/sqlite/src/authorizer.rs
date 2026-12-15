use std::cell::RefCell;
use std::rc::Rc;

use thinpack_engine::OpState;
use thinpack_ops::{JsErrorBox, op2};

use crate::resources::Resources;

#[op2(nofast)]
pub(crate) fn op_sqlite_set_authorizer(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    callback: Option<u32>,
) -> Result<(), JsErrorBox> {
    Resources::set_authorizer(&state, id, callback)
}
