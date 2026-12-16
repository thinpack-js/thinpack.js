use std::cell::RefCell;
use std::ffi::{CString, c_int, c_void};
use std::ptr;
use std::rc::Rc;

use rusqlite::ffi;
use thinpack_engine::{CallbackId, OpState, OpValue};
use thinpack_ops::{JsErrorBox, op2};

use super::Resources;
use crate::callbacks::{self, OwnedCallback};
use crate::errors::{connection_error, error};

const SCALAR: u32 = 0;

/// Bytes `sqlite3_aggregate_context` reserves per group: the pointer to the
/// boxed [`Group`].
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "a pointer is never wider than a c_int on a supported target"
)]
const GROUP_SLOT: c_int = std::mem::size_of::<*mut Group>() as c_int;

struct Scalar {
    function: OwnedCallback,
    big_int: bool,
}

enum Start {
    Value(OpValue),
    Callback(OwnedCallback),
}

enum StartInput {
    Value(OpValue),
    Callback(CallbackId),
}

impl Start {
    fn snapshot(&self) -> StartInput {
        match self {
            Self::Value(value) => StartInput::Value(value.clone()),
            Self::Callback(callback) => StartInput::Callback(callback.id()),
        }
    }
}

struct Aggregate {
    start: Start,
    step: OwnedCallback,
    result: Option<OwnedCallback>,
    inverse: Option<OwnedCallback>,
    big_int: bool,
}

#[derive(Default)]
struct Group {
    accumulator: Option<OpValue>,
    failed: bool,
}

unsafe extern "C" fn destroy<T>(data: *mut c_void) {
    // SAFETY: `data` is a `Box<T>` leaked by `Box::into_raw` in this module and
    // SQLite calls this destructor exactly once per registration (including on
    // registration failure, overwrite, and connection close).
    drop(unsafe { Box::from_raw(data.cast::<T>()) });
}

unsafe extern "C" fn scalar_call(
    context: *mut ffi::sqlite3_context,
    count: c_int,
    args: *mut *mut ffi::sqlite3_value,
) {
    let (function, big_int) = {
        // SAFETY: `context` is the function context of this call, and
        // `sqlite3_user_data` yields the `Scalar` registered for it. Copy its
        // fields before entering JS so overwriting the function re-entrantly
        // cannot invalidate a live `&Scalar` reference.
        let scalar = unsafe { &*(ffi::sqlite3_user_data(context) as *const Scalar) };
        (scalar.function.id(), scalar.big_int)
    };
    #[expect(
        clippy::cast_sign_loss,
        reason = "SQLite never passes a negative argument count"
    )]
    let count = count as usize;
    let outcome = callbacks::with_frame(|state| -> Result<(), ()> {
        let mut arguments = Vec::with_capacity(count);
        for index in 0..count {
            // SAFETY: SQLite passes exactly `count` argument pointers.
            let value = unsafe { *args.add(index) };
            arguments.push(callbacks::to_op_value(state, value, big_int).ok_or(())?);
        }
        let returned = callbacks::invoke(state, function, &arguments).ok_or(())?;
        callbacks::to_sqlite(context, &returned);
        Ok(())
    });
    match outcome {
        Some(Ok(())) => {}
        Some(Err(())) => callbacks::result_error(context, "the JavaScript function failed"),
        None => callbacks::result_error(
            context,
            "the JavaScript function cannot be invoked outside a statement",
        ),
    }
}

unsafe fn group(context: *mut ffi::sqlite3_context) -> Option<&'static mut Group> {
    // SAFETY: SQLite hands out a zero-initialized `GROUP_SLOT`-byte slot per
    // aggregate group that lives until the final call.
    let slot = unsafe { ffi::sqlite3_aggregate_context(context, GROUP_SLOT) };
    if slot.is_null() {
        return None;
    }
    let slot = slot.cast::<*mut Group>();
    // SAFETY: the slot is zeroed on first use and only written through this
    // module, so reading the stored pointer is sound.
    if unsafe { (*slot).is_null() } {
        // SAFETY: the slot belongs to the current group and is not yet populated.
        unsafe { *slot = Box::into_raw(Box::new(Group::default())) };
    }
    // SAFETY: the box leaked just above (or by an earlier step) is still owned by
    // the slot, which `take_group` clears only at the final call.
    let group = unsafe { &mut **slot };
    Some(group)
}

unsafe fn peek_group(context: *mut ffi::sqlite3_context) -> Option<&'static mut Group> {
    // SAFETY: same aggregate slot as `group`, but read before it was ever written.
    let slot = unsafe { ffi::sqlite3_aggregate_context(context, GROUP_SLOT) };
    if slot.is_null() {
        return None;
    }
    // SAFETY: `slot` holds a single pointer written by `group`.
    let pointer = unsafe { *slot.cast::<*mut Group>() };
    if pointer.is_null() {
        return None;
    }
    // SAFETY: a non-null pointer in the slot is a live box owned by the slot.
    let group = unsafe { &mut *pointer };
    Some(group)
}

unsafe fn take_group(context: *mut ffi::sqlite3_context) -> Option<Box<Group>> {
    // SAFETY: same aggregate slot as `group`; the final call runs once per group.
    let slot = unsafe { ffi::sqlite3_aggregate_context(context, GROUP_SLOT) };
    if slot.is_null() {
        return None;
    }
    let slot = slot.cast::<*mut Group>();
    // SAFETY: `slot` holds a single pointer written by `group`.
    let pointer = unsafe { std::mem::replace(&mut *slot, ptr::null_mut()) };
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the pointer was cleared from the slot just above, so this takes the
    // only remaining owner of the box.
    let group = unsafe { Box::from_raw(pointer) };
    Some(group)
}

fn start_accumulator(state: &Rc<RefCell<OpState>>, start: StartInput) -> Option<OpValue> {
    match start {
        StartInput::Callback(callback) => callbacks::invoke(state, callback, &[]),
        StartInput::Value(value) => Some(value),
    }
}

unsafe fn accumulate(
    context: *mut ffi::sqlite3_context,
    count: c_int,
    args: *mut *mut ffi::sqlite3_value,
    inverse: bool,
) -> Result<(), ()> {
    // SAFETY: the step callback always runs with an aggregate slot available.
    let group = unsafe { group(context) }.ok_or(())?;
    if group.failed {
        return Ok(());
    }
    let (function, big_int, start) = {
        // SAFETY: `context` is the function context of this step, and
        // `sqlite3_user_data` yields the `Aggregate` registered for it. Copy
        // out all needed fields before re-entering JS so overwriting the
        // function inside a callback cannot invalidate a live `&Aggregate`.
        let aggregate = unsafe { &*(ffi::sqlite3_user_data(context) as *const Aggregate) };
        let function = match (inverse, &aggregate.inverse) {
            (true, Some(inverse)) => inverse.id(),
            (true, None) => return Ok(()),
            (false, _) => aggregate.step.id(),
        };
        let start = group
            .accumulator
            .is_none()
            .then(|| aggregate.start.snapshot());
        (function, aggregate.big_int, start)
    };
    #[expect(
        clippy::cast_sign_loss,
        reason = "SQLite never passes a negative argument count"
    )]
    let count = count as usize;
    let outcome = callbacks::with_frame(|state| -> Result<(), ()> {
        let accumulator = if let Some(accumulator) = &group.accumulator {
            accumulator.clone()
        } else {
            start_accumulator(state, start.ok_or(())?).ok_or(())?
        };
        let mut arguments = Vec::with_capacity(count + 1);
        arguments.push(accumulator);
        for index in 0..count {
            // SAFETY: SQLite passes exactly `count` argument pointers.
            let value = unsafe { *args.add(index) };
            arguments.push(callbacks::to_op_value(state, value, big_int).ok_or(())?);
        }
        let returned = callbacks::invoke(state, function, &arguments).ok_or(())?;
        group.accumulator = Some(returned);
        Ok(())
    });
    if outcome != Some(Ok(())) {
        group.failed = true;
        callbacks::result_error(context, "the JavaScript aggregate function failed");
        return Err(());
    }
    Ok(())
}

unsafe fn snapshot_emit_inputs(
    context: *mut ffi::sqlite3_context,
    need_start: bool,
) -> (Option<StartInput>, Option<CallbackId>) {
    // SAFETY: `context` is the function context of this callback, and
    // `sqlite3_user_data` yields the registered `Aggregate`. Copy out the
    // needed fields before any JS re-entry so overwriting the function cannot
    // invalidate a live `&Aggregate` reference.
    let aggregate = unsafe { &*(ffi::sqlite3_user_data(context) as *const Aggregate) };
    let start = need_start.then(|| aggregate.start.snapshot());
    let result = aggregate.result.as_ref().map(OwnedCallback::id);
    (start, result)
}

fn emit(
    context: *mut ffi::sqlite3_context,
    start: Option<StartInput>,
    result: Option<CallbackId>,
    group: Option<&mut Group>,
    consume: bool,
) {
    let outcome = callbacks::with_frame(|state| -> Result<(), ()> {
        let accumulator = if let Some(accumulator) =
            group.as_ref().and_then(|group| group.accumulator.as_ref())
        {
            accumulator.clone()
        } else {
            start_accumulator(state, start.ok_or(())?).ok_or(())?
        };
        let value = match result {
            Some(result) => callbacks::invoke(state, result, &[accumulator]).ok_or(())?,
            None => accumulator,
        };
        callbacks::to_sqlite(context, &value);
        Ok(())
    });
    if outcome != Some(Ok(())) {
        callbacks::result_error(context, "the JavaScript aggregate function failed");
    }
    if consume && let Some(group) = group {
        group.accumulator = None;
    }
}

unsafe extern "C" fn aggregate_step(
    context: *mut ffi::sqlite3_context,
    count: c_int,
    args: *mut *mut ffi::sqlite3_value,
) {
    // SAFETY: forwarded from the step callback: `context`, `count` and `args` come
    // from SQLite for this call.
    let _ = unsafe { accumulate(context, count, args, false) };
}

unsafe extern "C" fn aggregate_inverse(
    context: *mut ffi::sqlite3_context,
    count: c_int,
    args: *mut *mut ffi::sqlite3_value,
) {
    // SAFETY: forwarded from the inverse callback: `context`, `count` and `args`
    // come from SQLite for this call.
    let _ = unsafe { accumulate(context, count, args, true) };
}

unsafe extern "C" fn aggregate_final(context: *mut ffi::sqlite3_context) {
    // SAFETY: the final callback owns the group state and takes it exactly once.
    let mut group = unsafe { take_group(context) };
    let failed = group.as_ref().is_some_and(|group| group.failed);
    if !failed {
        let need_start = group
            .as_ref()
            .is_none_or(|group| group.accumulator.is_none());
        // SAFETY: `context` is the live SQLite callback context for this final call.
        let (start, result) = unsafe { snapshot_emit_inputs(context, need_start) };
        emit(context, start, result, group.as_deref_mut(), true);
    }
    drop(group);
}

unsafe extern "C" fn aggregate_value(context: *mut ffi::sqlite3_context) {
    // SAFETY: the value callback only reads the group state; the final callback
    // frees it afterwards.
    let group = unsafe { peek_group(context) };
    let failed = group.as_ref().is_some_and(|group| group.failed);
    if !failed {
        let need_start = group
            .as_ref()
            .is_none_or(|group| group.accumulator.is_none());
        // SAFETY: `context` is the live SQLite callback context for this value call.
        let (start, result) = unsafe { snapshot_emit_inputs(context, need_start) };
        emit(context, start, result, group, false);
    }
}

const fn flags_of(deterministic: bool, direct_only: bool) -> c_int {
    let mut flags = ffi::SQLITE_UTF8;
    if deterministic {
        flags |= ffi::SQLITE_DETERMINISTIC;
    }
    if direct_only {
        flags |= ffi::SQLITE_DIRECTONLY;
    }
    flags
}

#[op2(nofast)]
#[expect(
    clippy::too_many_arguments,
    reason = "op arity and order are fixed by the `node:sqlite` JavaScript API"
)]
pub(super) fn op_sqlite_create_function(
    state: &OpState,
    #[smi] database: u32,
    #[string] name: &str,
    #[smi] arguments: i32,
    #[smi] kind: u32,
    deterministic: bool,
    direct_only: bool,
    big_int: bool,
    #[smi] callback: u32,
    #[smi] result: u32,
    #[smi] inverse: u32,
    start: OpValue,
    start_callback: Option<u32>,
) -> Result<(), JsErrorBox> {
    let callback = OwnedCallback::new(state, callback);
    let result = OwnedCallback::optional(state, result);
    let inverse = OwnedCallback::optional(state, inverse);
    let start_callback = start_callback.map(|id| OwnedCallback::new(state, id));

    let name = CString::new(name).map_err(|_| {
        error(
            "ERR_INVALID_ARG_VALUE",
            "The function name contains a null byte.",
        )
    })?;
    let connection = state.borrow::<Resources>().connection(database)?;
    let conn = connection.borrow();
    // SAFETY: the connection is alive for the whole op.
    let handle = unsafe { conn.handle() };
    let flags = flags_of(deterministic, direct_only);

    let registered = if kind == SCALAR {
        let state = Box::new(Scalar {
            function: callback,
            big_int,
        });
        let pointer = Box::into_raw(state).cast::<c_void>();
        // SAFETY: `handle` is live and `name` is NUL-terminated. SQLite unconditionally
        // invokes `destroy::<Scalar>(pointer)` on failure, overwrite, and connection close.
        unsafe {
            ffi::sqlite3_create_function_v2(
                handle,
                name.as_ptr(),
                arguments,
                flags,
                pointer,
                Some(scalar_call),
                None,
                None,
                Some(destroy::<Scalar>),
            )
        }
    } else {
        let start = start_callback.map_or_else(|| Start::Value(start), Start::Callback);
        let window = inverse.is_some();
        let state = Box::new(Aggregate {
            start,
            step: callback,
            result,
            inverse,
            big_int,
        });
        let pointer = Box::into_raw(state).cast::<c_void>();
        if window {
            // SAFETY: `handle` is live and `name` is NUL-terminated. SQLite unconditionally
            // invokes `destroy::<Aggregate>(pointer)` on failure, overwrite, and connection close.
            unsafe {
                ffi::sqlite3_create_window_function(
                    handle,
                    name.as_ptr(),
                    arguments,
                    flags,
                    pointer,
                    Some(aggregate_step),
                    Some(aggregate_final),
                    Some(aggregate_value),
                    Some(aggregate_inverse),
                    Some(destroy::<Aggregate>),
                )
            }
        } else {
            // SAFETY: same ownership contract as `sqlite3_create_window_function`.
            unsafe {
                ffi::sqlite3_create_function_v2(
                    handle,
                    name.as_ptr(),
                    arguments,
                    flags,
                    pointer,
                    None,
                    Some(aggregate_step),
                    Some(aggregate_final),
                    Some(destroy::<Aggregate>),
                )
            }
        }
    };

    if registered == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(connection_error(&conn))
    }
}
