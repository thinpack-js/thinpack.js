//! Shared safe-integer helpers and error conversion traits for `#[op2]`.

use thinpack_engine::JsError;

pub(crate) const MAX_SAFE_I64: i64 = 9_007_199_254_740_991;
pub(crate) const MIN_SAFE_I64: i64 = -MAX_SAFE_I64;
pub(crate) const MAX_SAFE_U64: u64 = 9_007_199_254_740_991;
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

/// Converts a signed 64-bit integer into an exact `f64` within JavaScript's safe range.
#[inline]
pub(crate) const fn safe_i64_to_f64(value: i64) -> Option<f64> {
    if value < MIN_SAFE_I64 || value > MAX_SAFE_I64 {
        return None;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "value is within the exact JavaScript safe integer range"
    )]
    Some(value as f64)
}

/// Converts an unsigned 64-bit integer into an exact `f64` within JavaScript's safe range.
#[inline]
pub(crate) const fn safe_u64_to_f64(value: u64) -> Option<f64> {
    if value > MAX_SAFE_U64 {
        return None;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "value is within the exact JavaScript safe integer range"
    )]
    Some(value as f64)
}

/// Converts an integer into an exact `f64` when it is within JavaScript's safe range.
pub(crate) fn safe_i128_to_f64(value: i128) -> Option<f64> {
    i64::try_from(value).ok().and_then(safe_i64_to_f64)
}

/// Converts an unsigned integer into an exact `f64` when it is within JavaScript's safe range.
pub(crate) fn safe_u128_to_f64(value: u128) -> Option<f64> {
    u64::try_from(value).ok().and_then(safe_u64_to_f64)
}

/// Converts an op error into a [`JsError`] for a fallible `Result` return.
///
/// Implemented for [`JsError`], [`std::io::Error`] (generic `Error`), and
/// [`crate::JsErrorBox`] (which carries class, message, and additional properties).
pub trait IntoOpError {
    /// Converts this error into the engine-neutral exception shape.
    fn into_op_error(self) -> JsError;
}

impl IntoOpError for JsError {
    fn into_op_error(self) -> JsError {
        self
    }
}

impl IntoOpError for std::io::Error {
    fn into_op_error(self) -> JsError {
        JsError::generic(self.to_string())
    }
}

pub(crate) fn type_error(expected: &str) -> JsError {
    JsError::type_error(format!("expected {expected}"))
}

pub(crate) fn range_error(message: impl Into<String>) -> JsError {
    JsError::range_error(message)
}
