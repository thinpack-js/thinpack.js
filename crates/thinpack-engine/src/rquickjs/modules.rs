use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::rc::Rc;

use percent_encoding::percent_decode_str;
use rquickjs::function::This;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::promise::PromiseState;
use rquickjs::{Coerced, Ctx, Exception, Function, Module, Persistent, Promise, Value, qjs};
use rustc_hash::{FxHashMap, FxHashSet};
use url::Url;

use super::convert::{engine_helpers, error_property_arguments};
use super::core::WeakPromiseHookController;
use super::error::{RQuickJsError, exception_details, map_engine_error, owns_string_property};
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
        let stack = format!("    at {referrer}:{line}:1\n");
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
        let host = JsModuleHost { ctx };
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
            let host = JsModuleHost { ctx };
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

fn may_contain_nul_escape(bytes: &[u8]) -> bool {
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            0 => return true,
            b'\\' => match bytes.get(index + 1) {
                Some(b'0') => return true,
                Some(b'x') => {
                    if bytes[index + 2..].starts_with(b"00") {
                        return true;
                    }
                }
                Some(b'u') => {
                    let rest = &bytes[index + 2..];
                    if rest.starts_with(b"0000")
                        || rest.strip_prefix(b"{").is_some_and(|inner| {
                            let zeros = inner.iter().take_while(|&&byte| byte == b'0').count();
                            zeros > 0 && inner.get(zeros) == Some(&b'}')
                        })
                    {
                        return true;
                    }
                }
                _ => {}
            },
            _ => {}
        }
        index += 1;
    }
    false
}

/// Compiles a module source in `ctx` and registers it in `QuickJS`'s loaded module list.
fn invalid_import_specifier_line(source: &str) -> Option<usize> {
    // Most sources contain none of the null-byte spellings; avoid lexing them.
    if !may_contain_nul_escape(source.as_bytes()) {
        return None;
    }
    let mut lexer = ModuleLexer::new(source);
    let mut previous_word = None;
    while let Some(token) = lexer.next_token() {
        match token.kind {
            LexKind::Word => previous_word = Some(&source[token.start..token.end]),
            LexKind::String => {
                let literal = &source[token.start..token.end];
                if matches!(previous_word, Some("import" | "from"))
                    && string_literal_contains_nul(literal)
                {
                    let line = source[..token.start]
                        .bytes()
                        .filter(|&byte| byte == b'\n')
                        .count()
                        + 1;
                    return Some(line);
                }
                previous_word = None;
            }
            LexKind::Punct | LexKind::Other => previous_word = None,
        }
    }
    None
}

/// Decodes enough of a string literal to detect a NUL code point, including
/// raw NUL bytes and the `\0`, `\x00`, `\u0000`, and `\u{0}` escapes.
fn string_literal_contains_nul(literal: &str) -> bool {
    let bytes = literal.as_bytes();
    let Some(&quote) = bytes.first() else {
        return false;
    };
    let mut index = 1;
    while index + 1 < bytes.len() {
        let byte = bytes[index];
        if byte == quote {
            return false;
        }
        if byte != b'\\' {
            if byte == 0 {
                return true;
            }
            index += 1;
            continue;
        }
        index += 1;
        let Some(&escaped) = bytes.get(index) else {
            return false;
        };
        match escaped {
            b'0' => {
                if bytes.get(index + 1).is_none_or(|b| !b.is_ascii_digit()) {
                    return true;
                }
                index += 1;
            }
            b'x' => {
                if let Some(value) = two_hex_digits(bytes.get(index + 1), bytes.get(index + 2)) {
                    if value == 0 {
                        return true;
                    }
                    index += 3;
                } else {
                    index += 1;
                }
            }
            b'u' if bytes.get(index + 1) == Some(&b'{') => {
                let mut cursor = index + 2;
                let mut value = 0u32;
                let mut digits = 0usize;
                while let Some(&digit) = bytes.get(cursor) {
                    if digit == b'}' {
                        break;
                    }
                    let Some(hex) = hex_value(digit) else {
                        break;
                    };
                    value = value.saturating_mul(16).saturating_add(hex);
                    digits += 1;
                    cursor += 1;
                }
                if digits > 0 && bytes.get(cursor) == Some(&b'}') {
                    if value == 0 {
                        return true;
                    }
                    index = cursor + 1;
                } else {
                    index += 1;
                }
            }
            b'u' => {
                let value = four_hex_digits(bytes, index + 1);
                if let Some((value, next)) = value {
                    if value == 0 {
                        return true;
                    }
                    index = next;
                } else {
                    index += 1;
                }
            }
            b'\r' => {
                index += 1;
                if bytes.get(index) == Some(&b'\n') {
                    index += 1;
                }
            }
            _ => index += 1,
        }
    }
    false
}

fn two_hex_digits(first: Option<&u8>, second: Option<&u8>) -> Option<u8> {
    let high = hex_value(*first?)?;
    let low = hex_value(*second?)?;
    u8::try_from(high * 16 + low).ok()
}

fn four_hex_digits(bytes: &[u8], start: usize) -> Option<(u32, usize)> {
    let mut value = 0u32;
    for offset in 0..4 {
        value = value * 16 + hex_value(*bytes.get(start + offset)?)?;
    }
    Some((value, start + 4))
}

const fn hex_value(byte: u8) -> Option<u32> {
    match byte {
        b'0'..=b'9' => Some((byte - b'0') as u32),
        b'a'..=b'f' => Some((byte - b'a' + 10) as u32),
        b'A'..=b'F' => Some((byte - b'A' + 10) as u32),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LexKind {
    Word,
    String,
    Punct,
    Other,
}

#[derive(Clone, Copy)]
struct LexToken {
    kind: LexKind,
    start: usize,
    end: usize,
}

struct ModuleLexer<'a> {
    source: &'a str,
    bytes: &'a [u8],
    pos: usize,
    regex_allowed: bool,
    pending_control_paren: bool,
    control_parens: Vec<bool>,
    prev_was_dot: bool,
}

impl<'a> ModuleLexer<'a> {
    fn new(source: &'a str) -> Self {
        let mut lexer = Self::nested(source);
        if lexer.bytes.starts_with(b"#!") {
            lexer.pos = memchr_line_end(&lexer.bytes[lexer.pos..]);
        }
        lexer
    }

    const fn nested(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
            regex_allowed: true,
            pending_control_paren: false,
            control_parens: Vec::new(),
            prev_was_dot: false,
        }
    }

    fn next_token(&mut self) -> Option<LexToken> {
        self.skip_trivia();
        if self.pos >= self.bytes.len() {
            return None;
        }
        let start = self.pos;
        let byte = self.bytes[self.pos];
        let (end, kind) = match byte {
            b'\'' | b'"' => {
                self.scan_string(byte);
                (self.pos, LexKind::String)
            }
            b'`' => {
                self.pos += 1;
                self.scan_template();
                (self.pos, LexKind::Other)
            }
            b'0'..=b'9' => {
                self.scan_number();
                (self.pos, LexKind::Other)
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'$' | 0x80..=0xff => {
                self.scan_word();
                (self.pos, LexKind::Word)
            }
            b'/' if self.regex_allowed && self.scan_regex() => (self.pos, LexKind::Other),
            _ => self.scan_punct(start),
        };
        self.finish_token(kind, start, end);
        Some(LexToken { kind, start, end })
    }

    fn skip_trivia(&mut self) {
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c) {
                self.pos += 1;
                continue;
            }
            if self.bytes[self.pos..].starts_with(b"//") {
                self.pos += memchr_line_end(&self.bytes[self.pos..]);
                continue;
            }
            if self.bytes[self.pos..].starts_with(b"/*") {
                self.pos += 2;
                while let Some(offset) =
                    self.bytes[self.pos..].iter().position(|&byte| byte == b'*')
                {
                    self.pos += offset + 1;
                    if self.bytes.get(self.pos) == Some(&b'/') {
                        self.pos += 1;
                        break;
                    }
                }
                continue;
            }
            break;
        }
    }

    fn skip_char(&mut self) {
        if let Some(ch) = self.source[self.pos..].chars().next() {
            self.pos += ch.len_utf8();
        }
    }

    fn scan_string(&mut self, quote: u8) {
        self.pos += 1;
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            self.pos += 1;
            if byte == b'\\' {
                self.skip_char();
            } else if byte == quote {
                return;
            }
        }
        self.pos = self.bytes.len();
    }

    fn scan_template(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'\\' => {
                    self.pos += 1;
                    self.skip_char();
                }
                b'`' => {
                    self.pos += 1;
                    return;
                }
                b'$' if self.bytes.get(self.pos + 1) == Some(&b'{') => {
                    self.pos += 2;
                    self.skip_template_expression();
                }
                _ => self.pos += 1,
            }
        }
    }

    fn skip_template_expression(&mut self) {
        let mut inner = Self::nested(&self.source[self.pos..]);
        let mut depth = 1usize;
        while depth > 0 {
            let Some(token) = inner.next_token() else {
                self.pos = self.bytes.len();
                return;
            };
            if token.kind == LexKind::Punct {
                match &inner.source[token.start..token.end] {
                    "{" => depth += 1,
                    "}" => depth -= 1,
                    _ => {}
                }
            }
        }
        self.pos += inner.pos;
    }

    const fn scan_number(&mut self) {
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    const fn scan_word(&mut self) {
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80 {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn scan_regex(&mut self) -> bool {
        let start = self.pos;
        self.pos += 1;
        let mut in_class = false;
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            match byte {
                b'\\' => {
                    self.pos += 1;
                    if matches!(self.bytes.get(self.pos), Some(b'\n' | b'\r') | None) {
                        break;
                    }
                    self.skip_char();
                }
                b'[' => {
                    in_class = true;
                    self.pos += 1;
                }
                b']' => {
                    in_class = false;
                    self.pos += 1;
                }
                b'/' if !in_class => {
                    self.pos += 1;
                    while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphabetic()
                    {
                        self.pos += 1;
                    }
                    return true;
                }
                b'\n' | b'\r' => break,
                _ => self.pos += 1,
            }
        }
        self.pos = start + 1;
        false
    }

    fn scan_punct(&mut self, start: usize) -> (usize, LexKind) {
        let bytes = self.bytes;
        let byte = bytes[start];
        let next = bytes.get(start + 1).copied();
        if matches!(
            (byte, next),
            (b'=', Some(b'>')) | (b'+', Some(b'+')) | (b'-', Some(b'-')) | (b'?', Some(b'.'))
        ) {
            self.pos = start + 2;
        } else {
            self.pos = start + 1;
        }
        (self.pos, LexKind::Punct)
    }

    fn finish_token(&mut self, kind: LexKind, start: usize, end: usize) {
        let text = &self.source[start..end];
        let was_dot = self.prev_was_dot;
        self.prev_was_dot = matches!(text, "." | "?.");
        match kind {
            LexKind::Word => {
                let control = !was_dot
                    && matches!(text, "if" | "while" | "for" | "with" | "switch" | "catch");
                self.pending_control_paren = control;
                self.regex_allowed = !was_dot && keyword_allows_regex(text);
            }
            LexKind::String | LexKind::Other => {
                self.pending_control_paren = false;
                self.regex_allowed = false;
            }
            LexKind::Punct => match text {
                "(" => {
                    let pending = self.pending_control_paren;
                    self.control_parens.push(pending);
                    self.pending_control_paren = false;
                    self.regex_allowed = true;
                }
                ")" => {
                    let control = self.control_parens.pop().unwrap_or(false);
                    self.pending_control_paren = false;
                    self.regex_allowed = control;
                }
                "]" | "++" | "--" | "." | "?." => {
                    self.pending_control_paren = false;
                    self.regex_allowed = false;
                }
                _ => {
                    self.pending_control_paren = false;
                    self.regex_allowed = true;
                }
            },
        }
    }
}

fn memchr_line_end(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&byte| byte == b'\n')
        .unwrap_or(bytes.len())
}

fn keyword_allows_regex(word: &str) -> bool {
    matches!(
        word,
        "return"
            | "throw"
            | "case"
            | "delete"
            | "void"
            | "typeof"
            | "new"
            | "in"
            | "instanceof"
            | "of"
            | "yield"
            | "await"
            | "else"
            | "do"
            | "extends"
            | "default"
            | "export"
    )
}

/// Returns `source` with a trailing NUL as required by `QuickJS`'s `JS_Eval` input contract.
pub(crate) fn nul_terminated_source(source: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(source.len() + 1);
    bytes.extend_from_slice(source.as_bytes());
    bytes.push(0);
    bytes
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
    let bytes = nul_terminated_source(source);
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is the live context owned by `ctx`; `bytes` is NUL-terminated
    // and stays alive for the call, `filename` is NUL-terminated, and compile-only
    // `JS_Eval` copies the source before returning.
    let value = unsafe {
        qjs::JS_Eval(
            ctx_ptr,
            bytes.as_ptr().cast::<c_char>(),
            source_len,
            filename.as_ptr(),
            flags,
        )
    };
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

fn populate_import_meta<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    ptr: NonNull<qjs::JSModuleDef>,
    registered: &RegisteredModules,
) -> rquickjs::Result<()> {
    // SAFETY: `ctx` and `ptr` are live in the same context; `JS_GetImportMeta`
    // returns the module's lazily-created import.meta object as an owned value.
    let value = unsafe { qjs::JS_GetImportMeta(ctx.as_raw().as_ptr(), ptr.as_ptr()) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned value.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: the returned value is owned and belongs to `ctx`.
    let value = unsafe { Value::from_raw(ctx.clone(), value) };
    let Some(meta) = value.into_object() else {
        return Ok(());
    };
    let is_main = registered.modules.borrow().main_module.as_deref() == Some(name);
    meta.set("main", is_main)?;
    meta.set("url", name)?;
    if let Ok(url) = Url::parse(name)
        && url.scheme() == "file"
        && let Some(path) = file_url_path(&url)
    {
        if let Some(text) = path.to_str() {
            meta.set("filename", text)?;
        }
        if let Some(parent) = path.parent().and_then(std::path::Path::to_str) {
            meta.set("dirname", parent)?;
        }
    }
    let base = name.to_owned();
    let resolver = registered.clone();
    let resolve = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, specifier: Coerced<String>| -> rquickjs::Result<String> {
            resolve_import_meta_specifier(&ctx, &resolver, &base, &specifier)
        },
    )?;
    meta.set("resolve", resolve)?;
    Ok(())
}

fn resolve_import_meta_specifier(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    base: &str,
    specifier: &str,
) -> rquickjs::Result<String> {
    if let Ok(url) = Url::parse(specifier) {
        return Ok(url.to_string());
    }
    let is_path = matches!(specifier, "." | "..")
        || specifier.starts_with("./")
        || specifier.starts_with("../")
        || specifier.starts_with('/');
    if is_path {
        if let Ok(base) = Url::parse(base)
            && let Ok(url) = base.join(specifier)
        {
            return Ok(url.to_string());
        }
        return Ok(specifier.to_owned());
    }
    let Some(loader) = registered.host_loader() else {
        return Ok(specifier.to_owned());
    };
    let _guard = registered
        .host_guard()
        .map_err(|error| throw_module_error(ctx, &error))?;
    let host = JsModuleHost { ctx };
    let resolved = loader
        .resolve(specifier, base, &host)
        .map_err(|error| throw_module_error(ctx, &error))?;
    Ok(resolved.specifier)
}

fn file_url_path(url: &Url) -> Option<PathBuf> {
    url.to_file_path().ok().or_else(|| {
        (url.scheme() == "file").then(|| {
            let decoded = percent_decode_str(url.path()).decode_utf8_lossy();
            PathBuf::from(decoded.as_ref())
        })
    })
}

/// Converts a `CommonJS` script filename into the file URL the ESM loader uses as
/// its referrer, matching Node's loader boundary. ES module names are already
/// URLs; eval scripts resolve relative to the cwd.
fn script_referrer_url(referrer: &str) -> Cow<'_, str> {
    let path = if referrer == "[eval]" || referrer == "[worker eval]" {
        let Ok(cwd) = std::env::current_dir() else {
            return Cow::Borrowed(referrer);
        };
        cwd.join(referrer)
    } else if referrer.starts_with('/') || Path::new(referrer).is_absolute() {
        PathBuf::from(referrer)
    } else {
        return Cow::Borrowed(referrer);
    };
    file_url_from_path(&path).map_or_else(
        || Cow::Borrowed(referrer),
        |url| Cow::Owned(url.to_string()),
    )
}

fn file_url_from_path(path: &Path) -> Option<Url> {
    Url::from_file_path(path)
        .ok()
        .or_else(|| virtual_file_url(path))
}

#[cfg(windows)]
fn virtual_file_url(path: &Path) -> Option<Url> {
    if !matches!(
        path.components().next(),
        Some(std::path::Component::RootDir)
    ) {
        return None;
    }
    // Use a drive to encode the path for Windows and then restore the portable URL.
    let mut prefixed = std::ffi::OsString::from("C:");
    prefixed.push(path.as_os_str());
    let url = Url::from_file_path(Path::new(&prefixed)).ok()?;
    let encoded_path = url.path().strip_prefix("/C:")?;
    Url::parse(&format!("file://{encoded_path}")).ok()
}

#[cfg(not(windows))]
const fn virtual_file_url(_path: &Path) -> Option<Url> {
    None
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

fn lex_tokens(source: &str) -> Vec<LexToken> {
    let mut lexer = ModuleLexer::new(source);
    let mut tokens = Vec::new();
    while let Some(token) = lexer.next_token() {
        tokens.push(token);
    }
    tokens
}

fn analyze_module_source(source: &str) -> (bool, ModuleLinkInfo) {
    let tokens = lex_tokens(source);
    let has_tla = source.contains("await") && tokens_have_top_level_await(source, &tokens);
    let link_info = parse_module_link_info_from_tokens(source, &tokens);
    (has_tla, link_info)
}

fn template_has_top_level_await(template: &str) -> bool {
    if !template.contains("${") || !template.contains("await") {
        return false;
    }
    let bytes = template.as_bytes();
    let mut pos = 1;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => {
                pos += 1;
                if let Some(ch) = template[pos..].chars().next() {
                    pos += ch.len_utf8();
                }
            }
            b'`' => return false,
            b'$' if bytes.get(pos + 1) == Some(&b'{') => {
                pos += 2;
                let mut inner = ModuleLexer::nested(&template[pos..]);
                let mut tokens = Vec::new();
                let mut depth = 1usize;
                while depth > 0 {
                    let Some(token) = inner.next_token() else {
                        break;
                    };
                    if token.kind == LexKind::Punct {
                        match &inner.source[token.start..token.end] {
                            "{" => depth += 1,
                            "}" => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    tokens.push(token);
                }
                if tokens_have_top_level_await(inner.source, &tokens) {
                    return true;
                }
                pos += inner.pos;
            }
            _ => pos += 1,
        }
    }
    false
}

#[cfg(test)]
fn source_has_top_level_await(source: &str) -> bool {
    source.contains("await") && tokens_have_top_level_await(source, &lex_tokens(source))
}

#[expect(
    clippy::too_many_lines,
    reason = "single-pass lexical context tracking keeps top-level await detection consistent"
)]
fn tokens_have_top_level_await(source: &str, tokens: &[LexToken]) -> bool {
    let mut brace_stack = Vec::<bool>::new();
    let mut paren_stack = Vec::<bool>::new();
    let mut concise_arrows = Vec::<i32>::new();
    let mut nesting = 0_i32;
    let mut expect_function_body = false;
    let mut previous_end = 0usize;
    let mut previous_was_arrow = false;
    let mut previous_token = None;
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        let text = &source[token.start..token.end];
        if !concise_arrows.is_empty() {
            let depth = concise_arrows.last().copied().unwrap_or(0);
            let boundary = nesting == depth
                && token.kind == LexKind::Punct
                && matches!(text, "," | ";" | ")" | "]" | "}");
            let newline_statement = nesting == depth
                && previous_end < token.start
                && source[previous_end..token.start].contains('\n')
                && !previous_was_arrow
                && token.kind == LexKind::Word
                && matches!(
                    text,
                    "export"
                        | "import"
                        | "const"
                        | "let"
                        | "var"
                        | "function"
                        | "class"
                        | "if"
                        | "for"
                        | "while"
                        | "do"
                        | "switch"
                        | "try"
                        | "throw"
                        | "return"
                        | "break"
                        | "continue"
                        | "debugger"
                        | "with"
                        | "await"
                );
            if boundary || newline_statement {
                while concise_arrows.last().is_some_and(|&d| d >= depth) {
                    concise_arrows.pop();
                }
            }
            while concise_arrows.last().is_some_and(|&d| d > nesting) {
                concise_arrows.pop();
            }
        }
        if expect_function_body && !(token.kind == LexKind::Punct && text == "{") {
            expect_function_body = false;
        }
        match token.kind {
            LexKind::Word => {
                if text == "await"
                    && concise_arrows.is_empty()
                    && !brace_stack.iter().any(|&is_function| is_function)
                {
                    return true;
                }
            }
            LexKind::Punct => match text {
                "=>" => {
                    if tokens.get(index + 1).is_some_and(|next| {
                        next.kind == LexKind::Punct && &source[next.start..next.end] == "{"
                    }) {
                        expect_function_body = true;
                    } else {
                        concise_arrows.push(nesting);
                    }
                }
                "(" => {
                    let function_params = previous_token.is_some_and(|previous: LexToken| {
                        previous.kind == LexKind::Word
                            && !matches!(
                                &source[previous.start..previous.end],
                                "if" | "for"
                                    | "while"
                                    | "switch"
                                    | "catch"
                                    | "with"
                                    | "return"
                                    | "throw"
                                    | "typeof"
                                    | "void"
                                    | "delete"
                                    | "new"
                                    | "in"
                                    | "instanceof"
                                    | "case"
                                    | "await"
                                    | "yield"
                            )
                    });
                    paren_stack.push(function_params);
                    nesting += 1;
                }
                ")" => {
                    let function_params = paren_stack.pop().unwrap_or(false);
                    if function_params
                        && tokens.get(index + 1).is_some_and(|next| {
                            next.kind == LexKind::Punct && &source[next.start..next.end] == "{"
                        })
                    {
                        expect_function_body = true;
                    }
                    nesting = (nesting - 1).max(0);
                }
                "{" => {
                    brace_stack.push(expect_function_body);
                    expect_function_body = false;
                    nesting += 1;
                }
                "}" => {
                    brace_stack.pop();
                    nesting = (nesting - 1).max(0);
                }
                "[" => nesting += 1,
                "]" => nesting = (nesting - 1).max(0),
                _ => {}
            },
            LexKind::Other => {
                if text.starts_with('`')
                    && concise_arrows.is_empty()
                    && !brace_stack.iter().any(|&is_function| is_function)
                    && template_has_top_level_await(text)
                {
                    return true;
                }
            }
            LexKind::String => {}
        }
        previous_was_arrow = token.kind == LexKind::Punct && text == "=>";
        previous_end = token.end;
        previous_token = Some(token);
        index += 1;
    }
    false
}

fn module_has_top_level_await(modules: &Rc<RefCell<ModuleStore>>, specifier: &str) -> bool {
    let (has_link_info, source) = {
        let store = modules.borrow();
        if let Some(&value) = store.top_level_await.get(specifier) {
            return value;
        }
        (
            store.link_info.contains_key(specifier),
            store.sources.get(specifier).cloned(),
        )
    };
    let (value, link_info) = match source {
        Some(source) if matches!(source.format, ModuleFormat::JavaScript) => {
            if !source.code.contains("await") {
                (false, None)
            } else if has_link_info {
                (
                    tokens_have_top_level_await(&source.code, &lex_tokens(&source.code)),
                    None,
                )
            } else {
                let (has_tla, info) = analyze_module_source(&source.code);
                (has_tla, Some(Rc::new(info)))
            }
        }
        Some(_) => (false, None),
        None => (true, None),
    };
    let mut store = modules.borrow_mut();
    store.top_level_await.insert(specifier.to_owned(), value);
    if let Some(info) = link_info {
        store.link_info.insert(specifier.to_owned(), info);
    }
    value
}

fn simple_string_value(literal: &str) -> Option<String> {
    let bytes = literal.as_bytes();
    if bytes.len() < 2 || !matches!(bytes[0], b'\'' | b'"') {
        return None;
    }
    let inner = &literal[1..literal.len() - 1];
    if inner.contains('\\') {
        return None;
    }
    Some(inner.to_owned())
}

fn link_token_name(tokens: &[LexToken], source: &str, index: usize) -> Option<String> {
    let token = *tokens.get(index)?;
    let text = &source[token.start..token.end];
    match token.kind {
        LexKind::Word => Some(text.to_owned()),
        LexKind::String => simple_string_value(text),
        _ => None,
    }
}

fn token_text<'a>(tokens: &[LexToken], source: &'a str, index: usize) -> Option<&'a str> {
    tokens
        .get(index)
        .map(|token| &source[token.start..token.end])
}

fn skip_export_statement(tokens: &[LexToken], source: &str, start: usize) -> usize {
    let mut index = start;
    let mut depth = 0_i32;
    let mut seen = false;
    while index < tokens.len() {
        let token = tokens[index];
        let text = &source[token.start..token.end];
        if token.kind == LexKind::Punct {
            match text {
                "{" | "(" | "[" => depth += 1,
                "}" | ")" | "]" => {
                    if depth > 0 {
                        depth -= 1;
                    }
                }
                ";" if depth == 0 => return index + 1,
                _ => {}
            }
        } else if depth == 0
            && token.kind == LexKind::Word
            && seen
            && matches!(text, "export" | "import")
        {
            return index;
        }
        seen = true;
        index += 1;
    }
    index
}

fn parse_simple_var_decl(
    tokens: &[LexToken],
    source: &str,
    mut index: usize,
) -> Option<(Vec<String>, usize)> {
    let mut names = Vec::new();
    loop {
        let token = *tokens.get(index)?;
        if token.kind != LexKind::Word {
            return None;
        }
        names.push(source[token.start..token.end].to_owned());
        index += 1;
        let separator = token_text(tokens, source, index)?;
        match separator {
            "=" => {
                index += 1;
                let mut depth = 0_i32;
                let mut consumed = false;
                let mut previous_end = tokens.get(index.wrapping_sub(1))?.end;
                loop {
                    let Some(token) = tokens.get(index).copied() else {
                        return Some((names, index));
                    };
                    let text = &source[token.start..token.end];
                    if depth == 0
                        && token.kind == LexKind::Word
                        && consumed
                        && matches!(
                            text,
                            "export"
                                | "import"
                                | "const"
                                | "let"
                                | "var"
                                | "function"
                                | "class"
                                | "if"
                                | "for"
                                | "while"
                                | "do"
                                | "switch"
                                | "try"
                                | "throw"
                                | "return"
                                | "break"
                                | "continue"
                                | "debugger"
                                | "with"
                        )
                        && (text == "export" || source[previous_end..token.start].contains('\n'))
                    {
                        return Some((names, index));
                    }
                    if token.kind == LexKind::Punct {
                        match text {
                            "{" | "(" | "[" => depth += 1,
                            "}" | ")" | "]" => {
                                if depth > 0 {
                                    depth -= 1;
                                }
                            }
                            "," if depth == 0 => {
                                index += 1;
                                break;
                            }
                            ";" if depth == 0 => {
                                index += 1;
                                return Some((names, index));
                            }
                            _ => {}
                        }
                    }
                    consumed = true;
                    previous_end = token.end;
                    index += 1;
                }
            }
            "," => index += 1,
            ";" => return Some((names, index + 1)),
            _ => return None,
        }
    }
}

fn parse_import_statement(
    tokens: &[LexToken],
    source: &str,
    start: usize,
    requirements: &mut Vec<(String, String)>,
) -> usize {
    let mut index = start + 1;
    let Some(first) = tokens.get(index).copied() else {
        return start + 1;
    };
    let first_text = &source[first.start..first.end];
    if first.kind == LexKind::Punct && matches!(first_text, "(" | ".") {
        return index;
    }
    if first.kind == LexKind::String {
        return index + 1;
    }
    let mut required = Vec::new();
    if tokens
        .get(index)
        .is_some_and(|token| token.kind == LexKind::Word)
        && token_text(tokens, source, index) != Some("from")
    {
        let Some(word) = token_text(tokens, source, index) else {
            return start + 1;
        };
        if matches!(word, "defer" | "source") {
            return index;
        }
        required.push("default".to_owned());
        index += 1;
        if token_text(tokens, source, index) == Some(",") {
            index += 1;
        }
    }
    match tokens.get(index).copied() {
        Some(token) if token.kind == LexKind::Punct && &source[token.start..token.end] == "{" => {
            index += 1;
            while index < tokens.len() {
                let token = tokens[index];
                let text = &source[token.start..token.end];
                if token.kind == LexKind::Punct && text == "}" {
                    index += 1;
                    break;
                }
                if token.kind == LexKind::Punct && text == "," {
                    index += 1;
                    continue;
                }
                let Some(name) = link_token_name(tokens, source, index) else {
                    let mut depth = 1_i32;
                    index += 1;
                    while index < tokens.len() && depth > 0 {
                        let token = tokens[index];
                        if token.kind == LexKind::Punct {
                            match &source[token.start..token.end] {
                                "{" => depth += 1,
                                "}" => depth -= 1,
                                _ => {}
                            }
                        }
                        index += 1;
                    }
                    return index;
                };
                required.push(name);
                index += 1;
                if token_text(tokens, source, index) == Some("as") {
                    index += 2;
                }
            }
        }
        Some(token) if token.kind == LexKind::Punct && &source[token.start..token.end] == "*" => {
            index += 1;
            if token_text(tokens, source, index) == Some("as") {
                index += 2;
            }
        }
        _ => {}
    }
    if token_text(tokens, source, index) == Some("from") {
        index += 1;
        if let Some(token) = tokens.get(index).copied()
            && token.kind == LexKind::String
        {
            if let Some(specifier) = simple_string_value(&source[token.start..token.end]) {
                for name in required {
                    requirements.push((specifier.clone(), name));
                }
            }
            index += 1;
        }
    }
    index.max(start + 1)
}

fn parse_export_statement(
    tokens: &[LexToken],
    source: &str,
    start: usize,
    exports: &mut BTreeSet<String>,
    complete: &mut bool,
    requirements: &mut Vec<(String, String)>,
) -> usize {
    let after_export = start + 1;
    let Some(next) = tokens.get(after_export).copied() else {
        *complete = false;
        return start + 1;
    };
    let next_text = &source[next.start..next.end];
    if next.kind == LexKind::Word {
        match next_text {
            "default" => {
                exports.insert("default".to_owned());
                return after_export + 1;
            }
            "const" | "let" | "var" => {
                if let Some((names, end)) = parse_simple_var_decl(tokens, source, after_export + 1)
                {
                    exports.extend(names);
                    return end;
                }
                *complete = false;
                return skip_export_statement(tokens, source, after_export + 1);
            }
            "function" => {
                if let Some((name, end)) = parse_export_function(tokens, source, after_export + 1) {
                    exports.insert(name);
                    return end;
                }
                *complete = false;
                return after_export + 1;
            }
            "async" => {
                if token_text(tokens, source, after_export + 1) == Some("function")
                    && let Some((name, end)) =
                        parse_export_function(tokens, source, after_export + 2)
                {
                    exports.insert(name);
                    return end;
                }
                *complete = false;
                return skip_export_statement(tokens, source, after_export + 1);
            }
            "class" => {
                let index = after_export + 1;
                if let Some(token) = tokens.get(index)
                    && token.kind == LexKind::Word
                    && token_text(tokens, source, index) != Some("extends")
                {
                    exports.insert(source[token.start..token.end].to_owned());
                    return index + 1;
                }
                *complete = false;
                return index;
            }
            _ => {
                *complete = false;
                return skip_export_statement(tokens, source, after_export + 1);
            }
        }
    }
    if next.kind == LexKind::Punct && next_text == "{" {
        return parse_named_export_list(
            tokens,
            source,
            after_export,
            exports,
            complete,
            requirements,
        );
    }
    if next.kind == LexKind::Punct && next_text == "*" {
        let mut index = after_export + 2;
        if token_text(tokens, source, index) == Some("as") {
            index += 1;
            if let Some(name) = link_token_name(tokens, source, index) {
                exports.insert(name);
                index += 1;
            } else {
                *complete = false;
            }
        } else {
            *complete = false;
        }
        if token_text(tokens, source, index) == Some("from") {
            index += 1;
            if let Some(token) = tokens.get(index)
                && token.kind == LexKind::String
            {
                index += 1;
            } else {
                *complete = false;
            }
        }
        return index;
    }
    *complete = false;
    skip_export_statement(tokens, source, after_export + 1)
}

fn parse_export_function(
    tokens: &[LexToken],
    source: &str,
    start: usize,
) -> Option<(String, usize)> {
    let mut index = start;
    if token_text(tokens, source, index) == Some("*") {
        index += 1;
    }
    let name = link_token_name(tokens, source, index)?;
    Some((name, index + 1))
}

fn parse_named_export_list(
    tokens: &[LexToken],
    source: &str,
    start: usize,
    exports: &mut BTreeSet<String>,
    complete: &mut bool,
    requirements: &mut Vec<(String, String)>,
) -> usize {
    let mut index = start + 1;
    let mut entries = Vec::<(String, String)>::new();
    let mut ok = true;
    loop {
        let Some(token) = tokens.get(index).copied() else {
            ok = false;
            break;
        };
        let text = &source[token.start..token.end];
        if token.kind == LexKind::Punct && text == "}" {
            index += 1;
            break;
        }
        if token.kind == LexKind::Punct && text == "," {
            index += 1;
            continue;
        }
        let Some(source_name) = link_token_name(tokens, source, index) else {
            ok = false;
            break;
        };
        index += 1;
        let mut exported = source_name.clone();
        if token_text(tokens, source, index) == Some("as") {
            index += 1;
            let Some(alias) = link_token_name(tokens, source, index) else {
                ok = false;
                break;
            };
            exported = alias;
            index += 1;
        }
        entries.push((source_name, exported));
    }
    if !ok {
        *complete = false;
        while index < tokens.len() {
            let token = tokens[index];
            index += 1;
            if token.kind == LexKind::Punct && &source[token.start..token.end] == "}" {
                break;
            }
        }
        return index;
    }
    if token_text(tokens, source, index) == Some("from") {
        index += 1;
        if let Some(token) = tokens.get(index).copied()
            && token.kind == LexKind::String
        {
            let specifier = simple_string_value(&source[token.start..token.end]);
            index += 1;
            for (source_name, exported) in entries {
                exports.insert(exported);
                if let Some(specifier) = &specifier {
                    requirements.push((specifier.clone(), source_name));
                }
            }
        } else {
            *complete = false;
        }
    } else {
        for (_, exported) in entries {
            exports.insert(exported);
        }
    }
    index
}

fn parse_module_link_info_from_tokens(source: &str, tokens: &[LexToken]) -> ModuleLinkInfo {
    let mut exports = BTreeSet::new();
    let mut complete = true;
    let mut requirements = Vec::new();
    let mut index = 0;
    let mut depth = 0_i32;
    while index < tokens.len() {
        let token = tokens[index];
        if token.kind == LexKind::Punct {
            match &source[token.start..token.end] {
                "{" | "(" | "[" => depth += 1,
                "}" | ")" | "]" if depth > 0 => depth -= 1,
                _ => {}
            }
            index += 1;
            continue;
        }
        if depth == 0 && token.kind == LexKind::Word {
            match &source[token.start..token.end] {
                "import" => {
                    index = parse_import_statement(tokens, source, index, &mut requirements);
                }
                "export" => {
                    let next = parse_export_statement(
                        tokens,
                        source,
                        index,
                        &mut exports,
                        &mut complete,
                        &mut requirements,
                    );
                    index = next.max(index + 1);
                }
                _ => index += 1,
            }
        } else {
            index += 1;
        }
    }
    ModuleLinkInfo {
        requirements,
        exports: complete.then_some(exports),
    }
}

fn module_link_info(modules: &Rc<RefCell<ModuleStore>>, specifier: &str) -> Rc<ModuleLinkInfo> {
    let (has_tla, source) = {
        let store = modules.borrow();
        if let Some(info) = store.link_info.get(specifier).cloned() {
            return info;
        }
        (
            store.top_level_await.contains_key(specifier),
            store.sources.get(specifier).cloned(),
        )
    };
    let (info, tla) = match source {
        Some(source) if matches!(source.format, ModuleFormat::Json) => {
            let mut exports = BTreeSet::new();
            exports.insert("default".to_owned());
            (
                ModuleLinkInfo {
                    requirements: Vec::new(),
                    exports: Some(exports),
                },
                Some(false),
            )
        }
        Some(source) => {
            if has_tla {
                (
                    parse_module_link_info_from_tokens(&source.code, &lex_tokens(&source.code)),
                    None,
                )
            } else {
                let (has_tla, info) = analyze_module_source(&source.code);
                (info, Some(has_tla))
            }
        }
        None => (ModuleLinkInfo::default(), None),
    };
    let info = Rc::new(info);
    let mut store = modules.borrow_mut();
    store
        .link_info
        .insert(specifier.to_owned(), Rc::clone(&info));
    if let Some(value) = tla {
        store.top_level_await.insert(specifier.to_owned(), value);
    }
    info
}

fn validate_module_links(
    ctx: &Ctx<'_>,
    modules: &Rc<RefCell<ModuleStore>>,
    steps: &[ModuleEvalStep],
) -> rquickjs::Result<()> {
    for step in steps {
        for specifier in &step.specifiers {
            if matches!(modules.borrow().status(specifier), ModuleStatus::Evaluated) {
                continue;
            }
            let info = module_link_info(modules, specifier);
            for (from, export_name) in &info.requirements {
                let target = {
                    let store = modules.borrow();
                    store.dependencies.get(specifier).and_then(|dependencies| {
                        dependencies
                            .iter()
                            .find(|dependency| dependency.specifier == *from)
                            .map(|dependency| dependency.resolved.clone())
                    })
                };
                let Some(target) = target else {
                    continue;
                };
                let target_info = module_link_info(modules, &target);
                if let Some(exports) = &target_info.exports
                    && !exports.contains(export_name)
                {
                    let message = format!(
                        "The requested module '{from}' does not provide an export named '{export_name}'"
                    );
                    let line = modules.borrow().specifier_line(specifier, from);
                    let stack = format!("    at {specifier}:{line}:1\n");
                    let _ = Exception::throw_syntax(ctx, &message);
                    let exception = ctx.catch();
                    if let Some(object) = exception.as_object() {
                        let _ = object.set("stack", stack);
                    }
                    return Err(ctx.throw(exception));
                }
            }
        }
    }
    Ok(())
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

fn json_module_source(json: &str) -> String {
    use std::fmt::Write as _;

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

struct JsModuleHost<'a, 'js> {
    ctx: &'a Ctx<'js>,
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

fn contains_identifier(text: &str, identifier: &str) -> bool {
    if identifier.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let is_ident_byte =
        |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80;
    let mut offset = 0;
    while let Some(index) = text[offset..].find(identifier) {
        let start = offset + index;
        let end = start + identifier.len();
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        offset = end;
    }
    false
}

fn is_relative_specifier(specifier: &str) -> bool {
    matches!(specifier, "." | "..") || specifier.starts_with("./") || specifier.starts_with("../")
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
    let (scheme, path) = match path.split_once("://") {
        Some((scheme, rest))
            if scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
        {
            (Some(scheme), rest)
        }
        _ => (None, path),
    };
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
    let joined = segments.join("/");
    if let Some(scheme) = scheme {
        let slash = if absolute { "/" } else { "" };
        return Some(format!("{scheme}://{slash}{joined}"));
    }
    if absolute {
        return Some(format!("/{joined}"));
    }
    Some(if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    })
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
    let host = JsModuleHost { ctx };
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

enum EnsureJsError {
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

struct SyncRequireGuard(Option<Rc<dyn ModuleLoader>>);

impl Drop for SyncRequireGuard {
    fn drop(&mut self) {
        if let Some(loader) = &self.0 {
            loader.end_sync_require();
        }
    }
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
    let host = JsModuleHost { ctx };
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
) -> Result<(), RQuickJsError> {
    let source_present = registered.modules.borrow().sources.contains_key(specifier);
    if !source_present && registered.loader.borrow().is_none() {
        return Err(RQuickJsError::UnknownModule(specifier.to_owned()));
    }
    match ensure_entry_declared(ctx, registered, specifier) {
        Ok(_) => Ok(()),
        Err(EnsureJsError::Module(error)) => Err(RQuickJsError::JsException(error)),
        Err(EnsureJsError::Js(error)) => Err(map_engine_error(ctx, error)),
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

fn require_esm_in_ctx<'js>(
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

fn js_string_literal(value: &str) -> String {
    use std::fmt::Write as _;

    let mut literal = String::with_capacity(value.len() + 2);
    literal.push('"');
    for character in value.chars() {
        match character {
            '"' => literal.push_str("\\\""),
            '\\' => literal.push_str("\\\\"),
            '\n' => literal.push_str("\\n"),
            '\r' => literal.push_str("\\r"),
            '\t' => literal.push_str("\\t"),
            other if (other as u32) < 0x20 => {
                let _ = write!(literal, "\\u{:04x}", other as u32);
            }
            other => literal.push(other),
        }
    }
    literal.push('"');
    literal
}

fn consume_rejected_promise<'js>(ctx: &Ctx<'js>, promise: &Promise<'js>) -> Value<'js> {
    let _ = promise.result::<Value<'js>>();
    ctx.catch()
}

fn track_module_promise<'js>(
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

#[cfg(test)]
mod tests {
    use super::{invalid_import_specifier_line, source_has_top_level_await};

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
