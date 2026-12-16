use std::ffi::{CStr, CString};

use rusqlite::config::DbConfig;
use rusqlite::ffi;
use rusqlite::limits::Limit;
use thinpack_engine::OpState;
use thinpack_ops::{JsErrorBox, op2};

use super::Resources;
use crate::errors::{error, rusqlite_error};

fn limit_kind(code: i32) -> Result<Limit, JsErrorBox> {
    match code {
        ffi::SQLITE_LIMIT_LENGTH => Ok(Limit::SQLITE_LIMIT_LENGTH),
        ffi::SQLITE_LIMIT_SQL_LENGTH => Ok(Limit::SQLITE_LIMIT_SQL_LENGTH),
        ffi::SQLITE_LIMIT_COLUMN => Ok(Limit::SQLITE_LIMIT_COLUMN),
        ffi::SQLITE_LIMIT_EXPR_DEPTH => Ok(Limit::SQLITE_LIMIT_EXPR_DEPTH),
        ffi::SQLITE_LIMIT_COMPOUND_SELECT => Ok(Limit::SQLITE_LIMIT_COMPOUND_SELECT),
        ffi::SQLITE_LIMIT_VDBE_OP => Ok(Limit::SQLITE_LIMIT_VDBE_OP),
        ffi::SQLITE_LIMIT_FUNCTION_ARG => Ok(Limit::SQLITE_LIMIT_FUNCTION_ARG),
        ffi::SQLITE_LIMIT_ATTACHED => Ok(Limit::SQLITE_LIMIT_ATTACHED),
        ffi::SQLITE_LIMIT_LIKE_PATTERN_LENGTH => Ok(Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH),
        ffi::SQLITE_LIMIT_VARIABLE_NUMBER => Ok(Limit::SQLITE_LIMIT_VARIABLE_NUMBER),
        ffi::SQLITE_LIMIT_TRIGGER_DEPTH => Ok(Limit::SQLITE_LIMIT_TRIGGER_DEPTH),
        ffi::SQLITE_LIMIT_WORKER_THREADS => Ok(Limit::SQLITE_LIMIT_WORKER_THREADS),
        _ => Err(error("ERR_INVALID_ARG_VALUE", "invalid SQLite limit code")),
    }
}

#[op2]
#[string]
pub(super) fn op_sqlite_location(
    state: &OpState,
    #[smi] id: u32,
    #[string] database: &str,
) -> Result<Option<String>, JsErrorBox> {
    let connection = state.borrow::<Resources>().connection(id)?;
    let name = CString::new(database).map_err(|_| {
        error(
            "ERR_INVALID_ARG_VALUE",
            "The database name contains a null byte.",
        )
    })?;
    let conn = connection.borrow();
    // SAFETY: the connection is alive for the whole op and `name` is
    // NUL-terminated, so the returned filename stays valid until the schema is
    // changed or the connection is closed.
    let path = unsafe { ffi::sqlite3_db_filename(conn.handle(), name.as_ptr()) };
    if path.is_null() {
        return Ok(None);
    }
    // SAFETY: the null case is handled above; SQLite owns the NUL-terminated
    // filename for at least as long as the connection is open.
    let path = unsafe { CStr::from_ptr(path) }
        .to_string_lossy()
        .into_owned();
    Ok((!path.is_empty()).then_some(path))
}

#[op2(fast)]
pub(super) fn op_sqlite_limit(
    state: &OpState,
    #[smi] id: u32,
    limit: i32,
) -> Result<i32, JsErrorBox> {
    let connection = state.borrow::<Resources>().connection(id)?;
    let kind = limit_kind(limit)?;
    connection.borrow().limit(kind).map_err(rusqlite_error)
}

#[op2(fast)]
pub(super) fn op_sqlite_set_limit(
    state: &OpState,
    #[smi] id: u32,
    limit: i32,
    value: i32,
) -> Result<i32, JsErrorBox> {
    let connection = state.borrow::<Resources>().connection(id)?;
    let kind = limit_kind(limit)?;
    connection
        .borrow()
        .set_limit(kind, value)
        .map_err(rusqlite_error)
}

#[op2]
#[buffer]
pub(super) fn op_sqlite_serialize(
    state: &OpState,
    #[smi] id: u32,
    #[string] database: &str,
) -> Result<Box<[u8]>, JsErrorBox> {
    if database.contains('\0') {
        return Err(error(
            "ERR_INVALID_ARG_VALUE",
            "The database name contains a null byte.",
        ));
    }
    let connection = state.borrow::<Resources>().connection(id)?;
    let mut conn = connection
        .try_borrow_mut()
        .map_err(|_| error("ERR_INVALID_STATE", "database is busy"))?;
    let data = conn.serialize(database).map_err(rusqlite_error)?;
    Ok(data.to_vec().into_boxed_slice())
}

#[op2(fast)]
pub(super) fn op_sqlite_deserialize(
    state: &OpState,
    #[smi] id: u32,
    #[buffer] data: &[u8],
    #[string] database: &str,
    read_only: bool,
) -> Result<(), JsErrorBox> {
    if database.contains('\0') {
        return Err(error(
            "ERR_INVALID_ARG_VALUE",
            "The database name contains a null byte.",
        ));
    }
    let connection = state.borrow::<Resources>().connection(id)?;
    let mut conn = connection
        .try_borrow_mut()
        .map_err(|_| error("ERR_INVALID_STATE", "database is busy"))?;
    conn.deserialize_read_exact(database, data, data.len(), read_only)
        .map_err(rusqlite_error)
}

#[op2(fast)]
pub(super) fn op_sqlite_enable_defensive(
    state: &OpState,
    #[smi] id: u32,
    enable: bool,
) -> Result<(), JsErrorBox> {
    let connection = state.borrow::<Resources>().connection(id)?;
    connection
        .borrow()
        .set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, enable)
        .map_err(rusqlite_error)?;
    Ok(())
}

#[op2(fast)]
pub(super) fn op_sqlite_enable_load_extension(
    state: &OpState,
    #[smi] id: u32,
    enable: bool,
) -> Result<(), JsErrorBox> {
    let connection = state.borrow::<Resources>().connection(id)?;
    let conn = connection.borrow();
    let result = if enable {
        // SAFETY: `sqlite.js` verified `allowExtension` was enabled at creation.
        unsafe { conn.load_extension_enable() }
    } else {
        conn.load_extension_disable()
    };
    result.map_err(rusqlite_error)
}

#[op2]
pub(super) fn op_sqlite_load_extension(
    state: &OpState,
    #[smi] id: u32,
    #[string] path: &str,
    #[string] entry: Option<&str>,
) -> Result<(), JsErrorBox> {
    if path.contains('\0') {
        return Err(error(
            "ERR_INVALID_ARG_VALUE",
            "The extension path contains a null byte.",
        ));
    }
    if entry.is_some_and(|entry| entry.contains('\0')) {
        return Err(error(
            "ERR_INVALID_ARG_VALUE",
            "The entry point contains a null byte.",
        ));
    }
    let connection = state.borrow::<Resources>().connection(id)?;
    // SAFETY: `sqlite.js` verified `allowExtension` was enabled at creation.
    unsafe { connection.borrow().load_extension(path, entry) }.map_err(|cause| match cause {
        rusqlite::Error::SqliteFailure(_, Some(detail)) if !detail.is_empty() => {
            error("ERR_LOAD_SQLITE_EXTENSION", &detail)
        }
        _ => error(
            "ERR_LOAD_SQLITE_EXTENSION",
            "failed to load the SQLite extension",
        ),
    })
}
