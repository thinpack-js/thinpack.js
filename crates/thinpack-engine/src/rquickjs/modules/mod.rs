mod dynamic_import;
mod import_meta;
mod require_esm;
mod source_scan;

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::ffi::{CString, c_char};
use std::fmt;
use std::ptr::NonNull;
use std::rc::Rc;

use rquickjs::function::This;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::promise::PromiseState;
use rquickjs::{Ctx, Function, Module, Persistent, Promise, Value, qjs};
use rustc_hash::{FxHashMap, FxHashSet};

use self::dynamic_import::EnsureJsError;
pub(crate) use self::dynamic_import::dynamic_import_hook;
use self::import_meta::{populate_import_meta, resolve_specifier};
use self::require_esm::{json_module_source, require_esm_in_ctx, track_module_promise};
use self::source_scan::{
    contains_identifier, invalid_import_specifier_line, module_has_top_level_await,
    validate_module_links,
};
use super::convert::{engine_helpers, error_property_arguments};
use super::core::WeakPromiseHookController;
use super::error::{
    RQuickJsError, exception_details, map_engine_error, map_engine_error_recording,
};
use crate::error::JsError;
use crate::loader::{ModuleFormat, ModuleHost, ModuleLoader, ModuleSource};
use crate::module::ModuleStatus;

/// Static import edges recorded by the resolver for active-cycle detection and
/// Node-style link diagnostics.
#[derive(Clone)]
struct Dependency {
    resolved: String,
    specifier: String,
}

/// Static import/export summary used to reject missing named bindings before
/// evaluating any module in a graph. `exports` is `None` when the module uses a
/// form the conservative scanner does not fully understand.
#[derive(Default)]
struct ModuleLinkInfo {
    requirements: Vec<(String, String)>,
    exports: Option<BTreeSet<String>>,
}

struct PendingModulePromise {
    root: String,
    graph: Rc<FxHashSet<String>>,
}

/// Registered and host-loaded module sources, evaluation status and `QuickJS`
/// declaration cache.
#[derive(Default)]
pub(crate) struct ModuleStore {
    sources: FxHashMap<String, Rc<ModuleSource>>,
    statuses: FxHashMap<String, ModuleStatus>,
    /// Main entry module specifier reported by `import.meta.main`.
    main_module: Option<String>,
    /// `QuickJS` module definitions compiled in this context, keyed by module name.
    declared: FxHashMap<String, NonNull<qjs::JSModuleDef>>,
    /// Static import edges recorded by the resolver for active-cycle detection and
    /// Node-style link diagnostics.
    dependencies: FxHashMap<String, Vec<Dependency>>,
    /// Parsed static import/export summaries for link validation.
    link_info: FxHashMap<String, Rc<ModuleLinkInfo>>,
    /// Cached top-level-await analysis per module specifier.
    top_level_await: FxHashMap<String, bool>,
    /// Modules whose synchronous evaluation is currently on the JS call stack.
    evaluating: FxHashSet<String>,
    /// Evaluation promises still pending, keyed by their `QuickJS` object pointer
    /// and mapped to the graph root and resolved graph completed with them.
    pending_promises: FxHashMap<usize, PendingModulePromise>,
    /// Fast-path flag mirrored in the promise hook to skip lookups when empty.
    has_pending_promises: Rc<Cell<bool>>,
    /// Weak handle to sync raw `JS_SetPromiseHook` attachment on empty transitions.
    promise_hook: Option<WeakPromiseHookController>,
    /// Graphs currently being linked/evaluated synchronously by this backend.
    eval_graphs: Vec<Rc<FxHashSet<String>>>,
    /// Source text facades created for Node's `require(esm)` default interop,
    /// keyed by the canonical module specifier.
    require_esm_facades: FxHashMap<String, String>,
    /// Monotonic suffix that keeps synthetic facade specifiers collision-free.
    next_require_esm_facade: u64,
    /// Shared lazy getter/setter pair installed as `import.meta.resolve` so
    /// declaring a module allocates neither a closure nor an owned base string
    /// unless `import.meta.resolve` is actually accessed.
    pub(super) import_meta_resolve_accessors:
        Option<(Persistent<Function<'static>>, Persistent<Function<'static>>)>,
}

impl ModuleStore {
    pub(crate) fn set_main_module(&mut self, specifier: &str) {
        self.main_module = Some(specifier.to_owned());
    }

    pub(crate) fn register_source(&mut self, specifier: &str, source: &str) {
        self.link_info.remove(specifier);
        self.top_level_await.remove(specifier);
        self.sources.insert(
            specifier.to_owned(),
            Rc::new(ModuleSource::javascript(source)),
        );
        self.statuses
            .insert(specifier.to_owned(), ModuleStatus::Pending);
    }

    pub(crate) fn status(&self, specifier: &str) -> ModuleStatus {
        self.statuses
            .get(specifier)
            .cloned()
            .unwrap_or(ModuleStatus::Pending)
    }

    fn store_source_once(&mut self, specifier: &str, source: ModuleSource) {
        if self.sources.contains_key(specifier) {
            return;
        }
        self.link_info.remove(specifier);
        self.top_level_await.remove(specifier);
        self.sources.insert(specifier.to_owned(), Rc::new(source));
        self.statuses
            .entry(specifier.to_owned())
            .or_insert(ModuleStatus::Pending);
    }

    fn store_loaded_source(&mut self, specifier: &str, source: Rc<ModuleSource>) {
        self.link_info.remove(specifier);
        self.top_level_await.remove(specifier);
        self.sources.insert(specifier.to_owned(), source);
        self.statuses
            .entry(specifier.to_owned())
            .or_insert(ModuleStatus::Pending);
    }

    fn forget_source(&mut self, specifier: &str) {
        self.link_info.remove(specifier);
        self.top_level_await.remove(specifier);
        self.sources.remove(specifier);
        self.statuses.remove(specifier);
        self.dependencies.remove(specifier);
    }

    fn set_status(&mut self, specifier: &str, status: ModuleStatus) {
        self.statuses.insert(specifier.to_owned(), status);
    }

    pub(crate) fn has_pending_promises_flag(&self) -> Rc<Cell<bool>> {
        Rc::clone(&self.has_pending_promises)
    }

    pub(crate) fn set_promise_hook(&mut self, hook: WeakPromiseHookController) {
        self.promise_hook = Some(hook);
    }

    fn sync_promise_hook(&self) {
        if let Some(hook) = &self.promise_hook {
            hook.sync();
        }
    }

    fn set_graph_evaluated(&mut self, graph: &FxHashSet<String>) {
        for specifier in graph {
            self.set_status(specifier, ModuleStatus::Evaluated);
        }
    }

    fn set_graph_evaluated_for_root(&mut self, root: &str) {
        if matches!(self.status(root), ModuleStatus::Evaluated) {
            return;
        }
        let graph = self.module_graph(root);
        self.set_graph_evaluated(&graph);
    }

    fn insert_pending_promise(
        &mut self,
        pointer: usize,
        root: String,
        graph: Rc<FxHashSet<String>>,
    ) {
        let was_empty = self.pending_promises.is_empty();
        self.pending_promises
            .insert(pointer, PendingModulePromise { root, graph });
        if was_empty {
            self.has_pending_promises.set(true);
            self.sync_promise_hook();
        }
    }

    fn remove_pending_promises_for(&mut self, root: &str) {
        if self.pending_promises.is_empty() {
            return;
        }
        self.pending_promises
            .retain(|_, pending| pending.root != root);
        if self.pending_promises.is_empty() {
            self.has_pending_promises.set(false);
            self.sync_promise_hook();
        }
    }

    pub(crate) fn promise_fulfilled(&mut self, pointer: usize) {
        if let Some(pending) = self.pending_promises.remove(&pointer) {
            if self.pending_promises.is_empty() {
                self.has_pending_promises.set(false);
                self.sync_promise_hook();
            }
            self.set_graph_evaluated(&pending.graph);
        }
    }

    fn is_in_pending_graph(&self, specifier: &str) -> bool {
        self.pending_promises
            .values()
            .any(|pending| pending.graph.contains(specifier))
    }

    fn record_dependency(&mut self, referrer: &str, resolved: &str, specifier: &str) {
        if referrer.is_empty() {
            return;
        }
        let Some(dependencies) = self.dependencies.get_mut(referrer) else {
            self.dependencies.insert(
                referrer.to_owned(),
                vec![Dependency {
                    resolved: resolved.to_owned(),
                    specifier: specifier.to_owned(),
                }],
            );
            return;
        };
        if let Some(existing) = dependencies
            .iter_mut()
            .find(|entry| entry.resolved == resolved)
        {
            specifier.clone_into(&mut existing.specifier);
        } else {
            dependencies.push(Dependency {
                resolved: resolved.to_owned(),
                specifier: specifier.to_owned(),
            });
        }
    }

    fn module_graph(&self, root: &str) -> FxHashSet<String> {
        let mut graph = FxHashSet::default();
        let mut pending = vec![root.to_owned()];
        while let Some(specifier) = pending.pop() {
            if !graph.insert(specifier.clone()) {
                continue;
            }
            if let Some(dependencies) = self.dependencies.get(&specifier) {
                pending.extend(
                    dependencies
                        .iter()
                        .map(|dependency| dependency.resolved.clone()),
                );
            }
        }
        graph
    }

    fn specifier_line(&self, importer: &str, specifier: &str) -> usize {
        let Some(source) = self.sources.get(importer) else {
            return 1;
        };
        let needle = specifier.trim_end_matches('\0');
        source
            .code
            .lines()
            .position(|line| !needle.is_empty() && line.contains(needle))
            .map_or(1, |line| line + 1)
    }

    fn normalize_link_error(&self, message: &str) -> Option<(String, String)> {
        let rest = message.strip_prefix("Could not find export '")?;
        let (export, rest) = rest.split_once("' in module '")?;
        let target = rest.strip_suffix('\'')?;
        let mut candidates = Vec::new();
        for (referrer, dependencies) in &self.dependencies {
            let Some(dependency) = dependencies
                .iter()
                .rev()
                .find(|dependency| dependency.resolved == target)
            else {
                continue;
            };
            let line = self.specifier_line(referrer, &dependency.specifier);
            let source = self
                .sources
                .get(referrer)
                .map_or("", |source| source.code.as_str());
            let line_mentions = source
                .lines()
                .nth(line.saturating_sub(1))
                .is_some_and(|text| contains_identifier(text, export));
            let mentions = contains_identifier(source, export);
            candidates.push((
                !line_mentions,
                !mentions,
                referrer.as_str(),
                dependency.specifier.as_str(),
                line,
            ));
        }
        candidates.sort_unstable();
        let (_, _, referrer, specifier, line) = candidates.into_iter().next()?;
        let message = format!(
            "The requested module '{specifier}' does not provide an export named '{export}'"
        );
        let stack = format!("SyntaxError: {message}\n    at {referrer}:{line}:1");
        Some((message, stack))
    }

    fn is_in_active_graph(&self, specifier: &str) -> bool {
        self.eval_graphs
            .iter()
            .any(|graph| graph.contains(specifier))
    }

    fn is_ready_for_namespace(&self, specifier: &str) -> bool {
        matches!(self.status(specifier), ModuleStatus::Evaluated)
            || self.evaluating.contains(specifier)
    }
}

/// Dynamic import behavior for a `vm.compileFunction` compilation, mirroring
/// Deno's `vm_host_defined_options` callback-id cases (`-1` default loader,
/// `0` missing callback, positive callback routes).
///
/// `QuickJS` reports only the importer filename to its dynamic import hook, so
/// routes are keyed by compilation filename rather than attached to each
/// compiled function.
#[derive(Clone)]
pub(crate) enum CompileImportRoute {
    Missing,
    DefaultLoader,
    Callback {
        callback: Persistent<Function<'static>>,
        referrer: Persistent<Function<'static>>,
    },
}

impl CompileImportRoute {
    pub(crate) fn callback<'js>(
        ctx: &Ctx<'js>,
        callback: Function<'js>,
        referrer: Function<'js>,
    ) -> Self {
        Self::Callback {
            callback: Persistent::save(ctx, callback),
            referrer: Persistent::save(ctx, referrer),
        }
    }
}

/// Resolves and loads registered or host-loaded module sources into `QuickJS`.
#[derive(Clone)]
pub(crate) struct RegisteredModules {
    pub(crate) modules: Rc<RefCell<ModuleStore>>,
    pub(crate) loader: Rc<RefCell<Option<Rc<dyn ModuleLoader>>>>,
    pub(crate) in_host_call: Rc<Cell<bool>>,
    pub(crate) compile_callbacks: Rc<RefCell<FxHashMap<String, CompileImportRoute>>>,
}

impl RegisteredModules {
    pub(crate) fn set_compile_import_route(&self, filename: &str, route: CompileImportRoute) {
        self.compile_callbacks
            .borrow_mut()
            .insert(filename.to_owned(), route);
    }

    fn compile_import_callback(&self, basename: &str) -> Option<CompileImportRoute> {
        self.compile_callbacks.borrow().get(basename).cloned()
    }

    pub(crate) fn clear_compile_import_callbacks(&self) {
        self.compile_callbacks.borrow_mut().clear();
        self.modules.borrow_mut().import_meta_resolve_accessors = None;
    }

    fn host_loader(&self) -> Option<Rc<dyn ModuleLoader>> {
        self.loader.borrow().clone()
    }

    fn host_guard(&self) -> Result<HostCallGuard, JsError> {
        HostCallGuard::enter(&self.in_host_call).ok_or_else(reentrant_module_error)
    }

    pub(crate) fn require_esm<'js>(
        &self,
        ctx: &Ctx<'js>,
        specifier: &str,
    ) -> rquickjs::Result<Value<'js>> {
        require_esm_in_ctx(ctx, self, specifier)
    }

    pub(crate) const fn modules(&self) -> &Rc<RefCell<ModuleStore>> {
        &self.modules
    }
}

struct HostCallGuard {
    active: Rc<Cell<bool>>,
}

impl HostCallGuard {
    fn enter(active: &Rc<Cell<bool>>) -> Option<Self> {
        if active.replace(true) {
            None
        } else {
            Some(Self {
                active: Rc::clone(active),
            })
        }
    }
}

impl Drop for HostCallGuard {
    fn drop(&mut self) {
        self.active.set(false);
    }
}

fn reentrant_module_error() -> JsError {
    JsError::generic("re-entrant module resolution or loading is not supported")
}

fn import_attribute_pairs(
    attributes: Option<ImportAttributes<'_>>,
) -> rquickjs::Result<Vec<(String, String)>> {
    let Some(attributes) = attributes else {
        return Ok(Vec::new());
    };
    let keys = attributes
        .keys()
        .collect::<rquickjs::Result<Vec<String>>>()?;
    let mut pairs = Vec::with_capacity(keys.len());
    for key in keys {
        if let Some(value) = attributes.get(&key)? {
            pairs.push((key, value));
        }
    }
    Ok(pairs)
}

impl Resolver for RegisteredModules {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if name.contains('\0') {
            let line = self.modules.borrow().specifier_line(base, name);
            let error = JsError::new(
                "Error",
                format!(
                    "Invalid ESM import specifier at {base}:{line}:1: specifier contains a null byte"
                ),
            );
            return Err(throw_module_error(ctx, &error));
        }
        let specifier = resolve_specifier(base, name).ok_or_else(|| {
            rquickjs::Error::new_resolving_message(
                base,
                name,
                "module specifier escapes the module root",
            )
        })?;
        {
            let mut modules = self.modules.borrow_mut();
            if modules.sources.contains_key(&specifier) {
                modules.record_dependency(base, &specifier, name);
                return Ok(specifier);
            }
        }
        let Some(loader) = self.host_loader() else {
            return Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                format!("module `{specifier}` is not registered"),
            ));
        };
        let _guard = self
            .host_guard()
            .map_err(|error| throw_module_error(ctx, &error))?;
        let attributes = import_attribute_pairs(attributes)?;
        let host = JsModuleHost::new(ctx);
        let resolved = loader
            .resolve_with_attributes(name, base, &attributes, &host)
            .map_err(|error| throw_module_error(ctx, &error))?;
        if let Some(source) = resolved.source {
            self.modules
                .borrow_mut()
                .store_source_once(&resolved.specifier, source);
        }
        self.modules
            .borrow_mut()
            .record_dependency(base, &resolved.specifier, name);
        Ok(resolved.specifier)
    }
}

impl Loader for RegisteredModules {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        if let Some(ptr) = self.modules.borrow().declared.get(name).copied() {
            return wrap_declared_module(ctx, name, ptr);
        }
        let stored = self.modules.borrow().sources.get(name).cloned();
        let (source, loaded_now) = if let Some(source) = stored {
            (source, false)
        } else {
            let Some(loader) = self.host_loader() else {
                return Err(rquickjs::Error::new_loading_message(
                    name,
                    "module is not registered",
                ));
            };
            let _guard = self
                .host_guard()
                .map_err(|error| throw_module_error(ctx, &error))?;
            let host = JsModuleHost::new(ctx);
            let module_source = Rc::new(
                loader
                    .load(name, &host)
                    .map_err(|error| throw_module_error(ctx, &error))?,
            );
            self.modules
                .borrow_mut()
                .store_loaded_source(name, Rc::clone(&module_source));
            (module_source, true)
        };
        match declare_module_source(ctx, name, &source, self) {
            Ok(ptr) => {
                self.modules
                    .borrow_mut()
                    .declared
                    .insert(name.to_owned(), ptr);
                wrap_declared_module(ctx, name, ptr)
            }
            Err(error) => {
                if loaded_now {
                    self.modules.borrow_mut().forget_source(name);
                }
                Err(error)
            }
        }
    }
}

thread_local! {
    static PENDING_MODULE_PTR: Cell<*mut qjs::JSModuleDef> = const { Cell::new(std::ptr::null_mut()) };
}

unsafe extern "C" fn take_pending_module_ptr(
    _ctx: *mut qjs::JSContext,
    _name: *const c_char,
) -> *mut qjs::JSModuleDef {
    PENDING_MODULE_PTR.with(Cell::take)
}

/// Invokes `f` with a NUL-terminated byte buffer containing `source`, reusing a
/// thread-local scratch buffer to avoid heap allocation per compiled script/module.
pub(crate) fn with_nul_terminated_source<R>(source: &str, f: impl FnOnce(&[u8]) -> R) -> R {
    const MAX_RETAINED_CAP: usize = 256 * 1024;
    thread_local! {
        static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }
    SCRATCH.with(|cell| {
        if let Ok(mut buf) = cell.try_borrow_mut() {
            buf.clear();
            buf.reserve(source.len() + 1);
            buf.extend_from_slice(source.as_bytes());
            buf.push(0);
            let result = f(&buf);
            buf.clear();
            if buf.capacity() > MAX_RETAINED_CAP {
                buf.shrink_to(MAX_RETAINED_CAP);
            }
            result
        } else {
            let mut bytes = Vec::with_capacity(source.len() + 1);
            bytes.extend_from_slice(source.as_bytes());
            bytes.push(0);
            f(&bytes)
        }
    })
}

fn declare_module_source(
    ctx: &Ctx<'_>,
    name: &str,
    source: &ModuleSource,
    registered: &RegisteredModules,
) -> rquickjs::Result<NonNull<qjs::JSModuleDef>> {
    match source.format {
        ModuleFormat::JavaScript => declare_module_ptr(ctx, name, &source.code, registered),
        ModuleFormat::Json => {
            let declaration = json_module_source(&source.code);
            declare_module_ptr(ctx, name, &declaration, registered)
        }
    }
}

fn declare_module_ptr(
    ctx: &Ctx<'_>,
    name: &str,
    source: &str,
    registered: &RegisteredModules,
) -> rquickjs::Result<NonNull<qjs::JSModuleDef>> {
    if let Some(line) = invalid_import_specifier_line(source) {
        let error = JsError::new(
            "SyntaxError",
            format!(
                "Invalid ESM import specifier at {name}:{line}:1: specifier contains a null byte"
            ),
        );
        return Err(throw_module_error(ctx, &error));
    }
    let filename = CString::new(name)?;
    let flags = i32::try_from(
        qjs::JS_EVAL_TYPE_MODULE | qjs::JS_EVAL_FLAG_STRICT | qjs::JS_EVAL_FLAG_COMPILE_ONLY,
    )
    .expect("module eval flags fit in i32");
    let source_len = source
        .len()
        .try_into()
        .expect("module source length fits QuickJS size_t");
    let ctx_ptr = ctx.as_raw().as_ptr();
    let value = with_nul_terminated_source(source, |bytes| {
        // SAFETY: `ctx_ptr` is the live context owned by `ctx`; `bytes` is NUL-terminated
        // and stays alive for the call, `filename` is NUL-terminated, and compile-only
        // `JS_Eval` copies the source before returning.
        unsafe {
            qjs::JS_Eval(
                ctx_ptr,
                bytes.as_ptr().cast::<c_char>(),
                source_len,
                filename.as_ptr(),
                flags,
            )
        }
    });
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    if tag == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `JS_VALUE_GET_PTR` reads the pointer payload of a module-tagged value.
    let ptr = (tag == qjs::JS_TAG_MODULE)
        .then(|| unsafe { qjs::JS_VALUE_GET_PTR(value) }.cast::<qjs::JSModuleDef>());
    // SAFETY: the compile result owns a reference to the module value; the module
    // definition itself stays owned by the context's loaded module list.
    unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
    let ptr = ptr.ok_or(rquickjs::Error::Unknown)?;
    let ptr = NonNull::new(ptr).ok_or(rquickjs::Error::Unknown)?;
    populate_import_meta(ctx, name, ptr, registered)?;
    Ok(ptr)
}

fn wrap_declared_module<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    ptr: NonNull<qjs::JSModuleDef>,
) -> rquickjs::Result<Module<'js, Declared>> {
    let filename = CString::new(name)?;
    PENDING_MODULE_PTR.with(|slot| slot.set(ptr.as_ptr()));
    // SAFETY: `ptr` is a live module definition in `ctx`; `take_pending_module_ptr`
    // returns it once to `Module::from_load_fn`, which wraps it without taking
    // ownership away from the context's loaded module list.
    let result = unsafe { Module::from_load_fn(ctx.clone(), filename, take_pending_module_ptr) };
    PENDING_MODULE_PTR.with(|slot| slot.set(std::ptr::null_mut()));
    result
}

fn eval_module_raw_ptr<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
    ptr: NonNull<qjs::JSModuleDef>,
) -> rquickjs::Result<Value<'js>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ptr` is a live module definition in `ctx`; duplicating the module
    // value accounts for the reference consumed by `JS_EvalFunction`.
    let module_value = unsafe {
        let value = qjs::JS_MKPTR(qjs::JS_TAG_MODULE, ptr.as_ptr().cast());
        qjs::JS_DupValue(ctx_ptr, value)
    };
    // SAFETY: `module_value` is an owned reference to the live module in `ctx`;
    // `JS_EvalFunction` consumes that reference and returns an owned promise value
    // or an exception tag with the context exception set.
    let result = unsafe { qjs::JS_EvalFunction(ctx_ptr, module_value) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(result) } == qjs::JS_TAG_EXCEPTION {
        let exception = ctx.catch();
        rewrite_link_error_value(modules, &exception);
        return Err(ctx.throw(exception));
    }
    // SAFETY: `result` is an owned non-exception value returned by `JS_EvalFunction`;
    // `Value::from_raw` ties its lifetime to `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), result) })
}

struct ModuleEvalStep {
    ptr: NonNull<qjs::JSModuleDef>,
    specifiers: Vec<String>,
}

/// Orders the reachable static module graph dependencies-first using Kosaraju's
/// algorithm. Iterative traversal keeps deeply nested package graphs off the
/// native call stack.
fn module_evaluation_steps(modules: &ModuleStore, root: &str) -> Vec<ModuleEvalStep> {
    let mut names = Vec::<String>::new();
    let mut indices = FxHashMap::<String, usize>::default();
    let mut pending = vec![root.to_owned()];
    while let Some(name) = pending.pop() {
        if indices.contains_key(&name) || !modules.declared.contains_key(&name) {
            continue;
        }
        let index = names.len();
        indices.insert(name.clone(), index);
        if let Some(dependencies) = modules.dependencies.get(&name) {
            for dependency in dependencies {
                if !indices.contains_key(&dependency.resolved) {
                    pending.push(dependency.resolved.clone());
                }
            }
        }
        names.push(name);
    }
    let count = names.len();
    if count == 0 {
        return Vec::new();
    }
    let mut graph = vec![Vec::<usize>::new(); count];
    let mut reverse = vec![Vec::<usize>::new(); count];
    for (index, name) in names.iter().enumerate() {
        if let Some(dependencies) = modules.dependencies.get(name) {
            for dependency in dependencies {
                if let Some(&target) = indices.get(&dependency.resolved) {
                    graph[index].push(target);
                    reverse[target].push(index);
                }
            }
        }
    }
    let mut visited = vec![false; count];
    let mut finish = Vec::with_capacity(count);
    for start in 0..count {
        if visited[start] {
            continue;
        }
        visited[start] = true;
        let mut stack = vec![(start, 0_usize)];
        while let Some((node, next)) = stack.last_mut() {
            let node = *node;
            if let Some(&child) = graph[node].get(*next) {
                *next += 1;
                if !visited[child] {
                    visited[child] = true;
                    stack.push((child, 0));
                }
            } else {
                finish.push(node);
                stack.pop();
            }
        }
    }
    let mut assigned = vec![false; count];
    let mut components = Vec::<Vec<usize>>::new();
    for &start in finish.iter().rev() {
        if assigned[start] {
            continue;
        }
        assigned[start] = true;
        let mut component = Vec::new();
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            component.push(node);
            for &next in &reverse[node] {
                if !assigned[next] {
                    assigned[next] = true;
                    stack.push(next);
                }
            }
        }
        components.push(component);
    }
    // The transpose pass visits SCCs importer-first; reverse them so every
    // dependency SCC settles before its importer runs.
    components.reverse();
    let mut steps = Vec::new();
    for component in components {
        let specifiers = component
            .into_iter()
            .map(|index| names[index].clone())
            .collect::<Vec<_>>();
        if specifiers
            .iter()
            .all(|specifier| matches!(modules.status(specifier), ModuleStatus::Evaluated))
        {
            continue;
        }
        let chosen = specifiers
            .iter()
            .find(|specifier| specifier.as_str() == root)
            .or_else(|| specifiers.first())
            .and_then(|specifier| modules.declared.get(specifier.as_str()).copied());
        if let Some(ptr) = chosen {
            steps.push(ModuleEvalStep { ptr, specifiers });
        }
    }
    steps
}

fn mark_module_step_evaluated(modules: &Rc<RefCell<ModuleStore>>, specifiers: &[String]) {
    let mut store = modules.borrow_mut();
    for specifier in specifiers {
        store.set_status(specifier, ModuleStatus::Evaluated);
    }
}

/// Evaluates a module graph one dependency SCC at a time.
///
/// `QuickJS` 0.18 leaves `async_evaluation` set on synchronous modules that
/// finish after a top-level-await dependency. Any later graph linking such a
/// module as a dependency waits forever for a notification that already fired.
/// Evaluating dependency SCCs as roots first avoids creating those stale flags
/// while preserving `QuickJS`'s own SCC handling for cycles.
fn continue_module_evaluation<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
    steps: &Rc<[ModuleEvalStep]>,
    mut index: usize,
) -> rquickjs::Result<Value<'js>> {
    while index < steps.len() {
        let step = &steps[index];
        if step
            .specifiers
            .iter()
            .all(|specifier| matches!(modules.borrow().status(specifier), ModuleStatus::Evaluated))
        {
            index += 1;
            continue;
        }
        modules
            .borrow_mut()
            .evaluating
            .extend(step.specifiers.iter().cloned());
        let evaluated = eval_module_raw_ptr(ctx, modules, step.ptr);
        {
            let mut store = modules.borrow_mut();
            for specifier in &step.specifiers {
                store.evaluating.remove(specifier);
            }
        }
        let value = evaluated?;
        let promise = Promise::from_value(value)?;
        match promise.state() {
            PromiseState::Resolved => {
                mark_module_step_evaluated(modules, &step.specifiers);
                index += 1;
            }
            PromiseState::Rejected => return Ok(promise.into_value()),
            PromiseState::Pending => {
                let specifiers = step.specifiers.clone();
                let next_index = index + 1;
                let modules_for_callback = Rc::clone(modules);
                let steps_for_callback = Rc::clone(steps);
                let on_fulfilled = Function::new(
                    ctx.clone(),
                    move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
                        mark_module_step_evaluated(&modules_for_callback, &specifiers);
                        continue_module_evaluation(
                            &ctx,
                            &modules_for_callback,
                            &steps_for_callback,
                            next_index,
                        )
                    },
                )?;
                let then = promise.then()?;
                let chained: Promise<'js> = then.call((This(promise.clone()), on_fulfilled))?;
                return Ok(chained.into_value());
            }
        }
    }
    let (promise, resolve, _reject) = Promise::new(ctx)?;
    resolve.call::<_, ()>((Value::new_undefined(ctx.clone()),))?;
    Ok(promise.into_value())
}

fn eval_module_ptr<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
    root: &str,
    ptr: NonNull<qjs::JSModuleDef>,
) -> rquickjs::Result<(Value<'js>, Rc<FxHashSet<String>>)> {
    // SAFETY: `ptr` is a live module definition in `ctx`; `JS_ResolveModule`
    // only borrows the module value and synchronously loads its static graph.
    let module_value = qjs::JS_MKPTR(qjs::JS_TAG_MODULE, ptr.as_ptr().cast());
    // SAFETY: `ctx` and `module_value` are live and `JS_ResolveModule` does
    // not take ownership of the module value.
    let resolved = unsafe { qjs::JS_ResolveModule(ctx.as_raw().as_ptr(), module_value) };
    if resolved < 0 {
        let exception = ctx.catch();
        rewrite_link_error_value(modules, &exception);
        return Err(ctx.throw(exception));
    }
    let graph = Rc::new(modules.borrow().module_graph(root));
    modules.borrow_mut().eval_graphs.push(Rc::clone(&graph));
    let evaluated = (|| {
        let has_await = graph
            .iter()
            .any(|specifier| module_has_top_level_await(modules, specifier));
        if !has_await {
            // Without `await` QuickJS's normal whole-graph link/evaluation cannot
            // leave an `async_evaluation` flag behind, and evaluating the root in
            // one call preserves linked namespaces for synchronous require cycles.
            modules
                .borrow_mut()
                .evaluating
                .extend(graph.iter().cloned());
            let evaluated = eval_module_raw_ptr(ctx, modules, ptr);
            {
                let mut store = modules.borrow_mut();
                for specifier in &*graph {
                    store.evaluating.remove(specifier);
                }
            }
            return evaluated;
        }
        let steps = module_evaluation_steps(&modules.borrow(), root);
        validate_module_links(ctx, modules, &steps)?;
        continue_module_evaluation(ctx, modules, &Rc::from(steps), 0)
    })();
    let _ = modules.borrow_mut().eval_graphs.pop();
    evaluated.map(|value| (value, graph))
}

/// [`ModuleHost`] adapter backed by a borrowed `rquickjs` context.
///
/// Used by the engine's module resolver/loader and by direct-op glue that needs
/// to invoke same-realm JavaScript module helpers through [`ModuleHost`].
pub struct JsModuleHost<'a, 'js> {
    ctx: &'a Ctx<'js>,
}

impl fmt::Debug for JsModuleHost<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsModuleHost").finish_non_exhaustive()
    }
}

impl<'a, 'js> JsModuleHost<'a, 'js> {
    /// Wraps a borrowed `rquickjs` context as a [`ModuleHost`].
    #[must_use]
    pub const fn new(ctx: &'a Ctx<'js>) -> Self {
        Self { ctx }
    }
}

impl ModuleHost for JsModuleHost<'_, '_> {
    fn call_global(&self, name: &str, args: &[&str]) -> Result<String, JsError> {
        let ctx = self.ctx;
        let value: Value<'_> = ctx
            .globals()
            .get(name)
            .map_err(|error| js_error_to_module_error(ctx, &error))?;
        if value.is_undefined() {
            return Err(JsError::new(
                "TypeError",
                format!("global `{name}` is not defined"),
            ));
        }
        let function = Function::from_value(value)
            .map_err(|_| JsError::new("TypeError", format!("global `{name}` is not a function")))?;
        let mut call_args = rquickjs::function::Args::new_unsized(ctx.clone());
        for argument in args {
            call_args
                .push_arg(*argument)
                .map_err(|error| js_error_to_module_error(ctx, &error))?;
        }
        let result: Value<'_> = function
            .call_arg(call_args)
            .map_err(|error| js_error_to_module_error(ctx, &error))?;
        let Some(text) = result.as_string() else {
            return Err(JsError::new(
                "TypeError",
                format!("global `{name}` must return a string"),
            ));
        };
        text.to_string().map_err(|error| {
            JsError::generic(format!(
                "cannot decode string result from global `{name}`: {error}"
            ))
        })
    }
}

fn js_error_to_module_error(ctx: &Ctx<'_>, error: &rquickjs::Error) -> JsError {
    if matches!(error, rquickjs::Error::Exception) {
        exception_details(&ctx.catch())
    } else {
        JsError::generic(format!("JavaScript call failed: {error}"))
    }
}

pub(crate) fn rewrite_link_error_value(modules: &Rc<RefCell<ModuleStore>>, error: &Value<'_>) {
    let Some(object) = error.as_object() else {
        return;
    };
    let Ok(message) = object.get::<_, String>("message") else {
        return;
    };
    let Some((new_message, stack)) = modules.borrow().normalize_link_error(&message) else {
        return;
    };
    let _ = object.set("message", new_message);
    let _ = object.set("stack", stack);
}

fn throw_module_error(ctx: &Ctx<'_>, error: &JsError) -> rquickjs::Error {
    match module_error_to_js(ctx, error) {
        Ok(value) => ctx.throw(value),
        Err(error) => error,
    }
}

fn module_error_to_js<'js>(ctx: &Ctx<'js>, error: &JsError) -> rquickjs::Result<Value<'js>> {
    let make_error: Function<'js> = engine_helpers(ctx)?.get("makeError")?;
    make_error.call((
        error.name.as_str(),
        error.message.as_str(),
        error_property_arguments(error),
    ))
}

pub(crate) fn install_module_hooks<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
) -> rquickjs::Result<()> {
    let helpers = engine_helpers(ctx)?;

    let evaluated_modules = Rc::clone(modules);
    let on_evaluated = Function::new(ctx.clone(), move |specifier: String| {
        evaluated_modules
            .borrow_mut()
            .set_graph_evaluated_for_root(&specifier);
    })?;

    let rejected_modules = Rc::clone(modules);
    let on_rejected = Function::new(ctx.clone(), move |specifier: String, reason: Value<'js>| {
        rewrite_link_error_value(&rejected_modules, &reason);
        let exception = exception_details(&reason);
        let mut store = rejected_modules.borrow_mut();
        store.remove_pending_promises_for(&specifier);
        store.set_status(&specifier, ModuleStatus::Rejected(exception));
    })?;

    helpers.set("moduleEvaluated", on_evaluated)?;
    helpers.set("moduleRejected", on_rejected)
}

fn resolve_entry_source(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    specifier: &str,
) -> Result<(String, Rc<ModuleSource>, bool), EnsureJsError> {
    if let Some(source) = registered.modules.borrow().sources.get(specifier).cloned() {
        return Ok((specifier.to_owned(), source, false));
    }
    let Some(loader) = registered.host_loader() else {
        return Err(JsError::generic(format!("module `{specifier}` is not registered")).into());
    };
    let _guard = registered.host_guard()?;
    let host = JsModuleHost::new(ctx);
    let resolved = loader.resolve_with_attributes(specifier, "", &[], &host)?;
    let canonical = resolved.specifier;
    let existed = registered.modules.borrow().sources.contains_key(&canonical);
    if let Some(preloaded) = resolved.source {
        registered
            .modules
            .borrow_mut()
            .store_source_once(&canonical, preloaded);
    }
    if let Some(stored) = registered.modules.borrow().sources.get(&canonical).cloned() {
        return Ok((canonical, stored, !existed));
    }
    let source = Rc::new(loader.load(&canonical, &host)?);
    registered
        .modules
        .borrow_mut()
        .store_loaded_source(&canonical, Rc::clone(&source));
    Ok((canonical, source, !existed))
}

fn ensure_entry_declared(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    specifier: &str,
) -> Result<(String, NonNull<qjs::JSModuleDef>), EnsureJsError> {
    if let Some(ptr) = registered.modules.borrow().declared.get(specifier).copied() {
        return Ok((specifier.to_owned(), ptr));
    }
    let (canonical, source, inserted_source) = resolve_entry_source(ctx, registered, specifier)?;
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
            Err(error.into())
        }
    }
}

pub(crate) fn precompile_module_in_ctx(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    specifier: &str,
    formatted_slot: &RefCell<Option<String>>,
) -> Result<(), RQuickJsError> {
    let source_present = registered.modules.borrow().sources.contains_key(specifier);
    if !source_present && registered.loader.borrow().is_none() {
        return Err(RQuickJsError::UnknownModule(specifier.to_owned()));
    }
    match ensure_entry_declared(ctx, registered, specifier) {
        Ok(_) => Ok(()),
        Err(EnsureJsError::Module(error)) => Err(RQuickJsError::JsException(error)),
        Err(EnsureJsError::Js(error)) => {
            Err(map_engine_error_recording(ctx, error, formatted_slot))
        }
    }
}

pub(crate) fn evaluate_module_in_ctx(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    specifier: &str,
) -> Result<(), RQuickJsError> {
    let source_present = registered.modules.borrow().sources.contains_key(specifier);
    if !source_present && registered.loader.borrow().is_none() {
        return Err(RQuickJsError::UnknownModule(specifier.to_owned()));
    }
    registered
        .modules
        .borrow_mut()
        .set_status(specifier, ModuleStatus::Pending);
    let (canonical, ptr) = match ensure_entry_declared(ctx, registered, specifier) {
        Ok(resolved) => resolved,
        Err(EnsureJsError::Module(error)) => {
            registered
                .modules
                .borrow_mut()
                .set_status(specifier, ModuleStatus::Rejected(error));
            return Ok(());
        }
        Err(EnsureJsError::Js(error)) => {
            return match map_engine_error(ctx, error) {
                RQuickJsError::JsException(exception) => {
                    registered
                        .modules
                        .borrow_mut()
                        .set_status(specifier, ModuleStatus::Rejected(exception));
                    Ok(())
                }
                other => Err(other),
            };
        }
    };
    evaluate_declared_module(ctx, &registered.modules, specifier, &canonical, ptr)
}

fn evaluate_declared_module(
    ctx: &Ctx<'_>,
    modules: &Rc<RefCell<ModuleStore>>,
    status_specifier: &str,
    graph_root: &str,
    ptr: NonNull<qjs::JSModuleDef>,
) -> Result<(), RQuickJsError> {
    let evaluated = eval_module_ptr(ctx, modules, graph_root, ptr);
    let (value, graph) = match evaluated {
        Ok(result) => result,
        Err(error) => {
            return match map_engine_error(ctx, error) {
                RQuickJsError::JsException(exception) => {
                    modules
                        .borrow_mut()
                        .set_status(status_specifier, ModuleStatus::Rejected(exception));
                    Ok(())
                }
                other => Err(other),
            };
        }
    };
    let promise = Promise::from_value(value).map_err(|error| map_engine_error(ctx, error))?;
    track_module_promise(ctx, modules, status_specifier, graph, &promise)
}

#[cfg(test)]
mod tests {
    use super::source_scan::{invalid_import_specifier_line, source_has_top_level_await};

    #[test]
    fn detects_top_level_await_inside_and_outside_functions() {
        assert!(!source_has_top_level_await("export const value = 1;"));
        assert!(!source_has_top_level_await(
            "async function run() { await fetchThing(); }"
        ));
        assert!(!source_has_top_level_await(
            "const run = async () => await load();"
        ));
        assert!(!source_has_top_level_await(
            "const run = async () =>\n  await load();"
        ));
        assert!(!source_has_top_level_await(
            "const run = async () => { await load(); };"
        ));
        assert!(!source_has_top_level_await(
            "class Loader { async load() { await ready(); } }"
        ));
        assert!(!source_has_top_level_await(
            "const loader = { async load() { await ready(); } };"
        ));
        assert!(source_has_top_level_await("await load();"));
        assert!(source_has_top_level_await("if (ready) { await load(); }"));
        assert!(source_has_top_level_await(
            "const value = `${await load()}`;"
        ));
        assert!(!source_has_top_level_await("const value = `await foo`;"));
        assert!(!source_has_top_level_await(
            "const value = `\\${await load()}`;"
        ));
        assert!(!source_has_top_level_await(
            "const value = `${`await foo`}`;"
        ));
        assert!(source_has_top_level_await(
            "const value = `${`${await load()}`}`;"
        ));
        assert!(source_has_top_level_await(
            "const value = `\\\\${await load()}`;"
        ));
        assert!(!source_has_top_level_await(
            "const value = `${async () => await load()}`;"
        ));
        assert!(source_has_top_level_await(
            "const run = async () => load()\nawait ready();"
        ));
        assert!(!source_has_top_level_await(
            "const run = async () => load()\nconst ready = true;"
        ));
    }

    #[test]
    fn finds_null_bytes_only_in_import_or_export_specifiers() {
        assert_eq!(
            invalid_import_specifier_line("// line\nimport './dep.mjs\0';"),
            Some(2)
        );
        assert_eq!(
            invalid_import_specifier_line("// line\nimport './dep.mjs\\u0000';"),
            Some(2)
        );
        assert_eq!(
            invalid_import_specifier_line("export * from './dep.mjs\\x00';"),
            Some(1)
        );
        assert_eq!(
            invalid_import_specifier_line("import './dep.mjs\\0';"),
            Some(1)
        );
        assert_eq!(
            invalid_import_specifier_line("import {\n  value\n} from './dep.mjs\\u{0}';"),
            Some(3)
        );
        assert_eq!(
            invalid_import_specifier_line(
                "import{fileURLToPath as Ii}from'node:url';const re=/[^\\x00-\\x7f]/;"
            ),
            None
        );
        assert_eq!(
            invalid_import_specifier_line("const s = '\\0SLASH'; import 'node:url';"),
            None
        );
    }
}
