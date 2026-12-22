//! Conversions between [`OpValue`] and the Rust types accepted by `#[op2]`.
use std::fmt;
use thinpack_engine::{OpError, OpValue};
const MAX_SAFE_INTEGER: i128 = 9_007_199_254_740_991;
const MIN_SAFE_INTEGER: i128 = -MAX_SAFE_INTEGER;
pub(crate) const MAX_SAFE_F64: f64 = 9_007_199_254_740_991.0;
pub(crate) const MIN_SAFE_F64: f64 = -MAX_SAFE_F64;

/// Parses an exact JavaScript safe integer from an `f64`.
pub(crate) fn parse_safe_integer(number: f64) -> Option<i64> {
    if !number.is_finite()
        || number.fract() != 0.0
        || !(MIN_SAFE_F64..=MAX_SAFE_F64).contains(&number)
    {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "value is within the safe integer range"
    )]
    Some(number as i64)
}

/// Converts an integer into an exact `f64` when it is within JavaScript's safe range.
pub(crate) fn safe_i128_to_f64(value: i128) -> Option<f64> {
    if !(MIN_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value) {
        return None;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "value is within the exact JavaScript safe integer range"
    )]
    Some(value as f64)
}

/// Converts an unsigned integer into an exact `f64` when it is within JavaScript's safe range.
pub(crate) fn safe_u128_to_f64(value: u128) -> Option<f64> {
    safe_i128_to_f64(i128::try_from(value).ok()?)
}

/// Converts an op error into an [`OpError`] for a fallible `Result` return.
///
/// Implemented for [`OpError`], [`std::io::Error`] (generic `Error`), and
/// [`crate::JsErrorBox`] (which carries class, message, and additional properties).
pub trait IntoOpError {
    /// Converts this error into the engine-neutral exception shape.
    fn into_op_error(self) -> OpError;
}
impl IntoOpValue for OpValue {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(self)
    }
}

impl<'a> FromOpValue<'a> for OpValue {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        Ok(value.clone())
    }
}

impl FromOwnedOpValue for OpValue {
    fn from_owned_op_value(value: OpValue) -> Result<Self, OpError> {
        Ok(value)
    }
}

impl IntoOpError for OpError {
    fn into_op_error(self) -> OpError {
        self
    }
}
impl IntoOpError for std::io::Error {
    fn into_op_error(self) -> OpError {
        OpError::new(self.to_string())
    }
}
fn type_error(expected: &str) -> OpError {
    OpError::named("TypeError", format!("expected {expected}"))
}
fn range_error(message: impl Into<String>) -> OpError {
    OpError::named("RangeError", message)
}

/// Returns the argument at `index`; missing arguments read as `undefined`.
#[must_use]
pub fn arg_value(args: &[OpValue], index: usize) -> &OpValue {
    const MISSING: OpValue = OpValue::Void;
    args.get(index).unwrap_or(&MISSING)
}

/// Converts a borrowed [`OpValue`] into a Rust argument type.
///
/// Supports booleans, numeric primitives, `String`, `&str`, `&[u8]`, `Vec<u8>`,
/// `Box<[u8]>`, and `Option<T>` (`null`/`undefined` map to `None`).
pub trait FromOpValue<'a>: Sized {
    /// Converts `value`.
    ///
    /// # Errors
    /// Returns a `TypeError` or `RangeError`.
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError>;
}

/// Converts an owned [`OpValue`] into a Rust argument type, moving owned strings and
/// byte buffers out of the value without cloning.
pub trait FromOwnedOpValue: Sized {
    /// Converts `value` by ownership.
    ///
    /// # Errors
    /// Returns a `TypeError` or `RangeError`.
    fn from_owned_op_value(value: OpValue) -> Result<Self, OpError>;
}

/// Converts a Rust op result into an [`OpValue`].
///
/// `None` maps to [`OpValue::Null`]. Integers use the safe-integer range; use
/// `#[bigint]` for exact 64-bit integer results.
pub trait IntoOpValue {
    /// Converts this value into an [`OpValue`].
    ///
    /// # Errors
    /// Returns an [`OpError`] when the value cannot be represented.
    fn into_op_value(self) -> Result<OpValue, OpError>;
}

fn number_to_i64(value: &OpValue) -> Result<i64, OpError> {
    let OpValue::Number(number) = *value else {
        return Err(type_error("number"));
    };
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(type_error("integer"));
    }
    if !(MIN_SAFE_F64..=MAX_SAFE_F64).contains(&number) {
        return Err(range_error("number out of safe integer range"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "value is within the safe integer range"
    )]
    Ok(number as i64)
}

macro_rules! impl_ints {
    ($($ty:ty => $name:literal),* $(,)?) => {$(
        impl<'a> FromOpValue<'a> for $ty {
            fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
                let integer = number_to_i64(value)?;
                <$ty>::try_from(integer)
                    .map_err(|_| range_error(concat!("number out of range for ", $name)))
            }
        }
        impl FromOwnedOpValue for $ty {
            fn from_owned_op_value(value: OpValue) -> Result<Self, OpError> {
                Self::from_op_value(&value)
            }
        }
    )*};
}
impl_ints! {
    i8 => "i8", i16 => "i16", i32 => "i32", i64 => "i64", isize => "isize",
    u8 => "u8", u16 => "u16", u32 => "u32", u64 => "u64", usize => "usize",
}

macro_rules! impl_into_checked_ints {
    ($($ty:ty => $name:literal, |$value:ident| $wide:expr);* $(;)?) => {$(
        impl IntoOpValue for $ty {
            fn into_op_value(self) -> Result<OpValue, OpError> {
                let $value = self;
                let wide: Option<i128> = $wide;
                let number = wide.and_then(safe_i128_to_f64).ok_or_else(|| {
                    range_error(concat!(
                        $name,
                        " value is outside the JavaScript safe integer range"
                    ))
                })?;
                Ok(OpValue::Number(number))
            }
        }
    )*};
}
impl_into_checked_ints! {
    i64 => "i64", |v| Some(i128::from(v));
    u64 => "u64", |v| Some(i128::from(v));
    isize => "isize", |v| i128::try_from(v).ok();
    usize => "usize", |v| i128::try_from(v).ok();
}

macro_rules! impl_from {
    ($ty:ty, $expected:literal, $variant:ident, |$value:ident| $convert:expr, |$owned:ident| $convert_owned:expr) => {
        impl<'a> FromOpValue<'a> for $ty {
            fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
                match value {
                    OpValue::$variant($value) => Ok($convert),
                    _ => Err(type_error($expected)),
                }
            }
        }
        impl FromOwnedOpValue for $ty {
            fn from_owned_op_value(value: OpValue) -> Result<Self, OpError> {
                match value {
                    OpValue::$variant($owned) => Ok($convert_owned),
                    _ => Err(type_error($expected)),
                }
            }
        }
    };
}
impl_from!(bool, "bool", Bool, |flag| *flag, |flag| flag);
impl_from!(f64, "f64", Number, |number| *number, |number| number);
impl_from!(String, "string", Text, |text| text.clone(), |text| text);
impl_from!(
    Vec<u8>,
    "Uint8Array",
    Bytes,
    |bytes| bytes.clone(),
    |bytes| bytes
);
impl_from!(
    Box<[u8]>,
    "Uint8Array",
    Bytes,
    |bytes| Box::from(bytes.as_slice()),
    |bytes| bytes.into_boxed_slice()
);

impl<'a> FromOpValue<'a> for f32 {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Number(number) =>
            {
                #[expect(clippy::cast_possible_truncation, reason = "narrow f32 arg")]
                Ok(*number as Self)
            }
            _ => Err(type_error("f32")),
        }
    }
}

impl FromOwnedOpValue for f32 {
    fn from_owned_op_value(value: OpValue) -> Result<Self, OpError> {
        Self::from_op_value(&value)
    }
}

macro_rules! impl_into {
    ($($ty:ty, |$value:ident| $out:expr);* $(;)?) => {$(
        impl IntoOpValue for $ty {
            fn into_op_value(self) -> Result<OpValue, OpError> {
                let $value = self;
                Ok($out)
            }
        }
    )*};
}
impl_into! {
    bool, |v| OpValue::Bool(v);
    i8, |v| OpValue::Number(f64::from(v));
    i16, |v| OpValue::Number(f64::from(v));
    i32, |v| OpValue::Number(f64::from(v));
    u8, |v| OpValue::Number(f64::from(v));
    u16, |v| OpValue::Number(f64::from(v));
    u32, |v| OpValue::Number(f64::from(v));
    f32, |v| OpValue::Number(f64::from(v));
    f64, |v| OpValue::Number(v);
    String, |v| OpValue::Text(v);
    &str, |v| OpValue::Text(v.to_owned());
    Vec<u8>, |v| OpValue::Bytes(v);
    Box<[u8]>, |v| OpValue::Bytes(v.into_vec());
    (), |_v| OpValue::Void;
}

impl<'a> FromOpValue<'a> for &'a str {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Text(text) => Ok(text),
            _ => Err(type_error("string")),
        }
    }
}
impl<'a> FromOpValue<'a> for &'a [u8] {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Bytes(bytes) => Ok(bytes),
            _ => Err(type_error("Uint8Array")),
        }
    }
}
impl<'a, T: FromOpValue<'a>> FromOpValue<'a> for Option<T> {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Void | OpValue::Null => Ok(None),
            other => T::from_op_value(other).map(Some),
        }
    }
}
impl<T: FromOwnedOpValue> FromOwnedOpValue for Option<T> {
    fn from_owned_op_value(value: OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Void | OpValue::Null => Ok(None),
            other => T::from_owned_op_value(other).map(Some),
        }
    }
}
impl<T: IntoOpValue> IntoOpValue for Option<T> {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        self.map_or(Ok(OpValue::Null), IntoOpValue::into_op_value)
    }
}

/// Parses a `#[bigint]` argument from an [`OpValue::BigInt`] decimal string.
///
/// # Errors
/// Returns `TypeError` for non-bigint values and `RangeError` when out of range.
pub fn from_op_bigint<T: std::str::FromStr>(value: &OpValue) -> Result<T, OpError> {
    match value {
        OpValue::BigInt(decimal) => decimal
            .parse()
            .map_err(|_| range_error("bigint out of range")),
        _ => Err(type_error("bigint")),
    }
}
/// Converts an integer value into an [`OpValue::BigInt`] decimal string.
#[must_use]
pub fn bigint_to_op_value<T: fmt::Display>(value: T) -> OpValue {
    OpValue::BigInt(value.to_string())
}

#[cfg(test)]
mod tests {
    use thinpack_engine::OpValue;

    use crate::{FromOwnedOpValue, JsBuffer};

    #[test]
    fn from_owned_moves_buffers_and_strings_without_cloning() {
        let text = String::from("zero-copy-async-text");
        let text_ptr = text.as_ptr();
        let moved_text = String::from_owned_op_value(OpValue::Text(text)).expect("string");
        assert_eq!(moved_text.as_ptr(), text_ptr);

        let bytes = vec![1_u8, 2, 3, 4, 5];
        let bytes_ptr = bytes.as_ptr();
        let moved_bytes = Vec::<u8>::from_owned_op_value(OpValue::Bytes(bytes)).expect("vec");
        assert_eq!(moved_bytes.as_ptr(), bytes_ptr);

        let js_bytes = vec![9_u8, 8, 7];
        let js_ptr = js_bytes.as_ptr();
        let moved_js = JsBuffer::from_owned_op_value(OpValue::Bytes(js_bytes)).expect("js buffer");
        assert_eq!(moved_js.as_ptr(), js_ptr);

        let opt_bytes = vec![4_u8, 5, 6];
        let opt_ptr = opt_bytes.as_ptr();
        let moved_opt = Option::<Vec<u8>>::from_owned_op_value(OpValue::Bytes(opt_bytes))
            .expect("optional vec")
            .expect("some");
        assert_eq!(moved_opt.as_ptr(), opt_ptr);
        assert_eq!(
            Option::<Vec<u8>>::from_owned_op_value(OpValue::Null).expect("null"),
            None
        );
    }
}
