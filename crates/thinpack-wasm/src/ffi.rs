//! Raw wasm-c-api bindings, dynamic/static loading, and ABI helpers for WAMR.

#[cfg(not(any(feature = "dynamic-wamr", feature = "static-wamr")))]
compile_error!("thinpack-wasm requires either the `dynamic-wamr` or `static-wamr` feature");

use std::ffi::{c_int, c_void};
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr;
use std::slice;

#[cfg(not(feature = "static-wamr"))]
use libloading::Library;

use crate::error::{Error, TrapFrame};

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

macro_rules! opaque_raw_type {
    ($($name:ident),+ $(,)?) => {
        $(
            #[repr(C)]
            pub(crate) struct $name {
                _private: [u8; 0],
            }
        )+
    };
}

opaque_raw_type!(
    RawEngine,
    RawStore,
    RawModule,
    RawInstance,
    RawFunc,
    RawMemory,
    RawGlobal,
    RawTable,
    RawTrap,
    RawFrame,
    RawRef,
    RawExtern,
    RawFuncType,
    RawValType,
    RawGlobalType,
    RawTableType,
    RawMemoryType,
    RawExternType,
    RawImportType,
    RawExportType,
);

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

#[cfg(not(feature = "static-wamr"))]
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

#[cfg(not(feature = "static-wamr"))]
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

#[cfg(feature = "static-wamr")]
macro_rules! define_wamr_api {
    ($(fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty;)*) => {
        mod raw_c {
            use super::*;

            unsafe extern "C" {
                $(pub(super) fn $name($($arg: $ty),*) -> $ret;)*
            }
        }

        $(
            /// # Safety
            ///
            /// Callers must uphold the corresponding upstream WAMR
            /// wasm-c-api pointer and lifetime contracts.
            #[inline]
            pub(crate) unsafe fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: WAMR's C API symbols are statically linked and
                // callers uphold the upstream pointer and lifetime contracts.
                unsafe { raw_c::$name($($arg),*) }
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

    fn wasm_memorytype_new(limits: *const RawLimits) -> *mut RawMemoryType;
    fn wasm_memorytype_delete(memory_type: *mut RawMemoryType) -> ();
    fn wasm_memory_new(store: *mut RawStore, memory_type: *const RawMemoryType) -> *mut RawMemory;
    fn wasm_memory_type(memory: *const RawMemory) -> *mut RawMemoryType;
    fn wasm_memory_data(memory: *mut RawMemory) -> *mut u8;
    fn wasm_memory_data_size(memory: *const RawMemory) -> usize;
    fn wasm_memory_size(memory: *const RawMemory) -> u32;
    fn wasm_memory_grow(memory: *mut RawMemory, delta: u32) -> bool;
    fn wasm_memory_delete(memory: *mut RawMemory) -> ();
    fn wasm_memory_copy(memory: *const RawMemory) -> *mut RawMemory;
    fn wasm_memory_as_extern(memory: *mut RawMemory) -> *mut RawExtern;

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
    fn wasm_trap_trace(trap: *const RawTrap, out: *mut RawVec) -> ();

    fn wasm_frame_vec_delete(v: *mut RawVec) -> ();
    fn wasm_frame_func_index(frame: *const RawFrame) -> u32;
    fn wasm_frame_func_offset(frame: *const RawFrame) -> usize;
    fn wasm_frame_module_offset(frame: *const RawFrame) -> usize;

    fn wasm_ref_copy(reference: *const RawRef) -> *mut RawRef;
    fn wasm_ref_delete(reference: *mut RawRef) -> ();
}

#[cfg(feature = "static-wamr")]
/// Registers an in-memory WAMR shared library image for the process.
///
/// This is a no-op when `thinpack-wasm` is built with `static-wamr`, because
/// WAMR symbols are statically linked directly into the binary.
pub fn install_embedded_library(_bytes: Vec<u8>) {}

#[cfg(feature = "static-wamr")]
/// Registers a lazy loader for an embedded WAMR shared library image.
///
/// This is a no-op when `thinpack-wasm` is built with `static-wamr`, because
/// WAMR symbols are statically linked directly into the binary.
pub fn install_embedded_library_loader(
    _loader: impl FnOnce() -> Option<Vec<u8>> + Send + Sync + 'static,
) {
}

#[cfg(feature = "static-wamr")]
/// Registers a host path to a WAMR shared library for the process.
///
/// This is a no-op when `thinpack-wasm` is built with `static-wamr`, because
/// WAMR symbols are statically linked directly into the binary.
pub fn install_library_path(_path: PathBuf) {}

#[cfg(feature = "static-wamr")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "matches dynamic-wamr fallible load_api signature"
)]
pub(crate) const fn load_api() -> Result<(), Error> {
    Ok(())
}

#[cfg(not(feature = "static-wamr"))]
/// Registers an in-memory WAMR shared library image for the process.
///
/// The bytes are materialized to a content-addressed cache file only when a
/// WebAssembly operation first needs the runtime.
pub fn install_embedded_library(bytes: Vec<u8>) {
    dynamic::install_embedded_library(bytes);
}

#[cfg(not(feature = "static-wamr"))]
/// Registers a lazy loader for an embedded WAMR shared library image.
///
/// Unlike [`install_embedded_library`], the closure is only invoked on the first
/// WebAssembly operation that initializes the runtime, avoiding eager multi-MB
/// copies on startup when WebAssembly is unused.
pub fn install_embedded_library_loader(
    loader: impl FnOnce() -> Option<Vec<u8>> + Send + Sync + 'static,
) {
    dynamic::install_embedded_library_loader(loader);
}

#[cfg(not(feature = "static-wamr"))]
/// Registers a host path to a WAMR shared library for the process.
pub fn install_library_path(path: PathBuf) {
    dynamic::install_library_path(path);
}

#[cfg(not(feature = "static-wamr"))]
pub(crate) fn load_api() -> Result<(), Error> {
    dynamic::load_api()
}

#[cfg(not(feature = "static-wamr"))]
fn api() -> &'static WamrApi {
    dynamic::api()
}

#[cfg(not(feature = "static-wamr"))]
mod dynamic {
    use std::env;
    use std::fs::{self, OpenOptions};
    use std::io::{self, Write as _};
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    use libloading::Library;
    #[cfg(unix)]
    use thinpack_secure_fs::effective_uid;
    use thinpack_secure_fs::prepare_private_directory;

    use super::{Error, WamrApi};

    struct Runtime {
        _library: Library,
        api: WamrApi,
    }

    static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();

    type EmbeddedLoader = Box<dyn FnOnce() -> Option<Vec<u8>> + Send + Sync>;

    enum ProvidedLibrary {
        Path(PathBuf),
        Embedded(Vec<u8>),
        EmbeddedLazy(std::sync::Mutex<Option<EmbeddedLoader>>),
    }

    static PROVIDED_LIBRARY: OnceLock<ProvidedLibrary> = OnceLock::new();

    pub(super) fn install_embedded_library(bytes: Vec<u8>) {
        let _ = PROVIDED_LIBRARY.set(ProvidedLibrary::Embedded(bytes));
    }

    pub(super) fn install_embedded_library_loader(
        loader: impl FnOnce() -> Option<Vec<u8>> + Send + Sync + 'static,
    ) {
        let _ = PROVIDED_LIBRARY.set(ProvidedLibrary::EmbeddedLazy(std::sync::Mutex::new(Some(
            Box::new(loader),
        ))));
    }

    pub(super) fn install_library_path(path: PathBuf) {
        let _ = PROVIDED_LIBRARY.set(ProvidedLibrary::Path(path));
    }

    pub(super) fn load_api() -> Result<(), Error> {
        match RUNTIME.get_or_init(load_runtime) {
            Ok(_) => Ok(()),
            Err(message) => Err(Error::RuntimeUnavailable(message.clone())),
        }
    }

    pub(super) fn api() -> &'static WamrApi {
        RUNTIME
            .get()
            .and_then(|runtime| runtime.as_ref().ok())
            .map(|runtime| &runtime.api)
            .expect("WAMR runtime must be loaded before calling wasm-c-api")
    }

    enum CandidateLocation {
        Path(PathBuf),
        Embedded(std::borrow::Cow<'static, [u8]>),
    }

    struct Candidate {
        description: String,
        location: CandidateLocation,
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

    fn describe_load_error(error: &libloading::Error) -> String {
        use std::error::Error as _;

        error
            .source()
            .map_or_else(|| error.to_string(), |source| format!("{error}: {source}"))
    }

    fn load_candidate(candidate: &Candidate) -> Result<Runtime, String> {
        match &candidate.location {
            CandidateLocation::Path(path) => {
                // SAFETY: loading a shared library executes its initializers. The
                // library is selected by the embedder via `THINPACK_WAMR_LIB`,
                // an embedded payload, or standard runtime search locations, and
                // stays loaded for the process lifetime.
                let library = unsafe { Library::new(path.as_os_str()) }.map_err(|error| {
                    format!("failed to open library: {}", describe_load_error(&error))
                })?;
                let api = WamrApi::resolve(&library)?;
                Ok(Runtime {
                    _library: library,
                    api,
                })
            }
            CandidateLocation::Embedded(bytes) => load_embedded_library(bytes),
        }
    }

    #[cfg(unix)]
    fn open_embedded_library(path: &Path, bytes: &[u8]) -> Result<Library, String> {
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(|error| format!("failed to open embedded library: {error}"))?;
        let metadata = file
            .metadata()
            .map_err(|error| format!("failed to inspect embedded library: {error}"))?;
        let expected_len = u64::try_from(bytes.len()).map_err(|_| {
            "failed to open embedded library: embedded library is too large".to_owned()
        })?;
        if !metadata.is_file()
            || metadata.uid() != effective_uid()
            || metadata.mode() & 0o777 != 0o600
            || metadata.len() != expected_len
        {
            return Err("failed to open embedded library: unsafe cache file metadata".to_owned());
        }
        #[cfg(target_os = "linux")]
        if Path::new("/proc/self/fd").is_dir() {
            use std::os::fd::AsRawFd as _;

            let descriptor_path = format!("/proc/self/fd/{}", file.as_raw_fd());
            // SAFETY: the descriptor refers to the verified library file and stays
            // open until `Library::new` returns; the library remains mapped for
            // the process lifetime.
            let result = unsafe { Library::new(descriptor_path) };
            drop(file);
            return result.map_err(|error| {
                format!(
                    "failed to open embedded library: {}",
                    describe_load_error(&error)
                )
            });
        }
        drop(file);
        // On Linux without `/proc/self/fd` or on non-Linux Unix systems (such as macOS),
        // fall back to loading by path from our private `0o700` cache directory.
        // SAFETY: the path is a verified copy of the embedded library in a private
        // directory owned by the effective user and stays loaded for the process lifetime.
        unsafe { Library::new(path.as_os_str()) }.map_err(|error| {
            format!(
                "failed to open embedded library: {}",
                describe_load_error(&error)
            )
        })
    }

    #[cfg(not(unix))]
    fn open_embedded_library(path: &Path, bytes: &[u8]) -> Result<Library, String> {
        use std::io::Read as _;

        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;

            const FILE_SHARE_READ: u32 = 0x0000_0001;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            options.share_mode(FILE_SHARE_READ);
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let mut file = options
            .open(path)
            .map_err(|error| format!("failed to open embedded library: {error}"))?;
        let metadata = file
            .metadata()
            .map_err(|error| format!("failed to inspect embedded library: {error}"))?;
        if !metadata.is_file() {
            return Err("failed to open embedded library: unsafe cache file metadata".to_owned());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;

            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(
                    "failed to open embedded library: unsafe cache file metadata".to_owned(),
                );
            }
        }
        let expected_len = u64::try_from(bytes.len()).map_err(|_| {
            "failed to open embedded library: embedded library is too large".to_owned()
        })?;
        if metadata.len() != expected_len {
            return Err("failed to open embedded library: unsafe cache file metadata".to_owned());
        }
        let mut offset = 0_usize;
        let mut buffer = [0_u8; 8192];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| format!("failed to verify embedded library: {error}"))?;
            if read == 0 {
                break;
            }
            let end = offset.checked_add(read).ok_or_else(|| {
                "failed to open embedded library: unsafe cache file metadata".to_owned()
            })?;
            if end > bytes.len() || buffer[..read] != bytes[offset..end] {
                return Err(
                    "failed to open embedded library: cache file contents do not match".to_owned(),
                );
            }
            offset = end;
        }
        if offset != bytes.len() {
            return Err(
                "failed to open embedded library: cache file contents do not match".to_owned(),
            );
        }
        // On Windows (`#[cfg(windows)]` above), `FILE_SHARE_READ` without write or delete
        // sharing prevents another process from modifying or replacing the file while
        // `Library::new` maps it. (Unix targets use the separate `#[cfg(unix)]` path above,
        // which loads via `/proc/self/fd/N` on Linux.)
        // SAFETY: the file contains the expected embedded library bytes and stays
        // loaded for the process lifetime.
        let library = unsafe { Library::new(path.as_os_str()) }.map_err(|error| {
            format!(
                "failed to open embedded library: {}",
                describe_load_error(&error)
            )
        });
        drop(file);
        library
    }

    fn library_candidates() -> Vec<Candidate> {
        let mut candidates = Vec::new();
        if !thinpack_secure_fs::is_secure_execution()
            && let Some(path) = env::var_os("THINPACK_WAMR_LIB")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        {
            candidates.push(Candidate {
                description: format!("THINPACK_WAMR_LIB={}", path.display()),
                location: CandidateLocation::Path(path),
            });
        }
        if let Some(provided) = PROVIDED_LIBRARY.get() {
            match provided {
                ProvidedLibrary::Path(path) => candidates.push(Candidate {
                    description: format!("configured WAMR library ({})", path.display()),
                    location: CandidateLocation::Path(path.clone()),
                }),
                ProvidedLibrary::Embedded(bytes) => candidates.push(Candidate {
                    description: format!("embedded WAMR 2.4.6 library ({} bytes)", bytes.len()),
                    location: CandidateLocation::Embedded(std::borrow::Cow::Borrowed(
                        bytes.as_slice(),
                    )),
                }),
                ProvidedLibrary::EmbeddedLazy(loader) => {
                    let bytes = loader
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                        .and_then(|load| load());
                    if let Some(bytes) = bytes {
                        candidates.push(Candidate {
                            description: format!(
                                "embedded WAMR 2.4.6 library ({} bytes)",
                                bytes.len()
                            ),
                            location: CandidateLocation::Embedded(std::borrow::Cow::Owned(bytes)),
                        });
                    }
                }
            }
        }
        if let Ok(executable) = env::current_exe()
            && let Some(directory) = executable.parent()
        {
            for &name in library_file_names() {
                let path = directory.join(name);
                candidates.push(Candidate {
                    description: format!("next to executable ({})", path.display()),
                    location: CandidateLocation::Path(path),
                });
            }
        }
        for &name in library_file_names() {
            candidates.push(Candidate {
                description: format!("loader search for `{name}`"),
                location: CandidateLocation::Path(PathBuf::from(name)),
            });
        }
        candidates
    }

    fn load_embedded_library(bytes: &[u8]) -> Result<Runtime, String> {
        let directories = embedded_library_directories();
        let fallback = fallback_library_directory_in(&env::temp_dir());
        load_embedded_library_from(bytes, &directories, &fallback, |path, bytes| {
            let library = open_embedded_library(path, bytes)?;
            let api = WamrApi::resolve(&library)?;
            Ok(Runtime {
                _library: library,
                api,
            })
        })
    }

    fn load_embedded_library_from<T>(
        bytes: &[u8],
        directories: &[PathBuf],
        fallback: &Path,
        mut open: impl FnMut(&Path, &[u8]) -> Result<T, String>,
    ) -> Result<T, String> {
        let hash = fnv1a64(bytes);
        let file_name = format!("libiwasm-2.4.6-{hash:016x}.{}", library_extension());
        let mut failures = Vec::new();
        for directory in directories {
            let tighten_existing = directory != fallback;
            if let Err(error) = prepare_private_directory(directory, tighten_existing) {
                failures.push(format!("{}: {error}", directory.display()));
                continue;
            }
            let path = directory.join(&file_name);
            let (path, freshly_written) = if cached_library_matches(&path, bytes.len()) {
                (path, false)
            } else {
                match write_embedded_library(bytes, directory, &path) {
                    Ok((path, freshly_written)) => (path, freshly_written),
                    Err(error) => {
                        failures.push(format!("{}: {error}", path.display()));
                        continue;
                    }
                }
            };
            match open(&path, bytes) {
                Ok(loaded) => return Ok(loaded),
                Err(error) => {
                    if freshly_written {
                        let _ = fs::remove_file(&path);
                    }
                    failures.push(format!("{}: {error}", path.display()));
                }
            }
        }
        let tried = if failures.is_empty() {
            "no candidate cache directories available".to_owned()
        } else {
            failures.join("; ")
        };
        Err(format!(
            "failed to materialize and load embedded library (tried: {tried}); \
         set THINPACK_WAMR_LIB to a WAMR shared library path or THINPACK_CACHE \
         to a directory on an executable-permitted filesystem"
        ))
    }

    fn cached_library_matches(path: &Path, expected_len: usize) -> bool {
        let Ok(expected_len) = u64::try_from(expected_len) else {
            return false;
        };
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return false;
        };
        if !metadata.file_type().is_file() || metadata.len() != expected_len {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if metadata.uid() != effective_uid() || metadata.mode() & 0o777 != 0o600 {
                return false;
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return false;
            }
        }
        true
    }

    fn write_embedded_library(
        bytes: &[u8],
        directory: &Path,
        path: &Path,
    ) -> io::Result<(PathBuf, bool)> {
        let suffix = format!(".{}", library_extension());
        let mut temporary = tempfile::Builder::new()
            .prefix(".thinpack-wamr-")
            .suffix(&suffix)
            .tempfile_in(directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            temporary
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        temporary.write_all(bytes)?;
        temporary.flush()?;
        #[cfg(windows)]
        {
            if cached_library_matches(path, bytes.len()) {
                return Ok((path.to_path_buf(), false));
            }
            let _ = fs::remove_file(path);
        }
        temporary
            .persist(path)
            .map(|_| (path.to_path_buf(), true))
            .map_err(|error| error.error)
    }

    fn embedded_library_directories() -> Vec<PathBuf> {
        embedded_library_directories_from(thinpack_secure_fs::cache_root().ok(), &env::temp_dir())
    }

    fn embedded_library_directories_from(
        cache_root: Option<PathBuf>,
        temp_dir: &Path,
    ) -> Vec<PathBuf> {
        let mut directories = Vec::new();
        if let Some(root) = cache_root.filter(|path| !path.as_os_str().is_empty()) {
            directories.push(root.join("wasm"));
        }
        directories.push(fallback_library_directory_in(temp_dir));
        directories.dedup();
        directories
    }

    fn fallback_library_directory_in(temp_dir: &Path) -> PathBuf {
        #[cfg(unix)]
        {
            temp_dir.join(format!("thinpack-wasm-{}", effective_uid()))
        }
        #[cfg(not(unix))]
        {
            static NONCE: OnceLock<String> = OnceLock::new();
            let nonce = NONCE.get_or_init(|| {
                use std::sync::atomic::{AtomicU64, Ordering};
                use std::time::{SystemTime, UNIX_EPOCH};

                static FALLBACK_SERIAL: AtomicU64 = AtomicU64::new(0);
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_nanos());
                format!(
                    "{}-{nanos}-{}",
                    std::process::id(),
                    FALLBACK_SERIAL.fetch_add(1, Ordering::Relaxed)
                )
            });
            temp_dir.join(format!("thinpack-wasm-{nonce}"))
        }
    }

    fn fnv1a64(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    #[cfg(target_os = "windows")]
    const fn library_extension() -> &'static str {
        "dll"
    }

    #[cfg(target_vendor = "apple")]
    const fn library_extension() -> &'static str {
        "dylib"
    }

    #[cfg(all(unix, not(target_vendor = "apple")))]
    const fn library_extension() -> &'static str {
        "so"
    }

    #[cfg(not(any(unix, windows)))]
    const fn library_extension() -> &'static str {
        "so"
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

    #[cfg(test)]
    mod tests {
        use std::fs;
        use std::path::{Path, PathBuf};

        use super::{
            embedded_library_directories_from, fallback_library_directory_in, fnv1a64,
            library_extension, load_embedded_library_from, write_embedded_library,
        };

        struct TestDirectory(PathBuf);

        impl TestDirectory {
            fn new(label: &str) -> Self {
                use std::sync::atomic::{AtomicU32, Ordering};

                static NEXT: AtomicU32 = AtomicU32::new(0);
                let path = std::env::temp_dir().join(format!(
                    "thinpack-wasm-test-{label}-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                fs::create_dir(&path).expect("create test directory");
                Self(path)
            }

            fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for TestDirectory {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn embedded_library_directories_follow_cache_precedence() {
            let temp = Path::new("/tmp");
            assert_eq!(
                embedded_library_directories_from(Some(PathBuf::from("/cache")), temp),
                vec![
                    Path::new("/cache").join("wasm"),
                    fallback_library_directory_in(temp),
                ]
            );

            assert_eq!(
                embedded_library_directories_from(None, temp),
                vec![fallback_library_directory_in(temp)]
            );

            assert_eq!(
                embedded_library_directories_from(Some(PathBuf::new()), temp),
                vec![fallback_library_directory_in(temp)]
            );
        }

        #[cfg(unix)]
        #[test]
        fn writing_embedded_library_replaces_existing_paths_and_symlinks() {
            use std::os::unix::fs::{PermissionsExt as _, symlink};

            let root = TestDirectory::new("write-library");
            let directory = root.path();
            let destination = directory.join("libiwasm.so");
            fs::write(&destination, b"preexisting bytes").expect("write preexisting file");
            let (written, freshly_written) =
                write_embedded_library(b"trusted bytes", directory, &destination).expect("write");
            assert_eq!(written, destination);
            assert!(freshly_written);
            assert_eq!(
                fs::read(&destination).expect("read destination"),
                b"trusted bytes"
            );
            let metadata = fs::symlink_metadata(&destination).expect("destination metadata");
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);

            let outside = directory.join("outside");
            fs::write(&outside, b"outside bytes").expect("write outside file");
            let link = directory.join("linked.so");
            symlink(&outside, &link).expect("create symlink");
            let (written, freshly_written) =
                write_embedded_library(b"replacement bytes", directory, &link)
                    .expect("write symlink");
            assert_eq!(written, link);
            assert!(freshly_written);
            assert!(
                fs::symlink_metadata(&link)
                    .expect("link metadata")
                    .is_file()
            );
            assert_eq!(
                fs::read(&link).expect("read replaced path"),
                b"replacement bytes"
            );
            assert_eq!(
                fs::read(&outside).expect("read outside file"),
                b"outside bytes"
            );
            let leftover = fs::read_dir(directory)
                .expect("read directory")
                .filter_map(Result::ok)
                .any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".thinpack-wamr-")
                });
            assert!(!leftover);
        }

        #[test]
        fn embedded_library_falls_back_when_first_directory_fails_dlopen() {
            let root = TestDirectory::new("dlopen-fallback");
            let noexec_dir = root.path().join("noexec-cache");
            let exec_dir = root.path().join("exec-fallback");
            let bytes = b"fake-wamr-shared-library-image";

            let mut attempted = Vec::new();
            let loaded = load_embedded_library_from(
                bytes,
                &[noexec_dir.clone(), exec_dir.clone()],
                &exec_dir,
                |path, expected| {
                    attempted.push(path.to_path_buf());
                    assert_eq!(fs::read(path).expect("materialized bytes"), expected);
                    if path.starts_with(&noexec_dir) {
                        Err(
                            "failed to map segment from shared object: Operation not permitted"
                                .to_owned(),
                        )
                    } else {
                        Ok(path.to_path_buf())
                    }
                },
            )
            .expect("fallback directory should succeed after first dlopen fails");

            assert_eq!(attempted.len(), 2);
            assert!(attempted[0].starts_with(&noexec_dir));
            assert!(attempted[1].starts_with(&exec_dir));
            assert_eq!(loaded, attempted[1]);
            // Freshly written library in the failed directory must be cleaned up.
            assert!(
                !attempted[0].exists(),
                "failed candidate {} should be removed after dlopen failure",
                attempted[0].display()
            );
            assert!(loaded.exists());
        }

        #[test]
        fn embedded_library_falls_back_when_cached_file_in_first_directory_fails_dlopen() {
            let root = TestDirectory::new("cached-dlopen-fallback");
            let noexec_dir = root.path().join("noexec-cache");
            let exec_dir = root.path().join("exec-fallback");
            let bytes = b"pre-cached-wamr-library";

            thinpack_secure_fs::prepare_private_directory(&noexec_dir, true)
                .expect("prepare private noexec dir");
            let cached_path = noexec_dir.join(format!(
                "libiwasm-2.4.6-{:016x}.{}",
                fnv1a64(bytes),
                library_extension()
            ));
            write_embedded_library(bytes, &noexec_dir, &cached_path).expect("seed cached library");

            let mut attempts = 0usize;
            let loaded = load_embedded_library_from(
                bytes,
                &[noexec_dir.clone(), exec_dir.clone()],
                &exec_dir,
                |path, _| {
                    attempts += 1;
                    if path.starts_with(&noexec_dir) {
                        Err("EACCES: mounted noexec".to_owned())
                    } else {
                        Ok(path.to_path_buf())
                    }
                },
            )
            .expect("fallback should succeed when pre-cached library fails dlopen");

            assert_eq!(attempts, 2);
            assert!(loaded.starts_with(&exec_dir));
            assert!(loaded.exists());
            assert!(
                cached_path.exists(),
                "pre-existing cached library {} must not be deleted on dlopen failure",
                cached_path.display()
            );
        }

        #[test]
        fn embedded_library_error_lists_all_tried_directories_and_env_hints() {
            let root = TestDirectory::new("dlopen-all-fail");
            let dir_one = root.path().join("cache-one");
            let dir_two = root.path().join("cache-two");
            let bytes = b"unusable-wamr-image";

            let error = load_embedded_library_from::<()>(
                bytes,
                &[dir_one.clone(), dir_two.clone()],
                &dir_two,
                |path, _| {
                    if path.starts_with(&dir_one) {
                        Err("noexec error on cache-one".to_owned())
                    } else {
                        Err("noexec error on cache-two".to_owned())
                    }
                },
            )
            .expect_err("all failing candidates must return an error");

            assert!(error.contains(&dir_one.display().to_string()), "{error}");
            assert!(error.contains("noexec error on cache-one"), "{error}");
            assert!(error.contains(&dir_two.display().to_string()), "{error}");
            assert!(error.contains("noexec error on cache-two"), "{error}");
            assert!(error.contains("THINPACK_WAMR_LIB"), "{error}");
            assert!(error.contains("THINPACK_CACHE"), "{error}");
        }
    }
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

pub(crate) fn take_trap(trap: *mut RawTrap) -> (String, Vec<TrapFrame>) {
    let mut message = RawVec::empty();
    // SAFETY: `trap` is non-null and owned by the caller; WAMR initializes
    // `message` as an owned byte vector.
    unsafe { wasm_trap_message(trap, ptr::from_mut(&mut message)) };
    let text = if message.data.is_null() || message.num_elems == 0 {
        "WebAssembly trap".to_owned()
    } else {
        // SAFETY: WAMR initialized `message.data` with `message.num_elems` bytes
        // that remain valid until `wasm_byte_vec_delete` below.
        let bytes = unsafe { slice::from_raw_parts(message.data.cast::<u8>(), message.num_elems) };
        let decoded = String::from_utf8_lossy(bytes);
        let trimmed = decoded.trim_end_matches('\0');
        let stripped = trimmed.strip_prefix("Exception: ").unwrap_or(trimmed);
        if stripped.is_empty() {
            "WebAssembly trap".to_owned()
        } else {
            stripped.to_owned()
        }
    };
    // SAFETY: `message` was initialized by `wasm_trap_message`.
    unsafe { wasm_byte_vec_delete(ptr::from_mut(&mut message)) };

    let mut raw_frames = RawVec::empty();
    // SAFETY: `trap` is non-null and live; WAMR initializes `raw_frames` as an
    // owned vector of `wasm_frame_t*` entries.
    unsafe { wasm_trap_trace(trap, ptr::from_mut(&mut raw_frames)) };
    let frames = if raw_frames.data.is_null() || raw_frames.num_elems == 0 {
        Vec::new()
    } else {
        let data = raw_frames.data.cast::<*const RawFrame>();
        // SAFETY: WAMR initialized `raw_frames.data` with `raw_frames.num_elems`
        // frame pointers that stay valid until `wasm_frame_vec_delete` below.
        let items = unsafe { slice::from_raw_parts(data, raw_frames.num_elems) };
        items
            .iter()
            .copied()
            .filter(|frame| !frame.is_null())
            .map(|frame| {
                // SAFETY: `frame` is a non-null frame pointer owned by `raw_frames`.
                unsafe {
                    TrapFrame {
                        func_index: wasm_frame_func_index(frame),
                        func_offset: wasm_frame_func_offset(frame),
                        module_offset: wasm_frame_module_offset(frame),
                    }
                }
            })
            .collect()
    };
    // SAFETY: `raw_frames` was initialized by `wasm_trap_trace`.
    unsafe { wasm_frame_vec_delete(ptr::from_mut(&mut raw_frames)) };
    // SAFETY: `trap` is owned by the caller and non-null.
    unsafe { wasm_trap_delete(trap) };
    (text, frames)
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
