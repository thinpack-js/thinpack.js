use thinpack_engine::Extension;

/// Builds the `wasm` builtin extension, installing `globalThis.WebAssembly` in
/// the isolate's main context and every `vm.createContext()` realm.
#[must_use]
pub fn init() -> Extension {
    thinpack_engine::wasm_extension()
}
