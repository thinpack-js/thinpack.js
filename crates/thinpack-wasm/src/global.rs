//! Global variable handles.

use std::fmt;
use std::rc::Rc;

use crate::engine::StoreInner;
use crate::error::Error;
use crate::ffi::{self, RawGlobal, RawVal};
use crate::imports::Extern;
use crate::types::{GlobalType, ValType};
use crate::value::Value;

/// An owned exported or host-authored global handle.
pub struct Global {
    raw: *mut RawGlobal,
    ty: GlobalType,
    store: Rc<StoreInner>,
    _imports: Option<Rc<Vec<Extern>>>,
}

impl fmt::Debug for Global {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Global")
            .field("ty", &self.ty)
            .finish_non_exhaustive()
    }
}

impl Drop for Global {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned by this handle and non-null.
        unsafe { ffi::wasm_global_delete(self.raw) };
    }
}

impl Global {
    pub(crate) const fn from_export(
        raw: *mut RawGlobal,
        ty: GlobalType,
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

    pub(crate) const fn from_host(
        raw: *mut RawGlobal,
        ty: GlobalType,
        store: Rc<StoreInner>,
    ) -> Self {
        Self {
            raw,
            ty,
            store,
            _imports: None,
        }
    }

    pub(crate) fn as_extern_ptr(&self) -> *mut ffi::RawExtern {
        // SAFETY: `self.raw` is a live global handle; the C helper only
        // reinterprets the pointer as its common extern header.
        unsafe { ffi::wasm_global_as_extern(self.raw) }
    }

    /// Returns the global's type.
    #[must_use]
    pub const fn ty(&self) -> GlobalType {
        self.ty
    }

    /// Reads the current value.
    ///
    /// `v128` and `funcref` globals are not supported by upstream WAMR's
    /// wasm-c-api value representation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedValue`] for `v128`/`funcref` globals, or an
    /// error if WAMR reports an incompatible value.
    pub fn get(&self) -> Result<Value, Error> {
        if matches!(self.ty.value, ValType::V128 | ValType::FuncRef) {
            return Err(Error::UnsupportedValue(self.ty.value));
        }
        let mut raw = RawVal::zeroed();
        raw.kind = u8::MAX;
        // SAFETY: `self.raw` is a live global handle and `raw` is writable
        // output storage.
        unsafe { ffi::wasm_global_get(self.raw, std::ptr::from_mut(&mut raw)) };
        let value = Value::from_raw(&raw, &self.store)?;
        if value.ty() != self.ty.value {
            return Err(Error::TypeMismatch {
                expected: self.ty.value,
                found: value.ty(),
            });
        }
        Ok(value)
    }

    /// Writes a new value to the global.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ImmutableGlobal`] for a constant global,
    /// [`Error::UnsupportedValue`] for `v128`/`funcref` globals, or
    /// [`Error::TypeMismatch`] when the value type differs from the global's.
    pub fn set(&self, value: Value) -> Result<(), Error> {
        if !self.ty.mutable {
            return Err(Error::ImmutableGlobal);
        }
        if matches!(self.ty.value, ValType::V128 | ValType::FuncRef) {
            return Err(Error::UnsupportedValue(self.ty.value));
        }
        if value.ty() != self.ty.value {
            return Err(Error::TypeMismatch {
                expected: self.ty.value,
                found: value.ty(),
            });
        }
        if let Value::ExternRef(Some(reference)) = &value
            && !Rc::ptr_eq(&self.store, reference.store_ref())
        {
            return Err(Error::StoreMismatch);
        }
        let raw = value.into_raw()?;
        // SAFETY: `self.raw` is a live global handle and `raw` is a matching
        // initialized value; WAMR copies its bits into the instance storage.
        unsafe { ffi::wasm_global_set(self.raw, std::ptr::from_ref(&raw)) };
        Ok(())
    }
}

pub(crate) const fn host_global_unsupported(ty: ValType) -> bool {
    !matches!(
        ty,
        ValType::I32 | ValType::I64 | ValType::F32 | ValType::F64
    )
}
