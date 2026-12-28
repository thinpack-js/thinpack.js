//! `WebAssembly` binding for the rquickjs backend.
//!
//! The heavy lifting lives in the dynamically loaded `thinpack-wasm` crate: no
//! WAMR code is linked into the binary, and the external shared library is
//! only opened when a wasm operation actually needs an engine/store. The JS
//! wrapper classes, standalone `Memory`/`Table`/`Global` implementations and
//! error classes are installed during engine setup without loading WAMR.

mod binary;
mod errors;
mod marshaling;

use std::borrow::Cow;
use std::cell::RefCell;
use std::ptr;
use std::rc::Rc;
use std::sync::OnceLock;

use crate::source::{ExtensionFileSource, LoadedExtensionCode};
use rquickjs::{
    Array, ArrayBuffer, Ctx, Exception, Function, Object, Persistent, TypedArray, Value, qjs,
};
use rustc_hash::FxHashMap;
use thinpack_wasm::{
    Error as WasmError, ExternRef, ExternType, Function as WasmFunction, Global, GlobalType,
    Instance, Limits, Memory, Module, Table, TableType, ValType, Value as WasmValue, WasmEngine,
    WasmStore,
};

use super::host::ActiveContextGuard;
use binary::{custom_sections, export_function_indices, export_memory_indices};
use errors::{
    map_call_error, map_compile_error, map_global_error, map_instantiate_error, map_table_error,
    throw_wasm_error, unavailable_message,
};
use marshaling::{
    collect_exports, convert_call_args, export_descriptors_to_js, js_to_wasm_value,
    register_exports, resolve_imports, wasm_results_to_js, wasm_value_to_js,
};

/// JavaScript wrapper source installed into each realm.
const WASM_SCRIPT: ExtensionFileSource = ExtensionFileSource::new_compressed(
    "thinpack:engine/wasm-script",
    thinpack_js::js_script!("rquickjs/wasm.js"),
);

fn wasm_script_code() -> &'static LoadedExtensionCode {
    static CODE: OnceLock<LoadedExtensionCode> = OnceLock::new();
    CODE.get_or_init(|| {
        WASM_SCRIPT
            .load_script_code()
            .expect("embedded WebAssembly binding source is valid")
    })
}

struct RuntimeState {
    store: Rc<WasmStore>,
    _engine: WasmEngine,
}

pub(super) struct ModuleRecord {
    pub(super) module: Rc<Module>,
    bytes: Rc<[u8]>,
}

pub(super) struct BufferCache {
    ptr: *mut u8,
    len: usize,
    buffer: Persistent<Value<'static>>,
}

pub(super) struct MemoryRecord {
    pub(super) memory: Memory,
    pub(super) cache: RefCell<Option<BufferCache>>,
}

pub(super) struct GlobalRecord {
    pub(super) global: Global,
    pub(super) ty: GlobalType,
}

pub(super) struct TableRecord {
    pub(super) table: Table,
    pub(super) ty: TableType,
    pub(super) func_ids: RefCell<FxHashMap<u32, u32>>,
}

/// Per-runtime WebAssembly state shared by every realm in the runtime.
#[derive(Default)]
pub(super) struct WasmState {
    runtime: Option<RuntimeState>,
    next_id: u32,
    modules: FxHashMap<u32, Rc<ModuleRecord>>,
    pub(super) instances: Vec<Rc<Instance>>,
    pub(super) funcs: FxHashMap<u32, Rc<WasmFunction>>,
    pub(super) memories: FxHashMap<u32, Rc<MemoryRecord>>,
    pub(super) globals: FxHashMap<u32, Rc<GlobalRecord>>,
    pub(super) tables: FxHashMap<u32, Rc<TableRecord>>,
    host_refs: Vec<Persistent<Value<'static>>>,
    pub(super) pending_exception: Option<Persistent<Value<'static>>>,
}

impl std::fmt::Debug for WasmState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WasmState")
            .field("runtime_loaded", &self.runtime.is_some())
            .field("modules", &self.modules.len())
            .field("instances", &self.instances.len())
            .finish_non_exhaustive()
    }
}

impl WasmState {
    fn clear(&mut self) {
        self.funcs.clear();
        self.memories.clear();
        self.globals.clear();
        self.tables.clear();
        self.instances.clear();
        self.modules.clear();
        self.host_refs.clear();
        self.pending_exception = None;
        self.runtime = None;
    }

    pub(super) fn alloc_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    fn ensure_store(&mut self) -> Result<Rc<WasmStore>, String> {
        if let Some(runtime) = &self.runtime {
            return Ok(Rc::clone(&runtime.store));
        }
        super::flush_pending_wasm_library(|pending| match pending {
            super::PendingWasmLibrary::Path(path) => thinpack_wasm::install_library_path(path),
            super::PendingWasmLibrary::Embedded(bytes) => {
                thinpack_wasm::install_embedded_library(bytes);
            }
            super::PendingWasmLibrary::EmbeddedLazy(loader) => {
                thinpack_wasm::install_embedded_library_loader(loader);
            }
        });
        let engine = WasmEngine::new().map_err(|error| unavailable_message(&error))?;
        let store = engine
            .store()
            .map_err(|error| unavailable_message(&error))?;
        let store = Rc::new(store);
        self.runtime = Some(RuntimeState {
            store: Rc::clone(&store),
            _engine: engine,
        });
        Ok(store)
    }

    pub(super) fn intern_host_extern_ref<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        value: Value<'js>,
    ) -> Result<ExternRef, String> {
        let store = self.ensure_store()?;
        let index = self.host_refs.len() + 1;
        self.host_refs.push(Persistent::save(ctx, value));
        Ok(store.extern_ref(ptr::without_provenance_mut(index)))
    }

    pub(super) fn host_ref(&self, reference: &ExternRef) -> Option<Persistent<Value<'static>>> {
        let index = reference.host_info().addr();
        if index == 0 {
            return None;
        }
        self.host_refs.get(index - 1).cloned()
    }
}

const WASM_LAZY_SCRIPT: &str = r#"
(() => {
  const ensure = globalThis.__thinpack_wasm_ensure;
  delete globalThis.__thinpack_wasm_ensure;
  let actual;
  const getActual = () => {
    if (actual === undefined) {
      ensure();
      actual = globalThis.WebAssembly;
    }
    return actual;
  };
  const proxy = new Proxy({}, {
    get(_target, property) {
      const value = getActual();
      return Reflect.get(value, property, value);
    },
    set(_target, property, value) {
      const actualValue = getActual();
      return Reflect.set(actualValue, property, value, actualValue);
    },
    has(_target, property) {
      return Reflect.has(getActual(), property);
    },
    ownKeys() {
      return Reflect.ownKeys(getActual());
    },
    getOwnPropertyDescriptor(_target, property) {
      return Reflect.getOwnPropertyDescriptor(getActual(), property);
    },
    defineProperty(_target, property, descriptor) {
      return Reflect.defineProperty(getActual(), property, descriptor);
    },
    deleteProperty(_target, property) {
      return Reflect.deleteProperty(getActual(), property);
    },
    getPrototypeOf() {
      return Reflect.getPrototypeOf(getActual());
    },
  });
  Object.defineProperty(globalThis, "WebAssembly", {
    value: proxy,
    writable: true,
    enumerable: false,
    configurable: true,
  });
})();
"#;

struct WasmRealmHook {
    state: Rc<RefCell<WasmState>>,
}

impl super::core::RealmHook for WasmRealmHook {
    fn install(&self, ctx: &Ctx<'_>) -> rquickjs::Result<()> {
        install(ctx, &self.state)
    }

    fn clear(&self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.clear();
        }
    }
}

fn op_install_wasm(
    ctx: &Ctx<'_>,
    _args: &[qjs::JSValue],
) -> Result<qjs::JSValue, crate::error::JsError> {
    let hook: Rc<dyn super::core::RealmHook> = Rc::new(WasmRealmHook {
        state: Rc::new(RefCell::new(WasmState::default())),
    });
    super::core::register_realm_hook(ctx, hook).map_err(|error| {
        match super::error::map_engine_error(ctx, error) {
            super::RQuickJsError::JsException(exception) => exception,
            other => crate::error::JsError::generic(other.to_string()),
        }
    })?;
    Ok(qjs::JS_UNDEFINED)
}

/// Builds the `WebAssembly` engine extension.
///
/// Registering this extension installs `globalThis.WebAssembly` in the main
/// context and every `vm.createContext()` realm created in the same runtime.
#[must_use]
pub fn wasm_extension() -> crate::Extension {
    const OPS: &[crate::OpDecl] = &[crate::OpDecl::direct_sync(
        "op_thinpack_wasm_install",
        op_install_wasm,
    )];
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new(
        "<wasm-init>",
        "__thinpack.ops.op_thinpack_wasm_install(); delete __thinpack.ops.op_thinpack_wasm_install;",
    )];
    crate::Extension {
        name: "thinpack_node_wasm",
        ops: Cow::Borrowed(OPS),
        js_files: Cow::Borrowed(STARTUP),
        ..crate::Extension::default()
    }
}

/// Installs a lazy `globalThis.WebAssembly` proxy; the script and native
/// helpers are materialized only when the object is first accessed.
fn install(ctx: &Ctx<'_>, state: &Rc<RefCell<WasmState>>) -> rquickjs::Result<()> {
    let ensure_state = Rc::clone(state);
    let ensure = Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'_>| -> rquickjs::Result<()> {
            install_eager(&call_ctx, &ensure_state)
        },
    )?;
    ctx.globals().set("__thinpack_wasm_ensure", ensure)?;
    ctx.eval::<(), _>(WASM_LAZY_SCRIPT)
}

fn install_eager(ctx: &Ctx<'_>, state: &Rc<RefCell<WasmState>>) -> rquickjs::Result<()> {
    crate::trace_capability("wasm");
    let native = Object::new(ctx.clone())?;
    install_module_native(ctx, &native, state)?;
    install_instance_native(ctx, &native, state)?;
    install_memory_native(ctx, &native, state)?;
    install_table_native(ctx, &native, state)?;
    install_global_native(ctx, &native, state)?;
    ctx.globals().set("__thinpack_wasm_native", native)?;
    super::core::eval_cached_extension_code(ctx, WASM_SCRIPT.specifier, wasm_script_code())
        .map(|_| ())
}

fn set_native<'js, P, F>(
    ctx: &Ctx<'js>,
    native: &Object<'js>,
    name: &str,
    function: F,
) -> rquickjs::Result<()>
where
    F: rquickjs::function::IntoJsFunc<'js, P> + 'js,
{
    native.set(name, Function::new(ctx.clone(), function)?)
}

fn install_module_native<'js>(
    ctx: &Ctx<'js>,
    native: &Object<'js>,
    state: &Rc<RefCell<WasmState>>,
) -> rquickjs::Result<()> {
    set_native(ctx, native, "validate", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, view: TypedArray<'js, u8>| -> rquickjs::Result<bool> {
            let store = ensure_store(&call_ctx, &state)?;
            // SAFETY: `store.validate` reads the slice synchronously without invoking JavaScript.
            let bytes = unsafe { view.as_bytes() }.unwrap_or(&[]);
            Ok(store.validate(bytes))
        }
    })?;
    set_native(ctx, native, "compile", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>,
              view: TypedArray<'js, u8>,
              operation: String|
              -> rquickjs::Result<u32> {
            compile_impl(&call_ctx, &state, &view, &operation)
        }
    })?;
    set_native(ctx, native, "moduleExportSpecs", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, module_id: u32| -> rquickjs::Result<Value<'js>> {
            module_export_specs_impl(&call_ctx, &state, module_id)
        }
    })?;
    set_native(ctx, native, "moduleImportSpecs", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, module_id: u32| -> rquickjs::Result<Value<'js>> {
            module_import_specs_impl(&call_ctx, &state, module_id)
        }
    })?;
    set_native(ctx, native, "customSections", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>,
              module_id: u32,
              section_name: String|
              -> rquickjs::Result<Value<'js>> {
            custom_sections_impl(&call_ctx, &state, module_id, &section_name)
        }
    })?;
    Ok(())
}

fn install_instance_native<'js>(
    ctx: &Ctx<'js>,
    native: &Object<'js>,
    state: &Rc<RefCell<WasmState>>,
) -> rquickjs::Result<()> {
    set_native(ctx, native, "instantiate", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>,
              module_id: u32,
              imports: Array<'js>|
              -> rquickjs::Result<Value<'js>> {
            instantiate_impl(&call_ctx, &state, module_id, &imports)
        }
    })?;
    set_native(ctx, native, "callFunction", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, func_id: u32, args: Array<'js>| -> rquickjs::Result<Value<'js>> {
            call_function_impl(&call_ctx, &state, func_id, &args)
        }
    })?;
    Ok(())
}

fn install_memory_native<'js>(
    ctx: &Ctx<'js>,
    native: &Object<'js>,
    state: &Rc<RefCell<WasmState>>,
) -> rquickjs::Result<()> {
    set_native(ctx, native, "tryCreateHostMemory", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, initial: u32, maximum: Option<u32>| -> rquickjs::Result<u32> {
            try_create_host_memory_impl(&call_ctx, &state, initial, maximum)
        }
    })?;
    set_native(ctx, native, "memoryBuffer", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, memory_id: u32| -> rquickjs::Result<Value<'js>> {
            memory_buffer_impl(&call_ctx, &state, memory_id)
        }
    })?;
    set_native(ctx, native, "memoryGrow", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, memory_id: u32, delta: u32| -> rquickjs::Result<u32> {
            memory_grow_impl(&call_ctx, &state, memory_id, delta)
        }
    })?;
    native.set(
        "detachArrayBuffer",
        super::structured_clone::detach_array_buffer_function(ctx)?,
    )
}

fn install_table_native<'js>(
    ctx: &Ctx<'js>,
    native: &Object<'js>,
    state: &Rc<RefCell<WasmState>>,
) -> rquickjs::Result<()> {
    set_native(ctx, native, "tableLength", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, table_id: u32| -> rquickjs::Result<u32> {
            let record = lookup_record(&call_ctx, &state, |s| &s.tables, table_id, "table")?;
            Ok(record.table.size())
        }
    })?;
    set_native(ctx, native, "tableGet", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, table_id: u32, index: u32| -> rquickjs::Result<Value<'js>> {
            table_get_impl(&call_ctx, &state, table_id, index)
        }
    })?;
    set_native(ctx, native, "tableSet", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>,
              table_id: u32,
              index: u32,
              value: Value<'js>|
              -> rquickjs::Result<()> {
            table_set_impl(&call_ctx, &state, table_id, index, &value)
        }
    })?;
    set_native(ctx, native, "tableGrow", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>,
              table_id: u32,
              delta: u32,
              value: Value<'js>|
              -> rquickjs::Result<u32> {
            table_grow_impl(&call_ctx, &state, table_id, delta, &value)
        }
    })
}

fn install_global_native<'js>(
    ctx: &Ctx<'js>,
    native: &Object<'js>,
    state: &Rc<RefCell<WasmState>>,
) -> rquickjs::Result<()> {
    set_native(ctx, native, "globalGet", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, global_id: u32| -> rquickjs::Result<Value<'js>> {
            let record = lookup_record(&call_ctx, &state, |s| &s.globals, global_id, "global")?;
            let value = record
                .global
                .get()
                .map_err(|error| map_global_error(&call_ctx, &error))?;
            wasm_value_to_js(&call_ctx, &value, &state)
        }
    })?;
    set_native(ctx, native, "globalSet", {
        let state = Rc::clone(state);
        move |call_ctx: Ctx<'js>, global_id: u32, value: Value<'js>| -> rquickjs::Result<()> {
            let record = lookup_record(&call_ctx, &state, |s| &s.globals, global_id, "global")?;
            let converted = js_to_wasm_value(&call_ctx, record.ty.value, &value, &state)?;
            record
                .global
                .set(converted)
                .map_err(|error| map_global_error(&call_ctx, &error))
        }
    })
}

fn ensure_store(ctx: &Ctx<'_>, state: &Rc<RefCell<WasmState>>) -> rquickjs::Result<Rc<WasmStore>> {
    let result = state.borrow_mut().ensure_store();
    result.map_err(|message| Exception::throw_message(ctx, &message))
}

fn compile_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    view: &TypedArray<'js, u8>,
    operation: &str,
) -> rquickjs::Result<u32> {
    let store = ensure_store(ctx, state)?;
    let result = {
        // SAFETY: `store.compile` and `Rc::from` read the slice synchronously
        // without invoking JavaScript.
        let bytes = unsafe { view.as_bytes() }.unwrap_or(&[]);
        store
            .compile(bytes)
            .map(|module| (module, Rc::<[u8]>::from(bytes)))
    };
    let (module, bytes) = match result {
        Ok(compiled) => compiled,
        Err(error) => return Err(map_compile_error(ctx, &error, operation)),
    };
    let record = Rc::new(ModuleRecord {
        module: Rc::new(module),
        bytes,
    });
    let mut state = state.borrow_mut();
    let id = state.alloc_id();
    state.modules.insert(id, record);
    Ok(id)
}

pub(super) fn lookup_record<T>(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmState>>,
    table: impl FnOnce(&WasmState) -> &FxHashMap<u32, Rc<T>>,
    id: u32,
    kind: &str,
) -> rquickjs::Result<Rc<T>> {
    table(&state.borrow())
        .get(&id)
        .cloned()
        .ok_or_else(|| Exception::throw_type(ctx, &format!("WebAssembly: invalid {kind} handle")))
}

fn module_export_specs_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    module_id: u32,
) -> rquickjs::Result<Value<'js>> {
    let record = lookup_record(ctx, state, |s| &s.modules, module_id, "module")?;
    let array = Array::new(ctx.clone())?;
    for (index, export) in record.module.exports().iter().enumerate() {
        let object = Object::new(ctx.clone())?;
        object.set("name", export.name.as_str())?;
        object.set("kind", extern_kind_name(export.ty.kind()))?;
        array.set(index, object)?;
    }
    Ok(array.into_value())
}

fn module_import_specs_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    module_id: u32,
) -> rquickjs::Result<Value<'js>> {
    let record = lookup_record(ctx, state, |s| &s.modules, module_id, "module")?;
    let array = Array::new(ctx.clone())?;
    for (index, import) in record.module.imports().iter().enumerate() {
        let object = Object::new(ctx.clone())?;
        object.set("module", import.module.as_str())?;
        object.set("name", import.name.as_str())?;
        object.set("kind", extern_kind_name(import.ty.kind()))?;
        if let ExternType::Global(global) = &import.ty {
            object.set("valueType", val_type_name(global.value))?;
            object.set("mutable", global.mutable)?;
        } else {
            object.set("valueType", Value::new_undefined(ctx.clone()))?;
            object.set("mutable", false)?;
        }
        array.set(index, object)?;
    }
    Ok(array.into_value())
}

fn custom_sections_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    module_id: u32,
    section_name: &str,
) -> rquickjs::Result<Value<'js>> {
    let record = lookup_record(ctx, state, |s| &s.modules, module_id, "module")?;
    let sections = custom_sections(&record.bytes, section_name);
    let array = Array::new(ctx.clone())?;
    for (index, section) in sections.iter().enumerate() {
        let buffer = ArrayBuffer::new_copy(ctx.clone(), section)?;
        array.set(index, buffer)?;
    }
    Ok(array.into_value())
}

fn instantiate_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    module_id: u32,
    normalized_imports: &Array<'js>,
) -> rquickjs::Result<Value<'js>> {
    let record = lookup_record(ctx, state, |s| &s.modules, module_id, "module")?;
    let store = ensure_store(ctx, state)?;
    let (imports, imported_memory_ids) =
        resolve_imports(ctx, state, &store, &record, normalized_imports)?;
    let result = {
        let _active = ActiveContextGuard::enter(ctx);
        store.instantiate(&record.module, imports)
    };
    refresh_memory_buffers(ctx, state);
    let instance = match result {
        Ok(instance) => instance,
        Err(error) => return Err(map_instantiate_error(ctx, state, error)),
    };
    let func_indices = export_function_indices(&record.bytes);
    let memory_indices = export_memory_indices(&record.bytes);
    let pending = collect_exports(
        ctx,
        &instance,
        &func_indices,
        &memory_indices,
        &imported_memory_ids,
    )?;
    let descriptors = register_exports(state, Rc::new(instance), pending);
    export_descriptors_to_js(ctx, &descriptors)
}

fn call_function_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    func_id: u32,
    args: &Array<'js>,
) -> rquickjs::Result<Value<'js>> {
    let function = lookup_record(ctx, state, |s| &s.funcs, func_id, "function")?;
    let wasm_args = convert_call_args(ctx, state, &function, args)?;
    let _active = ActiveContextGuard::enter(ctx);
    let result = function.call(&wasm_args);
    refresh_memory_buffers(ctx, state);
    match result {
        Ok(values) => wasm_results_to_js(ctx, state, &values),
        Err(error) => Err(map_call_error(ctx, state, &error)),
    }
}

pub(super) fn refresh_memory_buffers(ctx: &Ctx<'_>, state: &Rc<RefCell<WasmState>>) {
    let mut outdated: Vec<Persistent<Value<'static>>> = Vec::new();
    {
        let Ok(state) = state.try_borrow() else {
            return;
        };
        for record in state.memories.values() {
            let ptr = record.memory.data_ptr();
            let len = record.memory.data_size();
            let Ok(mut cache) = record.cache.try_borrow_mut() else {
                continue;
            };
            if cache
                .as_ref()
                .is_some_and(|cached| cached.ptr != ptr || cached.len != len)
                && let Some(old) = cache.take()
            {
                outdated.push(old.buffer);
            }
        }
    }
    for buffer in outdated {
        if let Ok(value) = buffer.restore(ctx) {
            // SAFETY: the old buffer is a live ArrayBuffer in this runtime;
            // detaching clears its data pointer and updates attached views.
            unsafe {
                qjs::JS_DetachArrayBuffer(ctx.as_raw().as_ptr(), value.as_raw());
            }
        }
    }
}

fn memory_buffer_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    memory_id: u32,
) -> rquickjs::Result<Value<'js>> {
    let record = lookup_record(ctx, state, |s| &s.memories, memory_id, "memory")?;
    let ptr = record.memory.data_ptr();
    let len = record.memory.data_size();
    {
        let cache = record.cache.borrow();
        if let Some(cached) = cache.as_ref()
            && cached.ptr == ptr
            && cached.len == len
        {
            let buffer = cached.buffer.clone();
            drop(cache);
            return buffer.restore(ctx);
        }
    }
    let old = record.cache.borrow_mut().take();
    if let Some(old) = old
        && let Ok(old_value) = old.buffer.restore(ctx)
    {
        // SAFETY: the old buffer is live in this runtime; detaching invalidates
        // its data pointer and attached views before WAMR memory may be reused.
        unsafe {
            qjs::JS_DetachArrayBuffer(ctx.as_raw().as_ptr(), old_value.as_raw());
        }
    }
    let value = create_external_array_buffer(ctx, ptr, len)?;
    let persistent = Persistent::save(ctx, value.clone());
    record.cache.replace(Some(BufferCache {
        ptr,
        len,
        buffer: persistent,
    }));
    Ok(value)
}

fn create_external_array_buffer<'js>(
    ctx: &Ctx<'js>,
    ptr: *mut u8,
    len: usize,
) -> rquickjs::Result<Value<'js>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    if len == 0 || ptr.is_null() {
        // SAFETY: copying zero bytes from a static empty slice is valid.
        let raw = unsafe { qjs::JS_NewArrayBufferCopy(ctx_ptr, b"".as_ptr(), 0) };
        // SAFETY: `JS_NewArrayBufferCopy` returns an owned value or an exception.
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) } == qjs::JS_TAG_EXCEPTION {
            return Err(rquickjs::Error::Exception);
        }
        // SAFETY: `raw` is a newly owned value in `ctx`.
        return Ok(unsafe { Value::from_raw(ctx.clone(), raw) });
    }
    let len = qjs::size_t::try_from(len)
        .map_err(|_| Exception::throw_range(ctx, "ArrayBuffer is too large"))?;
    // SAFETY: `ptr` points into the live WAMR linear memory owned by the
    // `Memory` handle kept alive in `WasmState`; no realloc callback is passed
    // so QuickJS never frees or reallocates the WASM memory. The cache is
    // detached whenever the observed base pointer or size changes.
    let raw = unsafe { qjs::JS_NewArrayBuffer(ctx_ptr, ptr, len, 0, None, ptr::null_mut(), false) };
    // SAFETY: `JS_NewArrayBuffer` returns an owned value or an exception.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `raw` is a newly owned value in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), raw) })
}

fn try_create_host_memory_impl(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmState>>,
    initial: u32,
    maximum: Option<u32>,
) -> rquickjs::Result<u32> {
    let Ok(store) = state.borrow_mut().ensure_store() else {
        // WAMR runtime unavailable; let `WebAssembly.Memory` fall back to
        // pure-JS standalone ArrayBuffer storage.
        return Ok(0);
    };
    let memory = match store.host_memory(Limits {
        min: initial,
        max: maximum,
    }) {
        Ok(memory) => memory,
        Err(WasmError::HostMemoryUnsupported) => return Ok(0),
        Err(WasmError::AllocationFailed) => {
            return Err(Exception::throw_range(
                ctx,
                "WebAssembly.Memory(): could not allocate memory",
            ));
        }
        Err(error) => return Err(Exception::throw_range(ctx, &error.to_string())),
    };
    let mut state = state.borrow_mut();
    let id = state.alloc_id();
    state.memories.insert(
        id,
        Rc::new(MemoryRecord {
            memory,
            cache: RefCell::new(None),
        }),
    );
    Ok(id)
}

fn detach_cached_buffer(ctx: &Ctx<'_>, record: &MemoryRecord) {
    let old = record.cache.borrow_mut().take();
    if let Some(old) = old
        && let Ok(old_value) = old.buffer.restore(ctx)
    {
        // SAFETY: `old_value` is a live ArrayBuffer in this runtime; detaching
        // clears its backing pointer and updates attached TypedArray views.
        unsafe {
            qjs::JS_DetachArrayBuffer(ctx.as_raw().as_ptr(), old_value.as_raw());
        }
    }
}

fn memory_grow_impl(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmState>>,
    memory_id: u32,
    delta: u32,
) -> rquickjs::Result<u32> {
    let record = lookup_record(ctx, state, |s| &s.memories, memory_id, "memory")?;
    match record.memory.grow(delta) {
        Ok(previous) => {
            // Detach the receiver's cached ArrayBuffer unconditionally (per
            // WebAssembly JS API spec, even `grow(0)` refreshes/detaches the
            // buffer), then refresh all live memory caches for any aliasing
            // handles that observe the new pointer or length.
            detach_cached_buffer(ctx, &record);
            refresh_memory_buffers(ctx, state);
            Ok(previous)
        }
        Err(WasmError::MemoryGrowFailed) => Err(Exception::throw_range(
            ctx,
            "WebAssembly.Memory.grow(): Unable to grow instance memory",
        )),
        Err(error) => Err(throw_wasm_error(ctx, "RuntimeError", &error.to_string())),
    }
}

fn table_get_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    table_id: u32,
    index: u32,
) -> rquickjs::Result<Value<'js>> {
    let record = lookup_record(ctx, state, |s| &s.tables, table_id, "table")?;
    match record.table.get(index) {
        Ok(WasmValue::FuncRef(None)) => {
            record.func_ids.borrow_mut().remove(&index);
            Ok(Value::new_null(ctx.clone()))
        }
        Ok(WasmValue::ExternRef(None)) => Ok(Value::new_null(ctx.clone())),
        Ok(WasmValue::FuncRef(Some(reference))) => {
            let cached = record
                .func_ids
                .borrow()
                .get(&index)
                .copied()
                .and_then(|id| {
                    state
                        .borrow()
                        .funcs
                        .get(&id)
                        .map(|function| (id, function.ty().params().len()))
                });
            let (id, length) = if let Some(cached) = cached {
                cached
            } else {
                let function = reference
                    .as_function()
                    .map_err(|error| map_table_error(ctx, &error))?;
                let length = function.ty().params().len();
                let mut state = state.borrow_mut();
                let id = state.alloc_id();
                state.funcs.insert(id, Rc::new(function));
                record.func_ids.borrow_mut().insert(index, id);
                (id, length)
            };
            let descriptor = Object::new(ctx.clone())?;
            descriptor.set("kind", "function")?;
            descriptor.set("functionName", format!("wasm-table-function[{index}]"))?;
            descriptor.set("length", length)?;
            descriptor.set("id", id)?;
            Ok(descriptor.into_value())
        }
        Ok(value) => wasm_value_to_js(ctx, &value, state),
        Err(WasmError::IndexOutOfBounds { index, size }) => Err(Exception::throw_range(
            ctx,
            &format!("WebAssembly.Table.get(): invalid address {index} in table of size {size}"),
        )),
        Err(error) => Err(map_table_error(ctx, &error)),
    }
}

fn table_set_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    table_id: u32,
    index: u32,
    value: &Value<'js>,
) -> rquickjs::Result<()> {
    let record = lookup_record(ctx, state, |s| &s.tables, table_id, "table")?;
    let converted = match record.ty.element {
        ValType::FuncRef => {
            if value.is_null() {
                WasmValue::FuncRef(None)
            } else {
                return Err(Exception::throw_type(
                    ctx,
                    "WebAssembly.Table.set(): Argument 1 is invalid for table: function-typed object must be null (if nullable) or a Wasm function object",
                ));
            }
        }
        ValType::ExternRef => js_to_wasm_value(ctx, ValType::ExternRef, value, state)?,
        other => {
            return Err(Exception::throw_type(
                ctx,
                &format!("WebAssembly.Table: unsupported element type {other:?}"),
            ));
        }
    };
    record
        .table
        .set(index, converted)
        .map_err(|error| map_table_error(ctx, &error))?;
    if matches!(record.ty.element, ValType::FuncRef) {
        record.func_ids.borrow_mut().remove(&index);
    }
    Ok(())
}

fn table_grow_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    table_id: u32,
    delta: u32,
    value: &Value<'js>,
) -> rquickjs::Result<u32> {
    let record = lookup_record(ctx, state, |s| &s.tables, table_id, "table")?;
    let initial = match record.ty.element {
        ValType::FuncRef => {
            if value.is_null() || value.is_undefined() {
                Some(WasmValue::FuncRef(None))
            } else {
                return Err(Exception::throw_type(
                    ctx,
                    "WebAssembly.Table.grow(): Argument 1 must be null or a Wasm function object",
                ));
            }
        }
        ValType::ExternRef => Some(js_to_wasm_value(ctx, ValType::ExternRef, value, state)?),
        other => {
            return Err(Exception::throw_type(
                ctx,
                &format!("WebAssembly.Table: unsupported element type {other:?}"),
            ));
        }
    };
    match record.table.grow(delta, initial) {
        Ok(previous) => Ok(previous),
        Err(WasmError::TableGrowFailed) => Err(Exception::throw_message(
            ctx,
            "WebAssembly.Table.grow is not supported by this WebAssembly runtime",
        )),
        Err(error) => Err(map_table_error(ctx, &error)),
    }
}

const fn extern_kind_name(kind: thinpack_wasm::ExternKind) -> &'static str {
    match kind {
        thinpack_wasm::ExternKind::Func => "function",
        thinpack_wasm::ExternKind::Global => "global",
        thinpack_wasm::ExternKind::Table => "table",
        thinpack_wasm::ExternKind::Memory => "memory",
    }
}

pub(super) const fn val_type_name(ty: ValType) -> &'static str {
    match ty {
        ValType::I32 => "i32",
        ValType::I64 => "i64",
        ValType::F32 => "f32",
        ValType::F64 => "f64",
        ValType::V128 => "v128",
        ValType::ExternRef => "externref",
        ValType::FuncRef => "funcref",
    }
}

pub(super) fn parse_val_type(name: &str) -> Option<ValType> {
    match name {
        "i32" => Some(ValType::I32),
        "i64" => Some(ValType::I64),
        "f32" => Some(ValType::F32),
        "f64" => Some(ValType::F64),
        "v128" => Some(ValType::V128),
        "externref" => Some(ValType::ExternRef),
        "funcref" | "anyfunc" => Some(ValType::FuncRef),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use thinpack_wasm::TrapFrame;

    use super::binary::read_leb;
    use super::errors::format_trap_stack;

    #[test]
    fn leb128_rejects_u32_overflow_in_fifth_byte() {
        assert_eq!(
            read_leb(&[0xff, 0xff, 0xff, 0xff, 0x0f], 0),
            Some((u32::MAX, 5))
        );
        assert_eq!(read_leb(&[0x80, 0x80, 0x80, 0x80, 0x10], 0), None);
        assert_eq!(read_leb(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00], 0), None);
        assert_eq!(read_leb(&[0x80], 0), None);
    }

    #[test]
    fn format_trap_stack_inserts_wasm_frames_before_js_frames() {
        let frames = [
            TrapFrame {
                func_index: 1,
                func_offset: 2,
                module_offset: 0x2a,
            },
            TrapFrame {
                func_index: 0,
                func_offset: 3,
                module_offset: 0x1f,
            },
        ];

        assert_eq!(
            format_trap_stack(
                "unreachable",
                Some("RuntimeError: unreachable\n    at outer (app.js:10:2)\n"),
                &frames,
            ),
            "RuntimeError: unreachable\n    at wasm-function[1]:0x2a\n    at wasm-function[0]:0x1f\n    at outer (app.js:10:2)"
        );
        assert_eq!(
            format_trap_stack("unreachable", Some("    at outer (app.js:10:2)\n"), &frames),
            "RuntimeError: unreachable\n    at wasm-function[1]:0x2a\n    at wasm-function[0]:0x1f\n    at outer (app.js:10:2)"
        );
        assert_eq!(
            format_trap_stack("unreachable", Some("RuntimeError: unreachable"), &frames),
            "RuntimeError: unreachable\n    at wasm-function[1]:0x2a\n    at wasm-function[0]:0x1f"
        );
    }

    fn push_u32_leb(out: &mut Vec<u8>, mut value: u32) {
        loop {
            let mut byte = u8::try_from(value & 0x7f).expect("7-bit value");
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                break;
            }
        }
    }

    fn push_i32_sleb(out: &mut Vec<u8>, mut value: i32) {
        loop {
            let mut byte = u8::try_from(value & 0x7f).expect("7-bit value");
            value >>= 7;
            let done = (value == 0 && (byte & 0x40) == 0) || (value == -1 && (byte & 0x40) != 0);
            if !done {
                byte |= 0x80;
            }
            out.push(byte);
            if done {
                break;
            }
        }
    }

    fn push_section(module: &mut Vec<u8>, id: u8, payload: &[u8]) {
        module.push(id);
        push_u32_leb(module, u32::try_from(payload.len()).expect("section len"));
        module.extend_from_slice(payload);
    }

    fn push_name(out: &mut Vec<u8>, name: &str) {
        push_u32_leb(out, u32::try_from(name.len()).expect("name len"));
        out.extend_from_slice(name.as_bytes());
    }

    fn push_limits(out: &mut Vec<u8>, min: u32, max: Option<u32>) {
        if let Some(max) = max {
            out.push(0x01);
            push_u32_leb(out, min);
            push_u32_leb(out, max);
        } else {
            out.push(0x00);
            push_u32_leb(out, min);
        }
    }

    fn js_bytes_literal(bytes: &[u8]) -> String {
        let mut out = String::from("new Uint8Array([");
        for (i, byte) in bytes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&byte.to_string());
        }
        out.push_str("])");
        out
    }

    fn build_js_imported_memory_module(
        min: u32,
        max: Option<u32>,
        with_host_hook: bool,
        active_data: Option<(u32, &[u8])>,
    ) -> Vec<u8> {
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        // Types: 0: (i32)->(i32), 1: (i32,i32)->(), 2: ()->(i32), 3: ()->()
        push_section(
            &mut wasm,
            1,
            &[
                4, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 2, 0x7f, 0x7f, 0, 0x60, 0, 1, 0x7f, 0x60, 0, 0,
            ],
        );
        // Imports: env.mem (+ optional env.grow_cb ()->())
        let mut import_sec = vec![if with_host_hook { 2 } else { 1 }];
        push_name(&mut import_sec, "env");
        push_name(&mut import_sec, "mem");
        import_sec.push(0x02);
        push_limits(&mut import_sec, min, max);
        if with_host_hook {
            push_name(&mut import_sec, "env");
            push_name(&mut import_sec, "grow_cb");
            import_sec.extend_from_slice(&[0x00, 3]);
        }
        push_section(&mut wasm, 2, &import_sec);

        let base_fn_idx: u8 = u8::from(with_host_hook);
        if with_host_hook {
            push_section(&mut wasm, 3, &[5, 0, 1, 2, 0, 0]);
        } else {
            push_section(&mut wasm, 3, &[4, 0, 1, 2, 0]);
        }

        let mut export_sec = vec![if with_host_hook { 6 } else { 5 }];
        push_name(&mut export_sec, "memory");
        export_sec.extend_from_slice(&[0x02, 0]);
        push_name(&mut export_sec, "load8");
        export_sec.extend_from_slice(&[0x00, base_fn_idx]);
        push_name(&mut export_sec, "store8");
        export_sec.extend_from_slice(&[0x00, base_fn_idx + 1]);
        push_name(&mut export_sec, "size");
        export_sec.extend_from_slice(&[0x00, base_fn_idx + 2]);
        push_name(&mut export_sec, "grow");
        export_sec.extend_from_slice(&[0x00, base_fn_idx + 3]);
        if with_host_hook {
            push_name(&mut export_sec, "grow_and_read");
            export_sec.extend_from_slice(&[0x00, base_fn_idx + 4]);
        }
        push_section(&mut wasm, 7, &export_sec);

        let mut code_sec = vec![if with_host_hook { 5 } else { 4 }];
        code_sec.extend_from_slice(&[7, 0, 0x20, 0, 0x2d, 0, 0, 0x0b]);
        code_sec.extend_from_slice(&[9, 0, 0x20, 0, 0x20, 1, 0x3a, 0, 0, 0x0b]);
        code_sec.extend_from_slice(&[4, 0, 0x3f, 0, 0x0b]);
        code_sec.extend_from_slice(&[6, 0, 0x20, 0, 0x40, 0, 0x0b]);
        if with_host_hook {
            // call 0 (env.grow_cb); local.get 0; i32.load8_u 0 0; end
            code_sec.extend_from_slice(&[9, 0, 0x10, 0, 0x20, 0, 0x2d, 0, 0, 0x0b]);
        }
        push_section(&mut wasm, 10, &code_sec);

        if let Some((offset, bytes)) = active_data {
            let mut data_sec = vec![1, 0x00, 0x41];
            push_i32_sleb(&mut data_sec, i32::try_from(offset).expect("i32 offset"));
            data_sec.push(0x0b);
            push_u32_leb(&mut data_sec, u32::try_from(bytes.len()).expect("data len"));
            data_sec.extend_from_slice(bytes);
            push_section(&mut wasm, 11, &data_sec);
        }
        wasm
    }

    fn build_js_defined_no_grow_module(min: u32, max: Option<u32>) -> Vec<u8> {
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        push_section(&mut wasm, 1, &[2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7f]);
        push_section(&mut wasm, 3, &[2, 0, 1]);
        let mut mem_sec = vec![1];
        push_limits(&mut mem_sec, min, max);
        push_section(&mut wasm, 5, &mem_sec);
        let mut export_sec = vec![3];
        push_name(&mut export_sec, "memory");
        export_sec.extend_from_slice(&[0x02, 0]);
        push_name(&mut export_sec, "load8");
        export_sec.extend_from_slice(&[0x00, 0]);
        push_name(&mut export_sec, "size");
        export_sec.extend_from_slice(&[0x00, 1]);
        push_section(&mut wasm, 7, &export_sec);
        push_section(
            &mut wasm,
            10,
            &[2, 7, 0, 0x20, 0, 0x2d, 0, 0, 0x0b, 4, 0, 0x3f, 0, 0x0b],
        );
        wasm
    }

    fn wasm_library_ready() -> bool {
        let explicit = std::env::var_os("THINPACK_WAMR_LIB").is_some_and(|v| !v.is_empty());
        match thinpack_wasm::WasmEngine::new() {
            Ok(_) => true,
            Err(thinpack_wasm::Error::RuntimeUnavailable(_)) if !explicit => false,
            Err(error) => panic!("failed to initialize WAMR: {error}"),
        }
    }

    fn new_wasm_runtime() -> crate::RuntimeCore {
        let mut core = crate::RuntimeCore::new().expect("create wasm runtime");
        core.register_extension(super::wasm_extension())
            .expect("register wasm extension");
        core
    }

    fn eval_text(core: &mut crate::RuntimeCore, source: &str) -> String {
        match core.evaluate(source).expect("evaluate string") {
            crate::OpValue::Text(text) => text,
            other => panic!("expected text result, got {other:?}"),
        }
    }

    #[test]
    fn js_host_memory_grow_and_buffer_detachment() {
        if !wasm_library_ready() {
            return;
        }
        let mut runtime = new_wasm_runtime();
        let def_bytes = build_js_defined_no_grow_module(2, Some(3));
        let reader_bytes = build_js_imported_memory_module(1, None, false, None);
        let script = format!(
            r#"
            const defInst = new WebAssembly.Instance(new WebAssembly.Module({def}));
            const defMem = defInst.exports.memory;
            const defBuf0 = defMem.buffer;
            new Uint8Array(defBuf0)[10] = 55;
            const defGrow0Prev = defMem.grow(0);
            const defBufAfter0 = defMem.buffer;
            const defGrow1Prev = defMem.grow(1);
            const defBufAfter1 = defMem.buffer;
            new Uint8Array(defBufAfter1)[2 * 65536 + 7] = 88;
            let defOverflow = "";
            try {{ defMem.grow(1); }} catch (e) {{
              defOverflow = `${{e instanceof RangeError}}:${{e.name}}`;
            }}
            const instFromExport = new WebAssembly.Instance(new WebAssembly.Module({reader}), {{
              env: {{ mem: defMem }},
            }});
            globalThis.__wasmHostGrowResult = [
              defBuf0.byteLength,
              defGrow0Prev,
              defBufAfter0.byteLength,
              defGrow1Prev,
              defBufAfter1.byteLength,
              defInst.exports.size(),
              defInst.exports.load8(10),
              defInst.exports.load8(2 * 65536 + 7),
              defOverflow,
              instFromExport.exports.memory === defMem,
              instFromExport.exports.load8(2 * 65536 + 7),
            ].join("|");
            "#,
            def = js_bytes_literal(&def_bytes),
            reader = js_bytes_literal(&reader_bytes),
        );
        runtime
            .evaluate(&script)
            .expect("evaluate host memory grow script");
        assert_eq!(
            eval_text(&mut runtime, "globalThis.__wasmHostGrowResult"),
            "0|2|0|2|196608|3|55|88|true:RangeError|true|88"
        );
    }

    #[test]
    fn js_imported_and_shared_memory_end_to_end() {
        if !wasm_library_ready() {
            return;
        }
        let mut runtime = new_wasm_runtime();
        let writer_bytes = build_js_imported_memory_module(1, Some(4), true, Some((32, b"OK")));
        let reader_bytes = build_js_imported_memory_module(1, None, false, None);
        let need_2_4_bytes = build_js_imported_memory_module(2, Some(4), false, None);
        let oob_data_bytes =
            build_js_imported_memory_module(1, Some(4), false, Some((65_536, b"x")));
        let script = format!(
            r#"
            const sharedMem = new WebAssembly.Memory({{ initial: 1, maximum: 4 }});
            const preBuf = sharedMem.buffer;
            const preView = new Uint8Array(preBuf);
            preView[0] = 42;
            preView[1] = 99;

            // Failed instantiations (LinkError on limits, LinkError on missing
            // sibling import, and RuntimeError on OOB active data segment) must
            // leave `preBuf` intact and un-detached.
            let minErr = "";
            try {{
              new WebAssembly.Instance(new WebAssembly.Module({need_2_4}), {{ env: {{ mem: sharedMem }} }});
            }} catch (e) {{ minErr = `${{e instanceof WebAssembly.LinkError}}:${{sharedMem.buffer === preBuf}}:${{preBuf.byteLength}}`; }}

            let oobErr = "";
            try {{
              new WebAssembly.Instance(new WebAssembly.Module({oob_data}), {{ env: {{ mem: sharedMem }} }});
            }} catch (e) {{ oobErr = `${{e instanceof WebAssembly.RuntimeError}}:${{sharedMem.buffer === preBuf}}:${{preBuf.byteLength}}`; }}

            const unboundedMem = new WebAssembly.Memory({{ initial: 2 }});
            const unboundedBuf = unboundedMem.buffer;
            let maxErr = "";
            try {{
              new WebAssembly.Instance(new WebAssembly.Module({need_2_4}), {{ env: {{ mem: unboundedMem }} }});
            }} catch (e) {{ maxErr = `${{e instanceof WebAssembly.LinkError}}:${{unboundedMem.buffer === unboundedBuf}}:${{unboundedBuf.byteLength}}`; }}

            let callbackGrowPrev = -1;
            const instA = new WebAssembly.Instance(new WebAssembly.Module({writer}), {{
              env: {{
                mem: sharedMem,
                grow_cb() {{
                  callbackGrowPrev = sharedMem.grow(1);
                  new Uint8Array(sharedMem.buffer)[3 * 65536 + 5] = 0x6b;
                }},
              }},
            }});
            // Instantiation MUST NOT detach `preBuf`, and `preView` immediately
            // observes active data segments written during instantiation.
            const liveBuf1 = sharedMem.buffer;
            const preBufKept = `${{liveBuf1 === preBuf}}:${{preBuf.byteLength}}:${{preView.length}}`;
            const dataSeenPreView = String.fromCharCode(preView[32], preView[33]);

            const instB = new WebAssembly.Instance(new WebAssembly.Module({reader}), {{
              env: {{ mem: sharedMem }},
            }});

            const hostGrowPrev = sharedMem.grow(1);
            const liveBuf2 = sharedMem.buffer;
            new Uint8Array(liveBuf2)[65536 + 12] = 77;
            const seenAfterHostGrow = `${{instA.exports.size()}}:${{instB.exports.size()}}:${{instB.exports.load8(65536 + 12)}}`;

            const wasmGrowPrev = instA.exports.grow(1);
            const liveBuf3 = sharedMem.buffer;
            instB.exports.store8(2 * 65536 + 3, 123);
            const seenAfterWasmGrow = `${{liveBuf2.byteLength}}:${{liveBuf3.byteLength}}:${{new Uint8Array(liveBuf3)[2 * 65536 + 3]}}`;

            const midCallByte = instA.exports.grow_and_read(3 * 65536 + 5);
            const liveBuf4 = sharedMem.buffer;
            let sharedOverflow = "";
            try {{ sharedMem.grow(1); }} catch (e) {{
              sharedOverflow = `${{e instanceof RangeError}}:${{liveBuf4.byteLength}}`;
            }}

            globalThis.__wasmSharedResult = [
              minErr, oobErr, maxErr, preBufKept,
              instA.exports.memory === sharedMem, instB.exports.memory === sharedMem,
              instA.exports.load8(0), instB.exports.load8(1), dataSeenPreView,
              hostGrowPrev, preBuf.byteLength, seenAfterHostGrow,
              wasmGrowPrev, seenAfterWasmGrow,
              callbackGrowPrev, midCallByte, liveBuf3.byteLength, liveBuf4.byteLength,
              sharedOverflow,
            ].join("|");
            "#,
            writer = js_bytes_literal(&writer_bytes),
            reader = js_bytes_literal(&reader_bytes),
            need_2_4 = js_bytes_literal(&need_2_4_bytes),
            oob_data = js_bytes_literal(&oob_data_bytes),
        );
        runtime
            .evaluate(&script)
            .expect("evaluate shared memory script");
        assert_eq!(
            eval_text(&mut runtime, "globalThis.__wasmSharedResult"),
            concat!(
                "true:true:65536|true:true:65536|true:true:131072|",
                "true:65536:65536|true|true|42|99|OK|",
                "1|0|2:2:77|2|0:196608:123|3|107|0|262144|true:262144"
            )
        );
    }

    #[test]
    fn js_zero_page_and_pre_grown_imported_memory() {
        if !wasm_library_ready() {
            return;
        }
        let mut runtime = new_wasm_runtime();
        let need_0_2_bytes = build_js_imported_memory_module(0, Some(2), false, None);
        let need_2_4_bytes = build_js_imported_memory_module(2, Some(4), false, None);
        let script = format!(
            r#"
            // 0-page host memory imported, then grown by host and wasm.
            const zeroMem = new WebAssembly.Memory({{ initial: 0, maximum: 2 }});
            const zPreBuf = zeroMem.buffer;
            const zeroInst = new WebAssembly.Instance(new WebAssembly.Module({need_0_2}), {{
              env: {{ mem: zeroMem }},
            }});
            const zBuf0 = zeroMem.buffer;
            const zSize0 = zeroInst.exports.size();
            const zGrow0 = zeroMem.grow(1);
            const zBuf1 = zeroMem.buffer;
            new Uint8Array(zBuf1)[4] = 33;
            const zRead1 = zeroInst.exports.load8(4);
            const zGrow1 = zeroInst.exports.grow(1);
            const zBuf2 = zeroMem.buffer;

            // Memory grown 1 -> 2 BEFORE instantiation keeps its ArrayBuffer
            // live across instantiation and satisfies (memory 2 4).
            const preGrown = new WebAssembly.Memory({{ initial: 1, maximum: 4 }});
            new Uint8Array(preGrown.buffer)[0] = 12;
            preGrown.grow(1);
            const preGrownBuf = preGrown.buffer;
            new Uint8Array(preGrownBuf)[65536 + 9] = 67;
            const preInst = new WebAssembly.Instance(new WebAssembly.Module({need_2_4}), {{
              env: {{ mem: preGrown }},
            }});

            globalThis.__wasmZeroPreGrown = [
              zPreBuf === zBuf0, zBuf0.byteLength, zSize0, zGrow0, zBuf1.byteLength, zRead1,
              zGrow1, zBuf2.byteLength, zeroInst.exports.size(),
              preInst.exports.memory.buffer === preGrownBuf,
              preGrownBuf.byteLength,
              preInst.exports.size(),
              preInst.exports.load8(0),
              preInst.exports.load8(65536 + 9),
              preInst.exports.memory === preGrown,
            ].join("|");
            "#,
            need_0_2 = js_bytes_literal(&need_0_2_bytes),
            need_2_4 = js_bytes_literal(&need_2_4_bytes),
        );
        runtime
            .evaluate(&script)
            .expect("evaluate zero/pre-grown memory script");
        assert_eq!(
            eval_text(&mut runtime, "globalThis.__wasmZeroPreGrown"),
            "true|0|0|0|0|33|1|131072|2|true|131072|2|12|67|true"
        );
    }
}
