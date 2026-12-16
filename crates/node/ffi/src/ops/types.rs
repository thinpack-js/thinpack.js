use std::ffi::{CStr, c_char, c_void};

use libffi::middle::{Arg, Cif, Type};
use thinpack_engine::OpValue;
use thinpack_ops::JsErrorBox;
use thinpack_ops::serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(crate = "thinpack_ops::serde")]
pub(super) struct FfiDefinition {
    pub(super) parameters: Vec<String>,
    pub(super) result: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FfiType {
    Void,
    Pointer,
    Buffer,
    ArrayBuffer,
    Function,
    Bool,
    Char,
    String,
    Int8,
    Uint8,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Int64,
    Uint64,
    Usize,
    Isize,
    Float32,
    Float64,
}

impl FfiType {
    pub(super) fn parse(name: &str) -> Result<Self, JsErrorBox> {
        let kind = match name {
            "void" => Self::Void,
            "pointer" | "ptr" => Self::Pointer,
            "buffer" => Self::Buffer,
            "arraybuffer" => Self::ArrayBuffer,
            "function" => Self::Function,
            "bool" => Self::Bool,
            "char" => Self::Char,
            "string" | "cstring" => Self::String,
            "int8" | "i8" => Self::Int8,
            "uint8" | "u8" => Self::Uint8,
            "int16" | "i16" => Self::Int16,
            "uint16" | "u16" => Self::Uint16,
            "int32" | "i32" => Self::Int32,
            "uint32" | "u32" => Self::Uint32,
            "int64" | "i64" => Self::Int64,
            "uint64" | "u64" => Self::Uint64,
            "usize" => Self::Usize,
            "isize" => Self::Isize,
            "float" | "float32" | "f32" => Self::Float32,
            "double" | "float64" | "f64" => Self::Float64,
            other => {
                return Err(JsErrorBox::type_error(format!(
                    "Unsupported FFI type: {other}"
                )));
            }
        };
        Ok(kind)
    }

    pub(super) fn libffi_type(self) -> Type {
        match self {
            Self::Void => Type::void(),
            Self::Pointer | Self::Buffer | Self::ArrayBuffer | Self::Function | Self::String => {
                Type::pointer()
            }
            Self::Bool | Self::Char | Self::Uint8 => Type::u8(),
            Self::Int8 => Type::i8(),
            Self::Int16 => Type::i16(),
            Self::Uint16 => Type::u16(),
            Self::Int32 => Type::i32(),
            Self::Uint32 => Type::u32(),
            Self::Int64 => Type::i64(),
            Self::Uint64 => Type::u64(),
            Self::Usize => Type::usize(),
            Self::Isize => Type::isize(),
            Self::Float32 => Type::f32(),
            Self::Float64 => Type::f64(),
        }
    }

    pub(super) const fn is_pointer(self) -> bool {
        matches!(
            self,
            Self::Pointer | Self::Buffer | Self::ArrayBuffer | Self::Function | Self::String
        )
    }
}

pub(super) fn parse_signature(
    definition: FfiDefinition,
) -> Result<(Vec<FfiType>, FfiType, Cif), JsErrorBox> {
    let parameters = definition
        .parameters
        .into_iter()
        .map(|name| FfiType::parse(&name))
        .collect::<Result<Vec<_>, _>>()?;
    let result = FfiType::parse(&definition.result)?;
    let argument_types = parameters
        .iter()
        .map(|kind| kind.libffi_type())
        .collect::<Vec<_>>();
    let cif = Cif::new(argument_types, result.libffi_type());
    Ok((parameters, result, cif))
}

/// Copies a nullable C string pointer into an [`OpValue`].
///
/// # Safety
/// If `pointer` is non-null, it must point to a valid NUL-terminated C string
/// readable for the duration of this call.
pub(super) unsafe fn c_string_to_op_value(pointer: *const c_char) -> OpValue {
    if pointer.is_null() {
        OpValue::Null
    } else {
        // SAFETY: the non-null guard and caller safety contract guarantee a
        // readable NUL-terminated C string for this call.
        OpValue::Text(
            unsafe { CStr::from_ptr(pointer) }
                .to_string_lossy()
                .into_owned(),
        )
    }
}

pub(super) enum CArg {
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    USize(usize),
    ISize(isize),
    F32(f32),
    F64(f64),
    Ptr(*const c_void),
}

impl CArg {
    pub(super) fn as_arg(&self) -> Arg<'_> {
        match self {
            Self::I8(value) => Arg::new(value),
            Self::U8(value) => Arg::new(value),
            Self::I16(value) => Arg::new(value),
            Self::U16(value) => Arg::new(value),
            Self::I32(value) => Arg::new(value),
            Self::U32(value) => Arg::new(value),
            Self::I64(value) => Arg::new(value),
            Self::U64(value) => Arg::new(value),
            Self::USize(value) => Arg::new(value),
            Self::ISize(value) => Arg::new(value),
            Self::F32(value) => Arg::new(value),
            Self::F64(value) => Arg::new(value),
            Self::Ptr(value) => Arg::new(value),
        }
    }
}

/// Coerces an [`OpValue`] to a C boolean using JavaScript truthiness so call
/// arguments and callback return values agree.
pub(super) fn value_to_bool(value: &OpValue) -> bool {
    match value {
        OpValue::Void | OpValue::Null => false,
        OpValue::Bool(flag) => *flag,
        OpValue::Number(number) => *number != 0.0 && !number.is_nan(),
        OpValue::BigInt(text) => text
            .trim_start_matches('-')
            .bytes()
            .any(|byte| byte != b'0'),
        OpValue::Text(text) => !text.is_empty(),
        OpValue::Bytes(_)
        | OpValue::MutableBytes(_)
        | OpValue::ArrayBuffer(_)
        | OpValue::Array(_)
        | OpValue::Object(_)
        | OpValue::Error(_) => true,
    }
}

/// Reads a typed C scalar/pointer/string according to [`FfiType`] via the
/// caller-provided `$read!($ty)` macro and converts it into an [`OpValue`].
macro_rules! read_ffi_value {
    ($kind:expr, $void_arm:expr, $string_arm:expr, $read:ident) => {
        match $kind {
            $crate::ops::types::FfiType::Void => $void_arm,
            $crate::ops::types::FfiType::Pointer
            | $crate::ops::types::FfiType::Buffer
            | $crate::ops::types::FfiType::ArrayBuffer
            | $crate::ops::types::FfiType::Function => {
                let pointer = $read!(*const ::std::ffi::c_void);
                ::thinpack_engine::OpValue::BigInt((pointer as usize).to_string())
            }
            $crate::ops::types::FfiType::String => $string_arm,
            $crate::ops::types::FfiType::Bool => ::thinpack_engine::OpValue::Bool($read!(u8) != 0),
            $crate::ops::types::FfiType::Char | $crate::ops::types::FfiType::Uint8 => {
                ::thinpack_engine::OpValue::Number(f64::from($read!(u8)))
            }
            $crate::ops::types::FfiType::Int8 => {
                ::thinpack_engine::OpValue::Number(f64::from($read!(i8)))
            }
            $crate::ops::types::FfiType::Int16 => {
                ::thinpack_engine::OpValue::Number(f64::from($read!(i16)))
            }
            $crate::ops::types::FfiType::Uint16 => {
                ::thinpack_engine::OpValue::Number(f64::from($read!(u16)))
            }
            $crate::ops::types::FfiType::Int32 => {
                ::thinpack_engine::OpValue::Number(f64::from($read!(i32)))
            }
            $crate::ops::types::FfiType::Uint32 => {
                ::thinpack_engine::OpValue::Number(f64::from($read!(u32)))
            }
            $crate::ops::types::FfiType::Int64 => {
                ::thinpack_engine::OpValue::BigInt($read!(i64).to_string())
            }
            $crate::ops::types::FfiType::Uint64 => {
                ::thinpack_engine::OpValue::BigInt($read!(u64).to_string())
            }
            $crate::ops::types::FfiType::Usize => {
                ::thinpack_engine::OpValue::BigInt($read!(usize).to_string())
            }
            $crate::ops::types::FfiType::Isize => {
                ::thinpack_engine::OpValue::BigInt($read!(isize).to_string())
            }
            $crate::ops::types::FfiType::Float32 => {
                ::thinpack_engine::OpValue::Number(f64::from($read!(f32)))
            }
            $crate::ops::types::FfiType::Float64 => ::thinpack_engine::OpValue::Number($read!(f64)),
        }
    };
}

/// Dispatches the numeric [`FfiType`] variants into narrow signed/unsigned,
/// 64-bit, pointer-sized, and floating-point handlers without trivial casts.
macro_rules! match_numeric_ffi_type {
    (
        $kind:expr,
        signed_narrow => $sn:ident,
        unsigned_narrow => $un:ident,
        int64 => $i64_arm:expr,
        uint64 => $u64_arm:expr,
        isize => $isize_arm:expr,
        usize => $usize_arm:expr,
        float32 => $f32_arm:expr,
        float64 => $f64_arm:expr,
        other => $other:expr $(,)?
    ) => {
        match $kind {
            $crate::ops::types::FfiType::Int8 => $sn!(i8, I8),
            $crate::ops::types::FfiType::Int16 => $sn!(i16, I16),
            $crate::ops::types::FfiType::Int32 => $sn!(i32, I32),
            $crate::ops::types::FfiType::Int64 => $i64_arm,
            $crate::ops::types::FfiType::Isize => $isize_arm,
            $crate::ops::types::FfiType::Char | $crate::ops::types::FfiType::Uint8 => {
                $un!(u8, U8)
            }
            $crate::ops::types::FfiType::Uint16 => $un!(u16, U16),
            $crate::ops::types::FfiType::Uint32 => $un!(u32, U32),
            $crate::ops::types::FfiType::Uint64 => $u64_arm,
            $crate::ops::types::FfiType::Usize => $usize_arm,
            $crate::ops::types::FfiType::Float32 => $f32_arm,
            $crate::ops::types::FfiType::Float64 => $f64_arm,
            _ => $other,
        }
    };
}

pub(super) use {match_numeric_ffi_type, read_ffi_value};
