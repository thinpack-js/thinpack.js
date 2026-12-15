use std::ffi::c_void;

use deno_core::v8::{self, ArrayBuffer, Local, Object, PinScope, Uint8Array, Value};
use thinpack_engine::{ExceptionInfo, OpError, OpValue};

use crate::LegacyError;

pub(crate) struct ValueError {
    message: String,
    syntax: bool,
}

fn unsupported(message: &str) -> ValueError {
    ValueError {
        message: message.to_owned(),
        syntax: false,
    }
}

impl From<ValueError> for LegacyError {
    fn from(error: ValueError) -> Self {
        Self::UnsupportedValue(error.message)
    }
}

fn bigint_from_decimal<'s>(
    scope: &PinScope<'s, '_, ()>,
    text: &str,
) -> Option<Local<'s, v8::BigInt>> {
    let (negative, digits) = text
        .strip_prefix('-')
        .map_or((false, text), |digits| (true, digits));
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut words: Vec<u64> = vec![0];
    for byte in digits.bytes() {
        let mut carry = u128::from(byte - b'0');
        for word in &mut words {
            let next = u128::from(*word) * 10 + carry;
            *word = u64::try_from(next & u128::from(u64::MAX)).expect("low word fits");
            carry = next >> 64;
        }
        if carry != 0 {
            words.push(u64::try_from(carry).expect("carry fits in u64"));
        }
    }
    v8::BigInt::new_from_words(
        scope,
        negative && words.iter().any(|word| *word != 0),
        &words,
    )
}

pub(crate) fn value_to_op_value(
    scope: &PinScope<'_, '_>,
    value: Local<'_, Value>,
) -> Result<OpValue, ValueError> {
    if value.is_undefined() {
        return Ok(OpValue::Void);
    } else if value.is_null() {
        return Ok(OpValue::Null);
    } else if value.is_boolean() {
        return Ok(OpValue::Bool(value.is_true()));
    } else if value.is_number() {
        return value
            .number_value(scope)
            .map(OpValue::Number)
            .ok_or_else(|| unsupported("unusable JavaScript number"));
    } else if value.is_string() {
        return Ok(OpValue::Text(value.to_rust_string_lossy(scope)));
    } else if value.is_big_int() {
        return Ok(OpValue::BigInt(value.to_rust_string_lossy(scope)));
    }
    if value.is_array_buffer() {
        let Ok(buffer) = Local::<ArrayBuffer>::try_from(value) else {
            return Err(unsupported("expected ArrayBuffer"));
        };
        if buffer.was_detached() {
            return Err(unsupported("detached ArrayBuffer"));
        }
        let length = buffer.byte_length();
        let mut bytes = vec![0_u8; length];
        let Some(view) = Uint8Array::new(scope, buffer, 0, length) else {
            return Err(unsupported("cannot create ArrayBuffer view"));
        };
        let copied = view.copy_contents(&mut bytes);
        bytes.truncate(copied);
        return Ok(OpValue::ArrayBuffer(bytes));
    }
    if value.is_array_buffer_view()
        && let Ok(view) = Local::<v8::ArrayBufferView>::try_from(value)
    {
        if view
            .buffer(scope)
            .is_some_and(|buffer| buffer.was_detached())
        {
            return Err(unsupported("detached ArrayBuffer view"));
        }
        let mut bytes = vec![0_u8; view.byte_length()];
        let copied = view.copy_contents(&mut bytes);
        bytes.truncate(copied);
        return Ok(if value.is_uint8_array() {
            OpValue::Bytes(bytes)
        } else {
            OpValue::ArrayBuffer(bytes)
        });
    }
    Err(ValueError {
        message: format!(
            "unsupported JavaScript value of type `{}`; expected undefined, null, \
             boolean, number, bigint, string, Uint8Array, ArrayBuffer or an ArrayBuffer view",
            resource_type_name(value)
        ),
        syntax: false,
    })
}

fn resource_type_name(value: Local<'_, Value>) -> &'static str {
    if value.is_symbol() {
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

fn make_array_buffer<'s>(scope: &PinScope<'s, '_>, bytes: Vec<u8>) -> Local<'s, ArrayBuffer> {
    let store = ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
    ArrayBuffer::with_backing_store(scope, &store)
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
            .ok_or_else(|| ValueError {
                message: format!("invalid bigint `{text}`"),
                syntax: true,
            }),
        OpValue::Text(text) => v8::String::new(scope, &text)
            .map(Into::into)
            .ok_or_else(|| unsupported("JavaScript string is too long")),
        OpValue::Bytes(bytes) => {
            let len = bytes.len();
            let buffer = make_array_buffer(scope, bytes);
            let view = Uint8Array::new(scope, buffer, 0, len)
                .ok_or_else(|| unsupported("cannot allocate Uint8Array view"))?;
            Ok(view.into())
        }
        OpValue::ArrayBuffer(bytes) => Ok(make_array_buffer(scope, bytes).into()),
        OpValue::Error(error) => Ok(make_error_value(scope, &error)),
    }
}

fn js_string<'s>(scope: &PinScope<'s, '_>, text: &str) -> Local<'s, v8::String> {
    v8::String::new(scope, text).unwrap_or_else(|| v8::String::empty(scope))
}

fn make_error_value<'s>(scope: &PinScope<'s, '_>, error: &OpError) -> Local<'s, Value> {
    let message = js_string(scope, &error.message);
    match error.name.as_str() {
        "Error" => v8::Exception::error(scope, message),
        "RangeError" => v8::Exception::range_error(scope, message),
        "ReferenceError" => v8::Exception::reference_error(scope, message),
        "SyntaxError" => v8::Exception::syntax_error(scope, message),
        "TypeError" => v8::Exception::type_error(scope, message),
        name => {
            let value = v8::Exception::error(scope, message);
            if let Some(object) = value.to_object(scope)
                && let Some(name) = v8::String::new(scope, name)
                && let Some(key) = v8::String::new(scope, "name")
            {
                let _ = object.set(scope, key.into(), name.into());
            }
            value
        }
    }
}

pub(crate) fn throw_op_error<'s>(scope: &PinScope<'s, '_>, error: &OpError) -> Local<'s, Value> {
    scope.throw_exception(make_error_value(scope, error))
}

pub(crate) fn throw_type_error(scope: &PinScope<'_, '_>, message: &str) {
    scope.throw_exception(v8::Exception::type_error(scope, js_string(scope, message)));
}

pub(crate) fn throw_value_error(scope: &PinScope<'_, '_>, error: &ValueError) {
    let exception = if error.syntax {
        v8::Exception::syntax_error(scope, js_string(scope, &error.message))
    } else {
        v8::Exception::type_error(scope, js_string(scope, &error.message))
    };
    scope.throw_exception(exception);
}

pub(crate) fn exception_info(
    scope: &PinScope<'_, '_>,
    exception: Local<'_, Value>,
) -> ExceptionInfo {
    if exception.is_object()
        && let Some(object) = exception.to_object(scope)
    {
        let read = |name: &str| -> Option<String> {
            let key = v8::String::new(scope, name)?;
            let value = object.get(scope, key.into())?;
            value.is_string().then(|| value.to_rust_string_lossy(scope))
        };
        return ExceptionInfo::new(
            read("name").unwrap_or_else(|| "Error".to_owned()),
            read("message").unwrap_or_else(|| exception.to_rust_string_lossy(scope)),
            read("stack"),
        );
    }
    ExceptionInfo::new("Error", error_message(scope, exception), None)
}

pub(crate) fn simple_exception(name: &str, message: impl Into<String>) -> ExceptionInfo {
    ExceptionInfo::new(name, message, None)
}

pub(crate) fn caught_or<'s>(
    scope: &PinScope<'s, '_>,
    caught: Option<Local<'s, Value>>,
    fallback: ExceptionInfo,
) -> ExceptionInfo {
    caught.map_or(fallback, |value| exception_info(scope, value))
}

fn error_message(scope: &PinScope<'_, '_>, value: Local<'_, Value>) -> String {
    if value.is_string() || value.is_boolean() || value.is_null() || value.is_undefined() {
        return value.to_rust_string_lossy(scope);
    }
    if value.is_number() {
        return value
            .number_value(scope)
            .map_or_else(|| "NaN".to_owned(), |number| number.to_string());
    }
    format!(
        "thrown JavaScript value of type `{}`",
        resource_type_name(value)
    )
}

pub(crate) fn external_usize(value: Local<'_, Value>) -> Option<usize> {
    let external = Local::<v8::External>::try_from(value).ok()?;
    Some(external.value().addr())
}

pub(crate) fn external_from_usize<'s>(scope: &PinScope<'s, '_>, value: usize) -> Local<'s, Value> {
    let pointer = std::ptr::without_provenance_mut::<c_void>(value);
    v8::External::new(scope, pointer).into()
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is checked to be a non-negative integral f64 within u32 range before the cast"
)]
pub(crate) fn u32_arg(scope: &PinScope<'_, '_>, value: Local<'_, Value>) -> Option<u32> {
    let number = value.number_value(scope)?;
    if !number.is_finite()
        || number.fract() != 0.0
        || !(0.0..=f64::from(u32::MAX)).contains(&number)
    {
        return None;
    }
    Some(number as u32)
}

pub(crate) fn bool_arg(value: Local<'_, Value>) -> Option<bool> {
    value.is_boolean().then(|| value.is_true())
}

pub(crate) fn hidden_object<'s>(
    scope: &PinScope<'s, '_>,
    object: &Object,
    key: &str,
) -> Option<Local<'s, Object>> {
    let key = v8::String::new(scope, key)?;
    Local::<Object>::try_from(object.get(scope, key.into())?).ok()
}

pub(crate) fn hidden_function<'s>(
    scope: &PinScope<'s, '_>,
    object: &Object,
    key: &str,
) -> Option<Local<'s, v8::Function>> {
    let key = v8::String::new(scope, key)?;
    Local::<v8::Function>::try_from(object.get(scope, key.into())?).ok()
}
