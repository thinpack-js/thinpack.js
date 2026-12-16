//! Compiled WebAssembly module handles.

use std::fmt;
use std::rc::Rc;

use crate::engine::StoreInner;
use crate::ffi::{self, RawModule};
use crate::types::{Export, Import};

/// A validated, compiled WebAssembly module.
///
/// The module is owned by its store in WAMR's wasm-c-api, so dropping the
/// `Module` handle calls `wasm_module_delete` but the underlying runtime
/// module is released when the owning store is dropped.
pub struct Module {
    raw: *mut RawModule,
    store: Rc<StoreInner>,
    imports: Vec<Import>,
    exports: Vec<Export>,
}

impl fmt::Debug for Module {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Module")
            .field("imports", &self.imports.len())
            .field("exports", &self.exports.len())
            .finish_non_exhaustive()
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is a validated module handle owned by the store.
        unsafe { ffi::wasm_module_delete(self.raw) };
    }
}

impl Module {
    pub(crate) const fn new(
        raw: *mut RawModule,
        store: Rc<StoreInner>,
        imports: Vec<Import>,
        exports: Vec<Export>,
    ) -> Self {
        Self {
            raw,
            store,
            imports,
            exports,
        }
    }

    /// Returns the module's import descriptors in declaration order.
    #[must_use]
    pub fn imports(&self) -> &[Import] {
        &self.imports
    }

    /// Returns the module's export descriptors in declaration order.
    #[must_use]
    pub fn exports(&self) -> &[Export] {
        &self.exports
    }

    pub(crate) const fn raw(&self) -> *const RawModule {
        self.raw
    }

    pub(crate) const fn store(&self) -> &Rc<StoreInner> {
        &self.store
    }
}
