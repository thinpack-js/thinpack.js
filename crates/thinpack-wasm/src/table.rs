//! Table handles.

use std::fmt;
use std::ptr;
use std::rc::Rc;

use crate::engine::StoreInner;
use crate::error::Error;
use crate::ffi::{self, RawTable};
use crate::imports::Extern;
use crate::types::{TableType, ValType};
use crate::value::{ExternRef, FuncRef, Value};

/// An owned exported table handle.
pub struct Table {
    raw: *mut RawTable,
    ty: TableType,
    store: Rc<StoreInner>,
    _imports: Option<Rc<Vec<Extern>>>,
}

impl fmt::Debug for Table {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Table")
            .field("ty", &self.ty)
            .field("size", &self.size())
            .finish_non_exhaustive()
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned by this handle and non-null.
        unsafe { ffi::wasm_table_delete(self.raw) };
    }
}

impl Table {
    pub(crate) const fn from_export(
        raw: *mut RawTable,
        ty: TableType,
        store: Rc<StoreInner>,
        imports: Rc<Vec<Extern>>,
    ) -> Self {
        Self {
            raw,
            ty,
            store,
            _imports: Some(imports),
        }
    }

    /// Returns the table's element type and limits.
    #[must_use]
    pub const fn ty(&self) -> TableType {
        self.ty
    }

    /// Returns the current table length in elements.
    #[must_use]
    pub fn size(&self) -> u32 {
        // SAFETY: `self.raw` is a live table handle.
        unsafe { ffi::wasm_table_size(self.raw) }
    }

    /// Reads the element at `index`.
    ///
    /// A null slot returns `Value::FuncRef(None)` or `Value::ExternRef(None)`
    /// according to the table's element type.
    ///
    /// # Errors
    ///
    /// Returns [`Error::IndexOutOfBounds`] if `index` is outside the table.
    pub fn get(&self, index: u32) -> Result<Value, Error> {
        let size = self.size();
        if index >= size {
            return Err(Error::IndexOutOfBounds { index, size });
        }
        // SAFETY: `self.raw` is a live table handle and `index` is in bounds.
        let raw = unsafe { ffi::wasm_table_get(self.raw, index) };
        match self.ty.element {
            ValType::FuncRef => {
                if raw.is_null() {
                    Ok(Value::FuncRef(None))
                } else {
                    let reference = FuncRef::from_raw_owned(raw, Rc::clone(&self.store))
                        .ok_or(Error::AllocationFailed)?;
                    Ok(Value::FuncRef(Some(reference)))
                }
            }
            ValType::ExternRef => {
                let reference = ExternRef::from_opaque_pointer(raw.cast(), &self.store);
                Ok(Value::ExternRef(reference))
            }
            other => Err(Error::UnsupportedValue(other)),
        }
    }

    /// Writes a value to `index`.
    ///
    /// Upstream WAMR's `wasm_table_set` does not translate a null `externref`
    /// pointer into its internal null reference; host-side [`Table::get`]
    /// still returns `None`, but wasm code may observe a non-null opaque
    /// reference. See the crate-level limitations.
    ///
    /// # Errors
    ///
    /// Returns [`Error::IndexOutOfBounds`], [`Error::TypeMismatch`],
    /// [`Error::StoreMismatch`] or [`Error::TableSetFailed`] if the write is
    /// rejected.
    pub fn set(&self, index: u32, value: Value) -> Result<(), Error> {
        let size = self.size();
        if index >= size {
            return Err(Error::IndexOutOfBounds { index, size });
        }
        if value.ty() != self.ty.element {
            return Err(Error::TypeMismatch {
                expected: self.ty.element,
                found: value.ty(),
            });
        }
        match value {
            Value::ExternRef(reference) => {
                if let Some(reference) = &reference
                    && !Rc::ptr_eq(&self.store, reference.store_ref())
                {
                    return Err(Error::StoreMismatch);
                }
                let pointer =
                    reference.map_or(ptr::null_mut(), |reference| reference.opaque_pointer());
                // SAFETY: `self.raw` is a live table handle; WAMR's C API
                // accepts opaque externref pointers and does not take ownership
                // of the host box.
                if unsafe { ffi::wasm_table_set(self.raw, index, pointer.cast()) } {
                    Ok(())
                } else {
                    Err(Error::TableSetFailed)
                }
            }
            Value::FuncRef(reference) => {
                if let Some(reference) = &reference
                    && !Rc::ptr_eq(&self.store, reference.store_ref())
                {
                    return Err(Error::StoreMismatch);
                }
                let raw = reference.map_or(ptr::null_mut(), FuncRef::into_raw);
                // SAFETY: `self.raw` is a live table handle and `raw` (if
                // non-null) belongs to the same store; WAMR takes ownership of
                // a non-null funcref and deletes it on success.
                let ok = unsafe { ffi::wasm_table_set(self.raw, index, raw) };
                if ok {
                    Ok(())
                } else {
                    if !raw.is_null() {
                        drop(FuncRef::from_raw_owned(raw, Rc::clone(&self.store)));
                    }
                    Err(Error::TableSetFailed)
                }
            }
            other => Err(Error::UnsupportedValue(other.ty())),
        }
    }

    /// Grows the table by `delta` elements and returns the previous size.
    ///
    /// Upstream WAMR 2.4.6's wasm-c-api does not implement host-side
    /// `wasm_table_grow` (it always reports failure), so this method currently
    /// returns [`Error::TableGrowFailed`] for every call. The `init` argument
    /// is validated and retained for API stability; modules can still grow
    /// tables via the wasm `table.grow` instruction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TypeMismatch`] if `init` does not match the element
    /// type, or [`Error::TableGrowFailed`] if the table cannot grow (which is
    /// always the case with unpatched WAMR).
    pub fn grow(&self, delta: u32, init: Option<Value>) -> Result<u32, Error> {
        if let Some(value) = &init {
            if value.ty() != self.ty.element {
                return Err(Error::TypeMismatch {
                    expected: self.ty.element,
                    found: value.ty(),
                });
            }
            if !matches!(self.ty.element, ValType::FuncRef | ValType::ExternRef) {
                return Err(Error::UnsupportedValue(self.ty.element));
            }
        }
        let previous = self.size();
        // SAFETY: `self.raw` is a live table handle; null initializes new
        // slots to the null reference.
        if !unsafe { ffi::wasm_table_grow(self.raw, delta, ptr::null_mut()) } {
            return Err(Error::TableGrowFailed);
        }
        if let Some(initial) = init {
            let has_value = !matches!(initial, Value::FuncRef(None) | Value::ExternRef(None));
            if has_value {
                for step in 0..delta {
                    let index = previous.checked_add(step).ok_or(Error::TableGrowFailed)?;
                    let value = match &initial {
                        Value::ExternRef(Some(reference)) => {
                            Value::ExternRef(Some(reference.clone()))
                        }
                        Value::FuncRef(Some(reference)) => {
                            Value::FuncRef(Some(reference.try_clone()?))
                        }
                        Value::ExternRef(None) | Value::FuncRef(None) => continue,
                        other => return Err(Error::UnsupportedValue(other.ty())),
                    };
                    self.set(index, value)?;
                }
            }
        }
        Ok(previous)
    }
}
