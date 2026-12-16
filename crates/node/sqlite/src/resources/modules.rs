use std::ffi::{CString, c_char, c_int, c_void};

use rusqlite::ffi;
use thinpack_engine::{OpState, OpValue};
use thinpack_ops::{JsErrorBox, op2};

use super::Resources;
use crate::callbacks::{self, OwnedCallback};
use crate::errors::{connection_error, error};

static MODULE: ffi::sqlite3_module = ffi::sqlite3_module {
    iVersion: 1,
    xCreate: Some(x_create),
    xConnect: Some(x_connect),
    xBestIndex: Some(x_best_index),
    xDisconnect: Some(x_disconnect),
    xDestroy: Some(x_destroy),
    xOpen: Some(x_open),
    xClose: Some(x_close),
    xFilter: Some(x_filter),
    xNext: Some(x_next),
    xEof: Some(x_eof),
    xColumn: Some(x_column),
    xRowid: Some(x_rowid),
    xUpdate: Some(x_update),
    xBegin: None,
    xSync: None,
    xCommit: None,
    xRollback: None,
    xFindFunction: None,
    xRename: Some(x_rename),
    xSavepoint: None,
    xRelease: None,
    xRollbackTo: None,
    xShadowName: None,
    xIntegrity: None,
};

struct Registration {
    rows: OwnedCallback,
    declaration: CString,
}

#[repr(C)]
struct VTab {
    base: ffi::sqlite3_vtab,
    registration: *const Registration,
}

#[repr(C)]
struct Cursor {
    base: ffi::sqlite3_vtab_cursor,
    rows: Option<Vec<OpValue>>,
    index: i64,
    count: i64,
}

unsafe extern "C" fn x_connect(
    db: *mut ffi::sqlite3,
    aux: *mut c_void,
    _argc: c_int,
    _argv: *const *const c_char,
    out: *mut *mut ffi::sqlite3_vtab,
    _error: *mut *mut c_char,
) -> c_int {
    let registration = aux.cast::<Registration>();
    // SAFETY: `aux` is the `Registration` pointer handed to
    // `sqlite3_create_module_v2`, which outlives every virtual table of the module.
    let schema = unsafe { &*registration }.declaration.as_ptr();
    // SAFETY: `db` is the connection SQLite is creating the table on, and `schema`
    // is a NUL-terminated declaration owned by the registration.
    let rc = unsafe { ffi::sqlite3_declare_vtab(db, schema) };
    if rc != ffi::SQLITE_OK {
        return rc;
    }
    let vtab = Box::new(VTab {
        // SAFETY: the all-zero `sqlite3_vtab` is SQLite's documented initial state
        // for a new virtual table; every field is a pointer or an integer.
        base: unsafe { std::mem::zeroed() },
        registration,
    });
    // SAFETY: `out` is the out-parameter SQLite passed for the new virtual table,
    // and the box is released by `x_disconnect`.
    unsafe { *out = Box::into_raw(vtab).cast::<ffi::sqlite3_vtab>() };
    ffi::SQLITE_OK
}

unsafe extern "C" fn x_create(
    db: *mut ffi::sqlite3,
    aux: *mut c_void,
    arg_count: c_int,
    arg_values: *const *const c_char,
    out: *mut *mut ffi::sqlite3_vtab,
    error: *mut *mut c_char,
) -> c_int {
    // SAFETY: `x_create` has the same contract as `x_connect`, which it forwards
    // to unchanged.
    unsafe { x_connect(db, aux, arg_count, arg_values, out, error) }
}

unsafe extern "C" fn x_best_index(
    _vtab: *mut ffi::sqlite3_vtab,
    index: *mut ffi::sqlite3_index_info,
) -> c_int {
    // SAFETY: `index` is the planner-provided info struct for this call only.
    let info = unsafe { &mut *index };
    info.estimatedCost = 1.0;
    info.estimatedRows = 100;
    ffi::SQLITE_OK
}

unsafe extern "C" fn x_disconnect(vtab: *mut ffi::sqlite3_vtab) -> c_int {
    // SAFETY: `vtab` was allocated by `x_connect` and SQLite calls this once per
    // virtual table.
    drop(unsafe { Box::from_raw(vtab.cast::<VTab>()) });
    ffi::SQLITE_OK
}

unsafe extern "C" fn x_destroy(vtab: *mut ffi::sqlite3_vtab) -> c_int {
    // SAFETY: same ownership contract as `x_disconnect`, which frees the box.
    unsafe { x_disconnect(vtab) }
}

unsafe extern "C" fn x_open(
    vtab: *mut ffi::sqlite3_vtab,
    out: *mut *mut ffi::sqlite3_vtab_cursor,
) -> c_int {
    let cursor = Box::new(Cursor {
        base: ffi::sqlite3_vtab_cursor { pVtab: vtab },
        rows: None,
        index: 0,
        count: 0,
    });
    // SAFETY: `out` is the out-parameter SQLite passed for the new cursor, and the
    // box is released by `x_close`.
    unsafe { *out = Box::into_raw(cursor).cast::<ffi::sqlite3_vtab_cursor>() };
    ffi::SQLITE_OK
}

unsafe extern "C" fn x_close(pointer: *mut ffi::sqlite3_vtab_cursor) -> c_int {
    // SAFETY: `pointer` was allocated by `x_open` and SQLite calls this once per
    // cursor.
    drop(unsafe { Box::from_raw(pointer.cast::<Cursor>()) });
    ffi::SQLITE_OK
}

unsafe extern "C" fn x_filter(
    pointer: *mut ffi::sqlite3_vtab_cursor,
    _idx_num: c_int,
    _idx_str: *const c_char,
    _argc: c_int,
    _argv: *mut *mut ffi::sqlite3_value,
) -> c_int {
    // SAFETY: `pointer` is the live cursor SQLite opened for this scan.
    let cursor = unsafe { &mut *pointer.cast::<Cursor>() };
    // SAFETY: `cursor.base.pVtab` points at the `VTab` whose `registration` field
    // owns the `rows` callback for as long as the table exists.
    let registration = unsafe { &*(*cursor.base.pVtab.cast::<VTab>()).registration };
    let outcome = callbacks::with_frame(|state| {
        let returned = callbacks::invoke(state, registration.rows.id(), &[])?;
        let OpValue::Array(rows) = returned else {
            return None;
        };
        cursor.count = i64::try_from(rows.len()).ok()?;
        cursor.index = 0;
        cursor.rows = Some(rows);
        Some(())
    });
    if outcome == Some(Some(())) {
        ffi::SQLITE_OK
    } else {
        ffi::SQLITE_ERROR
    }
}

unsafe extern "C" fn x_next(pointer: *mut ffi::sqlite3_vtab_cursor) -> c_int {
    // SAFETY: `pointer` is the live cursor SQLite is stepping.
    unsafe { (*pointer.cast::<Cursor>()).index += 1 };
    ffi::SQLITE_OK
}

unsafe extern "C" fn x_eof(pointer: *mut ffi::sqlite3_vtab_cursor) -> c_int {
    // SAFETY: `pointer` is the live cursor SQLite is stepping.
    let cursor = unsafe { &*pointer.cast::<Cursor>() };
    i32::from(cursor.index >= cursor.count)
}

unsafe extern "C" fn x_column(
    pointer: *mut ffi::sqlite3_vtab_cursor,
    context: *mut ffi::sqlite3_context,
    column: c_int,
) -> c_int {
    // SAFETY: `pointer` is the live cursor SQLite is reading from.
    let cursor = unsafe { &*pointer.cast::<Cursor>() };
    let Some(rows) = cursor.rows.as_ref() else {
        return ffi::SQLITE_ERROR;
    };
    let Some(row) = usize::try_from(cursor.index)
        .ok()
        .and_then(|index| rows.get(index))
    else {
        return ffi::SQLITE_ERROR;
    };
    let OpValue::Array(values) = row else {
        return ffi::SQLITE_ERROR;
    };
    let Some(col) = usize::try_from(column).ok() else {
        return ffi::SQLITE_ERROR;
    };
    let value = values.get(col).unwrap_or(&OpValue::Null);
    callbacks::to_sqlite(context, value);
    ffi::SQLITE_OK
}

unsafe extern "C" fn x_rowid(
    pointer: *mut ffi::sqlite3_vtab_cursor,
    rowid: *mut ffi::sqlite3_int64,
) -> c_int {
    // SAFETY: `pointer` is the live cursor SQLite is stepping and `rowid` is the
    // out-parameter for this call.
    unsafe { *rowid = (*pointer.cast::<Cursor>()).index + 1 };
    ffi::SQLITE_OK
}

const unsafe extern "C" fn x_update(
    _vtab: *mut ffi::sqlite3_vtab,
    _argc: c_int,
    _argv: *mut *mut ffi::sqlite3_value,
    _rowid: *mut ffi::sqlite3_int64,
) -> c_int {
    ffi::SQLITE_READONLY
}

const unsafe extern "C" fn x_rename(_vtab: *mut ffi::sqlite3_vtab, _name: *const c_char) -> c_int {
    ffi::SQLITE_OK
}

unsafe extern "C" fn destroy_registration(data: *mut c_void) {
    // SAFETY: `data` is the `Registration` leaked by `op_sqlite_create_module`
    // and SQLite calls this destructor exactly once (including on failure,
    // overwrite, and connection close).
    drop(unsafe { Box::from_raw(data.cast::<Registration>()) });
}

#[op2(nofast)]
pub(super) fn op_sqlite_create_module(
    state: &OpState,
    #[smi] id: u32,
    #[string] name: &str,
    #[string] declaration: &str,
    #[smi] rows: u32,
) -> Result<(), JsErrorBox> {
    let rows = OwnedCallback::new(state, rows);
    let connection = state.borrow::<Resources>().connection(id)?;
    let name = CString::new(name).map_err(|_| {
        error(
            "ERR_INVALID_ARG_VALUE",
            "The module name contains a null byte.",
        )
    })?;
    let declaration = CString::new(declaration).map_err(|_| {
        error(
            "ERR_INVALID_ARG_VALUE",
            "The module declaration contains a null byte.",
        )
    })?;
    let registration = Box::new(Registration { rows, declaration });
    let pointer = Box::into_raw(registration).cast::<c_void>();
    let conn = connection.borrow();
    // SAFETY: `conn` is live, `name` is NUL-terminated, `MODULE` is `'static`,
    // and SQLite unconditionally calls `destroy_registration(pointer)` on
    // failure, overwrite, and connection close.
    let rc = unsafe {
        ffi::sqlite3_create_module_v2(
            conn.handle(),
            name.as_ptr(),
            &raw const MODULE,
            pointer,
            Some(destroy_registration),
        )
    };
    if rc != ffi::SQLITE_OK {
        return Err(connection_error(&conn));
    }
    Ok(())
}
