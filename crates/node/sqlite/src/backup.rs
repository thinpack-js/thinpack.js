use std::cell::RefCell;
use std::rc::Rc;

use thinpack_engine::OpState;
use thinpack_ops::{JsErrorBox, op2};

use crate::resources::Resources;

#[op2(nofast)]
pub(crate) fn op_sqlite_backup(
    state: Rc<RefCell<OpState>>,
    #[smi] source: u32,
    #[string] path: &str,
    #[string] source_name: &str,
    #[string] target_name: &str,
    #[smi] rate: u32,
    progress: Option<u32>,
) -> Result<(), JsErrorBox> {
    Resources::backup(
        &state,
        source,
        path,
        source_name,
        target_name,
        rate,
        progress,
    )
}
