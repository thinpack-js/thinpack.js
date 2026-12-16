#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "libffi callback marshalling matches the declared C scalar widths"
)]

use std::cell::RefCell;
use std::ffi::{CString, c_char, c_void};
use std::panic::AssertUnwindSafe;
use std::ptr;
use std::rc::Rc;

use libffi::middle::Cif;
use libffi::{low, raw};
use smallvec::SmallVec;
use thinpack_engine::{CallbackId, HostCallbacks, OpState, OpValue};
use thinpack_ops::{JsErrorBox, op2};

use super::FfiState;
use super::types::{
    FfiDefinition, FfiType, c_string_to_op_value, match_numeric_ffi_type, parse_signature,
    read_ffi_value, value_to_bool,
};

const NOT_IMPLEMENTED: &str = "ERR_NOT_IMPLEMENTED";

struct CallbackContext {
    callback: CallbackId,
    host: Rc<dyn HostCallbacks>,
    parameters: Vec<FfiType>,
    result: FfiType,
    strings: RefCell<Vec<CString>>,
}

pub(super) struct CallbackEntry {
    cif: Box<Cif>,
    closure: *mut low::ffi_closure,
    context: CallbackContext,
}

impl Drop for CallbackEntry {
    fn drop(&mut self) {
        // SAFETY: `closure` was allocated by `low::closure_alloc` and is freed
        // before `context` drops so no trampoline can observe freed userdata.
        unsafe { low::closure_free(self.closure) };
        self.context.host.release_callback(self.context.callback);
    }
}

#[op2(nofast)]
#[bigint]
pub(super) fn op_ffi_create_callback(
    state: &mut OpState,
    #[smi] callback: u32,
    #[serde] definition: FfiDefinition,
) -> Result<u64, JsErrorBox> {
    create_callback(state, callback, definition)
}

fn create_callback(
    state: &mut OpState,
    callback: u32,
    definition: FfiDefinition,
) -> Result<u64, JsErrorBox> {
    let Some(host) = state.host().cloned() else {
        return Err(JsErrorBox::new(
            NOT_IMPLEMENTED,
            "FFI callbacks require an engine callback host",
        ));
    };
    let (parameters, result, cif) = parse_signature(definition)?;
    let cif = Box::new(cif);
    let (closure, code) = low::closure_alloc();
    if closure.is_null() {
        return Err(JsErrorBox::generic(
            "failed to allocate FFI callback closure",
        ));
    }
    let entry = Rc::new(CallbackEntry {
        cif,
        closure,
        context: CallbackContext {
            callback: CallbackId(callback),
            host,
            parameters,
            result,
            strings: RefCell::new(Vec::new()),
        },
    });
    let userdata = Rc::as_ptr(&entry).cast_mut().cast::<c_void>();
    // SAFETY: `cif`, `closure`, and `context` are owned by `entry` and stay
    // alive while `entry` is in `FfiState::callbacks` or held by an active
    // trampoline invocation; `callback_trampoline` matches the raw callback ABI.
    let status = unsafe {
        raw::ffi_prep_closure_loc(
            entry.closure,
            entry.cif.as_raw_ptr(),
            Some(callback_trampoline),
            userdata,
            code.as_mut_ptr(),
        )
    };
    if status != raw::ffi_status_FFI_OK {
        drop(entry);
        return Err(JsErrorBox::generic(
            "failed to prepare FFI callback closure",
        ));
    }
    let pointer = code.as_mut_ptr() as usize as u64;
    state
        .borrow_mut::<FfiState>()
        .callbacks
        .insert(pointer, entry);
    Ok(pointer)
}

#[op2(fast)]
pub(super) fn op_ffi_close_callback(state: &mut OpState, #[bigint] pointer: u64) {
    state.borrow_mut::<FfiState>().callbacks.remove(&pointer);
}

unsafe extern "C" fn callback_trampoline(
    _cif: *mut raw::ffi_cif,
    result: *mut c_void,
    args: *mut *mut c_void,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    let entry_ptr = userdata.cast::<CallbackEntry>().cast_const();
    // SAFETY: `userdata` was produced by `Rc::as_ptr(&entry)` for a live
    // `Rc<CallbackEntry>` when this closure was entered. Cloning the `Rc` onto
    // the stack keeps `CallbackContext`, `cif`, and `closure` alive until
    // `callback_trampoline` finishes even if JS re-entrantly calls `cb.close()`.
    let entry = unsafe {
        Rc::increment_strong_count(entry_ptr);
        Rc::from_raw(entry_ptr)
    };
    let context = &entry.context;
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let mut arguments: SmallVec<[OpValue; 8]> =
            SmallVec::with_capacity(context.parameters.len());
        for (index, kind) in context.parameters.iter().enumerate() {
            // SAFETY: libffi passes `parameters.len()` `args` entries for this closure.
            let argument = unsafe { *args.add(index) };
            // SAFETY: `argument` points to the declared C parameter storage for this call.
            arguments.push(unsafe { read_callback_argument(*kind, argument) });
        }
        context
            .host
            .call_callback(context.callback, &arguments)
            .unwrap_or(OpValue::Null)
    }))
    .unwrap_or(OpValue::Null);
    // SAFETY: `result` points to the libffi return slot for this callback.
    unsafe { write_callback_result(context, &outcome, result) };
    drop(entry);
}

unsafe fn read_callback_argument(kind: FfiType, pointer: *const c_void) -> OpValue {
    macro_rules! read_slot {
        ($ty:ty) => {{
            // SAFETY: `pointer` points to a C argument slot of type `$ty` supplied by libffi.
            unsafe { pointer.cast::<$ty>().read() }
        }};
    }
    read_ffi_value!(
        kind,
        OpValue::Null,
        {
            let pointer = read_slot!(*const c_char);
            // SAFETY: a non-null C string argument belongs to the caller for
            // the duration of this callback and is copied immediately.
            unsafe { c_string_to_op_value(pointer) }
        },
        read_slot
    )
}

fn signed_callback_value(value: &OpValue) -> i64 {
    match value {
        OpValue::Number(number) if number.is_finite() => *number as i64,
        OpValue::BigInt(text) => text
            .parse::<i64>()
            .or_else(|_| text.parse::<u64>().map(|value| value as i64))
            .or_else(|_| text.parse::<i128>().map(|value| value as i64))
            .unwrap_or(0),
        OpValue::Bool(flag) => i64::from(*flag),
        _ => 0,
    }
}

fn unsigned_callback_value(value: &OpValue) -> u64 {
    match value {
        OpValue::Number(number) if number.is_finite() => {
            if *number >= 0.0 {
                *number as u64
            } else {
                (*number as i64) as u64
            }
        }
        OpValue::BigInt(text) => text
            .parse::<u64>()
            .or_else(|_| text.parse::<i64>().map(|value| value as u64))
            .or_else(|_| text.parse::<i128>().map(|value| value as u64))
            .unwrap_or(0),
        OpValue::Bool(flag) => u64::from(*flag),
        _ => 0,
    }
}

fn usize_callback_value(value: &OpValue) -> usize {
    match value {
        OpValue::BigInt(text) => text
            .parse::<usize>()
            .or_else(|_| text.parse::<u64>().map(|value| value as usize))
            .or_else(|_| text.parse::<i64>().map(|value| value as usize))
            .or_else(|_| text.parse::<i128>().map(|value| value as usize))
            .unwrap_or(0),
        other => unsigned_callback_value(other) as usize,
    }
}

fn float_callback_value(value: &OpValue) -> f64 {
    match value {
        OpValue::Number(number) => *number,
        OpValue::BigInt(text) => text.parse::<f64>().unwrap_or(0.0),
        OpValue::Bool(flag) => f64::from(u8::from(*flag)),
        _ => 0.0,
    }
}

fn pointer_callback_value(value: &OpValue) -> *mut c_void {
    match value {
        OpValue::BigInt(text) => text
            .parse::<u64>()
            .map_or(ptr::null_mut(), |address| address as usize as *mut c_void),
        OpValue::Number(number) if number.is_finite() && *number >= 0.0 => {
            *number as u64 as usize as *mut c_void
        }
        _ => ptr::null_mut(),
    }
}

unsafe fn write_callback_result(context: &CallbackContext, value: &OpValue, result: *mut c_void) {
    macro_rules! write_slot {
        ($ty:ty, $expr:expr) => {{
            // SAFETY: `result` points to a C return slot of type `$ty` supplied by libffi.
            unsafe { result.cast::<$ty>().write($expr) };
        }};
    }
    macro_rules! write_signed_narrow {
        ($ty:ty, $_variant:ident) => {{
            let narrowed = signed_callback_value(value) as $ty;
            write_slot!(raw::ffi_sarg, raw::ffi_sarg::from(narrowed));
        }};
    }
    macro_rules! write_unsigned_narrow {
        ($ty:ty, $_variant:ident) => {{
            let narrowed = unsigned_callback_value(value) as $ty;
            write_slot!(raw::ffi_arg, raw::ffi_arg::from(narrowed));
        }};
    }
    match context.result {
        FfiType::Void => {}
        FfiType::Pointer | FfiType::Buffer | FfiType::ArrayBuffer | FfiType::Function => {
            write_slot!(*mut c_void, pointer_callback_value(value));
        }
        FfiType::String => {
            let pointer = match value {
                OpValue::Text(text) => {
                    CString::new(text.as_str()).map_or(ptr::null_mut(), |cstr| {
                        let pointer = cstr.as_ptr().cast_mut();
                        context.strings.borrow_mut().push(cstr);
                        pointer
                    })
                }
                _ => ptr::null_mut(),
            };
            write_slot!(*mut c_char, pointer);
        }
        FfiType::Bool => write_slot!(raw::ffi_arg, raw::ffi_arg::from(value_to_bool(value))),
        numeric => match_numeric_ffi_type!(
            numeric,
            signed_narrow => write_signed_narrow,
            unsigned_narrow => write_unsigned_narrow,
            int64 => write_slot!(i64, signed_callback_value(value)),
            uint64 => write_slot!(u64, unsigned_callback_value(value)),
            isize => write_slot!(isize, signed_callback_value(value) as isize),
            usize => write_slot!(usize, usize_callback_value(value)),
            float32 => write_slot!(f32, float_callback_value(value) as f32),
            float64 => write_slot!(f64, float_callback_value(value)),
            other => unreachable!("non-numeric FFI types are handled above"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thinpack_engine::HostCallbackError;

    struct DummyHost;

    impl HostCallbacks for DummyHost {
        fn call_callback(
            &self,
            _callback: CallbackId,
            _args: &[OpValue],
        ) -> Result<OpValue, HostCallbackError> {
            Ok(OpValue::Null)
        }

        fn release_callback(&self, _callback: CallbackId) {}
    }

    fn test_context(result: FfiType) -> CallbackContext {
        CallbackContext {
            callback: CallbackId(1),
            host: Rc::new(DummyHost),
            parameters: Vec::new(),
            result,
            strings: RefCell::new(Vec::new()),
        }
    }

    #[test]
    fn write_callback_result_handles_uint64_above_i64_max_and_wrapping() {
        let context = test_context(FfiType::Uint64);
        let mut out = 0_u64;
        // SAFETY: `out` is a valid `u64` return slot.
        unsafe {
            write_callback_result(
                &context,
                &OpValue::BigInt(u64::MAX.to_string()),
                (&raw mut out).cast(),
            );
        }
        assert_eq!(out, u64::MAX);

        // SAFETY: `out` is a valid `u64` return slot.
        unsafe {
            write_callback_result(
                &context,
                &OpValue::BigInt("-1".to_owned()),
                (&raw mut out).cast(),
            );
        }
        assert_eq!(out, u64::MAX);
    }

    #[test]
    fn write_callback_result_handles_usize_max() {
        let context = test_context(FfiType::Usize);
        let mut out = 0_usize;
        // SAFETY: `out` is a valid `usize` return slot.
        unsafe {
            write_callback_result(
                &context,
                &OpValue::BigInt(usize::MAX.to_string()),
                (&raw mut out).cast(),
            );
        }
        assert_eq!(out, usize::MAX);
    }

    #[test]
    fn write_callback_result_aligns_bool_with_call_arguments() {
        let context = test_context(FfiType::Bool);
        for (value, expected) in [
            (OpValue::Bool(true), raw::ffi_arg::from(1_u8)),
            (OpValue::Bool(false), 0),
            (OpValue::Number(1.0), 1),
            (OpValue::Number(0.0), 0),
            (OpValue::Number(f64::NAN), 0),
            (OpValue::Null, 0),
            (OpValue::Text("ok".to_owned()), 1),
        ] {
            let mut out = raw::ffi_arg::MAX;
            // SAFETY: `out` is a valid `ffi_arg` return slot per libffi's closure ABI.
            unsafe {
                write_callback_result(&context, &value, (&raw mut out).cast());
            }
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn write_callback_result_extends_narrow_signed_and_unsigned_to_ffi_arg_width() {
        for (kind, input, expected) in [
            (
                FfiType::Int8,
                OpValue::Number(-1.0),
                raw::ffi_sarg::from(-1_i8),
            ),
            (
                FfiType::Int8,
                OpValue::Number(f64::from(i8::MIN)),
                raw::ffi_sarg::from(i8::MIN),
            ),
            (
                FfiType::Int8,
                OpValue::Number(42.0),
                raw::ffi_sarg::from(42_i8),
            ),
            (
                FfiType::Int16,
                OpValue::Number(-321.0),
                raw::ffi_sarg::from(-321_i16),
            ),
            (
                FfiType::Int32,
                OpValue::Number(-100_000.0),
                raw::ffi_sarg::from(-100_000_i32),
            ),
        ] {
            let context = test_context(kind);
            let mut out = raw::ffi_sarg::MAX;
            // SAFETY: `out` is a valid `ffi_sarg` return slot per libffi's closure ABI.
            unsafe {
                write_callback_result(&context, &input, (&raw mut out).cast());
            }
            assert_eq!(out, expected, "signed narrow return mismatch for {kind:?}");
        }

        for (kind, input, expected) in [
            (
                FfiType::Char,
                OpValue::Number(200.0),
                raw::ffi_arg::from(200_u8),
            ),
            (
                FfiType::Uint8,
                OpValue::Number(255.0),
                raw::ffi_arg::from(255_u8),
            ),
            (
                FfiType::Uint16,
                OpValue::Number(0xabcd_u16.into()),
                raw::ffi_arg::from(0xabcd_u16),
            ),
            (
                FfiType::Uint32,
                OpValue::Number(f64::from(u32::MAX)),
                raw::ffi_arg::from(u32::MAX),
            ),
        ] {
            let context = test_context(kind);
            let mut out = raw::ffi_arg::MAX;
            // SAFETY: `out` is a valid `ffi_arg` return slot per libffi's closure ABI.
            unsafe {
                write_callback_result(&context, &input, (&raw mut out).cast());
            }
            assert_eq!(
                out, expected,
                "unsigned narrow return mismatch for {kind:?}"
            );
        }
    }

    #[test]
    fn reentrant_close_inside_callback_keeps_entry_alive_until_trampoline_returns() {
        use std::cell::Cell;

        struct ClosingHost {
            state: Rc<RefCell<OpState>>,
            pointer: Cell<u64>,
            released: Rc<Cell<bool>>,
        }

        impl HostCallbacks for ClosingHost {
            fn call_callback(
                &self,
                _callback: CallbackId,
                args: &[OpValue],
            ) -> Result<OpValue, HostCallbackError> {
                // Close the callback re-entrantly while its libffi trampoline is active.
                self.state
                    .borrow_mut()
                    .borrow_mut::<FfiState>()
                    .callbacks
                    .remove(&self.pointer.get());
                assert!(
                    !self.released.get(),
                    "CallbackEntry must stay alive while trampoline is on the stack"
                );
                let input = match args {
                    [OpValue::Number(n)] => *n,
                    _ => 0.0,
                };
                Ok(OpValue::Number(input - 10.0))
            }

            fn release_callback(&self, _callback: CallbackId) {
                self.released.set(true);
            }
        }

        let state = Rc::new(RefCell::new(OpState::default()));
        state.borrow_mut().put(FfiState::default());
        let released = Rc::new(Cell::new(false));
        let host = Rc::new(ClosingHost {
            state: Rc::clone(&state),
            pointer: Cell::new(0),
            released: Rc::clone(&released),
        });
        let host_clone = Rc::clone(&host);
        let host_dyn: Rc<dyn HostCallbacks> = host_clone;
        state.borrow_mut().set_host(host_dyn);

        let pointer = {
            let mut guard = state.borrow_mut();
            create_callback(
                &mut guard,
                7,
                FfiDefinition {
                    parameters: vec!["i8".to_owned()],
                    result: "i8".to_owned(),
                },
            )
            .expect("create callback")
        };
        host.pointer.set(pointer);

        // SAFETY: `pointer` is the libffi closure code pointer for `extern "C" fn(i8) -> i8`.
        let callback_fn: extern "C" fn(i8) -> i8 =
            unsafe { std::mem::transmute::<usize, extern "C" fn(i8) -> i8>(pointer as usize) };
        let returned = callback_fn(3);
        assert_eq!(returned, -7);
        assert!(
            released.get(),
            "CallbackEntry should drop once the trampoline unwinds"
        );
        assert!(state.borrow().borrow::<FfiState>().callbacks.is_empty());
    }
}
