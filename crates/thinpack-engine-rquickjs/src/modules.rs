use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::rc::Rc;

use percent_encoding::percent_decode_str;
use rquickjs::function::This;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::promise::PromiseState;
use rquickjs::{Ctx, Exception, Function, Module, Promise, Value, qjs};
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_engine::{
    ExceptionInfo, ModuleError, ModuleFormat, ModuleHost, ModuleLoader, ModuleSource, ModuleStatus,
};
use url::Url;

use crate::convert::engine_helpers;
use crate::error::{RQuickJsError, exception_details, map_engine_error};

/// Static import edge recorded by the resolver for active-cycle detection and
/// Node-style link diagnostics.
#[derive(Clone)]
struct Dependency {
    resolved: String,
    specifier: String,
}

/// Registered and host-loaded module sources, evaluation status and `QuickJS`
/// declaration cache.
#[derive(Default)]
pub(crate) struct ModuleStore {
    sources: FxHashMap<String, Rc<ModuleSource>>,
    statuses: FxHashMap<String, ModuleStatus>,
    /// `QuickJS` module definitions compiled in this context, keyed by module name.
    declared: FxHashMap<String, NonNull<qjs::JSModuleDef>>,
    /// Static import edges recorded by the resolver for active-cycle detection and
    /// Node-style link diagnostics.
    dependencies: FxHashMap<String, Vec<Dependency>>,
    /// Evaluation promises still pending, keyed by their `QuickJS` object pointer
    /// and mapped to the graph root specifier whose graph completes with them.
    pending_promises: FxHashMap<usize, String>,
    /// Graphs currently being linked/evaluated synchronously by this backend.
    eval_graphs: Vec<FxHashSet<String>>,
}

impl ModuleStore {
    pub(crate) fn register_source(&mut self, specifier: &str, source: &str) {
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
        self.sources.insert(specifier.to_owned(), Rc::new(source));
        self.statuses
            .entry(specifier.to_owned())
            .or_insert(ModuleStatus::Pending);
    }

    fn store_loaded_source(&mut self, specifier: &str, source: Rc<ModuleSource>) {
        self.sources.insert(specifier.to_owned(), source);
        self.statuses
            .entry(specifier.to_owned())
            .or_insert(ModuleStatus::Pending);
    }

    fn forget_source(&mut self, specifier: &str) {
        self.sources.remove(specifier);
        self.statuses.remove(specifier);
        self.dependencies.remove(specifier);
    }

    fn set_status(&mut self, specifier: &str, status: ModuleStatus) {
        self.statuses.insert(specifier.to_owned(), status);
    }

    fn set_graph_evaluated(&mut self, root: &str) {
        let graph = self.module_graph(root);
        for specifier in graph {
            self.set_status(&specifier, ModuleStatus::Evaluated);
        }
    }

    pub(crate) fn promise_fulfilled(&mut self, pointer: usize) {
        if let Some(root) = self.pending_promises.remove(&pointer) {
            self.set_graph_evaluated(&root);
        }
    }

    fn is_in_pending_graph(&self, specifier: &str) -> bool {
        self.pending_promises
            .values()
            .any(|root| self.module_graph(root).contains(specifier))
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
}

/// Resolves and loads registered or host-loaded module sources into `QuickJS`.
#[derive(Clone)]
pub(crate) struct RegisteredModules {
    pub(crate) modules: Rc<RefCell<ModuleStore>>,
    pub(crate) loader: Rc<RefCell<Option<Rc<dyn ModuleLoader>>>>,
    pub(crate) in_host_call: Rc<Cell<bool>>,
}

impl RegisteredModules {
    fn host_loader(&self) -> Option<Rc<dyn ModuleLoader>> {
        self.loader.borrow().clone()
    }

    fn host_guard(&self) -> Result<HostCallGuard, ModuleError> {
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

fn reentrant_module_error() -> ModuleError {
    ModuleError::generic("re-entrant module resolution or loading is not supported")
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
            let error = ModuleError::new(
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
        match declare_module_source(ctx, name, &source) {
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

/// Compiles a module source in `ctx` and registers it in `QuickJS`'s loaded module list.
fn invalid_import_specifier_line(source: &str) -> Option<usize> {
    // Most sources contain none of the null-byte spellings; avoid lexing them.
    if !(source.contains('\0')
        || source.contains("\\0")
        || source.contains("\\u0000")
        || source.contains("\\x00")
        || source.contains("\\u{0}"))
    {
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
) -> rquickjs::Result<NonNull<qjs::JSModuleDef>> {
    match source.format {
        ModuleFormat::JavaScript => declare_module_ptr(ctx, name, &source.code),
        ModuleFormat::Json => {
            let declaration = json_module_source(&source.code);
            declare_module_ptr(ctx, name, &declaration)
        }
    }
}

fn declare_module_ptr(
    ctx: &Ctx<'_>,
    name: &str,
    source: &str,
) -> rquickjs::Result<NonNull<qjs::JSModuleDef>> {
    if let Some(line) = invalid_import_specifier_line(source) {
        let error = ModuleError::new(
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
    populate_import_meta(ctx, name, ptr)?;
    Ok(ptr)
}

fn populate_import_meta(
    ctx: &Ctx<'_>,
    name: &str,
    ptr: NonNull<qjs::JSModuleDef>,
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
    let resolve = Function::new(ctx.clone(), move |specifier: String| -> String {
        if let Ok(url) = Url::parse(&specifier) {
            return url.to_string();
        }
        if (specifier.starts_with("./")
            || specifier.starts_with("../")
            || specifier.starts_with('/'))
            && let Ok(base) = Url::parse(&base)
            && let Ok(url) = base.join(&specifier)
        {
            return url.to_string();
        }
        specifier
    })?;
    meta.set("resolve", resolve)?;
    Ok(())
}

fn file_url_path(url: &Url) -> Option<PathBuf> {
    url.to_file_path().ok().or_else(|| {
        (url.scheme() == "file").then(|| {
            let decoded = percent_decode_str(url.path()).decode_utf8_lossy();
            PathBuf::from(decoded.as_ref())
        })
    })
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

fn eval_module_ptr<'js>(
    ctx: &Ctx<'js>,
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
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `result` is an owned non-exception value returned by `JS_EvalFunction`;
    // `Value::from_raw` ties its lifetime to `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), result) })
}

fn module_namespace<'js>(
    ctx: &Ctx<'js>,
    ptr: NonNull<qjs::JSModuleDef>,
) -> rquickjs::Result<Value<'js>> {
    // SAFETY: `ptr` is a live module definition in `ctx`; `JS_GetModuleNamespace`
    // returns an owned reference to the namespace object or an exception tag.
    let value = unsafe { qjs::JS_GetModuleNamespace(ctx.as_raw().as_ptr(), ptr.as_ptr()) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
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
    fn call_global(&self, name: &str, args: &[&str]) -> Result<String, ModuleError> {
        let ctx = self.ctx;
        let value: Value<'_> = ctx
            .globals()
            .get(name)
            .map_err(|error| js_error_to_module_error(ctx, &error))?;
        if value.is_undefined() {
            return Err(ModuleError::new(
                "TypeError",
                format!("global `{name}` is not defined"),
            ));
        }
        let function = Function::from_value(value).map_err(|_| {
            ModuleError::new("TypeError", format!("global `{name}` is not a function"))
        })?;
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
            return Err(ModuleError::new(
                "TypeError",
                format!("global `{name}` must return a string"),
            ));
        };
        text.to_string().map_err(|error| {
            ModuleError::generic(format!(
                "cannot decode string result from global `{name}`: {error}"
            ))
        })
    }
}

fn js_error_to_module_error(ctx: &Ctx<'_>, error: &rquickjs::Error) -> ModuleError {
    if matches!(error, rquickjs::Error::Exception) {
        module_error_from_exception(exception_details(&ctx.catch()))
    } else {
        ModuleError::generic(format!("JavaScript call failed: {error}"))
    }
}

fn module_error_from_exception(info: ExceptionInfo) -> ModuleError {
    let ExceptionInfo {
        name,
        message,
        code,
        stack,
        properties,
    } = info;
    let code = code.or_else(|| {
        properties
            .iter()
            .rev()
            .find(|(key, _)| key == "code")
            .map(|(_, value)| value.clone())
    });
    let mut error = ModuleError::new(name, message);
    if let Some(code) = code {
        error = error.with_code(code);
    }
    let has_stack = stack.is_some();
    if let Some(stack) = stack {
        error = error.with_stack(stack);
    }
    error = error.with_properties(
        properties
            .into_iter()
            .filter(|(key, _)| key != "code" && (key != "stack" || !has_stack)),
    );
    error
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

fn throw_module_error(ctx: &Ctx<'_>, error: &ModuleError) -> rquickjs::Error {
    match module_error_to_js(ctx, error) {
        Ok(value) => ctx.throw(value),
        Err(error) => error,
    }
}

fn module_error_to_js<'js>(ctx: &Ctx<'js>, error: &ModuleError) -> rquickjs::Result<Value<'js>> {
    let make_error: Function<'js> = engine_helpers(ctx)?.get("makeError")?;
    let mut arguments = Vec::new();
    if let Some(code) = &error.code {
        arguments.push("code".to_owned());
        arguments.push(code.clone());
    }
    if let Some(stack) = &error.stack {
        arguments.push("stack".to_owned());
        arguments.push(stack.clone());
    }
    for (key, value) in &error.properties {
        if key != "code" && key != "stack" {
            arguments.push(key.clone());
            arguments.push(value.clone());
        }
    }
    make_error.call((error.name.as_str(), error.message.as_str(), arguments))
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
            .set_graph_evaluated(&specifier);
    })?;

    let rejected_modules = Rc::clone(modules);
    let on_rejected = Function::new(ctx.clone(), move |specifier: String, reason: Value<'js>| {
        let exception = exception_details(&reason);
        let mut store = rejected_modules.borrow_mut();
        store.pending_promises.retain(|_, root| root != &specifier);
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
) -> Result<(String, Rc<ModuleSource>, bool), EnsureModuleError> {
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
        return Err(ModuleError::new(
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
) -> Result<(String, NonNull<qjs::JSModuleDef>), EnsureModuleError> {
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
    match declare_module_source(ctx, &canonical, &source) {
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
            Err(EnsureModuleError::Js(error))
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
        let exception = unsafe { qjs::JS_GetException(ctx_ptr) };
        // SAFETY: free the owned promise and resolver functions before returning.
        unsafe {
            qjs::JS_FreeValue(ctx_ptr, promise);
            qjs::JS_FreeValue(ctx_ptr, resolving[0]);
            qjs::JS_FreeValue(ctx_ptr, resolving[1]);
        }
        // SAFETY: consumes `token` and returns the exception to the caller.
        unsafe { finish_dynamic_import_error(ctx_ptr, token, exception) };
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
    error: &ModuleError,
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
        let error = ModuleError::generic(format!("module operation failed: {error:?}"));
        // SAFETY: `ctx_ptr` is live for the duration of the dynamic import hook.
        let Some(ctx_nonnull) = NonNull::new(ctx_ptr) else {
            return;
        };
        // SAFETY: `ctx_nonnull` is a live QuickJS context pointer.
        let ctx = unsafe { Ctx::from_raw(ctx_nonnull) };
        reject_dynamic_import_module_error(&ctx, ctx_ptr, token, &error);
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
            Err(EnsureModuleError::Module(error)) => {
                reject_dynamic_import_module_error(ctx, ctx_ptr, token, &error);
                return;
            }
            Err(EnsureModuleError::Js(error)) => {
                reject_dynamic_import_js_error(ctx_ptr, token, &error);
                return;
            }
        };
    let in_progress = {
        let modules = registered.modules.borrow();
        modules.is_in_active_graph(&canonical) || modules.is_in_pending_graph(&canonical)
    };
    if in_progress {
        // SAFETY: `ctx_ptr`, `token`, and `ptr` belong to this dynamic import.
        unsafe { finish_dynamic_import_namespace(ctx_ptr, token, ptr) };
        return;
    }
    if let Some(evaluated_ptr) = evaluated_module_for_dynamic_import(registered, &canonical) {
        // SAFETY: `ctx_ptr`, `token`, and `evaluated_ptr` belong to this
        // dynamic import callback.
        unsafe { finish_dynamic_import_namespace(ctx_ptr, token, evaluated_ptr) };
        return;
    }
    let graph = registered.modules.borrow().module_graph(&canonical);
    registered.modules.borrow_mut().eval_graphs.push(graph);
    let evaluated = eval_module_ptr(ctx, ptr);
    let _ = registered.modules.borrow_mut().eval_graphs.pop();
    match evaluated {
        Ok(value) => {
            let Ok(evaluation_promise) = Promise::from_value(value) else {
                let error = ModuleError::generic("module evaluation did not return a promise");
                reject_dynamic_import_module_error(ctx, ctx_ptr, token, &error);
                return;
            };
            if let Err(error) =
                track_module_promise(ctx, &registered.modules, &canonical, &evaluation_promise)
            {
                let error = ModuleError::generic(format!("module tracking failed: {error:?}"));
                reject_dynamic_import_module_error(ctx, ctx_ptr, token, &error);
                return;
            }
            let module_ptr = ptr.as_ptr() as usize;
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
                        return Err(rquickjs::Error::Exception);
                    }
                    // SAFETY: `raw` is an owned namespace value belonging to `ctx`.
                    Ok(unsafe { Value::from_raw(ctx, raw) })
                },
            );
            let Ok(on_fulfilled) = on_fulfilled else {
                let error = ModuleError::generic("cannot create module namespace handler");
                reject_dynamic_import_module_error(ctx, ctx_ptr, token, &error);
                return;
            };
            let Ok(then) = evaluation_promise.then() else {
                let error = ModuleError::generic("cannot access module promise then method");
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
    handle_dynamic_import(
        &ctx,
        ctx_nonnull.as_ptr(),
        registered,
        basename,
        filename,
        token,
        attributes,
    );
}

enum EnsureModuleError {
    Module(ModuleError),
    Js(rquickjs::Error),
}

impl From<ModuleError> for EnsureModuleError {
    fn from(error: ModuleError) -> Self {
        Self::Module(error)
    }
}

impl From<rquickjs::Error> for EnsureModuleError {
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
) -> Result<(String, Rc<ModuleSource>, bool), EnsureModuleError> {
    if let Some(source) = registered.modules.borrow().sources.get(specifier).cloned() {
        return Ok((specifier.to_owned(), source, false));
    }
    let Some(loader) = registered.host_loader() else {
        return Err(ModuleError::generic(format!("module `{specifier}` is not registered")).into());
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
) -> Result<(String, NonNull<qjs::JSModuleDef>), EnsureModuleError> {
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
    match declare_module_source(ctx, &canonical, &source) {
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
        Err(EnsureModuleError::Module(error)) => Err(RQuickJsError::JsException(error.into())),
        Err(EnsureModuleError::Js(error)) => Err(map_engine_error(ctx, error)),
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
        Err(EnsureModuleError::Module(error)) => {
            let exception: ExceptionInfo = error.into();
            registered
                .modules
                .borrow_mut()
                .set_status(specifier, ModuleStatus::Rejected(exception));
            return Ok(());
        }
        Err(EnsureModuleError::Js(error)) => {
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
    let graph = modules.borrow().module_graph(graph_root);
    modules.borrow_mut().eval_graphs.push(graph);
    let evaluated = eval_module_ptr(ctx, ptr);
    let _ = modules.borrow_mut().eval_graphs.pop();
    let value = match evaluated {
        Ok(value) => value,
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
    track_module_promise(ctx, modules, status_specifier, &promise)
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
        Err(EnsureModuleError::Module(error)) => return Err(throw_module_error(ctx, &error)),
        Err(EnsureModuleError::Js(error)) => return Err(error),
    };
    if registered.modules.borrow().is_in_active_graph(&canonical) {
        return module_namespace(ctx, ptr);
    }
    let graph = registered.modules.borrow().module_graph(&canonical);
    registered.modules.borrow_mut().eval_graphs.push(graph);
    let evaluated = eval_module_ptr(ctx, ptr);
    let _ = registered.modules.borrow_mut().eval_graphs.pop();
    let value = evaluated?;
    let promise = Promise::from_value(value)
        .map_err(|_| Exception::throw_message(ctx, "module evaluation did not return a promise"))?;
    match promise.state() {
        PromiseState::Resolved => {
            let namespace = module_namespace(ctx, ptr)?;
            registered
                .modules
                .borrow_mut()
                .set_graph_evaluated(&canonical);
            Ok(namespace)
        }
        PromiseState::Pending => {
            let _ = track_module_promise(ctx, &registered.modules, &canonical, &promise);
            let message = format!(
                "ERR_REQUIRE_ASYNC_MODULE\0module `{specifier}` has pending top-level await"
            );
            Err(Exception::throw_message(ctx, &message))
        }
        PromiseState::Rejected => {
            let reason = consume_rejected_promise(ctx, &promise);
            let exception = exception_details(&reason);
            registered
                .modules
                .borrow_mut()
                .set_status(&canonical, ModuleStatus::Rejected(exception));
            Err(ctx.throw(reason))
        }
    }
}

fn consume_rejected_promise<'js>(ctx: &Ctx<'js>, promise: &Promise<'js>) -> Value<'js> {
    let _ = promise.result::<Value<'js>>();
    ctx.catch()
}

fn track_module_promise<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
    specifier: &str,
    promise: &Promise<'js>,
) -> Result<(), RQuickJsError> {
    match promise.state() {
        PromiseState::Resolved => {
            modules.borrow_mut().set_graph_evaluated(specifier);
        }
        PromiseState::Rejected => {
            let exception = exception_details(&consume_rejected_promise(ctx, promise));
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
                .pending_promises
                .insert(pointer, specifier.to_owned());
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
    use super::invalid_import_specifier_line;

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
