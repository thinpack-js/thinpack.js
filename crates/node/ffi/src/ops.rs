#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "libffi argument marshalling matches the declared C scalar widths"
)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::AssertUnwindSafe;
use std::ptr;
use std::rc::Rc;

use libffi::middle::{Arg, Cif, CodePtr, Type};
use libffi::{low, raw};
use libloading::Library;
use thinpack_engine::{CallbackId, HostCallbacks, OpState, OpValue};
use thinpack_ops::serde::{Deserialize, Serialize};
use thinpack_ops::{JsErrorBox, OpDecl, op2};

const NOT_IMPLEMENTED: &str = "ERR_NOT_IMPLEMENTED";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(crate = "thinpack_ops::serde")]
struct FfiDefinition {
    parameters: Vec<String>,
    result: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    crate = "thinpack_ops::serde",
    tag = "k",
    content = "v",
    rename_all = "snake_case"
)]
pub(crate) enum FfiValue {
    Null,
    Bool(bool),
    Number(f64),
    BigInt(String),
    String(String),
    Bytes(Vec<u8>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FfiType {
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
    fn parse(name: &str) -> Result<Self, JsErrorBox> {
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
                return Err(JsErrorBox::new(
                    "TypeError",
                    format!("Unsupported FFI type: {other}"),
                ));
            }
        };
        Ok(kind)
    }

    fn libffi_type(self) -> Type {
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

    const fn is_pointer(self) -> bool {
        matches!(
            self,
            Self::Pointer | Self::Buffer | Self::ArrayBuffer | Self::Function | Self::String
        )
    }
}

struct FfiFunction {
    address: usize,
    cif: Cif,
    parameters: Vec<FfiType>,
    result: FfiType,
}

struct LibraryEntry {
    _library: Library,
    functions: HashMap<String, FfiFunction>,
}

struct CallbackContext {
    callback: CallbackId,
    host: Rc<dyn HostCallbacks>,
    parameters: Vec<FfiType>,
    result: FfiType,
    strings: RefCell<Vec<CString>>,
}

struct CallbackEntry {
    _cif: Box<Cif>,
    closure: *mut low::ffi_closure,
    _context: Box<CallbackContext>,
}

impl Drop for CallbackEntry {
    fn drop(&mut self) {
        // SAFETY: `closure` was allocated by `low::closure_alloc` and is freed exactly
        // once when the entry is removed.
        unsafe { low::closure_free(self.closure) };
    }
}

#[derive(Default)]
pub(crate) struct FfiState {
    next_library: u32,
    libraries: HashMap<u32, LibraryEntry>,
    callbacks: HashMap<u64, CallbackEntry>,
}

pub(crate) const OPS: &[OpDecl] = &[
    op_ffi_dlopen(),
    op_ffi_call(),
    op_ffi_close(),
    op_ffi_read_memory(),
    op_ffi_create_callback(),
    op_ffi_close_callback(),
];

enum CArg {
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
    fn as_arg(&self) -> Arg<'_> {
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

fn integer_to_i64(value: &FfiValue) -> Result<i64, JsErrorBox> {
    match value {
        FfiValue::Number(number) if number.is_finite() => Ok(*number as i64),
        FfiValue::BigInt(text) => text
            .parse::<i64>()
            .map_err(|_| JsErrorBox::new("RangeError", format!("integer out of range: {text}"))),
        FfiValue::Bool(value) => Ok(i64::from(*value)),
        _ => Err(JsErrorBox::type_error("expected an integer argument")),
    }
}

fn integer_to_u64(value: &FfiValue) -> Result<u64, JsErrorBox> {
    match value {
        FfiValue::Number(number) if number.is_finite() && *number >= 0.0 => Ok(*number as u64),
        FfiValue::BigInt(text) => text
            .parse::<u64>()
            .map_err(|_| JsErrorBox::new("RangeError", format!("integer out of range: {text}"))),
        FfiValue::Bool(value) => Ok(u64::from(*value)),
        _ => Err(JsErrorBox::type_error(
            "expected an unsigned integer argument",
        )),
    }
}

fn number_to_f64(value: &FfiValue) -> Result<f64, JsErrorBox> {
    match value {
        FfiValue::Number(number) => Ok(*number),
        FfiValue::BigInt(text) => text
            .parse::<f64>()
            .map_err(|_| JsErrorBox::new("RangeError", format!("number out of range: {text}"))),
        FfiValue::Bool(value) => Ok(f64::from(u8::from(*value))),
        _ => Err(JsErrorBox::type_error("expected a numeric argument")),
    }
}

fn pointer_argument(
    value: &FfiValue,
    buffers: &mut Vec<Box<[u8]>>,
    strings: &mut Vec<CString>,
) -> Result<*const c_void, JsErrorBox> {
    match value {
        FfiValue::Null => Ok(ptr::null()),
        FfiValue::BigInt(text) => text
            .parse::<u64>()
            .map(|address| address as usize as *const c_void)
            .map_err(|_| JsErrorBox::type_error("expected a pointer or integer")),
        FfiValue::Number(number) if number.is_finite() => {
            Ok((*number as u64) as usize as *const c_void)
        }
        FfiValue::Bytes(bytes) => {
            let buffer = bytes.clone().into_boxed_slice();
            let pointer = buffer.as_ptr().cast::<c_void>();
            buffers.push(buffer);
            Ok(pointer)
        }
        FfiValue::String(text) => {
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
    value: &FfiValue,
    buffers: &mut Vec<Box<[u8]>>,
    strings: &mut Vec<CString>,
) -> Result<CArg, JsErrorBox> {
    if kind.is_pointer() {
        return Ok(CArg::Ptr(pointer_argument(value, buffers, strings)?));
    }
    Ok(match kind {
        FfiType::Void => {
            return Err(JsErrorBox::type_error("void is not a valid argument type"));
        }
        FfiType::Bool => CArg::U8(u8::from(match value {
            FfiValue::Bool(value) => *value,
            FfiValue::Number(number) => *number != 0.0,
            _ => return Err(JsErrorBox::type_error("expected a boolean argument")),
        })),
        FfiType::Char | FfiType::Uint8 => CArg::U8(u64::from(integer_to_u64(value)? as u8) as u8),
        FfiType::Int8 => CArg::I8(integer_to_i64(value)? as i8),
        FfiType::Int16 => CArg::I16(integer_to_i64(value)? as i16),
        FfiType::Uint16 => CArg::U16(integer_to_u64(value)? as u16),
        FfiType::Int32 => CArg::I32(integer_to_i64(value)? as i32),
        FfiType::Uint32 => CArg::U32(integer_to_u64(value)? as u32),
        FfiType::Int64 => CArg::I64(integer_to_i64(value)?),
        FfiType::Uint64 => CArg::U64(integer_to_u64(value)?),
        FfiType::Usize => CArg::USize(
            usize::try_from(integer_to_u64(value)?)
                .map_err(|_| JsErrorBox::new("RangeError", "value does not fit usize"))?,
        ),
        FfiType::Isize => CArg::ISize(
            isize::try_from(integer_to_i64(value)?)
                .map_err(|_| JsErrorBox::new("RangeError", "value does not fit isize"))?,
        ),
        FfiType::Float32 => CArg::F32(number_to_f64(value)? as f32),
        FfiType::Float64 => CArg::F64(number_to_f64(value)?),
        FfiType::Pointer
        | FfiType::Buffer
        | FfiType::ArrayBuffer
        | FfiType::Function
        | FfiType::String => unreachable!("pointer-like types return above"),
    })
}

struct PreparedCall {
    args: Vec<CArg>,
    _buffers: Vec<Box<[u8]>>,
    _strings: Vec<CString>,
}

impl PreparedCall {
    fn new(parameters: &[FfiType], values: &[FfiValue]) -> Result<Self, JsErrorBox> {
        if parameters.len() != values.len() {
            return Err(JsErrorBox::type_error(format!(
                "expected {} arguments, got {}",
                parameters.len(),
                values.len()
            )));
        }
        let mut args = Vec::with_capacity(parameters.len());
        let mut buffers = Vec::new();
        let mut strings = Vec::new();
        for (&kind, value) in parameters.iter().zip(values) {
            args.push(convert_argument(kind, value, &mut buffers, &mut strings)?);
        }
        Ok(Self {
            args,
            _buffers: buffers,
            _strings: strings,
        })
    }

    fn ffi_args(&self) -> Vec<Arg<'_>> {
        self.args.iter().map(CArg::as_arg).collect()
    }
}

fn invoke_function(function: &FfiFunction, arguments: &[Arg<'_>]) -> FfiValue {
    let code = CodePtr(function.address as *mut c_void);
    // SAFETY: the CIF was built from the declared FFI types and `arguments`
    // matches those parameter types; the symbol address comes from the loaded
    // library held by the same state borrow.
    unsafe {
        match function.result {
            FfiType::Void => {
                let () = function.cif.call(code, arguments);
                FfiValue::Null
            }
            FfiType::Pointer | FfiType::Buffer | FfiType::ArrayBuffer | FfiType::Function => {
                let pointer: *const c_void = function.cif.call(code, arguments);
                FfiValue::BigInt((pointer as usize).to_string())
            }
            FfiType::String => {
                let pointer: *const c_char = function.cif.call(code, arguments);
                if pointer.is_null() {
                    FfiValue::Null
                } else {
                    // SAFETY: a non-null `char*` return belongs to the called
                    // library and is copied immediately into a Rust string.
                    let text = CStr::from_ptr(pointer).to_string_lossy().into_owned();
                    FfiValue::String(text)
                }
            }
            FfiType::Bool => {
                let result: u8 = function.cif.call(code, arguments);
                FfiValue::Bool(result != 0)
            }
            FfiType::Char | FfiType::Uint8 => {
                let result: u8 = function.cif.call(code, arguments);
                FfiValue::Number(f64::from(result))
            }
            FfiType::Int8 => {
                let result: i8 = function.cif.call(code, arguments);
                FfiValue::Number(f64::from(result))
            }
            FfiType::Int16 => {
                let result: i16 = function.cif.call(code, arguments);
                FfiValue::Number(f64::from(result))
            }
            FfiType::Uint16 => {
                let result: u16 = function.cif.call(code, arguments);
                FfiValue::Number(f64::from(result))
            }
            FfiType::Int32 => {
                let result: i32 = function.cif.call(code, arguments);
                FfiValue::Number(f64::from(result))
            }
            FfiType::Uint32 => {
                let result: u32 = function.cif.call(code, arguments);
                FfiValue::Number(f64::from(result))
            }
            FfiType::Int64 => {
                let result: i64 = function.cif.call(code, arguments);
                FfiValue::BigInt(result.to_string())
            }
            FfiType::Uint64 => {
                let result: u64 = function.cif.call(code, arguments);
                FfiValue::BigInt(result.to_string())
            }
            FfiType::Usize => {
                let result: usize = function.cif.call(code, arguments);
                FfiValue::BigInt(result.to_string())
            }
            FfiType::Isize => {
                let result: isize = function.cif.call(code, arguments);
                FfiValue::BigInt(result.to_string())
            }
            FfiType::Float32 => {
                let result: f32 = function.cif.call(code, arguments);
                FfiValue::Number(f64::from(result))
            }
            FfiType::Float64 => {
                let result: f64 = function.cif.call(code, arguments);
                FfiValue::Number(result)
            }
        }
    }
}

#[op2(nofast)]
fn op_ffi_dlopen(
    state: &mut OpState,
    #[string] path: &str,
    #[serde] definitions: Vec<(String, FfiDefinition)>,
) -> Result<u32, JsErrorBox> {
    // SAFETY: loading a shared library is inherently unsafe; the library stays
    // loaded for the lifetime of the state entry.
    let library = unsafe { Library::new(path) }.map_err(|error| {
        JsErrorBox::new(
            "Error",
            format!("failed to open FFI library `{path}`: {error}"),
        )
    })?;
    let mut functions = HashMap::with_capacity(definitions.len());
    for (name, definition) in definitions {
        let parameters = definition
            .parameters
            .iter()
            .map(|name| FfiType::parse(name))
            .collect::<Result<Vec<_>, _>>()?;
        let result = FfiType::parse(&definition.result)?;
        let argument_types = parameters
            .iter()
            .map(|kind| kind.libffi_type())
            .collect::<Vec<_>>();
        let cif = Cif::new(argument_types, result.libffi_type());
        // SAFETY: the symbol lookup borrows `library` only for the duration of
        // the lookup, and the library is moved into `FfiState` afterwards.
        let symbol =
            unsafe { library.get::<unsafe extern "C" fn()>(name.as_bytes()) }.map_err(|error| {
                JsErrorBox::new(
                    "Error",
                    format!("failed to resolve FFI symbol `{name}`: {error}"),
                )
            })?;
        let address = *symbol as usize;
        functions.insert(
            name,
            FfiFunction {
                address,
                cif,
                parameters,
                result,
            },
        );
    }
    let state = state.borrow_mut::<FfiState>();
    state.next_library += 1;
    let id = state.next_library;
    state.libraries.insert(
        id,
        LibraryEntry {
            _library: library,
            functions,
        },
    );
    Ok(id)
}

#[op2(nofast)]
#[serde]
fn op_ffi_call(
    state: &OpState,
    #[smi] library: u32,
    #[string] symbol: &str,
    #[serde] arguments: Vec<FfiValue>,
) -> Result<FfiValue, JsErrorBox> {
    let state = state.borrow::<FfiState>();
    let entry = state
        .libraries
        .get(&library)
        .ok_or_else(|| JsErrorBox::new("Error", "FFI library is closed"))?;
    let function = entry
        .functions
        .get(symbol)
        .ok_or_else(|| JsErrorBox::new("Error", format!("unknown FFI symbol `{symbol}`")))?;
    let prepared = PreparedCall::new(&function.parameters, &arguments)?;
    let ffi_args = prepared.ffi_args();
    Ok(invoke_function(function, &ffi_args))
}

#[op2(fast)]
fn op_ffi_close(state: &mut OpState, #[smi] library: u32) {
    state.borrow_mut::<FfiState>().libraries.remove(&library);
}

#[op2]
#[buffer]
fn op_ffi_read_memory(#[bigint] pointer: u64, #[smi] length: u32) -> Result<Vec<u8>, JsErrorBox> {
    if length == 0 {
        return Ok(Vec::new());
    }
    if pointer == 0 {
        return Err(JsErrorBox::type_error("cannot read from a null pointer"));
    }
    let length = usize::try_from(length).expect("a u32 length fits usize");
    // SAFETY: the caller explicitly requests reading `length` bytes from a native
    // address; null was rejected above and the memory is copied immediately.
    let bytes = unsafe { std::slice::from_raw_parts(pointer as usize as *const u8, length) };
    Ok(bytes.to_vec())
}

#[op2(nofast)]
#[bigint]
fn op_ffi_create_callback(
    state: &mut OpState,
    #[smi] callback: u32,
    #[serde] definition: FfiDefinition,
) -> Result<u64, JsErrorBox> {
    let Some(host) = state.host().cloned() else {
        return Err(JsErrorBox::new(
            NOT_IMPLEMENTED,
            "FFI callbacks require an engine callback host",
        ));
    };
    let parameters = definition
        .parameters
        .iter()
        .map(|name| FfiType::parse(name))
        .collect::<Result<Vec<_>, _>>()?;
    let result = FfiType::parse(&definition.result)?;
    let argument_types = parameters
        .iter()
        .map(|kind| kind.libffi_type())
        .collect::<Vec<_>>();
    let cif = Box::new(Cif::new(argument_types, result.libffi_type()));
    let (closure, code) = low::closure_alloc();
    if closure.is_null() {
        return Err(JsErrorBox::new(
            "Error",
            "failed to allocate FFI callback closure",
        ));
    }
    let context = Box::new(CallbackContext {
        callback: CallbackId(callback),
        host,
        parameters,
        result,
        strings: RefCell::new(Vec::new()),
    });
    let userdata = (&raw const *context).cast_mut().cast::<c_void>();
    // SAFETY: `cif`, `closure`, and `context` are owned by the callback entry and
    // outlive the closure; `callback_trampoline` matches the raw callback signature.
    let status = unsafe {
        raw::ffi_prep_closure_loc(
            closure,
            cif.as_raw_ptr(),
            Some(callback_trampoline),
            userdata,
            code.as_mut_ptr(),
        )
    };
    if status != raw::ffi_status_FFI_OK {
        // SAFETY: `closure` was just allocated and is not prepared yet.
        unsafe { low::closure_free(closure) };
        return Err(JsErrorBox::new(
            "Error",
            "failed to prepare FFI callback closure",
        ));
    }
    let pointer = code.as_mut_ptr() as usize as u64;
    let state = state.borrow_mut::<FfiState>();
    state.callbacks.insert(
        pointer,
        CallbackEntry {
            _cif: cif,
            closure,
            _context: context,
        },
    );
    Ok(pointer)
}

#[op2(fast)]
fn op_ffi_close_callback(state: &mut OpState, #[bigint] pointer: u64) {
    state.borrow_mut::<FfiState>().callbacks.remove(&pointer);
}

unsafe extern "C" fn callback_trampoline(
    _cif: *mut raw::ffi_cif,
    result: *mut c_void,
    args: *mut *mut c_void,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: `userdata` points to the boxed `CallbackContext` stored in
    // `CallbackEntry`, which outlives the closure, and libffi passes one argument
    // pointer per declared parameter.
    let context = unsafe { &*userdata.cast::<CallbackContext>() };
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let mut arguments = Vec::with_capacity(context.parameters.len());
        for (index, kind) in context.parameters.iter().enumerate() {
            // SAFETY: libffi passes `parameters.len()` `args` entries for this closure.
            let argument = unsafe { *args.add(index) };
            // SAFETY: `argument` points to the declared C parameter storage for this call.
            arguments.push(unsafe { read_callback_argument(*kind, argument) });
        }
        context
            .host
            .call_callback(context.callback, &arguments)
            .unwrap_or(OpValue::Null)
    }))
    .unwrap_or(OpValue::Null);
    // SAFETY: `result` points to the libffi return slot for this callback.
    unsafe { write_callback_result(context, &outcome, result) };
}

unsafe fn read_callback_argument(kind: FfiType, pointer: *const c_void) -> OpValue {
    match kind {
        FfiType::Void => OpValue::Null,
        FfiType::Pointer | FfiType::Buffer | FfiType::ArrayBuffer | FfiType::Function => {
            // SAFETY: `pointer` points to a C pointer-sized argument slot.
            let address = unsafe { pointer.cast::<*const c_void>().read() };
            OpValue::BigInt((address as usize).to_string())
        }
        FfiType::String => {
            // SAFETY: `pointer` points to a C string-pointer argument slot; the C
            // string is only read for the duration of the call.
            let address = unsafe { pointer.cast::<*const c_char>().read() };
            if address.is_null() {
                OpValue::Null
            } else {
                // SAFETY: the non-null C string belongs to the caller for this callback.
                OpValue::Text(
                    unsafe { CStr::from_ptr(address) }
                        .to_string_lossy()
                        .into_owned(),
                )
            }
        }
        FfiType::Bool => {
            // SAFETY: `pointer` points to a C `bool` (u8) argument slot.
            OpValue::Bool(unsafe { pointer.cast::<u8>().read() } != 0)
        }
        FfiType::Char | FfiType::Uint8 => {
            // SAFETY: `pointer` points to an unsigned 8-bit argument slot.
            OpValue::Number(f64::from(unsafe { pointer.cast::<u8>().read() }))
        }
        FfiType::Int8 => {
            // SAFETY: `pointer` points to a signed 8-bit argument slot.
            OpValue::Number(f64::from(unsafe { pointer.cast::<i8>().read() }))
        }
        FfiType::Int16 => {
            // SAFETY: `pointer` points to a signed 16-bit argument slot.
            OpValue::Number(f64::from(unsafe { pointer.cast::<i16>().read() }))
        }
        FfiType::Uint16 => {
            // SAFETY: `pointer` points to an unsigned 16-bit argument slot.
            OpValue::Number(f64::from(unsafe { pointer.cast::<u16>().read() }))
        }
        FfiType::Int32 => {
            // SAFETY: `pointer` points to a signed 32-bit argument slot.
            OpValue::Number(f64::from(unsafe { pointer.cast::<i32>().read() }))
        }
        FfiType::Uint32 => {
            // SAFETY: `pointer` points to an unsigned 32-bit argument slot.
            OpValue::Number(f64::from(unsafe { pointer.cast::<u32>().read() }))
        }
        FfiType::Int64 => {
            // SAFETY: `pointer` points to a signed 64-bit argument slot.
            OpValue::BigInt(unsafe { pointer.cast::<i64>().read() }.to_string())
        }
        FfiType::Uint64 => {
            // SAFETY: `pointer` points to an unsigned 64-bit argument slot.
            OpValue::BigInt(unsafe { pointer.cast::<u64>().read() }.to_string())
        }
        FfiType::Usize => {
            // SAFETY: `pointer` points to a pointer-sized unsigned argument slot.
            OpValue::BigInt(unsafe { pointer.cast::<usize>().read() }.to_string())
        }
        FfiType::Isize => {
            // SAFETY: `pointer` points to a pointer-sized signed argument slot.
            OpValue::BigInt(unsafe { pointer.cast::<isize>().read() }.to_string())
        }
        FfiType::Float32 => {
            // SAFETY: `pointer` points to a 32-bit float argument slot.
            OpValue::Number(f64::from(unsafe { pointer.cast::<f32>().read() }))
        }
        FfiType::Float64 => {
            // SAFETY: `pointer` points to a 64-bit float argument slot.
            OpValue::Number(unsafe { pointer.cast::<f64>().read() })
        }
    }
}

unsafe fn write_callback_result(context: &CallbackContext, value: &OpValue, result: *mut c_void) {
    let integer = |value: &OpValue| -> i64 {
        match value {
            OpValue::Number(number) => *number as i64,
            OpValue::BigInt(text) => text.parse::<i64>().unwrap_or(0),
            OpValue::Bool(value) => i64::from(*value),
            _ => 0,
        }
    };
    let pointer = |value: &OpValue| -> *mut c_void {
        match value {
            OpValue::BigInt(text) => text
                .parse::<u64>()
                .map_or(ptr::null_mut(), |address| address as usize as *mut c_void),
            OpValue::Number(number) => *number as u64 as usize as *mut c_void,
            _ => ptr::null_mut(),
        }
    };
    match context.result {
        FfiType::Void => {}
        FfiType::Pointer | FfiType::Buffer | FfiType::ArrayBuffer | FfiType::Function => {
            // SAFETY: `result` points to a pointer-sized C return slot.
            unsafe { result.cast::<*mut c_void>().write(pointer(value)) };
        }
        FfiType::String => {
            let pointer = match value {
                OpValue::Text(text) => {
                    let Ok(string) = CString::new(text.as_str()) else {
                        // SAFETY: `result` points to a pointer-sized C return slot; a null
                        // pointer is written when the string contains an interior NUL.
                        unsafe { result.cast::<*mut c_char>().write(ptr::null_mut()) };
                        return;
                    };
                    let pointer = string.as_ptr().cast_mut();
                    context.strings.borrow_mut().push(string);
                    pointer
                }
                _ => ptr::null_mut(),
            };
            // SAFETY: `result` points to a pointer-sized C return slot.
            unsafe { result.cast::<*mut c_char>().write(pointer) };
        }
        FfiType::Bool => {
            // SAFETY: `result` points to a C `bool` (u8) return slot.
            unsafe {
                result
                    .cast::<u8>()
                    .write(u8::from(matches!(value, OpValue::Bool(true))));
            }
        }
        FfiType::Char | FfiType::Uint8 => {
            // SAFETY: `result` points to an unsigned 8-bit return slot.
            unsafe { result.cast::<u8>().write(integer(value) as u8) };
        }
        FfiType::Int8 => {
            // SAFETY: `result` points to a signed 8-bit return slot.
            unsafe { result.cast::<i8>().write(integer(value) as i8) };
        }
        FfiType::Int16 => {
            // SAFETY: `result` points to a signed 16-bit return slot.
            unsafe { result.cast::<i16>().write(integer(value) as i16) };
        }
        FfiType::Uint16 => {
            // SAFETY: `result` points to an unsigned 16-bit return slot.
            unsafe { result.cast::<u16>().write(integer(value) as u16) };
        }
        FfiType::Int32 => {
            // SAFETY: `result` points to a signed 32-bit return slot.
            unsafe { result.cast::<i32>().write(integer(value) as i32) };
        }
        FfiType::Uint32 => {
            // SAFETY: `result` points to an unsigned 32-bit return slot.
            unsafe { result.cast::<u32>().write(integer(value) as u32) };
        }
        FfiType::Int64 => {
            // SAFETY: `result` points to a signed 64-bit return slot.
            unsafe { result.cast::<i64>().write(integer(value)) };
        }
        FfiType::Uint64 => {
            // SAFETY: `result` points to an unsigned 64-bit return slot.
            unsafe { result.cast::<u64>().write(integer(value) as u64) };
        }
        FfiType::Usize => {
            // SAFETY: `result` points to a pointer-sized unsigned return slot.
            unsafe { result.cast::<usize>().write(integer(value) as usize) };
        }
        FfiType::Isize => {
            // SAFETY: `result` points to a pointer-sized signed return slot.
            unsafe { result.cast::<isize>().write(integer(value) as isize) };
        }
        FfiType::Float32 => {
            let number = match value {
                OpValue::Number(number) => *number as f32,
                _ => 0.0,
            };
            // SAFETY: `result` points to a 32-bit float return slot.
            unsafe { result.cast::<f32>().write(number) };
        }
        FfiType::Float64 => {
            let number = match value {
                OpValue::Number(number) => *number,
                _ => 0.0,
            };
            // SAFETY: `result` points to a 64-bit float return slot.
            unsafe { result.cast::<f64>().write(number) };
        }
    }
}
