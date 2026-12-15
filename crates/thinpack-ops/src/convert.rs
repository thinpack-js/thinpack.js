//! Minimal conversions between [`OpValue`] and the Rust types accepted by `#[op2]`.

use std::borrow::Cow;
use std::fmt;

use thinpack_engine::{OpError, OpValue};

const MAX_SAFE_INTEGER: i128 = 9_007_199_254_740_991;
const MIN_SAFE_INTEGER: i128 = -9_007_199_254_740_991;
const MAX_SAFE_F64: f64 = 9_007_199_254_740_991.0;
const MIN_SAFE_F64: f64 = -9_007_199_254_740_991.0;

/// Converts a Rust error into an [`OpError`] for an op's `Result` return.
///
/// Implemented for [`OpError`] (identity) and [`std::io::Error`] (a generic `Error`
/// named exception).
pub trait IntoOpError {
    /// Converts this error into the engine-neutral exception shape.
    fn into_op_error(self) -> OpError;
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

const fn value_kind(value: &OpValue) -> &'static str {
    match value {
        OpValue::Void => "undefined",
        OpValue::Null => "null",
        OpValue::Bool(_) => "boolean",
        OpValue::Number(_) => "number",
        OpValue::BigInt(_) => "bigint",
        OpValue::Text(_) => "string",
        OpValue::Bytes(_) => "Uint8Array",
        OpValue::ArrayBuffer(_) => "ArrayBuffer",
        OpValue::Error(_) => "error",
    }
}

fn type_error(expected: &str, value: &OpValue) -> OpError {
    OpError::named(
        "TypeError",
        format!("expected {expected}, got {}", value_kind(value)),
    )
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
/// Implemented for booleans, numeric primitives, `String`, `&str`, `Cow<'_, str>`,
/// `Vec<u8>`, `Box<[u8]>`, and `Option<T>`. `null` and `undefined` map to `None`.
pub trait FromOpValue<'a>: Sized {
    /// Converts `value`, returning a `TypeError` or `RangeError` on failure.
    ///
    /// # Errors
    ///
    /// Returns an [`OpError`] for the wrong value kind or an out-of-range number.
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError>;
}

/// Converts a borrowed [`OpValue`] into `T` using its [`FromOpValue`] implementation.
///
/// # Errors
///
/// Returns the conversion [`OpError`] produced by `T`.
pub fn from_op_value<'a, T: FromOpValue<'a>>(value: &'a OpValue) -> Result<T, OpError> {
    T::from_op_value(value)
}

/// Converts a Rust op result into an [`OpValue`].
///
/// `None` maps to [`OpValue::Null`]. Integer results use JavaScript's safe-integer
/// range; use `#[bigint]` for exact 64-bit integer results.
pub trait IntoOpValue {
    /// Converts this value into an [`OpValue`].
    ///
    /// # Errors
    ///
    /// Returns an [`OpError`] when the value cannot be represented.
    fn into_op_value(self) -> Result<OpValue, OpError>;
}

fn number_to_i64(value: &OpValue) -> Result<i64, OpError> {
    let OpValue::Number(number) = *value else {
        return Err(type_error("number", value));
    };
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(type_error("integer", value));
    }
    if !(MIN_SAFE_F64..=MAX_SAFE_F64).contains(&number) {
        return Err(range_error("number out of safe integer range"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the safe-integer range check makes the conversion exact"
    )]
    let integer = number as i64;
    Ok(integer)
}

macro_rules! impl_int {
    ($ty:ty, $name:literal) => {
        impl<'a> FromOpValue<'a> for $ty {
            fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
                let integer = number_to_i64(value)?;
                <$ty>::try_from(integer)
                    .map_err(|_| range_error(concat!("number out of range for ", $name)))
            }
        }

        impl IntoOpValue for $ty {
            fn into_op_value(self) -> Result<OpValue, OpError> {
                let wide = i128::try_from(self)
                    .map_err(|_| range_error(concat!("integer out of range for ", $name)))?;
                if !(MIN_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&wide) {
                    return Err(range_error(concat!(
                        $name,
                        " value is outside the JavaScript safe integer range"
                    )));
                }
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "the safe-integer range check makes the conversion exact"
                )]
                let number = wide as f64;
                Ok(OpValue::Number(number))
            }
        }
    };
}

impl_int!(i8, "i8");
impl_int!(i16, "i16");
impl_int!(i32, "i32");
impl_int!(i64, "i64");
impl_int!(isize, "isize");
impl_int!(u8, "u8");
impl_int!(u16, "u16");
impl_int!(u32, "u32");
impl_int!(u64, "u64");
impl_int!(usize, "usize");

impl<'a> FromOpValue<'a> for bool {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Bool(flag) => Ok(*flag),
            other => Err(type_error("bool", other)),
        }
    }
}

impl IntoOpValue for bool {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(OpValue::Bool(self))
    }
}

impl<'a> FromOpValue<'a> for f32 {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Number(number) =>
            {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "f32 op arguments intentionally narrow JavaScript numbers"
                )]
                Ok(*number as Self)
            }
            other => Err(type_error("f32", other)),
        }
    }
}

impl IntoOpValue for f32 {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(OpValue::Number(f64::from(self)))
    }
}

impl<'a> FromOpValue<'a> for f64 {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Number(number) => Ok(*number),
            other => Err(type_error("f64", other)),
        }
    }
}

impl IntoOpValue for f64 {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(OpValue::Number(self))
    }
}

impl<'a> FromOpValue<'a> for String {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Text(text) => Ok(text.clone()),
            other => Err(type_error("string", other)),
        }
    }
}

impl IntoOpValue for String {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(OpValue::Text(self))
    }
}

impl<'a> FromOpValue<'a> for &'a str {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Text(text) => Ok(text.as_str()),
            other => Err(type_error("string", other)),
        }
    }
}

impl IntoOpValue for &str {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(OpValue::Text(self.to_owned()))
    }
}

impl<'a> FromOpValue<'a> for Cow<'a, str> {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        <&str as FromOpValue<'a>>::from_op_value(value).map(Cow::Borrowed)
    }
}

impl IntoOpValue for Cow<'_, str> {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(OpValue::Text(self.into_owned()))
    }
}

impl<'a> FromOpValue<'a> for &'a [u8] {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Bytes(bytes) => Ok(bytes.as_slice()),
            other => Err(type_error("Uint8Array", other)),
        }
    }
}

impl<'a> FromOpValue<'a> for Vec<u8> {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Bytes(bytes) => Ok(bytes.clone()),
            other => Err(type_error("Uint8Array", other)),
        }
    }
}

impl IntoOpValue for Vec<u8> {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(OpValue::Bytes(self))
    }
}

impl<'a> FromOpValue<'a> for Box<[u8]> {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        <Vec<u8> as FromOpValue<'a>>::from_op_value(value).map(Vec::into_boxed_slice)
    }
}

impl IntoOpValue for Box<[u8]> {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(OpValue::Bytes(self.into_vec()))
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

impl<T: IntoOpValue> IntoOpValue for Option<T> {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        self.map_or(Ok(OpValue::Null), IntoOpValue::into_op_value)
    }
}

impl IntoOpValue for () {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(OpValue::Void)
    }
}

/// Parses a `#[bigint]` argument from an [`OpValue::BigInt`] decimal string.
///
/// # Errors
///
/// Returns a `TypeError` for non-bigint values and a `RangeError` when the value does
/// not fit `T`.
pub fn from_op_bigint<T: std::str::FromStr>(value: &OpValue) -> Result<T, OpError> {
    match value {
        OpValue::BigInt(decimal) => decimal
            .parse()
            .map_err(|_| range_error("bigint out of range")),
        other => Err(type_error("bigint", other)),
    }
}

/// Converts an integer value into an [`OpValue::BigInt`] decimal string.
#[must_use]
pub fn bigint_to_op_value<T: fmt::Display>(value: T) -> OpValue {
    OpValue::BigInt(value.to_string())
}
