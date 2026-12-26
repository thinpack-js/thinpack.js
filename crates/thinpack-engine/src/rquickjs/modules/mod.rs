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
use super::core::{
    BytecodeKind, WeakPromiseHookController, bytecode_cache_path, deserialize_bytecode_raw,
    open_cached_bytecode, write_cached_bytecode,
};
use super::error::{
    RQuickJsError, exception_details, map_engine_error, map_engine_error_recording,
};
use crate::error::JsError;
use crate::js_lexer::{Lexer, TokenKind};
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
    /// Specifiers currently inside `JS_ReadObject` (`JS_ReadModule`).
    active_read_modules: Vec<String>,
    /// Nesting depth of compile-only `JS_Eval` calls started while
    /// `active_read_modules` is non-empty.
    eval_under_read_module_depth: usize,
    /// Set when an uncached `JS_Eval` dependency cycles back to a half-decoded
    /// `JS_ReadModule` ancestor so the outermost `JS_ReadModule` falls back to
    /// `JS_Eval` before `QuickJS` traverses uninitialized `req_module_entries`.
    read_module_cycle_fallback: bool,
    /// Set when a dependency failed to resolve or load during an active
    /// `JS_ReadModule`, distinguishing real loader/syntax errors from corrupt
    /// `.qbc` files.
    read_module_dep_error: bool,
    /// When `true` (used by `--warm-cache`), bypasses host-provided in-memory
    /// precompiled bytecode (`ModuleLoader::load_bytecode`) so ES modules write
    /// `.qbc` files to the configured on-disk bytecode cache.
    pub(crate) skip_embedded_bytecode: bool,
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

    fn should_abort_read_module_cycle(&self, specifier: &str) -> bool {
        self.eval_under_read_module_depth > 0
            && self
                .active_read_modules
                .iter()
                .any(|active| active == specifier)
    }

    const fn mark_read_module_dep_error(&mut self) {
        if !self.active_read_modules.is_empty() && !self.read_module_cycle_fallback {
            self.read_module_dep_error = true;
        }
    }
}

struct ActiveReadModuleGuard {
    modules: Rc<RefCell<ModuleStore>>,
}

impl ActiveReadModuleGuard {
    fn enter(modules: &Rc<RefCell<ModuleStore>>, name: &str) -> Self {
        modules
            .borrow_mut()
            .active_read_modules
            .push(name.to_owned());
        Self {
            modules: Rc::clone(modules),
        }
    }
}

impl Drop for ActiveReadModuleGuard {
    fn drop(&mut self) {
        self.modules.borrow_mut().active_read_modules.pop();
    }
}

struct EvalUnderReadModuleGuard {
    modules: Option<Rc<RefCell<ModuleStore>>>,
}

impl EvalUnderReadModuleGuard {
    fn enter(modules: &Rc<RefCell<ModuleStore>>) -> Self {
        let mut store = modules.borrow_mut();
        if store.active_read_modules.is_empty() {
            Self { modules: None }
        } else {
            store.eval_under_read_module_depth += 1;
            drop(store);
            Self {
                modules: Some(Rc::clone(modules)),
            }
        }
    }
}

impl Drop for EvalUnderReadModuleGuard {
    fn drop(&mut self) {
        if let Some(modules) = &self.modules {
            let mut store = modules.borrow_mut();
            store.eval_under_read_module_depth =
                store.eval_under_read_module_depth.saturating_sub(1);
        }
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

impl RegisteredModules {
    fn resolve_inner<'js>(
        &self,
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
                if modules.should_abort_read_module_cycle(&specifier) {
                    modules.read_module_cycle_fallback = true;
                    return Err(rquickjs::Error::new_resolving_message(
                        base,
                        name,
                        "restarting cached module cycle",
                    ));
                }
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
        {
            let mut modules = self.modules.borrow_mut();
            if modules.should_abort_read_module_cycle(&resolved.specifier) {
                modules.read_module_cycle_fallback = true;
                return Err(rquickjs::Error::new_resolving_message(
                    base,
                    name,
                    "restarting cached module cycle",
                ));
            }
            if let Some(source) = resolved.source {
                modules.store_source_once(&resolved.specifier, source);
            }
            modules.record_dependency(base, &resolved.specifier, name);
        }
        Ok(resolved.specifier)
    }

    fn load_inner<'js>(
        &self,
        ctx: &Ctx<'js>,
        name: &str,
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

impl Resolver for RegisteredModules {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        let result = self.resolve_inner(ctx, base, name, attributes);
        if result.is_err() {
            self.modules.borrow_mut().mark_read_module_dep_error();
        }
        result
    }
}

impl Loader for RegisteredModules {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let result = self.load_inner(ctx, name);
        if result.is_err() {
            self.modules.borrow_mut().mark_read_module_dep_error();
        }
        result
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
        ModuleFormat::JavaScript => declare_module_ptr(ctx, name, &source.code, registered, true),
        ModuleFormat::Json => {
            let declaration = json_module_source(&source.code);
            declare_module_ptr(ctx, name, &declaration, registered, false)
        }
    }
}

/// Returns `true` when `source` contains a top-level static `with { ... }`
/// import-attributes clause.
///
/// `QuickJS-NG`'s `JS_WriteModule` omits `rme->attributes` and `JS_ReadModule`
/// resets them to `undefined`, so modules using static import attributes must
/// bypass bytecode caching.
fn has_static_import_attributes(source: &str) -> bool {
    if !source.contains("with") {
        return false;
    }
    let mut lexer = Lexer::new(source);
    let mut depth = 0_i32;
    let mut after_top_level_string = false;
    let mut after_with = false;
    while let Some(token) = lexer.next_token() {
        let text = &source[token.start..token.end];
        if depth == 0 && after_with {
            if token.kind == TokenKind::Punct && text == "{" {
                return true;
            }
            after_with = false;
        }
        match token.kind {
            TokenKind::Punct => {
                after_top_level_string = false;
                match text {
                    "{" | "(" | "[" => depth += 1,
                    "}" | ")" | "]" if depth > 0 => depth -= 1,
                    _ => {}
                }
            }
            TokenKind::String => {
                after_top_level_string = depth == 0;
            }
            TokenKind::Word => {
                if depth == 0 && after_top_level_string && text == "with" {
                    after_with = true;
                }
                after_top_level_string = false;
            }
            TokenKind::Number | TokenKind::Regex | TokenKind::Template => {
                after_top_level_string = false;
            }
        }
    }
    false
}

fn finish_declared_module(
    ctx: &Ctx<'_>,
    name: &str,
    value: qjs::JSValue,
    registered: &RegisteredModules,
) -> rquickjs::Result<NonNull<qjs::JSModuleDef>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    // SAFETY: `JS_VALUE_GET_PTR` reads the pointer payload of a module-tagged value.
    let ptr = (tag == qjs::JS_TAG_MODULE)
        .then(|| unsafe { qjs::JS_VALUE_GET_PTR(value) }.cast::<qjs::JSModuleDef>());
    // SAFETY: the compile/read result owns a reference to the module value; the module
    // definition itself stays owned by the context's loaded module list.
    unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
    let ptr = ptr.ok_or(rquickjs::Error::Unknown)?;
    let ptr = NonNull::new(ptr).ok_or(rquickjs::Error::Unknown)?;
    populate_import_meta(ctx, name, ptr, registered)?;
    Ok(ptr)
}

fn try_declare_module_bytecode(
    ctx: &Ctx<'_>,
    name: &str,
    bytes: &[u8],
    registered: &RegisteredModules,
    on_hit: impl FnOnce(),
) -> rquickjs::Result<(Option<NonNull<qjs::JSModuleDef>>, bool)> {
    let read_result = {
        let _guard = ActiveReadModuleGuard::enter(&registered.modules, name);
        deserialize_bytecode_raw(ctx, bytes, BytecodeKind::Module)
    };
    match read_result {
        Ok(Some(value)) => {
            {
                let mut store = registered.modules.borrow_mut();
                if store.active_read_modules.is_empty() {
                    store.read_module_cycle_fallback = false;
                    store.read_module_dep_error = false;
                }
            }
            on_hit();
            finish_declared_module(ctx, name, value, registered).map(|ptr| (Some(ptr), false))
        }
        Ok(None) => {
            let mut store = registered.modules.borrow_mut();
            if store.active_read_modules.is_empty() {
                store.read_module_cycle_fallback = false;
                store.read_module_dep_error = false;
            }
            Ok((None, false))
        }
        Err(()) => {
            let (cycle_fallback, dep_error, nested) = {
                let mut store = registered.modules.borrow_mut();
                let nested = !store.active_read_modules.is_empty();
                let cycle = store.read_module_cycle_fallback;
                let dep = store.read_module_dep_error;
                if !nested {
                    store.read_module_cycle_fallback = false;
                    store.read_module_dep_error = false;
                }
                (cycle, dep, nested)
            };
            if cycle_fallback {
                if nested {
                    return Err(rquickjs::Error::Exception);
                }
                let _ = ctx.catch();
                Ok((None, true))
            } else if dep_error {
                Err(rquickjs::Error::Exception)
            } else {
                // Corrupt or incompatible bytecode failed before resolving
                // dependencies; discard the exception and recompile from source.
                let _ = ctx.catch();
                Ok((None, false))
            }
        }
    }
}

fn declare_module_ptr(
    ctx: &Ctx<'_>,
    name: &str,
    source: &str,
    registered: &RegisteredModules,
    allow_embedded_bytecode: bool,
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

    let can_use_bytecode = !has_static_import_attributes(source);
    // Prefer in-memory precompiled bytecode from the host loader (e.g., packed
    // VFS payload) before ever touching the on-disk `.qbc` cache, unless disk
    // cache warming explicitly opted out.
    let use_embedded_bytecode = can_use_bytecode
        && allow_embedded_bytecode
        && !registered.modules.borrow().skip_embedded_bytecode;
    let mut skip_cache_write = if use_embedded_bytecode
        && let Some(loader) = registered.host_loader()
        && let Some(bytes) = loader.load_bytecode(name)
    {
        let (declared, cycle_fallback) =
            try_declare_module_bytecode(ctx, name, &bytes, registered, || {})?;
        if let Some(ptr) = declared {
            return Ok(ptr);
        }
        cycle_fallback
    } else {
        false
    };

    let cache_path = can_use_bytecode
        .then(|| bytecode_cache_path(ctx, BytecodeKind::Module, name, source))
        .flatten();
    if !skip_cache_write
        && let Some(path) = cache_path.as_deref()
        && let Some(cached) = open_cached_bytecode(path)
    {
        let (declared, cycle_fallback) =
            try_declare_module_bytecode(ctx, name, cached.bytes(), registered, || {
                cached.refresh_mtime(path);
            })?;
        if let Some(ptr) = declared {
            return Ok(ptr);
        }
        skip_cache_write |= cycle_fallback;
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
    let value = {
        let _eval_guard = EvalUnderReadModuleGuard::enter(&registered.modules);
        with_nul_terminated_source(source, |bytes| {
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
        })
    };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    if tag == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    if tag == qjs::JS_TAG_MODULE
        && !skip_cache_write
        && let Some(path) = cache_path.as_deref()
    {
        write_cached_bytecode(ctx_ptr, path, value);
    }
    finish_declared_module(ctx, name, value, registered)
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
    {
        let mut store = registered.modules.borrow_mut();
        if store.main_module.as_deref() == Some(specifier) && canonical != specifier {
            store.main_module = Some(canonical.clone());
        }
    }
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
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::{Mutex, MutexGuard};

    use thinpack_secure_fs::prepare_private_directory;

    use super::has_static_import_attributes;
    use super::source_scan::{invalid_import_specifier_line, source_has_top_level_await};
    use crate::{
        JsError, ModuleHost, ModuleLoader, ModuleSource, ModuleStatus, OpValue, ResolvedModule,
        RuntimeCore, set_bytecode_cache_dir,
    };

    static BC_CACHE_LOCK: Mutex<()> = Mutex::new(());

    struct ScopedBytecodeCache {
        _lock: MutexGuard<'static, ()>,
        dir: PathBuf,
    }

    impl ScopedBytecodeCache {
        fn new(label: &str) -> Self {
            let lock = BC_CACHE_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut rand = [0_u8; 8];
            getrandom::fill(&mut rand).expect("random bytes");
            let suffix = u64::from_le_bytes(rand);
            let dir = std::env::temp_dir().join(format!("thinpack-esm-bc-{label}-{suffix:016x}"));
            prepare_private_directory(&dir, true).expect("create private temp dir");
            set_bytecode_cache_dir(Some(dir.clone()));
            Self { _lock: lock, dir }
        }

        /// Computes the expected `.qbc` path inside this scoped cache directory
        /// for an ES module `(specifier, source)` pair. Scoping assertions to
        /// test-owned paths keeps tests immune to sibling test threads writing
        /// unrelated bytecode files while the process-global cache dir is set.
        fn module_qbc_path(&self, specifier: &str, source: &str) -> PathBuf {
            let runtime = rquickjs::Runtime::new().expect("runtime");
            let context = rquickjs::Context::full(&runtime).expect("context");
            let path = context.with(|ctx| {
                super::bytecode_cache_path(&ctx, super::BytecodeKind::Module, specifier, source)
                    .expect("module bytecode cache path")
            });
            assert_eq!(
                path.parent(),
                Some(self.dir.as_path()),
                "expected bytecode cache path under scoped cache dir"
            );
            path
        }
    }

    impl Drop for ScopedBytecodeCache {
        fn drop(&mut self) {
            set_bytecode_cache_dir(None);
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    struct MapModuleLoader {
        modules: HashMap<String, ModuleSource>,
        resolve_calls: Rc<Cell<usize>>,
        load_calls: Rc<Cell<usize>>,
    }

    impl MapModuleLoader {
        fn new(
            entries: impl IntoIterator<Item = (&'static str, ModuleSource)>,
        ) -> (Self, Rc<Cell<usize>>, Rc<Cell<usize>>) {
            let resolve_calls = Rc::new(Cell::new(0));
            let load_calls = Rc::new(Cell::new(0));
            let modules = entries
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect();
            (
                Self {
                    modules,
                    resolve_calls: Rc::clone(&resolve_calls),
                    load_calls: Rc::clone(&load_calls),
                },
                resolve_calls,
                load_calls,
            )
        }
    }

    impl ModuleLoader for MapModuleLoader {
        fn resolve(
            &self,
            specifier: &str,
            referrer: &str,
            _host: &dyn ModuleHost,
        ) -> Result<ResolvedModule, JsError> {
            self.resolve_calls.set(self.resolve_calls.get() + 1);
            let resolved = super::import_meta::resolve_specifier(referrer, specifier)
                .ok_or_else(|| JsError::generic("invalid specifier"))?;
            if !self.modules.contains_key(&resolved) {
                return Err(JsError::new(
                    "Error",
                    format!("ERR_MODULE_NOT_FOUND: {resolved}"),
                ));
            }
            Ok(ResolvedModule::new(resolved))
        }

        fn resolve_with_attributes(
            &self,
            specifier: &str,
            referrer: &str,
            attributes: &[(String, String)],
            host: &dyn ModuleHost,
        ) -> Result<ResolvedModule, JsError> {
            let resolved = self.resolve(specifier, referrer, host)?;
            if std::path::Path::new(&resolved.specifier)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                && !attributes.iter().any(|(k, v)| k == "type" && v == "json")
            {
                return Err(JsError::new(
                    "TypeError",
                    format!("ERR_IMPORT_ATTRIBUTE_MISSING: {}", resolved.specifier),
                ));
            }
            Ok(resolved)
        }

        fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
            self.load_calls.set(self.load_calls.get() + 1);
            self.modules
                .get(specifier)
                .cloned()
                .ok_or_else(|| JsError::new("Error", format!("ERR_MODULE_NOT_FOUND: {specifier}")))
        }
    }

    fn eval_module_and_read_global(
        entries: Vec<(&'static str, ModuleSource)>,
        entry: &str,
        global_expr: &str,
    ) -> (String, usize, usize) {
        let mut core = RuntimeCore::new().expect("runtime");
        let (loader, resolve_calls, load_calls) = MapModuleLoader::new(entries);
        core.set_module_loader(Rc::new(loader))
            .expect("set module loader");
        core.set_main_module(entry).expect("set main");
        let id = core
            .evaluate_host_module(entry)
            .expect("evaluate host module");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("tokio runtime");
        rt.block_on(core.run_until_idle()).expect("run until idle");
        assert_eq!(
            core.module_status(id).expect("status"),
            ModuleStatus::Evaluated
        );
        let value = match core.evaluate(global_expr).expect("read global") {
            OpValue::Text(text) => text,
            other => panic!("expected text, got {other:?}"),
        };
        (value, resolve_calls.get(), load_calls.get())
    }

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

    #[test]
    fn detects_static_import_attributes() {
        assert!(has_static_import_attributes(
            "import data from './data.json' with { type: 'json' };"
        ));
        assert!(has_static_import_attributes(
            "import './data.json' with { type: 'json' };"
        ));
        assert!(has_static_import_attributes(
            "export * from './data.json' with { type: 'json' };"
        ));
        assert!(has_static_import_attributes(
            "export { default } from './data.json' /* note */ with /* note */ { type: 'json' };"
        ));
        assert!(!has_static_import_attributes(
            "import x from './dep.mjs'; export const y = x;"
        ));
        assert!(!has_static_import_attributes(
            "const d = await import('./data.json', { with: { type: 'json' } });"
        ));
        assert!(!has_static_import_attributes(
            "const text = \"import x from './a.json' with { type: 'json' }\"; // with {}"
        ));
    }

    #[test]
    fn cached_esm_handles_partial_cache_circular_imports_without_crashing() {
        let cache = ScopedBytecodeCache::new("partial-cycle");
        let make_entries = || {
            vec![
                (
                    "file:///cycle/a.mjs",
                    ModuleSource::javascript(
                        "import { fromB } from './b.mjs';\n\
                         import { fromC } from './c.mjs';\n\
                         export const fromA = 'A';\n\
                         globalThis.__cycleResult = `${fromB()}|${fromC}|${import.meta.main}|${import.meta.url}`;\n",
                    ),
                ),
                (
                    "file:///cycle/b.mjs",
                    ModuleSource::javascript(
                        "import { fromA } from './a.mjs';\n\
                         export function fromB() { return `B:${fromA}:${import.meta.main}`; }\n",
                    ),
                ),
                (
                    "file:///cycle/c.mjs",
                    ModuleSource::javascript("export const fromC = 'C';\n"),
                ),
            ]
        };

        let entries = make_entries();
        let a_qbc = cache.module_qbc_path(entries[0].0, &entries[0].1.code);
        let b_qbc = cache.module_qbc_path(entries[1].0, &entries[1].1.code);
        let c_qbc = cache.module_qbc_path(entries[2].0, &entries[2].1.code);

        // Run 1: populate `.qbc` files for A, B, and C.
        let (first, _, _) =
            eval_module_and_read_global(entries, "file:///cycle/a.mjs", "globalThis.__cycleResult");
        assert_eq!(first, "B:A:false|C|true|file:///cycle/a.mjs");
        for (specifier, path) in [
            ("file:///cycle/a.mjs", &a_qbc),
            ("file:///cycle/b.mjs", &b_qbc),
            ("file:///cycle/c.mjs", &c_qbc),
        ] {
            assert!(
                path.exists(),
                "expected .qbc file for {specifier} at {}",
                path.display()
            );
        }

        // Run 2: full cache hit across the circular graph.
        let (second, _, _) = eval_module_and_read_global(
            make_entries(),
            "file:///cycle/a.mjs",
            "globalThis.__cycleResult",
        );
        assert_eq!(second, first);

        // Delete ONLY B's `.qbc` so A (with 2 static imports) and C hit cache while
        // B must compile via `JS_Eval` and cycles back to half-decoded `m_A`.
        // Without the `active_read_modules` cycle guard, QuickJS-NG crashes with
        // SIGSEGV on `JS_ATOM_NULL` in `js_resolve_module(m_A)`.
        assert!(
            b_qbc.exists(),
            "expected B's .qbc file at {}",
            b_qbc.display()
        );
        fs::remove_file(&b_qbc).expect("remove B's .qbc");

        let (partial, _, _) = eval_module_and_read_global(
            make_entries(),
            "file:///cycle/a.mjs",
            "globalThis.__cycleResult",
        );
        assert_eq!(partial, first);
        assert!(
            b_qbc.exists(),
            "B's .qbc should be repopulated after fallback"
        );

        // Corrupt B's `.qbc` while A and C remain cached; must recover without crashing and heal B.
        fs::write(&b_qbc, b"corrupt-cycle-module-bytecode").expect("corrupt B's .qbc");
        let (healed, _, _) = eval_module_and_read_global(
            make_entries(),
            "file:///cycle/a.mjs",
            "globalThis.__cycleResult",
        );
        assert_eq!(healed, first);
        assert_ne!(
            fs::read(&b_qbc).expect("read healed B"),
            b"corrupt-cycle-module-bytecode"
        );
    }

    #[test]
    fn cached_esm_with_import_attribute_dep_in_cycle_preserves_attributes() {
        let _cache = ScopedBytecodeCache::new("attr-cycle");
        let make_entries = || {
            vec![
                (
                    "file:///attr/a.mjs",
                    ModuleSource::javascript(
                        "import { fromB } from './b.mjs';\n\
                         import { fromC } from './c.mjs';\n\
                         export const tag = 'A';\n\
                         globalThis.__attrOut = `${fromB()}|${fromC}`;\n",
                    ),
                ),
                (
                    "file:///attr/b.mjs",
                    ModuleSource::javascript(
                        "import cfg from './cfg.json' with { type: 'json' };\n\
                         import { tag } from './a.mjs';\n\
                         export function fromB() { return `${cfg.name}:${tag}`; }\n",
                    ),
                ),
                (
                    "file:///attr/c.mjs",
                    ModuleSource::javascript("export const fromC = 'C';\n"),
                ),
                (
                    "file:///attr/cfg.json",
                    ModuleSource::json(r#"{"name":"json-ok"}"#),
                ),
            ]
        };

        for run in 1..=2 {
            let (out, _, _) = eval_module_and_read_global(
                make_entries(),
                "file:///attr/a.mjs",
                "globalThis.__attrOut",
            );
            assert_eq!(out, "json-ok:A|C", "run {run} failed");
        }
    }

    #[test]
    fn cached_esm_missing_dependency_propagates_without_redundant_resolve() {
        let cache = ScopedBytecodeCache::new("missing-dep");
        let present = vec![
            (
                "file:///miss/a.mjs",
                ModuleSource::javascript("import { x } from './dep.mjs'; export const y = x;\n"),
            ),
            (
                "file:///miss/dep.mjs",
                ModuleSource::javascript("export const x = 7;\n"),
            ),
        ];
        let expected_qbc = present
            .iter()
            .map(|(specifier, source)| (*specifier, cache.module_qbc_path(specifier, &source.code)))
            .collect::<Vec<_>>();
        // Populate A's `.qbc` while `./dep.mjs` exists.
        let mut warm_core = RuntimeCore::new().expect("runtime");
        let (warm_loader, _, _) = MapModuleLoader::new(present);
        warm_core
            .set_module_loader(Rc::new(warm_loader))
            .expect("loader");
        warm_core
            .precompile_host_module("file:///miss/a.mjs")
            .expect("precompile A");
        for (specifier, path) in &expected_qbc {
            assert!(
                path.exists(),
                "expected .qbc file for {specifier} at {}",
                path.display()
            );
        }

        // Now load cached A when `./dep.mjs` is missing: must fail once without
        // falling back and resolving `./dep.mjs` a second time.
        let mut core = RuntimeCore::new().expect("runtime");
        let (loader, resolve_calls, _) = MapModuleLoader::new(vec![(
            "file:///miss/a.mjs",
            ModuleSource::javascript("import { x } from './dep.mjs'; export const y = x;\n"),
        )]);
        core.set_module_loader(Rc::new(loader)).expect("loader");
        let err = core
            .precompile_host_module("file:///miss/a.mjs")
            .expect_err("missing dep must fail");
        assert!(
            err.to_string().contains("ERR_MODULE_NOT_FOUND"),
            "unexpected error: {err}"
        );
        // 1 resolve call for entry `file:///miss/a.mjs` + 1 for `./dep.mjs` = 2 total.
        assert_eq!(resolve_calls.get(), 2);
    }

    struct InMemoryBytecodeLoader {
        modules: HashMap<String, ModuleSource>,
        bytecode: HashMap<String, Vec<u8>>,
        bc_lookups: Rc<Cell<usize>>,
    }

    impl ModuleLoader for InMemoryBytecodeLoader {
        fn resolve(
            &self,
            specifier: &str,
            referrer: &str,
            _host: &dyn ModuleHost,
        ) -> Result<ResolvedModule, JsError> {
            let resolved = super::import_meta::resolve_specifier(referrer, specifier)
                .ok_or_else(|| JsError::generic("invalid specifier"))?;
            if !self.modules.contains_key(&resolved) {
                return Err(JsError::new(
                    "Error",
                    format!("ERR_MODULE_NOT_FOUND: {resolved}"),
                ));
            }
            Ok(ResolvedModule::new(resolved))
        }

        fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
            self.modules
                .get(specifier)
                .cloned()
                .ok_or_else(|| JsError::new("Error", format!("missing {specifier}")))
        }

        fn load_bytecode(&self, specifier: &str) -> Option<std::borrow::Cow<'_, [u8]>> {
            self.bc_lookups.set(self.bc_lookups.get() + 1);
            self.bytecode
                .get(specifier)
                .map(|bytes| std::borrow::Cow::Borrowed(bytes.as_slice()))
        }
    }

    const unsafe extern "C" fn test_stub_init(
        _ctx: *mut rquickjs::qjs::JSContext,
        _m: *mut rquickjs::qjs::JSModuleDef,
    ) -> std::ffi::c_int {
        0
    }

    unsafe extern "C" fn test_stub_normalize(
        ctx: *mut rquickjs::qjs::JSContext,
        _base: *const std::ffi::c_char,
        _name: *const std::ffi::c_char,
        _opaque: *mut std::ffi::c_void,
    ) -> *mut std::ffi::c_char {
        // SAFETY: live QuickJS context; QuickJS frees the returned string.
        unsafe { rquickjs::qjs::js_strdup(ctx, c"__test_stub__".as_ptr()) }
    }

    unsafe extern "C" fn test_stub_loader(
        ctx: *mut rquickjs::qjs::JSContext,
        name: *const std::ffi::c_char,
        _opaque: *mut std::ffi::c_void,
    ) -> *mut rquickjs::qjs::JSModuleDef {
        // SAFETY: live QuickJS context and NUL-terminated module name.
        unsafe { rquickjs::qjs::JS_NewCModule(ctx, name, Some(test_stub_init)) }
    }

    fn compile_test_module_bytecode(name: &str, src: &str) -> Vec<u8> {
        let rt = rquickjs::Runtime::new().expect("rt");
        let ctx = rquickjs::Context::full(&rt).expect("ctx");
        ctx.with(|ctx| {
            // SAFETY: live context; install stateless stub loader for compile-only imports.
            unsafe {
                let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
                rquickjs::qjs::JS_SetModuleLoaderFunc(
                    rt,
                    Some(test_stub_normalize),
                    Some(test_stub_loader),
                    std::ptr::null_mut(),
                );
            }
            let c_name = std::ffi::CString::new(name).expect("cstr");
            let flags = i32::try_from(
                rquickjs::qjs::JS_EVAL_TYPE_MODULE
                    | rquickjs::qjs::JS_EVAL_FLAG_STRICT
                    | rquickjs::qjs::JS_EVAL_FLAG_COMPILE_ONLY,
            )
            .unwrap();
            let mut nul = src.as_bytes().to_vec();
            nul.push(0);
            // SAFETY: live QuickJS context and NUL-terminated buffers.
            let val = unsafe {
                rquickjs::qjs::JS_Eval(
                    ctx.as_raw().as_ptr(),
                    nul.as_ptr().cast(),
                    src.len() as _,
                    c_name.as_ptr(),
                    flags,
                )
            };
            let mut size = 0_u64;
            // SAFETY: live context and compiled module value.
            let ptr = unsafe {
                rquickjs::qjs::JS_WriteObject(
                    ctx.as_raw().as_ptr(),
                    &raw mut size,
                    val,
                    i32::try_from(rquickjs::qjs::JS_WRITE_OBJ_BYTECODE).unwrap(),
                )
            };
            assert!(!ptr.is_null());
            // SAFETY: `ptr` holds `size` bytes until freed below.
            let bytes =
                unsafe { std::slice::from_raw_parts(ptr, usize::try_from(size).unwrap()) }.to_vec();
            // SAFETY: release owned QuickJS allocations once.
            unsafe {
                rquickjs::qjs::js_free(ctx.as_raw().as_ptr(), ptr.cast());
                rquickjs::qjs::JS_FreeValue(ctx.as_raw().as_ptr(), val);
            }
            bytes
        })
    }

    #[test]
    fn in_memory_precompiled_esm_bytecode_loads_without_disk_cache_and_recovers_on_corruption() {
        let src_a = "import { b } from './b.mjs'; globalThis.__memRes = `a:${b}`;\n";
        let src_b = "export const b = 42;\n";
        let bc_a = compile_test_module_bytecode("file:///mem/a.mjs", src_a);
        let bc_b = compile_test_module_bytecode("file:///mem/b.mjs", src_b);

        // Even with a disk cache directory configured, in-memory precompiled
        // bytecode must satisfy both modules without writing `.qbc` files for them.
        {
            let cache = ScopedBytecodeCache::new("in-memory-hit");
            let a_qbc = cache.module_qbc_path("file:///mem/a.mjs", src_a);
            let b_qbc = cache.module_qbc_path("file:///mem/b.mjs", src_b);
            let lookups = Rc::new(Cell::new(0));
            let loader = InMemoryBytecodeLoader {
                modules: HashMap::from([
                    (
                        "file:///mem/a.mjs".to_owned(),
                        ModuleSource::javascript(src_a),
                    ),
                    (
                        "file:///mem/b.mjs".to_owned(),
                        ModuleSource::javascript(src_b),
                    ),
                ]),
                bytecode: HashMap::from([
                    ("file:///mem/a.mjs".to_owned(), bc_a),
                    ("file:///mem/b.mjs".to_owned(), bc_b),
                ]),
                bc_lookups: Rc::clone(&lookups),
            };
            let mut core = RuntimeCore::new().expect("runtime");
            core.set_module_loader(Rc::new(loader)).expect("loader");
            assert!(
                !a_qbc.exists(),
                "unexpected pre-existing .qbc for file:///mem/a.mjs at {}",
                a_qbc.display()
            );
            assert!(
                !b_qbc.exists(),
                "unexpected pre-existing .qbc for file:///mem/b.mjs at {}",
                b_qbc.display()
            );
            let id = core
                .evaluate_host_module("file:///mem/a.mjs")
                .expect("eval entry");
            assert_eq!(core.module_status(id).unwrap(), ModuleStatus::Evaluated);
            assert!(
                !a_qbc.exists(),
                "expected no disk .qbc file for file:///mem/a.mjs at {}",
                a_qbc.display()
            );
            assert!(
                !b_qbc.exists(),
                "expected no disk .qbc file for file:///mem/b.mjs at {}",
                b_qbc.display()
            );
            assert_eq!(
                core.evaluate("globalThis.__memRes").unwrap(),
                OpValue::Text("a:42".to_owned())
            );
            assert_eq!(lookups.get(), 2);
        }

        let _lock = BC_CACHE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_bytecode_cache_dir(None);
        let loader_corrupt = InMemoryBytecodeLoader {
            modules: HashMap::from([
                (
                    "file:///mem/a.mjs".to_owned(),
                    ModuleSource::javascript(src_a),
                ),
                (
                    "file:///mem/b.mjs".to_owned(),
                    ModuleSource::javascript(src_b),
                ),
            ]),
            bytecode: HashMap::from([
                ("file:///mem/a.mjs".to_owned(), b"corrupt-bc".to_vec()),
                (
                    "file:///mem/b.mjs".to_owned(),
                    vec![29, 0xff, 0xff, 0xff, 0xff, 0x00, 0x01],
                ),
            ]),
            bc_lookups: Rc::new(Cell::new(0)),
        };
        let mut core2 = RuntimeCore::new().expect("runtime");
        core2
            .set_module_loader(Rc::new(loader_corrupt))
            .expect("loader");
        let id2 = core2
            .evaluate_host_module("file:///mem/a.mjs")
            .expect("eval corrupt fallback");
        assert_eq!(core2.module_status(id2).unwrap(), ModuleStatus::Evaluated);
        assert_eq!(
            core2.evaluate("globalThis.__memRes").unwrap(),
            OpValue::Text("a:42".to_owned())
        );
    }

    #[test]
    fn disabling_embedded_bytecode_preference_writes_disk_qbc_cache() {
        let src_a = "import { b } from './b.mjs'; export const out = `a:${b}`;\n";
        let src_b = "export const b = 42;\n";
        let bc_a = compile_test_module_bytecode("file:///warm/a.mjs", src_a);
        let bc_b = compile_test_module_bytecode("file:///warm/b.mjs", src_b);

        let cache = ScopedBytecodeCache::new("warm-bypass-embedded");
        let a_qbc = cache.module_qbc_path("file:///warm/a.mjs", src_a);
        let b_qbc = cache.module_qbc_path("file:///warm/b.mjs", src_b);
        let lookups = Rc::new(Cell::new(0));
        let loader = InMemoryBytecodeLoader {
            modules: HashMap::from([
                (
                    "file:///warm/a.mjs".to_owned(),
                    ModuleSource::javascript(src_a),
                ),
                (
                    "file:///warm/b.mjs".to_owned(),
                    ModuleSource::javascript(src_b),
                ),
            ]),
            bytecode: HashMap::from([
                ("file:///warm/a.mjs".to_owned(), bc_a),
                ("file:///warm/b.mjs".to_owned(), bc_b),
            ]),
            bc_lookups: Rc::clone(&lookups),
        };
        let mut core = RuntimeCore::new().expect("warm runtime");
        core.set_module_loader(Rc::new(loader))
            .expect("warm loader");
        core.set_prefer_embedded_bytecode(false);
        assert!(
            !a_qbc.exists(),
            "unexpected pre-existing .qbc for file:///warm/a.mjs at {}",
            a_qbc.display()
        );
        assert!(
            !b_qbc.exists(),
            "unexpected pre-existing .qbc for file:///warm/b.mjs at {}",
            b_qbc.display()
        );
        core.precompile_host_module("file:///warm/a.mjs")
            .expect("warm precompile");
        assert!(
            a_qbc.exists(),
            "expected disk .qbc file for file:///warm/a.mjs at {}",
            a_qbc.display()
        );
        assert!(
            b_qbc.exists(),
            "expected disk .qbc file for file:///warm/b.mjs at {}",
            b_qbc.display()
        );
        assert_eq!(lookups.get(), 0);
    }
}
