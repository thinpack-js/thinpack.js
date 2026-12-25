//! WebAssembly function handles and host callbacks.

use std::ffi::c_void;
use std::fmt;
use std::ptr;
use std::rc::{Rc, Weak};
use std::slice;

use smallvec::SmallVec;

use crate::engine::StoreInner;
use crate::error::Error;
use crate::ffi::{self, RawFunc, RawFuncType, RawStore, RawTrap, RawVal, RawVec};
use crate::types::{FuncType, ValType};
use crate::value::{FuncRef, Value};

type HostCallback = dyn Fn(&[Value]) -> Result<Vec<Value>, Error>;

pub(crate) struct HostFnEnv {
    callback: Box<HostCallback>,
    store: *mut RawStore,
    store_inner: Weak<StoreInner>,
    result_types: Vec<ValType>,
}

/// An owned WebAssembly function handle.
///
/// Exported functions own a copied `wasm_func_t` wrapper; host function
/// environments are anchored in the owning store so `FuncRef` round-trips keep
/// them alive. Dropping the handle calls `wasm_func_delete`.
pub struct Function {
    raw: *mut RawFunc,
    ty: FuncType,
    unsupported_value: Option<ValType>,
    store: Rc<StoreInner>,
    _imports: Option<Rc<Vec<crate::imports::Extern>>>,
}

impl fmt::Debug for Function {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Function")
            .field("ty", &self.ty)
            .finish_non_exhaustive()
    }
}

impl Drop for Function {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned by this handle and non-null.
        unsafe { ffi::wasm_func_delete(self.raw) };
    }
}

fn first_unsupported_value(ty: &FuncType) -> Option<ValType> {
    ty.params()
        .iter()
        .chain(ty.results())
        .copied()
        .find(|ty| matches!(ty, ValType::V128 | ValType::FuncRef))
}

impl Function {
    pub(crate) fn from_export(
        raw: *mut RawFunc,
        ty: FuncType,
        store: Rc<StoreInner>,
        imports: Rc<Vec<crate::imports::Extern>>,
    ) -> Self {
        let unsupported_value = first_unsupported_value(&ty);
        Self {
            raw,
            ty,
            unsupported_value,
            store,
            _imports: Some(imports),
        }
    }

    pub(crate) fn from_ref(raw: *mut RawFunc, ty: FuncType, store: Rc<StoreInner>) -> Self {
        let unsupported_value = first_unsupported_value(&ty);
        Self {
            raw,
            ty,
            unsupported_value,
            store,
            _imports: None,
        }
    }

    /// Returns the function signature.
    #[must_use]
    pub const fn ty(&self) -> &FuncType {
        &self.ty
    }

    pub(crate) fn as_extern_ptr(&self) -> *mut ffi::RawExtern {
        // SAFETY: `self.raw` is a live function handle; the C helper only
        // reinterprets the pointer as its common extern header.
        unsafe { ffi::wasm_func_as_extern(self.raw) }
    }

    /// Calls this function with `args` and returns its results.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ArgumentCountMismatch`] or [`Error::TypeMismatch`] if
    /// the arguments do not match the function signature, and
    /// [`Error::Trap`] if execution traps or a host callback fails.
    pub fn call(&self, args: &[Value]) -> Result<SmallVec<[Value; 4]>, Error> {
        if let Some(ty) = self.unsupported_value {
            return Err(Error::UnsupportedValue(ty));
        }
        if args.len() != self.ty.params().len() {
            return Err(Error::ArgumentCountMismatch {
                expected: self.ty.params().len(),
                actual: args.len(),
            });
        }

        let mut raw_args: SmallVec<[RawVal; 8]> = SmallVec::with_capacity(args.len());
        for (value, expected) in args.iter().zip(self.ty.params()) {
            if value.ty() != *expected {
                return Err(Error::TypeMismatch {
                    expected: *expected,
                    found: value.ty(),
                });
            }
            if let Value::ExternRef(Some(reference)) = value
                && !Rc::ptr_eq(&self.store, reference.store_ref())
            {
                return Err(Error::StoreMismatch);
            }
            raw_args.push(value.to_raw()?);
        }

        let args_vec = if raw_args.is_empty() {
            RawVec::empty()
        } else {
            ffi::val_vec(&mut raw_args)
        };
        let mut raw_results: SmallVec<[RawVal; 8]> =
            SmallVec::from_elem(RawVal::zeroed(), self.ty.results().len());
        let mut results_vec = if raw_results.is_empty() {
            RawVec::empty()
        } else {
            ffi::val_vec(&mut raw_results)
        };

        // SAFETY: `self.raw` is a live function handle; the argument/result
        // vectors point to live initialized `RawVal` storage of matching length.
        let trap = unsafe {
            ffi::wasm_func_call(
                self.raw,
                ptr::from_ref(&args_vec),
                ptr::from_mut(&mut results_vec),
            )
        };
        if !trap.is_null() {
            let (message, frames) = ffi::take_trap(trap);
            return Err(Error::Trap { message, frames });
        }

        let mut results = SmallVec::with_capacity(raw_results.len());
        for (raw, expected) in raw_results.iter().zip(self.ty.results()) {
            let value = Value::from_raw(raw, &self.store)?;
            if value.ty() != *expected {
                return Err(Error::TypeMismatch {
                    expected: *expected,
                    found: value.ty(),
                });
            }
            results.push(value);
        }
        Ok(results)
    }

    /// Creates a function reference pointing at this function.
    ///
    /// # Errors
    ///
    /// Returns [`Error::AllocationFailed`] if WAMR cannot allocate the
    /// reference wrapper.
    pub fn as_func_ref(&self) -> Result<FuncRef, Error> {
        // SAFETY: `self.raw` is a live function handle; `wasm_func_as_ref`
        // allocates a new owned reference.
        let raw = unsafe { ffi::wasm_func_as_ref(self.raw) };
        FuncRef::from_raw_owned(raw, Rc::clone(&self.store)).ok_or(Error::AllocationFailed)
    }
}

impl FuncRef {
    /// Resolves this function reference to the referenced function handle.
    ///
    /// # Errors
    ///
    /// Returns [`Error::AllocationFailed`] or [`Error::InvalidMetadata`] if
    /// WAMR cannot materialize the referenced function.
    pub fn as_function(&self) -> Result<Function, Error> {
        // SAFETY: `self.raw` is a live function reference for this store;
        // `wasm_ref_as_func` allocates a new owned function wrapper.
        let raw = unsafe { ffi::wasm_ref_as_func(self.raw()) };
        if raw.is_null() {
            return Err(Error::AllocationFailed);
        }
        // SAFETY: `raw` is a live function wrapper; `wasm_func_type` returns
        // an owned copy of its type.
        let raw_type = unsafe { ffi::wasm_func_type(raw) };
        let ty = if raw_type.is_null() {
            Err(Error::InvalidMetadata)
        } else {
            // SAFETY: `raw_type` is a live owned function type.
            let ty = unsafe { crate::types::read_func_type(raw_type) };
            // SAFETY: `raw_type` is owned by this call.
            unsafe { ffi::wasm_functype_delete(raw_type) };
            ty
        };
        match ty {
            Ok(ty) => Ok(Function::from_ref(raw, ty, self.store())),
            Err(error) => {
                // SAFETY: `raw` is an owned function wrapper not stored yet.
                unsafe { ffi::wasm_func_delete(raw) };
                Err(error)
            }
        }
    }
}

/// # Safety
///
/// `env` must point to a live `HostFnEnv`, and `args`/`results` must be the
/// callback vectors supplied by WAMR.
unsafe extern "C" fn host_trampoline(
    env: *mut c_void,
    args: *const RawVec,
    results: *mut RawVec,
) -> *mut RawTrap {
    // SAFETY: `env` points to the `HostFnEnv` anchored in `StoreInner::host_envs`,
    // which stays alive for the entire lifetime of the WAMR store.
    let host = unsafe { &*env.cast::<HostFnEnv>() };
    let Some(store_inner) = host.store_inner.upgrade() else {
        return ffi::new_trap(host.store, "wasm store dropped");
    };
    let values = match read_host_args(args, &store_inner) {
        Ok(values) => values,
        Err(error) => return ffi::new_trap(host.store, &error.to_string()),
    };
    let returned = match (host.callback)(&values) {
        Ok(values) => values,
        Err(error) => return ffi::new_trap(host.store, &error.to_string()),
    };
    if let Err(error) = write_host_results(host, &store_inner, results, &returned) {
        return ffi::new_trap(host.store, &error.to_string());
    }
    ptr::null_mut()
}

fn read_host_args(
    args: *const RawVec,
    store: &Rc<StoreInner>,
) -> Result<SmallVec<[Value; 8]>, Error> {
    if args.is_null() {
        return Ok(SmallVec::new());
    }
    // SAFETY: WAMR passes a valid params vector to the host callback.
    let raw = unsafe { &*args };
    if raw.num_elems == 0 {
        return Ok(SmallVec::new());
    }
    if raw.data.is_null() {
        return Err(Error::InvalidMetadata);
    }
    let data = raw.data.cast::<RawVal>();
    // SAFETY: WAMR initialized `raw.num_elems` `wasm_val_t` entries at `data`.
    let values = unsafe { slice::from_raw_parts(data, raw.num_elems) };
    values
        .iter()
        .map(|val| Value::from_raw(val, store))
        .collect()
}

fn write_host_results(
    host: &HostFnEnv,
    store: &Rc<StoreInner>,
    results: *mut RawVec,
    returned: &[Value],
) -> Result<(), Error> {
    if returned.len() != host.result_types.len() {
        return Err(Error::ResultCountMismatch {
            expected: host.result_types.len(),
            actual: returned.len(),
        });
    }
    for (value, expected) in returned.iter().zip(&host.result_types) {
        if value.ty() != *expected {
            return Err(Error::TypeMismatch {
                expected: *expected,
                found: value.ty(),
            });
        }
        if let Value::ExternRef(Some(reference)) = value
            && !Rc::ptr_eq(store, reference.store_ref())
        {
            return Err(Error::StoreMismatch);
        }
    }
    if results.is_null() {
        return Err(Error::InvalidMetadata);
    }
    // SAFETY: WAMR passes a valid results vector to the host callback.
    let raw = unsafe { &mut *results };
    if returned.is_empty() {
        raw.num_elems = 0;
        return Ok(());
    }
    if raw.data.is_null() {
        return Err(Error::InvalidMetadata);
    }
    let data = raw.data.cast::<RawVal>();
    for (index, value) in returned.iter().enumerate() {
        // SAFETY: `data` points to WAMR's results buffer with capacity
        // `result_types.len()`; `index` is within that range.
        unsafe { data.add(index).write(value.to_raw()?) };
    }
    raw.num_elems = returned.len();
    Ok(())
}

pub(crate) fn create_host_function(
    store: Rc<StoreInner>,
    ty: FuncType,
    callback: impl Fn(&[Value]) -> Result<Vec<Value>, Error> + 'static,
) -> Result<Function, Error> {
    if let Some(unsupported) = first_unsupported_value(&ty) {
        return Err(Error::UnsupportedValue(unsupported));
    }

    // SAFETY: `ty` is a valid function type and the returned wrapper owns its
    // valtype vectors.
    let raw_type = unsafe { build_functype(&ty)? };
    let env = Rc::new(HostFnEnv {
        callback: Box::new(callback),
        store: store.raw(),
        store_inner: Rc::downgrade(&store),
        result_types: ty.results().to_vec(),
    });
    let env_pointer = Rc::as_ptr(&env).cast_mut().cast::<c_void>();
    // SAFETY: `store.raw()` is a live store, `raw_type` is valid for the call,
    // and `env_pointer` is anchored in `store` on success for the store's lifetime.
    let raw_func = unsafe {
        ffi::wasm_func_new_with_env(store.raw(), raw_type, host_trampoline, env_pointer, None)
    };
    // SAFETY: `wasm_func_new_with_env` copied the function type, so our
    // temporary type can be released.
    unsafe { ffi::wasm_functype_delete(raw_type) };
    if raw_func.is_null() {
        return Err(Error::AllocationFailed);
    }
    store.retain_host_env(env);
    Ok(Function {
        raw: raw_func,
        ty,
        unsupported_value: None,
        store,
        _imports: None,
    })
}

unsafe fn build_functype(ty: &FuncType) -> Result<*mut RawFuncType, Error> {
    // SAFETY: both helpers allocate owned C vectors.
    let mut params = unsafe { build_valtype_vec(ty.params())? };
    // SAFETY: same as above.
    let mut results = match unsafe { build_valtype_vec(ty.results()) } {
        Ok(results) => results,
        Err(error) => {
            // SAFETY: `params` is an initialized C vector owned here.
            unsafe { ffi::wasm_valtype_vec_delete(ptr::from_mut(&mut params)) };
            return Err(error);
        }
    };
    // SAFETY: both vectors are initialized and ownership transfers to the
    // function type on success.
    let raw =
        unsafe { ffi::wasm_functype_new(ptr::from_mut(&mut params), ptr::from_mut(&mut results)) };
    if raw.is_null() {
        return Err(Error::AllocationFailed);
    }
    Ok(raw)
}

unsafe fn build_valtype_vec(types: &[ValType]) -> Result<RawVec, Error> {
    let mut pointers = Vec::with_capacity(types.len());
    for ty in types {
        // SAFETY: `wasm_valtype_new` allocates an owned value type for a valid
        // kind.
        let raw = unsafe { ffi::wasm_valtype_new(ty.as_raw()) };
        if raw.is_null() {
            for pointer in pointers {
                // SAFETY: each pointer was allocated by `wasm_valtype_new`.
                unsafe { ffi::wasm_valtype_delete(pointer) };
            }
            return Err(Error::AllocationFailed);
        }
        pointers.push(raw);
    }
    let mut vector = RawVec::empty();
    if !pointers.is_empty() {
        // SAFETY: `pointers` holds `types.len()` valid value type pointers;
        // the C vector copies the pointer array and owns the elements.
        unsafe {
            ffi::wasm_valtype_vec_new(
                ptr::from_mut(&mut vector),
                pointers.len(),
                pointers.as_ptr(),
            );
        }
        if vector.data.is_null() {
            for pointer in pointers {
                // SAFETY: each pointer is still owned here because the C vector
                // initialization failed.
                unsafe { ffi::wasm_valtype_delete(pointer) };
            }
            return Err(Error::AllocationFailed);
        }
    }
    Ok(vector)
}
