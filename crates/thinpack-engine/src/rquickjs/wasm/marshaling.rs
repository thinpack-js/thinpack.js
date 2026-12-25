//! Import resolution, export registration, and JS/WebAssembly value conversion.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use rquickjs::function::Args;
use rquickjs::{Array, Ctx, Exception, Function, Object, Persistent, Value, qjs};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use thinpack_wasm::{
    Error as WasmError, Extern, ExternType, FuncType, Function as WasmFunction, Global, GlobalType,
    Imports, Instance, Memory, Table, TableType, ValType, Value as WasmValue, WasmStore,
};

use super::super::host::active_context;
use super::errors::{map_link_error, throw_wasm_error};
use super::{
    GlobalRecord, MemoryRecord, ModuleRecord, TableRecord, WasmState, lookup_record,
    parse_val_type, refresh_memory_buffers, val_type_name,
};

pub(super) enum PendingExport {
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
    ExistingMemory {
        name: String,
        id: u32,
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

pub(super) struct ExportDescriptor {
    name: String,
    kind: &'static str,
    id: u32,
    function_name: String,
    length: usize,
    value_type: &'static str,
    mutable: bool,
    element: &'static str,
}

pub(super) fn resolve_imports<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmState>>,
    store: &Rc<WasmStore>,
    record: &ModuleRecord,
    normalized_imports: &Array<'js>,
) -> rquickjs::Result<(Imports, Vec<u32>)> {
    let module_imports = record.module.imports();
    if module_imports.len() != normalized_imports.len() {
        return Err(throw_wasm_error(
            ctx,
            "LinkError",
            "WebAssembly.Instance(): invalid import list",
        ));
    }
    let mut imports = Imports::new();
    let mut imported_memory_ids = Vec::new();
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
            (ExternType::Memory(expected), "memory") => {
                let memory_id: u32 = entry.get("id")?;
                let record = lookup_record(ctx, state, |s| &s.memories, memory_id, "memory")?;
                let cloned = record.memory.try_clone().map_err(|error| {
                    map_link_error(ctx, &error, index, &import.module, &import.name)
                })?;
                if !memory_limits_match(cloned.size(), cloned.ty().limits.max, expected.limits) {
                    return Err(throw_wasm_error(
                        ctx,
                        "LinkError",
                        &format!(
                            "WebAssembly.Instance(): Import #{index} \"{}\" \"{}\": imported memory has incompatible limits",
                            import.module, import.name
                        ),
                    ));
                }
                imported_memory_ids.push(memory_id);
                Extern::Memory(cloned)
            }
            (ExternType::Table(_), "table") => {
                return Err(throw_wasm_error(
                    ctx,
                    "LinkError",
                    &format!(
                        "WebAssembly.Instance(): Import #{index} \"{}\" \"{}\": imported table is not supported by this WebAssembly runtime",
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
    Ok((imports, imported_memory_ids))
}

const fn memory_limits_match(
    actual_pages: u32,
    actual_max: Option<u32>,
    expected: thinpack_wasm::Limits,
) -> bool {
    if actual_pages < expected.min {
        return false;
    }
    match (expected.max, actual_max) {
        (None, _) => true,
        (Some(expected_max), Some(actual_max)) => actual_max <= expected_max,
        (Some(_), None) => false,
    }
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

pub(super) fn collect_exports(
    ctx: &Ctx<'_>,
    instance: &Instance,
    func_indices: &FxHashMap<String, u32>,
    memory_indices: &FxHashMap<String, u32>,
    imported_memory_ids: &[u32],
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
                if let Some(&mem_idx) = memory_indices.get(&export.name)
                    && let Some(&existing_id) = usize::try_from(mem_idx)
                        .ok()
                        .and_then(|idx| imported_memory_ids.get(idx))
                {
                    pending.push(PendingExport::ExistingMemory {
                        name: export.name.clone(),
                        id: existing_id,
                    });
                    continue;
                }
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

pub(super) fn register_exports(
    state: &Rc<RefCell<WasmState>>,
    instance: Rc<Instance>,
    pending: Vec<PendingExport>,
) -> Vec<ExportDescriptor> {
    let mut descriptors = Vec::with_capacity(pending.len());
    let mut state = state.borrow_mut();
    for export in pending {
        match export {
            PendingExport::Func {
                name,
                function,
                ty,
                function_name,
            } => {
                let id = state.alloc_id();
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
                let id = state.alloc_id();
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
            PendingExport::ExistingMemory { name, id } => {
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
                let id = state.alloc_id();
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
                let id = state.alloc_id();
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

pub(super) fn export_descriptors_to_js<'js>(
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

pub(super) fn convert_call_args<'js>(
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

pub(super) fn wasm_results_to_js<'js>(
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

pub(super) fn take_pending_exception<'js>(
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
pub(super) fn js_to_wasm_value<'js>(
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
                let reference = state
                    .borrow_mut()
                    .intern_host_extern_ref(ctx, value.clone())
                    .map_err(|message| Exception::throw_message(ctx, &message))?;
                Ok(WasmValue::ExternRef(Some(reference)))
            }
        }
        ValType::V128 | ValType::FuncRef => Err(Exception::throw_type(
            ctx,
            &format!("WebAssembly: unsupported value type {ty:?}"),
        )),
    }
}

pub(super) fn wasm_value_to_js<'js>(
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
