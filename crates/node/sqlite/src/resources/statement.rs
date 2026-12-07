use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::rc::Rc;

use deno_core::{OpState, v8};
use deno_error::JsErrorBox;
use rusqlite::ffi;

use super::{PreparedStatement, Resources};
use crate::callbacks;
use crate::errors::{check, connection_error, error};

impl Resources {
    pub(crate) fn prepare(
        scope: &mut v8::PinScope<'_, '_>,
        state: &Rc<RefCell<OpState>>,
        connection_id: u32,
        sql: &str,
        persistent: bool,
    ) -> Result<u32, JsErrorBox> {
        let connection = { state.borrow().borrow::<Self>().connection(connection_id)? };

        let length = c_int::try_from(sql.len())
            .map_err(|_| error("ERR_INVALID_ARG_VALUE", "The SQL query is too large."))?;
        let mut raw: *mut ffi::sqlite3_stmt = ptr::null_mut();
        let flags = if persistent {
            ffi::SQLITE_PREPARE_PERSISTENT
        } else {
            0
        };
        let rc = {
            let _installed = callbacks::install(scope, state);
            // SAFETY: the connection and `sql` are alive for the whole call; SQLite
            // writes the prepared statement into `raw`, which `PreparedStatement`
            // then owns.
            unsafe {
                ffi::sqlite3_prepare_v3(
                    connection.handle(),
                    sql.as_ptr().cast::<c_char>(),
                    length,
                    flags,
                    &raw mut raw,
                    ptr::null_mut(),
                )
            }
        };
        if rc != ffi::SQLITE_OK {
            return callbacks::finish(state, Some(connection_error(&connection)))
                .map(|()| unreachable!());
        }
        if raw.is_null() {
            return Err(error(
                "ERR_INVALID_ARG_VALUE",
                "The SQL query contains no statements.",
            ));
        }

        let mut op_state = state.borrow_mut();
        Ok(op_state
            .borrow_mut::<Self>()
            .add_statement(PreparedStatement {
                connection,
                raw,
                busy: false,
            }))
    }

    pub(crate) fn finalize(state: &Rc<RefCell<OpState>>, id: u32) -> Result<(), JsErrorBox> {
        let mut op_state = state.borrow_mut();
        op_state.borrow_mut::<Self>().finalize_statement(id)
    }

    pub(crate) fn parameter_names(
        state: &Rc<RefCell<OpState>>,
        id: u32,
    ) -> Result<String, JsErrorBox> {
        let mut op_state = state.borrow_mut();
        Ok(op_state
            .borrow_mut::<Self>()
            .statement(id)?
            .parameter_names())
    }

    pub(crate) fn clear_bindings(state: &Rc<RefCell<OpState>>, id: u32) -> Result<(), JsErrorBox> {
        let mut op_state = state.borrow_mut();
        op_state
            .borrow_mut::<Self>()
            .statement(id)?
            .clear_bindings();
        Ok(())
    }

    pub(crate) fn bind_null(
        state: &Rc<RefCell<OpState>>,
        id: u32,
        index: u32,
    ) -> Result<(), JsErrorBox> {
        let mut op_state = state.borrow_mut();
        op_state
            .borrow_mut::<Self>()
            .statement(id)?
            .bind_null(index)
    }

    pub(crate) fn bind_integer(
        state: &Rc<RefCell<OpState>>,
        id: u32,
        index: u32,
        value: i64,
    ) -> Result<(), JsErrorBox> {
        let mut op_state = state.borrow_mut();
        op_state
            .borrow_mut::<Self>()
            .statement(id)?
            .bind_integer(index, value)
    }

    pub(crate) fn bind_real(
        state: &Rc<RefCell<OpState>>,
        id: u32,
        index: u32,
        value: f64,
    ) -> Result<(), JsErrorBox> {
        let mut op_state = state.borrow_mut();
        op_state
            .borrow_mut::<Self>()
            .statement(id)?
            .bind_real(index, value)
    }

    pub(crate) fn bind_text(
        state: &Rc<RefCell<OpState>>,
        id: u32,
        index: u32,
        value: &str,
    ) -> Result<(), JsErrorBox> {
        let mut op_state = state.borrow_mut();
        op_state
            .borrow_mut::<Self>()
            .statement(id)?
            .bind_text(index, value)
    }

    pub(crate) fn bind_blob(
        state: &Rc<RefCell<OpState>>,
        id: u32,
        index: u32,
        value: &[u8],
    ) -> Result<(), JsErrorBox> {
        let mut op_state = state.borrow_mut();
        op_state
            .borrow_mut::<Self>()
            .statement(id)?
            .bind_blob(index, value)
    }

    pub(crate) fn step<'s>(
        scope: &mut v8::PinScope<'s, '_>,
        state: &Rc<RefCell<OpState>>,
        id: u32,
        options: v8::Local<'s, v8::Array>,
    ) -> Result<Option<v8::Local<'s, v8::Value>>, JsErrorBox> {
        let (raw, connection) = {
            let mut op_state = state.borrow_mut();
            let statement = op_state.borrow_mut::<Self>().statement(id)?;
            if statement.busy {
                return Err(error(
                    "ERR_INVALID_STATE",
                    "statement is already being executed",
                ));
            }
            statement.busy = true;
            (statement.raw, statement.connection.clone())
        };

        let rc = {
            let _installed = callbacks::install(scope, state);
            // SAFETY: `raw` is a live prepared statement; the busy flag above keeps
            // it from being finalized while the step runs.
            unsafe { ffi::sqlite3_step(raw) }
        };

        let outcome = {
            let mut op_state = state.borrow_mut();
            let statement = op_state.borrow_mut::<Self>().statement(id)?;
            statement.busy = false;
            match rc {
                ffi::SQLITE_ROW => {
                    // SQL callbacks can change the statement's options during sqlite3_step.
                    let read_big_ints = options
                        .get_index(scope, 0)
                        .is_some_and(|value| value.is_true());
                    let as_arrays = options
                        .get_index(scope, 1)
                        .is_some_and(|value| value.is_true());
                    statement.row(scope, read_big_ints, as_arrays).map(Some)
                }
                ffi::SQLITE_DONE => Ok(None),
                _ => Err(connection_error(&connection)),
            }
        };
        match outcome {
            Ok(row) => callbacks::finish(state, None).map(|()| row),
            Err(failure) => callbacks::finish(state, Some(failure)).map(|()| None),
        }
    }

    pub(crate) fn reset(state: &Rc<RefCell<OpState>>, id: u32) -> Result<(), JsErrorBox> {
        let mut op_state = state.borrow_mut();
        let statement = op_state.borrow_mut::<Self>().statement(id)?;
        // SAFETY: the statement is registered and not finalized while `Resources`
        // borrows it.
        unsafe { ffi::sqlite3_reset(statement.raw) };
        Ok(())
    }

    pub(crate) fn columns(state: &Rc<RefCell<OpState>>, id: u32) -> Result<Box<[u8]>, JsErrorBox> {
        let mut op_state = state.borrow_mut();
        Ok(op_state
            .borrow_mut::<Self>()
            .statement(id)?
            .encode_columns()
            .into_boxed_slice())
    }

    pub(crate) fn changes(state: &Rc<RefCell<OpState>>, id: u32) -> Result<Box<[u8]>, JsErrorBox> {
        let mut op_state = state.borrow_mut();
        let statement = op_state.borrow_mut::<Self>().statement(id)?;
        // SAFETY: the connection outlives the statement it prepared.
        let handle = unsafe { statement.connection.handle() };
        let mut out = Vec::with_capacity(16);
        // SAFETY: `handle` is a live connection.
        out.extend_from_slice(&unsafe { ffi::sqlite3_changes64(handle) }.to_le_bytes());
        // SAFETY: same live connection.
        out.extend_from_slice(&unsafe { ffi::sqlite3_last_insert_rowid(handle) }.to_le_bytes());
        Ok(out.into_boxed_slice())
    }

    pub(crate) fn expanded_sql(
        state: &Rc<RefCell<OpState>>,
        id: u32,
    ) -> Result<String, JsErrorBox> {
        let mut op_state = state.borrow_mut();
        let statement = op_state.borrow_mut::<Self>().statement(id)?;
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

    pub(crate) fn statement_status(
        state: &Rc<RefCell<OpState>>,
        id: u32,
        counter: i32,
    ) -> Result<i32, JsErrorBox> {
        let mut op_state = state.borrow_mut();
        let statement = op_state.borrow_mut::<Self>().statement(id)?;
        // SAFETY: the statement is registered and only finalized by `Resources`;
        // reset is 0, so this only reads the counter.
        Ok(unsafe { ffi::sqlite3_stmt_status(statement.raw, counter, 0) })
    }

    pub(crate) fn statement_reset_status(
        state: &Rc<RefCell<OpState>>,
        id: u32,
        counter: i32,
        all: bool,
    ) -> Result<(), JsErrorBox> {
        let mut op_state = state.borrow_mut();
        let statement = op_state.borrow_mut::<Self>().statement(id)?;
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
        check(rc, &self.connection)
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
        clippy::cast_sign_loss,
        reason = "SQLite never reports a negative column count"
    )]
    fn column_count(&self) -> usize {
        // SAFETY: `self.raw` is a live prepared statement.
        let count = unsafe { ffi::sqlite3_column_count(self.raw) };
        count as usize
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "column indices are bounded by SQLITE_MAX_COLUMN"
    )]
    fn column_name(&self, index: usize) -> String {
        // SAFETY: `self.raw` is a live prepared statement and `index` is within its
        // column count; the name is owned by SQLite.
        c_text(unsafe { ffi::sqlite3_column_name(self.raw, index as c_int) }).unwrap_or_default()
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
        clippy::cast_possible_wrap,
        reason = "column indices are bounded by SQLITE_MAX_COLUMN"
    )]
    fn row<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        read_big_ints: bool,
        as_arrays: bool,
    ) -> Result<v8::Local<'s, v8::Value>, JsErrorBox> {
        let count = self.column_count();
        if as_arrays {
            let values = (0..count)
                .map(|index| self.column_value(scope, index as c_int, read_big_ints))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(v8::Array::new_with_elements(scope, &values).into());
        }
        let row =
            v8::Object::with_prototype_and_properties(scope, v8::null(scope).into(), &[], &[]);
        for index in 0..count {
            let name =
                v8::String::new(scope, &self.column_name(index)).ok_or_else(row_value_error)?;
            let value = self.column_value(scope, index as c_int, read_big_ints)?;
            row.create_data_property(scope, name.into(), value);
        }
        Ok(row.into())
    }

    fn column_value<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        column: c_int,
        read_big_ints: bool,
    ) -> Result<v8::Local<'s, v8::Value>, JsErrorBox> {
        let raw = self.raw;
        // SAFETY: the statement is holding a live row and column is in bounds.
        let kind = unsafe { ffi::sqlite3_column_type(raw, column) };
        let value = match kind {
            ffi::SQLITE_INTEGER => {
                // SAFETY: same live row and column.
                let integer = unsafe { ffi::sqlite3_column_int64(raw, column) };
                if read_big_ints {
                    v8::BigInt::new_from_i64(scope, integer).into()
                } else if let Ok(small) = i32::try_from(integer) {
                    v8::Integer::new(scope, small).into()
                } else {
                    const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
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
                    let number = integer as f64;
                    v8::Number::new(scope, number).into()
                }
            }
            ffi::SQLITE_FLOAT => {
                // SAFETY: same live row and column.
                v8::Number::new(scope, unsafe { ffi::sqlite3_column_double(raw, column) }).into()
            }
            ffi::SQLITE_TEXT => {
                // SAFETY: these accesses borrow text from the live row until the
                // statement advances. V8 copies the bytes before that can happen.
                let bytes = unsafe {
                    let text = ffi::sqlite3_column_text(raw, column);
                    callbacks::slice(text, ffi::sqlite3_column_bytes(raw, column))
                };
                let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
                v8::String::new_from_utf8(scope, bytes, v8::NewStringType::Normal)
                    .ok_or_else(row_value_error)?
                    .into()
            }
            ffi::SQLITE_BLOB => {
                // SAFETY: these accesses borrow the blob from the current row,
                // and blob_view copies it before the statement advances.
                let bytes = unsafe {
                    let blob = ffi::sqlite3_column_blob(raw, column);
                    callbacks::slice(blob.cast(), ffi::sqlite3_column_bytes(raw, column))
                };
                callbacks::blob_view(scope, bytes)
                    .ok_or_else(row_value_error)?
                    .into()
            }
            _ => v8::null(scope).into(),
        };
        Ok(value)
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "column counts are bounded by SQLITE_MAX_COLUMN"
    )]
    fn encode_columns(&self) -> Vec<u8> {
        let count = self.column_count();
        let mut out = Vec::new();
        push_u32(&mut out, count as u32);
        for index in 0..count {
            let [origin, database, table, decl_type] = self.column_metadata(index);
            push_optional(&mut out, origin);
            push_optional(&mut out, database);
            push_bytes(&mut out, self.column_name(index).as_bytes());
            push_optional(&mut out, table);
            push_optional(&mut out, decl_type);
        }
        out
    }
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

fn row_value_error() -> JsErrorBox {
    error(
        "ERR_OUT_OF_RANGE",
        "SQLite row value exceeds the JavaScript size limit",
    )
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
