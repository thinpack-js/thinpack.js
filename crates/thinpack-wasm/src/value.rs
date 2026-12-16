//! WebAssembly runtime values and reference handles.

use std::cell::RefCell;
use std::ffi::c_void;
use std::fmt;
use std::marker::PhantomData;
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
struct HostExternRef {
    store: *mut c_void,
    kind: u32,
    host_info: *mut c_void,
    finalizer: *mut c_void,
}

const WASM_REF_FOREIGN: u32 = 0;

struct HostExternRefs(Vec<*mut HostExternRef>);

impl HostExternRefs {
    const fn new() -> Self {
        Self(Vec::new())
    }
}

impl Drop for HostExternRefs {
    fn drop(&mut self) {
        for &reference in &self.0 {
            // SAFETY: every pointer was produced by `Box::into_raw` in
            // `ExternRef::new` and has not been freed elsewhere.
            drop(unsafe { Box::from_raw(reference) });
        }
    }
}

thread_local! {
    // WAMR's externref table maps external objects to raw host pointers and
    // can return those pointers later from wasm code or tables. Keeping the
    // opaque host boxes alive for the lifetime of the thread makes those
    // pointers valid without relying on per-value alias tracking.
    static HOST_EXTERN_REFS: RefCell<HostExternRefs> =
        const { RefCell::new(HostExternRefs::new()) };
}

/// An opaque host reference carried as a WebAssembly `externref`.
///
/// WAMR's wasm-c-api represents `externref` values as opaque host pointers.
/// An `ExternRef` wraps host-provided metadata (`host_info`) in a box retained
/// until the current thread exits, because wasm globals, tables and argument
/// lists may keep the raw pointer after the Rust handle is dropped.
///
/// The host pointer is never dereferenced by this crate. Host objects are not
/// released when a wasm reference disappears; embedders that need prompt
/// finalization must manage that themselves (for example with their own
/// reference-counted payload behind `host_info`).
#[derive(Clone, Copy)]
pub struct ExternRef {
    raw: NonNull<HostExternRef>,
    _not_send: PhantomData<*const ()>,
}

impl ExternRef {
    /// Creates a new opaque host reference carrying `host_info`.
    #[must_use]
    pub fn new(host_info: *mut c_void) -> Self {
        let host_ref = Box::new(HostExternRef {
            store: ptr::null_mut(),
            kind: WASM_REF_FOREIGN,
            host_info,
            finalizer: ptr::null_mut(),
        });
        let raw = NonNull::from(host_ref.as_ref());
        let owned = Box::into_raw(host_ref);
        HOST_EXTERN_REFS.with(|refs| refs.borrow_mut().0.push(owned));
        Self {
            raw,
            _not_send: PhantomData,
        }
    }

    /// Returns the host metadata pointer supplied when this reference was created.
    #[must_use]
    pub const fn host_info(&self) -> *mut c_void {
        // SAFETY: `raw` points to a box owned by the thread-local registry and
        // this handle cannot leave its thread.
        unsafe { self.raw.as_ref().host_info }
    }

    pub(crate) const fn opaque_pointer(&self) -> *mut c_void {
        self.raw.as_ptr().cast()
    }

    pub(crate) fn from_opaque_pointer(pointer: *mut c_void) -> Option<Self> {
        if pointer.is_null() || pointer.addr() == usize::MAX {
            return None;
        }
        NonNull::new(pointer.cast::<HostExternRef>()).map(|raw| Self {
            raw,
            _not_send: PhantomData,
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
                reference.map_or_else(ffi::externref_null_pointer, |reference| {
                    reference.opaque_pointer()
                }),
            )),
            Self::FuncRef(_) => Err(Error::UnsupportedValue(ValType::FuncRef)),
        }
    }

    pub(crate) fn into_raw(self) -> Result<RawVal, Error> {
        let raw = self.to_raw();
        drop(self);
        raw
    }

    pub(crate) fn from_raw(raw: &RawVal) -> Result<Self, Error> {
        match raw.kind {
            WASM_I32 => Ok(Self::I32(raw.as_i32())),
            WASM_I64 => Ok(Self::I64(raw.as_i64())),
            WASM_F32 => Ok(Self::F32(raw.as_f32())),
            WASM_F64 => Ok(Self::F64(raw.as_f64())),
            WASM_V128 => Err(Error::UnsupportedValue(ValType::V128)),
            WASM_EXTERNREF => {
                let reference = ExternRef::from_opaque_pointer(raw.as_reference());
                Ok(Self::ExternRef(reference))
            }
            WASM_FUNCREF => Err(Error::UnsupportedValue(ValType::FuncRef)),
            other => Err(Error::InvalidValueType(other)),
        }
    }
}
