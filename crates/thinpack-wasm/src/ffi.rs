//! Raw wasm-c-api bindings, dynamic loading, and ABI helpers for the external
//! WAMR shared library.

use std::env;
use std::ffi::{OsString, c_int, c_void};
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;
use std::slice;
use std::sync::OnceLock;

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
    fn wasm_trap_trace(trap: *const RawTrap, out: *mut RawVec) -> ();

    fn wasm_frame_vec_delete(v: *mut RawVec) -> ();
    fn wasm_frame_func_index(frame: *const RawFrame) -> u32;
    fn wasm_frame_func_offset(frame: *const RawFrame) -> usize;
    fn wasm_frame_module_offset(frame: *const RawFrame) -> usize;

    fn wasm_ref_copy(reference: *const RawRef) -> *mut RawRef;
    fn wasm_ref_delete(reference: *mut RawRef) -> ();
}

struct Runtime {
    _library: Library,
    api: WamrApi,
}

static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();

enum ProvidedLibrary {
    Path(PathBuf),
    Embedded(Vec<u8>),
}

static PROVIDED_LIBRARY: OnceLock<ProvidedLibrary> = OnceLock::new();

/// Registers an in-memory WAMR shared library image for the process.
///
/// The bytes are materialized to a content-addressed cache file only when a
/// WebAssembly operation first needs the runtime.
pub fn install_embedded_library(bytes: Vec<u8>) {
    let _ = PROVIDED_LIBRARY.set(ProvidedLibrary::Embedded(bytes));
}

/// Registers a host path to a WAMR shared library for the process.
pub fn install_library_path(path: PathBuf) {
    let _ = PROVIDED_LIBRARY.set(ProvidedLibrary::Path(path));
}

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

enum CandidateLocation {
    Path(PathBuf),
    Embedded(&'static [u8]),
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
    let library = match &candidate.location {
        CandidateLocation::Path(path) => {
            // SAFETY: loading a shared library executes its initializers. The
            // library is selected by the embedder via `THINPACK_WAMR_LIB`,
            // an embedded payload, or standard runtime search locations, and
            // stays loaded for the process lifetime.
            unsafe { Library::new(path.as_os_str()) }.map_err(|error| {
                format!("failed to open library: {}", describe_load_error(&error))
            })?
        }
        CandidateLocation::Embedded(bytes) => {
            let path = materialize_embedded_library(bytes)
                .map_err(|error| format!("failed to materialize embedded library: {error}"))?;
            open_embedded_library(&path, bytes)?
        }
    };
    let api = WamrApi::resolve(&library)?;
    Ok(Runtime {
        _library: library,
        api,
    })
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
    let expected_len = u64::try_from(bytes.len())
        .map_err(|_| "failed to open embedded library: embedded library is too large".to_owned())?;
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
    // SAFETY: the path is a verified, freshly materialized copy of the embedded
    // library bytes in a private directory and stays loaded for the process lifetime.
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
            return Err("failed to open embedded library: unsafe cache file metadata".to_owned());
        }
    }
    let expected_len = u64::try_from(bytes.len())
        .map_err(|_| "failed to open embedded library: embedded library is too large".to_owned())?;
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
        return Err("failed to open embedded library: cache file contents do not match".to_owned());
    }
    // Keep the read-only shared handle open while the loader maps the file so
    // another process cannot replace or modify it during `Library::new`.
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
    if let Some(path) = env::var_os("THINPACK_WAMR_LIB")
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
                location: CandidateLocation::Embedded(bytes.as_slice()),
            }),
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

fn materialize_embedded_library(bytes: &[u8]) -> Result<PathBuf, String> {
    let hash = fnv1a64(bytes);
    let file_name = format!("libiwasm-2.4.6-{hash:016x}.{}", library_extension());
    let fallback = fallback_library_directory_in(&env::temp_dir());
    let mut failures = Vec::new();
    for directory in embedded_library_directories() {
        let tighten_existing = directory != fallback;
        if let Err(error) = prepare_private_directory(&directory, tighten_existing) {
            failures.push(format!("{}: {error}", directory.display()));
            continue;
        }
        let path = directory.join(&file_name);
        if cached_library_matches(&path, bytes.len()) {
            return Ok(path);
        }
        match write_embedded_library(bytes, &directory, &path) {
            Ok(path) => return Ok(path),
            Err(error) => failures.push(format!("{}: {error}", path.display())),
        }
    }
    Err(format!(
        "cannot write the embedded library to a cache directory: {}",
        failures.join("; ")
    ))
}

/// Returns the effective user ID of the current process.
#[cfg(unix)]
#[must_use]
pub fn effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments, has no preconditions, and always succeeds.
    unsafe { libc::geteuid() }
}

/// Ensures `directory` exists as a non-symlink directory private to the current user.
///
/// On Unix, existing directories owned by the current user with looser permissions
/// are tightened to mode `0o700` only when `tighten_existing` is `true`.
///
/// # Errors
///
/// Returns an error if creating the directory fails, if the path is not a regular
/// directory (or is a symlink/reparse point), or if Unix ownership or permissions
/// are not private to the current user.
#[cfg(unix)]
pub fn prepare_private_directory(directory: &Path, tighten_existing: bool) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};

    create_parent_directories(directory)?;
    let created = match fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error),
    };
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a directory",
        ));
    }
    if metadata.uid() != effective_uid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory is not owned by the current user",
        ));
    }
    if metadata.mode() & 0o777 == 0o700 {
        return Ok(());
    }
    if !created && !tighten_existing {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory permissions are not private",
        ));
    }
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o777 != 0o700
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory permissions are not private",
        ));
    }
    Ok(())
}

/// Ensures `directory` exists as a non-symlink directory private to the current user.
///
/// # Errors
///
/// Returns an error if creating the directory fails or if the path is not a regular
/// directory (or is a symlink/reparse point).
#[cfg(not(unix))]
pub fn prepare_private_directory(directory: &Path, _tighten_existing: bool) -> io::Result<()> {
    create_parent_directories(directory)?;
    match fs::create_dir(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(directory)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a directory",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "directory is a reparse point",
            ));
        }
    }
    Ok(())
}

fn create_parent_directories(directory: &Path) -> io::Result<()> {
    if let Some(parent) = directory
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    Ok(())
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

fn write_embedded_library(bytes: &[u8], directory: &Path, path: &Path) -> io::Result<PathBuf> {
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
            return Ok(path.to_path_buf());
        }
        let _ = fs::remove_file(path);
    }
    temporary
        .persist(path)
        .map(|_| path.to_path_buf())
        .map_err(|error| error.error)
}

fn embedded_library_directories() -> Vec<PathBuf> {
    embedded_library_directories_from(
        env::var_os("THINPACK_CACHE"),
        dirs::cache_dir(),
        &env::temp_dir(),
    )
}

fn embedded_library_directories_from(
    thinpack_cache: Option<OsString>,
    system_cache: Option<PathBuf>,
    temp_dir: &Path,
) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(root) = thinpack_cache.filter(|value| !value.is_empty()) {
        directories.push(PathBuf::from(root).join("wasm"));
    }
    if let Some(root) = system_cache.filter(|path| !path.as_os_str().is_empty()) {
        directories.push(root.join("thinpack").join("wasm"));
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

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    #[cfg(unix)]
    use std::fs;
    use std::path::{Path, PathBuf};

    #[cfg(unix)]
    use super::prepare_private_directory;
    #[cfg(unix)]
    use super::write_embedded_library;
    use super::{embedded_library_directories_from, fallback_library_directory_in};

    #[cfg(unix)]
    struct TestDirectory(PathBuf);

    #[cfg(unix)]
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

    #[cfg(unix)]
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn embedded_library_directories_follow_cache_precedence() {
        let temp = Path::new("/tmp");
        assert_eq!(
            embedded_library_directories_from(
                Some(OsString::from("/cache")),
                Some(PathBuf::from("/xdg")),
                temp,
            ),
            vec![
                Path::new("/cache").join("wasm"),
                Path::new("/xdg").join("thinpack").join("wasm"),
                fallback_library_directory_in(temp),
            ]
        );

        assert_eq!(
            embedded_library_directories_from(None, Some(PathBuf::from("/xdg")), temp),
            vec![
                Path::new("/xdg").join("thinpack").join("wasm"),
                fallback_library_directory_in(temp),
            ]
        );

        assert_eq!(
            embedded_library_directories_from(Some(OsString::new()), Some(PathBuf::new()), temp),
            vec![fallback_library_directory_in(temp)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_directories_reject_symlinks_and_loose_existing_permissions() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let root = TestDirectory::new("private-dir");
        let target = root.path().join("target");
        fs::create_dir(&target).expect("create target");
        let link = root.path().join("link");
        symlink(&target, &link).expect("create symlink");
        assert!(prepare_private_directory(&link, false).is_err());
        assert!(prepare_private_directory(&link, true).is_err());

        let loose = root.path().join("loose");
        fs::create_dir(&loose).expect("create loose directory");
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o755)).expect("set loose mode");
        assert!(prepare_private_directory(&loose, false).is_err());
        prepare_private_directory(&loose, true).expect("tighten owned cache directory");
        let metadata = fs::symlink_metadata(&loose).expect("loose metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);

        let fresh = root.path().join("fresh");
        prepare_private_directory(&fresh, false).expect("create fresh private directory");
        let metadata = fs::symlink_metadata(&fresh).expect("fresh metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn writing_embedded_library_replaces_existing_paths_and_symlinks() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let root = TestDirectory::new("write-library");
        let directory = root.path();
        let destination = directory.join("libiwasm.so");
        fs::write(&destination, b"preexisting bytes").expect("write preexisting file");
        let written =
            write_embedded_library(b"trusted bytes", directory, &destination).expect("write");
        assert_eq!(written, destination);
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
        let written =
            write_embedded_library(b"replacement bytes", directory, &link).expect("write symlink");
        assert_eq!(written, link);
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
}
