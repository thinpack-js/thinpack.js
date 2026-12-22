use std::cell::RefCell;
use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use rquickjs::qjs;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::env::{
    CallbackInfo, HandleSlot, NAPI_FUNCTION_EXPECTED, NAPI_INVALID_ARG, NAPI_STATIC, NapiCallback,
    NapiEnv, NapiPropertyDescriptor, OwnedValue, c_bytes, napi_call, require_out, write_out,
};
use super::objects::{define_property, descriptor_slice};

static NEXT_FUNCTION_ID: AtomicU32 = AtomicU32::new(1);

thread_local! {
    static FUNCTION_REGISTRY: RefCell<FxHashMap<u32, FunctionEntry>> =
        RefCell::new(FxHashMap::default());
}

#[derive(Clone, Copy)]
struct FunctionEntry {
    env: *mut NapiEnv,
    callback: NapiCallback,
    data: *mut c_void,
    is_constructor: bool,
    function_value: Option<qjs::JSValue>,
}

pub(super) fn release_env_functions(ctx: *mut qjs::JSContext, function_ids: Vec<u32>) {
    FUNCTION_REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        for id in function_ids {
            if let Some(entry) = registry.remove(&id)
                && let Some(value) = entry.function_value
            {
                unsafe {
                    qjs::JS_FreeValue(ctx, value);
                }
            }
        }
    });
}

pub(super) fn make_function(
    env: &NapiEnv,
    callback: NapiCallback,
    data: *mut c_void,
    name: Option<&[u8]>,
    is_constructor: bool,
) -> Result<qjs::JSValue, i32> {
    let callback = callback.ok_or(NAPI_INVALID_ARG)?;
    let id = NEXT_FUNCTION_ID.fetch_add(1, Ordering::Relaxed);
    let mut entry = FunctionEntry {
        env: env.ptr(),
        callback: Some(callback),
        data,
        is_constructor,
        function_value: None,
    };
    // Addons built by napi-rs 2 pass `strlen(name) + 1`, including the trailing
    // NUL, in `length`. A JavaScript function name ends at the first NUL.
    let c_name = name
        .map(|bytes| bytes.split(|&byte| byte == 0).next().unwrap_or_default())
        .filter(|bytes| !bytes.is_empty())
        .map(CString::new)
        .transpose()
        .map_err(|_| NAPI_INVALID_ARG)?;
    let mut data_value = qjs::JS_MKVAL(qjs::JS_TAG_INT, id.cast_signed());
    let value = env.check_owned(unsafe {
        qjs::JS_NewCFunctionData2(
            env.ctx,
            Some(js_trampoline_data),
            c_name.as_ref().map_or(ptr::null(), |name| name.as_ptr()),
            0,
            0,
            1,
            &raw mut data_value,
        )
    })?;
    if is_constructor {
        unsafe {
            qjs::JS_SetConstructorBit(env.ctx, value, true);
        }
        entry.function_value = Some(unsafe { qjs::JS_DupValue(env.ctx, value) });
    }
    FUNCTION_REGISTRY.with(|registry| {
        registry.borrow_mut().insert(id, entry);
    });
    env.state.borrow_mut().function_ids.push(id);
    Ok(value)
}

unsafe extern "C" fn js_trampoline_data(
    ctx: *mut qjs::JSContext,
    this_val: qjs::JSValue,
    argc: c_int,
    arguments: *mut qjs::JSValue,
    _magic: c_int,
    func_data: *mut qjs::JSValue,
) -> qjs::JSValue {
    if func_data.is_null() {
        return qjs::JS_UNDEFINED;
    }
    let raw_id = unsafe { qjs::JS_VALUE_GET_INT(*func_data) };
    let Ok(id) = u32::try_from(raw_id) else {
        return qjs::JS_UNDEFINED;
    };
    let Some(entry) = FUNCTION_REGISTRY.with(|registry| registry.borrow().get(&id).copied()) else {
        return qjs::JS_UNDEFINED;
    };
    if entry.env.is_null() {
        return qjs::JS_UNDEFINED;
    }
    let env = unsafe { &*entry.env };
    let constructing = entry.is_constructor && unsafe { qjs::JS_IsFunction(ctx, this_val) };
    let mut owned_this = None;
    let actual_this = if constructing {
        let proto = unsafe { qjs::JS_GetPropertyStr(ctx, this_val, c"prototype".as_ptr()) };
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(proto) } == qjs::JS_TAG_EXCEPTION {
            return qjs::JS_EXCEPTION;
        }
        let object = unsafe { qjs::JS_NewObjectProto(ctx, proto) };
        unsafe {
            qjs::JS_FreeValue(ctx, proto);
        }
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(object) } == qjs::JS_TAG_EXCEPTION {
            return qjs::JS_EXCEPTION;
        }
        owned_this = Some(object);
        object
    } else {
        this_val
    };
    env.push_scope();
    let mut info = CallbackInfo {
        this_val: actual_this,
        argc: usize::try_from(argc).unwrap_or(0),
        argv: arguments,
        data: entry.data,
        new_target: constructing.then_some(this_val),
    };
    let result_handle = entry.callback.map_or(ptr::null_mut(), |callback| unsafe {
        callback(entry.env, &raw mut info)
    });
    let result = if result_handle.is_null() {
        None
    } else {
        Some(unsafe { qjs::JS_DupValue(ctx, (*result_handle).value) })
    };
    let pending = env.take_pending_exception();
    env.pop_scope();
    if let Some(exception) = pending {
        if let Some(result) = result {
            unsafe {
                qjs::JS_FreeValue(ctx, result);
            }
        }
        if let Some(owned) = owned_this {
            unsafe {
                qjs::JS_FreeValue(ctx, owned);
            }
        }
        unsafe {
            qjs::JS_Throw(ctx, exception);
        }
        return qjs::JS_EXCEPTION;
    }
    if constructing {
        if let Some(result) = result
            && unsafe { qjs::JS_VALUE_GET_TAG(result) } == qjs::JS_TAG_OBJECT
        {
            if let Some(owned) = owned_this {
                unsafe {
                    qjs::JS_FreeValue(ctx, owned);
                }
            }
            return result;
        }
        if let Some(result) = result {
            unsafe {
                qjs::JS_FreeValue(ctx, result);
            }
        }
        return owned_this.unwrap_or(qjs::JS_UNDEFINED);
    }
    result.unwrap_or(qjs::JS_UNDEFINED)
}

fn callback_arguments(
    argc: usize,
    argument_values: *const *mut HandleSlot,
) -> Result<SmallVec<[qjs::JSValue; 8]>, i32> {
    if argc == 0 {
        return Ok(SmallVec::new());
    }
    if argument_values.is_null() {
        return Err(NAPI_INVALID_ARG);
    }
    let mut arguments = SmallVec::with_capacity(argc);
    for &handle in unsafe { std::slice::from_raw_parts(argument_values, argc) } {
        arguments.push(NapiEnv::value(handle)?);
    }
    Ok(arguments)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_function(
    env: *mut NapiEnv,
    utf8name: *const c_char,
    length: usize,
    callback: NapiCallback,
    data: *mut c_void,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let name = c_bytes(utf8name, length)?;
        let function = make_function(env, callback, data, Some(name), false)?;
        env.result_handle(result, function)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_define_class(
    env: *mut NapiEnv,
    utf8name: *const c_char,
    length: usize,
    constructor: NapiCallback,
    data: *mut c_void,
    property_count: usize,
    properties: *const NapiPropertyDescriptor,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let descriptors = descriptor_slice(properties, property_count)?;
        let name = c_bytes(utf8name, length)?;
        let constructor = OwnedValue::new(
            env,
            make_function(env, constructor, data, Some(name), true)?,
        );
        let prototype =
            OwnedValue::new(env, env.check_owned(unsafe { qjs::JS_NewObject(env.ctx) })?);
        let rc = unsafe { qjs::JS_SetConstructor(env.ctx, constructor.raw(), prototype.raw()) };
        env.check_rc(rc)?;
        for descriptor in descriptors {
            let target = if descriptor.attributes & NAPI_STATIC != 0 {
                constructor.raw()
            } else {
                prototype.raw()
            };
            define_property(env, target, descriptor)?;
        }
        drop(prototype);
        env.result_handle(result, constructor.into_raw())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_call_function(
    env: *mut NapiEnv,
    recv: *mut HandleSlot,
    func: *mut HandleSlot,
    argc: usize,
    argument_values: *const *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let recv = NapiEnv::value(recv)?;
        let func = NapiEnv::value(func)?;
        if !unsafe { qjs::JS_IsFunction(env.ctx, func) } {
            return Err(NAPI_FUNCTION_EXPECTED);
        }
        let arguments = callback_arguments(argc, argument_values)?;
        let argc_i32 = i32::try_from(arguments.len()).map_err(|_| NAPI_INVALID_ARG)?;
        let result_raw = env.check_owned(unsafe {
            qjs::JS_Call(env.ctx, func, recv, argc_i32, arguments.as_ptr().cast_mut())
        })?;
        if result.is_null() {
            unsafe {
                qjs::JS_FreeValue(env.ctx, result_raw);
            }
            return Ok(());
        }
        env.result_handle(result, result_raw)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_new_instance(
    env: *mut NapiEnv,
    constructor: *mut HandleSlot,
    argc: usize,
    argument_values: *const *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let constructor = NapiEnv::value(constructor)?;
        let arguments = callback_arguments(argc, argument_values)?;
        let argc_i32 = i32::try_from(arguments.len()).map_err(|_| NAPI_INVALID_ARG)?;
        let instance = env.check_owned(unsafe {
            qjs::JS_CallConstructor2(
                env.ctx,
                constructor,
                constructor,
                argc_i32,
                arguments.as_ptr().cast_mut(),
            )
        })?;
        env.result_handle(result, instance)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_cb_info(
    env: *mut NapiEnv,
    info: *mut CallbackInfo,
    argc: *mut usize,
    values: *mut *mut HandleSlot,
    this_arg: *mut *mut HandleSlot,
    data: *mut *mut c_void,
) -> i32 {
    napi_call(env, |env| {
        if info.is_null() || (!values.is_null() && argc.is_null()) {
            return Err(NAPI_INVALID_ARG);
        }
        let info = unsafe { &*info };
        if !values.is_null() && !argc.is_null() {
            let capacity = unsafe { *argc };
            let copied = capacity.min(info.argc);
            if capacity > 0 {
                let output = unsafe { std::slice::from_raw_parts_mut(values, capacity) };
                for (index, slot) in output.iter_mut().enumerate() {
                    if index < copied && !info.argv.is_null() {
                        let raw = unsafe { *info.argv.add(index) };
                        *slot = env.make_handle_dup(raw);
                    } else {
                        *slot = env.make_handle(qjs::JS_UNDEFINED);
                    }
                }
            }
        }
        if !argc.is_null() {
            unsafe {
                *argc = info.argc;
            }
        }
        if !this_arg.is_null() {
            unsafe {
                *this_arg = env.make_handle_dup(info.this_val);
            }
        }
        if !data.is_null() {
            unsafe {
                *data = info.data;
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_new_target(
    env: *mut NapiEnv,
    info: *mut CallbackInfo,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        if info.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        require_out(result)?;
        let info = unsafe { &*info };
        let handle = info
            .new_target
            .map_or(ptr::null_mut(), |value| env.make_handle_dup(value));
        unsafe {
            *result = handle;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_instanceof(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    constructor: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        let object = NapiEnv::value(object)?;
        let constructor = NapiEnv::value(constructor)?;
        require_out(result)?;
        if !unsafe { qjs::JS_IsFunction(env.ctx, constructor) } {
            super::errors::throw_error_internal(
                env,
                "TypeError",
                Some(b"ERR_NAPI_CONS_FUNCTION"),
                b"Constructor must be a function",
            )?;
            return Err(NAPI_FUNCTION_EXPECTED);
        }
        let rc = unsafe { qjs::JS_IsInstanceOf(env.ctx, object, constructor) };
        env.check_rc(rc)?;
        write_out(result, rc != 0)
    })
}
