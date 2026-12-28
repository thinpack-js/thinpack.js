//! Production-compatible hidden `__thinpack.core` facade for the rquickjs backend.

mod bytecode_cache;
mod promise_hooks;
mod realm;

#[cfg(feature = "napi")]
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ffi::{CString, c_char, c_int};
use std::mem::MaybeUninit;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use crate::source::{ExtensionFileSource, LoadedExtensionCode};
use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Exception, Function, Object, TypedArray, Value, qjs};

use crate::wtf8_to_string;

use super::convert::value_into_raw;
use super::modules::{RegisteredModules, rewrite_link_error_value, with_nul_terminated_source};

pub use self::bytecode_cache::set_bytecode_cache_dir;
pub(super) use self::bytecode_cache::{
    BytecodeKind, bytecode_cache_path, deserialize_bytecode_raw, open_cached_bytecode,
    write_cached_bytecode,
};
use self::bytecode_cache::{deserialize_bytecode_function, read_cached_bytecode};
use self::promise_hooks::set_promise_hooks_function;
pub(crate) use self::promise_hooks::{
    PromiseHookController, PromiseHooksState, WeakPromiseHookController,
};
pub(crate) use self::realm::RealmTable;
#[cfg(feature = "wasm")]
pub(crate) use self::realm::{
    RealmHook, RealmHooks, install_realm_hook_registrar, register_realm_hook,
    remove_realm_hook_registrar,
};
use self::realm::{
    ScriptTable, ScriptTimeoutState, realm_compile_function, realm_compile_script_function,
    realm_create_function, realm_destroy_function, realm_destroy_script_function,
    realm_run_function, realm_run_script_function, realm_script_cached_data_function,
};

const CORE_FACADE: ExtensionFileSource = ExtensionFileSource::new_compressed(
    "thinpack:engine/core-facade",
    thinpack_js::js_script!("rquickjs/core_facade.js"),
);

fn core_facade_code() -> &'static LoadedExtensionCode {
    static CODE: OnceLock<LoadedExtensionCode> = OnceLock::new();
    CODE.get_or_init(|| {
        CORE_FACADE
            .load_script_code()
            .expect("embedded core facade source is valid")
    })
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
    promise_hooks: &Rc<RefCell<PromiseHooksState>>,
    promise_hooks_active: &Rc<Cell<bool>>,
    promise_hook: WeakPromiseHookController,
    #[cfg(feature = "wasm")] realm_hooks: &Rc<RefCell<RealmHooks>>,
    #[cfg(feature = "napi")] napi: &Rc<RefCell<NativeAddonSlot>>,
    memory_counters: Arc<super::ab_tracker::MemoryCounters>,
) -> rquickjs::Result<()> {
    let helpers: Object<'js> = ctx.globals().get("__engineCore")?;
    helpers.set("coreEvalContext", eval_context_function(ctx)?)?;
    helpers.set(
        "coreLoadNativeAddon",
        load_native_addon_function(
            ctx,
            #[cfg(feature = "napi")]
            Rc::clone(napi),
        )?,
    )?;
    helpers.set("coreRequireEsm", require_esm_function(ctx, registered)?)?;
    helpers.set("coreGetPromiseDetails", promise_details_function(ctx)?)?;
    helpers.set(
        "coreMemoryUsage",
        memory_usage_function(ctx, memory_counters)?,
    )?;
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
        realm_create_function(
            ctx,
            Rc::clone(realms),
            #[cfg(feature = "wasm")]
            Rc::clone(realm_hooks),
        )?,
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
    eval_cached_extension_code(ctx, CORE_FACADE.specifier, core_facade_code())?;
    Ok(())
}

/// Per-runtime hook supplying Node-API (`.node`) native addon loading.
///
/// Installed only when the `napi` extension is registered so link-kit builds
/// without `napi` hold zero strong references to `thinpack-napi` and can
/// garbage-collect the entire bridge.
#[cfg(feature = "napi")]
pub(crate) trait NativeAddonLoader {
    fn load(
        &self,
        ctx: &Ctx<'_>,
        filename: &str,
        bytes: &TypedArray<'_, u8>,
    ) -> rquickjs::Result<qjs::JSValue>;
    fn clear(&self);
}

#[cfg(feature = "napi")]
#[derive(Default)]
pub(crate) struct NativeAddonSlot {
    loader: Option<Rc<dyn NativeAddonLoader>>,
}

#[cfg(feature = "napi")]
impl NativeAddonSlot {
    pub(crate) fn clear(&mut self) {
        if let Some(loader) = self.loader.take() {
            loader.clear();
        }
    }

    fn get(&self) -> Option<Rc<dyn NativeAddonLoader>> {
        self.loader.as_ref().map(Rc::clone)
    }

    fn set(&mut self, loader: Rc<dyn NativeAddonLoader>) {
        self.loader = Some(loader);
    }
}

#[cfg(feature = "napi")]
struct NativeAddonRegistrar {
    slot: Rc<RefCell<NativeAddonSlot>>,
}

// SAFETY: `NativeAddonRegistrar` carries no borrowed `'js` lifetime; its owned
// `Rc<RefCell<NativeAddonSlot>>` is removed in `RQuickJsRuntime::drop` before
// `Runtime` is freed.
#[cfg(feature = "napi")]
unsafe impl rquickjs::JsLifetime<'_> for NativeAddonRegistrar {
    type Changed<'to> = Self;
}

#[cfg(feature = "napi")]
pub(crate) fn install_native_addon_registrar(ctx: &Ctx<'_>, slot: Rc<RefCell<NativeAddonSlot>>) {
    let _ = ctx.store_userdata(NativeAddonRegistrar { slot });
}

#[cfg(feature = "napi")]
pub(crate) fn remove_native_addon_registrar(ctx: &Ctx<'_>) {
    let _ = ctx.remove_userdata::<NativeAddonRegistrar>();
}

#[cfg(feature = "napi")]
fn register_native_addon_loader(ctx: &Ctx<'_>, loader: Rc<dyn NativeAddonLoader>) {
    if let Some(registrar) = ctx.userdata::<NativeAddonRegistrar>() {
        registrar.slot.borrow_mut().set(loader);
    }
}

#[cfg(feature = "napi")]
struct ThinpackNapiLoader {
    state: Rc<RefCell<thinpack_napi::NativeAddonState>>,
}

#[cfg(feature = "napi")]
impl NativeAddonLoader for ThinpackNapiLoader {
    fn load(
        &self,
        ctx: &Ctx<'_>,
        filename: &str,
        bytes: &TypedArray<'_, u8>,
    ) -> rquickjs::Result<qjs::JSValue> {
        let (env_ptr, register) = {
            // SAFETY: `bytes` is only read while staging the addon file before
            // `dlopen`; no JavaScript runs while the slice is live, and the borrow
            // ends before `invoke_register` runs addon code.
            let slice = unsafe { bytes.as_bytes() }.unwrap_or(&[]);
            thinpack_napi::NativeAddonState::open_and_prepare(&self.state, ctx, filename, slice)?
        };
        crate::trace_capability("napi");
        crate::trace_module(std::path::Path::new(filename));
        // `RefCell<NativeAddonState>` and `bytes` are NOT borrowed during addon
        // registration so the addon may re-entrantly load another addon or mutate
        // the backing buffer.
        // SAFETY: `env_ptr` was returned by `open_and_prepare` for `ctx` and
        // stays owned by `self.state` until runtime teardown.
        let value =
            unsafe { thinpack_napi::NativeAddonState::invoke_register(ctx, env_ptr, register) }?;
        Ok(value_into_raw(ctx, value))
    }

    fn clear(&self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.clear();
        }
    }
}

#[cfg(feature = "napi")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "DirectSyncHandler requires returning Result<JSValue, JsError>"
)]
fn op_install_napi(
    ctx: &Ctx<'_>,
    _args: &[qjs::JSValue],
) -> Result<qjs::JSValue, crate::error::JsError> {
    let loader: Rc<dyn NativeAddonLoader> = Rc::new(ThinpackNapiLoader {
        state: Rc::new(RefCell::new(thinpack_napi::NativeAddonState::default())),
    });
    register_native_addon_loader(ctx, loader);
    Ok(qjs::JS_UNDEFINED)
}

/// Builds the Node-API (`napi`) engine extension.
///
/// Registering this extension installs the runtime's native addon loader so
/// `require('./addon.node')` and `process.dlopen()` can load Node-API addons.
#[cfg(feature = "napi")]
#[must_use]
pub fn napi_extension() -> crate::Extension {
    const OPS: &[crate::OpDecl] = &[crate::OpDecl::direct_sync(
        "op_thinpack_napi_install",
        op_install_napi,
    )];
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new(
        "<napi-init>",
        "__thinpack.ops.op_thinpack_napi_install(); delete __thinpack.ops.op_thinpack_napi_install;",
    )];
    crate::Extension {
        name: "thinpack_node_napi",
        ops: Cow::Borrowed(OPS),
        js_files: Cow::Borrowed(STARTUP),
        ..crate::Extension::default()
    }
}

fn load_native_addon_function<'js>(
    ctx: &Ctx<'js>,
    #[cfg(feature = "napi")] slot: Rc<RefCell<NativeAddonSlot>>,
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
            #[cfg(feature = "napi")]
            if let Some(loader) = slot.borrow().get() {
                // `slot` is NOT borrowed while `loader.load` runs so an addon
                // may re-entrantly load another addon.
                let raw = loader.load(&call_ctx, &filename, &bytes)?;
                // SAFETY: `loader.load` returns an owned non-exception `JSValue`
                // belonging to `call_ctx`.
                return Ok(unsafe { Value::from_raw(call_ctx.clone(), raw) });
            }
            #[cfg(not(feature = "napi"))]
            let _ = &bytes;
            Err(Exception::throw_message(
                &call_ctx,
                &format!(
                    "{filename}: native addons (.node) require the `napi` capability; re-pack with --with napi"
                ),
            ))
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

pub(super) fn compile_global_source_owned(
    ctx: &Ctx<'_>,
    mut source: String,
    filename: &CString,
) -> rquickjs::Result<qjs::JSValue> {
    source.push('\0');
    compile_global_source_nul(ctx, source.as_bytes(), filename)
}

pub(super) fn eval_global_source_owned<'js>(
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
    let cache_path = bytecode_cache_path(ctx, BytecodeKind::Script, specifier, source);
    if let Some(cached) = cache_path
        .as_ref()
        .and_then(|path| read_cached_bytecode(ctx, path))
    {
        return Ok(cached);
    }
    let compiled = with_nul_terminated_source(source, |bytes| {
        compile_global_source_nul(ctx, bytes, filename)
    })?;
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
    let cache_path = bytecode_cache_path(ctx, BytecodeKind::Script, specifier, &source);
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

/// Deserializes and evaluates precompiled classic script bytecode.
///
/// Returns `Ok(Some(value))` when `bytes` is valid script bytecode and evaluates
/// without throwing, `Ok(None)` when `bytes` fails header/version/checksum/tag
/// validation or deserialization (clearing any deserialization error so the
/// caller can fall back to source), and `Err` when evaluating the deserialized
/// script itself throws.
///
/// # Errors
///
/// Returns `Err(rquickjs::Error::Exception)` when evaluating the deserialized
/// script throws a JavaScript exception.
pub fn eval_bytecode_script(ctx: &Ctx<'_>, bytes: &[u8]) -> rquickjs::Result<Option<qjs::JSValue>> {
    let Some(compiled) = deserialize_bytecode_function(ctx, bytes) else {
        return Ok(None);
    };
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `compiled` is an owned compiled script function in `ctx`;
    // `JS_EvalFunction` consumes that ownership and returns an owned result
    // or `JS_EXCEPTION`.
    let result = unsafe { qjs::JS_EvalFunction(ctx_ptr, compiled) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of `result`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(result) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    Ok(Some(result))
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

pub(crate) fn eval_loaded_bytecode<'js>(
    ctx: &Ctx<'js>,
    bytes: &[u8],
) -> rquickjs::Result<Value<'js>> {
    let compiled = deserialize_bytecode_function(ctx, bytes)
        .ok_or_else(|| Exception::throw_internal(ctx, "invalid embedded QuickJS bytecode"))?;
    eval_compiled_script(ctx, compiled)
}

pub(crate) fn eval_cached_extension_code<'js>(
    ctx: &Ctx<'js>,
    specifier: &str,
    code: &LoadedExtensionCode,
) -> rquickjs::Result<Value<'js>> {
    match code {
        LoadedExtensionCode::Source(source) => eval_script_with_name(ctx, specifier, source),
        LoadedExtensionCode::Bytecode(bytes) => eval_loaded_bytecode(ctx, bytes),
    }
}

/// Evaluates an embedded global [`ExtensionFileSource`], using precompiled
/// `QuickJS-NG` bytecode when embedded or falling back to source compilation.
pub(crate) fn eval_extension_file<'js>(
    ctx: &Ctx<'js>,
    file: &ExtensionFileSource,
) -> rquickjs::Result<Value<'js>> {
    let code = file
        .load_script_code()
        .expect("embedded engine script is valid");
    eval_cached_extension_code(ctx, file.specifier, &code)
}

impl super::RQuickJsRuntime {
    pub(crate) fn execute_extension_code(
        &self,
        name: &str,
        code: &LoadedExtensionCode,
    ) -> Result<(), super::RQuickJsError> {
        match code {
            LoadedExtensionCode::Source(source) => self.execute_script_named(name, source),
            LoadedExtensionCode::Bytecode(bytes) => {
                *self.last_formatted_exception.borrow_mut() = None;
                self.context.with(|ctx| {
                    eval_loaded_bytecode(&ctx, bytes)
                        .map(|_| ())
                        .map_err(|error| {
                            super::error::map_engine_error_recording(
                                &ctx,
                                error,
                                &self.last_formatted_exception,
                            )
                        })
                })?;
                if !self.next_tick.pending.get() {
                    super::error::flush_pending_rejections_when_idle(self)?;
                }
                Ok(())
            }
        }
    }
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

fn memory_usage_function<'js>(
    ctx: &Ctx<'js>,
    counters: Arc<super::ab_tracker::MemoryCounters>,
) -> rquickjs::Result<Function<'js>> {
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
            let external = i64::try_from(counters.external_bytes()).unwrap_or(i64::MAX);
            let shared = i64::try_from(counters.shared_bytes()).unwrap_or(i64::MAX);
            let array_buffers = external.saturating_add(shared);
            let object = Object::new(call_ctx)?;
            object.set("physicalTotal", stats.malloc_size)?;
            object.set("heapTotal", stats.malloc_size)?;
            object.set("heapUsed", stats.memory_used_size)?;
            object.set("external", external)?;
            object.set("arrayBuffers", array_buffers)?;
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

#[cfg(test)]
mod tests {
    use super::bytecode_cache::{
        is_cacheable_script_specifier, read_cached_bytecode, serialize_bytecode_function,
        write_private_cache_file,
    };
    use super::compile_global_source_owned;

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

        let suffix = super::bytecode_cache::random_suffix().expect("random suffix");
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

    #[test]
    fn eval_extension_file_runs_source_and_precompiled_scripts() {
        assert!(super::super::BOOTSTRAP.is_precompiled_bytecode());
        let crate::source::LoadedExtensionCode::Bytecode(bootstrap_bytes) = super::super::BOOTSTRAP
            .load_script_code()
            .expect("decode precompiled bootstrap bytecode")
        else {
            panic!("expected BOOTSTRAP to embed precompiled QuickJS bytecode");
        };
        assert!(
            bootstrap_bytes
                .windows(super::super::BOOTSTRAP.specifier.len())
                .any(|w| w == super::super::BOOTSTRAP.specifier.as_bytes()),
            "precompiled BOOTSTRAP bytecode must carry exact filename atom"
        );

        let runtime = rquickjs::Runtime::new().expect("runtime");
        let context = rquickjs::Context::full(&runtime).expect("context");
        context.with(|ctx| {
            let static_file =
                crate::source::ExtensionFileSource::new("thinpack:test/static", "20 + 22");
            let value = super::eval_extension_file(&ctx, &static_file).expect("eval static");
            assert_eq!(value.as_int(), Some(42));
        });
    }

    #[test]
    fn precompiled_cjs_record_fixes_line_one_columns_and_callsite_is_toplevel() {
        let mut runtime = crate::RuntimeCore::new().expect("runtime core");
        let child_path = "/__thinpack__/child.js";
        let child_source =
            "function realBoom() { throw new Error('boom'); } module.exports = { realBoom };";
        let wrapped = format!(
            "(function (exports, require, module, __filename, __dirname) {{{child_source}\n}})"
        );

        let bytecode = runtime.runtime().context.with(|ctx| {
            let name = std::ffi::CString::new(child_path).expect("cstr");
            let compiled = compile_global_source_owned(&ctx, wrapped, &name).expect("compile");
            let bytes =
                serialize_bytecode_function(ctx.as_raw().as_ptr(), compiled).expect("serialize");
            // SAFETY: `compiled` is owned here and freed once.
            unsafe { rquickjs::qjs::JS_FreeValue(ctx.as_raw().as_ptr(), compiled) };
            bytes
        });

        let (stack_line, col_num, top_level, ctor_top_level) = runtime.runtime().context.with(|ctx| {
            let factory_raw = super::eval_bytecode_script(&ctx, &bytecode)
                .expect("eval bytecode")
                .expect("valid bytecode");
            // SAFETY: `factory_raw` is an owned function value in `ctx`.
            let factory = unsafe { rquickjs::Value::from_raw(ctx.clone(), factory_raw) };
            ctx.globals().set("__factory", factory).expect("set factory");

            let out: rquickjs::Array<'_> = ctx
                .eval(
                    "(() => {\n\
                       globalThis.__thinpack.core.recordCjsFile('/__thinpack__/child.js');\n\
                       const mod = { exports: {} };\n\
                       __factory.call(mod.exports, mod.exports, () => {}, mod, '/__thinpack__/child.js', '/__thinpack__');\n\
                       let stack = '';\n\
                       try { mod.exports.realBoom(); } catch (e) { stack = String(e.stack); }\n\
                       const prev = Error.prepareStackTrace;\n\
                       let site = null;\n\
                       Error.prepareStackTrace = (_, sites) => { site = sites[0]; return ''; };\n\
                       try { mod.exports.realBoom(); } catch (e) { void e.stack; }\n\
                       let ctorSite = null;\n\
                       Error.prepareStackTrace = (_, sites) => { ctorSite = sites[0]; return ''; };\n\
                       class Box { constructor() { void new Error().stack; } }\n\
                       new Box();\n\
                       Error.prepareStackTrace = prev;\n\
                       return [\n\
                         stack.split('\\n')[1] || '',\n\
                         site ? site.getColumnNumber() : -1,\n\
                         site ? site.isToplevel() : false,\n\
                         ctorSite ? ctorSite.isToplevel() : true,\n\
                       ];\n\
                     })()",
                )
                .expect("run precompiled cjs assertions");
            (
                out.get::<String>(0).expect("stack line"),
                out.get::<i32>(1).expect("col"),
                out.get::<bool>(2).expect("isToplevel"),
                out.get::<bool>(3).expect("ctor isToplevel"),
            )
        });
        // Column must be 33 (`Error` on original line 1), NOT 33 + 61 = 94.
        assert_eq!(
            stack_line, "    at realBoom (/__thinpack__/child.js:1:33)",
            "expected unshifted line-1 column on precompiled CJS frame"
        );
        assert_eq!(col_num, 33);
        assert!(top_level, "expected CallSite.isToplevel() === true");
        assert!(
            !ctor_top_level,
            "expected constructor CallSite.isToplevel() === false"
        );
        let _ = &mut runtime;
    }
}
