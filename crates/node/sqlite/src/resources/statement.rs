use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::rc::Rc;

use rusqlite::ffi;
use thinpack_engine::{OpState, OpValue};
use thinpack_ops::{JsErrorBox, op2};

use super::{PreparedStatement, Resources};
use crate::callbacks;
use crate::errors::{check, connection_error, error};

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Clears `PreparedStatement::busy` on drop so panics or early returns never
/// leave a statement permanently locked.
struct BusyGuard<'a> {
    state: &'a Rc<RefCell<OpState>>,
    id: u32,
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        if let Some(statement) = self
            .state
            .borrow_mut()
            .borrow_mut::<Resources>()
            .statements
            .get_mut(&self.id)
        {
            statement.busy = false;
        }
    }
}

#[op2(nofast)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "op2 shared OpState parameter must be owned by value"
)]
pub(super) fn op_sqlite_prepare(
    state: Rc<RefCell<OpState>>,
    #[smi] connection_id: u32,
    #[string] sql: &str,
    persistent: bool,
) -> Result<u32, JsErrorBox> {
    let connection = {
        state
            .borrow()
            .borrow::<Resources>()
            .connection(connection_id)?
    };
    let length = c_int::try_from(sql.len())
        .map_err(|_| error("ERR_INVALID_ARG_VALUE", "The SQL query is too large."))?;
    let mut raw: *mut ffi::sqlite3_stmt = ptr::null_mut();
    let flags = if persistent {
        ffi::SQLITE_PREPARE_PERSISTENT
    } else {
        0
    };
    // SAFETY: `connection` is kept alive by the local `Rc` for the whole op,
    // and releasing the `RefCell` borrow lets JS callbacks re-enter the DB.
    let handle = unsafe { connection.borrow().handle() };
    let rc = {
        let _installed = callbacks::install(&state);
        // SAFETY: `handle` and `sql` are alive for the whole call; SQLite
        // writes the prepared statement into `raw`, which `PreparedStatement`
        // then owns.
        unsafe {
            ffi::sqlite3_prepare_v3(
                handle,
                sql.as_ptr().cast::<c_char>(),
                length,
                flags,
                &raw mut raw,
                ptr::null_mut(),
            )
        }
    };
    if rc != ffi::SQLITE_OK {
        return callbacks::finish(&state, Some(connection_error(&connection.borrow())))
            .map(|()| unreachable!());
    }
    if raw.is_null() {
        return Err(error(
            "ERR_INVALID_ARG_VALUE",
            "The SQL query contains no statements.",
        ));
    }

    Ok(state
        .borrow_mut()
        .borrow_mut::<Resources>()
        .add_statement(PreparedStatement {
            connection,
            raw,
            busy: false,
        }))
}

#[op2(fast)]
pub(super) fn op_sqlite_finalize(state: &mut OpState, #[smi] id: u32) -> Result<(), JsErrorBox> {
    state.borrow_mut::<Resources>().finalize_statement(id)
}

#[op2]
#[string]
pub(super) fn op_sqlite_parameter_names(
    state: &OpState,
    #[smi] id: u32,
) -> Result<String, JsErrorBox> {
    Ok(state.borrow::<Resources>().statement(id)?.parameter_names())
}

#[op2(fast)]
pub(super) fn op_sqlite_clear_bindings(state: &OpState, #[smi] id: u32) -> Result<(), JsErrorBox> {
    state.borrow::<Resources>().statement(id)?.clear_bindings();
    Ok(())
}

#[op2(fast)]
pub(super) fn op_sqlite_bind_null(
    state: &OpState,
    #[smi] id: u32,
    #[smi] index: u32,
) -> Result<(), JsErrorBox> {
    state.borrow::<Resources>().statement(id)?.bind_null(index)
}

#[op2(fast)]
pub(super) fn op_sqlite_bind_integer(
    state: &OpState,
    #[smi] id: u32,
    #[smi] index: u32,
    #[bigint] value: i64,
) -> Result<(), JsErrorBox> {
    state
        .borrow::<Resources>()
        .statement(id)?
        .bind_integer(index, value)
}

#[op2(fast)]
pub(super) fn op_sqlite_bind_real(
    state: &OpState,
    #[smi] id: u32,
    #[smi] index: u32,
    value: f64,
) -> Result<(), JsErrorBox> {
    state
        .borrow::<Resources>()
        .statement(id)?
        .bind_real(index, value)
}

#[op2(fast)]
pub(super) fn op_sqlite_bind_text(
    state: &OpState,
    #[smi] id: u32,
    #[smi] index: u32,
    #[string] value: &str,
) -> Result<(), JsErrorBox> {
    state
        .borrow::<Resources>()
        .statement(id)?
        .bind_text(index, value)
}

#[op2(fast)]
pub(super) fn op_sqlite_bind_blob(
    state: &OpState,
    #[smi] id: u32,
    #[smi] index: u32,
    #[buffer] value: &[u8],
) -> Result<(), JsErrorBox> {
    state
        .borrow::<Resources>()
        .statement(id)?
        .bind_blob(index, value)
}

#[op2]
#[expect(
    clippy::needless_pass_by_value,
    reason = "op2 shared OpState parameter must be owned by value"
)]
pub(super) fn op_sqlite_step(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    read_big_ints: bool,
    as_arrays: bool,
) -> Result<OpValue, JsErrorBox> {
    let (raw, connection) = {
        let mut op_state = state.borrow_mut();
        let statement = op_state.borrow_mut::<Resources>().statement_mut(id)?;
        if statement.busy {
            return Err(error(
                "ERR_INVALID_STATE",
                "statement is already being executed",
            ));
        }
        statement.busy = true;
        (statement.raw, Rc::clone(&statement.connection))
    };
    let busy = BusyGuard { state: &state, id };

    let rc = {
        let _installed = callbacks::install(&state);
        // SAFETY: `raw` is a live prepared statement; the busy flag keeps it
        // from being finalized while the step runs.
        unsafe { ffi::sqlite3_step(raw) }
    };

    let outcome = match rc {
        ffi::SQLITE_ROW => read_row(raw, read_big_ints, as_arrays),
        ffi::SQLITE_DONE => Ok(OpValue::Void),
        _ => Err(connection_error(&connection.borrow())),
    };
    drop(busy);
    match outcome {
        Ok(row) => callbacks::finish(&state, None).map(|()| row),
        Err(failure) => callbacks::finish(&state, Some(failure)).map(|()| OpValue::Void),
    }
}

#[op2]
#[expect(
    clippy::needless_pass_by_value,
    reason = "op2 shared OpState parameter must be owned by value"
)]
pub(super) fn op_sqlite_all(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    read_big_ints: bool,
    as_arrays: bool,
) -> Result<OpValue, JsErrorBox> {
    let (raw, connection) = {
        let mut op_state = state.borrow_mut();
        let statement = op_state.borrow_mut::<Resources>().statement_mut(id)?;
        if statement.busy {
            return Err(error(
                "ERR_INVALID_STATE",
                "statement is already being executed",
            ));
        }
        statement.busy = true;
        (statement.raw, Rc::clone(&statement.connection))
    };
    let busy = BusyGuard { state: &state, id };

    let mut rows = Vec::new();
    let mut column_names: Option<Vec<String>> = None;
    let mut count = 0usize;
    let failure = {
        let _installed = callbacks::install(&state);
        loop {
            // SAFETY: `raw` is a live prepared statement; the busy flag keeps it
            // from being finalized while stepping.
            match unsafe { ffi::sqlite3_step(raw) } {
                ffi::SQLITE_ROW => {
                    let row = if as_arrays {
                        if rows.is_empty() {
                            count = column_count(raw);
                        }
                        read_array_row(raw, count, read_big_ints)
                    } else {
                        let names = column_names.get_or_insert_with(|| {
                            let count = column_count(raw);
                            (0..count).map(|index| column_name(raw, index)).collect()
                        });
                        read_object_row(raw, names, read_big_ints)
                    };
                    match row {
                        Ok(row) => rows.push(row),
                        Err(failure) => break Some(failure),
                    }
                }
                ffi::SQLITE_DONE => break None,
                _ => break Some(connection_error(&connection.borrow())),
            }
        }
    };
    if failure.is_none() {
        // SAFETY: `raw` is still alive and owned by `Resources`.
        unsafe { ffi::sqlite3_reset(raw) };
    }
    drop(busy);
    callbacks::finish(&state, failure).map(|()| OpValue::Array(rows))
}

#[op2(fast)]
pub(super) fn op_sqlite_reset(state: &OpState, #[smi] id: u32) -> Result<(), JsErrorBox> {
    let statement = state.borrow::<Resources>().statement(id)?;
    // SAFETY: the statement is registered and not finalized while `Resources`
    // borrows it.
    unsafe { ffi::sqlite3_reset(statement.raw) };
    Ok(())
}

#[op2]
#[buffer]
pub(super) fn op_sqlite_columns(state: &OpState, #[smi] id: u32) -> Result<Box<[u8]>, JsErrorBox> {
    Ok(state
        .borrow::<Resources>()
        .statement(id)?
        .encode_columns()
        .into_boxed_slice())
}

#[op2]
#[buffer]
pub(super) fn op_sqlite_changes(state: &OpState, #[smi] id: u32) -> Result<Box<[u8]>, JsErrorBox> {
    let statement = state.borrow::<Resources>().statement(id)?;
    let conn = statement.connection.borrow();
    let mut out = [0_u8; 16];
    #[expect(
        clippy::cast_possible_wrap,
        reason = "SQLite row change counts are non-negative signed 64-bit integers"
    )]
    let changes = conn.changes() as i64;
    out[..8].copy_from_slice(&changes.to_le_bytes());
    out[8..].copy_from_slice(&conn.last_insert_rowid().to_le_bytes());
    Ok(Box::from(out.as_slice()))
}

#[op2]
#[string]
pub(super) fn op_sqlite_expanded_sql(
    state: &OpState,
    #[smi] id: u32,
) -> Result<String, JsErrorBox> {
    let statement = state.borrow::<Resources>().statement(id)?;
    // SAFETY: the statement is live and owned by `Resources`; the returned
    // string is allocated with `sqlite3_malloc` and freed below.
    let pointer = unsafe { ffi::sqlite3_expanded_sql(statement.raw) };
    if pointer.is_null() {
        return Err(error("ERR_INVALID_STATE", "statement has no expanded SQL"));
    }
    // SAFETY: the null case is handled above and SQLite returns a NUL-terminated
    // string.
    let sql = unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned();
    // SAFETY: `pointer` was allocated by `sqlite3_expanded_sql` and is freed
    // exactly once, after its contents were copied.
    unsafe { ffi::sqlite3_free(pointer.cast::<c_void>()) };
    Ok(sql)
}

#[op2(fast)]
pub(super) fn op_sqlite_statement_status(
    state: &OpState,
    #[smi] id: u32,
    counter: i32,
) -> Result<i32, JsErrorBox> {
    let statement = state.borrow::<Resources>().statement(id)?;
    // SAFETY: the statement is registered and only finalized by `Resources`;
    // reset is 0, so this only reads the counter.
    Ok(unsafe { ffi::sqlite3_stmt_status(statement.raw, counter, 0) })
}

#[op2(fast)]
pub(super) fn op_sqlite_statement_reset_status(
    state: &OpState,
    #[smi] id: u32,
    counter: i32,
    all: bool,
) -> Result<(), JsErrorBox> {
    let statement = state.borrow::<Resources>().statement(id)?;
    if all {
        for counter in 1..=9 {
            // SAFETY: live statement; reset is 1, so this only resets the counter.
            unsafe {
                ffi::sqlite3_stmt_status(statement.raw, counter, 1);
            }
        }
    } else {
        // SAFETY: live statement; reset is 1, so this only resets the counter.
        unsafe {
            ffi::sqlite3_stmt_status(statement.raw, counter, 1);
        }
    }
    Ok(())
}

impl PreparedStatement {
    fn clear_bindings(&self) {
        // SAFETY: `self.raw` is a live prepared statement and `&self` keeps the
        // statement from being finalized during the call.
        unsafe { ffi::sqlite3_clear_bindings(self.raw) };
    }

    #[expect(
        clippy::cast_possible_wrap,
        reason = "parameter indices arrive as `#[smi]` int32 op arguments"
    )]
    fn bind(
        &self,
        index: u32,
        apply: impl FnOnce(*mut ffi::sqlite3_stmt, c_int) -> c_int,
    ) -> Result<(), JsErrorBox> {
        let rc = apply(self.raw, index as c_int);
        check(rc, &self.connection.borrow())
    }

    fn bind_null(&self, index: u32) -> Result<(), JsErrorBox> {
        self.bind(index, |raw, index| {
            // SAFETY: `raw` is the statement's own handle and SQLite validates
            // `index` against the parameter count.
            unsafe { ffi::sqlite3_bind_null(raw, index) }
        })
    }

    fn bind_integer(&self, index: u32, value: i64) -> Result<(), JsErrorBox> {
        self.bind(index, |raw, index| {
            // SAFETY: `raw` is the statement's own handle and SQLite validates
            // `index` against the parameter count.
            unsafe { ffi::sqlite3_bind_int64(raw, index, value) }
        })
    }

    fn bind_real(&self, index: u32, value: f64) -> Result<(), JsErrorBox> {
        self.bind(index, |raw, index| {
            // SAFETY: `raw` is the statement's own handle and SQLite validates
            // `index` against the parameter count.
            unsafe { ffi::sqlite3_bind_double(raw, index, value) }
        })
    }

    fn bind_text(&self, index: u32, value: &str) -> Result<(), JsErrorBox> {
        self.bind(index, |raw, index| {
            // SAFETY: `raw` is the statement's own handle, SQLite validates `index`,
            // and SQLITE_TRANSIENT copies `value` before the call returns.
            unsafe {
                ffi::sqlite3_bind_text64(
                    raw,
                    index,
                    value.as_ptr().cast::<c_char>(),
                    value.len() as u64,
                    ffi::SQLITE_TRANSIENT(),
                    callbacks::UTF8,
                )
            }
        })
    }

    fn bind_blob(&self, index: u32, value: &[u8]) -> Result<(), JsErrorBox> {
        self.bind(index, |raw, index| {
            // SAFETY: `raw` is the statement's own handle, SQLite validates `index`,
            // and SQLITE_TRANSIENT copies `value` before the call returns.
            unsafe {
                ffi::sqlite3_bind_blob64(
                    raw,
                    index,
                    value.as_ptr().cast::<c_void>(),
                    value.len() as u64,
                    ffi::SQLITE_TRANSIENT(),
                )
            }
        })
    }

    #[expect(
        clippy::cast_sign_loss,
        reason = "SQLite never reports a negative parameter count"
    )]
    fn parameter_count(&self) -> usize {
        // SAFETY: `self.raw` is a live prepared statement.
        let count = unsafe { ffi::sqlite3_bind_parameter_count(self.raw) };
        count as usize
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "parameter indices are bounded by SQLITE_MAX_VARIABLE_NUMBER"
    )]
    fn parameter_names(&self) -> String {
        let count = self.parameter_count();
        let mut names = Vec::with_capacity(count + 1);
        names.push(count.to_string());
        for index in 1..=count {
            // SAFETY: `self.raw` is a live prepared statement and `index` is within
            // its parameter count; the name is owned by SQLite.
            let name = unsafe { ffi::sqlite3_bind_parameter_name(self.raw, index as c_int) };
            names.push(c_text(name).unwrap_or_default());
        }
        names.join("\0")
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "column indices are bounded by SQLITE_MAX_COLUMN"
    )]
    fn column_metadata(&self, index: usize) -> [Option<String>; 4] {
        let index = index as c_int;
        // SAFETY: `self.raw` is a live prepared statement and `index` is a valid
        // column of it; all four names are owned by SQLite.
        unsafe {
            [
                c_text(ffi::sqlite3_column_origin_name(self.raw, index)),
                c_text(ffi::sqlite3_column_database_name(self.raw, index)),
                c_text(ffi::sqlite3_column_table_name(self.raw, index)),
                c_text(ffi::sqlite3_column_decltype(self.raw, index)),
            ]
        }
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "column counts are bounded by SQLITE_MAX_COLUMN"
    )]
    fn encode_columns(&self) -> Vec<u8> {
        let count = column_count(self.raw);
        let mut out = Vec::new();
        push_u32(&mut out, count as u32);
        for index in 0..count {
            let [origin, database, table, decl_type] = self.column_metadata(index);
            push_optional(&mut out, origin);
            push_optional(&mut out, database);
            push_bytes(&mut out, column_name(self.raw, index).as_bytes());
            push_optional(&mut out, table);
            push_optional(&mut out, decl_type);
        }
        out
    }
}

#[expect(
    clippy::cast_sign_loss,
    reason = "SQLite never reports a negative column count"
)]
fn column_count(raw: *mut ffi::sqlite3_stmt) -> usize {
    // SAFETY: `raw` is a live prepared statement.
    let count = unsafe { ffi::sqlite3_column_count(raw) };
    count as usize
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "column indices are bounded by SQLITE_MAX_COLUMN"
)]
fn column_name(raw: *mut ffi::sqlite3_stmt, index: usize) -> String {
    // SAFETY: `raw` is a live prepared statement and `index` is within its
    // column count; the name is owned by SQLite.
    c_text(unsafe { ffi::sqlite3_column_name(raw, index as c_int) }).unwrap_or_default()
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "column indices are bounded by SQLITE_MAX_COLUMN"
)]
fn read_row(
    raw: *mut ffi::sqlite3_stmt,
    read_big_ints: bool,
    as_arrays: bool,
) -> Result<OpValue, JsErrorBox> {
    let count = column_count(raw);
    if as_arrays {
        return read_array_row(raw, count, read_big_ints);
    }
    let mut properties = Vec::with_capacity(count);
    for index in 0..count {
        let value = column_value(raw, index as c_int, read_big_ints)?;
        properties.push((column_name(raw, index), value));
    }
    Ok(OpValue::Object(properties))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "column indices are bounded by SQLITE_MAX_COLUMN"
)]
fn read_array_row(
    raw: *mut ffi::sqlite3_stmt,
    count: usize,
    read_big_ints: bool,
) -> Result<OpValue, JsErrorBox> {
    let mut values = Vec::with_capacity(count);
    for index in 0..count {
        values.push(column_value(raw, index as c_int, read_big_ints)?);
    }
    Ok(OpValue::Array(values))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "column indices are bounded by SQLITE_MAX_COLUMN"
)]
fn read_object_row(
    raw: *mut ffi::sqlite3_stmt,
    column_names: &[String],
    read_big_ints: bool,
) -> Result<OpValue, JsErrorBox> {
    let mut properties = Vec::with_capacity(column_names.len());
    for (index, name) in column_names.iter().enumerate() {
        let value = column_value(raw, index as c_int, read_big_ints)?;
        properties.push((name.clone(), value));
    }
    Ok(OpValue::Object(properties))
}

fn column_value(
    raw: *mut ffi::sqlite3_stmt,
    column: c_int,
    read_big_ints: bool,
) -> Result<OpValue, JsErrorBox> {
    // SAFETY: the statement is holding a live row and column is in bounds.
    let kind = unsafe { ffi::sqlite3_column_type(raw, column) };
    let value = match kind {
        ffi::SQLITE_INTEGER => {
            // SAFETY: same live row and column.
            let integer = unsafe { ffi::sqlite3_column_int64(raw, column) };
            if read_big_ints {
                OpValue::BigInt(integer.to_string())
            } else {
                if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&integer) {
                    return Err(error(
                        "ERR_OUT_OF_RANGE",
                        &format!(
                            "Value is too large to be represented as a JavaScript number: {integer}"
                        ),
                    ));
                }
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "the integer is in the exact f64 range"
                )]
                OpValue::Number(integer as f64)
            }
        }
        ffi::SQLITE_FLOAT => {
            // SAFETY: same live row and column.
            OpValue::Number(unsafe { ffi::sqlite3_column_double(raw, column) })
        }
        ffi::SQLITE_TEXT => {
            // SAFETY: these accesses borrow text from the live row until the
            // statement advances. The bytes are copied before that can happen.
            let bytes = unsafe {
                let text = ffi::sqlite3_column_text(raw, column);
                callbacks::slice(text, ffi::sqlite3_column_bytes(raw, column))
            };
            let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
            OpValue::Text(String::from_utf8_lossy(bytes).into_owned())
        }
        ffi::SQLITE_BLOB => {
            // SAFETY: these accesses borrow the blob from the current row,
            // and the bytes are copied before the statement advances.
            let bytes = unsafe {
                let blob = ffi::sqlite3_column_blob(raw, column);
                callbacks::slice(blob.cast(), ffi::sqlite3_column_bytes(raw, column))
            };
            OpValue::Bytes(bytes.to_vec())
        }
        _ => OpValue::Null,
    };
    Ok(value)
}

fn c_text(pointer: *const c_char) -> Option<String> {
    (!pointer.is_null()).then(|| {
        // SAFETY: the null case is excluded by the guard, and SQLite owns the
        // NUL-terminated string for as long as its statement lives.
        unsafe { CStr::from_ptr(pointer) }
            .to_string_lossy()
            .into_owned()
    })
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "SQLite text and blob values are shorter than u32::MAX (SQLITE_MAX_LENGTH is 1e9)"
)]
fn push_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    push_u32(out, bytes.len() as u32);
    out.extend_from_slice(bytes);
}

fn push_optional(out: &mut Vec<u8>, text: Option<String>) {
    match text {
        Some(text) => push_bytes(out, text.as_bytes()),
        None => push_u32(out, u32::MAX),
    }
}
