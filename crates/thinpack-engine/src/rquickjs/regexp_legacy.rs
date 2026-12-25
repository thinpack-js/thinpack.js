//! Native C `RegExp.prototype.exec` wrapper for Node/V8 legacy static
//! properties (`RegExp.$1..$9`, `RegExp.lastMatch`, `RegExp.input`, etc.).
//!
//! Snapshotting the immutable string fields directly in C avoids entering a JS
//! bytecode frame, allocating an `arguments` object, or calling `Reflect.apply`
//! on every `exec`/`test`/`replace`, while ensuring post-match mutations to the
//! returned match array (e.g. `m.shift()`, `m[0] = "x"`) cannot corrupt legacy
//! static properties or retain extra objects (`groups`/`indices`).

use std::cell::Cell;
use std::ffi::{CStr, c_int, c_void};
use std::ptr;

use rquickjs::{Ctx, Object, qjs};

const CAPTURE_SLOTS: usize = 9;
const MAGIC_INPUT: c_int = 0;
const MAGIC_LAST_MATCH: c_int = 10;
const MAGIC_LAST_PAREN: c_int = 11;
const MAGIC_RAW_INPUT: c_int = 12;
const MAGIC_MATCH_INDEX: c_int = 13;

pub(crate) struct RegExpLegacyState {
    rt: Cell<*mut qjs::JSRuntime>,
    native_exec: Cell<qjs::JSValue>,
    atom_input: Cell<qjs::JSAtom>,
    atom_index: Cell<qjs::JSAtom>,
    atom_length: Cell<qjs::JSAtom>,
    input: Cell<qjs::JSValue>,
    input_override: Cell<qjs::JSValue>,
    match_index: Cell<usize>,
    last_match: Cell<qjs::JSValue>,
    last_paren: Cell<qjs::JSValue>,
    captures: [Cell<qjs::JSValue>; CAPTURE_SLOTS],
}

impl Default for RegExpLegacyState {
    fn default() -> Self {
        Self {
            rt: Cell::new(ptr::null_mut()),
            native_exec: Cell::new(qjs::JS_UNDEFINED),
            atom_input: Cell::new(qjs::JS_ATOM_NULL),
            atom_index: Cell::new(qjs::JS_ATOM_NULL),
            atom_length: Cell::new(qjs::JS_ATOM_NULL),
            input: Cell::new(qjs::JS_UNDEFINED),
            input_override: Cell::new(qjs::JS_UNDEFINED),
            match_index: Cell::new(0),
            last_match: Cell::new(qjs::JS_UNDEFINED),
            last_paren: Cell::new(qjs::JS_UNDEFINED),
            captures: std::array::from_fn(|_| Cell::new(qjs::JS_UNDEFINED)),
        }
    }
}

impl RegExpLegacyState {
    /// Frees retained `JSValue`s and cached atoms before `JS_FreeRuntime` runs.
    pub(crate) fn clear(&self) {
        let rt = self.rt.replace(ptr::null_mut());
        if !rt.is_null() {
            // SAFETY: `rt` is still live when called from `RQuickJsRuntime::drop`
            // and all stored `JSValue`s and `JSAtom`s are uniquely owned by `self`.
            unsafe {
                for value in [
                    self.native_exec.replace(qjs::JS_UNDEFINED),
                    self.input.replace(qjs::JS_UNDEFINED),
                    self.input_override.replace(qjs::JS_UNDEFINED),
                    self.last_match.replace(qjs::JS_UNDEFINED),
                    self.last_paren.replace(qjs::JS_UNDEFINED),
                ] {
                    if !qjs::JS_IsUndefined(value) {
                        qjs::JS_FreeValueRT(rt, value);
                    }
                }
                for slot in &self.captures {
                    let value = slot.replace(qjs::JS_UNDEFINED);
                    if !qjs::JS_IsUndefined(value) {
                        qjs::JS_FreeValueRT(rt, value);
                    }
                }
                for atom in [
                    self.atom_input.replace(qjs::JS_ATOM_NULL),
                    self.atom_index.replace(qjs::JS_ATOM_NULL),
                    self.atom_length.replace(qjs::JS_ATOM_NULL),
                ] {
                    if atom != qjs::JS_ATOM_NULL {
                        qjs::JS_FreeAtomRT(rt, atom);
                    }
                }
            }
        }
        self.match_index.set(0);
    }
}

/// Replaces `slot` with `next` and frees the previous owned `JSValue` if defined.
///
/// # Safety
/// `ctx` must be live and both `next` and any existing non-undefined value in
/// `slot` must be owned values in `ctx`.
unsafe fn replace_slot(ctx: *mut qjs::JSContext, slot: &Cell<qjs::JSValue>, next: qjs::JSValue) {
    // SAFETY: caller guarantees `ctx` is live and `prev` is owned by `slot`.
    unsafe {
        let prev = slot.replace(next);
        if !qjs::JS_IsUndefined(prev) {
            qjs::JS_FreeValue(ctx, prev);
        }
    }
}

/// Keeps `val` if it is a `JS_TAG_STRING`, otherwise releases it (clearing any
/// pending exception if `val` is `JS_EXCEPTION`) and returns `JS_UNDEFINED`.
///
/// # Safety
/// `ctx` must be live and `val` must be an owned return value from a `QuickJS` property read.
unsafe fn keep_string_or_undef(ctx: *mut qjs::JSContext, val: qjs::JSValue) -> qjs::JSValue {
    // SAFETY: `ctx` is live and `val` is owned by this helper.
    unsafe {
        if qjs::JS_IsException(val) {
            qjs::JS_FreeValue(ctx, qjs::JS_GetException(ctx));
            return qjs::JS_UNDEFINED;
        }
        if qjs::JS_IsString(val) {
            return val;
        }
        qjs::JS_FreeValue(ctx, val);
        qjs::JS_UNDEFINED
    }
}

/// Reads an immutable snapshot of `input`, `index`, `lastMatch`, `lastParen`,
/// and captures `$1..$9` from a successful `RegExp.prototype.exec` result.
///
/// # Safety
/// `ctx`, `state`, and `result` must be live in the same `JSContext`.
unsafe fn snapshot_match(
    ctx: *mut qjs::JSContext,
    state: &RegExpLegacyState,
    result: qjs::JSValue,
) {
    // SAFETY: all property reads use cached atoms owned by `state`; any non-string
    // or exception result is freed/cleared immediately so `ctx` stays clean.
    unsafe {
        let input_raw = qjs::JS_GetProperty(ctx, result, state.atom_input.get());
        let input_str = keep_string_or_undef(ctx, input_raw);
        replace_slot(ctx, &state.input, input_str);

        let index_raw = qjs::JS_GetProperty(ctx, result, state.atom_index.get());
        let match_index = if qjs::JS_IsException(index_raw) {
            qjs::JS_FreeValue(ctx, qjs::JS_GetException(ctx));
            0
        } else {
            let mut idx: u64 = 0;
            let ok = qjs::JS_ToIndex(ctx, &raw mut idx, index_raw) >= 0;
            qjs::JS_FreeValue(ctx, index_raw);
            if !ok && qjs::JS_HasException(ctx) {
                qjs::JS_FreeValue(ctx, qjs::JS_GetException(ctx));
            }
            if ok {
                usize::try_from(idx).unwrap_or(0)
            } else {
                0
            }
        };
        state.match_index.set(match_index);

        let len_raw = qjs::JS_GetProperty(ctx, result, state.atom_length.get());
        let length = if qjs::JS_IsException(len_raw) {
            qjs::JS_FreeValue(ctx, qjs::JS_GetException(ctx));
            0_u32
        } else {
            let mut count: u64 = 0;
            let ok = qjs::JS_ToIndex(ctx, &raw mut count, len_raw) >= 0;
            qjs::JS_FreeValue(ctx, len_raw);
            if !ok && qjs::JS_HasException(ctx) {
                qjs::JS_FreeValue(ctx, qjs::JS_GetException(ctx));
            }
            if ok {
                u32::try_from(count).unwrap_or(u32::MAX)
            } else {
                0
            }
        };

        let last_match = if length >= 1 {
            keep_string_or_undef(ctx, qjs::JS_GetPropertyUint32(ctx, result, 0))
        } else {
            qjs::JS_UNDEFINED
        };
        replace_slot(ctx, &state.last_match, last_match);

        for (slot_idx, slot) in state.captures.iter().enumerate() {
            let group_index = u32::try_from(slot_idx + 1).unwrap_or(u32::MAX);
            let value = if group_index < length {
                keep_string_or_undef(ctx, qjs::JS_GetPropertyUint32(ctx, result, group_index))
            } else {
                qjs::JS_UNDEFINED
            };
            replace_slot(ctx, slot, value);
        }

        let last_paren = if length > 1 {
            let last_group = length - 1;
            if let Ok(slot_idx) = usize::try_from(last_group - 1)
                && slot_idx < CAPTURE_SLOTS
            {
                let cached = state.captures[slot_idx].get();
                if qjs::JS_IsUndefined(cached) {
                    qjs::JS_UNDEFINED
                } else {
                    qjs::JS_DupValue(ctx, cached)
                }
            } else {
                keep_string_or_undef(ctx, qjs::JS_GetPropertyUint32(ctx, result, last_group))
            }
        } else {
            qjs::JS_UNDEFINED
        };
        replace_slot(ctx, &state.last_paren, last_paren);
        replace_slot(ctx, &state.input_override, qjs::JS_UNDEFINED);
    }
}

/// Duplicates `val` if defined, otherwise returns an empty JS string.
///
/// # Safety
/// `ctx` must be live and `val` must be `JS_UNDEFINED` or an owned string in `ctx`.
unsafe fn dup_string_or_empty(ctx: *mut qjs::JSContext, val: qjs::JSValue) -> qjs::JSValue {
    // SAFETY: `ctx` is live; empty string uses a 0-length slice.
    unsafe {
        if qjs::JS_IsUndefined(val) {
            qjs::JS_NewStringLen(ctx, ptr::null(), 0)
        } else {
            qjs::JS_DupValue(ctx, val)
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
        // SAFETY: `ctx`, `state`, and `result` are live in the same context.
        unsafe { snapshot_match(ctx, state, result) };
    }
    result
}

unsafe extern "C" fn get_legacy_prop_c(
    ctx: *mut qjs::JSContext,
    _this_val: qjs::JSValue,
    _arg_count: c_int,
    _arg_values: *mut qjs::JSValue,
    magic: c_int,
    opaque: *mut c_void,
) -> qjs::JSValue {
    // SAFETY: `opaque` points to `RegExpLegacyState` owned by `RQuickJsRuntime`.
    let state = unsafe { &*opaque.cast::<RegExpLegacyState>() };
    // SAFETY: all stored snapshot values belong to `ctx`'s runtime.
    unsafe {
        match magic {
            MAGIC_INPUT => {
                let over = state.input_override.get();
                if qjs::JS_IsUndefined(over) {
                    dup_string_or_empty(ctx, state.input.get())
                } else {
                    qjs::JS_DupValue(ctx, over)
                }
            }
            MAGIC_LAST_MATCH => dup_string_or_empty(ctx, state.last_match.get()),
            MAGIC_LAST_PAREN => dup_string_or_empty(ctx, state.last_paren.get()),
            MAGIC_RAW_INPUT => dup_string_or_empty(ctx, state.input.get()),
            MAGIC_MATCH_INDEX => {
                let idx = state.match_index.get();
                i32::try_from(idx).map_or_else(
                    |_| {
                        #[allow(
                            clippy::cast_precision_loss,
                            reason = "JS string lengths are bounded below 2^53"
                        )]
                        qjs::JS_NewFloat64(idx as f64)
                    },
                    |small| qjs::JS_MKVAL(qjs::JS_TAG_INT, small),
                )
            }
            _ => qjs::JS_UNDEFINED,
        }
    }
}

unsafe extern "C" fn get_capture_c(
    ctx: *mut qjs::JSContext,
    _this_val: qjs::JSValue,
    arg_count: c_int,
    arg_values: *mut qjs::JSValue,
    _magic: c_int,
    opaque: *mut c_void,
) -> qjs::JSValue {
    // SAFETY: `opaque` points to `RegExpLegacyState` owned by `RQuickJsRuntime`.
    let state = unsafe { &*opaque.cast::<RegExpLegacyState>() };
    let mut index: i32 = 0;
    if arg_count >= 1 {
        // SAFETY: `arg_values[0]` is readable when `arg_count >= 1`.
        let first = unsafe { *arg_values };
        // SAFETY: `ctx` and `first` are live.
        if unsafe { qjs::JS_ToInt32(ctx, &raw mut index, first) } < 0 {
            return qjs::JS_EXCEPTION;
        }
    }
    let val = usize::try_from(index - 1)
        .ok()
        .and_then(|slot| state.captures.get(slot))
        .map_or(qjs::JS_UNDEFINED, Cell::get);
    // SAFETY: `ctx` is live and `val` is `JS_UNDEFINED` or an owned string.
    unsafe { dup_string_or_empty(ctx, val) }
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
    // SAFETY: `ctx` is live and `string` is owned here.
    unsafe { replace_slot(ctx, &state.input_override, string) };
    qjs::JS_UNDEFINED
}

unsafe fn install_helper_closure(
    ctx_ptr: *mut qjs::JSContext,
    helpers_raw: qjs::JSValue,
    name: &CStr,
    func: qjs::JSCClosure,
    length: c_int,
    magic: c_int,
    state_ptr: *mut c_void,
) -> rquickjs::Result<()> {
    // SAFETY: caller guarantees `ctx_ptr`, `helpers_raw`, and `state_ptr` are live.
    unsafe {
        let closure =
            qjs::JS_NewCClosure(ctx_ptr, func, name.as_ptr(), None, length, magic, state_ptr);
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
    }
}

/// Replaces `RegExp.prototype.exec` with a thin C closure that snapshots
/// legacy match state, and installs the snapshot accessors on `helpers`.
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
        let atom_input = qjs::JS_NewAtom(ctx_ptr, c"input".as_ptr());
        let atom_index = qjs::JS_NewAtom(ctx_ptr, c"index".as_ptr());
        let atom_length = qjs::JS_NewAtom(ctx_ptr, c"length".as_ptr());
        state.atom_input.set(atom_input);
        state.atom_index.set(atom_index);
        state.atom_length.set(atom_length);
        if atom_input == qjs::JS_ATOM_NULL
            || atom_index == qjs::JS_ATOM_NULL
            || atom_length == qjs::JS_ATOM_NULL
        {
            return Err(rquickjs::Error::Exception);
        }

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
        let table: [(&CStr, qjs::JSCClosure, c_int, c_int); 7] = [
            (c"regexpInput", Some(get_legacy_prop_c), 0, MAGIC_INPUT),
            (
                c"regexpLastMatch",
                Some(get_legacy_prop_c),
                0,
                MAGIC_LAST_MATCH,
            ),
            (
                c"regexpLastParen",
                Some(get_legacy_prop_c),
                0,
                MAGIC_LAST_PAREN,
            ),
            (
                c"regexpRawInput",
                Some(get_legacy_prop_c),
                0,
                MAGIC_RAW_INPUT,
            ),
            (
                c"regexpMatchIndex",
                Some(get_legacy_prop_c),
                0,
                MAGIC_MATCH_INDEX,
            ),
            (c"regexpCapture", Some(get_capture_c), 1, 0),
            (c"setRegexpInputOverride", Some(set_input_override_c), 1, 0),
        ];
        for (name, func, length, magic) in table {
            install_helper_closure(ctx_ptr, helpers_raw, name, func, length, magic, state_ptr)?;
        }
    }
    Ok(())
}
