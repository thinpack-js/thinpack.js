//! Production-compatible hidden `__thinpack.core` facade for the rquickjs backend.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::mem::MaybeUninit;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;

use rquickjs::context::EvalOptions;
use rquickjs::function::Opt;
use rquickjs::promise::PromiseHookType;
use rquickjs::{
    Array, Ctx, Exception, Filter, Function, Object, Persistent, Runtime, TypedArray, Value, qjs,
};
use thinpack_engine::ExtensionFileSource;

use crate::{ModuleStore, RegisteredModules};

const CORE_FACADE: ExtensionFileSource = ExtensionFileSource::new_compressed(
    "thinpack:engine/core-facade",
    thinpack_js::js_script!("core_facade.js"),
);

fn core_facade_source() -> &'static str {
    static SOURCE: OnceLock<String> = OnceLock::new();
    SOURCE.get_or_init(|| {
        CORE_FACADE
            .load()
            .expect("embedded core facade source is valid")
    })
}

#[derive(Default)]
pub(crate) struct RealmTable {
    next_id: u32,
    contexts: HashMap<u32, rquickjs::Context>,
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

pub(crate) fn install_promise_hook(
    runtime: &Runtime,
    state: Rc<RefCell<PromiseHooksState>>,
    active: Rc<Cell<bool>>,
) {
    runtime.set_promise_hook(Some(Box::new(move |ctx, kind, promise, parent| {
        if !active.get() {
            return;
        }
        let persistent = {
            let Ok(hooks) = state.try_borrow() else {
                return;
            };
            match kind {
                PromiseHookType::Init => hooks.init.clone(),
                PromiseHookType::Before => hooks.before.clone(),
                PromiseHookType::After => hooks.after.clone(),
                PromiseHookType::Resolve => hooks.resolve.clone(),
            }
        };
        let Some(persistent) = persistent else {
            return;
        };
        let Ok(function) = persistent.restore(&ctx) else {
            return;
        };
        let result: rquickjs::Result<Value<'_>> = match kind {
            PromiseHookType::Init => function.call((promise, parent)),
            PromiseHookType::Before | PromiseHookType::After | PromiseHookType::Resolve => {
                function.call((promise,))
            }
        };
        if matches!(result, Err(rquickjs::Error::Exception)) {
            let _ = ctx.catch();
        }
    })));
}

#[expect(
    clippy::too_many_arguments,
    reason = "one facade installer threads all runtime services through a single setup call"
)]
pub(crate) fn install_core_facade<'js>(
    ctx: &Ctx<'js>,
    registered: &RegisteredModules,
    callbacks: &Rc<RefCell<crate::host::CallbackTable>>,
    realms: &Rc<RefCell<RealmTable>>,
    runtime: &Runtime,
    promise_hooks: &Rc<RefCell<PromiseHooksState>>,
    promise_hooks_active: &Rc<Cell<bool>>,
    wasm: &Rc<RefCell<crate::wasm::WasmState>>,
    napi: &Rc<RefCell<crate::napi::NativeAddonState>>,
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
        "coreLoadExtScript",
        load_ext_script_function(ctx, registered.modules())?,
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
                crate::rewrite_link_error_value(&modules, &error);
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
        )?,
    )?;
    crate::host::install_callback_helpers(ctx, &helpers, Rc::clone(callbacks))?;
    helpers.set(
        "realmCreate",
        realm_create_function(ctx, Rc::clone(realms), runtime.clone(), Rc::clone(wasm))?,
    )?;
    helpers.set(
        "realmDestroy",
        realm_destroy_function(ctx, Rc::clone(realms))?,
    )?;
    helpers.set("realmRun", realm_run_function(ctx, Rc::clone(realms))?)?;
    helpers.set(
        "realmCompileFunction",
        realm_compile_function(ctx, realms.clone())?,
    )?;
    crate::structured_clone::install_helpers(ctx, &helpers)?;
    crate::wasm::install(ctx, wasm)?;
    ctx.eval::<(), _>(core_facade_source())?;
    Ok(())
}

fn load_native_addon_function<'js>(
    ctx: &Ctx<'js>,
    state: Rc<RefCell<crate::napi::NativeAddonState>>,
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
            // SAFETY: the byte slice is copied before any JavaScript can run.
            let bytes = unsafe { bytes.as_bytes() }.unwrap_or(&[]).to_vec();
            let mut state = state.borrow_mut();
            state.load(&call_ctx, &filename, &bytes)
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
            eval_context_source(&call_ctx, &source_text, &specifier)
        },
    )
}

fn bytecode_cache_path(specifier: &str, source: &str) -> Option<PathBuf> {
    if std::env::var_os("THINPACK_NO_BC_CACHE").is_some() || !specifier.starts_with("file://") {
        return None;
    }
    let directory = std::env::var_os("THINPACK_BC_CACHE_DIR")?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    1_u32.hash(&mut hasher);
    specifier.hash(&mut hasher);
    source.hash(&mut hasher);
    Some(PathBuf::from(directory).join(format!("{:016x}.qbc", hasher.finish())))
}

fn read_cached_bytecode(ctx: &Ctx<'_>, path: &PathBuf) -> Option<qjs::JSValue> {
    let bytes = std::fs::read(path).ok()?;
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
    if tag != qjs::JS_TAG_OBJECT {
        // SAFETY: the value is owned and not an exception; release it before falling
        // back to compiling the source.
        unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
        return None;
    }
    Some(value)
}

fn write_cached_bytecode(ctx_ptr: *mut qjs::JSContext, path: &PathBuf, compiled: qjs::JSValue) {
    let Ok(flags) = c_int::try_from(qjs::JS_WRITE_OBJ_BYTECODE) else {
        return;
    };
    let mut size = 0_u64;
    // SAFETY: `ctx_ptr` is the live context and `compiled` is a valid compiled function;
    // `JS_WriteObject` returns a `js_malloc`-owned buffer that is copied and freed below.
    let data = unsafe { qjs::JS_WriteObject(ctx_ptr, &raw mut size, compiled, flags) };
    if data.is_null() {
        return;
    }
    let Ok(size) = usize::try_from(size) else {
        // SAFETY: `data` was allocated by `JS_WriteObject` and is freed exactly once here.
        unsafe { qjs::js_free(ctx_ptr, data.cast()) };
        return;
    };
    // SAFETY: `data` points to `size` initialized bytes written by `JS_WriteObject`.
    let bytes = unsafe { std::slice::from_raw_parts(data, size) };
    let _ = std::fs::write(path, bytes);
    // SAFETY: `data` was allocated by `JS_WriteObject` and is freed exactly once here.
    unsafe { qjs::js_free(ctx_ptr, data.cast()) };
}

pub(crate) fn compile_script(
    ctx: &Ctx<'_>,
    filename: &CString,
    specifier: &str,
    source: &str,
) -> rquickjs::Result<qjs::JSValue> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let flags = c_int::try_from(qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY)
        .expect("QuickJS eval flags fit in c_int");
    let source_len = source
        .len()
        .try_into()
        .expect("source length fits QuickJS size_t");
    let cache_path = bytecode_cache_path(specifier, source);
    if let Some(cached) = cache_path
        .as_ref()
        .and_then(|path| read_cached_bytecode(ctx, path))
    {
        return Ok(cached);
    }
    let bytes = crate::nul_terminated_source(source);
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
    if let Some(path) = &cache_path {
        write_cached_bytecode(ctx_ptr, path, compiled);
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

fn eval_context_source<'js>(
    ctx: &Ctx<'js>,
    source: &str,
    specifier: &str,
) -> rquickjs::Result<Value<'js>> {
    let filename = CString::new(specifier)
        .map_err(|_| Exception::throw_type(ctx, "Invalid script specifier"))?;
    let compiled = match compile_script(ctx, &filename, specifier, source) {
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
            object.set("external", stats.binary_object_size)?;
            Ok(object.into_value())
        },
    )
}

fn load_ext_script_function<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
) -> rquickjs::Result<Function<'js>> {
    let modules = Rc::clone(modules);
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, specifier: Value<'js>| -> rquickjs::Result<Value<'js>> {
            let Some(specifier_value) = specifier.as_string() else {
                return Err(Exception::throw_type(
                    &call_ctx,
                    "loadExtScript expects a string specifier",
                ));
            };
            let specifier = specifier_value.to_string()?;
            let source = modules.borrow().source(&specifier);
            let Some(source) = source else {
                let message = format!(
                    "__thinpack.core.loadExtScript: no extension source registered for \
                     `{specifier}` in the rquickjs backend"
                );
                return Err(Exception::throw_message(&call_ctx, &message));
            };
            let mut options = EvalOptions::default();
            options.global = true;
            options.strict = false;
            options.filename = Some(specifier);
            call_ctx.eval_with_options::<Value<'js>, _>(source, options)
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

pub(crate) fn notify_unhandled_rejection<'js>(
    ctx: &Ctx<'js>,
    promise: Value<'js>,
    reason: Value<'js>,
) -> bool {
    let Ok(helpers) = ctx.globals().get::<_, Object<'js>>("__engineCore") else {
        return false;
    };
    let Ok(notify) = helpers.get::<_, Function<'js>>("notifyUnhandledRejection") else {
        return false;
    };
    match notify.call::<_, bool>((promise, reason)) {
        Ok(handled) => handled,
        Err(error) => {
            if matches!(error, rquickjs::Error::Exception) {
                let _ = ctx.catch();
            }
            false
        }
    }
}

pub(crate) fn notify_handled_rejection<'js>(ctx: &Ctx<'js>, promise: Value<'js>) {
    let Ok(helpers) = ctx.globals().get::<_, Object<'js>>("__engineCore") else {
        return;
    };
    let Ok(notify) = helpers.get::<_, Function<'js>>("notifyHandledRejection") else {
        return;
    };
    if let Err(error) = notify.call::<_, ()>((promise,))
        && matches!(error, rquickjs::Error::Exception)
    {
        let _ = ctx.catch();
    }
}

fn get_own_non_index_properties_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              value: Value<'js>,
              filter_flags: u32|
              -> rquickjs::Result<Value<'js>> {
            let Some(object) = value.as_object() else {
                return Err(Exception::throw_type(&call_ctx, "object expected"));
            };
            let mut filter = Filter::new().string();
            if filter_flags & 2 != 0 {
                filter = filter.enum_only();
            }
            let keys = Array::new(call_ctx.clone())?;
            let mut index = 0_usize;
            for key in object.own_keys::<rquickjs::String<'js>>(filter) {
                let key = key?;
                let cstring = key.clone().to_cstring()?;
                if is_array_index(cstring.as_bytes()) {
                    continue;
                }
                if std::str::from_utf8(cstring.as_bytes()).is_ok() {
                    keys.set(index, key)?;
                } else {
                    keys.set(index, crate::wtf8_to_string(cstring.as_bytes()))?;
                }
                index += 1;
            }
            Ok(keys.into_value())
        },
    )
}

fn is_array_index(key: &[u8]) -> bool {
    if key.is_empty() || !key.iter().all(u8::is_ascii_digit) {
        return false;
    }
    if key.len() > 1 && key[0] == b'0' {
        return false;
    }
    let mut value = 0_u32;
    for &digit in key {
        let Some(next) = value
            .checked_mul(10)
            .and_then(|current| current.checked_add(u32::from(digit - b'0')))
        else {
            return false;
        };
        value = next;
    }
    value != u32::MAX
}

fn set_promise_hooks_function<'js>(
    ctx: &Ctx<'js>,
    state: Rc<RefCell<PromiseHooksState>>,
    active: Rc<Cell<bool>>,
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
    wasm: Rc<RefCell<crate::wasm::WasmState>>,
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
            crate::wasm::install(&realm_ctx, &wasm)?;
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

fn realm_run_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              id: i32,
              source: String,
              filename: String,
              line_offset: i32,
              column_offset: i32|
              -> rquickjs::Result<Value<'js>> {
            let target = target_realm_context(&call_ctx, &realms, id)?;
            let line_offset = usize::try_from(line_offset.max(0)).unwrap_or(0);
            let column_offset = usize::try_from(column_offset.max(0)).unwrap_or(0);
            let source = if line_offset == 0 && column_offset == 0 {
                source
            } else {
                let mut adjusted =
                    String::with_capacity(source.len() + line_offset + column_offset);
                adjusted.extend(std::iter::repeat_n('\n', line_offset));
                adjusted.extend(std::iter::repeat_n(' ', column_offset));
                adjusted.push_str(&source);
                adjusted
            };
            let mut options = EvalOptions::default();
            options.global = true;
            options.strict = false;
            options.filename = Some(filename);
            match target.eval_with_options::<Value<'js>, _>(source, options) {
                Ok(value) => make_eval_result(&call_ctx, false, value),
                Err(rquickjs::Error::Exception) => {
                    let thrown = target.catch();
                    make_eval_result(&call_ctx, true, thrown)
                }
                Err(error) => Err(error),
            }
        },
    )
}

fn realm_compile_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              id: i32,
              source: String,
              params: Array<'js>,
              extensions: Array<'js>,
              filename: String,
              offsets: Array<'js>|
              -> rquickjs::Result<Value<'js>> {
            let target = target_realm_context(&call_ctx, &realms, id)?;
            let line_offset = offsets.get::<i32>(0).unwrap_or(0).max(0);
            let column_offset = offsets.get::<i32>(1).unwrap_or(0).max(0);
            let mut parameter_names = Vec::with_capacity(params.len());
            for parameter in params.iter::<rquickjs::String<'js>>() {
                parameter_names.push(crate::js_string_to_rust(&parameter?)?);
            }
            let extension_values = extensions
                .iter::<Value<'js>>()
                .collect::<rquickjs::Result<Vec<_>>>()?;
            let extension_count = extension_values.len();
            let mut function_source = String::new();
            if extension_count == 0 {
                function_source.push_str("(function(");
                function_source.push_str(&parameter_names.join(","));
                function_source.push_str("){");
            } else {
                function_source.push_str("(function(__thinpack_exts){return function(");
                function_source.push_str(&parameter_names.join(","));
                function_source.push_str("){");
                for index in 0..extension_count {
                    let _ = write!(function_source, "with(__thinpack_exts[{index}]){{");
                }
            }
            let line_offset = usize::try_from(line_offset.max(0)).unwrap_or(0);
            let column_offset = usize::try_from(column_offset.max(0)).unwrap_or(0);
            function_source.extend(std::iter::repeat_n('\n', line_offset));
            function_source.extend(std::iter::repeat_n(' ', column_offset));
            function_source.push_str(&source);
            function_source.extend(std::iter::repeat_n('}', extension_count));
            if extension_count == 0 {
                function_source.push_str("})");
            } else {
                function_source.push_str("}})");
            }
            let mut options = EvalOptions::default();
            options.global = true;
            options.strict = false;
            options.filename = Some(filename);
            let factory = match target.eval_with_options::<Value<'js>, _>(function_source, options)
            {
                Ok(value) => value,
                Err(rquickjs::Error::Exception) => {
                    let thrown = target.catch();
                    return make_eval_result(&call_ctx, true, thrown);
                }
                Err(error) => return Err(error),
            };
            if extension_count == 0 {
                return make_eval_result(&call_ctx, false, factory);
            }
            let Some(factory) = factory.into_function() else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "failed to compile function factory",
                ));
            };
            let extension_array = Array::new(target.clone())?;
            for (index, extension) in extension_values.into_iter().enumerate() {
                extension_array.set(index, extension)?;
            }
            match factory.call::<_, Value<'js>>((extension_array,)) {
                Ok(function) => make_eval_result(&call_ctx, false, function),
                Err(rquickjs::Error::Exception) => {
                    let thrown = target.catch();
                    make_eval_result(&call_ctx, true, thrown)
                }
                Err(error) => Err(error),
            }
        },
    )
}
