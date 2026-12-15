use std::mem;

use rquickjs::{
    ArrayBuffer, BigInt, Coerced, Ctx, Exception, FromJs, TypedArray, U8Clamped, Value,
};

/// Exact integer extraction for `#[bigint]` arguments.
///
/// rquickjs 0.15 exposes `BigInt::to_i64` as a coercive modular conversion and has no
/// `to_u64`, so the prototype converts the validated `BigInt` primitive to its decimal
/// string representation and parses that into the requested Rust type. This rejects both
/// wrong JavaScript types and out-of-range values.
pub(crate) trait OpBigInt: Sized {
    const TYPE_NAME: &'static str;

    fn parse_decimal(decimal: &str) -> Option<Self>;
}

impl OpBigInt for i64 {
    const TYPE_NAME: &'static str = "i64";

    fn parse_decimal(decimal: &str) -> Option<Self> {
        decimal.parse().ok()
    }
}

impl OpBigInt for u64 {
    const TYPE_NAME: &'static str = "u64";

    fn parse_decimal(decimal: &str) -> Option<Self> {
        decimal.parse().ok()
    }
}

impl OpBigInt for isize {
    const TYPE_NAME: &'static str = "isize";

    fn parse_decimal(decimal: &str) -> Option<Self> {
        decimal.parse().ok()
    }
}

impl OpBigInt for usize {
    const TYPE_NAME: &'static str = "usize";

    fn parse_decimal(decimal: &str) -> Option<Self> {
        decimal.parse().ok()
    }
}

pub(crate) fn bigint_from_value<'js, T: OpBigInt>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> rquickjs::Result<T> {
    let bigint =
        BigInt::from_value(value).map_err(|_| Exception::throw_type(ctx, "expected bigint"))?;
    let decimal = Coerced::<String>::from_js(ctx, bigint.into_value())?;
    T::parse_decimal(&decimal.0).ok_or_else(|| {
        Exception::throw_range(ctx, &format!("bigint out of range for {}", T::TYPE_NAME))
    })
}

/// Extract an optional `#[bigint]` argument, mapping JS `null`/`undefined` to `None`.
pub(crate) fn bigint_option_from_value<'js, T: OpBigInt>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> rquickjs::Result<Option<T>> {
    if value.is_null() || value.is_undefined() {
        Ok(None)
    } else {
        bigint_from_value(ctx, value).map(Some)
    }
}

/// Borrowed byte view over any JavaScript `ArrayBuffer`, `TypedArray` or `DataView`.
///
/// The view keeps the JavaScript owner alive and preserves typed-array/DataView offsets
/// and lengths. The byte slice must not outlive the view or survive re-entry into JS.
pub(crate) enum JsByteView<'js> {
    ArrayBuffer(ArrayBuffer<'js>),
    I8(TypedArray<'js, i8>),
    U8(TypedArray<'js, u8>),
    I16(TypedArray<'js, i16>),
    U16(TypedArray<'js, u16>),
    I32(TypedArray<'js, i32>),
    U32(TypedArray<'js, u32>),
    I64(TypedArray<'js, i64>),
    U64(TypedArray<'js, u64>),
    F32(TypedArray<'js, f32>),
    F64(TypedArray<'js, f64>),
    U8Clamped(TypedArray<'js, U8Clamped>),
    DataView {
        buffer: ArrayBuffer<'js>,
        offset: usize,
        length: usize,
    },
}

macro_rules! try_typed_views {
    ($object:expr, $($ty:ty => $variant:ident),+ $(,)?) => {
        $(
            if let Some(array) = $object.as_typed_array::<$ty>() {
                return Ok(JsByteView::$variant(array.clone()));
            }
        )+
    };
}

macro_rules! with_buffer_holder {
    ($view:expr, |$holder:ident| $body:expr) => {
        match $view {
            Self::ArrayBuffer($holder) => $body,
            Self::I8($holder) => $body,
            Self::U8($holder) => $body,
            Self::I16($holder) => $body,
            Self::U16($holder) => $body,
            Self::I32($holder) => $body,
            Self::U32($holder) => $body,
            Self::I64($holder) => $body,
            Self::U64($holder) => $body,
            Self::F32($holder) => $body,
            Self::F64($holder) => $body,
            Self::U8Clamped($holder) => $body,
            Self::DataView { .. } => unreachable!("DataView is handled before this match"),
        }
    };
}

fn array_buffer_from_value<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> rquickjs::Result<ArrayBuffer<'js>> {
    // SAFETY: this binding only inspects the value's QuickJS class tag.
    if !unsafe { rquickjs::qjs::JS_IsArrayBuffer(value.as_raw()) } {
        return Err(Exception::throw_type(ctx, "expected ArrayBuffer"));
    }
    ArrayBuffer::from_value(value).ok_or_else(|| Exception::throw_type(ctx, "detached buffer"))
}

pub(crate) fn byte_view_from_array_buffer<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> rquickjs::Result<JsByteView<'js>> {
    array_buffer_from_value(ctx, value).map(JsByteView::ArrayBuffer)
}

pub(crate) fn byte_view_from_any<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> rquickjs::Result<JsByteView<'js>> {
    let raw = value.as_raw();
    // SAFETY: these bindings only inspect the value's QuickJS class tag.
    if unsafe { rquickjs::qjs::JS_IsArrayBuffer(raw) } {
        return array_buffer_from_value(ctx, value).map(JsByteView::ArrayBuffer);
    }
    if unsafe { rquickjs::qjs::JS_IsDataView(raw) } {
        let object = value
            .as_object()
            .ok_or_else(|| Exception::throw_type(ctx, "expected buffer view"))?;
        let buffer: Value = object.get("buffer")?;
        let buffer = array_buffer_from_value(ctx, buffer)?;
        let offset: usize = object.get("byteOffset")?;
        let length: usize = object.get("byteLength")?;
        let total = unsafe { buffer.as_bytes() }
            .ok_or_else(|| Exception::throw_type(ctx, "detached buffer"))?
            .len();
        let end = offset
            .checked_add(length)
            .ok_or_else(|| Exception::throw_type(ctx, "buffer view out of bounds"))?;
        if end > total {
            return Err(Exception::throw_type(ctx, "buffer view out of bounds"));
        }
        return Ok(JsByteView::DataView {
            buffer,
            offset,
            length,
        });
    }
    if let Some(object) = value.as_object() {
        try_typed_views!(
            object,
            i8 => I8,
            u8 => U8,
            i16 => I16,
            u16 => U16,
            i32 => I32,
            u32 => U32,
            i64 => I64,
            u64 => U64,
            f32 => F32,
            f64 => F64,
            U8Clamped => U8Clamped,
        );
    }
    Err(Exception::throw_type(
        ctx,
        "expected ArrayBuffer, TypedArray, or DataView",
    ))
}

impl<'js> JsByteView<'js> {
    pub(crate) fn as_bytes(&self) -> Option<&[u8]> {
        if let Self::DataView {
            buffer,
            offset,
            length,
        } = self
        {
            let bytes = unsafe { buffer.as_bytes() }?;
            let end = offset.checked_add(*length)?;
            return bytes.get(*offset..end);
        }
        with_buffer_holder!(self, |holder| unsafe { holder.as_bytes() })
    }

    pub(crate) fn as_mut_bytes(&mut self) -> Option<&mut [u8]> {
        if let Self::DataView {
            buffer,
            offset,
            length,
        } = self
        {
            let end = offset.checked_add(*length)?;
            let mut raw = buffer.as_raw()?;
            let bytes = unsafe { raw.as_mut() };
            return bytes.get_mut(*offset..end);
        }
        with_buffer_holder!(self, |holder| {
            let mut raw = holder.as_raw()?;
            Some(unsafe { raw.as_mut() })
        })
    }
}

/// Borrow the elements of a typed array without panicking on detached views.
pub(crate) fn typed_array_slice<'a, T>(array: &'a TypedArray<'_, T>) -> Option<&'a [T]> {
    let raw = array.as_raw()?;
    let bytes = unsafe { raw.as_ref() };
    let size = mem::size_of::<T>();
    let count = bytes.len() / size;
    let ptr = bytes.as_ptr().cast::<T>();
    if ptr.align_offset(mem::align_of::<T>()) != 0 {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(ptr, count) })
}

/// Mutably borrow the elements of a typed array without panicking on detached views.
pub(crate) fn typed_array_slice_mut<'a, T>(
    array: &'a mut TypedArray<'_, T>,
) -> Option<&'a mut [T]> {
    let mut raw = array.as_raw()?;
    let bytes = unsafe { raw.as_mut() };
    let size = mem::size_of::<T>();
    let count = bytes.len() / size;
    let ptr = bytes.as_mut_ptr().cast::<T>();
    if ptr.align_offset(mem::align_of::<T>()) != 0 {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts_mut(ptr, count) })
}
