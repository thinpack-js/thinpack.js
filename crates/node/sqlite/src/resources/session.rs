use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::rc::Rc;

use rusqlite::ffi;
use thinpack_engine::{CallbackId, OpState, OpValue};
use thinpack_ops::{JsErrorBox, op2};

use super::{Resources, Session};
use crate::callbacks;
use crate::errors::{connection_error, error};

#[op2]
pub(super) fn op_sqlite_session_create(
    state: &mut OpState,
    #[smi] database: u32,
    #[string] database_name: &str,
    #[string] table: Option<&str>,
) -> Result<u32, JsErrorBox> {
    let connection = state.borrow::<Resources>().connection(database)?;
    let database_name = CString::new(database_name).map_err(|_| {
        error(
            "ERR_INVALID_ARG_VALUE",
            "The database name contains a null byte.",
        )
    })?;
    let table = table
        .map(|table| {
            CString::new(table).map_err(|_| {
                error(
                    "ERR_INVALID_ARG_VALUE",
                    "The table name contains a null byte.",
                )
            })
        })
        .transpose()?;
    let raw = {
        let conn = connection.borrow();
        let mut raw = ptr::null_mut();
        // SAFETY: the connection is alive and `database_name` is NUL-terminated; the
        // returned session handle is owned by us and deleted by `Session::drop`.
        let rc = unsafe {
            ffi::sqlite3session_create(conn.handle(), database_name.as_ptr(), &raw mut raw)
        };
        if rc != ffi::SQLITE_OK {
            return Err(connection_error(&conn));
        }
        // SAFETY: `raw` is the session handle created above, and the table name is
        // NUL-terminated or null.
        let rc = unsafe {
            ffi::sqlite3session_attach(
                raw,
                table.as_ref().map_or(ptr::null(), |table| table.as_ptr()),
            )
        };
        if rc != ffi::SQLITE_OK {
            // SAFETY: the session was created above and is not registered anywhere
            // yet, so this is the only owner.
            unsafe { ffi::sqlite3session_delete(raw) };
            return Err(connection_error(&conn));
        }
        raw
    };

    Ok(state
        .borrow_mut::<Resources>()
        .add_session(Session { connection, raw }))
}

#[op2]
#[buffer]
pub(super) fn op_sqlite_session_changeset(
    state: &OpState,
    #[smi] id: u32,
    patchset: bool,
) -> Result<Box<[u8]>, JsErrorBox> {
    let resources = state.borrow::<Resources>();
    let session = resources
        .sessions
        .get(&id)
        .ok_or_else(|| error("ERR_INVALID_STATE", "session is not open"))?;
    let mut length: c_int = 0;
    let mut bytes: *mut c_void = ptr::null_mut();
    // SAFETY: `session.raw` is the live session handle; SQLite writes a buffer of
    // `length` bytes that is freed below.
    let rc = unsafe {
        if patchset {
            ffi::sqlite3session_patchset(session.raw, &raw mut length, &raw mut bytes)
        } else {
            ffi::sqlite3session_changeset(session.raw, &raw mut length, &raw mut bytes)
        }
    };
    if rc != ffi::SQLITE_OK {
        return Err(connection_error(&session.connection.borrow()));
    }
    let changeset = callbacks::slice(bytes.cast::<u8>(), length).to_vec();
    // SAFETY: `bytes` is the buffer SQLite allocated for this changeset and it has
    // been copied out; it is freed exactly once here.
    unsafe { ffi::sqlite3_free(bytes) };
    Ok(changeset.into_boxed_slice())
}

#[op2(fast)]
pub(super) fn op_sqlite_session_close(
    state: &mut OpState,
    #[smi] id: u32,
) -> Result<(), JsErrorBox> {
    if state
        .borrow_mut::<Resources>()
        .sessions
        .remove(&id)
        .is_none()
    {
        return Err(error("ERR_INVALID_STATE", "session is not open"));
    }
    Ok(())
}

#[op2(nofast)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "op2 shared OpState parameter must be owned by value"
)]
pub(super) fn op_sqlite_apply_changeset(
    state: Rc<RefCell<OpState>>,
    #[smi] database: u32,
    #[buffer] changeset: &[u8],
    filter: Option<u32>,
    conflict: Option<u32>,
) -> Result<bool, JsErrorBox> {
    let connection = { state.borrow().borrow::<Resources>().connection(database)? };
    let length = c_int::try_from(changeset.len())
        .map_err(|_| error("ERR_INVALID_ARG_VALUE", "The changeset is too large."))?;
    let context = ApplyContext {
        filter: filter.map(CallbackId),
        conflict: conflict.map(CallbackId),
    };
    let has_filter = context.filter.is_some();
    let context_ptr = (&raw const context).cast_mut().cast::<c_void>();
    // SAFETY: `connection` is kept alive by the local `Rc` for the whole op,
    // and releasing the `RefCell` borrow lets JS callbacks re-enter the DB.
    let handle = unsafe { connection.borrow().handle() };

    let rc = {
        let _installed = callbacks::install(&state);
        // SAFETY: `context_ptr` points at the `ApplyContext` local, which outlives
        // the synchronous apply call; SQLite only reads `changeset` despite the
        // non-const C parameter type.
        unsafe {
            ffi::sqlite3changeset_apply(
                handle,
                length,
                changeset.as_ptr().cast_mut().cast::<c_void>(),
                if has_filter { Some(filter_table) } else { None },
                Some(conflict_handler),
                context_ptr,
            )
        }
    };
    match rc {
        ffi::SQLITE_OK => callbacks::finish(&state, None).map(|()| true),
        ffi::SQLITE_ABORT | ffi::SQLITE_CONSTRAINT => {
            callbacks::finish(&state, None).map(|()| false)
        }
        _ => {
            callbacks::finish(&state, Some(connection_error(&connection.borrow()))).map(|()| false)
        }
    }
}

struct ApplyContext {
    filter: Option<CallbackId>,
    conflict: Option<CallbackId>,
}

unsafe extern "C" fn filter_table(context: *mut c_void, table: *const c_char) -> c_int {
    // SAFETY: `context` is the `ApplyContext` of the in-flight
    // `sqlite3changeset_apply` call, which outlives this callback.
    let context = unsafe { &*context.cast::<ApplyContext>() };
    let Some(filter) = context.filter else {
        return 1;
    };
    // SAFETY: SQLite passes a NUL-terminated table name valid for this call.
    let table = unsafe { CStr::from_ptr(table) }
        .to_string_lossy()
        .into_owned();
    let applied = callbacks::with_frame(|state| -> Option<bool> {
        let returned = callbacks::invoke(state, filter, &[OpValue::Text(table)])?;
        Some(callbacks::is_truthy(&returned))
    });
    i32::from(matches!(applied, Some(Some(true))))
}

unsafe extern "C" fn conflict_handler(
    context: *mut c_void,
    conflict_type: c_int,
    _iterator: *mut ffi::sqlite3_changeset_iter,
) -> c_int {
    // SAFETY: `context` is the `ApplyContext` of the in-flight
    // `sqlite3changeset_apply` call, which outlives this callback.
    let context = unsafe { &*context.cast::<ApplyContext>() };
    let Some(function) = context.conflict else {
        return ffi::SQLITE_CHANGESET_ABORT;
    };
    let outcome = callbacks::with_frame(|state| {
        callbacks::invoke(
            state,
            function,
            &[OpValue::Number(f64::from(conflict_type))],
        )
        .and_then(|value| callbacks::int32_value(&value))
    });
    outcome.flatten().unwrap_or(ffi::SQLITE_CHANGESET_ABORT)
}
