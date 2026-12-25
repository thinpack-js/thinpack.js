use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ptr;
use std::rc::Rc;

use rusqlite::{Connection, ffi};
use thinpack_engine::rquickjs::{Ctx, qjs};
use thinpack_engine::{
    JsError, OpDecl, OpState, SharedOpState, array_buffer_raw, data_view_raw, exception_details,
    typed_array_raw_inner,
};
use thinpack_ops::{FromQjs, JsErrorBox, JsStrGuard, from_qjs_bigint, op2, qjs_arg};

use super::{PreparedStatement, Resources};
use crate::callbacks;
use crate::errors::{check, connection_error, error};

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const DEFINE_PROP_FLAGS: qjs::c_int = (qjs::JS_PROP_C_W_E | qjs::JS_PROP_THROW).cast_signed();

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

/// Owned raw `QuickJS` value released automatically on drop unless unwrapped via `into_raw`.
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

    fn into_raw(self) -> qjs::JSValue {
        ManuallyDrop::new(self).raw
    }
}

impl Drop for OwnedJsValue<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is uniquely owned by this guard for `self.ctx`.
        unsafe { qjs::JS_FreeValue(self.ctx, self.raw) };
    }
}

/// Owned column-name `JSAtom` list cached once per query execution and freed on drop.
struct OwnedAtoms<'ctx> {
    ctx: *mut qjs::JSContext,
    atoms: Vec<qjs::JSAtom>,
    _ctx: PhantomData<&'ctx ()>,
}

impl<'ctx> OwnedAtoms<'ctx> {
    fn for_statement(ctx: &'ctx Ctx<'_>, raw: *mut ffi::sqlite3_stmt) -> Result<Self, JsError> {
        let count = column_count(raw);
        let mut owned = Self {
            ctx: ctx.as_raw().as_ptr(),
            atoms: Vec::with_capacity(count),
            _ctx: PhantomData,
        };
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "column indices are bounded by SQLITE_MAX_COLUMN"
        )]
        for index in 0..count {
            owned
                .atoms
                .push(column_name_atom(ctx, raw, index as c_int)?);
        }
        Ok(owned)
    }

    fn as_slice(&self) -> &[qjs::JSAtom] {
        &self.atoms
    }
}

impl Drop for OwnedAtoms<'_> {
    fn drop(&mut self) {
        for &atom in &self.atoms {
            // SAFETY: each `atom` in `self.atoms` is owned by this guard for `self.ctx`.
            unsafe { qjs::JS_FreeAtom(self.ctx, atom) };
        }
    }
}

#[op2]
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

#[op2]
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

pub(super) const fn op_sqlite_bind() -> OpDecl {
    OpDecl::direct_sync_with_shared_state("op_sqlite_bind", op_sqlite_bind_impl)
}

pub(super) const fn op_sqlite_step() -> OpDecl {
    OpDecl::direct_sync_with_shared_state("op_sqlite_step", op_sqlite_step_impl)
}

pub(super) const fn op_sqlite_get() -> OpDecl {
    OpDecl::direct_sync_with_shared_state("op_sqlite_get", op_sqlite_get_impl)
}

pub(super) const fn op_sqlite_all() -> OpDecl {
    OpDecl::direct_sync_with_shared_state("op_sqlite_all", op_sqlite_all_impl)
}

pub(super) const fn op_sqlite_run() -> OpDecl {
    OpDecl::direct_sync_with_shared_state("op_sqlite_run", op_sqlite_run_impl)
}

fn acquire_statement(
    state: &SharedOpState,
    id: u32,
) -> Result<(*mut ffi::sqlite3_stmt, Rc<RefCell<Connection>>), JsError> {
    let mut op_state = state.borrow_mut();
    let statement = op_state
        .borrow_mut::<Resources>()
        .statement_mut(id)
        .map_err(JsErrorBox::into_op_error)?;
    if statement.busy {
        return Err(
            error("ERR_INVALID_STATE", "statement is already being executed").into_op_error(),
        );
    }
    statement.busy = true;
    Ok((statement.raw, Rc::clone(&statement.connection)))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "DirectSyncSharedStateHandler requires owned SharedOpState"
)]
fn op_sqlite_bind_impl(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
) -> Result<qjs::JSValue, JsError> {
    let id = u32::from_qjs(ctx, qjs_arg(args, 0))?;
    let bindings = qjs_arg(args, 1);
    let indexed = bool::from_qjs(ctx, qjs_arg(args, 2))?;
    let (raw, connection) = acquire_statement(&state, id)?;
    let _busy = BusyGuard { state: &state, id };
    bind_js_params(ctx, raw, &connection, bindings, indexed)?;
    Ok(qjs::JS_UNDEFINED)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "DirectSyncSharedStateHandler requires owned SharedOpState"
)]
fn op_sqlite_step_impl(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
) -> Result<qjs::JSValue, JsError> {
    let id = u32::from_qjs(ctx, qjs_arg(args, 0))?;
    let read_big_ints = bool::from_qjs(ctx, qjs_arg(args, 1))?;
    let as_arrays = bool::from_qjs(ctx, qjs_arg(args, 2))?;
    let (raw, connection) = acquire_statement(&state, id)?;
    let busy = BusyGuard { state: &state, id };

    let rc = {
        let _installed = callbacks::install(&state);
        // SAFETY: `raw` is a live prepared statement; the busy flag keeps it
        // from being finalized while the step runs.
        unsafe { ffi::sqlite3_step(raw) }
    };

    let outcome = match rc {
        ffi::SQLITE_ROW => read_single_row_qjs(ctx, raw, read_big_ints, as_arrays),
        ffi::SQLITE_DONE => Ok(qjs::JS_UNDEFINED),
        _ => Err(connection_error(&connection.borrow()).into_op_error()),
    };
    drop(busy);
    finish_qjs(ctx, &state, outcome)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "DirectSyncSharedStateHandler requires owned SharedOpState"
)]
fn op_sqlite_get_impl(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
) -> Result<qjs::JSValue, JsError> {
    let id = u32::from_qjs(ctx, qjs_arg(args, 0))?;
    let read_big_ints = bool::from_qjs(ctx, qjs_arg(args, 1))?;
    let as_arrays = bool::from_qjs(ctx, qjs_arg(args, 2))?;
    let (raw, connection) = acquire_statement(&state, id)?;
    let busy = BusyGuard { state: &state, id };
    if args.len() >= 4 {
        let indexed = args.len() >= 5 && bool::from_qjs(ctx, qjs_arg(args, 4))?;
        bind_js_params(ctx, raw, &connection, qjs_arg(args, 3), indexed)?;
    }

    let rc = {
        let _installed = callbacks::install(&state);
        // SAFETY: `raw` is a live prepared statement; the busy flag keeps it
        // from being finalized while stepping.
        unsafe { ffi::sqlite3_step(raw) }
    };

    let outcome = match rc {
        ffi::SQLITE_ROW => {
            let row = read_single_row_qjs(ctx, raw, read_big_ints, as_arrays);
            // SAFETY: `raw` is still alive and owned by `Resources`.
            unsafe { ffi::sqlite3_reset(raw) };
            row
        }
        ffi::SQLITE_DONE => {
            // SAFETY: `raw` is still alive and owned by `Resources`.
            unsafe { ffi::sqlite3_reset(raw) };
            Ok(qjs::JS_UNDEFINED)
        }
        _ => Err(connection_error(&connection.borrow()).into_op_error()),
    };
    drop(busy);
    finish_qjs(ctx, &state, outcome)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "DirectSyncSharedStateHandler requires owned SharedOpState"
)]
fn op_sqlite_all_impl(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
) -> Result<qjs::JSValue, JsError> {
    let id = u32::from_qjs(ctx, qjs_arg(args, 0))?;
    let read_big_ints = bool::from_qjs(ctx, qjs_arg(args, 1))?;
    let as_arrays = bool::from_qjs(ctx, qjs_arg(args, 2))?;
    let (raw, connection) = acquire_statement(&state, id)?;
    let busy = BusyGuard { state: &state, id };
    if args.len() >= 4 {
        let indexed = args.len() >= 5 && bool::from_qjs(ctx, qjs_arg(args, 4))?;
        bind_js_params(ctx, raw, &connection, qjs_arg(args, 3), indexed)?;
    }

    let rows = new_array_raw(ctx)?;
    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut column_atoms: Option<OwnedAtoms<'_>> = None;
    let mut count = 0usize;
    let mut row_index: u32 = 0;

    let failure = {
        let _installed = callbacks::install(&state);
        loop {
            // SAFETY: `raw` is a live prepared statement; the busy flag keeps it
            // from being finalized while stepping.
            match unsafe { ffi::sqlite3_step(raw) } {
                ffi::SQLITE_ROW => {
                    let row = if as_arrays {
                        if row_index == 0 {
                            count = column_count(raw);
                        }
                        read_array_row_qjs(ctx, raw, count, read_big_ints)
                    } else {
                        let atoms = match &column_atoms {
                            Some(atoms) => atoms.as_slice(),
                            None => match OwnedAtoms::for_statement(ctx, raw) {
                                Ok(atoms) => column_atoms.insert(atoms).as_slice(),
                                Err(err) => break Some(err),
                            },
                        };
                        read_object_row_qjs(ctx, raw, atoms, read_big_ints)
                    };
                    match row {
                        Ok(row_val) => {
                            // SAFETY: `ctx_ptr` is live, `rows.raw` is a live array in `ctx`,
                            // and `JS_DefinePropertyValueUint32` unconditionally consumes `row_val`.
                            if unsafe {
                                qjs::JS_DefinePropertyValueUint32(
                                    ctx_ptr,
                                    rows.raw,
                                    row_index,
                                    row_val,
                                    DEFINE_PROP_FLAGS,
                                )
                            } < 0
                            {
                                break Some(take_qjs_exception(ctx, "failed to append SQLite row"));
                            }
                            let Some(next) = row_index.checked_add(1) else {
                                break Some(JsError::range_error("SQLite row count exceeds u32"));
                            };
                            row_index = next;
                        }
                        Err(err) => break Some(err),
                    }
                }
                ffi::SQLITE_DONE => break None,
                _ => break Some(connection_error(&connection.borrow()).into_op_error()),
            }
        }
    };
    drop(column_atoms);
    if failure.is_none() {
        // SAFETY: `raw` is still alive and owned by `Resources`.
        unsafe { ffi::sqlite3_reset(raw) };
    }
    drop(busy);
    if let Err(pending) = callbacks::finish(&state, None) {
        return Err(pending.into_op_error());
    }
    if let Some(err) = failure {
        return Err(err);
    }
    Ok(rows.into_raw())
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "DirectSyncSharedStateHandler requires owned SharedOpState"
)]
fn op_sqlite_run_impl(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
) -> Result<qjs::JSValue, JsError> {
    let id = u32::from_qjs(ctx, qjs_arg(args, 0))?;
    let read_big_ints = bool::from_qjs(ctx, qjs_arg(args, 1))?;
    let (raw, connection) = acquire_statement(&state, id)?;
    let busy = BusyGuard { state: &state, id };
    if args.len() >= 3 {
        let indexed = args.len() >= 4 && bool::from_qjs(ctx, qjs_arg(args, 3))?;
        bind_js_params(ctx, raw, &connection, qjs_arg(args, 2), indexed)?;
    }

    let failure = {
        let _installed = callbacks::install(&state);
        loop {
            // SAFETY: `raw` is a live prepared statement; the busy flag keeps it
            // from being finalized while stepping.
            match unsafe { ffi::sqlite3_step(raw) } {
                ffi::SQLITE_ROW => {}
                ffi::SQLITE_DONE => break None,
                _ => break Some(connection_error(&connection.borrow())),
            }
        }
    };

    let summary = if failure.is_none() {
        let (changes, last_insert_rowid) = {
            let conn = connection.borrow();
            #[expect(
                clippy::cast_possible_wrap,
                reason = "SQLite row change counts are non-negative signed 64-bit integers"
            )]
            (conn.changes() as i64, conn.last_insert_rowid())
        };
        // SAFETY: `raw` is still alive and owned by `Resources`.
        unsafe { ffi::sqlite3_reset(raw) };
        Some((changes, last_insert_rowid))
    } else {
        None
    };
    drop(busy);
    callbacks::finish(&state, failure).map_err(JsErrorBox::into_op_error)?;
    let (changes, last_insert_rowid) = summary.expect("summary set when failure is None");
    build_run_result(ctx, changes, last_insert_rowid, read_big_ints)
}

fn finish_qjs(
    ctx: &Ctx<'_>,
    state: &SharedOpState,
    outcome: Result<qjs::JSValue, JsError>,
) -> Result<qjs::JSValue, JsError> {
    if let Err(pending) = callbacks::finish(state, None) {
        if let Ok(raw) = outcome {
            // SAFETY: `raw` is an owned JSValue in `ctx` that will not be returned.
            unsafe { qjs::JS_FreeValue(ctx.as_raw().as_ptr(), raw) };
        }
        return Err(pending.into_op_error());
    }
    outcome
}

fn build_run_result(
    ctx: &Ctx<'_>,
    changes: i64,
    last_insert_rowid: i64,
    read_big_ints: bool,
) -> Result<qjs::JSValue, JsError> {
    let result = new_object_raw(ctx)?;
    let changes_val = integer_to_js(ctx, changes, read_big_ints)?;
    define_prop_str(ctx, result.raw, "changes", changes_val)?;
    let rowid_val = integer_to_js(ctx, last_insert_rowid, read_big_ints)?;
    define_prop_str(ctx, result.raw, "lastInsertRowid", rowid_val)?;
    Ok(result.into_raw())
}

#[op2]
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

#[op2]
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

#[op2]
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

fn new_object_raw<'ctx>(ctx: &'ctx Ctx<'_>) -> Result<OwnedJsValue<'ctx>, JsError> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and `JS_NewObject` returns an owned JSValue or exception.
    let raw = unsafe { qjs::JS_NewObject(ctx_ptr) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(take_qjs_exception(ctx, "failed to allocate SQLite object"));
    }
    Ok(OwnedJsValue::new(ctx_ptr, raw))
}

fn new_array_raw<'ctx>(ctx: &'ctx Ctx<'_>) -> Result<OwnedJsValue<'ctx>, JsError> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and `JS_NewArray` returns an owned JSValue or exception.
    let raw = unsafe { qjs::JS_NewArray(ctx_ptr) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(take_qjs_exception(ctx, "failed to allocate SQLite array"));
    }
    Ok(OwnedJsValue::new(ctx_ptr, raw))
}

fn get_property_uint32<'ctx>(
    ctx: &'ctx Ctx<'_>,
    array: qjs::JSValue,
    index: u32,
) -> Result<OwnedJsValue<'ctx>, JsError> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and `array` is a rooted object in `ctx`.
    let raw = unsafe { qjs::JS_GetPropertyUint32(ctx_ptr, array, index) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(take_qjs_exception(
            ctx,
            "failed to read SQLite parameter element",
        ));
    }
    Ok(OwnedJsValue::new(ctx_ptr, raw))
}

fn define_prop_str(
    ctx: &Ctx<'_>,
    object: qjs::JSValue,
    key: &str,
    value: qjs::JSValue,
) -> Result<(), JsError> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let Ok(len) = qjs::size_t::try_from(key.len()) else {
        // SAFETY: `value` is owned by this function and was not consumed.
        unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
        return Err(JsError::generic("property name exceeds platform size_t"));
    };
    // SAFETY: `ctx_ptr` is live and `key` points to `len` valid UTF-8 bytes.
    let atom = unsafe { qjs::JS_NewAtomLen(ctx_ptr, key.as_ptr().cast(), len) };
    if atom == qjs::JS_ATOM_NULL {
        // SAFETY: `value` is owned by this function and was not consumed.
        unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
        return Err(take_qjs_exception(ctx, "failed to allocate property atom"));
    }
    // SAFETY: `ctx_ptr` is live, `object` is a live object in `ctx`, `atom` is live,
    // and `JS_DefinePropertyValue` unconditionally consumes `value`.
    let result =
        unsafe { qjs::JS_DefinePropertyValue(ctx_ptr, object, atom, value, DEFINE_PROP_FLAGS) };
    // SAFETY: `atom` is owned by this function and not consumed by `JS_DefinePropertyValue`.
    unsafe { qjs::JS_FreeAtom(ctx_ptr, atom) };
    if result < 0 {
        return Err(take_qjs_exception(ctx, "failed to define SQLite property"));
    }
    Ok(())
}

fn bind_js_params(
    ctx: &Ctx<'_>,
    raw: *mut ffi::sqlite3_stmt,
    connection: &Rc<RefCell<Connection>>,
    bindings: qjs::JSValue,
    indexed: bool,
) -> Result<(), JsError> {
    // SAFETY: `raw` is a live prepared statement guarded by `BusyGuard`.
    unsafe {
        ffi::sqlite3_reset(raw);
        ffi::sqlite3_clear_bindings(raw);
    }
    // SAFETY: `JS_IsUndefined` and `JS_IsNull` only inspect the value tag.
    if unsafe { qjs::JS_IsUndefined(bindings) || qjs::JS_IsNull(bindings) } {
        return Ok(());
    }
    let mut len: i64 = 0;
    // SAFETY: `ctx` is live and `bindings` is a rooted argument value.
    if unsafe { qjs::JS_GetLength(ctx.as_raw().as_ptr(), bindings, &raw mut len) } < 0 {
        return Err(take_qjs_exception(
            ctx,
            "failed to read SQLite parameter array length",
        ));
    }
    let len = u32::try_from(len)
        .map_err(|_| JsError::range_error("SQLite parameter array length out of range"))?;
    if indexed {
        let mut offset = 0_u32;
        while offset + 1 < len {
            let idx_val = get_property_uint32(ctx, bindings, offset)?;
            let param_index = u32::from_qjs(ctx, idx_val.raw)?;
            let val = get_property_uint32(ctx, bindings, offset + 1)?;
            bind_js_value(ctx, raw, connection, param_index, val.raw)?;
            offset += 2;
        }
    } else {
        for offset in 0..len {
            let val = get_property_uint32(ctx, bindings, offset)?;
            let param_index = offset
                .checked_add(1)
                .ok_or_else(|| JsError::range_error("SQLite parameter index overflow"))?;
            bind_js_value(ctx, raw, connection, param_index, val.raw)?;
        }
    }
    Ok(())
}

#[expect(
    clippy::cast_possible_wrap,
    reason = "SQLite parameter indices fit in positive c_int"
)]
fn bind_js_value(
    ctx: &Ctx<'_>,
    raw: *mut ffi::sqlite3_stmt,
    connection: &Rc<RefCell<Connection>>,
    index: u32,
    value: qjs::JSValue,
) -> Result<(), JsError> {
    let idx = index as c_int;
    let rc = match value_tag(value) {
        qjs::JS_TAG_INT => {
            // SAFETY: tag verified as `JS_TAG_INT`; Node binds all JS numbers as doubles.
            let number = f64::from(unsafe { qjs::JS_VALUE_GET_INT(value) });
            // SAFETY: `raw` is a live prepared statement and SQLite validates `idx`.
            unsafe { ffi::sqlite3_bind_double(raw, idx, number) }
        }
        qjs::JS_TAG_FLOAT64 => {
            // SAFETY: tag verified as `JS_TAG_FLOAT64`.
            let number = unsafe { qjs::JS_VALUE_GET_FLOAT64(value) };
            // SAFETY: `raw` is a live prepared statement and SQLite validates `idx`.
            unsafe { ffi::sqlite3_bind_double(raw, idx, number) }
        }
        qjs::JS_TAG_STRING | qjs::JS_TAG_STRING_ROPE => {
            let text = JsStrGuard::from_qjs(ctx, value)?;
            let s = text.as_str();
            // SAFETY: `raw` is live, `s` is valid UTF-8 for the duration of the call,
            // and `SQLITE_TRANSIENT` copies `s` before returning.
            unsafe {
                ffi::sqlite3_bind_text64(
                    raw,
                    idx,
                    s.as_ptr().cast::<c_char>(),
                    s.len() as u64,
                    ffi::SQLITE_TRANSIENT(),
                    callbacks::UTF8,
                )
            }
        }
        qjs::JS_TAG_NULL | qjs::JS_TAG_UNDEFINED => {
            // SAFETY: `raw` is a live prepared statement and SQLite validates `idx`.
            unsafe { ffi::sqlite3_bind_null(raw, idx) }
        }
        qjs::JS_TAG_BOOL => {
            // SAFETY: tag verified as `JS_TAG_BOOL`.
            let flag = unsafe { qjs::JS_VALUE_GET_BOOL(value) };
            // SAFETY: `raw` is a live prepared statement and SQLite validates `idx`.
            unsafe { ffi::sqlite3_bind_int64(raw, idx, i64::from(flag)) }
        }
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => {
            let integer = from_qjs_bigint::<i64>(ctx, value).map_err(|_| {
                JsError::type_error("BigInt value is too large to bind.")
                    .with_property("code", "ERR_INVALID_ARG_VALUE")
            })?;
            // SAFETY: `raw` is a live prepared statement and SQLite validates `idx`.
            unsafe { ffi::sqlite3_bind_int64(raw, idx, integer) }
        }
        qjs::JS_TAG_OBJECT => {
            let Some(slice_ptr) = buffer_view_raw(ctx, value) else {
                return Err(unbindable_error(index));
            };
            // SAFETY: `slice_ptr` points to the live backing bytes of the rooted JS
            // ArrayBuffer/TypedArray/DataView for the duration of this call, and
            // `SQLITE_TRANSIENT` copies them before returning.
            let bytes = unsafe { slice_ptr.as_ref() };
            // SAFETY: `raw` is live, `bytes` is valid for the call, and `SQLITE_TRANSIENT`
            // copies before returning.
            unsafe {
                ffi::sqlite3_bind_blob64(
                    raw,
                    idx,
                    bytes.as_ptr().cast::<c_void>(),
                    bytes.len() as u64,
                    ffi::SQLITE_TRANSIENT(),
                )
            }
        }
        _ => return Err(unbindable_error(index)),
    };
    check(rc, &connection.borrow()).map_err(JsErrorBox::into_op_error)
}

fn unbindable_error(index: u32) -> JsError {
    JsError::type_error(format!(
        "Provided value cannot be bound to SQLite parameter {index}."
    ))
    .with_property("code", "ERR_INVALID_ARG_TYPE")
}

fn buffer_view_raw(ctx: &Ctx<'_>, value: qjs::JSValue) -> Option<ptr::NonNull<[u8]>> {
    // SAFETY: `JS_IsArrayBuffer` only inspects the class id of an object value.
    if unsafe { qjs::JS_IsArrayBuffer(value) } {
        return array_buffer_raw(ctx, value);
    }
    // SAFETY: `JS_GetTypedArrayType` only inspects the class id of an object value.
    if unsafe { qjs::JS_GetTypedArrayType(value) } >= 0 {
        return typed_array_raw_inner(ctx, value, false);
    }
    // SAFETY: `JS_IsDataView` only inspects the class id of an object value.
    if unsafe { qjs::JS_IsDataView(value) } {
        return data_view_raw(ctx, value, false);
    }
    None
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

fn column_name_atom(
    ctx: &Ctx<'_>,
    raw: *mut ffi::sqlite3_stmt,
    index: c_int,
) -> Result<qjs::JSAtom, JsError> {
    // SAFETY: `raw` is a live prepared statement and `index` is within its column count.
    let pointer = unsafe { ffi::sqlite3_column_name(raw, index) };
    let bytes = if pointer.is_null() {
        &[][..]
    } else {
        // SAFETY: non-null SQLite column name is NUL-terminated while the statement lives.
        unsafe { CStr::from_ptr(pointer) }.to_bytes()
    };
    let text = String::from_utf8_lossy(bytes);
    let utf8 = text.as_bytes();
    let len = qjs::size_t::try_from(utf8.len())
        .map_err(|_| JsError::generic("column name length exceeds platform size_t"))?;
    // SAFETY: `ctx` is live and `utf8` points to `len` valid UTF-8 bytes.
    let atom = unsafe { qjs::JS_NewAtomLen(ctx.as_raw().as_ptr(), utf8.as_ptr().cast(), len) };
    if atom == qjs::JS_ATOM_NULL {
        return Err(take_qjs_exception(
            ctx,
            "failed to allocate SQLite column atom",
        ));
    }
    Ok(atom)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "column indices are bounded by SQLITE_MAX_COLUMN"
)]
fn read_single_row_qjs(
    ctx: &Ctx<'_>,
    raw: *mut ffi::sqlite3_stmt,
    read_big_ints: bool,
    as_arrays: bool,
) -> Result<qjs::JSValue, JsError> {
    let count = column_count(raw);
    if as_arrays {
        return read_array_row_qjs(ctx, raw, count, read_big_ints);
    }
    let object = new_object_raw(ctx)?;
    let ctx_ptr = ctx.as_raw().as_ptr();
    for index in 0..count {
        let value = column_value_qjs(ctx, raw, index as c_int, read_big_ints)?;
        let atom = match column_name_atom(ctx, raw, index as c_int) {
            Ok(atom) => atom,
            Err(err) => {
                // SAFETY: `value` is owned here and was not consumed.
                unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
                return Err(err);
            }
        };
        // SAFETY: `ctx_ptr` is live, `object.raw` is a live object, `atom` is live,
        // and `JS_DefinePropertyValue` unconditionally consumes `value`.
        let result = unsafe {
            qjs::JS_DefinePropertyValue(ctx_ptr, object.raw, atom, value, DEFINE_PROP_FLAGS)
        };
        // SAFETY: `atom` is owned here and not consumed by `JS_DefinePropertyValue`.
        unsafe { qjs::JS_FreeAtom(ctx_ptr, atom) };
        if result < 0 {
            return Err(take_qjs_exception(
                ctx,
                "failed to define SQLite row property",
            ));
        }
    }
    Ok(object.into_raw())
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "column indices are bounded by SQLITE_MAX_COLUMN"
)]
fn read_array_row_qjs(
    ctx: &Ctx<'_>,
    raw: *mut ffi::sqlite3_stmt,
    count: usize,
    read_big_ints: bool,
) -> Result<qjs::JSValue, JsError> {
    let array = new_array_raw(ctx)?;
    let ctx_ptr = ctx.as_raw().as_ptr();
    for index in 0..count {
        let value = column_value_qjs(ctx, raw, index as c_int, read_big_ints)?;
        // SAFETY: `ctx_ptr` is live, `array.raw` is a live array, and
        // `JS_DefinePropertyValueUint32` unconditionally consumes `value`.
        if unsafe {
            qjs::JS_DefinePropertyValueUint32(
                ctx_ptr,
                array.raw,
                index as u32,
                value,
                DEFINE_PROP_FLAGS,
            )
        } < 0
        {
            return Err(take_qjs_exception(ctx, "failed to set SQLite row element"));
        }
    }
    Ok(array.into_raw())
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "column indices are bounded by SQLITE_MAX_COLUMN"
)]
fn read_object_row_qjs(
    ctx: &Ctx<'_>,
    raw: *mut ffi::sqlite3_stmt,
    column_atoms: &[qjs::JSAtom],
    read_big_ints: bool,
) -> Result<qjs::JSValue, JsError> {
    let object = new_object_raw(ctx)?;
    let ctx_ptr = ctx.as_raw().as_ptr();
    for (index, &atom) in column_atoms.iter().enumerate() {
        let value = column_value_qjs(ctx, raw, index as c_int, read_big_ints)?;
        // SAFETY: `ctx_ptr` is live, `object.raw` is a live object, `atom` is owned by the
        // caller's `OwnedAtoms`, and `JS_DefinePropertyValue` unconditionally consumes `value`.
        if unsafe {
            qjs::JS_DefinePropertyValue(ctx_ptr, object.raw, atom, value, DEFINE_PROP_FLAGS)
        } < 0
        {
            return Err(take_qjs_exception(
                ctx,
                "failed to define SQLite row property",
            ));
        }
    }
    Ok(object.into_raw())
}

fn integer_to_js(
    ctx: &Ctx<'_>,
    integer: i64,
    read_big_ints: bool,
) -> Result<qjs::JSValue, JsError> {
    if read_big_ints {
        // SAFETY: `ctx` is live and `JS_NewBigInt64` returns an owned JSValue or exception.
        let val = unsafe { qjs::JS_NewBigInt64(ctx.as_raw().as_ptr(), integer) };
        // SAFETY: `JS_IsException` only inspects the value tag.
        if unsafe { qjs::JS_IsException(val) } {
            return Err(take_qjs_exception(ctx, "failed to allocate SQLite BigInt"));
        }
        return Ok(val);
    }
    if let Ok(int) = i32::try_from(integer) {
        return Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, int));
    }
    if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&integer) {
        return Err(error(
            "ERR_OUT_OF_RANGE",
            &format!("Value is too large to be represented as a JavaScript number: {integer}"),
        )
        .into_op_error());
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "the integer is verified to be within the exact JS safe f64 range"
    )]
    Ok(qjs::JS_NewFloat64(integer as f64))
}

fn column_value_qjs(
    ctx: &Ctx<'_>,
    raw: *mut ffi::sqlite3_stmt,
    column: c_int,
    read_big_ints: bool,
) -> Result<qjs::JSValue, JsError> {
    // SAFETY: the statement is holding a live row and column is in bounds.
    let kind = unsafe { ffi::sqlite3_column_type(raw, column) };
    match kind {
        ffi::SQLITE_INTEGER => {
            // SAFETY: same live row and column.
            let integer = unsafe { ffi::sqlite3_column_int64(raw, column) };
            integer_to_js(ctx, integer, read_big_ints)
        }
        ffi::SQLITE_FLOAT => {
            // SAFETY: same live row and column.
            Ok(qjs::JS_NewFloat64(unsafe {
                ffi::sqlite3_column_double(raw, column)
            }))
        }
        ffi::SQLITE_TEXT => {
            // SAFETY: these accesses borrow text from the live row until the
            // statement advances. QuickJS copies the bytes immediately below.
            let bytes = unsafe {
                let text = ffi::sqlite3_column_text(raw, column);
                callbacks::slice(text, ffi::sqlite3_column_bytes(raw, column))
            };
            let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
            let text = String::from_utf8_lossy(bytes);
            let utf8 = text.as_bytes();
            let len = qjs::size_t::try_from(utf8.len())
                .map_err(|_| JsError::generic("SQLite text length exceeds platform size_t"))?;
            // SAFETY: `ctx` is live and `utf8` points to `len` valid UTF-8 bytes.
            let val =
                unsafe { qjs::JS_NewStringLen(ctx.as_raw().as_ptr(), utf8.as_ptr().cast(), len) };
            // SAFETY: `JS_IsException` only inspects the value tag.
            if unsafe { qjs::JS_IsException(val) } {
                return Err(take_qjs_exception(ctx, "failed to allocate SQLite string"));
            }
            Ok(val)
        }
        ffi::SQLITE_BLOB => {
            // SAFETY: these accesses borrow the blob from the current row, and
            // `JS_NewUint8ArrayCopy` copies the bytes immediately into QuickJS.
            let bytes = unsafe {
                let blob = ffi::sqlite3_column_blob(raw, column);
                callbacks::slice(blob.cast(), ffi::sqlite3_column_bytes(raw, column))
            };
            let len = qjs::size_t::try_from(bytes.len())
                .map_err(|_| JsError::generic("SQLite blob length exceeds platform size_t"))?;
            let ptr = if len == 0 {
                ptr::null()
            } else {
                bytes.as_ptr()
            };
            // SAFETY: `ctx` is live and `ptr` is null for `len == 0` or points to `len`
            // initialized bytes for the duration of the copy.
            let val = unsafe { qjs::JS_NewUint8ArrayCopy(ctx.as_raw().as_ptr(), ptr, len) };
            // SAFETY: `JS_IsException` only inspects the value tag.
            if unsafe { qjs::JS_IsException(val) } {
                return Err(take_qjs_exception(
                    ctx,
                    "failed to allocate SQLite blob Uint8Array",
                ));
            }
            Ok(val)
        }
        _ => Ok(qjs::JS_NULL),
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
