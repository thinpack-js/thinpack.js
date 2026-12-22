use std::ffi::c_void;

use rquickjs::qjs;

use super::env::{
    HandleSlot, NAPI_GENERIC_FAILURE, NAPI_INVALID_ARG, NapiCleanupHook, NapiEnv, NapiFinalize,
    PROP_CONFIGURABLE, RefSlot, WrapEntry, napi_call, require_object, require_out, write_out,
};

fn current_wrap_id(env: &NapiEnv, object: qjs::JSValue) -> Result<i32, i32> {
    let value = env.check_owned(unsafe { qjs::JS_GetProperty(env.ctx, object, env.wrap_atom) })?;
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    let id = if tag == qjs::JS_TAG_INT {
        unsafe { qjs::JS_VALUE_GET_INT(value) }
    } else {
        -1
    };
    unsafe {
        qjs::JS_FreeValue(env.ctx, value);
    }
    if id < 0 {
        return Err(NAPI_INVALID_ARG);
    }
    Ok(id)
}

fn unwrap_object(
    env: &NapiEnv,
    js_object: *mut HandleSlot,
    result: *mut *mut c_void,
    remove: bool,
) -> Result<(), i32> {
    let object = require_object(js_object)?;
    let id = current_wrap_id(env, object)?;
    let native = if remove {
        let entry = env
            .state
            .borrow_mut()
            .wraps
            .remove(&id)
            .ok_or(NAPI_INVALID_ARG)?;
        let rc = unsafe { qjs::JS_DeleteProperty(env.ctx, object, env.wrap_atom, 0) };
        if let Err(status) = env.check_rc(rc) {
            env.state.borrow_mut().wraps.insert(id, entry);
            return Err(status);
        }
        entry.native
    } else {
        env.state
            .borrow()
            .wraps
            .get(&id)
            .map(|entry| entry.native)
            .ok_or(NAPI_INVALID_ARG)?
    };
    if !result.is_null() {
        unsafe {
            *result = native;
        }
    }
    Ok(())
}

pub(super) fn create_reference_slot(
    env: &NapiEnv,
    value: qjs::JSValue,
    refcount: u32,
) -> *mut RefSlot {
    let mut reference = Box::new(RefSlot {
        value: unsafe { qjs::JS_DupValue(env.ctx, value) },
        refcount,
    });
    let pointer = (&raw mut *reference).cast::<RefSlot>();
    env.state
        .borrow_mut()
        .references
        .insert(pointer as usize, reference);
    pointer
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_reference(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    initial_refcount: u32,
    result: *mut *mut RefSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let raw = NapiEnv::value(value)?;
        let pointer = create_reference_slot(env, raw, initial_refcount);
        write_out(result, pointer)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_delete_reference(env: *mut NapiEnv, reference: *mut RefSlot) -> i32 {
    napi_call(env, |env| {
        if reference.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let entry = env
            .state
            .borrow_mut()
            .references
            .remove(&(reference as usize))
            .ok_or(NAPI_INVALID_ARG)?;
        unsafe {
            qjs::JS_FreeValue(env.ctx, entry.value);
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_reference_ref(
    env: *mut NapiEnv,
    reference: *mut RefSlot,
    result: *mut u32,
) -> i32 {
    napi_call(env, |env| {
        if reference.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let count = {
            let mut state = env.state.borrow_mut();
            let entry = state
                .references
                .get_mut(&(reference as usize))
                .ok_or(NAPI_INVALID_ARG)?;
            entry.refcount = entry.refcount.saturating_add(1);
            entry.refcount
        };
        if !result.is_null() {
            unsafe {
                *result = count;
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_reference_unref(
    env: *mut NapiEnv,
    reference: *mut RefSlot,
    result: *mut u32,
) -> i32 {
    napi_call(env, |env| {
        if reference.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let count = {
            let mut state = env.state.borrow_mut();
            let entry = state
                .references
                .get_mut(&(reference as usize))
                .ok_or(NAPI_INVALID_ARG)?;
            if entry.refcount == 0 {
                return Err(NAPI_GENERIC_FAILURE);
            }
            entry.refcount -= 1;
            entry.refcount
        };
        if !result.is_null() {
            unsafe {
                *result = count;
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_reference_value(
    env: *mut NapiEnv,
    reference: *mut RefSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        if reference.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        require_out(result)?;
        let value = env
            .state
            .borrow()
            .references
            .get(&(reference as usize))
            .map(|entry| entry.value)
            .ok_or(NAPI_INVALID_ARG)?;
        write_out(result, env.make_handle_dup(value))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_add_env_cleanup_hook(
    env: *mut NapiEnv,
    hook: NapiCleanupHook,
    argument: *mut c_void,
) -> i32 {
    napi_call(env, |env| {
        env.state.borrow_mut().cleanup_hooks.push((hook, argument));
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_remove_env_cleanup_hook(
    env: *mut NapiEnv,
    hook: NapiCleanupHook,
    argument: *mut c_void,
) -> i32 {
    napi_call(env, |env| {
        let mut state = env.state.borrow_mut();
        let target_fn = hook.map(|function| function as usize);
        let index = state
            .cleanup_hooks
            .iter()
            .rposition(|&(registered, arg)| {
                registered.map(|function| function as usize) == target_fn && arg == argument
            })
            .ok_or(NAPI_INVALID_ARG)?;
        state.cleanup_hooks.remove(index);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_wrap(
    env: *mut NapiEnv,
    js_object: *mut HandleSlot,
    native_object: *mut c_void,
    finalize_cb: NapiFinalize,
    finalize_hint: *mut c_void,
    result: *mut *mut RefSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(js_object)?;
        let existing_id = current_wrap_id(env, object).ok();
        let id = {
            let mut state = env.state.borrow_mut();
            if existing_id.is_some_and(|id| state.wraps.contains_key(&id)) {
                return Err(NAPI_INVALID_ARG);
            }
            state.next_wrap_id = state.next_wrap_id.wrapping_add(1).max(1);
            let id = state.next_wrap_id;
            state.wraps.insert(
                id,
                WrapEntry {
                    native: native_object,
                    finalize: finalize_cb,
                    hint: finalize_hint,
                },
            );
            id
        };
        let value = qjs::JS_MKVAL(qjs::JS_TAG_INT, id);
        let rc = unsafe {
            qjs::JS_DefinePropertyValue(env.ctx, object, env.wrap_atom, value, PROP_CONFIGURABLE)
        };
        if rc <= 0 {
            env.state.borrow_mut().wraps.remove(&id);
            return Err(if rc < 0 {
                env.capture_exception()
            } else {
                NAPI_GENERIC_FAILURE
            });
        }
        if !result.is_null() {
            let mut reference = Box::new(RefSlot {
                value: unsafe { qjs::JS_DupValue(env.ctx, object) },
                refcount: 0,
            });
            let pointer = (&raw mut *reference).cast::<RefSlot>();
            env.state
                .borrow_mut()
                .references
                .insert(pointer as usize, reference);
            unsafe {
                *result = pointer;
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_unwrap(
    env: *mut NapiEnv,
    js_object: *mut HandleSlot,
    result: *mut *mut c_void,
) -> i32 {
    napi_call(env, |env| unwrap_object(env, js_object, result, false))
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_remove_wrap(
    env: *mut NapiEnv,
    js_object: *mut HandleSlot,
    result: *mut *mut c_void,
) -> i32 {
    napi_call(env, |env| unwrap_object(env, js_object, result, true))
}
