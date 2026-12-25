//! Native C `RegExp.prototype.exec` wrapper for Node/V8 legacy static
//! properties (`RegExp.$1..$9`, `RegExp.lastMatch`, `RegExp.input`, etc.).
//!
//! Storing only the last successful match array in C avoids entering a JS
//! bytecode frame, allocating an `arguments` object, calling `Reflect.apply`,
//! and copying 9 capture strings on every `exec`/`test`/`replace` call. The
//! legacy static getters inspect `last_result` lazily only when read.

use std::cell::Cell;
use std::ffi::{c_int, c_void};
use std::ptr;

use rquickjs::{Ctx, Object, qjs};

pub(crate) struct RegExpLegacyState {
    rt: Cell<*mut qjs::JSRuntime>,
    native_exec: Cell<qjs::JSValue>,
    last_result: Cell<qjs::JSValue>,
    input_override: Cell<qjs::JSValue>,
}

impl Default for RegExpLegacyState {
    fn default() -> Self {
        Self {
            rt: Cell::new(ptr::null_mut()),
            native_exec: Cell::new(qjs::JS_UNDEFINED),
            last_result: Cell::new(qjs::JS_UNDEFINED),
            input_override: Cell::new(qjs::JS_UNDEFINED),
        }
    }
}

impl RegExpLegacyState {
    /// Frees retained `JSValue`s before `JS_FreeRuntime` runs.
    pub(crate) fn clear(&self) {
        let rt = self.rt.replace(ptr::null_mut());
        if !rt.is_null() {
            // SAFETY: `rt` is still live when called from `RQuickJsRuntime::drop`
            // and all stored `JSValue`s are uniquely owned by `self`.
            unsafe {
                for value in [
                    self.native_exec.replace(qjs::JS_UNDEFINED),
                    self.last_result.replace(qjs::JS_UNDEFINED),
                    self.input_override.replace(qjs::JS_UNDEFINED),
                ] {
                    if !qjs::JS_IsUndefined(value) {
                        qjs::JS_FreeValueRT(rt, value);
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn regexp_exec_c(
    ctx: *mut qjs::JSContext,
    this_val: qjs::JSValue,
    arg_count: c_int,
    arg_values: *mut qjs::JSValue,
    _magic: c_int,
    opaque: *mut c_void,
) -> qjs::JSValue {
    // SAFETY: `opaque` points to the `Box<RegExpLegacyState>` owned by
    // `RQuickJsRuntime` for the lifetime of the runtime.
    let state = unsafe { &*opaque.cast::<RegExpLegacyState>() };
    // SAFETY: `ctx`, `native_exec`, `this_val`, and `arg_values[..arg_count]` are live.
    let result = unsafe {
        qjs::JS_Call(
            ctx,
            state.native_exec.get(),
            this_val,
            arg_count,
            arg_values,
        )
    };
    // SAFETY: `JS_IsNull`/`JS_IsException` only inspect the value tag.
    if !unsafe { qjs::JS_IsNull(result) || qjs::JS_IsException(result) } {
        // SAFETY: duplicate `result` to retain the last match and release the previous one.
        unsafe {
            let prev = state.last_result.replace(qjs::JS_DupValue(ctx, result));
            if !qjs::JS_IsUndefined(prev) {
                qjs::JS_FreeValue(ctx, prev);
            }
            let prev_override = state.input_override.replace(qjs::JS_UNDEFINED);
            if !qjs::JS_IsUndefined(prev_override) {
                qjs::JS_FreeValue(ctx, prev_override);
            }
        }
    }
    result
}

unsafe extern "C" fn get_last_result_c(
    ctx: *mut qjs::JSContext,
    _this_val: qjs::JSValue,
    _argc: c_int,
    _argv: *mut qjs::JSValue,
    _magic: c_int,
    opaque: *mut c_void,
) -> qjs::JSValue {
    // SAFETY: `opaque` points to `RegExpLegacyState` owned by `RQuickJsRuntime`.
    let state = unsafe { &*opaque.cast::<RegExpLegacyState>() };
    // SAFETY: `last_result` is either `JS_UNDEFINED` or a live owned value in `ctx`.
    unsafe { qjs::JS_DupValue(ctx, state.last_result.get()) }
}

unsafe extern "C" fn get_input_override_c(
    ctx: *mut qjs::JSContext,
    _this_val: qjs::JSValue,
    _argc: c_int,
    _argv: *mut qjs::JSValue,
    _magic: c_int,
    opaque: *mut c_void,
) -> qjs::JSValue {
    // SAFETY: `opaque` points to `RegExpLegacyState` owned by `RQuickJsRuntime`.
    let state = unsafe { &*opaque.cast::<RegExpLegacyState>() };
    // SAFETY: `input_override` is either `JS_UNDEFINED` or a live owned string in `ctx`.
    unsafe { qjs::JS_DupValue(ctx, state.input_override.get()) }
}

unsafe extern "C" fn set_input_override_c(
    ctx: *mut qjs::JSContext,
    _this_val: qjs::JSValue,
    arg_count: c_int,
    arg_values: *mut qjs::JSValue,
    _magic: c_int,
    opaque: *mut c_void,
) -> qjs::JSValue {
    // SAFETY: `opaque` points to `RegExpLegacyState` owned by `RQuickJsRuntime`.
    let state = unsafe { &*opaque.cast::<RegExpLegacyState>() };
    let raw = if arg_count >= 1 {
        // SAFETY: `arg_values[0]` is readable when `arg_count >= 1`.
        unsafe { *arg_values }
    } else {
        qjs::JS_UNDEFINED
    };
    // SAFETY: `ctx` and `raw` are live; `JS_ToString` returns an owned string or exception.
    let string = unsafe { qjs::JS_ToString(ctx, raw) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(string) } {
        return qjs::JS_EXCEPTION;
    }
    // SAFETY: replace and free the previous override string if present.
    unsafe {
        let prev = state.input_override.replace(string);
        if !qjs::JS_IsUndefined(prev) {
            qjs::JS_FreeValue(ctx, prev);
        }
    }
    qjs::JS_UNDEFINED
}

/// Replaces `RegExp.prototype.exec` with a thin C closure and attaches the
/// lazy legacy-state accessors onto `helpers` (`__engineCore`).
pub(crate) fn install_regexp_legacy_hook<'js>(
    ctx: &Ctx<'js>,
    helpers: &Object<'js>,
    state: &RegExpLegacyState,
) -> rquickjs::Result<()> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let state_ptr = ptr::from_ref(state).cast_mut().cast::<c_void>();
    // SAFETY: `ctx_ptr` is live and `state` is owned by `RQuickJsRuntime` until
    // after `JS_FreeRuntime`.
    unsafe {
        state.rt.set(qjs::JS_GetRuntime(ctx_ptr));
        let global = qjs::JS_GetGlobalObject(ctx_ptr);
        let regexp_ctor = qjs::JS_GetPropertyStr(ctx_ptr, global, c"RegExp".as_ptr());
        qjs::JS_FreeValue(ctx_ptr, global);
        if qjs::JS_IsException(regexp_ctor) {
            return Err(rquickjs::Error::Exception);
        }
        let proto = qjs::JS_GetPropertyStr(ctx_ptr, regexp_ctor, c"prototype".as_ptr());
        qjs::JS_FreeValue(ctx_ptr, regexp_ctor);
        if qjs::JS_IsException(proto) {
            return Err(rquickjs::Error::Exception);
        }
        let native_exec = qjs::JS_GetPropertyStr(ctx_ptr, proto, c"exec".as_ptr());
        if qjs::JS_IsException(native_exec) {
            qjs::JS_FreeValue(ctx_ptr, proto);
            return Err(rquickjs::Error::Exception);
        }
        state.native_exec.set(native_exec);

        let wrapped_exec = qjs::JS_NewCClosure(
            ctx_ptr,
            Some(regexp_exec_c),
            c"exec".as_ptr(),
            None,
            1,
            0,
            state_ptr,
        );
        if qjs::JS_IsException(wrapped_exec) {
            qjs::JS_FreeValue(ctx_ptr, proto);
            return Err(rquickjs::Error::Exception);
        }
        let flags = c_int::try_from(qjs::JS_PROP_WRITABLE | qjs::JS_PROP_CONFIGURABLE).unwrap_or(0);
        let rc =
            qjs::JS_DefinePropertyValueStr(ctx_ptr, proto, c"exec".as_ptr(), wrapped_exec, flags);
        qjs::JS_FreeValue(ctx_ptr, proto);
        if rc < 0 {
            return Err(rquickjs::Error::Exception);
        }

        let helpers_raw = helpers.as_raw();
        let install_helper =
            |name: &std::ffi::CStr, func: qjs::JSCClosure, length: c_int| -> rquickjs::Result<()> {
                let closure =
                    qjs::JS_NewCClosure(ctx_ptr, func, name.as_ptr(), None, length, 0, state_ptr);
                if qjs::JS_IsException(closure) {
                    return Err(rquickjs::Error::Exception);
                }
                if qjs::JS_DefinePropertyValueStr(
                    ctx_ptr,
                    helpers_raw,
                    name.as_ptr(),
                    closure,
                    c_int::try_from(qjs::JS_PROP_C_W_E).unwrap_or(0),
                ) < 0
                {
                    return Err(rquickjs::Error::Exception);
                }
                Ok(())
            };
        install_helper(c"regexpLastResult", Some(get_last_result_c), 0)?;
        install_helper(c"regexpInputOverride", Some(get_input_override_c), 0)?;
        install_helper(c"setRegexpInputOverride", Some(set_input_override_c), 1)?;
    }
    Ok(())
}
