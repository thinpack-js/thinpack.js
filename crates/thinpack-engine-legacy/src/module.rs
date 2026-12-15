use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use deno_core::v8::ModuleStatus as V8Status;
use deno_core::v8::{self, Global, Local, Module, ModuleRequest, PinScope, Promise};
use thinpack_engine::{ExceptionInfo, ModuleStatus};

use crate::value::{caught_or, exception_info, simple_exception as exc};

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

    pub(crate) fn source(&self, specifier: &str) -> Option<&str> {
        self.sources.get(specifier).map(String::as_str)
    }

    pub(crate) fn set_status(&mut self, specifier: &str, status: ModuleStatus) {
        self.statuses.insert(specifier.to_owned(), status);
    }

    pub(crate) fn status(&self, specifier: &str) -> ModuleStatus {
        let status = self.statuses.get(specifier);
        status.cloned().unwrap_or(ModuleStatus::Pending)
    }
}

fn resolve_specifier(base: &str, name: &str) -> Option<String> {
    let relative = matches!(name, "." | "..") || name.starts_with("./") || name.starts_with("../");
    let path = if relative {
        match base.rsplit_once('/') {
            Some((directory, _)) if !directory.is_empty() => format!("{directory}/{name}"),
            _ => name.to_owned(),
        }
    } else {
        name.to_owned()
    };
    normalize_specifier(&path)
}

fn normalize_specifier(path: &str) -> Option<String> {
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
    let mut normalized = if path.starts_with('/') {
        format!("/{}", segments.join("/"))
    } else {
        segments.join("/")
    };
    if normalized.is_empty() {
        normalized.push('.');
    }
    Some(normalized)
}

struct ActiveGraph(HashMap<String, Global<Module>>, HashMap<i32, String>);

thread_local! {
    static ACTIVE_GRAPH: RefCell<Option<ActiveGraph>> = const { RefCell::new(None) };
}

struct GraphGuard;

impl Drop for GraphGuard {
    fn drop(&mut self) {
        ACTIVE_GRAPH.with(|slot| *slot.borrow_mut() = None);
    }
}

fn install_graph(scope: &PinScope<'_, '_>, cache: &HashMap<String, Global<Module>>) -> GraphGuard {
    let mut hashes = HashMap::with_capacity(cache.len());
    for (spec, global) in cache {
        let hash = Local::new(scope, global).get_identity_hash().get();
        hashes.insert(hash, spec.clone());
    }
    ACTIVE_GRAPH.with(|slot| *slot.borrow_mut() = Some(ActiveGraph(cache.clone(), hashes)));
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
    let referrer = referrer.get_identity_hash().get();
    ACTIVE_GRAPH.with(|slot| {
        let slot = slot.borrow();
        let graph = slot.as_ref()?;
        let resolved = resolve_specifier(graph.1.get(&referrer)?, &import)?;
        Some(Local::new(scope, graph.0.get(&resolved)?))
    })
}

fn compile_module_source(
    scope: &mut PinScope<'_, '_>,
    specifier: &str,
    source: &str,
) -> Result<(Global<Module>, Vec<String>), ExceptionInfo> {
    let Some(resource_name) = v8::String::new(scope, specifier) else {
        return Err(exc("Error", "module specifier is too long"));
    };
    #[rustfmt::skip]
    let origin = v8::ScriptOrigin::new(scope, resource_name.into(), 0, 0, false, 0, None, false, false, true, None);
    let Some(source_string) = v8::String::new(scope, source) else {
        return Err(exc("Error", "module source is too long"));
    };
    let mut compiler_source = v8::script_compiler::Source::new(source_string, Some(&origin));
    v8::tc_scope!(let tc_scope, scope);
    let module = v8::script_compiler::compile_module(tc_scope, &mut compiler_source);
    if tc_scope.has_caught() {
        let fallback = exc("SyntaxError", "module syntax error");
        return Err(caught_or(tc_scope, tc_scope.exception(), fallback));
    }
    let Some(module) = module else {
        return Err(exc("SyntaxError", "module syntax error"));
    };
    let requests_value = module.get_module_requests();
    let mut requests = Vec::with_capacity(requests_value.length());
    for index in 0..requests_value.length() {
        if let Some(data) = requests_value.get(tc_scope, index)
            && let Ok(request) = Local::<ModuleRequest>::try_from(data)
        {
            requests.push(request.get_specifier().to_rust_string_lossy(tc_scope));
        }
    }
    Ok((Global::new(tc_scope, module), requests))
}

fn missing_module(specifier: &str) -> ExceptionInfo {
    let message = format!("module `{specifier}` is not registered");
    exc("ReferenceError", message)
}

fn compile_one(
    scope: &mut PinScope<'_, '_>,
    store: &ModuleStore,
    cache: &mut HashMap<String, Global<Module>>,
    specifier: &str,
) -> Result<(), ExceptionInfo> {
    if cache.contains_key(specifier) {
        return Ok(());
    }
    let Some(source) = store.source(specifier) else {
        return Err(missing_module(specifier));
    };
    let (module, requests) = compile_module_source(scope, specifier, source)?;
    cache.insert(specifier.to_owned(), module);
    for request in requests {
        let Some(resolved) = resolve_specifier(specifier, &request) else {
            let message = format!("module `{request}` escapes the module root");
            return Err(exc("ReferenceError", message));
        };
        if store.source(&resolved).is_none() {
            return Err(missing_module(&resolved));
        }
        compile_one(scope, store, cache, &resolved)?;
    }
    Ok(())
}

pub(crate) enum ModuleEvaluation {
    Evaluated,
    Rejected {
        exception: ExceptionInfo,
        promise: Option<Global<Promise>>,
    },
    Pending(Global<Promise>),
}

const fn rejected(exception: ExceptionInfo) -> ModuleEvaluation {
    ModuleEvaluation::Rejected {
        exception,
        promise: None,
    }
}

pub(crate) fn evaluate_module(
    js: &mut deno_core::JsRuntime,
    store: &ModuleStore,
    cache: &mut HashMap<String, Global<Module>>,
    specifier: &str,
) -> ModuleEvaluation {
    if store.source(specifier).is_none() {
        return rejected(missing_module(specifier));
    }
    let known: HashSet<String> = cache.keys().cloned().collect();
    let js = &mut *js;
    deno_core::scope!(scope, js);

    if let Some(existing) = cache.get(specifier) {
        let module = Local::new(scope, existing);
        match module.get_status() {
            V8Status::Evaluated => return ModuleEvaluation::Evaluated,
            V8Status::Errored => {
                return rejected(exception_info(scope, module.get_exception()));
            }
            _ => {}
        }
    } else if let Err(exception) = compile_one(scope, store, cache, specifier) {
        cache.retain(|key, _| known.contains(key));
        return rejected(exception);
    }

    let root = Local::new(scope, cache.get(specifier).expect("root module compiled"));
    let instantiate_error = {
        let _graph = install_graph(scope, cache);
        v8::tc_scope!(let tc_scope, scope);
        let result = root.instantiate_module(tc_scope, resolve_module);
        let fallback = exc("Error", "module instantiation failed");
        (tc_scope.has_caught() || result == Some(false))
            .then(|| caught_or(tc_scope, tc_scope.exception(), fallback))
    };
    if let Some(exception) = instantiate_error {
        cache.retain(|key, _| known.contains(key));
        return rejected(exception);
    }
    if root.get_status() == V8Status::Uninstantiated {
        return rejected(exc("Error", "module instantiation failed"));
    }
    evaluate_instantiated(scope, cache, specifier)
}

fn evaluate_instantiated(
    scope: &mut PinScope<'_, '_>,
    cache: &HashMap<String, Global<Module>>,
    specifier: &str,
) -> ModuleEvaluation {
    let root = Local::new(scope, cache.get(specifier).expect("root module compiled"));
    v8::tc_scope!(let tc_scope, scope);
    let value = root.evaluate(tc_scope);
    if tc_scope.has_caught() {
        let fallback = exc("Error", "module evaluation failed");
        return rejected(caught_or(tc_scope, tc_scope.exception(), fallback));
    }
    let Some(value) = value else {
        let exception = if root.get_status() == V8Status::Errored {
            exception_info(tc_scope, root.get_exception())
        } else {
            exc("Error", "module evaluation failed")
        };
        return rejected(exception);
    };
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
            let exception = exception_info(tc_scope, promise.result(tc_scope));
            promise.mark_as_handled();
            ModuleEvaluation::Rejected {
                exception,
                promise: Some(Global::new(tc_scope, promise)),
            }
        }
    }
}

pub(crate) fn settle_pending_module(
    scope: &PinScope<'_, '_>,
    promise: &Global<Promise>,
) -> Option<Result<(), ExceptionInfo>> {
    let promise = Local::new(scope, promise);
    match promise.state() {
        v8::PromiseState::Pending => None,
        v8::PromiseState::Fulfilled => Some(Ok(())),
        v8::PromiseState::Rejected => Some(Err(exception_info(scope, promise.result(scope)))),
    }
}
