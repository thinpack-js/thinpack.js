use std::cell::RefCell;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::ptr::NonNull;
use std::rc::Rc;

use rquickjs::promise::PromiseState;
use rquickjs::{Ctx, Exception, Function, Promise, Value, qjs};
use rustc_hash::FxHashSet;

use super::super::convert::engine_helpers;
use super::super::error::{
    RQuickJsError, exception_details, map_engine_error, owns_string_property,
};
use super::dynamic_import::EnsureJsError;
use super::{
    ModuleStore, RegisteredModules, declare_module_source, ensure_entry_declared, eval_module_ptr,
    rewrite_link_error_value, throw_module_error,
};
use crate::js_string_literal;
use crate::loader::{ModuleLoader, ModuleSource};
use crate::module::ModuleStatus;

struct SyncRequireGuard(Option<Rc<dyn ModuleLoader>>);

impl Drop for SyncRequireGuard {
    fn drop(&mut self) {
        if let Some(loader) = &self.0 {
            loader.end_sync_require();
        }
    }
}

pub(super) fn require_esm_in_ctx<'js>(
    ctx: &Ctx<'js>,
    registered: &RegisteredModules,
    specifier: &str,
) -> rquickjs::Result<Value<'js>> {
    let loader = registered.host_loader();
    let _sync_guard = loader.as_ref().map(|loader| {
        loader.begin_sync_require();
        SyncRequireGuard(Some(Rc::clone(loader)))
    });
    let (canonical, ptr) = match ensure_entry_declared(ctx, registered, specifier) {
        Ok(resolved) => resolved,
        Err(EnsureJsError::Module(error)) => return Err(throw_module_error(ctx, &error)),
        Err(EnsureJsError::Js(error)) => return Err(error),
    };
    let (active, ready) = {
        let modules = registered.modules.borrow();
        (
            modules.is_in_active_graph(&canonical),
            modules.is_ready_for_namespace(&canonical),
        )
    };
    if active && ready {
        let namespace = module_namespace(ctx, &registered.modules, ptr)?;
        return require_esm_exports(ctx, registered, &canonical, namespace, false);
    }
    let namespace =
        evaluate_require_esm_root(ctx, &registered.modules, &canonical, &canonical, ptr)?;
    require_esm_exports(ctx, registered, &canonical, namespace, true)
}

/// Evaluates one root graph for `require(esm)` and waits for its synchronous outcome.
fn evaluate_require_esm_root<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
    root: &str,
    error_specifier: &str,
    ptr: NonNull<qjs::JSModuleDef>,
) -> rquickjs::Result<Value<'js>> {
    let (value, graph) = eval_module_ptr(ctx, modules, root, ptr)?;
    let promise = Promise::from_value(value)
        .map_err(|_| Exception::throw_message(ctx, "module evaluation did not return a promise"))?;
    match promise.state() {
        PromiseState::Resolved => {
            modules.borrow_mut().set_graph_evaluated(&graph);
            module_namespace(ctx, modules, ptr)
        }
        PromiseState::Pending => {
            let _ = track_module_promise(ctx, modules, root, graph, &promise);
            let message = format!(
                "ERR_REQUIRE_ASYNC_MODULE\0module `{error_specifier}` has pending top-level await"
            );
            Err(Exception::throw_message(ctx, &message))
        }
        PromiseState::Rejected => {
            let reason = consume_rejected_promise(ctx, &promise);
            rewrite_link_error_value(modules, &reason);
            let exception = exception_details(&reason);
            modules
                .borrow_mut()
                .set_status(root, ModuleStatus::Rejected(exception));
            Err(ctx.throw(reason))
        }
    }
}

/// Applies Node's `populateCJSExportsFromESM` rules to a required ES module.
fn require_esm_exports<'js>(
    ctx: &Ctx<'js>,
    registered: &RegisteredModules,
    canonical: &str,
    namespace: Value<'js>,
    facade_allowed: bool,
) -> rquickjs::Result<Value<'js>> {
    let Some(object) = namespace.as_object() else {
        return Ok(namespace);
    };
    if owns_string_property(object, "module.exports") {
        return object.get::<_, Value<'js>>("module.exports");
    }
    // Node leaves modules without a default export, or with an explicit
    // `__esModule` export, as the namespace object itself.
    if !facade_allowed
        || !owns_string_property(object, "default")
        || owns_string_property(object, "__esModule")
    {
        return Ok(namespace);
    }
    require_esm_facade(ctx, registered, canonical)
}

/// Returns the live namespace of Node's `require(esm)` default-export facade.
fn require_esm_facade<'js>(
    ctx: &Ctx<'js>,
    registered: &RegisteredModules,
    canonical: &str,
) -> rquickjs::Result<Value<'js>> {
    let existing = {
        let store = registered.modules.borrow();
        store
            .require_esm_facades
            .get(canonical)
            .and_then(|facade| store.declared.get(facade).copied())
    };
    if let Some(ptr) = existing {
        return module_namespace(ctx, &registered.modules, ptr);
    }

    let target = js_string_literal(canonical);
    let source = ModuleSource::javascript(format!(
        "export * from {target};\nexport {{ default }} from {target};\nexport const __esModule = true;\n"
    ));
    let facade = {
        let mut store = registered.modules.borrow_mut();
        let facade = loop {
            let serial = store.next_require_esm_facade;
            store.next_require_esm_facade = serial.wrapping_add(1);
            let candidate = format!("thinpack-require-esm-facade:{serial}");
            if !store.sources.contains_key(&candidate) && !store.declared.contains_key(&candidate) {
                break candidate;
            }
        };
        store.store_source_once(&facade, source.clone());
        facade
    };
    let ptr = match declare_module_source(ctx, &facade, &source, registered) {
        Ok(ptr) => ptr,
        Err(error) => {
            registered.modules.borrow_mut().forget_source(&facade);
            return Err(error);
        }
    };
    registered
        .modules
        .borrow_mut()
        .declared
        .insert(facade.clone(), ptr);
    let evaluated = evaluate_require_esm_root(ctx, &registered.modules, &facade, canonical, ptr);
    match evaluated {
        Ok(namespace) => {
            registered
                .modules
                .borrow_mut()
                .require_esm_facades
                .insert(canonical.to_owned(), facade);
            Ok(namespace)
        }
        Err(error) => {
            let mut store = registered.modules.borrow_mut();
            store.declared.remove(&facade);
            store.forget_source(&facade);
            Err(error)
        }
    }
}

fn module_namespace<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
    ptr: NonNull<qjs::JSModuleDef>,
) -> rquickjs::Result<Value<'js>> {
    // SAFETY: `ptr` is a live module definition in `ctx`; `JS_GetModuleNamespace`
    // returns an owned reference to the namespace object or an exception tag.
    let value = unsafe { qjs::JS_GetModuleNamespace(ctx.as_raw().as_ptr(), ptr.as_ptr()) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
        let exception = ctx.catch();
        rewrite_link_error_value(modules, &exception);
        return Err(ctx.throw(exception));
    }
    // SAFETY: `value` is an owned non-exception namespace value in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), value) })
}

pub(super) fn json_module_source(json: &str) -> String {
    let mut js = String::with_capacity(json.len() + 48);
    js.push_str("export default JSON.parse(\"");
    for ch in json.chars() {
        match ch {
            '"' => js.push_str("\\\""),
            '\\' => js.push_str("\\\\"),
            '\n' => js.push_str("\\n"),
            '\r' => js.push_str("\\r"),
            '\t' => js.push_str("\\t"),
            '\u{08}' => js.push_str("\\b"),
            '\u{0c}' => js.push_str("\\f"),
            '\u{2028}' => js.push_str("\\u2028"),
            '\u{2029}' => js.push_str("\\u2029"),
            ch if ch.is_control() => {
                let _ = write!(js, "\\u{:04x}", u32::from(ch));
            }
            ch => js.push(ch),
        }
    }
    js.push_str("\");\n");
    js
}

fn consume_rejected_promise<'js>(ctx: &Ctx<'js>, promise: &Promise<'js>) -> Value<'js> {
    let _ = promise.result::<Value<'js>>();
    ctx.catch()
}

pub(super) fn track_module_promise<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
    specifier: &str,
    graph: Rc<FxHashSet<String>>,
    promise: &Promise<'js>,
) -> Result<(), RQuickJsError> {
    match promise.state() {
        PromiseState::Resolved => {
            modules.borrow_mut().set_graph_evaluated(&graph);
        }
        PromiseState::Rejected => {
            let reason = consume_rejected_promise(ctx, promise);
            rewrite_link_error_value(modules, &reason);
            let exception = exception_details(&reason);
            modules
                .borrow_mut()
                .set_status(specifier, ModuleStatus::Rejected(exception));
        }
        PromiseState::Pending => {
            // Promise hooks fire synchronously when QuickJS resolves the
            // module promise, before later jobs can dynamically import a
            // module from this graph.
            // SAFETY: `promise` is a live JS promise value owned by the engine;
            // its object pointer identifies it for the duration of the callback.
            let pointer = unsafe { qjs::JS_VALUE_GET_PTR(promise.as_value().as_raw()) }
                .cast::<c_void>() as usize;
            modules
                .borrow_mut()
                .insert_pending_promise(pointer, specifier.to_owned(), graph);
            let track: Function<'js> = engine_helpers(ctx)
                .and_then(|helpers| helpers.get("trackModule"))
                .map_err(|error| map_engine_error(ctx, error))?;
            track
                .call::<_, ()>((specifier, promise.clone()))
                .map_err(|error| map_engine_error(ctx, error))?;
        }
    }
    Ok(())
}
