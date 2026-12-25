use thinpack_engine::Extension;

/// Builds the `napi` builtin extension, enabling Node-API (`.node`) native
/// addon loading in the runtime.
#[must_use]
pub fn init() -> Extension {
    thinpack_engine::napi_extension()
}
