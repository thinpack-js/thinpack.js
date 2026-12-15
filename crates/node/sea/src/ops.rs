use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use thinpack_core::Assets;
use thinpack_ops::{OpDecl, OpState, op2};

pub(crate) const OPS: &[OpDecl] = &[op_sea_is_sea(), op_sea_asset_keys(), op_sea_asset()];

#[op2(fast)]
#[allow(
    clippy::needless_pass_by_value,
    reason = "op2 exposes instance state as `&mut OpState` or `Rc<RefCell<OpState>>`; these ops only read it"
)]
fn op_sea_is_sea(state: Rc<RefCell<OpState>>) -> bool {
    state.borrow().borrow::<Assets>().is_packed()
}

#[op2]
#[string]
#[allow(
    clippy::needless_pass_by_value,
    reason = "op2 exposes instance state as `&mut OpState` or `Rc<RefCell<OpState>>`; these ops only read it"
)]
fn op_sea_asset_keys(state: Rc<RefCell<OpState>>) -> String {
    let state = state.borrow();
    let assets = state.borrow::<Assets>();
    let keys: Vec<&str> = assets.keys().collect();
    keys.join("\0")
}

#[op2]
#[buffer]
fn op_sea_asset(state: &OpState, #[string] key: &str) -> Option<Vec<u8>> {
    state.borrow::<Assets>().get(key).map(Cow::into_owned)
}
