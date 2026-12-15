use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use deno_core::v8;
use deno_core::v8::{
    Global, Local, Module, ModuleRequest, ModuleStatus as V8ModuleStatus, Promise,
};
use thinpack_engine::{ExceptionInfo, ModuleStatus};

use crate::value::exception_info;

/// Registered module sources and evaluation status.
#[derive(Default)]
pub(crate) struct ModuleStore {
    sources: HashMap<String, String>,
    statuses: HashMap<String, ModuleStatus>,
}

impl ModuleStore {
    pub(crate) fn register_source(&mut self, specifier: &str, source: &str) {
        self.sources.insert(specifier.to_owned(), source.to_owned());
        self.statuses
            .insert(specifier.to_owned(), ModuleStatus::Pending);
    }

    pub(crate) fn source(&self, specifier: &str) -> Option<String> {
        self.sources.get(specifier).cloned()
    }

    pub(crate) fn contains_source(&self, specifier: &str) -> bool {
        self.sources.contains_key(specifier)
    }

    pub(crate) fn set_status(&mut self, specifier: &str, status: ModuleStatus) {
        self.statuses.insert(specifier.to_owned(), status);
    }

    pub(crate) fn status(&self, specifier: &str) -> ModuleStatus {
        self.statuses
            .get(specifier)
            .cloned()
            .unwrap_or(ModuleStatus::Pending)
    }
}

fn is_relative_specifier(specifier: &str) -> bool {
    specifier == "."
        || specifier == ".."
        || specifier.starts_with("./")
        || specifier.starts_with("../")
}

fn resolve_specifier(base: &str, name: &str) -> Option<String> {
    let joined = if is_relative_specifier(name) {
        match base.rsplit_once('/') {
            Some((directory, _)) if !directory.is_empty() => format!("{directory}/{name}"),
            _ => name.to_owned(),
        }
    } else {
        name.to_owned()
    };
    normalize_specifier(&joined)
}

fn normalize_specifier(path: &str) -> Option<String> {
    let absolute = path.starts_with('/');
    let mut segments = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment),
        }
    }
    let mut normalized = String::new();
    if absolute {
        normalized.push('/');
    }
    normalized.push_str(&segments.join("/"));
    if normalized.is_empty() {
        normalized.push('.');
    }
    Some(normalized)
}

struct ActiveGraph {
    modules: HashMap<String, Global<Module>>,
    hashes: HashMap<i32, String>,
}

thread_local! {
    static ACTIVE_GRAPH: RefCell<Option<ActiveGraph>> = const { RefCell::new(None) };
}

struct GraphGuard;

impl Drop for GraphGuard {
    fn drop(&mut self) {
        ACTIVE_GRAPH.with(|slot| {
            let _ = slot.borrow_mut().take();
        });
    }
}

fn install_graph(
    scope: &v8::PinScope<'_, '_>,
    cache: &HashMap<String, Global<Module>>,
) -> GraphGuard {
    let mut hashes = HashMap::with_capacity(cache.len());
    for (specifier, global) in cache {
        let local = Local::new(scope, global);
        hashes.insert(local.get_identity_hash().get(), specifier.clone());
    }
    ACTIVE_GRAPH.with(|slot| {
        *slot.borrow_mut() = Some(ActiveGraph {
            modules: cache.clone(),
            hashes,
        });
    });
    GraphGuard
}

fn resolve_module<'s>(
    context: Local<'s, v8::Context>,
    specifier: Local<'s, v8::String>,
    _import_attributes: Local<'s, v8::FixedArray>,
    referrer: Local<'s, Module>,
) -> Option<Local<'s, Module>> {
    v8::callback_scope!(unsafe scope, context);
    let import = specifier.to_rust_string_lossy(scope);
    let referrer_hash = referrer.get_identity_hash().get();
    ACTIVE_GRAPH.with(|slot| {
        let slot = slot.borrow();
        let graph = slot.as_ref()?;
        let base = graph.hashes.get(&referrer_hash)?;
        let resolved = resolve_specifier(base, &import)?;
        let module = graph.modules.get(&resolved)?;
        Some(Local::new(scope, module))
    })
}

#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "v8::ScriptOrigin::new expects a mutable scope reference"
)]
fn script_origin<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    resource_name: Local<'s, v8::String>,
) -> v8::ScriptOrigin<'s> {
    v8::ScriptOrigin::new(
        scope,
        resource_name.into(),
        0,
        0,
        false,
        0,
        None,
        false,
        false,
        true,
        None,
    )
}

struct CompiledRequests {
    module: Global<Module>,
    requests: Vec<String>,
}

fn compile_module_source(
    scope: &mut v8::PinScope<'_, '_>,
    specifier: &str,
    source: &str,
) -> Result<CompiledRequests, ExceptionInfo> {
    let resource_name = v8::String::new(scope, specifier)
        .ok_or_else(|| ExceptionInfo::new("Error", "module specifier is too long", None))?;
    let origin = script_origin(scope, resource_name);
    let source_string = v8::String::new(scope, source)
        .ok_or_else(|| ExceptionInfo::new("Error", "module source is too long", None))?;
    let mut compiler_source = v8::script_compiler::Source::new(source_string, Some(&origin));
    v8::tc_scope!(let tc_scope, scope);
    let module = v8::script_compiler::compile_module(tc_scope, &mut compiler_source);
    if tc_scope.has_caught() {
        let exception = tc_scope.exception().map_or_else(
            || ExceptionInfo::new("SyntaxError", "module syntax error", None),
            |value| exception_info(tc_scope, value),
        );
        return Err(exception);
    }
    let module =
        module.ok_or_else(|| ExceptionInfo::new("SyntaxError", "module syntax error", None))?;
    let requests_value = module.get_module_requests();
    let mut requests = Vec::with_capacity(requests_value.length());
    for index in 0..requests_value.length() {
        let Some(data) = requests_value.get(tc_scope, index) else {
            continue;
        };
        let Ok(request) = Local::<ModuleRequest>::try_from(data) else {
            continue;
        };
        requests.push(request.get_specifier().to_rust_string_lossy(tc_scope));
    }
    let module = Global::new(tc_scope, module);
    Ok(CompiledRequests { module, requests })
}

fn compile_one(
    scope: &mut v8::PinScope<'_, '_>,
    store: &ModuleStore,
    cache: &mut HashMap<String, Global<Module>>,
    specifier: &str,
) -> Result<(), ExceptionInfo> {
    if cache.contains_key(specifier) {
        return Ok(());
    }
    let source = store.source(specifier).ok_or_else(|| {
        ExceptionInfo::new(
            "ReferenceError",
            format!("module `{specifier}` is not registered"),
            None,
        )
    })?;
    let compiled = compile_module_source(scope, specifier, &source)?;
    cache.insert(specifier.to_owned(), compiled.module);
    for request in compiled.requests {
        let resolved = resolve_specifier(specifier, &request).ok_or_else(|| {
            ExceptionInfo::new(
                "ReferenceError",
                format!("module `{request}` escapes the module root"),
                None,
            )
        })?;
        if !store.contains_source(&resolved) {
            return Err(ExceptionInfo::new(
                "ReferenceError",
                format!("module `{resolved}` is not registered"),
                None,
            ));
        }
        compile_one(scope, store, cache, &resolved)?;
    }
    Ok(())
}

/// Result of starting module evaluation.
pub(crate) enum ModuleEvaluation {
    Evaluated,
    Rejected {
        exception: ExceptionInfo,
        promise: Option<Global<Promise>>,
    },
    Pending(Global<Promise>),
}

/// Compiles, instantiates and evaluates a registered ES module graph.
pub(crate) fn evaluate_module(
    js: &mut deno_core::JsRuntime,
    store: &ModuleStore,
    cache: &mut HashMap<String, Global<Module>>,
    specifier: &str,
) -> ModuleEvaluation {
    if !store.contains_source(specifier) {
        return ModuleEvaluation::Rejected {
            exception: ExceptionInfo::new(
                "ReferenceError",
                format!("module `{specifier}` is not registered"),
                None,
            ),
            promise: None,
        };
    }

    let known: HashSet<String> = cache.keys().cloned().collect();
    let js = &mut *js;
    deno_core::scope!(scope, js);

    if let Some(existing) = cache.get(specifier) {
        let module = Local::new(scope, existing);
        match module.get_status() {
            V8ModuleStatus::Evaluated => return ModuleEvaluation::Evaluated,
            V8ModuleStatus::Errored => {
                let exception = exception_info(scope, module.get_exception());
                return ModuleEvaluation::Rejected {
                    exception,
                    promise: None,
                };
            }
            V8ModuleStatus::Instantiated
            | V8ModuleStatus::Uninstantiated
            | V8ModuleStatus::Instantiating
            | V8ModuleStatus::Evaluating => {}
        }
    } else if let Err(exception) = compile_one(scope, store, cache, specifier) {
        cache.retain(|key, _| known.contains(key));
        return ModuleEvaluation::Rejected {
            exception,
            promise: None,
        };
    }

    let root = cache.get(specifier).expect("root module compiled");
    let root = Local::new(scope, root);
    let instantiate_error = {
        let _graph = install_graph(scope, cache);
        v8::tc_scope!(let tc_scope, scope);
        let result = root.instantiate_module(tc_scope, resolve_module);
        if tc_scope.has_caught() || result == Some(false) {
            Some(tc_scope.exception().map_or_else(
                || ExceptionInfo::new("Error", "module instantiation failed", None),
                |value| exception_info(tc_scope, value),
            ))
        } else {
            None
        }
    };
    if let Some(exception) = instantiate_error {
        cache.retain(|key, _| known.contains(key));
        return ModuleEvaluation::Rejected {
            exception,
            promise: None,
        };
    }
    if root.get_status() == V8ModuleStatus::Uninstantiated {
        return ModuleEvaluation::Rejected {
            exception: ExceptionInfo::new("Error", "module instantiation failed", None),
            promise: None,
        };
    }

    evaluate_instantiated(scope, cache, specifier)
}

fn evaluate_instantiated(
    scope: &mut v8::PinScope<'_, '_>,
    cache: &HashMap<String, Global<Module>>,
    specifier: &str,
) -> ModuleEvaluation {
    let root = cache.get(specifier).expect("root module compiled");
    let root = Local::new(scope, root);
    v8::tc_scope!(let tc_scope, scope);
    let value = root.evaluate(tc_scope);
    if tc_scope.has_caught() {
        let exception = tc_scope.exception().map_or_else(
            || ExceptionInfo::new("Error", "module evaluation failed", None),
            |value| exception_info(tc_scope, value),
        );
        return ModuleEvaluation::Rejected {
            exception,
            promise: None,
        };
    }
    let Some(value) = value else {
        let exception = if root.get_status() == V8ModuleStatus::Errored {
            exception_info(tc_scope, root.get_exception())
        } else {
            ExceptionInfo::new("Error", "module evaluation failed", None)
        };
        return ModuleEvaluation::Rejected {
            exception,
            promise: None,
        };
    };
    if !value.is_promise() {
        return ModuleEvaluation::Evaluated;
    }
    let Ok(promise) = Local::<Promise>::try_from(value) else {
        return ModuleEvaluation::Evaluated;
    };
    match promise.state() {
        v8::PromiseState::Pending => {
            promise.mark_as_handled();
            ModuleEvaluation::Pending(Global::new(tc_scope, promise))
        }
        v8::PromiseState::Fulfilled => ModuleEvaluation::Evaluated,
        v8::PromiseState::Rejected => {
            let reason = promise.result(tc_scope);
            let exception = exception_info(tc_scope, reason);
            promise.mark_as_handled();
            ModuleEvaluation::Rejected {
                exception,
                promise: Some(Global::new(tc_scope, promise)),
            }
        }
    }
}

/// Returns whether a pending module promise has settled.
pub(crate) fn settle_pending_module(
    scope: &v8::PinScope<'_, '_>,
    promise: &Global<Promise>,
) -> Option<Result<(), ExceptionInfo>> {
    let promise = Local::new(scope, promise);
    match promise.state() {
        v8::PromiseState::Pending => None,
        v8::PromiseState::Fulfilled => Some(Ok(())),
        v8::PromiseState::Rejected => {
            let reason = promise.result(scope);
            Some(Err(exception_info(scope, reason)))
        }
    }
}
