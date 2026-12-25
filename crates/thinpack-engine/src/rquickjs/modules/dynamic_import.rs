use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::NonNull;
use std::rc::Rc;

use rquickjs::function::This;
use rquickjs::{Ctx, Exception, Function, Persistent, Promise, Value, qjs};

use super::import_meta::{resolve_specifier, script_referrer_url};
use super::require_esm::track_module_promise;
use super::{
    CompileImportRoute, JsModuleHost, ModuleStore, RegisteredModules, declare_module_source,
    eval_module_ptr, module_error_to_js, rewrite_link_error_value,
};
use crate::error::JsError;
use crate::loader::ModuleSource;
use crate::module::ModuleStatus;

fn import_attributes_from_raw(ctx: &Ctx<'_>, attributes: qjs::JSValue) -> Vec<(String, String)> {
    // SAFETY: `attributes` is a borrowed JS value; duplicating gives `Value`
    // ownership without stealing QuickJS's reference.
    let owned = unsafe { qjs::JS_DupValue(ctx.as_raw().as_ptr(), attributes) };
    // SAFETY: `owned` is a fresh reference to a value belonging to `ctx`.
    let value = unsafe { Value::from_raw(ctx.clone(), owned) };
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for key in object.keys::<String>().flatten() {
        if let Ok(attribute) = object.get::<_, String>(key.as_str()) {
            pairs.push((key, attribute));
        }
    }
    pairs
}

fn resolve_dynamic_source(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    basename: &str,
    filename: &str,
    attributes: &[(String, String)],
) -> Result<(String, Rc<ModuleSource>, bool), EnsureJsError> {
    if let Some(provisional) = resolve_specifier(basename, filename) {
        let source = registered
            .modules
            .borrow()
            .sources
            .get(&provisional)
            .cloned();
        if let Some(source) = source {
            return Ok((provisional, source, false));
        }
    }
    let Some(loader) = registered.host_loader() else {
        return Err(JsError::new(
            "ReferenceError",
            format!("module `{filename}` is not registered"),
        )
        .into());
    };
    let _guard = registered.host_guard()?;
    let host = JsModuleHost::new(ctx);
    let resolved = loader.resolve_with_attributes(filename, basename, attributes, &host)?;
    let canonical = resolved.specifier;
    let existed = registered.modules.borrow().sources.contains_key(&canonical);
    if let Some(preloaded) = resolved.source {
        registered
            .modules
            .borrow_mut()
            .store_source_once(&canonical, preloaded);
    }
    let stored = registered.modules.borrow().sources.get(&canonical).cloned();
    let source = if let Some(stored) = stored {
        stored
    } else {
        let source = Rc::new(loader.load(&canonical, &host)?);
        registered
            .modules
            .borrow_mut()
            .store_loaded_source(&canonical, Rc::clone(&source));
        source
    };
    Ok((canonical, source, !existed))
}

fn ensure_dynamic_declared(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    basename: &str,
    filename: &str,
    attributes: &[(String, String)],
) -> Result<(String, NonNull<qjs::JSModuleDef>), EnsureJsError> {
    if let Some(provisional) = resolve_specifier(basename, filename)
        && let Some(ptr) = registered
            .modules
            .borrow()
            .declared
            .get(&provisional)
            .copied()
    {
        return Ok((provisional, ptr));
    }
    let (canonical, source, inserted_source) =
        resolve_dynamic_source(ctx, registered, basename, filename, attributes)?;
    if let Some(ptr) = registered
        .modules
        .borrow()
        .declared
        .get(&canonical)
        .copied()
    {
        return Ok((canonical, ptr));
    }
    match declare_module_source(ctx, &canonical, &source, registered) {
        Ok(ptr) => {
            let mut store = registered.modules.borrow_mut();
            store.declared.insert(canonical.clone(), ptr);
            store
                .statuses
                .entry(canonical.clone())
                .or_insert(ModuleStatus::Pending);
            Ok((canonical, ptr))
        }
        Err(error) => {
            if inserted_source {
                registered.modules.borrow_mut().forget_source(&canonical);
            }
            Err(EnsureJsError::Js(error))
        }
    }
}

/// Resolves an already-evaluated module for a dynamic `import()` call.
///
/// `QuickJS` 0.18 keeps `async_evaluation` set on modules that synchronously
/// finished after a top-level-await dependency. A later dynamic import of such
/// a module creates a fresh promise that is never settled. The hook evaluates
/// imports through the Rust module store and returns namespaces directly for
/// finished modules, bypassing the broken `QuickJS` path.
fn evaluated_module_for_dynamic_import(
    registered: &RegisteredModules,
    canonical: &str,
) -> Option<NonNull<qjs::JSModuleDef>> {
    let modules = registered.modules.borrow();
    if !matches!(modules.status(canonical), ModuleStatus::Evaluated) {
        return None;
    }
    modules.declared.get(canonical).copied()
}

/// Settles a dynamic import token with an owned exception value.
unsafe fn finish_dynamic_import_error(
    ctx_ptr: *mut qjs::JSContext,
    token: qjs::JSValue,
    exception: qjs::JSValue,
) {
    // SAFETY: `ctx_ptr` is the live context passed to the dynamic import hook;
    // `token` and `exception` are owned values consumed by QuickJS.
    unsafe {
        qjs::JS_FinishDynamicImport(ctx_ptr, token, qjs::JS_EXCEPTION, exception);
    }
}

/// Settles a dynamic import token with a resolved namespace promise.
unsafe fn finish_dynamic_import_namespace(
    ctx: &Ctx<'_>,
    modules: &Rc<RefCell<ModuleStore>>,
    ctx_ptr: *mut qjs::JSContext,
    token: qjs::JSValue,
    ptr: NonNull<qjs::JSModuleDef>,
) {
    let mut resolving = [qjs::JS_UNDEFINED, qjs::JS_UNDEFINED];
    // SAFETY: `ctx_ptr` is a live context and `resolving` has two slots for the
    // resolve and reject functions created by `JS_NewPromiseCapability`.
    let promise = unsafe { qjs::JS_NewPromiseCapability(ctx_ptr, resolving.as_mut_ptr()) };
    // SAFETY: `promise` is a raw JSValue that may be the exception sentinel.
    if unsafe { qjs::JS_IsException(promise) } {
        // SAFETY: a pending exception was stored in `ctx_ptr`.
        let exception = unsafe { qjs::JS_GetException(ctx_ptr) };
        // SAFETY: consumes `token` and returns the exception to the caller.
        unsafe { finish_dynamic_import_error(ctx_ptr, token, exception) };
        return;
    }
    // SAFETY: `ptr` is a live module definition in `ctx_ptr`.
    let namespace = unsafe { qjs::JS_GetModuleNamespace(ctx_ptr, ptr.as_ptr()) };
    // SAFETY: `namespace` may be the exception sentinel (e.g. link failure).
    if unsafe { qjs::JS_IsException(namespace) } {
        // SAFETY: a pending exception was stored in `ctx_ptr`.
        let raw_exception = unsafe { qjs::JS_GetException(ctx_ptr) };
        // SAFETY: `raw_exception` is an owned exception value belonging to `ctx`.
        let exception = unsafe { Value::from_raw(ctx.clone(), raw_exception) };
        rewrite_link_error_value(modules, &exception);
        // SAFETY: duplicate so `finish_dynamic_import_error` owns its reference.
        let error = unsafe { qjs::JS_DupValue(ctx_ptr, exception.as_raw()) };
        drop(exception);
        // SAFETY: free the owned promise and resolver functions before returning.
        unsafe {
            qjs::JS_FreeValue(ctx_ptr, promise);
            qjs::JS_FreeValue(ctx_ptr, resolving[0]);
            qjs::JS_FreeValue(ctx_ptr, resolving[1]);
        }
        // SAFETY: consumes `token` and returns the exception to the caller.
        unsafe { finish_dynamic_import_error(ctx_ptr, token, error) };
        return;
    }
    let mut argument = namespace;
    // SAFETY: `resolving[0]` is the resolve function of the promise, `argument`
    // is an owned namespace value, and `JS_Call` borrows all arguments.
    let result = unsafe {
        qjs::JS_Call(
            ctx_ptr,
            resolving[0],
            qjs::JS_UNDEFINED,
            1,
            &raw mut argument,
        )
    };
    // SAFETY: `result` may be the exception sentinel.
    if unsafe { qjs::JS_IsException(result) } {
        // SAFETY: a pending exception was stored in `ctx_ptr`.
        let exception = unsafe { qjs::JS_GetException(ctx_ptr) };
        // SAFETY: release the namespace, resolver functions, and promise.
        unsafe {
            qjs::JS_FreeValue(ctx_ptr, namespace);
            qjs::JS_FreeValue(ctx_ptr, resolving[0]);
            qjs::JS_FreeValue(ctx_ptr, resolving[1]);
            qjs::JS_FreeValue(ctx_ptr, promise);
        }
        // SAFETY: consumes `token` and returns the exception to the caller.
        unsafe { finish_dynamic_import_error(ctx_ptr, token, exception) };
        return;
    }
    // SAFETY: `result`, `namespace`, and the resolver functions are owned.
    unsafe {
        qjs::JS_FreeValue(ctx_ptr, result);
        qjs::JS_FreeValue(ctx_ptr, namespace);
        qjs::JS_FreeValue(ctx_ptr, resolving[0]);
        qjs::JS_FreeValue(ctx_ptr, resolving[1]);
    }
    // SAFETY: `promise` is an owned resolved promise; `token` and `promise` are
    // consumed by QuickJS.
    unsafe {
        qjs::JS_FinishDynamicImport(ctx_ptr, token, promise, qjs::JS_UNDEFINED);
    }
}

fn reject_dynamic_import_module_error(
    ctx: &Ctx<'_>,
    ctx_ptr: *mut qjs::JSContext,
    token: qjs::JSValue,
    error: &JsError,
) {
    let exception = module_error_to_js(ctx, error).map_or_else(
        |_| {
            // SAFETY: reading the pending exception clears it from `ctx` and
            // transfers the owned reference to the caller.
            unsafe { qjs::JS_GetException(ctx_ptr) }
        },
        |value| {
            // SAFETY: `value` is an owned value in `ctx`; duplicate it so the
            // raw value passed to QuickJS survives `value`'s drop.
            unsafe { qjs::JS_DupValue(ctx_ptr, value.as_raw()) }
        },
    );
    // SAFETY: `token` and `exception` are owned and consumed by QuickJS.
    unsafe { finish_dynamic_import_error(ctx_ptr, token, exception) };
}

fn reject_dynamic_import_js_error(
    ctx_ptr: *mut qjs::JSContext,
    token: qjs::JSValue,
    error: &rquickjs::Error,
) {
    if matches!(error, rquickjs::Error::Exception) {
        // SAFETY: a pending exception was stored in `ctx_ptr` by the failed
        // module compile, load, or promise operation.
        let exception = unsafe { qjs::JS_GetException(ctx_ptr) };
        // SAFETY: consumes `token` and the owned exception.
        unsafe { finish_dynamic_import_error(ctx_ptr, token, exception) };
    } else {
        let error = JsError::generic(format!("module operation failed: {error:?}"));
        // SAFETY: `ctx_ptr` is live for the duration of the dynamic import hook.
        let Some(ctx_nonnull) = NonNull::new(ctx_ptr) else {
            return;
        };
        // SAFETY: `ctx_nonnull` is a live QuickJS context pointer.
        let ctx = unsafe { Ctx::from_raw(ctx_nonnull) };
        reject_dynamic_import_module_error(&ctx, ctx_ptr, token, &error);
    }
}

fn import_attributes_value<'js>(
    ctx: &Ctx<'js>,
    attributes: qjs::JSValue,
) -> rquickjs::Result<Value<'js>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `attributes` is borrowed for this callback; duplicating it gives
    // an owned value tied to `ctx`.
    let owned = unsafe { qjs::JS_DupValue(ctx_ptr, attributes) };
    // SAFETY: `owned` is a fresh reference to a value in `ctx`.
    let value = unsafe { Value::from_raw(ctx.clone(), owned) };
    if !value.is_undefined() && !value.is_null() {
        return Ok(value);
    }
    // SAFETY: `ctx_ptr` is live and `JS_NewObjectProto` returns an owned
    // null-prototype object or an exception.
    let raw = unsafe { qjs::JS_NewObjectProto(ctx_ptr, qjs::JS_NULL) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of `raw`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `raw` is an owned object returned by QuickJS.
    Ok(unsafe { Value::from_raw(ctx.clone(), raw) })
}

fn reject_dynamic_import_missing_callback(
    ctx: &Ctx<'_>,
    ctx_ptr: *mut qjs::JSContext,
    token: qjs::JSValue,
) {
    let _ = Exception::throw_type(ctx, "A dynamic import callback was not specified.");
    let exception = ctx.catch();
    if let Some(object) = exception.as_object() {
        let _ = object.set("code", "ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING");
    }
    // SAFETY: `exception` is an owned value in `ctx`; duplicate it so the raw
    // reference passed to QuickJS survives `exception`'s drop.
    let error = unsafe { qjs::JS_DupValue(ctx_ptr, exception.as_raw()) };
    // SAFETY: `token` and `error` are owned and consumed by QuickJS.
    unsafe { finish_dynamic_import_error(ctx_ptr, token, error) };
}

fn handle_compiled_function_import<'js>(
    ctx: &Ctx<'js>,
    ctx_ptr: *mut qjs::JSContext,
    callback: Persistent<Function<'static>>,
    referrer: Persistent<Function<'static>>,
    specifier: &str,
    token: qjs::JSValue,
    attributes: qjs::JSValue,
) {
    let callback = match callback.restore(ctx) {
        Ok(callback) => callback,
        Err(error) => {
            reject_dynamic_import_js_error(ctx_ptr, token, &error);
            return;
        }
    };
    let referrer = match referrer.restore(ctx) {
        Ok(referrer) => referrer,
        Err(error) => {
            reject_dynamic_import_js_error(ctx_ptr, token, &error);
            return;
        }
    };
    let attributes = match import_attributes_value(ctx, attributes) {
        Ok(attributes) => attributes,
        Err(error) => {
            reject_dynamic_import_js_error(ctx_ptr, token, &error);
            return;
        }
    };
    match callback.call::<_, Value<'js>>((specifier, referrer, attributes)) {
        Ok(value) if value.is_promise() => {
            // SAFETY: `value` is an owned promise in `ctx`; duplicate it so the
            // raw reference passed to QuickJS survives `value`'s drop.
            let promise = unsafe { qjs::JS_DupValue(ctx_ptr, value.as_raw()) };
            // SAFETY: `token` and `promise` are owned and consumed by QuickJS.
            unsafe {
                qjs::JS_FinishDynamicImport(ctx_ptr, token, promise, qjs::JS_UNDEFINED);
            }
        }
        Ok(_) => {
            let _ = Exception::throw_type(
                ctx,
                "importModuleDynamically callback did not return a Promise",
            );
            // SAFETY: `throw_type` stored the TypeError as the pending exception.
            let exception = unsafe { qjs::JS_GetException(ctx_ptr) };
            // SAFETY: `token` and `exception` are owned and consumed by QuickJS.
            unsafe { finish_dynamic_import_error(ctx_ptr, token, exception) };
        }
        Err(rquickjs::Error::Exception) => {
            // SAFETY: reading the pending exception clears it from `ctx` and
            // transfers the owned reference to the caller.
            let exception = unsafe { qjs::JS_GetException(ctx_ptr) };
            // SAFETY: `token` and `exception` are owned and consumed by QuickJS.
            unsafe { finish_dynamic_import_error(ctx_ptr, token, exception) };
        }
        Err(error) => reject_dynamic_import_js_error(ctx_ptr, token, &error),
    }
}

fn handle_dynamic_import<'js>(
    ctx: &Ctx<'js>,
    ctx_ptr: *mut qjs::JSContext,
    registered: &RegisteredModules,
    basename: &str,
    filename: &str,
    token: qjs::JSValue,
    attributes: qjs::JSValue,
) {
    let attribute_pairs = import_attributes_from_raw(ctx, attributes);
    let (canonical, ptr) =
        match ensure_dynamic_declared(ctx, registered, basename, filename, &attribute_pairs) {
            Ok(found) => found,
            Err(EnsureJsError::Module(error)) => {
                reject_dynamic_import_module_error(ctx, ctx_ptr, token, &error);
                return;
            }
            Err(EnsureJsError::Js(error)) => {
                reject_dynamic_import_js_error(ctx_ptr, token, &error);
                return;
            }
        };
    let (in_progress, ready) = {
        let modules = registered.modules.borrow();
        (
            modules.is_in_active_graph(&canonical) || modules.is_in_pending_graph(&canonical),
            modules.is_ready_for_namespace(&canonical),
        )
    };
    if in_progress && ready {
        // SAFETY: `ctx_ptr`, `token`, and `ptr` belong to this dynamic import.
        unsafe { finish_dynamic_import_namespace(ctx, &registered.modules, ctx_ptr, token, ptr) };
        return;
    }
    if let Some(evaluated_ptr) = evaluated_module_for_dynamic_import(registered, &canonical) {
        // SAFETY: `ctx_ptr`, `token`, and `evaluated_ptr` belong to this
        // dynamic import callback.
        unsafe {
            finish_dynamic_import_namespace(
                ctx,
                &registered.modules,
                ctx_ptr,
                token,
                evaluated_ptr,
            );
        };
        return;
    }
    let evaluated = eval_module_ptr(ctx, &registered.modules, &canonical, ptr);
    match evaluated {
        Ok((value, graph)) => {
            let Ok(evaluation_promise) = Promise::from_value(value) else {
                let error = JsError::generic("module evaluation did not return a promise");
                reject_dynamic_import_module_error(ctx, ctx_ptr, token, &error);
                return;
            };
            if let Err(error) = track_module_promise(
                ctx,
                &registered.modules,
                &canonical,
                graph,
                &evaluation_promise,
            ) {
                let error = JsError::generic(format!("module tracking failed: {error:?}"));
                reject_dynamic_import_module_error(ctx, ctx_ptr, token, &error);
                return;
            }
            let module_ptr = ptr.as_ptr() as usize;
            let modules_for_ns = Rc::clone(&registered.modules);
            let on_fulfilled = Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
                    let module_ptr = module_ptr as *mut qjs::JSModuleDef;
                    // SAFETY: `module_ptr` is the live module definition in
                    // `ctx`; `JS_GetModuleNamespace` returns an owned value.
                    let raw =
                        unsafe { qjs::JS_GetModuleNamespace(ctx.as_raw().as_ptr(), module_ptr) };
                    // SAFETY: `raw` may be the exception sentinel.
                    if unsafe { qjs::JS_IsException(raw) } {
                        let exception = ctx.catch();
                        rewrite_link_error_value(&modules_for_ns, &exception);
                        return Err(ctx.throw(exception));
                    }
                    // SAFETY: `raw` is an owned namespace value belonging to `ctx`.
                    Ok(unsafe { Value::from_raw(ctx, raw) })
                },
            );
            let Ok(on_fulfilled) = on_fulfilled else {
                let error = JsError::generic("cannot create module namespace handler");
                reject_dynamic_import_module_error(ctx, ctx_ptr, token, &error);
                return;
            };
            let Ok(then) = evaluation_promise.then() else {
                let error = JsError::generic("cannot access module promise then method");
                reject_dynamic_import_module_error(ctx, ctx_ptr, token, &error);
                return;
            };
            let transformed: Result<Promise<'js>, _> =
                then.call((This(evaluation_promise.clone()), on_fulfilled));
            let Ok(transformed) = transformed else {
                let error = rquickjs::Error::Exception;
                reject_dynamic_import_js_error(ctx_ptr, token, &error);
                return;
            };
            // SAFETY: duplicating the transformed promise keeps an owned
            // reference for `JS_FinishDynamicImport` while the local wrapper
            // is dropped.
            let raw_promise = unsafe { qjs::JS_DupValue(ctx_ptr, transformed.as_value().as_raw()) };
            // SAFETY: `raw_promise` is an owned promise value consumed by
            // QuickJS along with `token`.
            unsafe {
                qjs::JS_FinishDynamicImport(ctx_ptr, token, raw_promise, qjs::JS_UNDEFINED);
            }
        }
        Err(error) => {
            reject_dynamic_import_js_error(ctx_ptr, token, &error);
        }
    }
}

/// Dynamic `import()` hook installed on the `QuickJS` runtime.
///
/// # Safety
///
/// Called only by `QuickJS` with a live context, valid C strings, an owned token,
/// a borrowed attributes value, and the `RegisteredModules` pointer installed by
/// the engine.
pub(crate) unsafe extern "C" fn dynamic_import_hook(
    ctx_ptr: *mut qjs::JSContext,
    basename: *const c_char,
    filename: *const c_char,
    token: qjs::JSValue,
    attributes: qjs::JSValue,
    opaque: *mut c_void,
) {
    let cstr = |ptr: *const c_char| -> Option<&str> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: QuickJS passes NUL-terminated module names that live for the
        // duration of the callback.
        let text = unsafe { CStr::from_ptr(ptr) };
        text.to_str().ok()
    };
    // SAFETY: `opaque` points to the `RegisteredModules` box owned by the
    // runtime for its entire lifetime.
    let Some(registered) = (unsafe { (opaque as *const RegisteredModules).as_ref() }) else {
        // SAFETY: reject the token so QuickJS never leaks its promise.
        let exception =
            unsafe { qjs::JS_ThrowInternalError(ctx_ptr, c"module registry missing".as_ptr()) };
        // SAFETY: `JS_ThrowInternalError` returned an owned exception value.
        unsafe { finish_dynamic_import_error(ctx_ptr, token, exception) };
        return;
    };
    let Some(basename) = cstr(basename) else {
        // SAFETY: reject the token so QuickJS never leaks its promise.
        let exception =
            unsafe { qjs::JS_ThrowInternalError(ctx_ptr, c"invalid module base name".as_ptr()) };
        // SAFETY: `JS_ThrowInternalError` returned an owned exception value.
        unsafe { finish_dynamic_import_error(ctx_ptr, token, exception) };
        return;
    };
    let Some(filename) = cstr(filename) else {
        // SAFETY: reject the token so QuickJS never leaks its promise.
        let exception =
            unsafe { qjs::JS_ThrowInternalError(ctx_ptr, c"invalid module specifier".as_ptr()) };
        // SAFETY: `JS_ThrowInternalError` returned an owned exception value.
        unsafe { finish_dynamic_import_error(ctx_ptr, token, exception) };
        return;
    };
    // SAFETY: `ctx_ptr` is the live context passed by QuickJS for this callback.
    let Some(ctx_nonnull) = NonNull::new(ctx_ptr) else {
        return;
    };
    // SAFETY: `ctx_nonnull` is a live QuickJS context; `Ctx::from_raw` duplicates
    // its internal context reference for the callback's lifetime.
    let ctx = unsafe { Ctx::from_raw(ctx_nonnull) };
    match registered.compile_import_callback(basename) {
        Some(CompileImportRoute::Callback { callback, referrer }) => {
            handle_compiled_function_import(
                &ctx,
                ctx_nonnull.as_ptr(),
                callback,
                referrer,
                filename,
                token,
                attributes,
            );
            return;
        }
        Some(CompileImportRoute::Missing) => {
            reject_dynamic_import_missing_callback(&ctx, ctx_nonnull.as_ptr(), token);
            return;
        }
        Some(CompileImportRoute::DefaultLoader) | None => {}
    }
    let basename = script_referrer_url(basename);
    handle_dynamic_import(
        &ctx,
        ctx_nonnull.as_ptr(),
        registered,
        &basename,
        filename,
        token,
        attributes,
    );
}

pub(super) enum EnsureJsError {
    Module(JsError),
    Js(rquickjs::Error),
}

impl From<JsError> for EnsureJsError {
    fn from(error: JsError) -> Self {
        Self::Module(error)
    }
}

impl From<rquickjs::Error> for EnsureJsError {
    fn from(error: rquickjs::Error) -> Self {
        Self::Js(error)
    }
}
