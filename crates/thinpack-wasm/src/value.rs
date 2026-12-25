//! WebAssembly runtime values and reference handles.

use std::ffi::c_void;
use std::fmt;
use std::mem::ManuallyDrop;
use std::ptr::{self, NonNull};
use std::rc::Rc;

use crate::engine::StoreInner;
use crate::error::Error;
use crate::ffi::{
    self, RawRef, RawVal, WASM_EXTERNREF, WASM_F32, WASM_F64, WASM_FUNCREF, WASM_I32, WASM_I64,
    WASM_V128,
};
use crate::types::ValType;

/// Host reference box whose prefix mirrors upstream WAMR's `wasm_ref_t`
/// through `host_info` so `wasm_table_set`'s ref-kind check accepts the
/// opaque host pointer without any WAMR modification.
#[repr(C)]
pub(crate) struct HostExternRef {
    store: *mut c_void,
    kind: u32,
    host_info: *mut c_void,
    finalizer: *mut c_void,
}

const WASM_REF_FOREIGN: u32 = 0;

impl HostExternRef {
    pub(crate) fn new_boxed(host_info: *mut c_void) -> Box<Self> {
        Box::new(Self {
            store: ptr::null_mut(),
            kind: WASM_REF_FOREIGN,
            host_info,
            finalizer: ptr::null_mut(),
        })
    }
}

/// An opaque host reference carried as a WebAssembly `externref`.
///
/// WAMR's wasm-c-api represents `externref` values as opaque host pointers.
/// An `ExternRef` wraps host-provided metadata (`host_info`) in a box owned by
/// the originating [`crate::WasmStore`] and keeps that store alive while any
/// handle exists.
///
/// The host pointer is never dereferenced by this crate.
#[derive(Clone)]
pub struct ExternRef {
    raw: NonNull<HostExternRef>,
    store: Rc<StoreInner>,
}

impl ExternRef {
    pub(crate) const fn from_host_ref(raw: NonNull<HostExternRef>, store: Rc<StoreInner>) -> Self {
        Self { raw, store }
    }

    /// Returns the host metadata pointer supplied when this reference was created.
    #[must_use]
    pub const fn host_info(&self) -> *mut c_void {
        // SAFETY: `self.store` keeps the originating `StoreInner` (which owns
        // the `Box<HostExternRef>` behind `self.raw`) alive for the lifetime
        // of `self`, and `Rc` prevents `self` from leaving its thread.
        unsafe { self.raw.as_ref().host_info }
    }

    pub(crate) const fn opaque_pointer(&self) -> *mut c_void {
        self.raw.as_ptr().cast()
    }

    pub(crate) const fn store_ref(&self) -> &Rc<StoreInner> {
        &self.store
    }

    pub(crate) fn from_opaque_pointer(
        pointer: *mut c_void,
        store: &Rc<StoreInner>,
    ) -> Option<Self> {
        if pointer.is_null() || pointer.addr() == usize::MAX {
            return None;
        }
        NonNull::new(pointer.cast::<HostExternRef>()).map(|raw| Self {
            raw,
            store: Rc::clone(store),
        })
    }
}

impl fmt::Debug for ExternRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExternRef")
            .field("host_info", &self.host_info())
            .finish()
    }
}

impl PartialEq for ExternRef {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for ExternRef {}

/// A WebAssembly function reference (`funcref`).
///
/// `FuncRef` owns the underlying WAMR reference object and releases it on
/// drop. References obtained from an exported function belong to that
/// function's module instance; WAMR validates the function index when the
/// reference is placed in a table.
pub struct FuncRef {
    raw: *mut RawRef,
    store: Rc<StoreInner>,
}

impl FuncRef {
    pub(crate) fn from_raw_owned(raw: *mut RawRef, store: Rc<StoreInner>) -> Option<Self> {
        (!raw.is_null()).then_some(Self { raw, store })
    }

    pub(crate) fn into_raw(self) -> *mut RawRef {
        let mut this = ManuallyDrop::new(self);
        let raw = this.raw;
        // SAFETY: `this` is wrapped in `ManuallyDrop`, so `FuncRef::drop` will
        // not run and `this.store` will never be read or dropped again.
        // Dropping `this.store` releases our `Rc<StoreInner>` reference while
        // transferring ownership of `raw` to the caller.
        unsafe { ptr::drop_in_place(&raw mut this.store) };
        raw
    }

    pub(crate) fn try_clone(&self) -> Result<Self, Error> {
        // SAFETY: `self.raw` is a live function reference owned by `self`.
        let copy = unsafe { ffi::wasm_ref_copy(self.raw) };
        Self::from_raw_owned(copy, Rc::clone(&self.store)).ok_or(Error::AllocationFailed)
    }

    pub(crate) const fn raw(&self) -> *mut RawRef {
        self.raw
    }

    pub(crate) fn store(&self) -> Rc<StoreInner> {
        Rc::clone(&self.store)
    }

    pub(crate) const fn store_ref(&self) -> &Rc<StoreInner> {
        &self.store
    }
}

impl Drop for FuncRef {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned by this handle and non-null.
        unsafe { ffi::wasm_ref_delete(self.raw) };
    }
}

impl fmt::Debug for FuncRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("FuncRef").field(&self.raw).finish()
    }
}

impl PartialEq for FuncRef {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for FuncRef {}

/// A WebAssembly runtime value.
#[derive(Debug, PartialEq)]
pub enum Value {
    /// 32-bit integer.
    I32(i32),
    /// 64-bit integer.
    I64(i64),
    /// 32-bit floating point.
    F32(f32),
    /// 64-bit floating point.
    F64(f64),
    /// 128-bit vector, represented as the little-endian bit pattern of the
    /// 16 wasm bytes.
    V128(u128),
    /// Optional host reference; `None` is the null `externref`.
    ExternRef(Option<ExternRef>),
    /// Optional function reference; `None` is the null `funcref`.
    FuncRef(Option<FuncRef>),
}

impl Value {
    /// Returns the value's WebAssembly type.
    #[must_use]
    pub const fn ty(&self) -> ValType {
        match self {
            Self::I32(_) => ValType::I32,
            Self::I64(_) => ValType::I64,
            Self::F32(_) => ValType::F32,
            Self::F64(_) => ValType::F64,
            Self::V128(_) => ValType::V128,
            Self::ExternRef(_) => ValType::ExternRef,
            Self::FuncRef(_) => ValType::FuncRef,
        }
    }

    /// Returns the default (zero or null) value for `ty`.
    #[must_use]
    pub const fn default_for(ty: ValType) -> Self {
        match ty {
            ValType::I32 => Self::I32(0),
            ValType::I64 => Self::I64(0),
            ValType::F32 => Self::F32(0.0),
            ValType::F64 => Self::F64(0.0),
            ValType::V128 => Self::V128(0),
            ValType::ExternRef => Self::ExternRef(None),
            ValType::FuncRef => Self::FuncRef(None),
        }
    }

    pub(crate) fn to_raw(&self) -> Result<RawVal, Error> {
        match self {
            Self::I32(value) => Ok(RawVal::i32(*value)),
            Self::I64(value) => Ok(RawVal::i64(*value)),
            Self::F32(value) => Ok(RawVal::f32(*value)),
            Self::F64(value) => Ok(RawVal::f64(*value)),
            Self::V128(_) => Err(Error::UnsupportedValue(ValType::V128)),
            Self::ExternRef(reference) => Ok(RawVal::reference(
                WASM_EXTERNREF,
                reference
                    .as_ref()
                    .map_or_else(ffi::externref_null_pointer, ExternRef::opaque_pointer),
            )),
            Self::FuncRef(_) => Err(Error::UnsupportedValue(ValType::FuncRef)),
        }
    }

    pub(crate) fn into_raw(self) -> Result<RawVal, Error> {
        self.to_raw()
    }

    pub(crate) fn from_raw(raw: &RawVal, store: &Rc<StoreInner>) -> Result<Self, Error> {
        match raw.kind {
            WASM_I32 => Ok(Self::I32(raw.as_i32())),
            WASM_I64 => Ok(Self::I64(raw.as_i64())),
            WASM_F32 => Ok(Self::F32(raw.as_f32())),
            WASM_F64 => Ok(Self::F64(raw.as_f64())),
            WASM_V128 => Err(Error::UnsupportedValue(ValType::V128)),
            WASM_EXTERNREF => {
                let reference = ExternRef::from_opaque_pointer(raw.as_reference(), store);
                Ok(Self::ExternRef(reference))
            }
            WASM_FUNCREF => Err(Error::UnsupportedValue(ValType::FuncRef)),
            other => Err(Error::InvalidValueType(other)),
        }
    }
}
