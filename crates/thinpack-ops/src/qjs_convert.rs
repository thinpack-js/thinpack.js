//! Direct `rquickjs` value conversions for `#[op2]`.

use std::ffi::{c_char, c_void};
use std::marker::PhantomData;
use std::ptr::NonNull;

use thinpack_engine::rquickjs::{Ctx, Value, qjs};
use thinpack_engine::{
    JsError, OpValue, array_buffer_raw, big_int_to_string, data_view_raw, js_value_to_op_value,
    op_value_to_js, throw_js_error, typed_array_raw_inner, value_into_raw, wtf8_to_string,
};

use crate::JsBuffer;
use crate::convert::{MAX_SAFE_F64, MIN_SAFE_F64, range_error, type_error};

pub(crate) const MAX_SAFE_I64: i64 = 9_007_199_254_740_991;
pub(crate) const MIN_SAFE_I64: i64 = -MAX_SAFE_I64;
pub(crate) const MAX_SAFE_U64: u64 = 9_007_199_254_740_991;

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

/// Returns the JS argument at `index`, reading missing arguments as `undefined`.
#[doc(hidden)]
#[inline]
#[must_use]
pub fn qjs_arg(args: &[qjs::JSValue], index: usize) -> qjs::JSValue {
    args.get(index).copied().unwrap_or(qjs::JS_UNDEFINED)
}

#[inline]
pub(crate) fn is_nullish(raw: qjs::JSValue) -> bool {
    // SAFETY: `JS_IsUndefined` and `JS_IsNull` only inspect the value tag.
    unsafe { qjs::JS_IsUndefined(raw) || qjs::JS_IsNull(raw) }
}

#[inline]
pub(crate) fn value_tag(raw: qjs::JSValue) -> i32 {
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only inspects the value tag.
    unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) }
}

#[inline]
pub(crate) fn number_to_js_raw(value: f64) -> qjs::JSValue {
    qjs::JS_NewFloat64(value)
}

pub(crate) fn read_number(raw: qjs::JSValue, expected: &str) -> Result<f64, JsError> {
    match value_tag(raw) {
        // SAFETY: tag verified as `JS_TAG_INT`.
        qjs::JS_TAG_INT => Ok(f64::from(unsafe { qjs::JS_VALUE_GET_INT(raw) })),
        // SAFETY: tag verified as `JS_TAG_FLOAT64`.
        qjs::JS_TAG_FLOAT64 => Ok(unsafe { qjs::JS_VALUE_GET_FLOAT64(raw) }),
        _ => Err(type_error(expected)),
    }
}

pub(crate) fn read_safe_i64(raw: qjs::JSValue) -> Result<i64, JsError> {
    match value_tag(raw) {
        // SAFETY: tag verified as `JS_TAG_INT`.
        qjs::JS_TAG_INT => Ok(i64::from(unsafe { qjs::JS_VALUE_GET_INT(raw) })),
        qjs::JS_TAG_FLOAT64 => {
            // SAFETY: tag verified as `JS_TAG_FLOAT64`.
            let number = unsafe { qjs::JS_VALUE_GET_FLOAT64(raw) };
            if !number.is_finite() || number.fract() != 0.0 {
                return Err(type_error("integer"));
            }
            if !(MIN_SAFE_F64..=MAX_SAFE_F64).contains(&number) {
                return Err(range_error("number out of safe integer range"));
            }
            #[expect(
                clippy::cast_possible_truncation,
                reason = "value is checked to be an exact integer within JS safe range"
            )]
            Ok(number as i64)
        }
        _ => Err(type_error("number")),
    }
}

/// Owned `QuickJS` UTF-8 C string freed automatically on drop.
struct RawCStr<'ctx> {
    ctx: *mut qjs::JSContext,
    ptr: *const c_char,
    len: usize,
    _ctx: PhantomData<&'ctx ()>,
}

impl<'ctx> RawCStr<'ctx> {
    fn from_qjs(ctx: &'ctx Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        // SAFETY: `JS_IsString` only inspects the value tag.
        if !unsafe { qjs::JS_IsString(raw) } {
            return Err(type_error("string"));
        }
        let ctx_ptr = ctx.as_raw().as_ptr();
        let mut len: usize = 0;
        // SAFETY: `ctx_ptr` is live and `raw` is a rooted string value in `ctx`.
        let ptr = unsafe { qjs::JS_ToCStringLen(ctx_ptr, &raw mut len, raw) };
        if ptr.is_null() {
            if ctx.has_exception() {
                let _ = ctx.catch();
            }
            return Err(JsError::generic("failed to read JavaScript string"));
        }
        Ok(Self {
            ctx: ctx_ptr,
            ptr,
            len,
            _ctx: PhantomData,
        })
    }

    const fn as_bytes(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to `self.len` live bytes owned until `Drop`.
        unsafe { std::slice::from_raw_parts(self.ptr.cast::<u8>(), self.len) }
    }
}

impl Drop for RawCStr<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was returned by `JS_ToCStringLen` for `self.ctx`.
        unsafe { qjs::JS_FreeCString(self.ctx, self.ptr) };
    }
}

/// Borrows a QuickJS string as `&str` without heap allocation on valid UTF-8,
/// falling back to WTF-8 conversion only for invalid UTF-8 sequences.
#[doc(hidden)]
pub struct JsStrGuard<'ctx> {
    storage: JsStrStorage<'ctx>,
}

enum JsStrStorage<'ctx> {
    Borrowed(RawCStr<'ctx>),
    Owned(String),
}

impl std::fmt::Debug for JsStrGuard<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("JsStrGuard").field(&self.as_str()).finish()
    }
}

impl<'ctx> JsStrGuard<'ctx> {
    /// Reads a required JS string argument.
    ///
    /// # Errors
    /// Returns `TypeError` when `raw` is not a string.
    pub fn from_qjs(ctx: &'ctx Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        let cstr = RawCStr::from_qjs(ctx, raw)?;
        let storage = if std::str::from_utf8(cstr.as_bytes()).is_ok() {
            JsStrStorage::Borrowed(cstr)
        } else {
            let owned = wtf8_to_string(cstr.as_bytes());
            JsStrStorage::Owned(owned)
        };
        Ok(Self { storage })
    }

    /// Reads an optional JS string argument (`undefined`/`null` -> `None`).
    ///
    /// # Errors
    /// Returns `TypeError` when `raw` is neither nullish nor a string.
    pub fn from_qjs_opt(ctx: &'ctx Ctx<'_>, raw: qjs::JSValue) -> Result<Option<Self>, JsError> {
        if is_nullish(raw) {
            return Ok(None);
        }
        Self::from_qjs(ctx, raw).map(Some)
    }

    /// Returns the borrowed UTF-8 view of the string.
    #[inline]
    #[must_use]
    pub const fn as_str(&self) -> &str {
        match &self.storage {
            JsStrStorage::Borrowed(cstr) => {
                // SAFETY: UTF-8 validity was verified in `from_qjs`.
                unsafe { std::str::from_utf8_unchecked(cstr.as_bytes()) }
            }
            JsStrStorage::Owned(text) => text.as_str(),
        }
    }
}

pub(crate) fn qjs_to_string(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<String, JsError> {
    let cstr = RawCStr::from_qjs(ctx, raw)?;
    Ok(wtf8_to_string(cstr.as_bytes()))
}

fn qjs_str_to_raw(ctx: &Ctx<'_>, text: &str) -> Result<qjs::JSValue, JsError> {
    let len = qjs::size_t::try_from(text.len())
        .map_err(|_| range_error("string length exceeds platform size_t"))?;
    // SAFETY: `ctx` is live and `text` points to `len` valid UTF-8 bytes.
    let raw = unsafe { qjs::JS_NewStringLen(ctx.as_raw().as_ptr(), text.as_ptr().cast(), len) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        if ctx.has_exception() {
            let _ = ctx.catch();
        }
        return Err(JsError::generic("failed to allocate JavaScript string"));
    }
    Ok(raw)
}

fn typed_array_enum_i32(value: qjs::JSTypedArrayEnum) -> i32 {
    i32::try_from(i64::from(value)).unwrap_or(-1)
}

fn is_uint8_array(raw: qjs::JSValue) -> bool {
    if value_tag(raw) != qjs::JS_TAG_OBJECT {
        return false;
    }
    // SAFETY: `JS_GetTypedArrayType` only inspects the class of an object value.
    let array_type = unsafe { qjs::JS_GetTypedArrayType(raw) };
    array_type == typed_array_enum_i32(qjs::JSTypedArrayEnum_JS_TYPED_ARRAY_UINT8)
}

pub(crate) fn any_buffer_raw(
    ctx: &Ctx<'_>,
    raw: qjs::JSValue,
) -> Option<Result<NonNull<[u8]>, JsError>> {
    if value_tag(raw) != qjs::JS_TAG_OBJECT {
        return None;
    }
    // SAFETY: `JS_IsArrayBuffer` only inspects the class of an object value.
    if unsafe { qjs::JS_IsArrayBuffer(raw) } {
        return Some(array_buffer_raw(ctx, raw).ok_or_else(|| type_error("live ArrayBuffer")));
    }
    // SAFETY: `JS_GetTypedArrayType` only inspects the class of an object value.
    if unsafe { qjs::JS_GetTypedArrayType(raw) } >= 0 {
        return Some(
            typed_array_raw_inner(ctx, raw, false)
                .ok_or_else(|| type_error("live non-shared ArrayBuffer view")),
        );
    }
    // SAFETY: `JS_IsDataView` only inspects the class of an object value.
    if unsafe { qjs::JS_IsDataView(raw) } {
        return Some(
            data_view_raw(ctx, raw, false)
                .ok_or_else(|| type_error("live non-shared ArrayBuffer view")),
        );
    }
    None
}

fn uint8_array_raw(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<NonNull<[u8]>, JsError> {
    if !is_uint8_array(raw) {
        return Err(type_error("Uint8Array"));
    }
    typed_array_raw_inner(ctx, raw, false).ok_or_else(|| type_error("live non-shared Uint8Array"))
}

fn mut_view_raw(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<NonNull<[u8]>, JsError> {
    if value_tag(raw) != qjs::JS_TAG_OBJECT {
        return Err(type_error("Uint8Array"));
    }
    // SAFETY: `JS_GetTypedArrayType` only inspects the class of an object value.
    if unsafe { qjs::JS_GetTypedArrayType(raw) } >= 0 {
        return typed_array_raw_inner(ctx, raw, true)
            .ok_or_else(|| type_error("live mutable non-shared ArrayBuffer view"));
    }
    // SAFETY: `JS_IsDataView` only inspects the class of an object value.
    if unsafe { qjs::JS_IsDataView(raw) } {
        return data_view_raw(ctx, raw, true)
            .ok_or_else(|| type_error("live mutable non-shared ArrayBuffer view"));
    }
    Err(type_error("Uint8Array"))
}

/// Zero-copy borrowed `Uint8Array` guard for synchronous `#[op2]` calls.
#[doc(hidden)]
#[derive(Debug)]
pub struct QjsSlice<'ctx> {
    raw: NonNull<[u8]>,
    _ctx: PhantomData<&'ctx ()>,
}

impl QjsSlice<'_> {
    #[inline]
    #[must_use]
    pub const fn raw(&self) -> NonNull<[u8]> {
        self.raw
    }

    #[inline]
    #[must_use]
    pub const fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.raw` points to the live backing store of a rooted Uint8Array
        // in the active context for the duration of this synchronous op call.
        unsafe { self.raw.as_ref() }
    }
}

/// Zero-copy borrowed mutable `ArrayBuffer` view guard for synchronous `#[op2]` calls.
#[doc(hidden)]
#[derive(Debug)]
pub struct QjsMutSlice<'ctx> {
    raw: NonNull<[u8]>,
    _ctx: PhantomData<&'ctx ()>,
}

impl QjsMutSlice<'_> {
    #[inline]
    #[must_use]
    pub const fn raw(&self) -> NonNull<[u8]> {
        self.raw
    }

    #[inline]
    #[must_use]
    pub const fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `self.raw` points to the live mutable backing store of a rooted
        // ArrayBuffer view; `#[op2]` validates non-overlap via `BufferRangeTracker`
        // and defers calling `as_mut_slice` until all other arguments are parsed.
        unsafe { self.raw.as_mut() }
    }
}

/// Borrows a required `Uint8Array` without copying.
///
/// # Errors
/// Returns `TypeError` if `raw` is not a live `Uint8Array`.
#[doc(hidden)]
pub fn qjs_uint8_array_slice<'ctx>(
    ctx: &'ctx Ctx<'_>,
    raw: qjs::JSValue,
) -> Result<QjsSlice<'ctx>, JsError> {
    uint8_array_raw(ctx, raw).map(|raw| QjsSlice {
        raw,
        _ctx: PhantomData,
    })
}

/// Borrows an optional `Uint8Array` without copying (`undefined`/`null` -> `None`).
///
/// # Errors
/// Returns `TypeError` if `raw` is neither nullish nor a live `Uint8Array`.
#[doc(hidden)]
pub fn qjs_opt_uint8_array_slice<'ctx>(
    ctx: &'ctx Ctx<'_>,
    raw: qjs::JSValue,
) -> Result<Option<QjsSlice<'ctx>>, JsError> {
    if is_nullish(raw) {
        return Ok(None);
    }
    qjs_uint8_array_slice(ctx, raw).map(Some)
}

/// Borrows a required mutable `ArrayBuffer` view without copying.
///
/// # Errors
/// Returns `TypeError` if `raw` is not a live, mutable `ArrayBuffer` view.
#[doc(hidden)]
pub fn qjs_mut_view_slice<'ctx>(
    ctx: &'ctx Ctx<'_>,
    raw: qjs::JSValue,
) -> Result<QjsMutSlice<'ctx>, JsError> {
    mut_view_raw(ctx, raw).map(|raw| QjsMutSlice {
        raw,
        _ctx: PhantomData,
    })
}

/// Stack-allocated byte-range tracker that rejects overlapping views involving `&mut [u8]`.
#[doc(hidden)]
#[derive(Debug)]
pub struct BufferRangeTracker<const N: usize> {
    ranges: [(usize, usize, bool); N],
    len: usize,
}

impl<const N: usize> Default for BufferRangeTracker<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> BufferRangeTracker<N> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ranges: [(0, 0, false); N],
            len: 0,
        }
    }

    /// Records a borrowed buffer range, rejecting overlaps when either view is mutable.
    ///
    /// # Errors
    /// Returns `TypeError("overlapping ArrayBuffer views")` on overlap.
    pub fn push(&mut self, slice: NonNull<[u8]>, is_mut: bool) -> Result<(), JsError> {
        let len = slice.len();
        if len == 0 {
            return Ok(());
        }
        let start = slice.as_ptr().cast::<u8>().addr();
        let end = start.saturating_add(len);
        for &(prev_start, prev_end, prev_mut) in &self.ranges[..self.len] {
            if (is_mut || prev_mut) && start < prev_end && prev_start < end {
                return Err(JsError::type_error("overlapping ArrayBuffer views"));
            }
        }
        self.ranges[self.len] = (start, end, is_mut);
        self.len += 1;
        Ok(())
    }
}

fn try_bigint_i64(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Option<i64>, JsError> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut val = 0_i64;
    // SAFETY: `ctx_ptr` is live and `raw` is verified as a BigInt by callers.
    if unsafe { qjs::JS_ToBigInt64(ctx_ptr, &raw mut val, raw) } < 0 {
        if ctx.has_exception() {
            let _ = ctx.catch();
        }
        return Err(JsError::generic("failed to convert bigint"));
    }
    if value_tag(raw) == qjs::JS_TAG_SHORT_BIG_INT {
        return Ok(Some(val));
    }
    // QuickJS `JS_ToBigInt64` truncates mod 2^64; compare round-trip for exactness.
    // SAFETY: `ctx_ptr` is live and `JS_NewBigInt64` returns an owned JSValue or exception.
    let check = unsafe { qjs::JS_NewBigInt64(ctx_ptr, val) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(check) } {
        if ctx.has_exception() {
            let _ = ctx.catch();
        }
        return Err(JsError::generic("failed to verify bigint range"));
    }
    // SAFETY: `raw` and `check` are live JSValues in `ctx`.
    let exact = unsafe { qjs::JS_IsStrictEqual(ctx_ptr, raw, check) };
    // SAFETY: `check` is owned by this function.
    unsafe { qjs::JS_FreeValue(ctx_ptr, check) };
    Ok(exact.then_some(val))
}

fn try_bigint_u64(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Option<u64>, JsError> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut val = 0_u64;
    // SAFETY: `ctx_ptr` is live and `raw` is verified as a BigInt by callers.
    if unsafe { qjs::JS_ToBigUint64(ctx_ptr, &raw mut val, raw) } < 0 {
        if ctx.has_exception() {
            let _ = ctx.catch();
        }
        return Err(JsError::generic("failed to convert bigint"));
    }
    if value_tag(raw) == qjs::JS_TAG_SHORT_BIG_INT {
        return Ok((val.cast_signed() >= 0).then_some(val));
    }
    // QuickJS `JS_ToBigUint64` truncates mod 2^64; compare round-trip for exactness.
    // SAFETY: `ctx_ptr` is live and `JS_NewBigUint64` returns an owned JSValue or exception.
    let check = unsafe { qjs::JS_NewBigUint64(ctx_ptr, val) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(check) } {
        if ctx.has_exception() {
            let _ = ctx.catch();
        }
        return Err(JsError::generic("failed to verify bigint range"));
    }
    // SAFETY: `raw` and `check` are live JSValues in `ctx`.
    let exact = unsafe { qjs::JS_IsStrictEqual(ctx_ptr, raw, check) };
    // SAFETY: `check` is owned by this function.
    unsafe { qjs::JS_FreeValue(ctx_ptr, check) };
    Ok(exact.then_some(val))
}

pub(crate) enum BigIntValue {
    I64(i64),
    U64(u64),
    I128(i128),
    U128(u128),
}

pub(crate) fn bigint_to_string_raw(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<String, JsError> {
    // SAFETY: `JS_DupValue` transfers one owned reference to `Value::from_raw`.
    let value =
        unsafe { Value::from_raw(ctx.clone(), qjs::JS_DupValue(ctx.as_raw().as_ptr(), raw)) };
    big_int_to_string(ctx, value).map_err(|error| {
        if matches!(error, thinpack_engine::rquickjs::Error::Exception) {
            let _ = ctx.catch();
        }
        JsError::generic("failed to format bigint")
    })
}

pub(crate) fn bigint_as_any(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<BigIntValue, JsError> {
    if let Some(value) = try_bigint_i64(ctx, raw)? {
        return Ok(BigIntValue::I64(value));
    }
    if let Some(value) = try_bigint_u64(ctx, raw)? {
        return Ok(BigIntValue::U64(value));
    }
    let text = bigint_to_string_raw(ctx, raw)?;
    if text.starts_with('-') {
        text.parse::<i128>()
            .map(BigIntValue::I128)
            .map_err(|_| range_error(format!("bigint `{text}` out of range for serde integer")))
    } else {
        text.parse::<u128>()
            .map(BigIntValue::U128)
            .map_err(|_| range_error(format!("bigint `{text}` out of range for serde integer")))
    }
}

fn bigint_i64(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<i64, JsError> {
    // SAFETY: `JS_IsBigInt` only inspects the value tag.
    if !unsafe { qjs::JS_IsBigInt(raw) } {
        return Err(type_error("bigint"));
    }
    try_bigint_i64(ctx, raw)?.ok_or_else(|| range_error("bigint out of range"))
}

fn bigint_u64(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<u64, JsError> {
    // SAFETY: `JS_IsBigInt` only inspects the value tag.
    if !unsafe { qjs::JS_IsBigInt(raw) } {
        return Err(type_error("bigint"));
    }
    try_bigint_u64(ctx, raw)?.ok_or_else(|| range_error("bigint out of range"))
}

/// Converts a `QuickJS` `BigInt` value into a 64-bit Rust integer.
#[doc(hidden)]
pub trait FromQjsBigInt: Sized {
    /// Converts `raw` assuming callers already checked for nullish if optional.
    ///
    /// # Errors
    /// Returns `TypeError` for non-bigints or `RangeError` when out of range.
    fn from_qjs_bigint(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError>;
}

/// Converts a 64-bit Rust integer into a `QuickJS` `BigInt` value.
#[doc(hidden)]
pub trait IntoQjsBigInt {
    /// Converts `self` into an owned raw `JSValue`.
    ///
    /// # Errors
    /// Returns a [`JsError`] if allocation fails.
    fn into_qjs_bigint(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError>;
}

impl FromQjsBigInt for i64 {
    fn from_qjs_bigint(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        bigint_i64(ctx, raw)
    }
}

impl FromQjsBigInt for u64 {
    fn from_qjs_bigint(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        bigint_u64(ctx, raw)
    }
}

impl FromQjsBigInt for isize {
    fn from_qjs_bigint(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        Self::try_from(bigint_i64(ctx, raw)?).map_err(|_| range_error("bigint out of range"))
    }
}

impl FromQjsBigInt for usize {
    fn from_qjs_bigint(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        Self::try_from(bigint_u64(ctx, raw)?).map_err(|_| range_error("bigint out of range"))
    }
}

fn new_bigint_i64_raw(ctx: &Ctx<'_>, value: i64) -> Result<qjs::JSValue, JsError> {
    // SAFETY: `ctx` is live and `JS_NewBigInt64` returns an owned JSValue or exception.
    let raw = unsafe { qjs::JS_NewBigInt64(ctx.as_raw().as_ptr(), value) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        if ctx.has_exception() {
            let _ = ctx.catch();
        }
        return Err(JsError::generic("failed to allocate bigint"));
    }
    Ok(raw)
}

fn new_bigint_u64_raw(ctx: &Ctx<'_>, value: u64) -> Result<qjs::JSValue, JsError> {
    // SAFETY: `ctx` is live and `JS_NewBigUint64` returns an owned JSValue or exception.
    let raw = unsafe { qjs::JS_NewBigUint64(ctx.as_raw().as_ptr(), value) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        if ctx.has_exception() {
            let _ = ctx.catch();
        }
        return Err(JsError::generic("failed to allocate bigint"));
    }
    Ok(raw)
}

impl IntoQjsBigInt for i64 {
    fn into_qjs_bigint(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        new_bigint_i64_raw(ctx, self)
    }
}

impl IntoQjsBigInt for u64 {
    fn into_qjs_bigint(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        new_bigint_u64_raw(ctx, self)
    }
}

impl IntoQjsBigInt for isize {
    fn into_qjs_bigint(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        let value = i64::try_from(self).map_err(|_| range_error("bigint out of range"))?;
        new_bigint_i64_raw(ctx, value)
    }
}

impl IntoQjsBigInt for usize {
    fn into_qjs_bigint(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        let value = u64::try_from(self).map_err(|_| range_error("bigint out of range"))?;
        new_bigint_u64_raw(ctx, value)
    }
}

/// Reads a required `#[bigint]` argument.
///
/// # Errors
/// Returns `TypeError` or `RangeError`.
#[doc(hidden)]
pub fn from_qjs_bigint<T: FromQjsBigInt>(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<T, JsError> {
    T::from_qjs_bigint(ctx, raw)
}

/// Reads an optional `#[bigint]` argument (`undefined`/`null` -> `None`).
///
/// # Errors
/// Returns `TypeError` or `RangeError`.
#[doc(hidden)]
pub fn from_qjs_opt_bigint<T: FromQjsBigInt>(
    ctx: &Ctx<'_>,
    raw: qjs::JSValue,
) -> Result<Option<T>, JsError> {
    if is_nullish(raw) {
        return Ok(None);
    }
    T::from_qjs_bigint(ctx, raw).map(Some)
}

/// Converts a `#[bigint]` return value into a raw `JSValue`.
///
/// # Errors
/// Returns a [`JsError`] if allocation fails.
#[doc(hidden)]
pub fn into_qjs_bigint<T: IntoQjsBigInt>(ctx: &Ctx<'_>, value: T) -> Result<qjs::JSValue, JsError> {
    value.into_qjs_bigint(ctx)
}

/// Converts an optional `#[bigint]` return value into a raw `JSValue` (`None` -> `null`).
///
/// # Errors
/// Returns a [`JsError`] if allocation fails.
#[doc(hidden)]
pub fn into_qjs_opt_bigint<T: IntoQjsBigInt>(
    ctx: &Ctx<'_>,
    value: Option<T>,
) -> Result<qjs::JSValue, JsError> {
    value.map_or(Ok(qjs::JS_NULL), |value| value.into_qjs_bigint(ctx))
}

/// Converts a `#[bigint]` return value into a [`Value`] for deferred async settlement.
///
/// # Errors
/// Returns an `rquickjs::Error` if allocation fails.
#[doc(hidden)]
pub fn into_qjs_bigint_value<'js, T: IntoQjsBigInt>(
    ctx: &Ctx<'js>,
    value: T,
) -> thinpack_engine::rquickjs::Result<Value<'js>> {
    let raw = value
        .into_qjs_bigint(ctx)
        .map_err(|error| throw_js_error(ctx, &error))?;
    // SAFETY: `raw` is an owned non-exception JSValue created in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), raw) })
}

/// Converts an optional `#[bigint]` return value into a [`Value`] for deferred async settlement.
///
/// # Errors
/// Returns an `rquickjs::Error` if allocation fails.
#[doc(hidden)]
pub fn into_qjs_opt_bigint_value<'js, T: IntoQjsBigInt>(
    ctx: &Ctx<'js>,
    value: Option<T>,
) -> thinpack_engine::rquickjs::Result<Value<'js>> {
    let raw = into_qjs_opt_bigint(ctx, value).map_err(|error| throw_js_error(ctx, &error))?;
    // SAFETY: `raw` is an owned non-exception JSValue created in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), raw) })
}

/// Converts a raw borrowed `QuickJS` value into an owned Rust argument type.
#[doc(hidden)]
pub trait FromQjs: Sized {
    /// Converts `raw`.
    ///
    /// # Errors
    /// Returns `TypeError` or `RangeError`.
    fn from_qjs(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError>;
}

/// Converts a Rust return value directly into an owned raw `QuickJS` value.
#[doc(hidden)]
pub trait IntoQjs {
    /// Converts `self` into an owned raw `JSValue`.
    ///
    /// # Errors
    /// Returns a [`JsError`] when the value cannot be represented.
    fn into_qjs(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError>;
}

impl FromQjs for bool {
    fn from_qjs(_ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        if value_tag(raw) != qjs::JS_TAG_BOOL {
            return Err(type_error("bool"));
        }
        // SAFETY: tag verified as `JS_TAG_BOOL`.
        Ok(unsafe { qjs::JS_VALUE_GET_BOOL(raw) })
    }
}

impl FromQjs for f64 {
    fn from_qjs(_ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        read_number(raw, "f64")
    }
}

impl FromQjs for f32 {
    fn from_qjs(_ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        #[expect(clippy::cast_possible_truncation, reason = "narrow f32 arg")]
        Ok(read_number(raw, "f32")? as Self)
    }
}

macro_rules! impl_from_qjs_ints {
    ($($ty:ty => $name:literal),* $(,)?) => {$(
        impl FromQjs for $ty {
            fn from_qjs(_ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
                let integer = read_safe_i64(raw)?;
                Self::try_from(integer)
                    .map_err(|_| range_error(concat!("number out of range for ", $name)))
            }
        }
    )*};
}
impl_from_qjs_ints! {
    i8 => "i8", i16 => "i16", i32 => "i32", i64 => "i64", isize => "isize",
    u8 => "u8", u16 => "u16", u32 => "u32", u64 => "u64", usize => "usize",
}

impl FromQjs for String {
    fn from_qjs(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        qjs_to_string(ctx, raw)
    }
}

impl FromQjs for Vec<u8> {
    fn from_qjs(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        let slice = uint8_array_raw(ctx, raw)?;
        // SAFETY: `slice` points to the live backing store of a rooted Uint8Array
        // and is copied immediately before any JavaScript runs.
        Ok(unsafe { slice.as_ref() }.to_vec())
    }
}

impl FromQjs for Box<[u8]> {
    fn from_qjs(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        let slice = uint8_array_raw(ctx, raw)?;
        // SAFETY: `slice` points to the live backing store of a rooted Uint8Array
        // and is copied immediately before any JavaScript runs.
        Ok(Self::from(unsafe { slice.as_ref() }))
    }
}

impl FromQjs for JsBuffer {
    fn from_qjs(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        Vec::<u8>::from_qjs(ctx, raw).map(Self::from)
    }
}

impl FromQjs for OpValue {
    fn from_qjs(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        // SAFETY: `JS_DupValue` transfers one owned reference to `Value::from_raw`.
        let value =
            unsafe { Value::from_raw(ctx.clone(), qjs::JS_DupValue(ctx.as_raw().as_ptr(), raw)) };
        js_value_to_op_value(value)
    }
}

impl<T: FromQjs> FromQjs for Option<T> {
    fn from_qjs(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        if is_nullish(raw) {
            return Ok(None);
        }
        T::from_qjs(ctx, raw).map(Some)
    }
}

impl IntoQjs for bool {
    fn into_qjs(self, _ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        Ok(if self { qjs::JS_TRUE } else { qjs::JS_FALSE })
    }
}

impl IntoQjs for () {
    fn into_qjs(self, _ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        Ok(qjs::JS_UNDEFINED)
    }
}

macro_rules! impl_into_qjs_small_ints {
    ($($ty:ty),* $(,)?) => {$(
        impl IntoQjs for $ty {
            fn into_qjs(self, _ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
                Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, i32::from(self)))
            }
        }
    )*};
}
impl_into_qjs_small_ints!(i8, i16, i32, u8, u16);

impl IntoQjs for u32 {
    fn into_qjs(self, _ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        Ok(i32::try_from(self).map_or_else(
            |_| number_to_js_raw(f64::from(self)),
            |value| qjs::JS_MKVAL(qjs::JS_TAG_INT, value),
        ))
    }
}

impl IntoQjs for f32 {
    fn into_qjs(self, _ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        Ok(number_to_js_raw(f64::from(self)))
    }
}

impl IntoQjs for f64 {
    fn into_qjs(self, _ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        Ok(number_to_js_raw(self))
    }
}

macro_rules! impl_into_qjs_checked_ints {
    ($($ty:ty => $name:literal, $convert:expr);* $(;)?) => {$(
        impl IntoQjs for $ty {
            fn into_qjs(self, _ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
                let number = ($convert)(self).ok_or_else(|| {
                    range_error(concat!(
                        $name,
                        " value is outside the JavaScript safe integer range"
                    ))
                })?;
                Ok(number_to_js_raw(number))
            }
        }
    )*};
}
impl_into_qjs_checked_ints! {
    i64 => "i64", safe_i64_to_f64;
    u64 => "u64", safe_u64_to_f64;
    isize => "isize", |v| i64::try_from(v).ok().and_then(safe_i64_to_f64);
    usize => "usize", |v| u64::try_from(v).ok().and_then(safe_u64_to_f64);
}

impl IntoQjs for String {
    fn into_qjs(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        qjs_str_to_raw(ctx, &self)
    }
}

impl IntoQjs for &str {
    fn into_qjs(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        qjs_str_to_raw(ctx, self)
    }
}

/// Threshold below which copying into a QuickJS-owned buffer is cheaper than
/// registering an external Rust backing store and GC finalizer callback.
const INLINE_COPY_BYTES_LIMIT: usize = 256;

extern "C" fn realloc_boxed_slice(
    _rt: *mut qjs::JSRuntime,
    opaque: *mut c_void,
    ptr: *mut c_void,
    size: qjs::size_t,
) -> *mut c_void {
    if size != 0 {
        return std::ptr::null_mut();
    }
    let len = opaque.addr();
    // SAFETY: `ptr` and `len` were leaked from `Box<[u8]>` in `bytes_to_uint8_array_raw`,
    // and QuickJS invokes `realloc_func(..., 0)` exactly once on finalization or detach.
    unsafe {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
            ptr.cast::<u8>(),
            len,
        )));
    }
    std::ptr::null_mut()
}

extern "C" fn realloc_vec_u8(
    _rt: *mut qjs::JSRuntime,
    opaque: *mut c_void,
    ptr: *mut c_void,
    size: qjs::size_t,
) -> *mut c_void {
    if size != 0 {
        return std::ptr::null_mut();
    }
    let cap_cell = opaque.cast::<usize>();
    // SAFETY: `cap_cell` and `ptr` were leaked from `Box<usize>` and `Vec<u8>` in
    // `bytes_to_uint8_array_raw`, and QuickJS invokes `realloc_func(..., 0)` exactly once.
    // `u8` has no drop glue, so reconstructing with `len = 0` frees the exact allocation.
    unsafe {
        let cap = *Box::from_raw(cap_cell);
        drop(Vec::from_raw_parts(ptr.cast::<u8>(), 0, cap));
    }
    std::ptr::null_mut()
}

fn catch_alloc_error(ctx: &Ctx<'_>, message: &'static str) -> JsError {
    if ctx.has_exception() {
        let _ = ctx.catch();
    }
    JsError::generic(message)
}

fn bytes_to_uint8_array_raw(ctx: &Ctx<'_>, bytes: Vec<u8>) -> Result<qjs::JSValue, JsError> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let raw_len = qjs::size_t::try_from(bytes.len())
        .map_err(|_| range_error("byte buffer length exceeds platform size_t"))?;

    if bytes.len() <= INLINE_COPY_BYTES_LIMIT {
        let ptr = if raw_len == 0 {
            std::ptr::null()
        } else {
            bytes.as_ptr()
        };
        // SAFETY: `ctx_ptr` is live, and `ptr` is either null for `raw_len == 0`
        // or points to `raw_len` initialized bytes for the duration of the copy.
        let ta_raw = unsafe { qjs::JS_NewUint8ArrayCopy(ctx_ptr, ptr, raw_len) };
        // SAFETY: `JS_IsException` only inspects the value tag.
        if unsafe { qjs::JS_IsException(ta_raw) } {
            return Err(catch_alloc_error(ctx, "failed to allocate Uint8Array"));
        }
        return Ok(ta_raw);
    }

    // Wrap as an ArrayBuffer first so `JS_NewArrayBuffer` failure unambiguously
    // means QuickJS never took ownership (avoiding any double-free risk).
    let mut ab_raw = if bytes.len() == bytes.capacity() {
        let boxed = bytes.into_boxed_slice();
        let len = boxed.len();
        let ptr = Box::into_raw(boxed).cast::<u8>();
        let opaque = std::ptr::without_provenance_mut(len);
        // SAFETY: `ctx_ptr` is live; `ptr` and `len` come from a leaked `Box<[u8]>`.
        // QuickJS does not invoke `realloc_boxed_slice` if `JS_NewArrayBuffer` fails.
        let ab = unsafe {
            qjs::JS_NewArrayBuffer(
                ctx_ptr,
                ptr,
                raw_len,
                0,
                Some(realloc_boxed_slice),
                opaque,
                false,
            )
        };
        // SAFETY: `JS_IsException` only inspects the value tag.
        if unsafe { qjs::JS_IsException(ab) } {
            // SAFETY: `JS_NewArrayBuffer` failed before attaching `realloc_boxed_slice`.
            unsafe {
                drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)));
            }
            return Err(catch_alloc_error(ctx, "failed to allocate Uint8Array"));
        }
        ab
    } else {
        let mut bytes = std::mem::ManuallyDrop::new(bytes);
        let cap = bytes.capacity();
        let ptr = bytes.as_mut_ptr();
        let cap_cell = Box::into_raw(Box::new(cap));
        // SAFETY: `ctx_ptr` is live; `ptr`/`cap` and `cap_cell` transfer to QuickJS on success.
        // QuickJS does not invoke `realloc_vec_u8` if `JS_NewArrayBuffer` fails.
        let ab = unsafe {
            qjs::JS_NewArrayBuffer(
                ctx_ptr,
                ptr,
                raw_len,
                0,
                Some(realloc_vec_u8),
                cap_cell.cast::<c_void>(),
                false,
            )
        };
        // SAFETY: `JS_IsException` only inspects the value tag.
        if unsafe { qjs::JS_IsException(ab) } {
            // SAFETY: `JS_NewArrayBuffer` failed before attaching `realloc_vec_u8`.
            unsafe {
                drop(Box::from_raw(cap_cell));
                drop(Vec::from_raw_parts(ptr, 0, cap));
            }
            return Err(catch_alloc_error(ctx, "failed to allocate Uint8Array"));
        }
        ab
    };

    // SAFETY: `ctx_ptr` is live and `ab_raw` is an owned ArrayBuffer; `JS_NewTypedArray`
    // duplicates `ab_raw` internally rather than consuming it.
    let ta_raw = unsafe {
        qjs::JS_NewTypedArray(
            ctx_ptr,
            1,
            &raw mut ab_raw,
            qjs::JSTypedArrayEnum_JS_TYPED_ARRAY_UINT8,
        )
    };
    // SAFETY: `ab_raw` is still owned by this function in both success and error cases.
    unsafe { qjs::JS_FreeValue(ctx_ptr, ab_raw) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(ta_raw) } {
        return Err(catch_alloc_error(ctx, "failed to allocate Uint8Array"));
    }
    Ok(ta_raw)
}

impl IntoQjs for Vec<u8> {
    fn into_qjs(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        bytes_to_uint8_array_raw(ctx, self)
    }
}

impl IntoQjs for Box<[u8]> {
    fn into_qjs(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        self.into_vec().into_qjs(ctx)
    }
}

impl IntoQjs for JsBuffer {
    fn into_qjs(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        self.into_vec().into_qjs(ctx)
    }
}

impl IntoQjs for OpValue {
    fn into_qjs(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        let value = op_value_to_js(ctx, self).map_err(|error| {
            if matches!(error, thinpack_engine::rquickjs::Error::Exception) {
                let _ = ctx.catch();
            }
            JsError::generic("failed to convert OpValue to JS")
        })?;
        Ok(value_into_raw(ctx, value))
    }
}

impl<T: IntoQjs> IntoQjs for Option<T> {
    fn into_qjs(self, ctx: &Ctx<'_>) -> Result<qjs::JSValue, JsError> {
        self.map_or(Ok(qjs::JS_NULL), |value| value.into_qjs(ctx))
    }
}

/// Converts a Rust return value into a [`Value`] for deferred async settlement.
///
/// # Errors
/// Returns an `rquickjs::Error` when conversion fails.
#[doc(hidden)]
pub fn into_qjs_value<'js, T: IntoQjs>(
    value: T,
    ctx: &Ctx<'js>,
) -> thinpack_engine::rquickjs::Result<Value<'js>> {
    let raw = value
        .into_qjs(ctx)
        .map_err(|error| throw_js_error(ctx, &error))?;
    // SAFETY: `raw` is an owned non-exception JSValue created in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), raw) })
}
