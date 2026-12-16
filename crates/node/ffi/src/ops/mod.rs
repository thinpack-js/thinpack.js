use std::cell::RefCell;
use std::rc::Rc;

use libffi::middle::Cif;
use libloading::Library;
use rustc_hash::FxHashMap;
use thinpack_engine::{OpState, OpValue};
use thinpack_ops::{JsErrorBox, OpDecl, op2};

mod call;
mod callback;
mod types;

use call::{PreparedCall, invoke_function};
use callback::{CallbackEntry, op_ffi_close_callback, op_ffi_create_callback};
use types::{FfiDefinition, FfiType, parse_signature};

struct FfiFunction {
    _library: Rc<Library>,
    address: usize,
    cif: Cif,
    parameters: Vec<FfiType>,
    result: FfiType,
}

struct LibraryEntry {
    _library: Rc<Library>,
    function_handles: Vec<u32>,
}

#[derive(Default)]
pub(crate) struct FfiState {
    next_library: u32,
    libraries: FxHashMap<u32, LibraryEntry>,
    functions: Vec<Option<Rc<FfiFunction>>>,
    callbacks: FxHashMap<u64, Rc<CallbackEntry>>,
}

impl FfiState {
    fn get_function(&self, handle: u32) -> Option<Rc<FfiFunction>> {
        self.functions.get(handle as usize)?.as_ref().map(Rc::clone)
    }

    fn close_library(&mut self, library: u32) {
        if let Some(entry) = self.libraries.remove(&library) {
            for handle in entry.function_handles {
                if let Some(slot) = self.functions.get_mut(handle as usize) {
                    *slot = None;
                }
            }
        }
    }
}

pub(crate) const OPS: &[OpDecl] = &[
    op_ffi_dlopen(),
    op_ffi_call(),
    op_ffi_close(),
    op_ffi_read_memory(),
    op_ffi_create_callback(),
    op_ffi_close_callback(),
];

#[op2(nofast)]
fn op_ffi_dlopen(
    state: &mut OpState,
    #[string] path: &str,
    #[serde] definitions: Vec<(String, FfiDefinition)>,
) -> Result<OpValue, JsErrorBox> {
    // SAFETY: loading a shared library is inherently unsafe; the library stays
    // loaded for the lifetime of the state entry and any in-flight FFI calls.
    let library = Rc::new(unsafe { Library::new(path) }.map_err(|error| {
        JsErrorBox::generic(format!("failed to open FFI library `{path}`: {error}"))
    })?);
    let mut resolved = Vec::with_capacity(definitions.len());
    for (name, definition) in definitions {
        let (parameters, result, cif) = parse_signature(definition)?;
        // SAFETY: the symbol lookup borrows `library` only for the duration of
        // the lookup, and `Rc<Library>` keeps it alive as long as the function exists.
        let symbol =
            unsafe { library.get::<unsafe extern "C" fn()>(name.as_bytes()) }.map_err(|error| {
                JsErrorBox::generic(format!("failed to resolve FFI symbol `{name}`: {error}"))
            })?;
        let address = *symbol as usize;
        resolved.push(Rc::new(FfiFunction {
            _library: Rc::clone(&library),
            address,
            cif,
            parameters,
            result,
        }));
    }

    let ffi_state = state.borrow_mut::<FfiState>();
    let base = u32::try_from(ffi_state.functions.len())
        .map_err(|_| JsErrorBox::range_error("FFI function handle table exhausted"))?;
    let mut handles = Vec::with_capacity(resolved.len());
    let mut js_handles = Vec::with_capacity(resolved.len());
    for (offset, function) in resolved.into_iter().enumerate() {
        let offset = u32::try_from(offset)
            .map_err(|_| JsErrorBox::range_error("FFI function handle table exhausted"))?;
        let handle = base
            .checked_add(offset)
            .ok_or_else(|| JsErrorBox::range_error("FFI function handle table exhausted"))?;
        ffi_state.functions.push(Some(function));
        handles.push(handle);
        js_handles.push(OpValue::Number(f64::from(handle)));
    }
    ffi_state.next_library += 1;
    let id = ffi_state.next_library;
    ffi_state.libraries.insert(
        id,
        LibraryEntry {
            _library: library,
            function_handles: handles,
        },
    );
    Ok(OpValue::Array(vec![
        OpValue::Number(f64::from(id)),
        OpValue::Array(js_handles),
    ]))
}

#[op2(nofast)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "op2 shared OpState and OpValue parameters must be owned by value"
)]
fn op_ffi_call(
    state: Rc<RefCell<OpState>>,
    #[smi] handle: u32,
    arguments: OpValue,
) -> Result<OpValue, JsErrorBox> {
    let values = match &arguments {
        OpValue::Array(items) => items.as_slice(),
        _ => return Err(JsErrorBox::type_error("expected an argument array")),
    };
    // Clone the `Rc<FfiFunction>` and drop the `OpState` borrow before calling
    // into foreign code so re-entrant JS callbacks can safely invoke ops.
    let function = {
        state
            .borrow()
            .borrow::<FfiState>()
            .get_function(handle)
            .ok_or_else(|| JsErrorBox::generic("FFI library is closed"))?
    };
    let prepared = PreparedCall::new(&function.parameters, values)?;
    let ffi_args = prepared.ffi_args();
    Ok(invoke_function(&function, &ffi_args))
}

#[op2(fast)]
fn op_ffi_close(state: &mut OpState, #[smi] library: u32) {
    state.borrow_mut::<FfiState>().close_library(library);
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
    #[expect(
        clippy::cast_possible_truncation,
        reason = "pointer address is truncated to target pointer width on 32-bit platforms"
    )]
    let address = pointer as usize as *const u8;
    // SAFETY: the caller explicitly requests reading `length` bytes from a native
    // address; null was rejected above and the memory is copied immediately.
    let bytes = unsafe { std::slice::from_raw_parts(address, length) };
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn function_handle_table_invalidates_on_library_close() {
        let mut state = FfiState::default();
        assert!(state.get_function(0).is_none());
        state.close_library(99);
        assert!(state.libraries.is_empty());
        assert!(state.functions.is_empty());
    }
}
