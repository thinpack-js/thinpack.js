//! Runtime engine and store ownership.

use std::cell::RefCell;
use std::ffi::c_void;
use std::fmt;
use std::ptr;
use std::rc::Rc;

use crate::error::Error;
use crate::ffi::{self, RawEngine, RawStore, RawTrap, RawVec};
use crate::function::{self, Function, HostFnEnv};
use crate::global::{self, Global};
use crate::imports::{self, Extern, Imports};
use crate::instance::Instance;
use crate::memory::Memory;
use crate::module::Module;
use crate::types::{FuncType, Limits, memory_limits_compatible};
use crate::value::{ExternRef, HostExternRef, Value};

/// WASM operand stack size passed to WAMR.
///
/// WAMR allocates this stack from its global heap rather than linear memory,
/// so it does not change an exported memory's size or limits. One MiB matches
/// Node/V8's stack budget for ordinary modules; WAMR's embedded-oriented
/// 32 KiB default overflows during `qrllib`'s Emscripten initialization.
const DEFAULT_STACK_SIZE: u32 = 1024 * 1024;

struct EngineInner {
    raw: *mut RawEngine,
}

impl Drop for EngineInner {
    fn drop(&mut self) {
        // SAFETY: this is the last owning reference to the WAMR engine.
        unsafe { ffi::wasm_engine_delete(self.raw) };
    }
}

pub(crate) struct StoreInner {
    raw: *mut RawStore,
    // Anchors every `HostFnEnv` created in this store so any `Function`,
    // `FuncRef`, `Table`, or `Instance` holding `Rc<StoreInner>` keeps the
    // callback environment alive for the full lifetime of the WAMR store.
    // `StoreInner::drop` deletes `self.raw` before Rust drops struct fields,
    // so `host_envs` and `host_extern_refs` are released strictly after
    // `wasm_store_delete`.
    host_envs: RefCell<Vec<Rc<HostFnEnv>>>,
    #[expect(
        clippy::vec_box,
        reason = "opaque HostExternRef pointers handed to WAMR must remain stable across growth"
    )]
    host_extern_refs: RefCell<Vec<Box<HostExternRef>>>,
    _engine: Rc<EngineInner>,
}

impl StoreInner {
    pub(crate) const fn raw(&self) -> *mut RawStore {
        self.raw
    }

    pub(crate) fn retain_host_env(&self, env: Rc<HostFnEnv>) {
        self.host_envs.borrow_mut().push(env);
    }

    pub(crate) fn alloc_extern_ref(self: &Rc<Self>, host_info: *mut c_void) -> ExternRef {
        let host_ref = HostExternRef::new_boxed(host_info);
        let raw = ptr::NonNull::from(host_ref.as_ref());
        self.host_extern_refs.borrow_mut().push(host_ref);
        ExternRef::from_host_ref(raw, Rc::clone(self))
    }
}

impl Drop for StoreInner {
    fn drop(&mut self) {
        // SAFETY: this is the last owning reference to the WAMR store; its
        // engine reference is kept alive until after this destructor runs.
        unsafe { ffi::wasm_store_delete(self.raw) };
    }
}

/// The WAMR runtime engine.
///
/// WAMR has a process-wide singleton engine behind `wasm_engine_new`, with
/// reference-counted handles. `WasmEngine` owns one such handle and must
/// outlive all stores created from it.
pub struct WasmEngine {
    inner: Rc<EngineInner>,
}

impl fmt::Debug for WasmEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("WasmEngine").finish_non_exhaustive()
    }
}

impl WasmEngine {
    /// Loads the external WAMR shared library if necessary and initializes
    /// the runtime engine.
    ///
    /// The library is looked up in `THINPACK_WAMR_LIB`, next to the current
    /// executable, and then through the platform loader search path. Loading
    /// is cached for the process lifetime.
    ///
    /// # Errors
    ///
    /// Returns [`Error::RuntimeUnavailable`] if the WAMR shared library or a
    /// required wasm-c-api symbol cannot be loaded, or
    /// [`Error::RuntimeCreationFailed`] if WAMR cannot initialize.
    pub fn new() -> Result<Self, Error> {
        ffi::load_api()?;
        // SAFETY: WAMR's engine constructor takes no pointers and returns an
        // owned reference-counted handle after the runtime library is loaded.
        let raw = unsafe { ffi::wasm_engine_new() };
        if raw.is_null() {
            return Err(Error::RuntimeCreationFailed);
        }
        // Keep WAMR's own diagnostics out of host stderr; callers inspect
        // structured compile/trap errors instead.
        // SAFETY: `wasm_runtime_set_log_level` only updates a global log level.
        unsafe { ffi::wasm_runtime_set_log_level(0) };
        Ok(Self {
            inner: Rc::new(EngineInner { raw }),
        })
    }

    /// Creates a new store backed by this engine.
    ///
    /// WAMR stores are bound to the thread that creates them; this crate's
    /// handles are deliberately not `Send` or `Sync`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::RuntimeCreationFailed`] if WAMR cannot create a store.
    pub fn store(&self) -> Result<WasmStore, Error> {
        // SAFETY: the engine handle in `self.inner` is live for the duration
        // of this call.
        let raw = unsafe { ffi::wasm_store_new(self.inner.raw) };
        if raw.is_null() {
            return Err(Error::RuntimeCreationFailed);
        }
        Ok(WasmStore {
            inner: Rc::new(StoreInner {
                raw,
                host_envs: RefCell::new(Vec::new()),
                host_extern_refs: RefCell::new(Vec::new()),
                _engine: Rc::clone(&self.inner),
            }),
        })
    }
}

/// A WAMR store that owns compiled modules and instantiated modules.
///
/// All [`Module`], [`Instance`], [`Function`], [`crate::Memory`],
/// [`crate::Global`] and [`crate::Table`] handles keep their originating store
/// alive.
pub struct WasmStore {
    inner: Rc<StoreInner>,
}

impl fmt::Debug for WasmStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("WasmStore").finish_non_exhaustive()
    }
}

impl WasmStore {
    fn store_ptr(&self) -> *mut RawStore {
        self.inner.raw()
    }

    /// Validates a WebAssembly binary without keeping a compiled module.
    #[must_use]
    pub fn validate(&self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let binary = ffi::byte_vec(bytes);
        // SAFETY: the store is live and `binary` points to `bytes` for the
        // duration of the call; WAMR copies the input.
        unsafe { ffi::wasm_module_validate(self.store_ptr(), ptr::from_ref(&binary)) }
    }

    /// Validates and compiles a WebAssembly binary.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Compile`] when the binary is invalid, and
    /// [`Error::InvalidMetadata`] if its import/export metadata cannot be
    /// read. Upstream WAMR's wasm-c-api does not expose the detailed loader
    /// error string, so compile errors carry a generic message.
    pub fn compile(&self, bytes: &[u8]) -> Result<Module, Error> {
        if bytes.is_empty() {
            return Err(Error::Compile("empty WebAssembly module".to_owned()));
        }
        let binary = ffi::byte_vec(bytes);
        // SAFETY: the store is live and `binary` points to `bytes` for the
        // duration of the call; WAMR clones the input into the module.
        let raw = unsafe { ffi::wasm_module_new(self.store_ptr(), ptr::from_ref(&binary)) };
        if raw.is_null() {
            // Upstream WAMR validates module bytes internally but does not
            // expose the loader's error message through wasm-c-api.
            return Err(Error::Compile("invalid WebAssembly module".to_owned()));
        }
        // SAFETY: `raw` is a validated module handle owned by the store.
        let imports = match unsafe { crate::types::read_imports(raw) } {
            Ok(imports) => imports,
            Err(error) => {
                // SAFETY: `raw` is still owned by the store; WAMR's delete is
                // a no-op until store teardown.
                unsafe { ffi::wasm_module_delete(raw) };
                return Err(error);
            }
        };
        // SAFETY: `raw` is a validated module handle owned by the store.
        let exports = match unsafe { crate::types::read_exports(raw) } {
            Ok(exports) => exports,
            Err(error) => {
                // SAFETY: same as above.
                unsafe { ffi::wasm_module_delete(raw) };
                return Err(error);
            }
        };
        Ok(Module::new(raw, Rc::clone(&self.inner), imports, exports))
    }

    /// Instantiates `module` with the supplied host imports.
    ///
    /// The module must have been compiled by this store. Imported functions,
    /// globals and memories are supported; WAMR's wasm-c-api build cannot link
    /// imported tables, so table imports fail with
    /// [`Error::UnsupportedImport`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::StoreMismatch`] when `module` or an imported memory
    /// belongs to another store, [`Error::ImportMissing`],
    /// [`Error::ImportTypeMismatch`] or [`Error::UnsupportedImport`] for
    /// invalid imports, [`Error::Trap`] if instantiation traps (such as in a
    /// start function), and [`Error::Instantiate`] when WAMR rejects
    /// instantiation without a trap.
    pub fn instantiate(&self, module: &Module, imports: Imports) -> Result<Instance, Error> {
        if !Rc::ptr_eq(&self.inner, module.store()) {
            return Err(Error::StoreMismatch);
        }

        let mut raw_imports = Vec::with_capacity(module.imports().len());
        for import in module.imports() {
            let value =
                imports
                    .find(&import.module, &import.name)
                    .ok_or_else(|| Error::ImportMissing {
                        module: import.module.clone(),
                        name: import.name.clone(),
                    })?;
            if value.kind() != import.ty.kind() {
                return Err(imports::import_type_mismatch(&import.module, &import.name));
            }
            match (&import.ty, value) {
                (crate::types::ExternType::Func(expected), Extern::Func(function)) => {
                    if function.ty() != expected {
                        return Err(imports::import_type_mismatch(&import.module, &import.name));
                    }
                    raw_imports.push(function.as_extern_ptr());
                }
                (crate::types::ExternType::Global(expected), Extern::Global(global)) => {
                    if global.ty() != *expected {
                        return Err(imports::import_type_mismatch(&import.module, &import.name));
                    }
                    raw_imports.push(global.as_extern_ptr());
                }
                (crate::types::ExternType::Memory(expected), Extern::Memory(memory)) => {
                    if !Rc::ptr_eq(&self.inner, memory.store_ref()) {
                        return Err(Error::StoreMismatch);
                    }
                    if !memory_limits_compatible(memory.size(), memory.max_pages(), expected.limits)
                    {
                        return Err(imports::import_type_mismatch(&import.module, &import.name));
                    }
                    raw_imports.push(memory.as_extern_ptr());
                }
                (crate::types::ExternType::Table(_), _) => {
                    return Err(Error::UnsupportedImport {
                        module: import.module.clone(),
                        name: import.name.clone(),
                        kind: import.ty.kind(),
                    });
                }
                _ => {
                    return Err(imports::import_type_mismatch(&import.module, &import.name));
                }
            }
        }

        let imports_vec = ffi::extern_vec(&mut raw_imports);
        let mut trap: *mut RawTrap = ptr::null_mut();
        // Use a zero host-managed heap: WAMR otherwise inserts an app heap into
        // linear memory 0, changing the exported memory's initial size and
        // maximum. The operand stack is global-heap memory instead.
        // SAFETY: the store and module are live and belong to the same store;
        // `imports_vec` points to live extern pointers kept alive by the
        // instance's import keepalive after this call.
        let raw_instance = unsafe {
            ffi::wasm_instance_new_with_args(
                self.store_ptr(),
                module.raw(),
                ptr::from_ref(&imports_vec),
                ptr::from_mut(&mut trap),
                DEFAULT_STACK_SIZE,
                0,
            )
        };
        if raw_instance.is_null() {
            if trap.is_null() {
                return Err(Error::Instantiate(
                    "WebAssembly instantiation failed".to_owned(),
                ));
            }
            let (message, frames) = ffi::take_trap(trap);
            return Err(Error::Trap { message, frames });
        }

        let mut export_ptrs = RawVec::empty();
        // SAFETY: `raw_instance` is live; `export_ptrs` is an empty output
        // vector that WAMR populates with owned copies of the exports.
        unsafe { ffi::wasm_instance_exports(raw_instance, ptr::from_mut(&mut export_ptrs)) };
        if export_ptrs.num_elems != module.exports().len() {
            // SAFETY: `export_ptrs` was initialized by `wasm_instance_exports`.
            unsafe { ffi::wasm_extern_vec_delete(ptr::from_mut(&mut export_ptrs)) };
            return Err(Error::Instantiate("unexpected export count".to_owned()));
        }

        let keepalive = Rc::new(imports.into_values());
        Ok(Instance::new(
            raw_instance,
            Rc::clone(&self.inner),
            module.exports().to_vec(),
            export_ptrs,
            keepalive,
        ))
    }

    /// Creates a host function import.
    ///
    /// The callback receives the wasm arguments and returns the wasm results.
    /// Numeric and externref values are supported; `v128` and `funcref` host
    /// signatures are rejected because upstream WAMR's C callback bridge
    /// cannot marshal them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedValue`] for a `v128` or `funcref`
    /// parameter/result type and [`Error::AllocationFailed`] if WAMR cannot
    /// create the function.
    pub fn host_func<F>(&self, ty: FuncType, callback: F) -> Result<Function, Error>
    where
        F: Fn(&[Value]) -> Result<Vec<Value>, Error> + 'static,
    {
        function::create_host_function(Rc::clone(&self.inner), ty, callback)
    }

    /// Creates a host global import.
    ///
    /// WAMR's C API only links numeric (`i32`/`i64`/`f32`/`f64`) host-created
    /// globals; other value types must be exported by a module.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedValue`] for non-numeric types,
    /// [`Error::TypeMismatch`] if `value` does not match `ty`, and
    /// [`Error::AllocationFailed`] if WAMR cannot create the global.
    pub fn host_global(&self, ty: crate::types::GlobalType, value: Value) -> Result<Global, Error> {
        if global::host_global_unsupported(ty.value) {
            return Err(Error::UnsupportedValue(ty.value));
        }
        if value.ty() != ty.value {
            return Err(Error::TypeMismatch {
                expected: ty.value,
                found: value.ty(),
            });
        }
        // SAFETY: `ty.value` is a valid value kind and this allocates an owned
        // C value type.
        let raw_val_type = unsafe { ffi::wasm_valtype_new(ty.value.as_raw()) };
        if raw_val_type.is_null() {
            return Err(Error::AllocationFailed);
        }
        // SAFETY: `raw_val_type` is a valid freshly allocated value type and
        // ownership transfers to the new global type.
        let raw_global_type =
            unsafe { ffi::wasm_globaltype_new(raw_val_type, u8::from(ty.mutable)) };
        if raw_global_type.is_null() {
            // SAFETY: `wasm_globaltype_new` returned null without taking
            // ownership of `raw_val_type`.
            unsafe { ffi::wasm_valtype_delete(raw_val_type) };
            return Err(Error::AllocationFailed);
        }
        let raw_value = value.into_raw()?;
        // SAFETY: the store is live, `raw_global_type` is valid, and
        // `raw_value` matches its value type.
        let raw_global = unsafe {
            ffi::wasm_global_new(self.store_ptr(), raw_global_type, ptr::from_ref(&raw_value))
        };
        // SAFETY: `wasm_global_new` copied the type, so the temporary global
        // type can be released.
        unsafe { ffi::wasm_globaltype_delete(raw_global_type) };
        if raw_global.is_null() {
            return Err(Error::AllocationFailed);
        }
        Ok(Global::from_host(raw_global, ty, Rc::clone(&self.inner)))
    }

    /// Creates a host-owned linear memory import with the given page limits.
    ///
    /// The returned [`Memory`] is owned by this store and can be read, written,
    /// grown, cloned via [`Memory::try_clone`], and imported into one or more
    /// instances in the same store.
    ///
    /// # Errors
    ///
    /// Returns [`Error::AllocationFailed`] if `limits` are invalid (such as
    /// `min > max` or exceeding WebAssembly's 65,536-page maximum) or if WAMR
    /// cannot allocate the backing linear memory, and
    /// [`Error::HostMemoryUnsupported`] when running against an unpatched WAMR
    /// library whose `wasm_memory_new` stub does not allocate linear memory.
    pub fn host_memory(&self, limits: Limits) -> Result<Memory, Error> {
        const MAX_MEMORY_PAGES: u32 = 65_536;
        if limits.min > MAX_MEMORY_PAGES
            || limits
                .max
                .is_some_and(|max| max > MAX_MEMORY_PAGES || limits.min > max)
        {
            return Err(Error::AllocationFailed);
        }
        let raw_limits = ffi::RawLimits {
            min: limits.min,
            max: limits.max.unwrap_or(u32::MAX),
        };
        // SAFETY: `raw_limits` is a valid initialized `wasm_limits_t`.
        let raw_type = unsafe { ffi::wasm_memorytype_new(ptr::from_ref(&raw_limits)) };
        if raw_type.is_null() {
            return Err(Error::AllocationFailed);
        }
        // SAFETY: the store is live and `raw_type` is a valid memory type.
        let raw_memory = unsafe { ffi::wasm_memory_new(self.store_ptr(), raw_type) };
        // SAFETY: `wasm_memory_new` copied the type, so the temporary type can
        // be released.
        unsafe { ffi::wasm_memorytype_delete(raw_type) };
        if raw_memory.is_null() {
            return Err(Error::AllocationFailed);
        }
        let memory = Memory::from_host(raw_memory, limits.max, Rc::clone(&self.inner));
        // Detect unpatched upstream WAMR where `wasm_memory_new` returns a
        // wrapper with no backing linear memory (`inst_comm_rt == NULL`).
        let has_backing = if limits.min > 0 {
            memory.data_size() > 0
        } else {
            // SAFETY: `raw_memory` is live and owned by `memory`.
            unsafe { ffi::wasm_memory_grow(raw_memory, 0) }
        };
        if !has_backing {
            return Err(Error::HostMemoryUnsupported);
        }
        Ok(memory)
    }

    /// Creates an opaque host reference for use as a WebAssembly `externref`,
    /// owned by this store and freed when the store drops.
    #[must_use]
    pub fn extern_ref(&self, host_info: *mut c_void) -> ExternRef {
        self.inner.alloc_extern_ref(host_info)
    }
}
