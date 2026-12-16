#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "libffi argument marshalling matches the declared C scalar widths"
)]

use std::ffi::{CString, c_char, c_void};
use std::marker::PhantomData;
use std::ptr;

use libffi::middle::{Arg, CodePtr};
use smallvec::SmallVec;
use thinpack_engine::OpValue;
use thinpack_ops::JsErrorBox;

use super::FfiFunction;
use super::types::{
    CArg, FfiType, c_string_to_op_value, match_numeric_ffi_type, read_ffi_value, value_to_bool,
};

/// Stack-backed argument storage for a synchronous FFI call.
///
/// Buffer pointer arguments borrow directly from the caller's `&'a [OpValue]`
/// slice without cloning; only NUL-terminated C strings require temporary
/// ownership in `_strings`.
pub(super) struct PreparedCall<'a> {
    args: SmallVec<[CArg; 8]>,
    _strings: SmallVec<[CString; 4]>,
    _borrowed: PhantomData<&'a [OpValue]>,
}

impl<'a> PreparedCall<'a> {
    pub(super) fn new(parameters: &[FfiType], values: &'a [OpValue]) -> Result<Self, JsErrorBox> {
        let mut args = SmallVec::with_capacity(parameters.len());
        let mut strings = SmallVec::new();
        for (index, &kind) in parameters.iter().enumerate() {
            let value = values.get(index).unwrap_or(&OpValue::Void);
            args.push(convert_argument(kind, value, &mut strings)?);
        }
        Ok(Self {
            args,
            _strings: strings,
            _borrowed: PhantomData,
        })
    }

    pub(super) fn ffi_args(&self) -> SmallVec<[Arg<'_>; 8]> {
        self.args.iter().map(CArg::as_arg).collect()
    }
}

pub(super) fn invoke_function(function: &FfiFunction, arguments: &[Arg<'_>]) -> OpValue {
    let code = CodePtr(function.address as *mut c_void);
    macro_rules! call_cif {
        ($ty:ty) => {{
            // SAFETY: the CIF was built from the declared FFI types and `arguments`
            // matches those parameter types; the symbol address comes from the loaded
            // library kept alive by `FfiFunction`.
            unsafe { function.cif.call::<$ty>(code, arguments) }
        }};
    }
    read_ffi_value!(
        function.result,
        {
            let () = call_cif!(());
            OpValue::Void
        },
        {
            let pointer = call_cif!(*const c_char);
            // SAFETY: a non-null `char*` return belongs to the called library
            // and is copied immediately into a Rust string.
            unsafe { c_string_to_op_value(pointer) }
        },
        call_cif
    )
}

fn integer_to_i64(value: &OpValue) -> Result<i64, JsErrorBox> {
    match value {
        OpValue::Number(number) if number.is_finite() => Ok(*number as i64),
        OpValue::BigInt(text) => text
            .parse::<i64>()
            .map_err(|_| JsErrorBox::range_error(format!("integer out of range: {text}"))),
        OpValue::Bool(value) => Ok(i64::from(*value)),
        _ => Err(JsErrorBox::type_error("expected an integer argument")),
    }
}

fn integer_to_u64(value: &OpValue) -> Result<u64, JsErrorBox> {
    match value {
        OpValue::Number(number) if number.is_finite() && *number >= 0.0 => Ok(*number as u64),
        OpValue::BigInt(text) => text
            .parse::<u64>()
            .map_err(|_| JsErrorBox::range_error(format!("integer out of range: {text}"))),
        OpValue::Bool(value) => Ok(u64::from(*value)),
        _ => Err(JsErrorBox::type_error(
            "expected an unsigned integer argument",
        )),
    }
}

fn number_to_f64(value: &OpValue) -> Result<f64, JsErrorBox> {
    match value {
        OpValue::Number(number) => Ok(*number),
        OpValue::BigInt(text) => text
            .parse::<f64>()
            .map_err(|_| JsErrorBox::range_error(format!("number out of range: {text}"))),
        OpValue::Bool(value) => Ok(f64::from(u8::from(*value))),
        _ => Err(JsErrorBox::type_error("expected a numeric argument")),
    }
}

fn pointer_argument(
    value: &OpValue,
    strings: &mut SmallVec<[CString; 4]>,
) -> Result<*const c_void, JsErrorBox> {
    match value {
        OpValue::Null | OpValue::Void => Ok(ptr::null()),
        OpValue::BigInt(text) => text
            .parse::<u64>()
            .map(|address| address as usize as *const c_void)
            .map_err(|_| JsErrorBox::type_error("expected a pointer or integer")),
        OpValue::Number(number) if number.is_finite() && *number >= 0.0 => {
            Ok((*number as u64) as usize as *const c_void)
        }
        OpValue::Bytes(bytes) | OpValue::ArrayBuffer(bytes) => Ok(bytes.as_ptr().cast::<c_void>()),
        OpValue::Text(text) => {
            let string = CString::new(text.as_str())
                .map_err(|_| JsErrorBox::type_error("string contains a null byte"))?;
            let pointer = string.as_ptr().cast::<c_void>();
            strings.push(string);
            Ok(pointer)
        }
        _ => Err(JsErrorBox::type_error("expected a pointer argument")),
    }
}

fn convert_argument(
    kind: FfiType,
    value: &OpValue,
    strings: &mut SmallVec<[CString; 4]>,
) -> Result<CArg, JsErrorBox> {
    if kind.is_pointer() {
        return Ok(CArg::Ptr(pointer_argument(value, strings)?));
    }
    if kind == FfiType::Void {
        return Err(JsErrorBox::type_error("void is not a valid argument type"));
    }
    if kind == FfiType::Bool {
        return Ok(CArg::U8(u8::from(value_to_bool(value))));
    }
    macro_rules! signed_narrow {
        ($ty:ty, $variant:ident) => {
            CArg::$variant(integer_to_i64(value)? as $ty)
        };
    }
    macro_rules! unsigned_narrow {
        ($ty:ty, $variant:ident) => {
            CArg::$variant(integer_to_u64(value)? as $ty)
        };
    }
    Ok(match_numeric_ffi_type!(
        kind,
        signed_narrow => signed_narrow,
        unsigned_narrow => unsigned_narrow,
        int64 => CArg::I64(integer_to_i64(value)?),
        uint64 => CArg::U64(integer_to_u64(value)?),
        isize => CArg::ISize(
            isize::try_from(integer_to_i64(value)?)
                .map_err(|_| JsErrorBox::range_error("value does not fit isize"))?,
        ),
        usize => CArg::USize(
            usize::try_from(integer_to_u64(value)?)
                .map_err(|_| JsErrorBox::range_error("value does not fit usize"))?,
        ),
        float32 => CArg::F32(number_to_f64(value)? as f32),
        float64 => CArg::F64(number_to_f64(value)?),
        other => unreachable!("void, bool, and pointer-like types return above"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_pointer_borrows_directly_without_cloning() {
        let bytes = vec![10_u8, 20, 30, 40];
        let expected = bytes.as_ptr().cast::<c_void>();
        let values = [OpValue::Bytes(bytes)];
        let prepared = PreparedCall::new(&[FfiType::Buffer], &values).expect("prepared");
        assert!(matches!(prepared.args[0], CArg::Ptr(ptr) if ptr == expected));
        assert!(!prepared.args.spilled());
        assert!(!prepared.ffi_args().spilled());
    }

    #[test]
    fn bool_and_u8_arguments_convert_cleanly() {
        let values = [
            OpValue::Bool(true),
            OpValue::Number(0.0),
            OpValue::Number(255.0),
        ];
        let prepared = PreparedCall::new(&[FfiType::Bool, FfiType::Bool, FfiType::Uint8], &values)
            .expect("prepared");
        assert!(matches!(prepared.args[0], CArg::U8(1)));
        assert!(matches!(prepared.args[1], CArg::U8(0)));
        assert!(matches!(prepared.args[2], CArg::U8(255)));
    }
}
