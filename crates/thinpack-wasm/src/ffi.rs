//! Raw wasm-c-api bindings, dynamic loading, and ABI helpers for the external
//! WAMR shared library.

use std::env;
use std::ffi::{c_int, c_void};
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::sync::OnceLock;

use libloading::Library;

use crate::error::Error;

pub(crate) const WASM_I32: u8 = 0;
pub(crate) const WASM_I64: u8 = 1;
pub(crate) const WASM_F32: u8 = 2;
pub(crate) const WASM_F64: u8 = 3;
pub(crate) const WASM_V128: u8 = 4;
pub(crate) const WASM_EXTERNREF: u8 = 128;
pub(crate) const WASM_FUNCREF: u8 = 129;

pub(crate) const WASM_EXTERN_FUNC: u8 = 0;
pub(crate) const WASM_EXTERN_GLOBAL: u8 = 1;
pub(crate) const WASM_EXTERN_TABLE: u8 = 2;
pub(crate) const WASM_EXTERN_MEMORY: u8 = 3;

#[repr(C)]
pub(crate) struct RawEngine {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawStore {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawModule {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawInstance {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawFunc {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawMemory {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawGlobal {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawTable {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawTrap {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawRef {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawExtern {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawFuncType {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawValType {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawGlobalType {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawTableType {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawMemoryType {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawExternType {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawImportType {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawExportType {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawLimits {
    pub min: u32,
    pub max: u32,
}

/// Layout-compatible with WAMR's `wasm_*_vec_t` (a `Vector` prefix).
#[repr(C)]
pub(crate) struct RawVec {
    pub size: usize,
    pub data: *mut c_void,
    pub num_elems: usize,
    pub size_of_elem: usize,
    pub lock: *mut c_void,
}

impl RawVec {
    pub(crate) const fn empty() -> Self {
        Self {
            size: 0,
            data: ptr::null_mut(),
            num_elems: 0,
            size_of_elem: 0,
            lock: ptr::null_mut(),
        }
    }
}

/// Layout-compatible with upstream WAMR's `wasm_val_t` (16 bytes, 8-byte
/// aligned): a kind byte, 7 padding bytes, and an 8-byte union payload.
///
/// The payload is stored as one native-endian word so Rust never has to read
/// a C union; byte helpers below preserve the C union overlay semantics.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawVal {
    pub kind: u8,
    padding: [u8; 7],
    pub payload: u64,
}

impl RawVal {
    pub(crate) const fn zeroed() -> Self {
        Self {
            kind: 0,
            padding: [0; 7],
            payload: 0,
        }
    }

    pub(crate) const fn i32(value: i32) -> Self {
        let bytes = value.to_ne_bytes();
        Self {
            kind: WASM_I32,
            padding: [0; 7],
            payload: u64::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3], 0, 0, 0, 0]),
        }
    }

    pub(crate) const fn i64(value: i64) -> Self {
        Self {
            kind: WASM_I64,
            padding: [0; 7],
            payload: u64::from_ne_bytes(value.to_ne_bytes()),
        }
    }

    pub(crate) const fn f32(value: f32) -> Self {
        let bytes = value.to_bits().to_ne_bytes();
        Self {
            kind: WASM_F32,
            padding: [0; 7],
            payload: u64::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3], 0, 0, 0, 0]),
        }
    }

    pub(crate) const fn f64(value: f64) -> Self {
        Self {
            kind: WASM_F64,
            padding: [0; 7],
            payload: u64::from_ne_bytes(value.to_bits().to_ne_bytes()),
        }
    }

    pub(crate) fn reference(kind: u8, value: *mut c_void) -> Self {
        Self {
            kind,
            padding: [0; 7],
            payload: pack_pointer(value),
        }
    }

    pub(crate) const fn as_i32(&self) -> i32 {
        let bytes = self.payload.to_ne_bytes();
        i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    pub(crate) const fn as_i64(&self) -> i64 {
        i64::from_ne_bytes(self.payload.to_ne_bytes())
    }

    pub(crate) const fn as_f32(&self) -> f32 {
        let bytes = self.payload.to_ne_bytes();
        f32::from_bits(u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub(crate) const fn as_f64(&self) -> f64 {
        f64::from_bits(u64::from_ne_bytes(self.payload.to_ne_bytes()))
    }

    pub(crate) fn as_reference(&self) -> *mut c_void {
        unpack_pointer(self.payload)
    }
}

const _: () = assert!(size_of::<RawVal>() == 16);
const _: () = assert!(align_of::<RawVal>() == 8);

fn pack_pointer(pointer: *mut c_void) -> u64 {
    u64::try_from(pointer.expose_provenance()).unwrap_or_default()
}

fn unpack_pointer(value: u64) -> *mut c_void {
    match usize::try_from(value) {
        Ok(address) if address != 0 => ptr::with_exposed_provenance_mut(address),
        _ => ptr::null_mut(),
    }
}

pub(crate) const fn externref_null_pointer() -> *mut c_void {
    ptr::with_exposed_provenance_mut(usize::MAX)
}

pub(crate) type RawHostCallback = unsafe extern "C" fn(
    env: *mut c_void,
    args: *const RawVec,
    results: *mut RawVec,
) -> *mut RawTrap;

macro_rules! resolve_symbol {
    ($library:expr, $name:ident, $ty:ty) => {{
        // SAFETY: `$name` names a wasm-c-api function whose exact C signature
        // is `$ty`; the returned symbol borrows `$library`, which stays alive
        // in the process-wide `Runtime`.
        unsafe { $library.get::<$ty>(concat!(stringify!($name), "\0").as_bytes()) }
            .map(|symbol| *symbol)
            .map_err(|error| format!("failed to resolve `{}`: {error}", stringify!($name)))
    }};
}

macro_rules! define_wamr_api {
    ($(fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty;)*) => {
        struct WamrApi {
            $($name: unsafe extern "C" fn($($ty),*) -> $ret,)*
        }

        impl WamrApi {
            fn resolve(library: &Library) -> Result<Self, String> {
                Ok(Self {
                    $(
                        $name: resolve_symbol!(
                            library,
                            $name,
                            unsafe extern "C" fn($($ty),*) -> $ret
                        )?,
                    )*
                })
            }
        }

        $(
            /// # Safety
            ///
            /// Callers must uphold the corresponding upstream WAMR
            /// wasm-c-api pointer and lifetime contracts.
            pub(crate) unsafe fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: `WasmEngine::new` loads the runtime before any handle
                // can call into wasm-c-api, and callers uphold the upstream C
                // API pointer and lifetime contracts.
                unsafe { (api().$name)($($arg),*) }
            }
        )*
    };
}

define_wamr_api! {
    fn wasm_engine_new() -> *mut RawEngine;
    fn wasm_engine_delete(engine: *mut RawEngine) -> ();
    fn wasm_store_new(engine: *mut RawEngine) -> *mut RawStore;
    fn wasm_store_delete(store: *mut RawStore) -> ();
    fn wasm_runtime_set_log_level(level: c_int) -> ();

    fn wasm_byte_vec_delete(v: *mut RawVec) -> ();

    fn wasm_module_new(store: *mut RawStore, binary: *const RawVec) -> *mut RawModule;
    fn wasm_module_delete(module: *mut RawModule) -> ();
    fn wasm_module_validate(store: *mut RawStore, binary: *const RawVec) -> bool;
    fn wasm_module_imports(module: *const RawModule, out: *mut RawVec) -> ();
    fn wasm_module_exports(module: *const RawModule, out: *mut RawVec) -> ();

    fn wasm_importtype_vec_delete(v: *mut RawVec) -> ();
    fn wasm_exporttype_vec_delete(v: *mut RawVec) -> ();
    fn wasm_importtype_module(it: *const RawImportType) -> *const RawVec;
    fn wasm_importtype_name(it: *const RawImportType) -> *const RawVec;
    fn wasm_importtype_type(it: *const RawImportType) -> *const RawExternType;
    fn wasm_exporttype_name(et: *const RawExportType) -> *const RawVec;
    fn wasm_exporttype_type(et: *const RawExportType) -> *const RawExternType;

    fn wasm_externtype_kind(t: *const RawExternType) -> u8;
    fn wasm_externtype_as_functype_const(t: *const RawExternType) -> *const RawFuncType;
    fn wasm_externtype_as_globaltype_const(t: *const RawExternType) -> *const RawGlobalType;
    fn wasm_externtype_as_tabletype_const(t: *const RawExternType) -> *const RawTableType;
    fn wasm_externtype_as_memorytype_const(t: *const RawExternType) -> *const RawMemoryType;

    fn wasm_functype_params(ft: *const RawFuncType) -> *const RawVec;
    fn wasm_functype_results(ft: *const RawFuncType) -> *const RawVec;
    fn wasm_valtype_kind(vt: *const RawValType) -> u8;
    fn wasm_globaltype_content(gt: *const RawGlobalType) -> *const RawValType;
    fn wasm_globaltype_mutability(gt: *const RawGlobalType) -> u8;
    fn wasm_tabletype_element(tt: *const RawTableType) -> *const RawValType;
    fn wasm_tabletype_limits(tt: *const RawTableType) -> *const RawLimits;
    fn wasm_memorytype_limits(mt: *const RawMemoryType) -> *const RawLimits;

    fn wasm_valtype_new(kind: u8) -> *mut RawValType;
    fn wasm_valtype_delete(val_type: *mut RawValType) -> ();
    fn wasm_valtype_vec_new(out: *mut RawVec, size: usize, data: *const *mut RawValType) -> ();
    fn wasm_valtype_vec_delete(v: *mut RawVec) -> ();
    fn wasm_functype_new(params: *mut RawVec, results: *mut RawVec) -> *mut RawFuncType;
    fn wasm_functype_delete(func_type: *mut RawFuncType) -> ();

    fn wasm_func_new_with_env(
        store: *mut RawStore,
        func_type: *const RawFuncType,
        callback: RawHostCallback,
        env: *mut c_void,
        finalizer: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> *mut RawFunc;
    fn wasm_func_call(
        func: *const RawFunc,
        params: *const RawVec,
        results: *mut RawVec,
    ) -> *mut RawTrap;
    fn wasm_func_delete(func: *mut RawFunc) -> ();
    fn wasm_func_copy(func: *const RawFunc) -> *mut RawFunc;
    fn wasm_func_as_ref(func: *mut RawFunc) -> *mut RawRef;
    fn wasm_ref_as_func(reference: *mut RawRef) -> *mut RawFunc;
    fn wasm_func_type(func: *const RawFunc) -> *mut RawFuncType;
    fn wasm_func_as_extern(func: *mut RawFunc) -> *mut RawExtern;

    fn wasm_globaltype_new(val_type: *mut RawValType, mutability: u8) -> *mut RawGlobalType;
    fn wasm_globaltype_delete(global_type: *mut RawGlobalType) -> ();
    fn wasm_global_new(
        store: *mut RawStore,
        global_type: *const RawGlobalType,
        init: *const RawVal,
    ) -> *mut RawGlobal;
    fn wasm_global_get(global: *const RawGlobal, out: *mut RawVal) -> ();
    fn wasm_global_set(global: *mut RawGlobal, value: *const RawVal) -> ();
    fn wasm_global_delete(global: *mut RawGlobal) -> ();
    fn wasm_global_copy(global: *const RawGlobal) -> *mut RawGlobal;
    fn wasm_global_as_extern(global: *mut RawGlobal) -> *mut RawExtern;

    fn wasm_table_get(table: *const RawTable, index: u32) -> *mut RawRef;
    fn wasm_table_set(table: *mut RawTable, index: u32, reference: *mut RawRef) -> bool;
    fn wasm_table_grow(table: *mut RawTable, delta: u32, init: *mut RawRef) -> bool;
    fn wasm_table_size(table: *const RawTable) -> u32;
    fn wasm_table_delete(table: *mut RawTable) -> ();
    fn wasm_table_copy(table: *const RawTable) -> *mut RawTable;

    fn wasm_memory_data(memory: *mut RawMemory) -> *mut u8;
    fn wasm_memory_data_size(memory: *const RawMemory) -> usize;
    fn wasm_memory_size(memory: *const RawMemory) -> u32;
    fn wasm_memory_grow(memory: *mut RawMemory, delta: u32) -> bool;
    fn wasm_memory_delete(memory: *mut RawMemory) -> ();
    fn wasm_memory_copy(memory: *const RawMemory) -> *mut RawMemory;

    fn wasm_extern_vec_delete(v: *mut RawVec) -> ();
    fn wasm_extern_as_func(external: *mut RawExtern) -> *mut RawFunc;
    fn wasm_extern_as_global(external: *mut RawExtern) -> *mut RawGlobal;
    fn wasm_extern_as_table(external: *mut RawExtern) -> *mut RawTable;
    fn wasm_extern_as_memory(external: *mut RawExtern) -> *mut RawMemory;

    fn wasm_instance_new_with_args(
        store: *mut RawStore,
        module: *const RawModule,
        imports: *const RawVec,
        trap: *mut *mut RawTrap,
        stack_size: u32,
        heap_size: u32,
    ) -> *mut RawInstance;
    fn wasm_instance_delete(instance: *mut RawInstance) -> ();
    fn wasm_instance_exports(instance: *const RawInstance, out: *mut RawVec) -> ();

    fn wasm_trap_new(store: *mut RawStore, message: *const RawVec) -> *mut RawTrap;
    fn wasm_trap_delete(trap: *mut RawTrap) -> ();
    fn wasm_trap_message(trap: *const RawTrap, out: *mut RawVec) -> ();

    fn wasm_ref_copy(reference: *const RawRef) -> *mut RawRef;
    fn wasm_ref_delete(reference: *mut RawRef) -> ();
}

struct Runtime {
    _library: Library,
    api: WamrApi,
}

static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();

pub(crate) fn load_api() -> Result<(), Error> {
    match RUNTIME.get_or_init(load_runtime) {
        Ok(_) => Ok(()),
        Err(message) => Err(Error::RuntimeUnavailable(message.clone())),
    }
}

fn api() -> &'static WamrApi {
    RUNTIME
        .get()
        .and_then(|runtime| runtime.as_ref().ok())
        .map(|runtime| &runtime.api)
        .expect("WAMR runtime must be loaded before calling wasm-c-api")
}

struct Candidate {
    description: String,
    location: PathBuf,
}

fn load_runtime() -> Result<Runtime, String> {
    let mut failures = Vec::new();
    for candidate in library_candidates() {
        match load_candidate(&candidate) {
            Ok(runtime) => return Ok(runtime),
            Err(error) => failures.push(format!("{}: {error}", candidate.description)),
        }
    }
    Err(format!(
        "could not load the WAMR wasm-c-api shared library; tried {}",
        failures.join("; ")
    ))
}

fn load_candidate(candidate: &Candidate) -> Result<Runtime, String> {
    // SAFETY: loading a shared library executes its initializers. The library
    // is selected by the embedder via `THINPACK_WAMR_LIB` or standard runtime
    // search locations, and stays loaded for the process lifetime.
    let library = unsafe { Library::new(candidate.location.as_os_str()) }
        .map_err(|error| format!("failed to open library: {error}"))?;
    let api = WamrApi::resolve(&library)?;
    Ok(Runtime {
        _library: library,
        api,
    })
}

fn library_candidates() -> Vec<Candidate> {
    let mut candidates = Vec::new();
    if let Some(path) = env::var_os("THINPACK_WAMR_LIB")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
    {
        candidates.push(Candidate {
            description: format!("THINPACK_WAMR_LIB={}", path.display()),
            location: path,
        });
    }
    if let Ok(executable) = env::current_exe()
        && let Some(directory) = executable.parent()
    {
        for &name in library_file_names() {
            let path = directory.join(name);
            candidates.push(Candidate {
                description: format!("next to executable ({})", path.display()),
                location: path,
            });
        }
    }
    for &name in library_file_names() {
        candidates.push(Candidate {
            description: format!("loader search for `{name}`"),
            location: PathBuf::from(name),
        });
    }
    candidates
}

#[cfg(target_os = "windows")]
const fn library_file_names() -> &'static [&'static str] {
    &["iwasm.dll", "libiwasm.dll", "wamr.dll", "libwamr.dll"]
}

#[cfg(target_vendor = "apple")]
const fn library_file_names() -> &'static [&'static str] {
    &["libiwasm.dylib", "libwamr.dylib"]
}

#[cfg(all(unix, not(target_vendor = "apple")))]
const fn library_file_names() -> &'static [&'static str] {
    &[
        "libiwasm.so",
        "libiwasm.so.2",
        "libwamr.so",
        "libwamr.so.2",
        "libiwasm.so.2.4.6",
    ]
}

#[cfg(not(any(unix, windows)))]
const fn library_file_names() -> &'static [&'static str] {
    &["libiwasm.so", "libiwasm.dylib", "iwasm.dll"]
}

pub(crate) const fn byte_vec(bytes: &[u8]) -> RawVec {
    RawVec {
        size: bytes.len(),
        data: bytes.as_ptr().cast_mut().cast(),
        num_elems: bytes.len(),
        size_of_elem: 1,
        lock: ptr::null_mut(),
    }
}

pub(crate) const fn extern_vec(externs: &mut [*mut RawExtern]) -> RawVec {
    RawVec {
        size: externs.len(),
        data: externs.as_mut_ptr().cast(),
        num_elems: externs.len(),
        size_of_elem: size_of::<*mut RawExtern>(),
        lock: ptr::null_mut(),
    }
}

pub(crate) const fn val_vec(values: &mut [RawVal]) -> RawVec {
    RawVec {
        size: values.len(),
        data: values.as_mut_ptr().cast(),
        num_elems: values.len(),
        size_of_elem: size_of::<RawVal>(),
        lock: ptr::null_mut(),
    }
}

pub(crate) fn take_trap_message(trap: *mut RawTrap) -> String {
    let mut message = RawVec::empty();
    // SAFETY: `trap` is non-null and owned by the caller; WAMR initializes
    // `message` as an owned byte vector.
    unsafe { wasm_trap_message(trap, ptr::from_mut(&mut message)) };
    let bytes = if message.data.is_null() || message.num_elems == 0 {
        Vec::new()
    } else {
        // SAFETY: WAMR initialized `message.data` with `message.num_elems` bytes.
        unsafe { slice::from_raw_parts(message.data.cast::<u8>(), message.num_elems) }.to_vec()
    };
    // SAFETY: `message` was initialized by `wasm_trap_message`.
    unsafe { wasm_byte_vec_delete(ptr::from_mut(&mut message)) };
    // SAFETY: `trap` is owned by the caller and non-null.
    unsafe { wasm_trap_delete(trap) };
    let mut text = String::from_utf8_lossy(&bytes)
        .trim_end_matches('\0')
        .to_owned();
    if text.starts_with("Exception: ") {
        text.drain(.."Exception: ".len());
    }
    if text.is_empty() {
        "WebAssembly trap".to_owned()
    } else {
        text
    }
}

pub(crate) fn new_trap(store: *mut RawStore, message: &str) -> *mut RawTrap {
    let bytes = if message.is_empty() {
        "WebAssembly host error"
    } else {
        message
    };
    let message_vec = byte_vec(bytes.as_bytes());
    // SAFETY: `store` is a live store pointer and `wasm_trap_new` copies the
    // message bytes before returning.
    unsafe { wasm_trap_new(store, ptr::from_ref(&message_vec)) }
}
