//! Production-compatible hidden `__thinpack.core` facade for the rquickjs backend.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ffi::{CString, c_char, c_int, c_void};
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::sync::{LazyLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use crate::source::ExtensionFileSource;
use rquickjs::function::Opt;
use rquickjs::{
    Array, Ctx, Exception, Function, Object, Persistent, Runtime, TypedArray, Value, qjs,
};
use rustc_hash::FxHashMap;

use thinpack_napi::wtf8_to_string;

use super::convert::{js_string_to_rust, value_into_raw};
use super::modules::{
    CompileImportRoute, ModuleStore, RegisteredModules, nul_terminated_source,
    rewrite_link_error_value,
};
use super::secure_fs;

const CORE_FACADE: ExtensionFileSource = ExtensionFileSource::new_compressed(
    "thinpack:engine/core-facade",
    thinpack_js::js_script!("rquickjs/core_facade.js"),
);

fn core_facade_source() -> &'static str {
    static SOURCE: LazyLock<Cow<'static, str>> = LazyLock::new(|| {
        CORE_FACADE
            .load()
            .expect("embedded core facade source is valid")
    });
    &SOURCE
}

enum EnvBytecodeCache {
    Disabled,
    Unset,
    Dir(PathBuf),
}

struct BytecodeCacheState {
    override_dir: Option<PathBuf>,
    resolved_env: Option<EnvBytecodeCache>,
}

impl BytecodeCacheState {
    const fn new() -> Self {
        Self {
            override_dir: None,
            resolved_env: None,
        }
    }
}

static BYTECODE_CACHE_STATE: RwLock<BytecodeCacheState> = RwLock::new(BytecodeCacheState::new());

/// Configures the directory used to cache compiled script bytecode (`.qbc`).
///
/// Pass `None` to clear an explicitly configured directory and fall back to the
/// `THINPACK_BC_CACHE_DIR` environment variable if set. Setting
/// `THINPACK_NO_BC_CACHE` disables bytecode caching regardless of this setting.
pub fn set_bytecode_cache_dir(dir: Option<PathBuf>) {
    let mut guard = BYTECODE_CACHE_STATE
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    guard.override_dir = dir;
    guard.resolved_env = None;
}

#[derive(Default)]
struct ScriptTable {
    next_id: u32,
    scripts: FxHashMap<u32, CompiledScript>,
}

struct CompiledScript {
    filename: String,
    bytecode: Vec<u8>,
}

impl ScriptTable {
    fn insert(&mut self, filename: String, bytecode: Vec<u8>) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        while self.scripts.contains_key(&self.next_id) {
            self.next_id = self.next_id.wrapping_add(1).max(1);
        }
        let id = self.next_id;
        self.scripts
            .insert(id, CompiledScript { filename, bytecode });
        id
    }

    fn remove(&mut self, id: u32) {
        self.scripts.remove(&id);
    }

    fn get(&self, id: u32) -> Option<&CompiledScript> {
        self.scripts.get(&id)
    }
}

#[derive(Default)]
pub(crate) struct RealmTable {
    next_id: u32,
    contexts: FxHashMap<u32, rquickjs::Context>,
}

impl RealmTable {
    pub(crate) fn clear(&mut self) {
        self.contexts.clear();
    }
}

#[derive(Default)]
pub(crate) struct PromiseHooksState {
    init: Option<Persistent<Function<'static>>>,
    before: Option<Persistent<Function<'static>>>,
    after: Option<Persistent<Function<'static>>>,
    resolve: Option<Persistent<Function<'static>>>,
}

impl PromiseHooksState {
    pub(crate) fn clear(&mut self) {
        self.init = None;
        self.before = None;
        self.after = None;
        self.resolve = None;
    }
}

struct PromiseHookData {
    rt: *mut qjs::JSRuntime,
    modules: Rc<RefCell<ModuleStore>>,
    has_pending_modules: Rc<Cell<bool>>,
    state: Rc<RefCell<PromiseHooksState>>,
    user_hooks_active: Rc<Cell<bool>>,
    attached: Cell<bool>,
}

impl PromiseHookData {
    fn sync(&self) {
        let should_attach = self.user_hooks_active.get() || self.has_pending_modules.get();
        if should_attach == self.attached.get() {
            return;
        }
        self.attached.set(should_attach);
        if should_attach {
            let opaque = std::ptr::from_ref(self).cast_mut().cast::<c_void>();
            // SAFETY: `self.rt` stays live until `RQuickJsRuntime::drop` calls
            // `detach()`, and `self` lives at a stable heap address in the `Rc`
            // owned by `RQuickJsRuntime`.
            unsafe {
                qjs::JS_SetPromiseHook(self.rt, Some(raw_promise_hook), opaque);
            }
        } else {
            // SAFETY: `self.rt` stays live until `RQuickJsRuntime::drop` finishes.
            unsafe {
                qjs::JS_SetPromiseHook(self.rt, None, std::ptr::null_mut());
            }
        }
    }

    fn detach(&self) {
        if !self.attached.replace(false) {
            return;
        }
        // SAFETY: `self.rt` is still live when `detach()` is invoked.
        unsafe {
            qjs::JS_SetPromiseHook(self.rt, None, std::ptr::null_mut());
        }
    }
}

pub(crate) struct PromiseHookController {
    data: Rc<PromiseHookData>,
}

impl PromiseHookController {
    pub(crate) fn new(
        rt: *mut qjs::JSRuntime,
        modules: Rc<RefCell<ModuleStore>>,
        state: Rc<RefCell<PromiseHooksState>>,
        user_hooks_active: Rc<Cell<bool>>,
    ) -> Self {
        let has_pending_modules = modules.borrow().has_pending_promises_flag();
        Self {
            data: Rc::new(PromiseHookData {
                rt,
                modules,
                has_pending_modules,
                state,
                user_hooks_active,
                attached: Cell::new(false),
            }),
        }
    }

    pub(crate) fn downgrade(&self) -> WeakPromiseHookController {
        WeakPromiseHookController {
            data: Rc::downgrade(&self.data),
        }
    }

    pub(crate) fn detach(&self) {
        self.data.detach();
    }
}

#[derive(Clone)]
pub(crate) struct WeakPromiseHookController {
    data: Weak<PromiseHookData>,
}

impl WeakPromiseHookController {
    pub(crate) fn sync(&self) {
        if let Some(data) = self.data.upgrade() {
            data.sync();
        }
    }
}

unsafe extern "C" fn raw_promise_hook(
    ctx_ptr: *mut qjs::JSContext,
    kind: qjs::JSPromiseHookType,
    promise: qjs::JSValue,
    parent_promise: qjs::JSValue,
    opaque: *mut c_void,
) {
    if opaque.is_null() {
        return;
    }
    // SAFETY: `opaque` points to the heap-allocated `PromiseHookData` owned by
    // `RQuickJsRuntime::promise_hook` for as long as the hook is attached.
    let data = unsafe { &*opaque.cast::<PromiseHookData>() };
    if kind == qjs::JSPromiseHookType_JS_PROMISE_HOOK_RESOLVE && data.has_pending_modules.get() {
        // SAFETY: `promise` is a live JS promise value and the pointer is used
        // only as an identity key in the runtime's pending promise map.
        let pointer = unsafe { qjs::JS_VALUE_GET_PTR(promise) }.cast::<c_void>() as usize;
        if let Ok(mut store) = data.modules.try_borrow_mut() {
            store.promise_fulfilled(pointer);
        }
        if !data.has_pending_modules.get() && !data.user_hooks_active.get() {
            data.detach();
            return;
        }
    }
    if !data.user_hooks_active.get() {
        return;
    }
    let Some(ctx_nn) = NonNull::new(ctx_ptr) else {
        return;
    };
    let persistent = {
        let Ok(hooks) = data.state.try_borrow() else {
            return;
        };
        match kind {
            qjs::JSPromiseHookType_JS_PROMISE_HOOK_INIT => hooks.init.clone(),
            qjs::JSPromiseHookType_JS_PROMISE_HOOK_BEFORE => hooks.before.clone(),
            qjs::JSPromiseHookType_JS_PROMISE_HOOK_AFTER => hooks.after.clone(),
            qjs::JSPromiseHookType_JS_PROMISE_HOOK_RESOLVE => hooks.resolve.clone(),
            _ => None,
        }
    };
    let Some(persistent) = persistent else {
        return;
    };
    // SAFETY: QuickJS holds the runtime lock during promise hooks;
    // `Ctx::from_raw` duplicates the context refcount and drops it on exit.
    let ctx = unsafe { Ctx::from_raw(ctx_nn) };
    let Ok(function) = persistent.restore(&ctx) else {
        return;
    };
    // SAFETY: `promise` is a live borrowed JSValue; duplicating transfers an
    // owned reference to `Value` for the duration of the callback.
    let promise_val = unsafe { Value::from_raw(ctx.clone(), qjs::JS_DupValue(ctx_ptr, promise)) };
    let result: rquickjs::Result<Value<'_>> = if kind == qjs::JSPromiseHookType_JS_PROMISE_HOOK_INIT
    {
        // SAFETY: `parent_promise` is a live borrowed JSValue (or `JS_UNDEFINED`).
        let parent_val =
            unsafe { Value::from_raw(ctx.clone(), qjs::JS_DupValue(ctx_ptr, parent_promise)) };
        function.call((promise_val, parent_val))
    } else {
        function.call((promise_val,))
    };
    if matches!(result, Err(rquickjs::Error::Exception)) {
        let _ = ctx.catch();
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "one facade installer threads all runtime services through a single setup call"
)]
pub(crate) fn install_core_facade<'js>(
    ctx: &Ctx<'js>,
    registered: &RegisteredModules,
    callbacks: &Rc<RefCell<super::host::CallbackTable>>,
    realms: &Rc<RefCell<RealmTable>>,
    runtime: &Runtime,
    promise_hooks: &Rc<RefCell<PromiseHooksState>>,
    promise_hooks_active: &Rc<Cell<bool>>,
    promise_hook: WeakPromiseHookController,
    wasm: &Rc<RefCell<super::wasm::WasmState>>,
    napi: &Rc<RefCell<thinpack_napi::NativeAddonState>>,
) -> rquickjs::Result<()> {
    let helpers: Object<'js> = ctx.globals().get("__engineCore")?;
    helpers.set("coreEvalContext", eval_context_function(ctx)?)?;
    helpers.set(
        "coreLoadNativeAddon",
        load_native_addon_function(ctx, Rc::clone(napi))?,
    )?;
    helpers.set("coreRequireEsm", require_esm_function(ctx, registered)?)?;
    helpers.set("coreGetPromiseDetails", promise_details_function(ctx)?)?;
    helpers.set("coreMemoryUsage", memory_usage_function(ctx)?)?;
    helpers.set(
        "coreReportUnhandledException",
        report_unhandled_exception_function(ctx)?,
    )?;
    {
        let modules = Rc::clone(registered.modules());
        helpers.set(
            "normalizeModuleLinkError",
            Function::new(ctx.clone(), move |error: Value<'js>| {
                rewrite_link_error_value(&modules, &error);
            })?,
        )?;
    }
    helpers.set(
        "getOwnNonIndexProperties",
        get_own_non_index_properties_function(ctx)?,
    )?;
    helpers.set(
        "setPromiseHooks",
        set_promise_hooks_function(
            ctx,
            Rc::clone(promise_hooks),
            Rc::clone(promise_hooks_active),
            promise_hook,
        )?,
    )?;
    super::host::install_callback_helpers(ctx, &helpers, Rc::clone(callbacks))?;
    helpers.set(
        "realmCreate",
        realm_create_function(ctx, Rc::clone(realms), runtime.clone(), Rc::clone(wasm))?,
    )?;
    helpers.set(
        "realmDestroy",
        realm_destroy_function(ctx, Rc::clone(realms))?,
    )?;
    let script_timeouts = Rc::new(ScriptTimeoutState::default());
    let scripts = Rc::new(RefCell::new(ScriptTable::default()));
    helpers.set(
        "realmRun",
        realm_run_function(ctx, Rc::clone(realms), Rc::clone(&script_timeouts))?,
    )?;
    helpers.set(
        "realmCompileScript",
        realm_compile_script_function(ctx, Rc::clone(&scripts))?,
    )?;
    helpers.set(
        "realmRunScript",
        realm_run_script_function(
            ctx,
            Rc::clone(realms),
            Rc::clone(&scripts),
            registered.clone(),
            script_timeouts,
        )?,
    )?;
    helpers.set(
        "realmScriptCachedData",
        realm_script_cached_data_function(ctx, Rc::clone(&scripts))?,
    )?;
    helpers.set(
        "realmDestroyScript",
        realm_destroy_script_function(ctx, scripts)?,
    )?;
    helpers.set(
        "realmCompileFunction",
        realm_compile_function(ctx, realms.clone(), registered.clone())?,
    )?;
    super::structured_clone::install_helpers(ctx, &helpers)?;
    super::wasm::install(ctx, wasm)?;
    eval_script_with_name(ctx, CORE_FACADE.specifier, core_facade_source())?;
    Ok(())
}

fn load_native_addon_function<'js>(
    ctx: &Ctx<'js>,
    state: Rc<RefCell<thinpack_napi::NativeAddonState>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              filename: Value<'js>,
              bytes: TypedArray<'js, u8>|
              -> rquickjs::Result<Value<'js>> {
            let Some(filename) = filename.as_string() else {
                return Err(Exception::throw_type(
                    &call_ctx,
                    "loadNativeAddon expects a string filename",
                ));
            };
            let filename = filename.to_string()?;
            let (env_ptr, register) = {
                // SAFETY: `bytes` is only read while staging the addon file before
                // `dlopen`; no JavaScript runs while the slice is live, and the borrow
                // ends before `invoke_register` runs addon code.
                let slice = unsafe { bytes.as_bytes() }.unwrap_or(&[]);
                thinpack_napi::NativeAddonState::open_and_prepare(
                    &state, &call_ctx, &filename, slice,
                )?
            };
            // `RefCell<NativeAddonState>` and `bytes` are NOT borrowed during addon
            // registration so the addon may re-entrantly load another addon or mutate
            // the backing buffer.
            // SAFETY: `env_ptr` was returned by `open_and_prepare` for `call_ctx` and
            // stays owned by `state` until runtime teardown.
            unsafe {
                thinpack_napi::NativeAddonState::invoke_register(&call_ctx, env_ptr, register)
            }
        },
    )
}

fn require_esm_function<'js>(
    ctx: &Ctx<'js>,
    registered: &RegisteredModules,
) -> rquickjs::Result<Function<'js>> {
    let registered = registered.clone();
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, specifier: Value<'js>| -> rquickjs::Result<Value<'js>> {
            let Some(specifier) = specifier.as_string() else {
                return Err(Exception::throw_type(
                    &call_ctx,
                    "requireEsm expects a string specifier",
                ));
            };
            let specifier = specifier.to_string()?;
            registered.require_esm(&call_ctx, &specifier)
        },
    )
}

fn eval_context_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              source: Value<'js>,
              specifier: Opt<Value<'js>>|
              -> rquickjs::Result<Value<'js>> {
            let Some(source_value) = source.as_string() else {
                return Err(Exception::throw_type(&call_ctx, "Invalid source"));
            };
            let source_text = source_value.to_string()?;
            let specifier = match specifier.0 {
                Some(value) if !value.is_undefined() && !value.is_null() => {
                    let Some(text) = value.as_string() else {
                        return Err(Exception::throw_type(&call_ctx, "Invalid script specifier"));
                    };
                    text.to_string()?
                }
                _ => "<evalContext>".to_owned(),
            };
            eval_context_source(&call_ctx, source_text, &specifier)
        },
    )
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    const PRIME: u64 = 0x0100_0000_01b3;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn bytecode_cache_hash(specifier: &str, source: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    let hash = fnv1a_update(OFFSET_BASIS, &[1]);
    let hash = fnv1a_update(hash, specifier.as_bytes());
    let hash = fnv1a_update(hash, &[0]);
    fnv1a_update(hash, source.as_bytes())
}

// V8's `ScriptCompiler::CachedData` validates source identity itself. QuickJS
// bytecode carries its own format version and checksum but no source metadata,
// so prefix the existing repository bytecode cache hash (`bytecode_cache_hash`)
// to reject compilation-input mismatches before deserializing.
const VM_CACHE_HASH_LEN: usize = std::mem::size_of::<u64>();

fn encode_vm_cached_data(hash: u64, payload: &[u8]) -> Option<Vec<u8>> {
    if payload.is_empty() {
        return None;
    }
    let mut data = Vec::with_capacity(VM_CACHE_HASH_LEN + payload.len());
    data.extend_from_slice(&hash.to_le_bytes());
    data.extend_from_slice(payload);
    Some(data)
}

fn decode_vm_cached_data(data: &[u8], hash: u64) -> Option<&[u8]> {
    if data.len() <= VM_CACHE_HASH_LEN {
        return None;
    }
    let stored_hash = u64::from_le_bytes(data[..VM_CACHE_HASH_LEN].try_into().ok()?);
    (stored_hash == hash).then_some(&data[VM_CACHE_HASH_LEN..])
}

fn join_bytecode_cache_path(directory: &Path, specifier: &str, source: &str) -> PathBuf {
    directory.join(format!(
        "{:016x}.qbc",
        bytecode_cache_hash(specifier, source)
    ))
}

fn is_cacheable_script_specifier(specifier: &str) -> bool {
    // Script names are filesystem paths for CommonJS modules (host absolute
    // paths and the portable `/app` payload root), file URLs for ESM/scripts,
    // and `node:`/`thinpack:` specifiers for embedded runtime/builtin scripts.
    specifier.starts_with("file://")
        || specifier.starts_with('/')
        || specifier.starts_with("node:")
        || specifier.starts_with("thinpack:")
        || Path::new(specifier).is_absolute()
}

fn bytecode_cache_path(specifier: &str, source: &str) -> Option<PathBuf> {
    if !is_cacheable_script_specifier(specifier) {
        return None;
    }
    let resolve_cached = |guard: &BytecodeCacheState| -> Option<Option<PathBuf>> {
        let env = guard.resolved_env.as_ref()?;
        Some(match env {
            EnvBytecodeCache::Disabled => None,
            EnvBytecodeCache::Dir(dir) => {
                let target = guard.override_dir.as_deref().unwrap_or(dir);
                Some(join_bytecode_cache_path(target, specifier, source))
            }
            EnvBytecodeCache::Unset => guard
                .override_dir
                .as_deref()
                .map(|dir| join_bytecode_cache_path(dir, specifier, source)),
        })
    };
    {
        let guard = BYTECODE_CACHE_STATE
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(resolved) = resolve_cached(&guard) {
            return resolved;
        }
    }
    let mut guard = BYTECODE_CACHE_STATE
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(resolved) = resolve_cached(&guard) {
        return resolved;
    }
    let env = if std::env::var_os("THINPACK_NO_BC_CACHE").is_some() {
        EnvBytecodeCache::Disabled
    } else if guard.override_dir.is_some() {
        EnvBytecodeCache::Unset
    } else if let Some(dir) = std::env::var_os("THINPACK_BC_CACHE_DIR").filter(|v| !v.is_empty()) {
        EnvBytecodeCache::Dir(PathBuf::from(dir))
    } else {
        EnvBytecodeCache::Unset
    };
    let result = match &env {
        EnvBytecodeCache::Disabled => None,
        EnvBytecodeCache::Dir(dir) => Some(join_bytecode_cache_path(dir, specifier, source)),
        EnvBytecodeCache::Unset => guard
            .override_dir
            .as_deref()
            .map(|dir| join_bytecode_cache_path(dir, specifier, source)),
    };
    guard.resolved_env = Some(env);
    result
}

fn deserialize_bytecode_function(ctx: &Ctx<'_>, bytes: &[u8]) -> Option<qjs::JSValue> {
    if bytes.is_empty() {
        return None;
    }
    let flags = c_int::try_from(qjs::JS_READ_OBJ_BYTECODE).ok()?;
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is the live context and `bytes` stays alive for the call;
    // `JS_ReadObject` copies and decodes the serialized bytecode before returning.
    let value = unsafe {
        qjs::JS_ReadObject(
            ctx_ptr,
            bytes.as_ptr(),
            u64::try_from(bytes.len()).ok()?,
            flags,
        )
    };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned value.
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    if tag == qjs::JS_TAG_EXCEPTION {
        let _ = ctx.catch();
        return None;
    }
    if tag != qjs::JS_TAG_FUNCTION_BYTECODE {
        // SAFETY: the value is owned and not an exception; release it before falling
        // back to compiling the source.
        unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
        return None;
    }
    Some(value)
}

fn serialize_bytecode_function(
    ctx_ptr: *mut qjs::JSContext,
    compiled: qjs::JSValue,
) -> Option<Vec<u8>> {
    let flags = c_int::try_from(qjs::JS_WRITE_OBJ_BYTECODE).ok()?;
    let mut size = 0_u64;
    // SAFETY: `ctx_ptr` is the live context and `compiled` is a valid compiled function;
    // `JS_WriteObject` returns a `js_malloc`-owned buffer that is copied and freed below.
    let data = unsafe { qjs::JS_WriteObject(ctx_ptr, &raw mut size, compiled, flags) };
    if data.is_null() {
        return None;
    }
    let size = usize::try_from(size).ok();
    // SAFETY: `data` points to `size` initialized bytes written by `JS_WriteObject`
    // when the conversion succeeds.
    let bytes = size.map(|size| unsafe { std::slice::from_raw_parts(data, size) }.to_vec());
    // SAFETY: `data` was allocated by `JS_WriteObject` and is freed exactly once here.
    unsafe { qjs::js_free(ctx_ptr, data.cast()) };
    bytes
}

fn read_cached_bytecode(ctx: &Ctx<'_>, path: &Path) -> Option<qjs::JSValue> {
    const MAX_CACHED_BYTECODE_BYTES: u64 = 64 * 1024 * 1024;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;

        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        if metadata.uid() != secure_fs::effective_uid() || metadata.mode() & 0o777 != 0o600 {
            return None;
        }
    }
    let len = metadata.len();
    if len == 0 || len > MAX_CACHED_BYTECODE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(usize::try_from(len).ok()?).ok()?;
    file.take(MAX_CACHED_BYTECODE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || u64::try_from(bytes.len()).ok()? > MAX_CACHED_BYTECODE_BYTES {
        return None;
    }
    deserialize_bytecode_function(ctx, &bytes)
}

fn write_cached_bytecode(ctx_ptr: *mut qjs::JSContext, path: &Path, compiled: qjs::JSValue) {
    let Some(bytes) = serialize_bytecode_function(ctx_ptr, compiled) else {
        return;
    };
    let Some(directory) = path.parent() else {
        return;
    };
    if secure_fs::prepare_private_directory(directory, true).is_err() {
        return;
    }
    let _ = write_private_cache_file(directory, path, &bytes);
}

#[cfg(unix)]
fn write_private_cache_file_contents(
    file: &mut std::fs::File,
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private_cache_file_contents(
    file: &mut std::fs::File,
    bytes: &[u8],
) -> std::io::Result<()> {
    file.write_all(bytes)
}

fn write_private_cache_file(directory: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    for _ in 0..16 {
        let suffix = secure_fs::random_suffix().map_err(std::io::Error::other)?;
        let temporary = directory.join(format!(".bytecode-{suffix}.tmp"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;

            options.mode(0o600);
        }
        let mut file = match options.open(&temporary) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let result = write_private_cache_file_contents(&mut file, bytes);
        drop(file);
        if let Err(error) = result {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
        #[cfg(windows)]
        {
            let _ = std::fs::remove_file(path);
        }
        if let Err(error) = std::fs::rename(&temporary, path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "cannot allocate a bytecode cache file",
    ))
}

fn compile_global_source_nul(
    ctx: &Ctx<'_>,
    bytes: &[u8],
    filename: &CString,
) -> rquickjs::Result<qjs::JSValue> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let flags = c_int::try_from(qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY)
        .expect("QuickJS eval flags fit in c_int");
    let source_len = bytes
        .len()
        .checked_sub(1)
        .expect("NUL-terminated source includes trailing byte")
        .try_into()
        .expect("source length fits QuickJS size_t");
    // SAFETY: `ctx_ptr` is the live context owned by `ctx`; `bytes` is NUL-terminated
    // and stays alive for the call, `filename` is NUL-terminated, and compile-only
    // `JS_Eval` copies the source into bytecode before returning.
    let compiled = unsafe {
        qjs::JS_Eval(
            ctx_ptr,
            bytes.as_ptr().cast::<c_char>(),
            source_len,
            filename.as_ptr(),
            flags,
        )
    };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of `compiled`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(compiled) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    Ok(compiled)
}

fn compile_global_source_owned(
    ctx: &Ctx<'_>,
    mut source: String,
    filename: &CString,
) -> rquickjs::Result<qjs::JSValue> {
    source.push('\0');
    compile_global_source_nul(ctx, source.as_bytes(), filename)
}

fn eval_global_source_owned<'js>(
    ctx: &Ctx<'js>,
    mut source: String,
    filename: &CString,
) -> rquickjs::Result<Value<'js>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let flags = c_int::try_from(qjs::JS_EVAL_TYPE_GLOBAL).expect("QuickJS eval flags fit in c_int");
    let source_len = source
        .len()
        .try_into()
        .expect("source length fits QuickJS size_t");
    source.push('\0');
    // SAFETY: `ctx_ptr` is live, `source` is NUL-terminated for the duration of
    // the call, `filename` is NUL-terminated, and `JS_Eval` returns an owned
    // value or `JS_EXCEPTION`.
    let result = unsafe {
        qjs::JS_Eval(
            ctx_ptr,
            source.as_ptr().cast::<c_char>(),
            source_len,
            filename.as_ptr(),
            flags,
        )
    };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of `result`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(result) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `result` is an owned non-exception `JSValue` belonging to `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), result) })
}

pub(crate) fn compile_script(
    ctx: &Ctx<'_>,
    filename: &CString,
    specifier: &str,
    source: &str,
) -> rquickjs::Result<qjs::JSValue> {
    let cache_path = bytecode_cache_path(specifier, source);
    if let Some(cached) = cache_path
        .as_ref()
        .and_then(|path| read_cached_bytecode(ctx, path))
    {
        return Ok(cached);
    }
    let bytes = nul_terminated_source(source);
    let compiled = compile_global_source_nul(ctx, &bytes, filename)?;
    if let Some(path) = &cache_path {
        write_cached_bytecode(ctx.as_raw().as_ptr(), path, compiled);
    }
    Ok(compiled)
}

fn compile_script_owned(
    ctx: &Ctx<'_>,
    filename: &CString,
    specifier: &str,
    source: String,
) -> rquickjs::Result<qjs::JSValue> {
    let cache_path = bytecode_cache_path(specifier, &source);
    if let Some(cached) = cache_path
        .as_ref()
        .and_then(|path| read_cached_bytecode(ctx, path))
    {
        return Ok(cached);
    }
    let compiled = compile_global_source_owned(ctx, source, filename)?;
    if let Some(path) = &cache_path {
        write_cached_bytecode(ctx.as_raw().as_ptr(), path, compiled);
    }
    Ok(compiled)
}

pub(crate) fn eval_compiled_script<'js>(
    ctx: &Ctx<'js>,
    compiled: qjs::JSValue,
) -> rquickjs::Result<Value<'js>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: the compiled value is a valid, owned function value in `ctx`;
    // `JS_EvalFunction` consumes that ownership and returns an owned result or
    // `JS_EXCEPTION` after setting the context exception.
    let result = unsafe { qjs::JS_EvalFunction(ctx_ptr, compiled) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(result) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `result` is a non-exception owned `JSValue` returned by
    // `JS_EvalFunction`; transferring it into `Value::from_raw` ties it to `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), result) })
}

pub(crate) fn eval_script_with_name<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    source: &str,
) -> rquickjs::Result<Value<'js>> {
    let filename = CString::new(name)?;
    let compiled = compile_script(ctx, &filename, name, source)?;
    eval_compiled_script(ctx, compiled)
}

fn eval_context_source<'js>(
    ctx: &Ctx<'js>,
    source: String,
    specifier: &str,
) -> rquickjs::Result<Value<'js>> {
    let filename = CString::new(specifier)
        .map_err(|_| Exception::throw_type(ctx, "Invalid script specifier"))?;
    let compiled = match compile_script_owned(ctx, &filename, specifier, source) {
        Ok(compiled) => compiled,
        Err(rquickjs::Error::Exception) => {
            let thrown = ctx.catch();
            return eval_error_result(ctx, &thrown, true);
        }
        Err(error) => return Err(error),
    };
    let value = match eval_compiled_script(ctx, compiled) {
        Ok(value) => value,
        Err(rquickjs::Error::Exception) => {
            let thrown = ctx.catch();
            return eval_error_result(ctx, &thrown, false);
        }
        Err(error) => return Err(error),
    };
    eval_ok_result(ctx, value)
}

fn eval_ok_result<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> rquickjs::Result<Value<'js>> {
    let tuple = Array::new(ctx.clone())?;
    tuple.set(0, value)?;
    tuple.set(1, Value::new_null(ctx.clone()))?;
    Ok(tuple.into_value())
}

fn eval_error_result<'js>(
    ctx: &Ctx<'js>,
    thrown: &Value<'js>,
    is_compile_error: bool,
) -> rquickjs::Result<Value<'js>> {
    let details = Object::new(ctx.clone())?;
    details.set("thrown", thrown.clone())?;
    details.set("isNativeError", thrown.is_error())?;
    details.set("isCompileError", is_compile_error)?;
    let tuple = Array::new(ctx.clone())?;
    tuple.set(0, Value::new_null(ctx.clone()))?;
    tuple.set(1, details)?;
    Ok(tuple.into_value())
}

fn promise_details_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<Value<'js>> {
            if !value.is_promise() {
                return Err(Exception::throw_type(&call_ctx, "Expected a Promise"));
            }
            let ctx_ptr = call_ctx.as_raw().as_ptr();
            // SAFETY: `ctx_ptr` is the live context and `value` is a promise in it;
            // `JS_PromiseState` only reads the promise's state.
            let state = unsafe { qjs::JS_PromiseState(ctx_ptr, value.as_raw()) };
            let state_number = match state {
                qjs::JSPromiseStateEnum_JS_PROMISE_PENDING => 0.0,
                qjs::JSPromiseStateEnum_JS_PROMISE_FULFILLED => 1.0,
                qjs::JSPromiseStateEnum_JS_PROMISE_REJECTED => 2.0,
                _ => return Err(Exception::throw_internal(&call_ctx, "Expected a Promise")),
            };
            let result = if state == qjs::JSPromiseStateEnum_JS_PROMISE_PENDING {
                Value::new_null(call_ctx.clone())
            } else {
                // SAFETY: `JS_PromiseResult` returns an owned reference to the settled
                // promise result or rejection reason in `ctx`; `Value::from_raw` takes
                // ownership of that reference and ties it to `call_ctx`.
                unsafe {
                    Value::from_raw(
                        call_ctx.clone(),
                        qjs::JS_PromiseResult(ctx_ptr, value.as_raw()),
                    )
                }
            };
            let out = Array::new(call_ctx.clone())?;
            out.set(0, state_number)?;
            out.set(1, result)?;
            Ok(out.into_value())
        },
    )
}

fn memory_usage_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
            let ctx_ptr = call_ctx.as_raw().as_ptr();
            // SAFETY: `ctx_ptr` is the live context, and `JS_GetRuntime` returns the
            // runtime that owns it without transferring ownership.
            let runtime_ptr = unsafe { qjs::JS_GetRuntime(ctx_ptr) };
            let mut stats = MaybeUninit::<qjs::JSMemoryUsage>::uninit();
            // SAFETY: `runtime_ptr` is the live runtime belonging to `call_ctx`, and
            // `JS_ComputeMemoryUsage` initializes every field of `JSMemoryUsage`.
            let stats = unsafe {
                qjs::JS_ComputeMemoryUsage(runtime_ptr, stats.as_mut_ptr());
                stats.assume_init()
            };
            let object = Object::new(call_ctx)?;
            object.set("physicalTotal", stats.malloc_size)?;
            object.set("heapTotal", stats.malloc_size)?;
            object.set("heapUsed", stats.memory_used_size)?;
            // QuickJS's `binary_object_size` monotonically sums transient
            // `JS_ReadObject2` input lengths (e.g. `.qbc` cache reads and
            // structured clone decodes) and is never released; external bytes
            // come from the ArrayBuffer tracker in `bootstrap.js`.
            object.set("external", 0_i64)?;
            object.set("mallocLimit", stats.malloc_limit)?;
            Ok(object.into_value())
        },
    )
}

fn report_unhandled_exception_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<Value<'js>> {
            Err(call_ctx.throw(value))
        },
    )
}

struct PropertyEnumGuard {
    ctx_ptr: *mut qjs::JSContext,
    tab: *mut qjs::JSPropertyEnum,
    len: u32,
}

impl Drop for PropertyEnumGuard {
    fn drop(&mut self) {
        if !self.tab.is_null() {
            // SAFETY: `tab` and `len` were returned by `JS_GetOwnPropertyNames`
            // on `self.ctx_ptr` and are freed exactly once here.
            unsafe {
                qjs::JS_FreePropertyEnum(self.ctx_ptr, self.tab, self.len);
            }
        }
    }
}

fn get_own_non_index_properties_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              value: Value<'js>,
              filter_flags: u32|
              -> rquickjs::Result<Value<'js>> {
            if !value.is_object() {
                return Err(Exception::throw_type(&call_ctx, "object expected"));
            }
            let ctx_ptr = call_ctx.as_raw().as_ptr();
            let mut raw_flags = qjs::JS_GPN_STRING_MASK;
            if filter_flags & 2 != 0 {
                raw_flags |= qjs::JS_GPN_ENUM_ONLY;
            }
            let flags = c_int::try_from(raw_flags).expect("JS_GPN flags fit in c_int");
            let mut tab: *mut qjs::JSPropertyEnum = std::ptr::null_mut();
            let mut len: u32 = 0;
            // SAFETY: `ctx_ptr` is live and `value` is an object in `call_ctx`;
            // `JS_GetOwnPropertyNames` initializes `tab` and `len` on success.
            if unsafe {
                qjs::JS_GetOwnPropertyNames(
                    ctx_ptr,
                    &raw mut tab,
                    &raw mut len,
                    value.as_raw(),
                    flags,
                )
            } < 0
            {
                return Err(rquickjs::Error::Exception);
            }
            let _guard = PropertyEnumGuard { ctx_ptr, tab, len };
            let keys = Array::new(call_ctx.clone())?;
            if len == 0 || tab.is_null() {
                return Ok(keys.into_value());
            }
            let keys_raw = keys.as_raw();
            let prop_flags =
                c_int::try_from(qjs::JS_PROP_C_W_E).expect("JS_PROP_C_W_E fits in c_int");
            let count = usize::try_from(len).expect("u32 property count fits usize");
            // SAFETY: `tab` is non-null and initialized with `count` entries by
            // `JS_GetOwnPropertyNames`; `_guard` keeps it alive for this loop.
            let entries = unsafe { std::slice::from_raw_parts(tab, count) };
            let mut index = 0_u32;
            for entry in entries {
                let mut cstr_len: qjs::size_t = 0;
                // SAFETY: `entry.atom` is owned by `tab` until `_guard` drops.
                let cstr =
                    unsafe { qjs::JS_AtomToCStringLen(ctx_ptr, &raw mut cstr_len, entry.atom) };
                if cstr.is_null() {
                    return Err(rquickjs::Error::Exception);
                }
                let byte_len = usize::try_from(cstr_len).expect("QuickJS string length fits usize");
                // SAFETY: `cstr` points to `byte_len` initialized bytes until `JS_FreeCString`.
                let bytes = unsafe { std::slice::from_raw_parts(cstr.cast::<u8>(), byte_len) };
                if is_array_index(bytes) {
                    // SAFETY: `cstr` was returned by `JS_AtomToCStringLen` on `ctx_ptr`.
                    unsafe { qjs::JS_FreeCString(ctx_ptr, cstr) };
                    continue;
                }
                let js_key = if std::str::from_utf8(bytes).is_ok() {
                    // SAFETY: `cstr` is no longer needed once UTF-8 validity is checked.
                    unsafe { qjs::JS_FreeCString(ctx_ptr, cstr) };
                    // SAFETY: `entry.atom` is live; `JS_AtomToString` returns an owned JSValue.
                    let key_val = unsafe { qjs::JS_AtomToString(ctx_ptr, entry.atom) };
                    // SAFETY: `JS_IsException` only reads the tag of `key_val`.
                    if unsafe { qjs::JS_IsException(key_val) } {
                        return Err(rquickjs::Error::Exception);
                    }
                    key_val
                } else {
                    let text = wtf8_to_string(bytes);
                    // SAFETY: `cstr` was decoded into `text` and is no longer needed.
                    unsafe { qjs::JS_FreeCString(ctx_ptr, cstr) };
                    let key = rquickjs::String::from_str(call_ctx.clone(), &text)?;
                    value_into_raw(&call_ctx, key.into_value())
                };
                // SAFETY: `keys_raw` is a live `Array` in `call_ctx`;
                // `JS_DefinePropertyValueUint32` consumes `js_key` on both paths.
                if unsafe {
                    qjs::JS_DefinePropertyValueUint32(ctx_ptr, keys_raw, index, js_key, prop_flags)
                } < 0
                {
                    return Err(rquickjs::Error::Exception);
                }
                index += 1;
            }
            Ok(keys.into_value())
        },
    )
}

fn is_array_index(key: &[u8]) -> bool {
    let Some(&first) = key.first() else {
        return false;
    };
    if !first.is_ascii_digit() || (key.len() > 1 && first == b'0') || key.len() > 10 {
        return false;
    }
    let mut value = 0_u64;
    for &byte in key {
        if !byte.is_ascii_digit() {
            return false;
        }
        value = value * 10 + u64::from(byte - b'0');
    }
    value < u64::from(u32::MAX)
}

fn set_promise_hooks_function<'js>(
    ctx: &Ctx<'js>,
    state: Rc<RefCell<PromiseHooksState>>,
    active: Rc<Cell<bool>>,
    promise_hook: WeakPromiseHookController,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              init: Value<'js>,
              before: Value<'js>,
              after: Value<'js>,
              resolve: Value<'js>|
              -> rquickjs::Result<()> {
            let init = save_hook(&call_ctx, &init)?;
            let before = save_hook(&call_ctx, &before)?;
            let after = save_hook(&call_ctx, &after)?;
            let resolve = save_hook(&call_ctx, &resolve)?;
            let mut hooks = state.borrow_mut();
            hooks.init = init;
            hooks.before = before;
            hooks.after = after;
            hooks.resolve = resolve;
            active.set(
                hooks.init.is_some()
                    || hooks.before.is_some()
                    || hooks.after.is_some()
                    || hooks.resolve.is_some(),
            );
            drop(hooks);
            promise_hook.sync();
            Ok(())
        },
    )
}

fn save_hook<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> rquickjs::Result<Option<Persistent<Function<'static>>>> {
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    let Some(function) = value.as_function() else {
        return Err(Exception::throw_type(
            ctx,
            "promise hook must be a function",
        ));
    };
    Ok(Some(Persistent::save(ctx, function.clone())))
}

fn realm_create_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
    runtime: Runtime,
    wasm: Rc<RefCell<super::wasm::WasmState>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, _codegen_strings: Opt<bool>| -> rquickjs::Result<Value<'js>> {
            // SAFETY: `call_ctx` is the live context and `JS_GetRuntime` returns its
            // owning runtime without transferring ownership.
            let runtime_ptr = unsafe { qjs::JS_GetRuntime(call_ctx.as_raw().as_ptr()) };
            // SAFETY: the runtime is locked while this callback runs, and
            // `JS_NewContext` creates a new context in that same runtime.
            let raw_context = unsafe { qjs::JS_NewContext(runtime_ptr) };
            let Some(raw_context) = std::ptr::NonNull::new(raw_context) else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "failed to create JavaScript realm",
                ));
            };
            // SAFETY: `JS_NewContext` returned a context with an owned reference that
            // `Context::from_raw` takes over and frees when the realm is destroyed.
            let context = unsafe { rquickjs::Context::from_raw(raw_context, runtime.clone()) };
            let raw_context = context.as_raw();
            let id = {
                let mut table = realms.borrow_mut();
                table.next_id = table.next_id.wrapping_add(1).max(1);
                let id = table.next_id;
                table.contexts.insert(id, context);
                id
            };
            // SAFETY: the realm context is stored in `realms` and the runtime lock is
            // held; the temporary `Ctx` only borrows the context for this callback.
            let realm_ctx: Ctx<'js> = unsafe { Ctx::from_raw(raw_context) };
            super::wasm::install(&realm_ctx, &wasm)?;
            let global = realm_ctx.globals().into_value();
            let out = Array::new(call_ctx.clone())?;
            out.set(0, id)?;
            out.set(1, global)?;
            Ok(out.into_value())
        },
    )
}

fn realm_destroy_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(ctx.clone(), move |_call_ctx: Ctx<'js>, id: u32| {
        realms.borrow_mut().contexts.remove(&id);
    })
}

fn target_realm_context<'js>(
    call_ctx: &Ctx<'js>,
    realms: &Rc<RefCell<RealmTable>>,
    id: i32,
) -> rquickjs::Result<Ctx<'js>> {
    if id == 0 {
        return Ok(call_ctx.clone());
    }
    let Some(id) = u32::try_from(id).ok() else {
        return Err(Exception::throw_type(call_ctx, "Unknown vm context"));
    };
    let Some(raw) = realms
        .borrow()
        .contexts
        .get(&id)
        .map(rquickjs::Context::as_raw)
    else {
        return Err(Exception::throw_type(call_ctx, "Unknown vm context"));
    };
    // SAFETY: the target context is owned by `realms` for the duration of the runtime
    // lock held by this call; `from_raw` duplicates its reference for the local `Ctx`.
    Ok(unsafe { Ctx::from_raw(raw) })
}

fn make_eval_result<'js>(
    call_ctx: &Ctx<'js>,
    threw: bool,
    value: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    let out = Array::new(call_ctx.clone())?;
    out.set(0, threw)?;
    out.set(1, value)?;
    Ok(out.into_value())
}

#[derive(Default)]
struct ScriptTimeoutState {
    active: RefCell<Vec<ScriptTimeout>>,
}

struct ScriptTimeout {
    deadline: Instant,
    timeout_ms: u32,
}

impl ScriptTimeoutState {
    fn expired(&self, now: Instant) -> bool {
        self.active
            .try_borrow()
            .is_ok_and(|active| active.iter().any(|entry| entry.deadline <= now))
    }

    fn expiring_timeout_ms(&self) -> Option<u32> {
        let now = Instant::now();
        self.active
            .borrow()
            .iter()
            .filter(|entry| entry.deadline <= now)
            .min_by_key(|entry| entry.deadline)
            .map(|entry| entry.timeout_ms)
    }
}

unsafe extern "C" fn script_timeout_interrupt(
    _ctx: *mut qjs::JSContext,
    opaque: *mut c_void,
) -> c_int {
    // SAFETY: `ScriptTimeoutGuard` keeps the pointed-to state alive and pins the
    // interrupt handler only while `opaque` is valid.
    let state = unsafe { &*opaque.cast::<ScriptTimeoutState>() };
    c_int::from(state.expired(Instant::now()))
}

struct ScriptTimeoutGuard {
    state: Rc<ScriptTimeoutState>,
    runtime: *mut qjs::JSRuntime,
    installed: bool,
}

impl ScriptTimeoutGuard {
    fn start(ctx: &Ctx<'_>, state: &Rc<ScriptTimeoutState>, timeout_ms: u32) -> Self {
        // SAFETY: `ctx` is live and `JS_GetRuntime` returns its owning runtime
        // without transferring ownership.
        let runtime = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        let installed = {
            let mut active = state.active.borrow_mut();
            let installed = active.is_empty();
            active.push(ScriptTimeout {
                deadline,
                timeout_ms,
            });
            installed
        };
        if installed {
            let opaque = Rc::as_ptr(state).cast_mut().cast::<c_void>();
            // SAFETY: `state` is owned by the closure for the lifetime of the
            // runtime, and the handler is cleared by the outermost guard before
            // that closure can be dropped.
            unsafe {
                qjs::JS_SetInterruptHandler(runtime, Some(script_timeout_interrupt), opaque);
            }
        }
        Self {
            state: Rc::clone(state),
            runtime,
            installed,
        }
    }

    fn timed_out_ms(&self) -> Option<u32> {
        self.state.expiring_timeout_ms()
    }
}

impl Drop for ScriptTimeoutGuard {
    fn drop(&mut self) {
        let empty = {
            let mut active = self.state.active.borrow_mut();
            active.pop();
            active.is_empty()
        };
        if self.installed && empty {
            // SAFETY: `runtime` belongs to the runtime whose `realmRun` callback
            // installed this guard, and the matching owned state is still alive.
            unsafe {
                qjs::JS_SetInterruptHandler(self.runtime, None, std::ptr::null_mut());
            }
        }
    }
}

fn script_timeout_error<'js>(ctx: &Ctx<'js>, timeout_ms: u32) -> rquickjs::Result<Value<'js>> {
    let exception = Exception::from_message(
        ctx.clone(),
        &format!("Script execution timed out after {timeout_ms}ms"),
    )?;
    let error = exception.as_object();
    error.set("code", "ERR_SCRIPT_EXECUTION_TIMEOUT")?;
    Ok(error.clone().into_value())
}

fn adjust_source_offsets(source: &str, line_offset: usize, column_offset: usize) -> Cow<'_, str> {
    if line_offset == 0 && column_offset == 0 {
        Cow::Borrowed(source)
    } else {
        let mut adjusted = String::with_capacity(source.len() + line_offset + column_offset);
        adjusted.extend(std::iter::repeat_n('\n', line_offset));
        adjusted.extend(std::iter::repeat_n(' ', column_offset));
        adjusted.push_str(source);
        Cow::Owned(adjusted)
    }
}

fn eval_with_timeout<'js>(
    call_ctx: &Ctx<'js>,
    target: &Ctx<'js>,
    timeouts: &Rc<ScriptTimeoutState>,
    timeout_ms: u32,
    eval: impl FnOnce() -> rquickjs::Result<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let timeout = if timeout_ms == 0 {
        None
    } else {
        Some(ScriptTimeoutGuard::start(call_ctx, timeouts, timeout_ms))
    };
    let eval_result = eval();
    let timed_out_ms = timeout.as_ref().and_then(ScriptTimeoutGuard::timed_out_ms);
    drop(timeout);
    match eval_result {
        Ok(value) => {
            if let Some(timeout_ms) = timed_out_ms {
                drop(value);
                let error = script_timeout_error(target, timeout_ms)?;
                make_eval_result(call_ctx, true, error)
            } else {
                make_eval_result(call_ctx, false, value)
            }
        }
        Err(rquickjs::Error::Exception) => {
            let thrown = target.catch();
            if let Some(timeout_ms) = timed_out_ms {
                drop(thrown);
                let error = script_timeout_error(target, timeout_ms)?;
                make_eval_result(call_ctx, true, error)
            } else {
                make_eval_result(call_ctx, true, thrown)
            }
        }
        Err(error) => Err(error),
    }
}

fn realm_run_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
    timeouts: Rc<ScriptTimeoutState>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              id: i32,
              source: String,
              filename: String,
              line_offset: i32,
              column_offset: i32,
              timeout_ms: u32|
              -> rquickjs::Result<Value<'js>> {
            let target = target_realm_context(&call_ctx, &realms, id)?;
            let line_offset = usize::try_from(line_offset).unwrap_or(0);
            let column_offset = usize::try_from(column_offset).unwrap_or(0);
            let source = adjust_source_offsets(&source, line_offset, column_offset);
            let filename_c = CString::new(filename)?;
            eval_with_timeout(&call_ctx, &target, &timeouts, timeout_ms, || {
                eval_global_source_owned(&target, source.into_owned(), &filename_c)
            })
        },
    )
}

fn realm_run_script_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
    scripts: Rc<RefCell<ScriptTable>>,
    registered: RegisteredModules,
    timeouts: Rc<ScriptTimeoutState>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              realm_id: i32,
              script_id: u32,
              timeout_ms: u32,
              import_id: i32,
              import_callback: Value<'js>|
              -> rquickjs::Result<Value<'js>> {
            let target = target_realm_context(&call_ctx, &realms, realm_id)?;
            let (filename, compiled) = {
                let table = scripts.borrow();
                let Some(entry) = table.get(script_id) else {
                    return Err(Exception::throw_internal(
                        &call_ctx,
                        "compiled script handle is no longer valid",
                    ));
                };
                let payload = entry.bytecode.get(VM_CACHE_HASH_LEN..).unwrap_or(&[]);
                (
                    entry.filename.clone(),
                    deserialize_bytecode_function(&target, payload),
                )
            };
            let Some(compiled) = compiled else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "failed to deserialize compiled script bytecode",
                ));
            };
            let import_option = match import_id.cmp(&0) {
                std::cmp::Ordering::Less => CompileImportDynamically::DefaultLoader,
                std::cmp::Ordering::Greater => {
                    let Some(function) = import_callback.into_function() else {
                        return Err(Exception::throw_type(
                            &call_ctx,
                            "importModuleDynamically callback must be a function",
                        ));
                    };
                    CompileImportDynamically::Callback(function)
                }
                std::cmp::Ordering::Equal => CompileImportDynamically::Missing,
            };
            register_compile_import_route(
                &call_ctx,
                &registered,
                &filename,
                import_option,
                |callback| Ok(callback.clone()),
            )?;
            eval_with_timeout(&call_ctx, &target, &timeouts, timeout_ms, || {
                eval_compiled_script(&target, compiled)
            })
        },
    )
}

fn realm_script_cached_data_function<'js>(
    ctx: &Ctx<'js>,
    scripts: Rc<RefCell<ScriptTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, script_id: u32| -> rquickjs::Result<Value<'js>> {
            let table = scripts.borrow();
            let Some(entry) = table.get(script_id) else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "compiled script handle is no longer valid",
                ));
            };
            let bytes = TypedArray::<u8>::new(call_ctx.clone(), entry.bytecode.as_slice())?;
            Ok(bytes.into_value())
        },
    )
}

fn realm_destroy_script_function<'js>(
    ctx: &Ctx<'js>,
    scripts: Rc<RefCell<ScriptTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(ctx.clone(), move |script_id: u32| {
        scripts.borrow_mut().remove(script_id);
    })
}

fn make_compile_result<'js>(
    ctx: &Ctx<'js>,
    threw: bool,
    value: Value<'js>,
    cached_data: Option<&[u8]>,
    rejected: Option<bool>,
) -> rquickjs::Result<Value<'js>> {
    let out = Array::new(ctx.clone())?;
    out.set(0, threw)?;
    out.set(1, value)?;
    let cached = match cached_data {
        Some(bytes) => TypedArray::<u8>::new_copy(ctx.clone(), bytes)?.into_value(),
        None => Value::new_null(ctx.clone()),
    };
    out.set(2, cached)?;
    let rejected = rejected.map_or_else(
        || Value::new_undefined(ctx.clone()),
        |rejected| Value::new_bool(ctx.clone(), rejected),
    );
    out.set(3, rejected)?;
    Ok(out.into_value())
}

fn build_compile_wrapper_source(
    source: &str,
    parameter_names: &[String],
    line_offset: usize,
    column_offset: usize,
    extension_count: usize,
) -> String {
    let params_len: usize = parameter_names.iter().map(|name| name.len() + 1).sum();
    let mut function_source = String::with_capacity(
        source.len() + params_len + line_offset + column_offset + extension_count * 26 + 64,
    );
    if extension_count == 0 {
        function_source.push_str("(function(");
    } else {
        function_source.push_str("(function(__thinpack_exts){return function(");
    }
    for (index, name) in parameter_names.iter().enumerate() {
        if index > 0 {
            function_source.push(',');
        }
        function_source.push_str(name);
    }
    function_source.push_str("){");
    for index in 0..extension_count {
        let _ = write!(function_source, "with(__thinpack_exts[{index}]){{");
    }
    function_source.extend(std::iter::repeat_n('\n', line_offset));
    function_source.extend(std::iter::repeat_n(' ', column_offset));
    function_source.push_str(source);
    function_source.extend(std::iter::repeat_n('}', extension_count));
    if extension_count == 0 {
        function_source.push_str("})");
    } else {
        function_source.push_str("}})");
    }
    function_source
}

enum CompileImportDynamically<'js> {
    Missing,
    DefaultLoader,
    Callback(Function<'js>),
}

struct VmCompileOptions<'js> {
    line_offset: usize,
    column_offset: usize,
    cached_data: Option<Vec<u8>>,
    produce_cached_data: bool,
    import_module_dynamically: CompileImportDynamically<'js>,
}

fn parse_vm_compile_options<'js>(
    call_ctx: &Ctx<'js>,
    compile_options: &Object<'js>,
) -> rquickjs::Result<VmCompileOptions<'js>> {
    let line_offset = usize::try_from(compile_options.get::<_, i32>("lineOffset")?).unwrap_or(0);
    let column_offset =
        usize::try_from(compile_options.get::<_, i32>("columnOffset")?).unwrap_or(0);
    let cached_data = compile_options.get::<_, Value<'js>>("cachedData")?;
    let cached_data = if cached_data.is_null() || cached_data.is_undefined() {
        None
    } else {
        let view = TypedArray::<u8>::from_value(cached_data)?;
        // SAFETY: the byte slice is copied before any JavaScript can run.
        Some(unsafe { view.as_bytes() }.unwrap_or(&[]).to_vec())
    };
    let produce_cached_data = compile_options.get::<_, bool>("produceCachedData")?;
    let import_module_dynamically_id =
        compile_options.get::<_, i32>("importModuleDynamicallyId")?;
    let import_module_dynamically =
        compile_options.get::<_, Value<'js>>("importModuleDynamically")?;
    let import_module_dynamically = match import_module_dynamically_id {
        -1 => CompileImportDynamically::DefaultLoader,
        id if id > 0 => {
            let Some(function) = import_module_dynamically.as_function() else {
                return Err(Exception::throw_type(
                    call_ctx,
                    "importModuleDynamically must be a function",
                ));
            };
            CompileImportDynamically::Callback(function.clone())
        }
        _ => CompileImportDynamically::Missing,
    };
    Ok(VmCompileOptions {
        line_offset,
        column_offset,
        cached_data,
        produce_cached_data,
        import_module_dynamically,
    })
}

struct CompiledBytecode {
    compiled: qjs::JSValue,
    produced: Option<Vec<u8>>,
    rejected: Option<bool>,
}

enum CompileBytecodeOutcome<'js> {
    Compiled(CompiledBytecode),
    Thrown(Value<'js>),
}

fn compile_cached_bytecode<'js>(
    target: &Ctx<'js>,
    source: &str,
    filename: &CString,
    cache_hash: u64,
    cached_data: Option<&[u8]>,
    produce_cached_data: bool,
) -> rquickjs::Result<CompileBytecodeOutcome<'js>> {
    let mut rejected = cached_data.map(|_| true);
    let mut hit_bytes = None;
    let mut compiled = None;
    if let Some(cached) = cached_data
        && let Some(payload) = decode_vm_cached_data(cached, cache_hash)
        && let Some(value) = deserialize_bytecode_function(target, payload)
    {
        compiled = Some(value);
        rejected = Some(false);
        if produce_cached_data {
            hit_bytes = Some(cached);
        }
    }
    let compiled = match compiled {
        Some(value) => value,
        None => match compile_global_source_owned(target, source.to_owned(), filename) {
            Ok(value) => value,
            Err(rquickjs::Error::Exception) => {
                return Ok(CompileBytecodeOutcome::Thrown(target.catch()));
            }
            Err(error) => return Err(error),
        },
    };
    let produced = if produce_cached_data {
        hit_bytes.map_or_else(
            || {
                serialize_bytecode_function(target.as_raw().as_ptr(), compiled)
                    .and_then(|payload| encode_vm_cached_data(cache_hash, &payload))
            },
            |bytes| Some(bytes.to_vec()),
        )
    } else {
        None
    };
    Ok(CompileBytecodeOutcome::Compiled(CompiledBytecode {
        compiled,
        produced,
        rejected,
    }))
}

fn register_compile_import_route<'js>(
    call_ctx: &Ctx<'js>,
    registered: &RegisteredModules,
    filename: &str,
    import_module_dynamically: CompileImportDynamically<'js>,
    referrer: impl FnOnce(&Function<'js>) -> rquickjs::Result<Function<'js>>,
) -> rquickjs::Result<()> {
    let route = match import_module_dynamically {
        CompileImportDynamically::Missing => CompileImportRoute::Missing,
        CompileImportDynamically::DefaultLoader => CompileImportRoute::DefaultLoader,
        CompileImportDynamically::Callback(callback) => {
            let referrer = referrer(&callback)?;
            CompileImportRoute::callback(call_ctx, callback, referrer)
        }
    };
    registered.set_compile_import_route(filename, route);
    Ok(())
}

fn apply_context_extensions<'js>(
    target: &Ctx<'js>,
    factory: Value<'js>,
    extension_values: Vec<Value<'js>>,
) -> rquickjs::Result<Result<Value<'js>, Value<'js>>> {
    if extension_values.is_empty() {
        return Ok(Ok(factory));
    }
    let Some(factory) = factory.into_function() else {
        return Err(Exception::throw_internal(
            target,
            "failed to compile function factory",
        ));
    };
    let extension_array = Array::new(target.clone())?;
    for (index, extension) in extension_values.into_iter().enumerate() {
        extension_array.set(index, extension)?;
    }
    match factory.call::<_, Value<'js>>((extension_array,)) {
        Ok(function) => Ok(Ok(function)),
        Err(rquickjs::Error::Exception) => Ok(Err(target.catch())),
        Err(error) => Err(error),
    }
}

fn realm_compile_script_function<'js>(
    ctx: &Ctx<'js>,
    scripts: Rc<RefCell<ScriptTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              source: String,
              filename: String,
              compile_options: Object<'js>|
              -> rquickjs::Result<Value<'js>> {
            let VmCompileOptions {
                line_offset,
                column_offset,
                cached_data,
                produce_cached_data,
                import_module_dynamically: _,
            } = parse_vm_compile_options(&call_ctx, &compile_options)?;
            let adjusted = adjust_source_offsets(&source, line_offset, column_offset);
            let Ok(filename_c) = CString::new(filename.as_str()) else {
                return Err(Exception::throw_type(&call_ctx, "Invalid filename"));
            };
            let cache_hash = bytecode_cache_hash(&filename, &adjusted);
            let bytecode = match compile_cached_bytecode(
                &call_ctx,
                &adjusted,
                &filename_c,
                cache_hash,
                cached_data.as_deref(),
                true,
            )? {
                CompileBytecodeOutcome::Compiled(bytecode) => bytecode,
                CompileBytecodeOutcome::Thrown(thrown) => {
                    return make_compile_result(&call_ctx, true, thrown, None, None);
                }
            };
            // SAFETY: `bytecode.compiled` is an owned non-exception `JSValue` returned by
            // `compile_cached_bytecode` and is not passed to `JS_EvalFunction`, so free it here.
            unsafe { qjs::JS_FreeValue(call_ctx.as_raw().as_ptr(), bytecode.compiled) };
            let Some(produced) = bytecode.produced else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "failed to serialize script bytecode",
                ));
            };
            let returned_cache = produce_cached_data.then(|| produced.clone());
            let script_id = scripts.borrow_mut().insert(filename, produced);
            make_compile_result(
                &call_ctx,
                false,
                Value::new_int(call_ctx.clone(), script_id.cast_signed()),
                returned_cache.as_deref(),
                bytecode.rejected,
            )
        },
    )
}

fn realm_compile_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
    registered: RegisteredModules,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              id: i32,
              source: String,
              params: Array<'js>,
              extensions: Array<'js>,
              filename: String,
              compile_options: Object<'js>|
              -> rquickjs::Result<Value<'js>> {
            let VmCompileOptions {
                line_offset,
                column_offset,
                cached_data,
                produce_cached_data,
                import_module_dynamically,
            } = parse_vm_compile_options(&call_ctx, &compile_options)?;
            let target = target_realm_context(&call_ctx, &realms, id)?;
            let mut parameter_names = Vec::with_capacity(params.len());
            for parameter in params.iter::<rquickjs::String<'js>>() {
                parameter_names.push(js_string_to_rust(&parameter?)?);
            }
            let extension_values = extensions
                .iter::<Value<'js>>()
                .collect::<rquickjs::Result<Vec<_>>>()?;
            let function_source = build_compile_wrapper_source(
                &source,
                &parameter_names,
                line_offset,
                column_offset,
                extension_values.len(),
            );
            let Ok(filename_c) = CString::new(filename.as_str()) else {
                return Err(Exception::throw_type(&call_ctx, "Invalid filename"));
            };
            let cache_hash = bytecode_cache_hash(&filename, &function_source);
            let bytecode = match compile_cached_bytecode(
                &target,
                &function_source,
                &filename_c,
                cache_hash,
                cached_data.as_deref(),
                produce_cached_data,
            )? {
                CompileBytecodeOutcome::Compiled(bytecode) => bytecode,
                CompileBytecodeOutcome::Thrown(thrown) => {
                    return make_compile_result(&call_ctx, true, thrown, None, None);
                }
            };
            let factory = match eval_compiled_script(&target, bytecode.compiled) {
                Ok(factory) => factory,
                Err(rquickjs::Error::Exception) => {
                    return make_compile_result(&call_ctx, true, target.catch(), None, None);
                }
                Err(error) => return Err(error),
            };
            let function = match apply_context_extensions(&target, factory, extension_values)? {
                Ok(function) => function,
                Err(thrown) => {
                    return make_compile_result(&call_ctx, true, thrown, None, None);
                }
            };
            register_compile_import_route(
                &call_ctx,
                &registered,
                &filename,
                import_module_dynamically,
                |_| {
                    function.as_function().cloned().ok_or_else(|| {
                        Exception::throw_internal(
                            &call_ctx,
                            "failed to register dynamic import callback",
                        )
                    })
                },
            )?;
            make_compile_result(
                &call_ctx,
                false,
                function,
                bytecode.produced.as_deref(),
                bytecode.rejected,
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{
        compile_global_source_owned, is_cacheable_script_specifier, read_cached_bytecode,
        serialize_bytecode_function, write_private_cache_file,
    };

    #[test]
    fn caches_builtin_and_runtime_script_specifiers() {
        for specifier in [
            "file:///app/index.mjs",
            "/app/index.cjs",
            "node:fs",
            "node:thinpack/internal/binding/buffer",
            "thinpack:engine/bootstrap",
            "thinpack:engine/core-facade",
        ] {
            assert!(
                is_cacheable_script_specifier(specifier),
                "expected {specifier} to be cacheable"
            );
        }
        for specifier in ["inline:core-eval", "[eval]", "<finish>", "relative.js"] {
            assert!(
                !is_cacheable_script_specifier(specifier),
                "expected {specifier} not to be cacheable"
            );
        }
    }

    #[test]
    fn read_cached_bytecode_round_trips_and_rejects_invalid_entries() {
        struct TempRoot(std::path::PathBuf);
        impl Drop for TempRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let suffix = super::secure_fs::random_suffix().expect("random suffix");
        let root = TempRoot(std::env::temp_dir().join(format!("thinpack-bc-unit-{suffix}")));
        std::fs::create_dir(&root.0).expect("create temp dir");
        let cache_file = root.0.join("entry.qbc");
        let empty_file = root.0.join("empty.qbc");
        let corrupt_file = root.0.join("corrupt.qbc");

        let runtime = rquickjs::Runtime::new().expect("runtime");
        let context = rquickjs::Context::full(&runtime).expect("context");
        context.with(|ctx| {
            let name = std::ffi::CString::new("thinpack:engine/test").expect("cstr");
            let compiled =
                compile_global_source_owned(&ctx, "1 + 2".to_owned(), &name).expect("compile");
            let bytes =
                serialize_bytecode_function(ctx.as_raw().as_ptr(), compiled).expect("serialize");
            // SAFETY: `compiled` is a live owned value returned by `compile_global_source`.
            unsafe { rquickjs::qjs::JS_FreeValue(ctx.as_raw().as_ptr(), compiled) };

            write_private_cache_file(&root.0, &cache_file, &bytes).expect("write cache file");
            let restored = read_cached_bytecode(&ctx, &cache_file).expect("read cached bytecode");
            let value = super::eval_compiled_script(&ctx, restored).expect("eval cached bytecode");
            assert_eq!(value.as_int(), Some(3));

            write_private_cache_file(&root.0, &empty_file, &[]).expect("write empty file");
            assert!(read_cached_bytecode(&ctx, &empty_file).is_none());

            write_private_cache_file(&root.0, &corrupt_file, b"not-bytecode")
                .expect("write corrupt file");
            assert!(read_cached_bytecode(&ctx, &corrupt_file).is_none());

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;

                std::fs::set_permissions(&cache_file, std::fs::Permissions::from_mode(0o644))
                    .expect("set loose permissions");
                assert!(read_cached_bytecode(&ctx, &cache_file).is_none());
            }
        });
    }
}
