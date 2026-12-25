use std::cell::RefCell;
use std::ffi::{c_int, c_void};
use std::ptr;
use std::rc::Rc;

use rquickjs::qjs;

use super::env::{
    HandleSlot, NAPI_INVALID_ARG, NAPI_OBJECT_EXPECTED, NapiEnv, NapiFinalize, NapiTypeTag,
    OwnedValue, PROP_CONFIGURABLE, napi_call, qjs_len, require_object, require_out, write_out,
};
use super::wrap::create_reference_slot;

// QuickJS class objects with a finalizer and hidden per-object symbol tokens
// adapt Node's N-API external values and napi_add_finalizer semantics
// (js_native_api_v8.cc ExternalWrapper/ReferenceWithFinalizer) to QuickJS.
pub(super) struct FinalizerState {
    env: *mut NapiEnv,
    data: *mut c_void,
    finalize: NapiFinalize,
    hint: *mut c_void,
    finalized: bool,
}

/// A claimed finalizer callback, run after the [`FinalizerState`] borrow is released.
///
/// A finalizer can release another reference to the same object, re-entering
/// `value_finalizer` while the callback is still running. The state is marked
/// finalized before the callback runs, so the recursive entry observes it and
/// returns without invoking the callback again.
pub(super) struct FinalizerInvocation {
    env: *mut NapiEnv,
    data: *mut c_void,
    finalize: unsafe extern "C" fn(*mut NapiEnv, *mut c_void, *mut c_void),
    hint: *mut c_void,
}

impl FinalizerInvocation {
    pub(super) fn run(self) {
        unsafe {
            (self.finalize)(self.env, self.data, self.hint);
        }
    }
}

impl FinalizerState {
    pub(super) fn take_finalize(&mut self) -> Option<FinalizerInvocation> {
        if self.finalized {
            return None;
        }
        self.finalized = true;
        self.finalize.take().map(|finalize| FinalizerInvocation {
            env: self.env,
            data: self.data,
            finalize,
            hint: self.hint,
        })
    }
}

pub(super) fn register_finalizer(
    env: &NapiEnv,
    data: *mut c_void,
    finalize: NapiFinalize,
    hint: *mut c_void,
) -> Rc<RefCell<FinalizerState>> {
    let state = Rc::new(RefCell::new(FinalizerState {
        env: env.ptr(),
        data,
        finalize,
        hint,
        finalized: false,
    }));
    let mut env_state = env.state.borrow_mut();
    if env_state.finalizers.len() >= 64 {
        env_state
            .finalizers
            .retain(|entry| entry.strong_count() > 0);
    }
    env_state.finalizers.push(Rc::downgrade(&state));
    state
}

unsafe extern "C" fn value_finalizer(_rt: *mut qjs::JSRuntime, value: qjs::JSValue) {
    let class_id = unsafe { qjs::JS_GetClassID(value) };
    if class_id == 0 {
        return;
    }
    let opaque = unsafe { qjs::JS_GetOpaque(value, class_id) };
    if opaque.is_null() {
        return;
    }
    // SAFETY: `opaque` was produced by `Rc::into_raw` in `new_value_object` and
    // is released exactly once here or after env destruction.
    let state = unsafe { Rc::from_raw(opaque.cast::<RefCell<FinalizerState>>()) };
    let invocation = state.borrow_mut().take_finalize();
    if let Some(invocation) = invocation {
        invocation.run();
    }
    drop(state);
}

pub(super) fn register_value_class(ctx: *mut qjs::JSContext) -> Result<qjs::JSClassID, ()> {
    let runtime = unsafe { qjs::JS_GetRuntime(ctx) };
    let mut class_id = 0;
    unsafe {
        qjs::JS_NewClassID(runtime, &raw mut class_id);
    }
    let definition = qjs::JSClassDef {
        class_name: c"ThinpackNapiValue".as_ptr(),
        finalizer: Some(value_finalizer),
        gc_mark: None,
        call: None,
        exotic: ptr::null_mut(),
    };
    if unsafe { qjs::JS_NewClass(runtime, class_id, &raw const definition) } != 0 {
        return Err(());
    }
    Ok(class_id)
}

fn new_value_object(
    env: &NapiEnv,
    state: Rc<RefCell<FinalizerState>>,
) -> Result<qjs::JSValue, i32> {
    let opaque = Rc::into_raw(state).cast_mut().cast::<c_void>();
    let value = unsafe { qjs::JS_NewObjectProtoClass(env.ctx, qjs::JS_NULL, env.value_class) };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
        // SAFETY: the JS object was not created, so the opaque reference is
        // still exclusively owned here.
        unsafe {
            drop(Rc::from_raw(opaque.cast::<RefCell<FinalizerState>>()));
        }
        return Err(env.capture_exception());
    }
    if unsafe { qjs::JS_SetOpaque(value, opaque) } != 0 {
        unsafe {
            drop(Rc::from_raw(opaque.cast::<RefCell<FinalizerState>>()));
            qjs::JS_FreeValue(env.ctx, value);
        }
        return Err(NAPI_INVALID_ARG);
    }
    Ok(value)
}

pub(super) fn external_data(env: &NapiEnv, value: qjs::JSValue) -> Option<*mut c_void> {
    if unsafe { qjs::JS_GetClassID(value) } != env.value_class {
        return None;
    }
    let opaque = unsafe { qjs::JS_GetOpaque(value, env.value_class) };
    if opaque.is_null() {
        return None;
    }
    // SAFETY: opaque points to a live `Rc<RefCell<FinalizerState>>` allocated by
    // `new_value_object`.
    let state = unsafe { &*opaque.cast::<RefCell<FinalizerState>>() };
    Some(state.borrow().data)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_external(
    env: *mut NapiEnv,
    data: *mut c_void,
    finalize_cb: NapiFinalize,
    finalize_hint: *mut c_void,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let state = register_finalizer(env, data, finalize_cb, finalize_hint);
        let value = new_value_object(env, state)?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_external(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut *mut c_void,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let raw = NapiEnv::value(value)?;
        let Some(data) = external_data(env, raw) else {
            return Err(NAPI_INVALID_ARG);
        };
        write_out(result, data)
    })
}

fn encode_tag(tag: &NapiTypeTag) -> [u8; 32] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0_u8; 32];
    for (base, word) in [(0_usize, tag.lower), (16_usize, tag.upper)] {
        for index in 0..16 {
            let shift = (15 - index) * 4;
            out[base + index] = HEX[usize::try_from((word >> shift) & 0xf).unwrap_or(0)];
        }
    }
    out
}

fn check_stored_tag(
    env: &NapiEnv,
    object: qjs::JSValue,
    expected: Option<&[u8; 32]>,
) -> Result<bool, i32> {
    let value = env.check_owned(unsafe { qjs::JS_GetProperty(env.ctx, object, env.tag_atom) })?;
    let value = OwnedValue::new(env, value);
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value.raw()) } == qjs::JS_TAG_UNDEFINED {
        return Ok(false);
    }
    let mut length = 0_u64;
    let pointer = unsafe { qjs::JS_ToCStringLen2(env.ctx, &raw mut length, value.raw(), false) };
    if pointer.is_null() {
        return Err(env.capture_exception());
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(pointer.cast::<u8>(), usize::try_from(length).unwrap_or(0))
    };
    let valid_utf8 = std::str::from_utf8(bytes).is_ok();
    let matches = expected.is_none_or(|expected| bytes == expected.as_slice());
    unsafe {
        qjs::JS_FreeCString(env.ctx, pointer);
    }
    if !valid_utf8 {
        return Err(NAPI_INVALID_ARG);
    }
    Ok(matches)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_type_tag_object(
    env: *mut NapiEnv,
    object_value: *mut HandleSlot,
    type_tag: *const NapiTypeTag,
) -> i32 {
    napi_call(env, |env| {
        if type_tag.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let object = require_object(object_value)?;
        if check_stored_tag(env, object, None)? {
            return Err(NAPI_INVALID_ARG);
        }
        let tag = unsafe { *type_tag };
        let encoded = encode_tag(&tag);
        let tag_value = env.check_owned(unsafe {
            qjs::JS_NewStringLen(env.ctx, encoded.as_ptr().cast(), qjs_len(encoded.len()))
        })?;
        let rc = unsafe {
            qjs::JS_DefinePropertyValue(env.ctx, object, env.tag_atom, tag_value, PROP_CONFIGURABLE)
        };
        env.check_rc(rc)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_check_object_type_tag(
    env: *mut NapiEnv,
    object_value: *mut HandleSlot,
    type_tag: *const NapiTypeTag,
    result: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        if type_tag.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        require_out(result)?;
        let raw = NapiEnv::value(object_value)?;
        if unsafe { qjs::JS_VALUE_GET_TAG(raw) } != qjs::JS_TAG_OBJECT {
            return Err(NAPI_OBJECT_EXPECTED);
        }
        let tag = unsafe { *type_tag };
        let encoded = encode_tag(&tag);
        let matches = check_stored_tag(env, raw, Some(&encoded))?;
        write_out(result, matches)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_add_finalizer(
    env: *mut NapiEnv,
    js_object: *mut HandleSlot,
    finalize_data: *mut c_void,
    finalize_cb: NapiFinalize,
    finalize_hint: *mut c_void,
    result: *mut *mut super::env::RefSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(js_object)?;
        let Some(finalize_cb) = finalize_cb else {
            return Err(NAPI_INVALID_ARG);
        };
        let state = register_finalizer(env, finalize_data, Some(finalize_cb), finalize_hint);
        let token = new_value_object(env, state)?;
        let token = OwnedValue::new(env, token);
        let existing =
            env.check_owned(unsafe { qjs::JS_GetProperty(env.ctx, object, env.finalizers_atom) })?;
        let existing = OwnedValue::new(env, existing);
        let array = if unsafe { qjs::JS_IsArray(existing.raw()) } {
            existing.raw()
        } else {
            let array = env.check_owned(unsafe { qjs::JS_NewArray(env.ctx) })?;
            let array = OwnedValue::new(env, array);
            let duplicate = unsafe { qjs::JS_DupValue(env.ctx, array.raw()) };
            let rc = unsafe {
                qjs::JS_DefinePropertyValue(
                    env.ctx,
                    object,
                    env.finalizers_atom,
                    duplicate,
                    PROP_CONFIGURABLE,
                )
            };
            env.check_rc(rc)?;
            array.raw()
        };
        let mut length = 0_i64;
        let rc = unsafe { qjs::JS_GetLength(env.ctx, array, &raw mut length) };
        env.check_rc(rc)?;
        let index = u32::try_from(length).map_err(|_| NAPI_INVALID_ARG)?;
        let duplicate = unsafe { qjs::JS_DupValue(env.ctx, token.raw()) };
        let rc = unsafe { qjs::JS_SetPropertyUint32(env.ctx, array, index, duplicate) };
        env.check_rc(rc)?;
        if !result.is_null() {
            let raw_object = NapiEnv::value(js_object)?;
            let reference = create_reference_slot(env, raw_object, 0);
            write_out(result, reference)?;
        }
        Ok(())
    })
}

unsafe extern "C" fn run_posted_finalizer_job(
    _ctx: *mut qjs::JSContext,
    count: c_int,
    values: *mut qjs::JSValue,
) -> qjs::JSValue {
    if count < 1 || values.is_null() {
        return qjs::JS_UNDEFINED;
    }
    let value = unsafe { *values };
    let class_id = unsafe { qjs::JS_GetClassID(value) };
    if class_id == 0 {
        return qjs::JS_UNDEFINED;
    }
    let opaque = unsafe { qjs::JS_GetOpaque(value, class_id) };
    if opaque.is_null() {
        return qjs::JS_UNDEFINED;
    }
    // SAFETY: `argv[0]` owns an `Rc<RefCell<FinalizerState>>` reference that
    // QuickJS releases via `value_finalizer` after this job returns.
    let state = unsafe { &*opaque.cast::<RefCell<FinalizerState>>() };
    let invocation = state.borrow_mut().take_finalize();
    if let Some(invocation) = invocation {
        invocation.run();
    }
    qjs::JS_UNDEFINED
}

// Mirrors Node.js src/js_native_api_v8.cc node_api_post_finalizer by deferring
// execution to the next QuickJS job turn (and draining on env teardown if still
// queued).
#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_post_finalizer(
    env: *mut NapiEnv,
    finalize_cb: NapiFinalize,
    finalize_data: *mut c_void,
    finalize_hint: *mut c_void,
) -> i32 {
    napi_call(env, |env| {
        let Some(finalize_cb) = finalize_cb else {
            return Err(NAPI_INVALID_ARG);
        };
        let state = register_finalizer(env, finalize_data, Some(finalize_cb), finalize_hint);
        let token = OwnedValue::new(env, new_value_object(env, Rc::clone(&state))?);
        let mut raw = token.raw();
        let rc =
            unsafe { qjs::JS_EnqueueJob(env.ctx, Some(run_posted_finalizer_job), 1, &raw mut raw) };
        if rc < 0 {
            let _ = state.borrow_mut().take_finalize();
            return Err(env.capture_exception());
        }
        Ok(())
    })
}
