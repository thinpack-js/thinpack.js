use std::ffi::c_void;

use deno_core::v8::{self, ArrayBuffer, Local, Object, PinScope, Uint8Array, Value};
use thinpack_engine::{OpError, OpValue};

use crate::bigint::{bigint_from_decimal, bigint_to_decimal};

/// Failure while converting between V8 values and the engine-neutral value envelope.
#[derive(Debug)]
pub(crate) enum ValueError {
    Unsupported(String),
    InvalidBigInt(String),
}

impl ValueError {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Unsupported(message) | Self::InvalidBigInt(message) => message,
        }
    }
}

fn string_lossy(scope: &PinScope<'_, '_>, value: Local<'_, Value>) -> String {
    value.to_rust_string_lossy(scope)
}

fn typed_array_bytes(
    scope: &PinScope<'_, '_>,
    view: &v8::ArrayBufferView,
    length: usize,
) -> Result<Vec<u8>, ValueError> {
    if view
        .buffer(scope)
        .is_some_and(|buffer| buffer.was_detached())
    {
        return Err(ValueError::Unsupported(
            "detached ArrayBuffer view".to_owned(),
        ));
    }
    let mut bytes = vec![0_u8; length];
    let copied = view.copy_contents(&mut bytes);
    bytes.truncate(copied);
    Ok(bytes)
}

fn array_buffer_bytes(value: Local<'_, Value>) -> Result<Vec<u8>, ValueError> {
    let Ok(buffer) = Local::<ArrayBuffer>::try_from(value) else {
        return Err(ValueError::Unsupported("expected ArrayBuffer".to_owned()));
    };
    if buffer.was_detached() {
        return Err(ValueError::Unsupported("detached ArrayBuffer".to_owned()));
    }
    let length = buffer.byte_length();
    if length == 0 {
        return Ok(Vec::new());
    }
    let Some(data) = buffer.data() else {
        return Err(ValueError::Unsupported("detached ArrayBuffer".to_owned()));
    };
    // SAFETY: `data` points to the backing store of a live, non-detached
    // ArrayBuffer with `length` bytes. The bytes are copied before returning,
    // so no pointer into V8-managed memory escapes.
    let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), length) };
    Ok(bytes.to_vec())
}

pub(crate) fn value_to_op_value(
    scope: &PinScope<'_, '_>,
    value: Local<'_, Value>,
) -> Result<OpValue, ValueError> {
    if value.is_undefined() {
        return Ok(OpValue::Void);
    }
    if value.is_null() {
        return Ok(OpValue::Null);
    }
    if value.is_boolean() {
        return Ok(OpValue::Bool(value.is_true()));
    }
    if value.is_number() {
        return value
            .number_value(scope)
            .map(OpValue::Number)
            .ok_or_else(|| ValueError::Unsupported("unusable JavaScript number".to_owned()));
    }
    if value.is_string() {
        return Ok(OpValue::Text(string_lossy(scope, value)));
    }
    if value.is_big_int() {
        let Ok(bigint) = Local::<v8::BigInt>::try_from(value) else {
            return Err(ValueError::Unsupported(
                "unusable JavaScript bigint".to_owned(),
            ));
        };
        return Ok(OpValue::BigInt(bigint_to_decimal(bigint)));
    }
    if value.is_array_buffer() {
        return array_buffer_bytes(value).map(OpValue::ArrayBuffer);
    }
    if value.is_array_buffer_view()
        && let Ok(view) = Local::<v8::ArrayBufferView>::try_from(value)
    {
        let length = view.byte_length();
        let bytes = typed_array_bytes(scope, &view, length)?;
        return if value.is_uint8_array() {
            Ok(OpValue::Bytes(bytes))
        } else {
            Ok(OpValue::ArrayBuffer(bytes))
        };
    }
    Err(ValueError::Unsupported(format!(
        "unsupported JavaScript value of type `{}`; expected undefined, null, \
         boolean, number, bigint, string, Uint8Array, ArrayBuffer or an ArrayBuffer view",
        resource_type_name(value)
    )))
}

fn resource_type_name(value: Local<'_, Value>) -> &'static str {
    if value.is_undefined() {
        "undefined"
    } else if value.is_null() {
        "null"
    } else if value.is_boolean() {
        "boolean"
    } else if value.is_number() {
        "number"
    } else if value.is_string() {
        "string"
    } else if value.is_big_int() {
        "bigint"
    } else if value.is_symbol() {
        "symbol"
    } else if value.is_function() {
        "function"
    } else if value.is_array() {
        "array"
    } else if value.is_promise() {
        "promise"
    } else if value.is_object() {
        "object"
    } else {
        "unknown"
    }
}

pub(crate) fn make_array_buffer<'s>(
    scope: &PinScope<'s, '_>,
    bytes: &[u8],
) -> Local<'s, ArrayBuffer> {
    let buffer = ArrayBuffer::new(scope, bytes.len());
    if !bytes.is_empty() {
        let data = buffer
            .data()
            .expect("a fresh ArrayBuffer has a backing store");
        // SAFETY: the fresh ArrayBuffer owns `bytes.len()` writable bytes and
        // no other handle aliases its backing store yet.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.as_ptr().cast::<u8>(), bytes.len());
        }
    }
    buffer
}

pub(crate) fn make_bytes<'s>(
    scope: &PinScope<'s, '_>,
    bytes: &[u8],
) -> Result<Local<'s, Value>, ValueError> {
    let buffer = make_array_buffer(scope, bytes);
    let view = Uint8Array::new(scope, buffer, 0, bytes.len())
        .ok_or_else(|| ValueError::Unsupported("cannot allocate Uint8Array view".to_owned()))?;
    Ok(view.into())
}

pub(crate) fn op_value_to_v8<'s>(
    scope: &PinScope<'s, '_>,
    value: OpValue,
) -> Result<Local<'s, Value>, ValueError> {
    match value {
        OpValue::Void => Ok(v8::undefined(scope).into()),
        OpValue::Null => Ok(v8::null(scope).into()),
        OpValue::Bool(value) => Ok(v8::Boolean::new(scope, value).into()),
        OpValue::Number(value) => Ok(v8::Number::new(scope, value).into()),
        OpValue::BigInt(text) => bigint_from_decimal(scope, &text)
            .map(Into::into)
            .ok_or_else(|| ValueError::InvalidBigInt(format!("invalid bigint `{text}`"))),
        OpValue::Text(text) => v8::String::new(scope, &text)
            .map(Into::into)
            .ok_or_else(|| ValueError::Unsupported("JavaScript string is too long".to_owned())),
        OpValue::Bytes(bytes) => make_bytes(scope, &bytes),
        OpValue::ArrayBuffer(bytes) => Ok(make_array_buffer(scope, &bytes).into()),
        OpValue::Error(error) => Ok(make_error_value(scope, &error)),
    }
}

pub(crate) fn make_error_value<'s>(scope: &PinScope<'s, '_>, error: &OpError) -> Local<'s, Value> {
    let message =
        v8::String::new(scope, &error.message).unwrap_or_else(|| v8::String::empty(scope));
    match error.name.as_str() {
        "Error" => v8::Exception::error(scope, message),
        "RangeError" => v8::Exception::range_error(scope, message),
        "ReferenceError" => v8::Exception::reference_error(scope, message),
        "SyntaxError" => v8::Exception::syntax_error(scope, message),
        "TypeError" => v8::Exception::type_error(scope, message),
        name => {
            let value = v8::Exception::error(scope, message);
            if let Some(object) = value.to_object(scope)
                && let Some(name_string) = v8::String::new(scope, name)
                && let Some(key) = v8::String::new(scope, "name")
            {
                let _ = object.set(scope, key.into(), name_string.into());
            }
            value
        }
    }
}

pub(crate) fn throw_op_error<'s>(scope: &PinScope<'s, '_>, error: &OpError) -> Local<'s, Value> {
    let value = make_error_value(scope, error);
    scope.throw_exception(value)
}

pub(crate) fn throw_type_error(scope: &PinScope<'_, '_>, message: &str) {
    let message = v8::String::new(scope, message).unwrap_or_else(|| v8::String::empty(scope));
    let value = v8::Exception::type_error(scope, message);
    scope.throw_exception(value);
}

pub(crate) fn throw_value_error(scope: &PinScope<'_, '_>, error: &ValueError) {
    match error {
        ValueError::Unsupported(message) => throw_type_error(scope, message),
        ValueError::InvalidBigInt(message) => {
            let text = v8::String::new(scope, message).unwrap_or_else(|| v8::String::empty(scope));
            let value = v8::Exception::syntax_error(scope, text);
            scope.throw_exception(value);
        }
    }
}

/// Converts a V8 exception value to the engine-neutral exception shape.
pub(crate) fn exception_info(
    scope: &PinScope<'_, '_>,
    exception: Local<'_, Value>,
) -> thinpack_engine::ExceptionInfo {
    if exception.is_object()
        && let Some(object) = exception.to_object(scope)
    {
        let read = |name: &str| -> Option<String> {
            let key = v8::String::new(scope, name)?;
            let value = object.get(scope, key.into())?;
            value.is_string().then(|| value.to_rust_string_lossy(scope))
        };
        let name = read("name").unwrap_or_else(|| "Error".to_owned());
        let message = read("message").unwrap_or_else(|| string_lossy(scope, exception));
        let stack = read("stack");
        return thinpack_engine::ExceptionInfo::new(name, message, stack);
    }
    thinpack_engine::ExceptionInfo::new("Error", error_message(scope, exception), None)
}

fn error_message(scope: &PinScope<'_, '_>, value: Local<'_, Value>) -> String {
    if value.is_string() {
        string_lossy(scope, value)
    } else if value.is_number() {
        value
            .number_value(scope)
            .map_or_else(|| "NaN".to_owned(), |number| number.to_string())
    } else if value.is_boolean() {
        value.is_true().to_string()
    } else if value.is_null() {
        "null".to_owned()
    } else if value.is_undefined() {
        "undefined".to_owned()
    } else {
        format!(
            "thrown JavaScript value of type `{}`",
            resource_type_name(value)
        )
    }
}

/// Reads an integer carried by an external callback value.
pub(crate) fn external_usize(value: Local<'_, Value>) -> Option<usize> {
    let external = Local::<v8::External>::try_from(value).ok()?;
    Some(external.value().addr())
}

/// Creates a V8 `External` holding an integer id without dereferencing it.
pub(crate) fn external_from_usize<'s>(scope: &PinScope<'s, '_>, value: usize) -> Local<'s, Value> {
    let pointer = std::ptr::without_provenance_mut::<c_void>(value);
    v8::External::new(scope, pointer).into()
}

/// Reads a JavaScript number argument as a u32.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is checked to be a non-negative integral f64 within u32 range before the cast"
)]
pub(crate) fn u32_arg(scope: &PinScope<'_, '_>, value: Local<'_, Value>) -> Option<u32> {
    let number = value.number_value(scope)?;
    if !number.is_finite() || number.fract() != 0.0 || number < 0.0 || number > f64::from(u32::MAX)
    {
        return None;
    }
    Some(number as u32)
}

/// Reads a JavaScript boolean argument.
pub(crate) fn bool_arg(value: Local<'_, Value>) -> Option<bool> {
    value.is_boolean().then(|| value.is_true())
}

/// Sets a property on a V8 object.
pub(crate) fn set_property<'s>(
    scope: &PinScope<'s, '_>,
    object: &Object,
    key: &str,
    value: Local<'s, Value>,
) -> Option<bool> {
    let key = v8::String::new(scope, key)?;
    object.set(scope, key.into(), value)
}

/// Returns a hidden namespace object property.
pub(crate) fn hidden_property<'s>(
    scope: &PinScope<'s, '_>,
    object: &Object,
    key: &str,
) -> Option<Local<'s, Value>> {
    let key = v8::String::new(scope, key)?;
    object.get(scope, key.into())
}
