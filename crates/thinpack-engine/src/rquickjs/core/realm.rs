//! VM realms, compiled script handles, timeouts, and script/function compilation.

use std::borrow::Cow;
use std::cell::RefCell;
use std::ffi::{CString, c_int, c_void};
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Exception, Function, Object, Runtime, TypedArray, Value, qjs};
use rustc_hash::FxHashMap;

use super::super::convert::js_string_to_rust;
use super::super::modules::{CompileImportRoute, RegisteredModules};
use super::bytecode_cache::{
    VM_CACHE_HASH_LEN, bytecode_cache_hash, decode_vm_cached_data, deserialize_bytecode_function,
    encode_vm_cached_data, serialize_bytecode_function,
};
use super::{compile_global_source_owned, eval_compiled_script, eval_global_source_owned};

#[derive(Default)]
pub(super) struct ScriptTable {
    next_id: u32,
    scripts: FxHashMap<u32, CompiledScript>,
}

struct CompiledScript {
    filename: String,
    bytecode: Vec<u8>,
}

impl ScriptTable {
    fn insert(&mut self, filename: String, bytecode: Vec<u8>) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        while self.scripts.contains_key(&self.next_id) {
            self.next_id = self.next_id.wrapping_add(1).max(1);
        }
        let id = self.next_id;
        self.scripts
            .insert(id, CompiledScript { filename, bytecode });
        id
    }

    fn remove(&mut self, id: u32) {
        self.scripts.remove(&id);
    }

    fn get(&self, id: u32) -> Option<&CompiledScript> {
        self.scripts.get(&id)
    }
}

pub(crate) struct RealmTable {
    next_id: u32,
    runtime: Option<Runtime>,
    contexts: FxHashMap<u32, rquickjs::Context>,
}

impl RealmTable {
    pub(crate) fn new(runtime: Runtime) -> Self {
        Self {
            next_id: 0,
            runtime: Some(runtime),
            contexts: FxHashMap::default(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.contexts.clear();
        self.runtime = None;
    }
}

/// Per-runtime hook installed into the main context and every `vm` realm.
///
/// Extensions that expose native globals across realms register a hook here so
/// new realms created by `vm.createContext()` receive the same globals and
/// persistent `QuickJS` handles are released before `JS_FreeRuntime`.
#[cfg(feature = "wasm")]
pub(crate) trait RealmHook {
    fn install(&self, ctx: &Ctx<'_>) -> rquickjs::Result<()>;
    fn clear(&self);
}

#[cfg(feature = "wasm")]
#[derive(Default)]
pub(crate) struct RealmHooks {
    hooks: Vec<Rc<dyn RealmHook>>,
}

#[cfg(feature = "wasm")]
impl RealmHooks {
    pub(crate) fn clear(&mut self) {
        for hook in &self.hooks {
            hook.clear();
        }
        self.hooks.clear();
    }
}

#[cfg(feature = "wasm")]
struct RealmHookRegistrar {
    hooks: Rc<RefCell<RealmHooks>>,
}

// SAFETY: `RealmHookRegistrar` carries no borrowed `'js` lifetime; its owned
// `Rc<RefCell<RealmHooks>>` is removed in `RQuickJsRuntime::drop` before
// `Runtime` is freed.
#[cfg(feature = "wasm")]
unsafe impl rquickjs::JsLifetime<'_> for RealmHookRegistrar {
    type Changed<'to> = Self;
}

#[cfg(feature = "wasm")]
pub(crate) fn install_realm_hook_registrar(ctx: &Ctx<'_>, hooks: Rc<RefCell<RealmHooks>>) {
    let _ = ctx.store_userdata(RealmHookRegistrar { hooks });
}

#[cfg(feature = "wasm")]
pub(crate) fn remove_realm_hook_registrar(ctx: &Ctx<'_>) {
    let _ = ctx.remove_userdata::<RealmHookRegistrar>();
}

#[cfg(feature = "wasm")]
pub(crate) fn register_realm_hook(ctx: &Ctx<'_>, hook: Rc<dyn RealmHook>) -> rquickjs::Result<()> {
    hook.install(ctx)?;
    if let Some(registrar) = ctx.userdata::<RealmHookRegistrar>() {
        registrar.hooks.borrow_mut().hooks.push(hook);
    }
    Ok(())
}

#[cfg(feature = "wasm")]
fn install_realm_hooks(hooks: &RefCell<RealmHooks>, ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let len = hooks.borrow().hooks.len();
    for index in 0..len {
        let hook = hooks.borrow().hooks.get(index).cloned();
        if let Some(hook) = hook {
            hook.install(ctx)?;
        }
    }
    Ok(())
}

pub(super) fn realm_create_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
    #[cfg(feature = "wasm")] realm_hooks: Rc<RefCell<RealmHooks>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, _codegen_strings: Opt<bool>| -> rquickjs::Result<Value<'js>> {
            let Some(runtime) = realms.borrow().runtime.clone() else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "cannot create JavaScript realm after runtime teardown",
                ));
            };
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
            let context = unsafe { rquickjs::Context::from_raw(raw_context, runtime) };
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
            #[cfg(feature = "wasm")]
            install_realm_hooks(&realm_hooks, &realm_ctx)?;
            let global = realm_ctx.globals().into_value();
            let out = Array::new(call_ctx.clone())?;
            out.set(0, id)?;
            out.set(1, global)?;
            Ok(out.into_value())
        },
    )
}

pub(super) fn realm_destroy_function<'js>(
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

#[derive(Default)]
pub(super) struct ScriptTimeoutState {
    active: RefCell<Vec<ScriptTimeout>>,
}

struct ScriptTimeout {
    deadline: Instant,
    timeout_ms: u32,
}

impl ScriptTimeoutState {
    fn expired(&self, now: Instant) -> bool {
        self.active
            .try_borrow()
            .is_ok_and(|active| active.iter().any(|entry| entry.deadline <= now))
    }

    fn expiring_timeout_ms(&self) -> Option<u32> {
        let now = Instant::now();
        self.active
            .borrow()
            .iter()
            .filter(|entry| entry.deadline <= now)
            .min_by_key(|entry| entry.deadline)
            .map(|entry| entry.timeout_ms)
    }
}

unsafe extern "C" fn script_timeout_interrupt(
    _ctx: *mut qjs::JSContext,
    opaque: *mut c_void,
) -> c_int {
    // SAFETY: `ScriptTimeoutGuard` keeps the pointed-to state alive and pins the
    // interrupt handler only while `opaque` is valid.
    let state = unsafe { &*opaque.cast::<ScriptTimeoutState>() };
    c_int::from(state.expired(Instant::now()))
}

struct ScriptTimeoutGuard {
    state: Rc<ScriptTimeoutState>,
    runtime: *mut qjs::JSRuntime,
    installed: bool,
}

impl ScriptTimeoutGuard {
    fn start(ctx: &Ctx<'_>, state: &Rc<ScriptTimeoutState>, timeout_ms: u32) -> Self {
        // SAFETY: `ctx` is live and `JS_GetRuntime` returns its owning runtime
        // without transferring ownership.
        let runtime = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        let installed = {
            let mut active = state.active.borrow_mut();
            let installed = active.is_empty();
            active.push(ScriptTimeout {
                deadline,
                timeout_ms,
            });
            installed
        };
        if installed {
            let opaque = Rc::as_ptr(state).cast_mut().cast::<c_void>();
            // SAFETY: `state` is owned by the closure for the lifetime of the
            // runtime, and the handler is cleared by the outermost guard before
            // that closure can be dropped.
            unsafe {
                qjs::JS_SetInterruptHandler(runtime, Some(script_timeout_interrupt), opaque);
            }
        }
        Self {
            state: Rc::clone(state),
            runtime,
            installed,
        }
    }

    fn timed_out_ms(&self) -> Option<u32> {
        self.state.expiring_timeout_ms()
    }
}

impl Drop for ScriptTimeoutGuard {
    fn drop(&mut self) {
        let empty = {
            let mut active = self.state.active.borrow_mut();
            active.pop();
            active.is_empty()
        };
        if self.installed && empty {
            // SAFETY: `runtime` belongs to the runtime whose `realmRun` callback
            // installed this guard, and the matching owned state is still alive.
            unsafe {
                qjs::JS_SetInterruptHandler(self.runtime, None, std::ptr::null_mut());
            }
        }
    }
}

fn script_timeout_error<'js>(ctx: &Ctx<'js>, timeout_ms: u32) -> rquickjs::Result<Value<'js>> {
    let exception = Exception::from_message(
        ctx.clone(),
        &format!("Script execution timed out after {timeout_ms}ms"),
    )?;
    let error = exception.as_object();
    error.set("code", "ERR_SCRIPT_EXECUTION_TIMEOUT")?;
    Ok(error.clone().into_value())
}

fn adjust_source_offsets(source: &str, line_offset: usize, column_offset: usize) -> Cow<'_, str> {
    if line_offset == 0 && column_offset == 0 {
        Cow::Borrowed(source)
    } else {
        let mut adjusted = String::with_capacity(source.len() + line_offset + column_offset);
        adjusted.extend(std::iter::repeat_n('\n', line_offset));
        adjusted.extend(std::iter::repeat_n(' ', column_offset));
        adjusted.push_str(source);
        Cow::Owned(adjusted)
    }
}

fn eval_with_timeout<'js>(
    call_ctx: &Ctx<'js>,
    target: &Ctx<'js>,
    timeouts: &Rc<ScriptTimeoutState>,
    timeout_ms: u32,
    eval: impl FnOnce() -> rquickjs::Result<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let timeout = if timeout_ms == 0 {
        None
    } else {
        Some(ScriptTimeoutGuard::start(call_ctx, timeouts, timeout_ms))
    };
    let eval_result = eval();
    let timed_out_ms = timeout.as_ref().and_then(ScriptTimeoutGuard::timed_out_ms);
    drop(timeout);
    match eval_result {
        Ok(value) => {
            if let Some(timeout_ms) = timed_out_ms {
                drop(value);
                let error = script_timeout_error(target, timeout_ms)?;
                make_eval_result(call_ctx, true, error)
            } else {
                make_eval_result(call_ctx, false, value)
            }
        }
        Err(rquickjs::Error::Exception) => {
            let thrown = target.catch();
            if let Some(timeout_ms) = timed_out_ms {
                drop(thrown);
                let error = script_timeout_error(target, timeout_ms)?;
                make_eval_result(call_ctx, true, error)
            } else {
                make_eval_result(call_ctx, true, thrown)
            }
        }
        Err(error) => Err(error),
    }
}

pub(super) fn realm_run_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
    timeouts: Rc<ScriptTimeoutState>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              id: i32,
              source: String,
              filename: String,
              line_offset: i32,
              column_offset: i32,
              timeout_ms: u32|
              -> rquickjs::Result<Value<'js>> {
            let target = target_realm_context(&call_ctx, &realms, id)?;
            let line_offset = usize::try_from(line_offset).unwrap_or(0);
            let column_offset = usize::try_from(column_offset).unwrap_or(0);
            let source = adjust_source_offsets(&source, line_offset, column_offset);
            let filename_c = CString::new(filename)?;
            eval_with_timeout(&call_ctx, &target, &timeouts, timeout_ms, || {
                eval_global_source_owned(&target, source.into_owned(), &filename_c)
            })
        },
    )
}

pub(super) fn realm_run_script_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
    scripts: Rc<RefCell<ScriptTable>>,
    registered: RegisteredModules,
    timeouts: Rc<ScriptTimeoutState>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              realm_id: i32,
              script_id: u32,
              timeout_ms: u32,
              import_id: i32,
              import_callback: Value<'js>|
              -> rquickjs::Result<Value<'js>> {
            let target = target_realm_context(&call_ctx, &realms, realm_id)?;
            let import_option = match import_id.cmp(&0) {
                std::cmp::Ordering::Less => CompileImportDynamically::DefaultLoader,
                std::cmp::Ordering::Greater => {
                    let Some(function) = import_callback.into_function() else {
                        return Err(Exception::throw_type(
                            &call_ctx,
                            "importModuleDynamically callback must be a function",
                        ));
                    };
                    CompileImportDynamically::Callback(function)
                }
                std::cmp::Ordering::Equal => CompileImportDynamically::Missing,
            };
            let filename = {
                let table = scripts.borrow();
                let Some(entry) = table.get(script_id) else {
                    return Err(Exception::throw_internal(
                        &call_ctx,
                        "compiled script handle is no longer valid",
                    ));
                };
                entry.filename.clone()
            };
            register_compile_import_route(
                &call_ctx,
                &registered,
                &filename,
                import_option,
                |callback| Ok(callback.clone()),
            )?;
            let compiled = {
                let table = scripts.borrow();
                let Some(entry) = table.get(script_id) else {
                    return Err(Exception::throw_internal(
                        &call_ctx,
                        "compiled script handle is no longer valid",
                    ));
                };
                let payload = entry.bytecode.get(VM_CACHE_HASH_LEN..).unwrap_or(&[]);
                deserialize_bytecode_function(&target, payload)
            };
            let Some(compiled) = compiled else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "failed to deserialize compiled script bytecode",
                ));
            };
            eval_with_timeout(&call_ctx, &target, &timeouts, timeout_ms, || {
                eval_compiled_script(&target, compiled)
            })
        },
    )
}

pub(super) fn realm_script_cached_data_function<'js>(
    ctx: &Ctx<'js>,
    scripts: Rc<RefCell<ScriptTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, script_id: u32| -> rquickjs::Result<Value<'js>> {
            let table = scripts.borrow();
            let Some(entry) = table.get(script_id) else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "compiled script handle is no longer valid",
                ));
            };
            let bytes = TypedArray::<u8>::new(call_ctx.clone(), entry.bytecode.as_slice())?;
            Ok(bytes.into_value())
        },
    )
}

pub(super) fn realm_destroy_script_function<'js>(
    ctx: &Ctx<'js>,
    scripts: Rc<RefCell<ScriptTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(ctx.clone(), move |script_id: u32| {
        scripts.borrow_mut().remove(script_id);
    })
}

fn make_compile_result<'js>(
    ctx: &Ctx<'js>,
    threw: bool,
    value: Value<'js>,
    cached_data: Option<&[u8]>,
    rejected: Option<bool>,
) -> rquickjs::Result<Value<'js>> {
    let out = Array::new(ctx.clone())?;
    out.set(0, threw)?;
    out.set(1, value)?;
    let cached = match cached_data {
        Some(bytes) => TypedArray::<u8>::new_copy(ctx.clone(), bytes)?.into_value(),
        None => Value::new_null(ctx.clone()),
    };
    out.set(2, cached)?;
    let rejected = rejected.map_or_else(
        || Value::new_undefined(ctx.clone()),
        |rejected| Value::new_bool(ctx.clone(), rejected),
    );
    out.set(3, rejected)?;
    Ok(out.into_value())
}

fn build_compile_wrapper_source(
    source: &str,
    parameter_names: &[String],
    line_offset: usize,
    column_offset: usize,
    extension_count: usize,
) -> String {
    let params_len: usize = parameter_names.iter().map(|name| name.len() + 1).sum();
    let mut function_source = String::with_capacity(
        source.len() + params_len + line_offset + column_offset + extension_count * 26 + 64,
    );
    if extension_count == 0 {
        function_source.push_str("(function(");
    } else {
        function_source.push_str("(function(__thinpack_exts){return function(");
    }
    for (index, name) in parameter_names.iter().enumerate() {
        if index > 0 {
            function_source.push(',');
        }
        function_source.push_str(name);
    }
    function_source.push_str("){");
    for index in 0..extension_count {
        let _ = write!(function_source, "with(__thinpack_exts[{index}]){{");
    }
    function_source.extend(std::iter::repeat_n('\n', line_offset));
    function_source.extend(std::iter::repeat_n(' ', column_offset));
    function_source.push_str(source);
    function_source.extend(std::iter::repeat_n('}', extension_count));
    if extension_count == 0 {
        function_source.push_str("})");
    } else {
        function_source.push_str("}})");
    }
    function_source
}

enum CompileImportDynamically<'js> {
    Missing,
    DefaultLoader,
    Callback(Function<'js>),
}

struct VmCompileOptions<'js> {
    line_offset: usize,
    column_offset: usize,
    cached_data: Option<Vec<u8>>,
    produce_cached_data: bool,
    import_module_dynamically: CompileImportDynamically<'js>,
}

fn parse_vm_compile_options<'js>(
    call_ctx: &Ctx<'js>,
    compile_options: &Object<'js>,
) -> rquickjs::Result<VmCompileOptions<'js>> {
    let line_offset = usize::try_from(compile_options.get::<_, i32>("lineOffset")?).unwrap_or(0);
    let column_offset =
        usize::try_from(compile_options.get::<_, i32>("columnOffset")?).unwrap_or(0);
    let cached_data = compile_options.get::<_, Value<'js>>("cachedData")?;
    let cached_data = if cached_data.is_null() || cached_data.is_undefined() {
        None
    } else {
        let view = TypedArray::<u8>::from_value(cached_data)?;
        // SAFETY: the byte slice is copied before any JavaScript can run.
        Some(unsafe { view.as_bytes() }.unwrap_or(&[]).to_vec())
    };
    let produce_cached_data = compile_options.get::<_, bool>("produceCachedData")?;
    let import_module_dynamically_id =
        compile_options.get::<_, i32>("importModuleDynamicallyId")?;
    let import_module_dynamically =
        compile_options.get::<_, Value<'js>>("importModuleDynamically")?;
    let import_module_dynamically = match import_module_dynamically_id {
        -1 => CompileImportDynamically::DefaultLoader,
        id if id > 0 => {
            let Some(function) = import_module_dynamically.as_function() else {
                return Err(Exception::throw_type(
                    call_ctx,
                    "importModuleDynamically must be a function",
                ));
            };
            CompileImportDynamically::Callback(function.clone())
        }
        _ => CompileImportDynamically::Missing,
    };
    Ok(VmCompileOptions {
        line_offset,
        column_offset,
        cached_data,
        produce_cached_data,
        import_module_dynamically,
    })
}

struct CompiledBytecode {
    compiled: qjs::JSValue,
    produced: Option<Vec<u8>>,
    rejected: Option<bool>,
}

enum CompileBytecodeOutcome<'js> {
    Compiled(CompiledBytecode),
    Thrown(Value<'js>),
}

fn compile_cached_bytecode<'js>(
    target: &Ctx<'js>,
    source: &str,
    filename: &CString,
    cache_hash: u64,
    cached_data: Option<&[u8]>,
    produce_cached_data: bool,
) -> rquickjs::Result<CompileBytecodeOutcome<'js>> {
    let mut rejected = cached_data.map(|_| true);
    let mut hit_bytes = None;
    let mut compiled = None;
    if let Some(cached) = cached_data
        && let Some(payload) = decode_vm_cached_data(cached, cache_hash)
        && let Some(value) = deserialize_bytecode_function(target, payload)
    {
        compiled = Some(value);
        rejected = Some(false);
        if produce_cached_data {
            hit_bytes = Some(cached);
        }
    }
    let compiled = match compiled {
        Some(value) => value,
        None => match compile_global_source_owned(target, source.to_owned(), filename) {
            Ok(value) => value,
            Err(rquickjs::Error::Exception) => {
                return Ok(CompileBytecodeOutcome::Thrown(target.catch()));
            }
            Err(error) => return Err(error),
        },
    };
    let produced = if produce_cached_data {
        hit_bytes.map_or_else(
            || {
                serialize_bytecode_function(target.as_raw().as_ptr(), compiled)
                    .and_then(|payload| encode_vm_cached_data(cache_hash, &payload))
            },
            |bytes| Some(bytes.to_vec()),
        )
    } else {
        None
    };
    Ok(CompileBytecodeOutcome::Compiled(CompiledBytecode {
        compiled,
        produced,
        rejected,
    }))
}

fn register_compile_import_route<'js>(
    call_ctx: &Ctx<'js>,
    registered: &RegisteredModules,
    filename: &str,
    import_module_dynamically: CompileImportDynamically<'js>,
    referrer: impl FnOnce(&Function<'js>) -> rquickjs::Result<Function<'js>>,
) -> rquickjs::Result<()> {
    let route = match import_module_dynamically {
        CompileImportDynamically::Missing => CompileImportRoute::Missing,
        CompileImportDynamically::DefaultLoader => CompileImportRoute::DefaultLoader,
        CompileImportDynamically::Callback(callback) => {
            let referrer = referrer(&callback)?;
            CompileImportRoute::callback(call_ctx, callback, referrer)
        }
    };
    registered.set_compile_import_route(filename, route);
    Ok(())
}

fn apply_context_extensions<'js>(
    target: &Ctx<'js>,
    factory: Value<'js>,
    extension_values: Vec<Value<'js>>,
) -> rquickjs::Result<Result<Value<'js>, Value<'js>>> {
    if extension_values.is_empty() {
        return Ok(Ok(factory));
    }
    let Some(factory) = factory.into_function() else {
        return Err(Exception::throw_internal(
            target,
            "failed to compile function factory",
        ));
    };
    let extension_array = Array::new(target.clone())?;
    for (index, extension) in extension_values.into_iter().enumerate() {
        extension_array.set(index, extension)?;
    }
    match factory.call::<_, Value<'js>>((extension_array,)) {
        Ok(function) => Ok(Ok(function)),
        Err(rquickjs::Error::Exception) => Ok(Err(target.catch())),
        Err(error) => Err(error),
    }
}

pub(super) fn realm_compile_script_function<'js>(
    ctx: &Ctx<'js>,
    scripts: Rc<RefCell<ScriptTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              source: String,
              filename: String,
              compile_options: Object<'js>|
              -> rquickjs::Result<Value<'js>> {
            let VmCompileOptions {
                line_offset,
                column_offset,
                cached_data,
                produce_cached_data,
                import_module_dynamically: _,
            } = parse_vm_compile_options(&call_ctx, &compile_options)?;
            let adjusted = adjust_source_offsets(&source, line_offset, column_offset);
            let Ok(filename_c) = CString::new(filename.as_str()) else {
                return Err(Exception::throw_type(&call_ctx, "Invalid filename"));
            };
            let cache_hash = bytecode_cache_hash(&filename, &adjusted);
            let bytecode = match compile_cached_bytecode(
                &call_ctx,
                &adjusted,
                &filename_c,
                cache_hash,
                cached_data.as_deref(),
                true,
            )? {
                CompileBytecodeOutcome::Compiled(bytecode) => bytecode,
                CompileBytecodeOutcome::Thrown(thrown) => {
                    return make_compile_result(&call_ctx, true, thrown, None, None);
                }
            };
            // SAFETY: `bytecode.compiled` is an owned non-exception `JSValue` returned by
            // `compile_cached_bytecode` and is not passed to `JS_EvalFunction`, so free it here.
            unsafe { qjs::JS_FreeValue(call_ctx.as_raw().as_ptr(), bytecode.compiled) };
            let Some(produced) = bytecode.produced else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "failed to serialize script bytecode",
                ));
            };
            let returned_cache = produce_cached_data.then(|| produced.clone());
            let script_id = scripts.borrow_mut().insert(filename, produced);
            make_compile_result(
                &call_ctx,
                false,
                Value::new_int(call_ctx.clone(), script_id.cast_signed()),
                returned_cache.as_deref(),
                bytecode.rejected,
            )
        },
    )
}

pub(super) fn realm_compile_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
    registered: RegisteredModules,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              id: i32,
              source: String,
              params: Array<'js>,
              extensions: Array<'js>,
              filename: String,
              compile_options: Object<'js>|
              -> rquickjs::Result<Value<'js>> {
            let VmCompileOptions {
                line_offset,
                column_offset,
                cached_data,
                produce_cached_data,
                import_module_dynamically,
            } = parse_vm_compile_options(&call_ctx, &compile_options)?;
            let target = target_realm_context(&call_ctx, &realms, id)?;
            let mut parameter_names = Vec::with_capacity(params.len());
            for parameter in params.iter::<rquickjs::String<'js>>() {
                parameter_names.push(js_string_to_rust(&parameter?)?);
            }
            let extension_values = extensions
                .iter::<Value<'js>>()
                .collect::<rquickjs::Result<Vec<_>>>()?;
            let function_source = build_compile_wrapper_source(
                &source,
                &parameter_names,
                line_offset,
                column_offset,
                extension_values.len(),
            );
            let Ok(filename_c) = CString::new(filename.as_str()) else {
                return Err(Exception::throw_type(&call_ctx, "Invalid filename"));
            };
            let cache_hash = bytecode_cache_hash(&filename, &function_source);
            let bytecode = match compile_cached_bytecode(
                &target,
                &function_source,
                &filename_c,
                cache_hash,
                cached_data.as_deref(),
                produce_cached_data,
            )? {
                CompileBytecodeOutcome::Compiled(bytecode) => bytecode,
                CompileBytecodeOutcome::Thrown(thrown) => {
                    return make_compile_result(&call_ctx, true, thrown, None, None);
                }
            };
            let factory = match eval_compiled_script(&target, bytecode.compiled) {
                Ok(factory) => factory,
                Err(rquickjs::Error::Exception) => {
                    return make_compile_result(&call_ctx, true, target.catch(), None, None);
                }
                Err(error) => return Err(error),
            };
            let function = match apply_context_extensions(&target, factory, extension_values)? {
                Ok(function) => function,
                Err(thrown) => {
                    return make_compile_result(&call_ctx, true, thrown, None, None);
                }
            };
            register_compile_import_route(
                &call_ctx,
                &registered,
                &filename,
                import_module_dynamically,
                |_| {
                    function.as_function().cloned().ok_or_else(|| {
                        Exception::throw_internal(
                            &call_ctx,
                            "failed to register dynamic import callback",
                        )
                    })
                },
            )?;
            make_compile_result(
                &call_ctx,
                false,
                function,
                bytecode.produced.as_deref(),
                bytecode.rejected,
            )
        },
    )
}
