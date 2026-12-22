use std::borrow::Cow;

use thinpack_core::Assets;
use thinpack_ops::{OpDecl, OpState, OpValue, op2};

pub(crate) const OPS: &[OpDecl] = &[op_sea_is_sea(), op_sea_asset_keys(), op_sea_asset()];

#[op2(fast)]
fn op_sea_is_sea(state: &OpState) -> bool {
    // A normal Thinpack executable is not a Node SEA binary. Explicit
    // `--asset` entries opt into the node:sea asset surface; without them
    // isSea() must match Node outside a single executable application.
    state.borrow::<Assets>().has_assets()
}

#[op2]
fn op_sea_asset_keys(state: &OpState) -> OpValue {
    let keys = state
        .borrow::<Assets>()
        .keys()
        .map(|key| OpValue::Text(key.to_owned()))
        .collect();
    OpValue::Array(keys)
}

#[op2]
#[buffer]
fn op_sea_asset(state: &OpState, #[string] key: &str) -> Option<Vec<u8>> {
    state.borrow::<Assets>().get(key).map(Cow::into_owned)
}
