use std::cell::RefCell;
use std::ffi::{CString, c_char, c_int, c_uchar};
use std::rc::Rc;

use rusqlite::ffi;
use thinpack_engine::{CallbackId, HostCallbackError, HostCallbacks, OpState, OpValue};
use thinpack_ops::JsErrorBox;

/// The `enc` argument of `sqlite3_result_text64`/`sqlite3_bind_text64` is a
/// single byte.
#[expect(
    clippy::cast_possible_truncation,
    reason = "SQLITE_UTF8 is 1 and fits in the single-byte encoding argument"
)]
pub(crate) const UTF8: c_uchar = ffi::SQLITE_UTF8 as u8;

const OUT_OF_RANGE: &str = "ERR_OUT_OF_RANGE";
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Default)]
pub(crate) struct Pending(Option<JsErrorBox>);

/// Owns a registered JS callback id and releases it via [`HostCallbacks`] on
/// drop, without requiring an active JS frame or `OpState` borrow.
pub(crate) struct OwnedCallback {
    id: CallbackId,
    host: Option<Rc<dyn HostCallbacks>>,
}

impl OwnedCallback {
    pub(crate) fn new(state: &OpState, id: u32) -> Self {
        Self {
            id: CallbackId(id),
            host: state.host().cloned(),
        }
    }

    pub(crate) fn optional(state: &OpState, id: u32) -> Option<Self> {
        (id != 0).then(|| Self::new(state, id))
    }

    pub(crate) const fn id(&self) -> CallbackId {
        self.id
    }
}

impl Drop for OwnedCallback {
    fn drop(&mut self) {
        if let Some(host) = &self.host {
            host.release_callback(self.id);
        }
    }
}

#[derive(Clone)]
struct Frame {
    state: Rc<RefCell<OpState>>,
}

thread_local! {
    static FRAME: RefCell<Option<Frame>> = const { RefCell::new(None) };
}

pub(crate) struct Installed {
    previous: Option<Frame>,
}

impl Drop for Installed {
    fn drop(&mut self) {
        FRAME.with(|slot| slot.borrow_mut().clone_from(&self.previous));
    }
}

pub(crate) fn install(state: &Rc<RefCell<OpState>>) -> Installed {
    let frame = Frame {
        state: Rc::clone(state),
    };
    let previous = FRAME.with(|slot| slot.borrow_mut().replace(frame));
    Installed { previous }
}

pub(crate) fn with_frame<T>(run: impl FnOnce(&Rc<RefCell<OpState>>) -> T) -> Option<T> {
    let frame = FRAME.with(|slot| slot.borrow().clone())?;
    Some(run(&frame.state))
}

fn error_box(error: HostCallbackError) -> JsErrorBox {
    match error {
        HostCallbackError::Exception(exception) => {
            JsErrorBox::new(exception.name, exception.message).with_properties(exception.properties)
        }
        other => JsErrorBox::new("Error", other.to_string()),
    }
}

pub(crate) fn record(state: &Rc<RefCell<OpState>>, failure: HostCallbackError) {
    state.borrow_mut().borrow_mut::<Pending>().0 = Some(error_box(failure));
}

pub(crate) fn invoke(
    state: &Rc<RefCell<OpState>>,
    callback: CallbackId,
    arguments: &[OpValue],
) -> Option<OpValue> {
    let host = state.borrow().host().cloned()?;
    match host.call_callback(callback, arguments) {
        Ok(value) => Some(value),
        Err(failure) => {
            record(state, failure);
            None
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "JavaScript callback results coerce to SQLite int32 codes"
)]
pub(crate) fn int32_value(value: &OpValue) -> Option<i32> {
    match value {
        OpValue::Number(number) if number.is_finite() => Some(*number as i32),
        OpValue::Bool(value) => Some(i32::from(*value)),
        OpValue::Null | OpValue::Void => Some(0),
        _ => None,
    }
}

pub(crate) fn is_truthy(value: &OpValue) -> bool {
    match value {
        OpValue::Void | OpValue::Null => false,
        OpValue::Bool(value) => *value,
        OpValue::Number(number) => *number != 0.0 && !number.is_nan(),
        OpValue::BigInt(text) => text
            .trim_start_matches('-')
            .bytes()
            .any(|byte| byte != b'0'),
        OpValue::Text(text) => !text.is_empty(),
        OpValue::Bytes(_)
        | OpValue::ArrayBuffer(_)
        | OpValue::Array(_)
        | OpValue::Object(_)
        | OpValue::Error(_) => true,
        OpValue::MutableBytes(bytes) => !bytes.borrow().is_empty(),
    }
}

pub(crate) fn finish(
    state: &Rc<RefCell<OpState>>,
    failure: Option<JsErrorBox>,
) -> Result<(), JsErrorBox> {
    if let Some(pending) = state.borrow_mut().borrow_mut::<Pending>().0.take() {
        return Err(pending);
    }
    failure.map_or(Ok(()), Err)
}

pub(crate) fn to_op_value(
    state: &Rc<RefCell<OpState>>,
    value: *mut ffi::sqlite3_value,
    big_int: bool,
) -> Option<OpValue> {
    // SAFETY: `value` is a `sqlite3_value` SQLite owns for the duration of the
    // function callback that received it.
    let kind = unsafe { ffi::sqlite3_value_type(value) };
    match kind {
        ffi::SQLITE_INTEGER => {
            // SAFETY: same `value`; the integer accessor only reads it.
            let integer = unsafe { ffi::sqlite3_value_int64(value) };
            if big_int {
                return Some(OpValue::BigInt(integer.to_string()));
            }
            if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&integer) {
                record_range_error(state, integer);
                return None;
            }
            #[expect(
                clippy::cast_precision_loss,
                reason = "`integer` is within the JavaScript safe integer range, so the f64 is exact"
            )]
            Some(OpValue::Number(integer as f64))
        }
        ffi::SQLITE_FLOAT => {
            // SAFETY: same `value`; the double accessor only reads it.
            Some(OpValue::Number(unsafe { ffi::sqlite3_value_double(value) }))
        }
        ffi::SQLITE_TEXT => {
            // SAFETY: same `value`; the returned pointer stays valid until SQLite
            // reclaims the value after this callback returns.
            let text = unsafe { ffi::sqlite3_value_text(value) };
            // SAFETY: same `value`; the length is the byte length of that text.
            let length = unsafe { ffi::sqlite3_value_bytes(value) };
            let bytes = slice(text.cast::<u8>(), length);
            Some(OpValue::Text(String::from_utf8_lossy(bytes).into()))
        }
        ffi::SQLITE_BLOB => {
            // SAFETY: same `value`; the returned pointer stays valid until SQLite
            // reclaims the value after this callback returns.
            let blob = unsafe { ffi::sqlite3_value_blob(value) };
            // SAFETY: same `value`; the length is the byte length of that blob.
            let length = unsafe { ffi::sqlite3_value_bytes(value) };
            Some(OpValue::Bytes(slice(blob.cast::<u8>(), length).to_vec()))
        }
        _ => Some(OpValue::Null),
    }
}

pub(crate) fn to_sqlite(context: *mut ffi::sqlite3_context, value: &OpValue) {
    match value {
        OpValue::Void | OpValue::Null => {
            // SAFETY: `context` is the function context SQLite passed to the callback
            // that produced this value.
            unsafe { ffi::sqlite3_result_null(context) };
        }
        OpValue::Number(number) => {
            // SAFETY: same `context`.
            unsafe { ffi::sqlite3_result_double(context, *number) };
        }
        OpValue::BigInt(text) => match text.parse::<i64>() {
            Ok(integer) => {
                // SAFETY: same `context`.
                unsafe { ffi::sqlite3_result_int64(context, integer) };
            }
            Err(_) => result_error(
                context,
                "BigInt value is too large to be returned from a function",
            ),
        },
        OpValue::Text(text) => {
            // SAFETY: `text` is a live Rust string until the end of this branch, and
            // SQLITE_TRANSIENT makes SQLite copy it before returning.
            unsafe {
                ffi::sqlite3_result_text64(
                    context,
                    text.as_ptr().cast::<c_char>(),
                    text.len() as u64,
                    ffi::SQLITE_TRANSIENT(),
                    UTF8,
                );
            }
        }
        OpValue::Bytes(bytes) | OpValue::ArrayBuffer(bytes) => {
            result_blob(context, bytes);
        }
        _ => {
            result_error(
                context,
                "Returned JavaScript value cannot be converted to a SQLite value",
            );
        }
    }
}

fn record_range_error(state: &Rc<RefCell<OpState>>, integer: i64) {
    let message = format!("Value is too large to be represented as a JavaScript number: {integer}");
    let exception = thinpack_engine::ExceptionInfo::new("RangeError", message, None)
        .with_property("code", OUT_OF_RANGE);
    record(state, HostCallbackError::Exception(exception));
}

pub(crate) fn result_blob(context: *mut ffi::sqlite3_context, bytes: &[u8]) {
    // SAFETY: `bytes` is live for the duration of the call and SQLITE_TRANSIENT
    // makes SQLite copy it before returning.
    unsafe {
        ffi::sqlite3_result_blob64(
            context,
            bytes.as_ptr().cast(),
            bytes.len() as u64,
            ffi::SQLITE_TRANSIENT(),
        );
    }
}

pub(crate) fn result_error(context: *mut ffi::sqlite3_context, message: &str) {
    let message = CString::new(message).unwrap_or_default();
    // SAFETY: `message` is NUL-terminated and outlives the call; -1 makes SQLite
    // read up to the terminator.
    unsafe { ffi::sqlite3_result_error(context, message.as_ptr(), -1) };
}

pub(crate) const fn slice<'a>(pointer: *const u8, length: c_int) -> &'a [u8] {
    if pointer.is_null() || length <= 0 {
        &[]
    } else {
        #[expect(
            clippy::cast_sign_loss,
            reason = "the guard above proves `length` is positive"
        )]
        let length = length as usize;
        // SAFETY: the guard proves `pointer` is non-null and `length` positive;
        // callers only pass SQLite-owned buffers with that many valid bytes.
        unsafe { std::slice::from_raw_parts(pointer, length) }
    }
}
