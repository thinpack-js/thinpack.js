//! Instantiated WebAssembly module handles.

use std::fmt;
use std::ptr;
use std::rc::Rc;

use crate::engine::StoreInner;
use crate::error::Error;
use crate::ffi::{self, RawExtern, RawInstance, RawVec};
use crate::function::Function;
use crate::global::Global;
use crate::imports::Extern;
use crate::memory::Memory;
use crate::table::Table;
use crate::types::{Export, ExternKind, ExternType, FuncType, GlobalType, TableType};

/// An instantiated WebAssembly module.
///
/// The instance owns copies of its export wrappers and keeps its imported host
/// objects alive through every handle exported from it. WAMR releases the
/// underlying runtime instance when the owning store is dropped.
pub struct Instance {
    raw: *mut RawInstance,
    store: Rc<StoreInner>,
    exports: Vec<Export>,
    export_ptrs: RawVec,
    imports: Rc<Vec<Extern>>,
}

impl fmt::Debug for Instance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Instance")
            .field("exports", &self.exports.len())
            .finish_non_exhaustive()
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: `export_ptrs` was initialized by `wasm_instance_exports` and
        // owns its cloned extern wrappers.
        unsafe { ffi::wasm_extern_vec_delete(ptr::from_mut(&mut self.export_ptrs)) };
        // SAFETY: `self.raw` is a live instance handle owned by the store.
        unsafe { ffi::wasm_instance_delete(self.raw) };
    }
}

impl Instance {
    pub(crate) const fn new(
        raw: *mut RawInstance,
        store: Rc<StoreInner>,
        exports: Vec<Export>,
        export_ptrs: RawVec,
        imports: Rc<Vec<Extern>>,
    ) -> Self {
        Self {
            raw,
            store,
            exports,
            export_ptrs,
            imports,
        }
    }

    /// Returns the instance's export descriptors in declaration order.
    #[must_use]
    pub fn exports(&self) -> &[Export] {
        &self.exports
    }

    fn export_index(&self, name: &str) -> Result<usize, Error> {
        self.exports
            .iter()
            .position(|export| export.name == name)
            .ok_or_else(|| Error::ExportNotFound(name.to_owned()))
    }

    fn typed_index(&self, name: &str, expected: ExternKind) -> Result<usize, Error> {
        let index = self.export_index(name)?;
        let found = self.exports[index].ty.kind();
        if found != expected {
            return Err(Error::ExportKindMismatch {
                name: name.to_owned(),
                expected,
                found,
            });
        }
        Ok(index)
    }

    fn raw_export(&self, index: usize) -> *mut RawExtern {
        debug_assert!(index < self.export_ptrs.num_elems);
        if self.export_ptrs.data.is_null() {
            return ptr::null_mut();
        }
        let data = self.export_ptrs.data.cast::<*mut RawExtern>();
        // SAFETY: `index` is below `num_elems` and `data` points to the
        // initialized extern pointer array owned by `export_ptrs`.
        unsafe { data.add(index).read() }
    }

    /// Extracts export `index`, copies its underlying C handle, and wraps it
    /// with the instance's store and import keepalive references.
    ///
    /// # Safety
    ///
    /// Export `index` must match the extern kind expected by `as_raw` and
    /// `copy_raw`.
    unsafe fn clone_export<T, R>(
        &self,
        index: usize,
        as_raw: unsafe fn(*mut RawExtern) -> *mut T,
        copy_raw: unsafe fn(*const T) -> *mut T,
        wrap: impl FnOnce(*mut T, Rc<StoreInner>, Rc<Vec<Extern>>) -> R,
    ) -> Result<R, Error> {
        let raw_extern = self.raw_export(index);
        if raw_extern.is_null() {
            return Err(Error::InvalidMetadata);
        }
        // SAFETY: the caller validated export `index`'s kind matches `as_raw`,
        // and `raw_extern` is a live extern wrapper owned by `self`.
        let raw = unsafe { as_raw(raw_extern) };
        // SAFETY: `raw` is a live handle of type `T`; `copy_raw` allocates an
        // owned copy or returns null on allocation failure.
        let copy = unsafe { copy_raw(raw) };
        if copy.is_null() {
            return Err(Error::AllocationFailed);
        }
        Ok(wrap(copy, Rc::clone(&self.store), Rc::clone(&self.imports)))
    }

    fn make_func(&self, index: usize, ty: FuncType) -> Result<Function, Error> {
        // SAFETY: the caller validated export `index` is a function.
        unsafe {
            self.clone_export(
                index,
                ffi::wasm_extern_as_func,
                ffi::wasm_func_copy,
                |raw, store, imports| Function::from_export(raw, ty, store, imports),
            )
        }
    }

    fn make_global(&self, index: usize, ty: GlobalType) -> Result<Global, Error> {
        // SAFETY: the caller validated export `index` is a global.
        unsafe {
            self.clone_export(
                index,
                ffi::wasm_extern_as_global,
                ffi::wasm_global_copy,
                |raw, store, imports| Global::from_export(raw, ty, store, imports),
            )
        }
    }

    fn make_memory(&self, index: usize) -> Result<Memory, Error> {
        // SAFETY: the caller validated export `index` is a memory.
        unsafe {
            self.clone_export(
                index,
                ffi::wasm_extern_as_memory,
                ffi::wasm_memory_copy,
                |raw, store, imports| {
                    // SAFETY: `raw` is a live copied memory handle;
                    // `wasm_memory_type` returns an owned type copy or null.
                    let raw_type = ffi::wasm_memory_type(raw);
                    let max_pages = if raw_type.is_null() {
                        match self.exports[index].ty {
                            ExternType::Memory(mem_ty) => mem_ty.limits.max,
                            _ => None,
                        }
                    } else {
                        let parsed = crate::types::read_memory_type(raw_type);
                        // SAFETY: `raw_type` is owned by this call.
                        ffi::wasm_memorytype_delete(raw_type);
                        parsed.ok().and_then(|mem_ty| mem_ty.limits.max)
                    };
                    Memory::from_export(raw, max_pages, store, imports)
                },
            )
        }
    }

    fn make_table(&self, index: usize, ty: TableType) -> Result<Table, Error> {
        // SAFETY: the caller validated export `index` is a table.
        unsafe {
            self.clone_export(
                index,
                ffi::wasm_extern_as_table,
                ffi::wasm_table_copy,
                |raw, store, imports| Table::from_export(raw, ty, store, imports),
            )
        }
    }

    /// Looks up an export by name and returns an owned handle.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ExportNotFound`] if no export has this name, or
    /// [`Error::AllocationFailed`] if WAMR cannot copy the wrapper.
    pub fn export(&self, name: &str) -> Result<Extern, Error> {
        let index = self.export_index(name)?;
        match self.exports[index].ty.clone() {
            ExternType::Func(ty) => Ok(Extern::Func(self.make_func(index, ty)?)),
            ExternType::Global(ty) => Ok(Extern::Global(self.make_global(index, ty)?)),
            ExternType::Table(ty) => Ok(Extern::Table(self.make_table(index, ty)?)),
            ExternType::Memory(_) => Ok(Extern::Memory(self.make_memory(index)?)),
        }
    }

    /// Looks up an exported function by name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ExportNotFound`], [`Error::ExportKindMismatch`] or an
    /// allocation error when the handle cannot be created.
    pub fn func(&self, name: &str) -> Result<Function, Error> {
        let index = self.typed_index(name, ExternKind::Func)?;
        let ExternType::Func(ty) = self.exports[index].ty.clone() else {
            return Err(Error::InvalidMetadata);
        };
        self.make_func(index, ty)
    }

    /// Looks up an exported global by name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ExportNotFound`], [`Error::ExportKindMismatch`] or an
    /// allocation error when the handle cannot be created.
    pub fn global(&self, name: &str) -> Result<Global, Error> {
        let index = self.typed_index(name, ExternKind::Global)?;
        let ExternType::Global(ty) = self.exports[index].ty else {
            return Err(Error::InvalidMetadata);
        };
        self.make_global(index, ty)
    }

    /// Looks up an exported memory by name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ExportNotFound`], [`Error::ExportKindMismatch`] or an
    /// allocation error when the handle cannot be created.
    pub fn memory(&self, name: &str) -> Result<Memory, Error> {
        let index = self.typed_index(name, ExternKind::Memory)?;
        self.make_memory(index)
    }

    /// Looks up an exported table by name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ExportNotFound`], [`Error::ExportKindMismatch`] or an
    /// allocation error when the handle cannot be created.
    pub fn table(&self, name: &str) -> Result<Table, Error> {
        let index = self.typed_index(name, ExternKind::Table)?;
        let ExternType::Table(ty) = self.exports[index].ty else {
            return Err(Error::InvalidMetadata);
        };
        self.make_table(index, ty)
    }
}
