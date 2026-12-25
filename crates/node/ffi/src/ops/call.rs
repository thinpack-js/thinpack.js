#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "libffi argument marshalling matches the declared C scalar widths"
)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::marker::PhantomData;
use std::ptr;

use libffi::middle::{Arg, CodePtr};
use smallvec::SmallVec;
use thinpack_engine::rquickjs::{Ctx, Value, qjs};
use thinpack_engine::{
    JsError, array_buffer_raw, big_int_to_string, data_view_raw, exception_details,
    typed_array_raw_inner,
};
use thinpack_ops::{JsStrGuard, from_qjs_bigint};

use super::FfiFunction;
use super::types::{CArg, FfiType, match_numeric_ffi_type};

/// Owned raw `QuickJS` value kept rooted for the duration of a synchronous FFI call.
struct OwnedJsValue<'ctx> {
    ctx: *mut qjs::JSContext,
    raw: qjs::JSValue,
    _ctx: PhantomData<&'ctx ()>,
}

impl OwnedJsValue<'_> {
    const fn new(ctx: *mut qjs::JSContext, raw: qjs::JSValue) -> Self {
        Self {
            ctx,
            raw,
            _ctx: PhantomData,
        }
    }
}

impl Drop for OwnedJsValue<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is uniquely owned by this guard for `self.ctx`.
        unsafe { qjs::JS_FreeValue(self.ctx, self.raw) };
    }
}

/// Stack-backed argument storage for a synchronous FFI call.
///
/// Buffer arguments (`TypedArray`, `ArrayBuffer`, `DataView`) borrow raw backing
/// pointers directly from live JS objects without copying so C mutations to
/// out-buffers are immediately visible in JS. `_roots` keeps those JS objects
/// alive across re-entrant callbacks until the call finishes.
pub(super) struct PreparedCall<'ctx> {
    args: SmallVec<[CArg; 8]>,
    _strings: SmallVec<[CString; 4]>,
    _roots: SmallVec<[OwnedJsValue<'ctx>; 8]>,
}

impl<'ctx> PreparedCall<'ctx> {
    pub(super) fn new(
        ctx: &'ctx Ctx<'_>,
        parameters: &[FfiType],
        arguments: qjs::JSValue,
    ) -> Result<Self, JsError> {
        let ctx_ptr = ctx.as_raw().as_ptr();
        let mut raw_len: i64 = 0;
        // SAFETY: `ctx_ptr` is live and `arguments` is verified to be a JS array.
        if unsafe { qjs::JS_GetLength(ctx_ptr, arguments, &raw mut raw_len) } < 0 {
            return Err(take_qjs_exception(
                ctx,
                "failed to read FFI argument array length",
            ));
        }
        let len = usize::try_from(raw_len)
            .map_err(|_| JsError::range_error("FFI argument array length out of range"))?;

        let read_count = parameters.len().min(len);
        // Phase 1: read every JS argument property before borrowing any buffer pointer so
        // a getter at index `j > i` cannot detach or resize a buffer borrowed at index `i`.
        let mut raw_items: SmallVec<[OwnedJsValue<'ctx>; 8]> = SmallVec::with_capacity(read_count);
        for index in 0..read_count {
            let idx = u32::try_from(index)
                .map_err(|_| JsError::range_error("FFI argument index exceeds u32"))?;
            // SAFETY: `ctx_ptr` is live and `arguments` is a rooted array in `ctx`.
            let item = unsafe { qjs::JS_GetPropertyUint32(ctx_ptr, arguments, idx) };
            // SAFETY: `JS_IsException` only inspects the value tag.
            if unsafe { qjs::JS_IsException(item) } {
                return Err(take_qjs_exception(ctx, "failed to read FFI argument"));
            }
            raw_items.push(OwnedJsValue::new(ctx_ptr, item));
        }

        // Phase 2: convert arguments and extract raw pointers with no further JS property reads.
        let mut args = SmallVec::with_capacity(parameters.len());
        let mut strings = SmallVec::new();
        let mut roots = SmallVec::new();
        let mut raw_iter = raw_items.into_iter();
        for &kind in parameters {
            let owned = raw_iter.next();
            args.push(convert_argument(
                ctx,
                kind,
                owned,
                &mut strings,
                &mut roots,
            )?);
        }
        Ok(Self {
            args,
            _strings: strings,
            _roots: roots,
        })
    }

    pub(super) fn ffi_args(&self) -> SmallVec<[Arg<'_>; 8]> {
        self.args.iter().map(CArg::as_arg).collect()
    }
}

pub(super) fn invoke_function(
    ctx: &Ctx<'_>,
    function: &FfiFunction,
    arguments: &[Arg<'_>],
) -> Result<qjs::JSValue, JsError> {
    let code = CodePtr(function.address as *mut c_void);
    macro_rules! call_cif {
        ($ty:ty) => {{
            // SAFETY: the CIF was built from the declared FFI types and `arguments`
            // matches those parameter types; the symbol address comes from the loaded
            // library kept alive by `FfiFunction`.
            unsafe { function.cif.call::<$ty>(code, arguments) }
        }};
    }
    match function.result {
        FfiType::Void => {
            let () = call_cif!(());
            Ok(qjs::JS_UNDEFINED)
        }
        FfiType::Pointer | FfiType::Buffer | FfiType::ArrayBuffer | FfiType::Function => {
            let pointer = call_cif!(*const c_void);
            new_bigint_u64(ctx, pointer as usize as u64)
        }
        FfiType::String => {
            let pointer = call_cif!(*const c_char);
            // SAFETY: a non-null `char*` return belongs to the called library
            // and is copied immediately into a QuickJS string.
            unsafe { c_string_to_js(ctx, pointer) }
        }
        FfiType::Bool => Ok(if call_cif!(u8) != 0 {
            qjs::JS_TRUE
        } else {
            qjs::JS_FALSE
        }),
        FfiType::Char | FfiType::Uint8 => {
            Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, i32::from(call_cif!(u8))))
        }
        FfiType::Int8 => Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, i32::from(call_cif!(i8)))),
        FfiType::Int16 => Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, i32::from(call_cif!(i16)))),
        FfiType::Uint16 => Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, i32::from(call_cif!(u16)))),
        FfiType::Int32 => Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, call_cif!(i32))),
        FfiType::Uint32 => {
            let value = call_cif!(u32);
            Ok(i32::try_from(value).map_or_else(
                |_| qjs::JS_NewFloat64(f64::from(value)),
                |int| qjs::JS_MKVAL(qjs::JS_TAG_INT, int),
            ))
        }
        FfiType::Int64 => new_bigint_i64(ctx, call_cif!(i64)),
        FfiType::Uint64 => new_bigint_u64(ctx, call_cif!(u64)),
        FfiType::Usize => new_bigint_u64(ctx, call_cif!(usize) as u64),
        FfiType::Isize => new_bigint_i64(ctx, call_cif!(isize) as i64),
        FfiType::Float32 => Ok(qjs::JS_NewFloat64(f64::from(call_cif!(f32)))),
        FfiType::Float64 => Ok(qjs::JS_NewFloat64(call_cif!(f64))),
    }
}

#[inline]
fn value_tag(raw: qjs::JSValue) -> i32 {
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only inspects the value tag.
    unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) }
}

fn take_qjs_exception(ctx: &Ctx<'_>, fallback: &'static str) -> JsError {
    if ctx.has_exception() {
        return exception_details(&ctx.catch());
    }
    JsError::generic(fallback)
}

fn new_bigint_i64(ctx: &Ctx<'_>, value: i64) -> Result<qjs::JSValue, JsError> {
    // SAFETY: `ctx` is live and `JS_NewBigInt64` returns an owned JSValue or exception.
    let raw = unsafe { qjs::JS_NewBigInt64(ctx.as_raw().as_ptr(), value) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(take_qjs_exception(ctx, "failed to allocate BigInt"));
    }
    Ok(raw)
}

fn new_bigint_u64(ctx: &Ctx<'_>, value: u64) -> Result<qjs::JSValue, JsError> {
    // SAFETY: `ctx` is live and `JS_NewBigUint64` returns an owned JSValue or exception.
    let raw = unsafe { qjs::JS_NewBigUint64(ctx.as_raw().as_ptr(), value) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(take_qjs_exception(ctx, "failed to allocate BigInt"));
    }
    Ok(raw)
}

/// Copies a nullable NUL-terminated C string directly into a `QuickJS` string.
///
/// # Safety
/// If `pointer` is non-null, it must point to a valid NUL-terminated C string
/// readable for the duration of this call.
unsafe fn c_string_to_js(ctx: &Ctx<'_>, pointer: *const c_char) -> Result<qjs::JSValue, JsError> {
    if pointer.is_null() {
        return Ok(qjs::JS_NULL);
    }
    // SAFETY: non-null guard and caller contract guarantee a readable C string.
    let bytes = unsafe { CStr::from_ptr(pointer) }.to_bytes();
    let text = String::from_utf8_lossy(bytes);
    let utf8 = text.as_bytes();
    let len = qjs::size_t::try_from(utf8.len())
        .map_err(|_| JsError::range_error("C string length exceeds platform size_t"))?;
    // SAFETY: `ctx` is live and `utf8` points to `len` valid UTF-8 bytes.
    let raw = unsafe { qjs::JS_NewStringLen(ctx.as_raw().as_ptr(), utf8.as_ptr().cast(), len) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(take_qjs_exception(ctx, "failed to allocate string"));
    }
    Ok(raw)
}

fn integer_to_i64(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<i64, JsError> {
    match value_tag(raw) {
        // SAFETY: tag verified as `JS_TAG_INT`.
        qjs::JS_TAG_INT => Ok(i64::from(unsafe { qjs::JS_VALUE_GET_INT(raw) })),
        qjs::JS_TAG_FLOAT64 => {
            // SAFETY: tag verified as `JS_TAG_FLOAT64`.
            let number = unsafe { qjs::JS_VALUE_GET_FLOAT64(raw) };
            if number.is_finite() {
                Ok(number as i64)
            } else {
                Err(JsError::type_error("expected an integer argument"))
            }
        }
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => from_qjs_bigint::<i64>(ctx, raw),
        // SAFETY: tag verified as `JS_TAG_BOOL`.
        qjs::JS_TAG_BOOL => Ok(i64::from(unsafe { qjs::JS_VALUE_GET_BOOL(raw) })),
        _ => Err(JsError::type_error("expected an integer argument")),
    }
}

fn integer_to_u64(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<u64, JsError> {
    match value_tag(raw) {
        qjs::JS_TAG_INT => {
            // SAFETY: tag verified as `JS_TAG_INT`.
            let value = unsafe { qjs::JS_VALUE_GET_INT(raw) };
            u64::try_from(value)
                .map_err(|_| JsError::type_error("expected an unsigned integer argument"))
        }
        qjs::JS_TAG_FLOAT64 => {
            // SAFETY: tag verified as `JS_TAG_FLOAT64`.
            let number = unsafe { qjs::JS_VALUE_GET_FLOAT64(raw) };
            if number.is_finite() && number >= 0.0 {
                Ok(number as u64)
            } else {
                Err(JsError::type_error("expected an unsigned integer argument"))
            }
        }
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => from_qjs_bigint::<u64>(ctx, raw),
        // SAFETY: tag verified as `JS_TAG_BOOL`.
        qjs::JS_TAG_BOOL => Ok(u64::from(unsafe { qjs::JS_VALUE_GET_BOOL(raw) })),
        _ => Err(JsError::type_error("expected an unsigned integer argument")),
    }
}

fn number_to_f64(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<f64, JsError> {
    match value_tag(raw) {
        // SAFETY: tag verified as `JS_TAG_INT`.
        qjs::JS_TAG_INT => Ok(f64::from(unsafe { qjs::JS_VALUE_GET_INT(raw) })),
        // SAFETY: tag verified as `JS_TAG_FLOAT64`.
        qjs::JS_TAG_FLOAT64 => Ok(unsafe { qjs::JS_VALUE_GET_FLOAT64(raw) }),
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => {
            // SAFETY: `JS_DupValue` transfers one owned reference to `Value::from_raw`.
            let val = unsafe {
                Value::from_raw(ctx.clone(), qjs::JS_DupValue(ctx.as_raw().as_ptr(), raw))
            };
            let text = big_int_to_string(ctx, val)
                .map_err(|_| take_qjs_exception(ctx, "failed to format BigInt argument"))?;
            text.parse::<f64>()
                .map_err(|_| JsError::range_error(format!("number out of range: {text}")))
        }
        // SAFETY: tag verified as `JS_TAG_BOOL`.
        qjs::JS_TAG_BOOL => Ok(f64::from(u8::from(unsafe { qjs::JS_VALUE_GET_BOOL(raw) }))),
        _ => Err(JsError::type_error("expected a numeric argument")),
    }
}

const fn buffer_ptr_or_null(slice: ptr::NonNull<[u8]>) -> *const c_void {
    if slice.is_empty() {
        ptr::null()
    } else {
        slice.as_ptr().cast::<u8>().cast::<c_void>().cast_const()
    }
}

fn borrow_buffer_pointer(
    ctx: &Ctx<'_>,
    raw: qjs::JSValue,
) -> Option<Result<*const c_void, JsError>> {
    // SAFETY: `JS_IsArrayBuffer` only inspects the class id of an object value.
    if unsafe { qjs::JS_IsArrayBuffer(raw) } {
        // SAFETY: `raw` is verified to be an `ArrayBuffer`.
        if unsafe { qjs::JS_IsImmutableArrayBuffer(raw) } != 0 {
            return Some(Err(JsError::type_error(
                "expected a live mutable non-shared ArrayBuffer",
            )));
        }
        return Some(
            array_buffer_raw(ctx, raw)
                .map(buffer_ptr_or_null)
                .ok_or_else(|| {
                    JsError::type_error("expected a live mutable non-shared ArrayBuffer")
                }),
        );
    }
    // SAFETY: `JS_GetTypedArrayType` only inspects the class id of an object value.
    if unsafe { qjs::JS_GetTypedArrayType(raw) } >= 0 {
        return Some(
            typed_array_raw_inner(ctx, raw, true)
                .map(buffer_ptr_or_null)
                .ok_or_else(|| {
                    JsError::type_error("expected a live mutable non-shared TypedArray")
                }),
        );
    }
    // SAFETY: `JS_IsDataView` only inspects the class id of an object value.
    if unsafe { qjs::JS_IsDataView(raw) } {
        return Some(
            data_view_raw(ctx, raw, true)
                .map(buffer_ptr_or_null)
                .ok_or_else(|| JsError::type_error("expected a live mutable non-shared DataView")),
        );
    }
    None
}

fn pointer_argument<'ctx>(
    ctx: &'ctx Ctx<'_>,
    owned: Option<OwnedJsValue<'ctx>>,
    strings: &mut SmallVec<[CString; 4]>,
    roots: &mut SmallVec<[OwnedJsValue<'ctx>; 8]>,
) -> Result<*const c_void, JsError> {
    let Some(item) = owned else {
        return Ok(ptr::null());
    };
    let raw = item.raw;
    match value_tag(raw) {
        qjs::JS_TAG_NULL | qjs::JS_TAG_UNDEFINED => Ok(ptr::null()),
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => from_qjs_bigint::<u64>(ctx, raw)
            .map(|address| address as usize as *const c_void)
            .map_err(|_| JsError::type_error("expected a pointer or integer")),
        qjs::JS_TAG_INT => {
            // SAFETY: tag verified as `JS_TAG_INT`.
            let value = unsafe { qjs::JS_VALUE_GET_INT(raw) };
            u64::try_from(value)
                .map(|address| address as usize as *const c_void)
                .map_err(|_| JsError::type_error("expected a pointer argument"))
        }
        qjs::JS_TAG_FLOAT64 => {
            // SAFETY: tag verified as `JS_TAG_FLOAT64`.
            let number = unsafe { qjs::JS_VALUE_GET_FLOAT64(raw) };
            if number.is_finite() && number >= 0.0 {
                Ok((number as u64) as usize as *const c_void)
            } else {
                Err(JsError::type_error("expected a pointer argument"))
            }
        }
        qjs::JS_TAG_STRING | qjs::JS_TAG_STRING_ROPE => {
            let text = JsStrGuard::from_qjs(ctx, raw)?;
            let string = CString::new(text.as_str())
                .map_err(|_| JsError::type_error("string contains a null byte"))?;
            let pointer = string.as_ptr().cast::<c_void>();
            strings.push(string);
            Ok(pointer)
        }
        qjs::JS_TAG_OBJECT => {
            let Some(result) = borrow_buffer_pointer(ctx, raw) else {
                return Err(JsError::type_error("expected a pointer argument"));
            };
            let pointer = result?;
            roots.push(item);
            Ok(pointer)
        }
        _ => Err(JsError::type_error("expected a pointer argument")),
    }
}

fn convert_argument<'ctx>(
    ctx: &'ctx Ctx<'_>,
    kind: FfiType,
    owned: Option<OwnedJsValue<'ctx>>,
    strings: &mut SmallVec<[CString; 4]>,
    roots: &mut SmallVec<[OwnedJsValue<'ctx>; 8]>,
) -> Result<CArg, JsError> {
    if kind.is_pointer() {
        return Ok(CArg::Ptr(pointer_argument(ctx, owned, strings, roots)?));
    }
    if kind == FfiType::Void {
        return Err(JsError::type_error("void is not a valid argument type"));
    }
    let raw = owned.as_ref().map_or(qjs::JS_UNDEFINED, |item| item.raw);
    if kind == FfiType::Bool {
        // SAFETY: `ctx` is live and `raw` is a live JSValue in `ctx`.
        let flag = unsafe { qjs::JS_ToBool(ctx.as_raw().as_ptr(), raw) };
        if flag < 0 {
            return Err(take_qjs_exception(ctx, "failed to coerce boolean argument"));
        }
        return Ok(CArg::U8(u8::from(flag != 0)));
    }
    macro_rules! signed_narrow {
        ($ty:ty, $variant:ident) => {
            CArg::$variant(integer_to_i64(ctx, raw)? as $ty)
        };
    }
    macro_rules! unsigned_narrow {
        ($ty:ty, $variant:ident) => {
            CArg::$variant(integer_to_u64(ctx, raw)? as $ty)
        };
    }
    Ok(match_numeric_ffi_type!(
        kind,
        signed_narrow => signed_narrow,
        unsigned_narrow => unsigned_narrow,
        int64 => CArg::I64(integer_to_i64(ctx, raw)?),
        uint64 => CArg::U64(integer_to_u64(ctx, raw)?),
        isize => CArg::ISize(
            isize::try_from(integer_to_i64(ctx, raw)?)
                .map_err(|_| JsError::range_error("value does not fit isize"))?,
        ),
        usize => CArg::USize(
            usize::try_from(integer_to_u64(ctx, raw)?)
                .map_err(|_| JsError::range_error("value does not fit usize"))?,
        ),
        float32 => CArg::F32(number_to_f64(ctx, raw)? as f32),
        float64 => CArg::F64(number_to_f64(ctx, raw)?),
        other => unreachable!("void, bool, and pointer-like types return above"),
    ))
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::ffi::c_void;
    use std::rc::Rc;

    use thinpack_engine::{Extension, OpValue, RuntimeCore};

    use super::super::types::{FfiDefinition, parse_signature};
    use super::super::{FfiFunction, FfiState, OPS};

    unsafe extern "C" fn mutate_and_sum(pointer: *mut u8, len: usize) -> u32 {
        if pointer.is_null() {
            return 0;
        }
        // SAFETY: the test passes a live JS buffer of at least `len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts_mut(pointer, len) };
        let mut sum = 0_u32;
        for (index, byte) in bytes.iter_mut().enumerate() {
            sum += u32::from(*byte);
            *byte = byte.wrapping_add((index as u8) + 1);
        }
        sum
    }

    extern "C" fn combine_scalars(flag: u8, byte: u8, wide: i64) -> i64 {
        if flag != 0 {
            wide + i64::from(byte)
        } else {
            wide - i64::from(byte)
        }
    }

    fn setup_runtime() -> (RuntimeCore, u32, u32) {
        let mut core = RuntimeCore::new().expect("runtime");
        let extension = Extension {
            name: "test_ffi",
            ops: Cow::Borrowed(OPS),
            op_state_fn: Some(Box::new(|state| {
                state.put(FfiState::default());
            })),
            ..Default::default()
        };
        core.register_extension(extension).expect("extension");

        let (mutate_params, mutate_res, mutate_cif) = parse_signature(FfiDefinition {
            parameters: vec!["buffer".to_owned(), "usize".to_owned()],
            result: "uint32".to_owned(),
        })
        .expect("mutate sig");
        let (scalar_params, scalar_res, scalar_cif) = parse_signature(FfiDefinition {
            parameters: vec!["bool".to_owned(), "uint8".to_owned(), "int64".to_owned()],
            result: "int64".to_owned(),
        })
        .expect("scalar sig");

        let mut op_state = core.op_state_mut();
        let ffi_state = op_state.borrow_mut::<FfiState>();
        let mutate_handle = u32::try_from(ffi_state.functions.len()).expect("handle");
        ffi_state.functions.push(Some(Rc::new(FfiFunction {
            _library: None,
            address: mutate_and_sum as *const () as usize,
            cif: mutate_cif,
            parameters: mutate_params,
            result: mutate_res,
        })));
        let scalar_handle = u32::try_from(ffi_state.functions.len()).expect("handle");
        ffi_state.functions.push(Some(Rc::new(FfiFunction {
            _library: None,
            address: combine_scalars as *const () as usize,
            cif: scalar_cif,
            parameters: scalar_params,
            result: scalar_res,
        })));
        drop(op_state);
        (core, mutate_handle, scalar_handle)
    }

    #[test]
    fn out_buffer_mutations_persist_in_place_for_typed_array_subarray_array_buffer_and_data_view() {
        let (mut core, mutate_handle, _) = setup_runtime();
        let script = format!(
            r"
            const {{ op_ffi_call }} = globalThis.__thinpack.core.ops;

            // 1. Direct Uint8Array out-buffer mutation
            const u8 = new Uint8Array([10, 20, 30, 40]);
            const sum1 = op_ffi_call({mutate_handle}, [u8, 4n]);

            // 2. Subarray with non-zero byteOffset must mutate only the slice
            const backing = new Uint8Array([99, 99, 1, 2, 3, 88]);
            const sub = backing.subarray(2, 5);
            const sum2 = op_ffi_call({mutate_handle}, [sub, 3n]);

            // 3. Raw ArrayBuffer mutation visible through a view
            const ab = new ArrayBuffer(3);
            const abView = new Uint8Array(ab);
            abView.set([5, 6, 7]);
            const sum3 = op_ffi_call({mutate_handle}, [ab, 3n]);

            // 4. DataView with non-zero byteOffset
            const dvBuf = new Uint8Array([77, 10, 20, 66]);
            const dv = new DataView(dvBuf.buffer, 1, 2);
            const sum4 = op_ffi_call({mutate_handle}, [dv, 2n]);

            JSON.stringify({{
              sum1, u8: Array.from(u8),
              sum2, backing: Array.from(backing),
              sum3, abView: Array.from(abView),
              sum4, dvBuf: Array.from(dvBuf),
            }});
            "
        );
        let result = core.evaluate(&script).expect("eval");
        assert_eq!(
            result,
            OpValue::Text(
                r#"{"sum1":100,"u8":[11,22,33,44],"sum2":6,"backing":[99,99,2,4,6,88],"sum3":18,"abView":[6,8,10],"sum4":30,"dvBuf":[77,11,22,66]}"#
                    .to_owned()
            )
        );
    }

    #[test]
    fn bool_u8_and_i64_arguments_and_returns_convert_cleanly() {
        let (mut core, _, scalar_handle) = setup_runtime();
        let script = format!(
            r"
            const {{ op_ffi_call }} = globalThis.__thinpack.core.ops;
            const a = op_ffi_call({scalar_handle}, [true, 255, 1000000000000n]);
            const b = op_ffi_call({scalar_handle}, [0, 55, 1000000000000n]);
            `${{typeof a}}:${{a}}|${{typeof b}}:${{b}}`;
            "
        );
        let result = core.evaluate(&script).expect("eval");
        assert_eq!(
            result,
            OpValue::Text("bigint:1000000000255|bigint:999999999945".to_owned())
        );
    }

    extern "C" fn is_null_ptr(pointer: *const c_void, _len: usize) -> u32 {
        u32::from(pointer.is_null())
    }

    #[test]
    fn zero_length_buffers_pass_null_and_getter_detach_or_immutable_buffers_are_rejected() {
        let (mut core, mutate_handle, _) = setup_runtime();
        let (params, res, cif) = parse_signature(FfiDefinition {
            parameters: vec!["buffer".to_owned(), "usize".to_owned()],
            result: "uint32".to_owned(),
        })
        .expect("sig");
        let mut op_state = core.op_state_mut();
        let ffi_state = op_state.borrow_mut::<FfiState>();
        let null_check_handle = u32::try_from(ffi_state.functions.len()).expect("handle");
        ffi_state.functions.push(Some(Rc::new(FfiFunction {
            _library: None,
            address: is_null_ptr as *const () as usize,
            cif,
            parameters: params,
            result: res,
        })));
        drop(op_state);

        let script = format!(
            r#"
            const {{ op_ffi_call }} = globalThis.__thinpack.core.ops;

            // Zero-length TypedArray, ArrayBuffer, and DataView must pass NULL (not 0x1).
            const zU8 = op_ffi_call({null_check_handle}, [new Uint8Array(0), 0n]);
            const zAb = op_ffi_call({null_check_handle}, [new ArrayBuffer(0), 0n]);
            const zDv = op_ffi_call({null_check_handle}, [new DataView(new ArrayBuffer(0)), 0n]);

            // Getter at index 1 detaching arguments[0] must be caught before borrowing pointers.
            const victim = new Uint8Array([1, 2, 3, 4]);
            const args = [victim];
            Object.defineProperty(args, "1", {{
              get() {{
                victim.buffer.transfer();
                return 4n;
              }},
              enumerable: true,
              configurable: true,
            }});
            args.length = 2;
            let detachErr = null;
            try {{
              op_ffi_call({mutate_handle}, args);
            }} catch (e) {{
              detachErr = e.name;
            }}

            // Immutable ArrayBuffer must be rejected for mutable buffer arguments.
            let immutErr = "unsupported";
            if (typeof ArrayBuffer.prototype.transferToImmutable === "function") {{
              const immut = new ArrayBuffer(4).transferToImmutable();
              immutErr = null;
              try {{
                op_ffi_call({mutate_handle}, [immut, 4n]);
              }} catch (e) {{
                immutErr = e.name;
              }}
            }}

            JSON.stringify({{ zU8, zAb, zDv, detachErr, immutErr }});
            "#
        );
        let result = core.evaluate(&script).expect("eval");
        assert_eq!(
            result,
            OpValue::Text(
                r#"{"zU8":1,"zAb":1,"zDv":1,"detachErr":"TypeError","immutErr":"TypeError"}"#
                    .to_owned()
            )
        );
    }
}
