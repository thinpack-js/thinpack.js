//! `WebAssembly` binding for the rquickjs backend.
//!
//! The heavy lifting lives in the dynamically loaded `thinpack-wasm` crate: no
//! WAMR code is linked into the binary, and the external shared library is
//! only opened when a wasm operation actually needs an engine/store. The JS
//! wrapper classes, standalone `Memory`/`Table`/`Global` implementations and
//! error classes are installed during engine setup without loading WAMR.

use std::borrow::Cow;
use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

use crate::source::ExtensionFileSource;
use rquickjs::function::Args;
use rquickjs::{
    Array, ArrayBuffer, Constructor, Ctx, Exception, Function, Object, Persistent, TypedArray,
    Value, qjs,
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use thinpack_wasm::{
    Error as WasmError, Extern, ExternRef, ExternType, FuncType, Function as WasmFunction, Global,
    GlobalType, Imports, Instance, Memory, Module, Table, TableType, TrapFrame, ValType,
    Value as WasmValue, WasmEngine, WasmStore,
};

use super::host::{ActiveContextGuard, active_context};

/// JavaScript wrapper source installed into each realm.
const WASM_SCRIPT: ExtensionFileSource = ExtensionFileSource::new_compressed(
    "thinpack:engine/wasm-script",
    thinpack_js::js_script!("rquickjs/wasm.js"),
);

fn wasm_script_source() -> &'static str {
    static SOURCE: LazyLock<Cow<'static, str>> = LazyLock::new(|| {
        WASM_SCRIPT
            .load()
            .expect("embedded WebAssembly binding source is valid")
    });
    &SOURCE
}

struct RuntimeState {
    store: Rc<WasmStore>,
    _engine: WasmEngine,
}

struct ModuleRecord {
    module: Rc<Module>,
    bytes: Rc<[u8]>,
}

struct BufferCache {
    ptr: *mut u8,
    len: usize,
    buffer: Persistent<Value<'static>>,
}

struct MemoryRecord {
    memory: Memory,
    cache: RefCell<Option<BufferCache>>,
}

struct GlobalRecord {
    global: Global,
    ty: GlobalType,
}

struct TableRecord {
    table: Table,
    ty: TableType,
    func_ids: RefCell<FxHashMap<u32, u32>>,
}

/// Per-runtime WebAssembly state shared by every realm in the runtime.
#[derive(Default)]
pub(crate) struct WasmState {
    runtime: Option<RuntimeState>,
    next_id: u32,
    modules: FxHashMap<u32, Rc<ModuleRecord>>,
    instances: Vec<Rc<Instance>>,
    funcs: FxHashMap<u32, Rc<WasmFunction>>,
    memories: FxHashMap<u32, Rc<MemoryRecord>>,
    globals: FxHashMap<u32, Rc<GlobalRecord>>,
    tables: FxHashMap<u32, Rc<TableRecord>>,
    host_refs: Vec<Persistent<Value<'static>>>,
    pending_exception: Option<Persistent<Value<'static>>>,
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
    pub(crate) fn clear(&mut self) {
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

    fn alloc_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    fn ensure_store(&mut self) -> Result<Rc<WasmStore>, String> {
        if let Some(runtime) = &self.runtime {
            return Ok(Rc::clone(&runtime.store));
        }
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

    fn intern_host_ref<'js>(&mut self, ctx: &Ctx<'js>, value: Value<'js>) -> *mut c_void {
        let index = self.host_refs.len() + 1;
        self.host_refs.push(Persistent::save(ctx, value));
        ptr::without_provenance_mut(index)
    }

    fn host_ref(&self, reference: &ExternRef) -> Option<Persistent<Value<'static>>> {
        let index = reference.host_info().addr();
        if index == 0 {
            return None;
        }
        self.host_refs.get(index - 1).cloned()
    }
}

fn unavailable_message(error: &WasmError) -> String {
    let detail = match error {
        WasmError::RuntimeUnavailable(message) => message.clone(),
        other => other.to_string(),
    };
    if detail.contains("THINPACK_WAMR_LIB") {
        format!("WebAssembly runtime is unavailable: {detail}")
    } else {
        format!(
            "WebAssembly runtime is unavailable: {detail}. Set THINPACK_WAMR_LIB to the path of a compatible WAMR shared library."
        )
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

/// Installs a lazy `globalThis.WebAssembly` proxy; the script and native
/// helpers are materialized only when the object is first accessed.
pub(crate) fn install(ctx: &Ctx<'_>, state: &Rc<RefCell<WasmState>>) -> rquickjs::Result<()> {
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
    let native = Object::new(ctx.clone())?;
    install_module_native(ctx, &native, state)?;
    install_instance_native(ctx, &native, state)?;
    install_memory_native(ctx, &native, state)?;
    install_table_native(ctx, &native, state)?;
    install_global_native(ctx, &native, state)?;
    ctx.globals().set("__thinpack_wasm_native", native)?;
    super::core::eval_script_with_name(ctx, WASM_SCRIPT.specifier, wasm_script_source()).map(|_| ())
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

fn lookup_record<T>(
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

enum PendingExport {
    Func {
        name: String,
        function: WasmFunction,
        ty: FuncType,
        function_name: String,
    },
    Memory {
        name: String,
        memory: Memory,
    },
    Global {
        name: String,
        global: Global,
        ty: GlobalType,
    },
    Table {
        name: String,
        table: Table,
        ty: TableType,
    },
}

struct ExportDescriptor {
    name: String,
    kind: &'static str,
    id: u32,
    function_name: String,
    length: usize,
    value_type: &'static str,
    mutable: bool,
    element: &'static str,
}

fn instantiate_impl<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    module_id: u32,
    normalized_imports: &Array<'js>,
) -> rquickjs::Result<Value<'js>> {
    let record = lookup_record(ctx, state, |s| &s.modules, module_id, "module")?;
    let store = ensure_store(ctx, state)?;
    let imports = resolve_imports(ctx, state, &store, &record, normalized_imports)?;
    let instance = match store.instantiate(&record.module, imports) {
        Ok(instance) => instance,
        Err(error) => return Err(map_instantiate_error(ctx, state, error)),
    };
    let func_indices = export_function_indices(&record.bytes);
    let pending = collect_exports(ctx, &instance, &func_indices)?;
    let descriptors = register_exports(state, Rc::new(instance), pending);
    export_descriptors_to_js(ctx, &descriptors)
}

fn resolve_imports<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    store: &Rc<WasmStore>,
    record: &ModuleRecord,
    normalized_imports: &Array<'js>,
) -> rquickjs::Result<Imports> {
    let module_imports = record.module.imports();
    if module_imports.len() != normalized_imports.len() {
        return Err(throw_wasm_error(
            ctx,
            "LinkError",
            "WebAssembly.Instance(): invalid import list",
        ));
    }
    let mut imports = Imports::new();
    for (index, import) in module_imports.iter().enumerate() {
        let entry_value: Value<'js> = normalized_imports.get(index)?;
        let Some(entry) = entry_value.as_object() else {
            return Err(throw_wasm_error(
                ctx,
                "LinkError",
                "WebAssembly.Instance(): invalid import entry",
            ));
        };
        let kind: String = entry.get("kind")?;
        let imported = match (&import.ty, kind.as_str()) {
            (ExternType::Func(ty), "function") => Extern::Func(create_host_function(
                ctx, state, store, ty, entry, index, import,
            )?),
            (ExternType::Global(expected), "global") => Extern::Global(create_import_global(
                ctx, state, store, *expected, entry, index, import,
            )?),
            (ExternType::Memory(_), "memory") | (ExternType::Table(_), "table") => {
                return Err(throw_wasm_error(
                    ctx,
                    "LinkError",
                    &format!(
                        "WebAssembly.Instance(): Import #{index} \"{}\" \"{}\": imported {kind} is not supported by this WebAssembly runtime",
                        import.module, import.name
                    ),
                ));
            }
            _ => {
                return Err(throw_wasm_error(
                    ctx,
                    "LinkError",
                    &format!(
                        "WebAssembly.Instance(): Import #{index} \"{}\" \"{}\": import kind mismatch",
                        import.module, import.name
                    ),
                ));
            }
        };
        imports.define(&import.module, &import.name, imported);
    }
    Ok(imports)
}

fn create_host_function<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    store: &Rc<WasmStore>,
    ty: &FuncType,
    entry: &Object<'js>,
    index: usize,
    import: &thinpack_wasm::Import,
) -> rquickjs::Result<WasmFunction> {
    let value: Value<'js> = entry.get("value")?;
    let Some(js_function) = value.into_function() else {
        return Err(throw_wasm_error(
            ctx,
            "LinkError",
            &format!(
                "WebAssembly.Instance(): Import #{index} \"{}\" \"{}\": function import requires a callable",
                import.module, import.name
            ),
        ));
    };
    let persistent = Persistent::save(ctx, js_function);
    let result_types = ty.results().to_vec();
    let state_weak = Rc::downgrade(state);
    let callback = move |args: &[WasmValue]| -> Result<Vec<WasmValue>, WasmError> {
        call_host_import(&state_weak, &persistent, &result_types, args)
    };
    store
        .host_func(ty.clone(), callback)
        .map_err(|error| map_link_error(ctx, &error, index, &import.module, &import.name))
}

fn create_import_global<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    store: &Rc<WasmStore>,
    expected: GlobalType,
    entry: &Object<'js>,
    index: usize,
    import: &thinpack_wasm::Import,
) -> rquickjs::Result<Global> {
    let value_type: String = entry.get("valueType")?;
    let mutable: bool = entry.get("mutable")?;
    let Some(actual_type) = parse_val_type(&value_type) else {
        return Err(throw_wasm_error(
            ctx,
            "LinkError",
            &format!(
                "WebAssembly.Instance(): Import #{index} \"{}\" \"{}\": invalid global import type",
                import.module, import.name
            ),
        ));
    };
    if actual_type != expected.value || mutable != expected.mutable {
        return Err(throw_wasm_error(
            ctx,
            "LinkError",
            &format!(
                "WebAssembly.Instance(): Import #{index} \"{}\" \"{}\": imported global does not match the expected type or mutability",
                import.module, import.name
            ),
        ));
    }
    let raw_value: Value<'js> = entry.get("value")?;
    let wasm_value = js_to_wasm_value(ctx, expected.value, &raw_value, state)?;
    store
        .host_global(expected, wasm_value)
        .map_err(|error| map_link_error(ctx, &error, index, &import.module, &import.name))
}

fn collect_exports(
    ctx: &Ctx<'_>,
    instance: &Instance,
    func_indices: &FxHashMap<String, u32>,
) -> rquickjs::Result<Vec<PendingExport>> {
    let mut pending = Vec::with_capacity(instance.exports().len());
    for export in instance.exports() {
        match &export.ty {
            ExternType::Func(ty) => {
                let function = instance
                    .func(&export.name)
                    .map_err(|error| throw_wasm_error(ctx, "RuntimeError", &error.to_string()))?;
                let function_name = func_indices
                    .get(&export.name)
                    .map_or_else(|| export.name.clone(), ToString::to_string);
                pending.push(PendingExport::Func {
                    name: export.name.clone(),
                    function,
                    ty: ty.clone(),
                    function_name,
                });
            }
            ExternType::Memory(_) => {
                let memory = instance
                    .memory(&export.name)
                    .map_err(|error| throw_wasm_error(ctx, "RuntimeError", &error.to_string()))?;
                pending.push(PendingExport::Memory {
                    name: export.name.clone(),
                    memory,
                });
            }
            ExternType::Global(ty) => {
                let global = instance
                    .global(&export.name)
                    .map_err(|error| throw_wasm_error(ctx, "RuntimeError", &error.to_string()))?;
                pending.push(PendingExport::Global {
                    name: export.name.clone(),
                    global,
                    ty: *ty,
                });
            }
            ExternType::Table(ty) => {
                let table = instance
                    .table(&export.name)
                    .map_err(|error| throw_wasm_error(ctx, "RuntimeError", &error.to_string()))?;
                pending.push(PendingExport::Table {
                    name: export.name.clone(),
                    table,
                    ty: *ty,
                });
            }
        }
    }
    Ok(pending)
}

fn register_exports(
    state: &Rc<RefCell<WasmState>>,
    instance: Rc<Instance>,
    pending: Vec<PendingExport>,
) -> Vec<ExportDescriptor> {
    let mut descriptors = Vec::with_capacity(pending.len());
    let mut state = state.borrow_mut();
    for export in pending {
        let id = state.alloc_id();
        match export {
            PendingExport::Func {
                name,
                function,
                ty,
                function_name,
            } => {
                let length = ty.params().len();
                state.funcs.insert(id, Rc::new(function));
                descriptors.push(ExportDescriptor {
                    name,
                    kind: "function",
                    id,
                    function_name,
                    length,
                    value_type: "",
                    mutable: false,
                    element: "",
                });
            }
            PendingExport::Memory { name, memory } => {
                state.memories.insert(
                    id,
                    Rc::new(MemoryRecord {
                        memory,
                        cache: RefCell::new(None),
                    }),
                );
                descriptors.push(ExportDescriptor {
                    name,
                    kind: "memory",
                    id,
                    function_name: String::new(),
                    length: 0,
                    value_type: "",
                    mutable: false,
                    element: "",
                });
            }
            PendingExport::Global { name, global, ty } => {
                state
                    .globals
                    .insert(id, Rc::new(GlobalRecord { global, ty }));
                descriptors.push(ExportDescriptor {
                    name,
                    kind: "global",
                    id,
                    function_name: String::new(),
                    length: 0,
                    value_type: val_type_name(ty.value),
                    mutable: ty.mutable,
                    element: "",
                });
            }
            PendingExport::Table { name, table, ty } => {
                state.tables.insert(
                    id,
                    Rc::new(TableRecord {
                        table,
                        ty,
                        func_ids: RefCell::default(),
                    }),
                );
                descriptors.push(ExportDescriptor {
                    name,
                    kind: "table",
                    id,
                    function_name: String::new(),
                    length: 0,
                    value_type: "",
                    mutable: false,
                    element: val_type_name(ty.element),
                });
            }
        }
    }
    state.instances.push(instance);
    descriptors
}

fn export_descriptors_to_js<'js>(
    ctx: &Ctx<'js>,
    descriptors: &[ExportDescriptor],
) -> rquickjs::Result<Value<'js>> {
    let array = Array::new(ctx.clone())?;
    for (index, descriptor) in descriptors.iter().enumerate() {
        let object = Object::new(ctx.clone())?;
        object.set("name", descriptor.name.as_str())?;
        object.set("kind", descriptor.kind)?;
        object.set("id", descriptor.id)?;
        match descriptor.kind {
            "function" => {
                object.set("functionName", descriptor.function_name.as_str())?;
                object.set("length", descriptor.length)?;
            }
            "global" => {
                object.set("valueType", descriptor.value_type)?;
                object.set("mutable", descriptor.mutable)?;
            }
            "table" => {
                object.set("element", descriptor.element)?;
            }
            _ => {}
        }
        array.set(index, object)?;
    }
    Ok(array.into_value())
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

fn convert_call_args<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    function: &WasmFunction,
    args: &Array<'js>,
) -> rquickjs::Result<SmallVec<[WasmValue; 8]>> {
    let params = function.ty().params();
    let mut wasm_args = SmallVec::with_capacity(params.len());
    for (index, ty) in params.iter().enumerate() {
        let value: Value<'js> = if index < args.len() {
            args.get(index)?
        } else {
            Value::new_undefined(ctx.clone())
        };
        wasm_args.push(js_to_wasm_value(ctx, *ty, &value, state)?);
    }
    Ok(wasm_args)
}

fn wasm_results_to_js<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    values: &[WasmValue],
) -> rquickjs::Result<Value<'js>> {
    match values {
        [] => Ok(Value::new_undefined(ctx.clone())),
        [value] => wasm_value_to_js(ctx, value, state),
        values => {
            let array = Array::new(ctx.clone())?;
            for (index, value) in values.iter().enumerate() {
                array.set(index, wasm_value_to_js(ctx, value, state)?)?;
            }
            Ok(array.into_value())
        }
    }
}

fn call_host_import(
    state: &Weak<RefCell<WasmState>>,
    function: &Persistent<Function<'static>>,
    result_types: &[ValType],
    args: &[WasmValue],
) -> Result<Vec<WasmValue>, WasmError> {
    let Some(ctx_ptr) = active_context() else {
        return Err(WasmError::trap(
            "no active JavaScript context for WebAssembly import",
        ));
    };
    // SAFETY: `ActiveContextGuard` keeps the QuickJS context pointer valid while
    // the synchronous wasm call runs; `from_raw` duplicates its reference for
    // the duration of this callback.
    let ctx = unsafe { Ctx::from_raw(ctx_ptr) };
    let Some(state) = state.upgrade() else {
        return Err(WasmError::trap("WebAssembly runtime state is unavailable"));
    };
    refresh_memory_buffers(&ctx, &state);
    let function = function
        .clone()
        .restore(&ctx)
        .map_err(|error| WasmError::trap(error.to_string()))?;
    let mut js_args = Args::new(ctx.clone(), args.len());
    for value in args {
        let converted = wasm_value_to_js(&ctx, value, &state)
            .map_err(|error| capture_host_error(&ctx, &state, &error))?;
        js_args
            .push_arg(converted)
            .map_err(|error| WasmError::trap(error.to_string()))?;
    }
    let returned: Value<'_> = match function.call_arg(js_args) {
        Ok(value) => value,
        Err(rquickjs::Error::Exception) => {
            capture_pending_exception(&ctx, &state);
            return Err(WasmError::trap("JavaScript import threw"));
        }
        Err(error) => return Err(WasmError::trap(error.to_string())),
    };
    let results = match result_types {
        [] => Vec::new(),
        [ty] => vec![
            js_to_wasm_value(&ctx, *ty, &returned, &state)
                .map_err(|error| capture_host_error(&ctx, &state, &error))?,
        ],
        types => {
            if !returned.is_object() {
                let error = Exception::throw_type(
                    &ctx,
                    "WebAssembly host function must return an object for multiple results",
                );
                return Err(capture_host_error(&ctx, &state, &error));
            }
            let mut results = Vec::with_capacity(types.len());
            for (index, ty) in types.iter().enumerate() {
                let result_index = u32::try_from(index)
                    .map_err(|_| capture_host_error(&ctx, &state, &rquickjs::Error::Allocation))?;
                let element = get_uint32_property(&ctx, &returned, result_index)
                    .map_err(|error| capture_host_error(&ctx, &state, &error))?;
                let converted = js_to_wasm_value(&ctx, *ty, &element, &state)
                    .map_err(|error| capture_host_error(&ctx, &state, &error))?;
                results.push(converted);
            }
            results
        }
    };
    Ok(results)
}

fn capture_pending_exception(ctx: &Ctx<'_>, state: &Rc<RefCell<WasmState>>) {
    if ctx.has_exception() {
        let exception = ctx.catch();
        state.borrow_mut().pending_exception = Some(Persistent::save(ctx, exception));
    }
}

fn capture_host_error(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmState>>,
    error: &rquickjs::Error,
) -> WasmError {
    if matches!(error, rquickjs::Error::Exception) {
        capture_pending_exception(ctx, state);
        WasmError::trap("JavaScript import conversion failed")
    } else {
        WasmError::trap(error.to_string())
    }
}

fn take_pending_exception<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
) -> Option<Value<'js>> {
    let pending = state.borrow_mut().pending_exception.take()?;
    pending.restore(ctx).ok()
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "WebAssembly f32 values are narrowed from the ToNumber f64 result"
)]
fn js_to_wasm_value<'js>(
    ctx: &Ctx<'js>,
    ty: ValType,
    value: &Value<'js>,
    state: &Rc<RefCell<WasmState>>,
) -> rquickjs::Result<WasmValue> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let raw = value.as_raw();
    match ty {
        ValType::I32 => {
            let mut out: i32 = 0;
            // SAFETY: `ctx_ptr` is the live context and `raw` is a valid value in it;
            // `JS_ToInt32` performs the standard ToInt32 coercion and does not run JS
            // callbacks beyond valueOf/toString on objects.
            let status = unsafe { qjs::JS_ToInt32(ctx_ptr, &raw mut out, raw) };
            if status != 0 {
                return Err(rquickjs::Error::Exception);
            }
            Ok(WasmValue::I32(out))
        }
        ValType::I64 => {
            let mut out: i64 = 0;
            // SAFETY: `ctx_ptr` is the live context and `raw` is a valid value in it;
            // `JS_ToBigInt64` performs the standard ToBigInt coercion.
            let status = unsafe { qjs::JS_ToBigInt64(ctx_ptr, &raw mut out, raw) };
            if status != 0 {
                return Err(rquickjs::Error::Exception);
            }
            Ok(WasmValue::I64(out))
        }
        ValType::F32 => {
            let mut out: f64 = 0.0;
            // SAFETY: `ctx_ptr` is the live context and `raw` is a valid value in it;
            // `JS_ToFloat64` performs the standard ToNumber coercion.
            let status = unsafe { qjs::JS_ToFloat64(ctx_ptr, &raw mut out, raw) };
            if status != 0 {
                return Err(rquickjs::Error::Exception);
            }
            Ok(WasmValue::F32(out as f32))
        }
        ValType::F64 => {
            let mut out: f64 = 0.0;
            // SAFETY: `ctx_ptr` is the live context and `raw` is a valid value in it.
            let status = unsafe { qjs::JS_ToFloat64(ctx_ptr, &raw mut out, raw) };
            if status != 0 {
                return Err(rquickjs::Error::Exception);
            }
            Ok(WasmValue::F64(out))
        }
        ValType::ExternRef => {
            if value.is_null() || value.is_undefined() {
                Ok(WasmValue::ExternRef(None))
            } else {
                let pointer = state.borrow_mut().intern_host_ref(ctx, value.clone());
                Ok(WasmValue::ExternRef(Some(ExternRef::new(pointer))))
            }
        }
        ValType::V128 | ValType::FuncRef => Err(Exception::throw_type(
            ctx,
            &format!("WebAssembly: unsupported value type {ty:?}"),
        )),
    }
}

fn wasm_value_to_js<'js>(
    ctx: &Ctx<'js>,
    value: &WasmValue,
    state: &Rc<RefCell<WasmState>>,
) -> rquickjs::Result<Value<'js>> {
    match value {
        WasmValue::I32(value) => Ok(Value::new_int(ctx.clone(), *value)),
        WasmValue::I64(value) => Value::new_big_int(ctx.clone(), *value),
        WasmValue::F32(value) => Ok(Value::new_float(ctx.clone(), f64::from(*value))),
        WasmValue::F64(value) => Ok(Value::new_float(ctx.clone(), *value)),
        WasmValue::ExternRef(None) | WasmValue::FuncRef(None) => Ok(Value::new_null(ctx.clone())),
        WasmValue::ExternRef(Some(reference)) => {
            let persistent = state.borrow().host_ref(reference);
            persistent.map_or_else(
                || Ok(Value::new_undefined(ctx.clone())),
                |persistent| persistent.restore(ctx),
            )
        }
        WasmValue::FuncRef(Some(_)) | WasmValue::V128(_) => Err(Exception::throw_type(
            ctx,
            "WebAssembly: value type cannot be converted to JavaScript",
        )),
    }
}

fn get_uint32_property<'js>(
    ctx: &Ctx<'js>,
    object: &Value<'js>,
    index: u32,
) -> rquickjs::Result<Value<'js>> {
    let raw = unsafe {
        // SAFETY: `ctx` is live and `object` is a valid JS value; `JS_GetPropertyUint32`
        // returns an owned value or an exception.
        qjs::JS_GetPropertyUint32(ctx.as_raw().as_ptr(), object.as_raw(), index)
    };
    // SAFETY: reading the tag of a raw value does not touch any references.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `raw` is a newly owned value in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), raw) })
}

fn refresh_memory_buffers(ctx: &Ctx<'_>, state: &Rc<RefCell<WasmState>>) {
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

fn memory_grow_impl(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmState>>,
    memory_id: u32,
    delta: u32,
) -> rquickjs::Result<u32> {
    let record = lookup_record(ctx, state, |s| &s.memories, memory_id, "memory")?;
    if delta == 0 {
        return Ok(record.memory.size());
    }
    match record.memory.grow(delta) {
        Ok(previous) => {
            refresh_memory_buffers(ctx, state);
            Ok(previous)
        }
        Err(WasmError::MemoryGrowFailed) => Err(Exception::throw_message(
            ctx,
            "WebAssembly.Memory.grow is not supported by this WebAssembly runtime",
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

fn map_table_error(ctx: &Ctx<'_>, error: &WasmError) -> rquickjs::Error {
    match error {
        WasmError::IndexOutOfBounds { index, size } => Exception::throw_range(
            ctx,
            &format!("WebAssembly.Table: invalid address {index} in table of size {size}"),
        ),
        WasmError::TypeMismatch { .. } | WasmError::UnsupportedValue(_) => {
            Exception::throw_type(ctx, &error.to_string())
        }
        other => throw_wasm_error(ctx, "RuntimeError", &other.to_string()),
    }
}

fn map_global_error(ctx: &Ctx<'_>, error: &WasmError) -> rquickjs::Error {
    match error {
        WasmError::ImmutableGlobal => Exception::throw_type(
            ctx,
            "set WebAssembly.Global.value): Can't set the value of an immutable global.",
        ),
        WasmError::TypeMismatch { .. } | WasmError::UnsupportedValue(_) => {
            Exception::throw_type(ctx, &error.to_string())
        }
        other => throw_wasm_error(ctx, "RuntimeError", &other.to_string()),
    }
}

fn map_compile_error(ctx: &Ctx<'_>, error: &WasmError, operation: &str) -> rquickjs::Error {
    match error {
        WasmError::Compile(message) => {
            throw_wasm_error(ctx, "CompileError", &format!("{operation}: {message}"))
        }
        WasmError::RuntimeUnavailable(_) | WasmError::RuntimeCreationFailed => {
            Exception::throw_message(ctx, &unavailable_message(error))
        }
        other => throw_wasm_error(ctx, "CompileError", &format!("{operation}: {other}")),
    }
}

fn map_link_error(
    ctx: &Ctx<'_>,
    error: &WasmError,
    index: usize,
    module: &str,
    name: &str,
) -> rquickjs::Error {
    let detail = match error {
        WasmError::ImportTypeMismatch { .. } => {
            format!(
                "WebAssembly.Instance(): Import #{index} \"{module}\" \"{name}\": imported value has an incompatible type"
            )
        }
        other => {
            format!("WebAssembly.Instance(): Import #{index} \"{module}\" \"{name}\": {other}")
        }
    };
    throw_wasm_error(ctx, "LinkError", &detail)
}

fn map_instantiate_error(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmState>>,
    error: WasmError,
) -> rquickjs::Error {
    if let Some(exception) = take_pending_exception(ctx, state) {
        return ctx.throw(exception);
    }
    match error {
        WasmError::ImportMissing { module, name } => throw_wasm_error(
            ctx,
            "LinkError",
            &format!("WebAssembly.Instance(): missing import {module}.{name}"),
        ),
        WasmError::ImportTypeMismatch { module, name } => throw_wasm_error(
            ctx,
            "LinkError",
            &format!("WebAssembly.Instance(): incompatible import {module}.{name}"),
        ),
        WasmError::UnsupportedImport { module, name, .. } => throw_wasm_error(
            ctx,
            "LinkError",
            &format!(
                "WebAssembly.Instance(): imported memory/table {module}.{name} is not supported"
            ),
        ),
        WasmError::StoreMismatch => throw_wasm_error(
            ctx,
            "LinkError",
            "WebAssembly.Instance(): module belongs to another store",
        ),
        WasmError::Instantiate(message) => {
            if message == "WebAssembly instantiation failed" {
                throw_wasm_error(ctx, "LinkError", &message)
            } else {
                throw_wasm_error(ctx, "RuntimeError", clean_trap_message(&message))
            }
        }
        WasmError::Trap { message, frames } => {
            throw_wasm_trap(ctx, clean_trap_message(&message), &frames)
        }
        WasmError::Compile(message) => throw_wasm_error(
            ctx,
            "CompileError",
            &format!("WebAssembly.instantiate(): {message}"),
        ),
        WasmError::RuntimeUnavailable(_) | WasmError::RuntimeCreationFailed => {
            Exception::throw_message(ctx, &unavailable_message(&error))
        }
        other => Exception::throw_message(ctx, &other.to_string()),
    }
}

fn map_call_error(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmState>>,
    error: &WasmError,
) -> rquickjs::Error {
    if let Some(exception) = take_pending_exception(ctx, state) {
        return ctx.throw(exception);
    }
    match error {
        WasmError::Trap { message, frames } => {
            throw_wasm_trap(ctx, clean_trap_message(message), frames)
        }
        WasmError::UnsupportedValue(ty) => {
            Exception::throw_type(ctx, &format!("WebAssembly: unsupported value type {ty:?}"))
        }
        WasmError::RuntimeUnavailable(_) | WasmError::RuntimeCreationFailed => {
            Exception::throw_message(ctx, &unavailable_message(error))
        }
        other => throw_wasm_error(ctx, "RuntimeError", &other.to_string()),
    }
}

const fn clean_trap_message(message: &str) -> &str {
    if message.is_empty() {
        "WebAssembly trap"
    } else {
        message
    }
}

fn format_trap_stack(message: &str, existing_stack: Option<&str>, frames: &[TrapFrame]) -> String {
    use std::fmt::Write as _;

    let default_header = if message.is_empty() {
        "RuntimeError".to_owned()
    } else {
        format!("RuntimeError: {message}")
    };
    let (header, js_frames) = match existing_stack {
        Some("") | None => (default_header.as_str(), ""),
        Some(stack) if stack.starts_with("    at ") => (default_header.as_str(), stack),
        Some(stack) => match stack.split_once('\n') {
            Some(("", rest)) => (default_header.as_str(), rest),
            Some((head, rest)) => (head, rest),
            None => (stack, ""),
        },
    };
    let mut output = String::from(header);
    for frame in frames {
        let _ = write!(output, "\n    at {frame}");
    }
    let js_frames = js_frames.trim_end_matches('\n');
    if !js_frames.is_empty() {
        output.push('\n');
        output.push_str(js_frames);
    }
    output
}

fn throw_wasm_trap<'js>(ctx: &Ctx<'js>, message: &str, frames: &[TrapFrame]) -> rquickjs::Error {
    if frames.is_empty() {
        return throw_wasm_error(ctx, "RuntimeError", message);
    }
    let constructed: rquickjs::Result<Value<'js>> = (|| {
        let error = construct_wasm_error(ctx, "RuntimeError", message)?;
        if let Some(object) = error.as_object() {
            let existing: Option<String> = object.get("stack").ok();
            let formatted = format_trap_stack(message, existing.as_deref(), frames);
            let _ = object.set("stack", formatted);
        }
        Ok(error)
    })();
    match constructed {
        Ok(error) => ctx.throw(error),
        Err(rquickjs::Error::Exception) => rquickjs::Error::Exception,
        Err(_) => Exception::throw_message(ctx, message),
    }
}

fn construct_wasm_error<'js>(
    ctx: &Ctx<'js>,
    class_name: &str,
    message: &str,
) -> rquickjs::Result<Value<'js>> {
    let globals = ctx.globals();
    let webassembly: Object<'js> = globals.get("WebAssembly")?;
    let constructor: Constructor<'js> = webassembly.get(class_name)?;
    constructor.construct((message,))
}

fn throw_wasm_error(ctx: &Ctx<'_>, class_name: &str, message: &str) -> rquickjs::Error {
    match construct_wasm_error(ctx, class_name, message) {
        Ok(error) => ctx.throw(error),
        Err(rquickjs::Error::Exception) => rquickjs::Error::Exception,
        Err(_) => Exception::throw_message(ctx, message),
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

const fn val_type_name(ty: ValType) -> &'static str {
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

fn parse_val_type(name: &str) -> Option<ValType> {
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

fn read_leb(bytes: &[u8], mut offset: usize) -> Option<(u32, usize)> {
    let start = offset;
    let mut result = 0_u32;
    let mut shift = 0_u32;
    while offset < bytes.len() && shift < 35 {
        let byte = bytes[offset];
        offset += 1;
        if shift == 28 && (byte & 0xf0) != 0 {
            return None;
        }
        result |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some((result, offset - start));
        }
        shift += 7;
    }
    None
}

fn wasm_section_bytes(bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut sections = Vec::new();
    if bytes.len() < 8 || &bytes[..4] != b"\0asm" {
        return sections;
    }
    let mut offset = 8;
    while offset < bytes.len() {
        let id = bytes[offset];
        offset += 1;
        let Some((size, len)) = read_leb(bytes, offset) else {
            break;
        };
        offset += len;
        let Some(end) = offset.checked_add(size as usize) else {
            break;
        };
        if end > bytes.len() {
            break;
        }
        sections.push((id, &bytes[offset..end]));
        offset = end;
    }
    sections
}

fn export_function_indices(bytes: &[u8]) -> FxHashMap<String, u32> {
    let mut indices = FxHashMap::default();
    for (id, section) in wasm_section_bytes(bytes) {
        if id != 7 {
            continue;
        }
        let Some((count, mut offset)) = read_leb(section, 0) else {
            continue;
        };
        for _ in 0..count {
            let Some((name_len, len)) = read_leb(section, offset) else {
                break;
            };
            offset += len;
            let Some(name_end) = offset
                .checked_add(name_len as usize)
                .filter(|end| *end <= section.len())
            else {
                break;
            };
            let name = String::from_utf8_lossy(&section[offset..name_end]).into_owned();
            offset = name_end;
            let Some(&kind) = section.get(offset) else {
                break;
            };
            offset += 1;
            let Some((index, len)) = read_leb(section, offset) else {
                break;
            };
            offset += len;
            if kind == 0 {
                indices.insert(name, index);
            }
        }
    }
    indices
}

fn custom_sections<'a>(bytes: &'a [u8], wanted: &str) -> Vec<&'a [u8]> {
    let mut result = Vec::new();
    for (id, section) in wasm_section_bytes(bytes) {
        if id != 0 {
            continue;
        }
        let Some((name_len, name_offset)) = read_leb(section, 0) else {
            continue;
        };
        let Some(name_end) = name_offset
            .checked_add(name_len as usize)
            .filter(|end| *end <= section.len())
        else {
            continue;
        };
        if String::from_utf8_lossy(&section[name_offset..name_end]) == wanted {
            result.push(&section[name_end..]);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use thinpack_wasm::TrapFrame;

    use super::{format_trap_stack, read_leb};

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
}
