use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;
use std::rc::Rc;
use std::time::Duration;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, ffi};
use rustc_hash::FxHashMap;
use thinpack_engine::OpState;
use thinpack_ops::{JsErrorBox, OpDecl, op2};

use crate::callbacks::{self, OwnedCallback};
use crate::errors::{error, errstr, rusqlite_error, sqlite_error};

mod authorizer;
mod backup;
mod extras;
mod functions;
mod modules;
mod session;
mod statement;

pub(crate) const OPS: &[OpDecl] = &[
    op_sqlite_open(),
    op_sqlite_close(),
    op_sqlite_exec(),
    statement::op_sqlite_prepare(),
    statement::op_sqlite_finalize(),
    statement::op_sqlite_parameter_names(),
    statement::op_sqlite_clear_bindings(),
    statement::op_sqlite_bind_null(),
    statement::op_sqlite_bind_integer(),
    statement::op_sqlite_bind_real(),
    statement::op_sqlite_bind_text(),
    statement::op_sqlite_bind_blob(),
    statement::op_sqlite_step(),
    statement::op_sqlite_all(),
    statement::op_sqlite_reset(),
    statement::op_sqlite_columns(),
    statement::op_sqlite_changes(),
    op_sqlite_is_autocommit(),
    statement::op_sqlite_expanded_sql(),
    functions::op_sqlite_create_function(),
    session::op_sqlite_session_create(),
    session::op_sqlite_session_changeset(),
    session::op_sqlite_session_close(),
    session::op_sqlite_apply_changeset(),
    backup::op_sqlite_backup(),
    extras::op_sqlite_location(),
    extras::op_sqlite_limit(),
    extras::op_sqlite_set_limit(),
    extras::op_sqlite_serialize(),
    extras::op_sqlite_deserialize(),
    extras::op_sqlite_enable_defensive(),
    extras::op_sqlite_enable_load_extension(),
    extras::op_sqlite_load_extension(),
    statement::op_sqlite_statement_status(),
    statement::op_sqlite_statement_reset_status(),
    authorizer::op_sqlite_set_authorizer(),
    modules::op_sqlite_create_module(),
];

/// Owns every SQLite resource the module keeps alive. Field drop order ensures
/// statements finalize and sessions delete before connections close, and
/// authorizers outlive their connection.
#[derive(Default)]
pub(crate) struct Resources {
    next_connection: u32,
    next_statement: u32,
    next_session: u32,
    statements: FxHashMap<u32, PreparedStatement>,
    sessions: FxHashMap<u32, Session>,
    connections: FxHashMap<u32, Rc<RefCell<Connection>>>,
    authorizers: FxHashMap<u32, Box<Authorizer>>,
}

struct PreparedStatement {
    connection: Rc<RefCell<Connection>>,
    raw: *mut ffi::sqlite3_stmt,
    busy: bool,
}

impl Drop for PreparedStatement {
    fn drop(&mut self) {
        // SAFETY: `raw` comes from `sqlite3_prepare_v3` and is finalized exactly
        // once, since the statement is owned solely by `Resources::statements`.
        unsafe { ffi::sqlite3_finalize(self.raw) };
    }
}

struct Session {
    connection: Rc<RefCell<Connection>>,
    raw: *mut ffi::sqlite3_session,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: `raw` comes from `sqlite3session_create` and is deleted exactly
        // once, here, since the session is owned solely by `Resources::sessions`.
        unsafe { ffi::sqlite3session_delete(self.raw) };
    }
}

struct Authorizer {
    function: OwnedCallback,
}

impl Resources {
    fn connection(&self, id: u32) -> Result<Rc<RefCell<Connection>>, JsErrorBox> {
        self.connections
            .get(&id)
            .cloned()
            .ok_or_else(|| error("ERR_INVALID_STATE", "database is not open"))
    }

    fn statement(&self, id: u32) -> Result<&PreparedStatement, JsErrorBox> {
        self.statements
            .get(&id)
            .ok_or_else(|| error("ERR_INVALID_STATE", "statement has been finalized"))
    }

    fn statement_mut(&mut self, id: u32) -> Result<&mut PreparedStatement, JsErrorBox> {
        self.statements
            .get_mut(&id)
            .ok_or_else(|| error("ERR_INVALID_STATE", "statement has been finalized"))
    }

    fn add_connection(&mut self, connection: Connection) -> u32 {
        self.next_connection += 1;
        self.connections
            .insert(self.next_connection, Rc::new(RefCell::new(connection)));
        self.next_connection
    }

    fn add_statement(&mut self, statement: PreparedStatement) -> u32 {
        self.next_statement += 1;
        self.statements.insert(self.next_statement, statement);
        self.next_statement
    }

    fn add_session(&mut self, session: Session) -> u32 {
        self.next_session += 1;
        self.sessions.insert(self.next_session, session);
        self.next_session
    }

    fn finalize_statement(&mut self, id: u32) -> Result<(), JsErrorBox> {
        match self.statements.get(&id) {
            Some(statement) if statement.busy => Err(error(
                "ERR_INVALID_STATE",
                "statement is already being executed",
            )),
            _ => {
                self.statements.remove(&id);
                Ok(())
            }
        }
    }

    fn close_connection(&mut self, id: u32) -> Result<(), JsErrorBox> {
        let Some(connection) = self.connections.get(&id).cloned() else {
            return Ok(());
        };
        if self
            .statements
            .values()
            .any(|statement| statement.busy && Rc::ptr_eq(&statement.connection, &connection))
        {
            return Err(error(
                "ERR_INVALID_STATE",
                "database cannot be closed while in a callback",
            ));
        }
        {
            let conn = connection.borrow();
            // SAFETY: the connection is still registered here; detaching the
            // authorizer before its box is dropped below keeps the callback from
            // outliving the data SQLite points it at.
            unsafe {
                ffi::sqlite3_set_authorizer(conn.handle(), None, ptr::null_mut());
            }
        }
        self.authorizers.remove(&id);
        self.connections.remove(&id);
        self.sessions
            .retain(|_, session| !Rc::ptr_eq(&session.connection, &connection));
        self.statements
            .retain(|_, statement| !Rc::ptr_eq(&statement.connection, &connection));
        Ok(())
    }
}

#[op2(fast)]
#[expect(
    clippy::fn_params_excessive_bools,
    clippy::too_many_arguments,
    reason = "each boolean is one independent `node:sqlite` open option"
)]
fn op_sqlite_open(
    state: &mut OpState,
    #[string] path: &str,
    read_only: bool,
    foreign_keys: bool,
    double_quoted_strings: bool,
    defensive: bool,
    allow_extension: bool,
    #[smi] timeout: u32,
) -> Result<u32, JsErrorBox> {
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    };
    let connection = Connection::open_with_flags(path, flags).map_err(rusqlite_error)?;
    if allow_extension {
        // SAFETY: `allow_extension` was explicitly requested by the caller.
        unsafe { connection.load_extension_enable() }.map_err(rusqlite_error)?;
    } else {
        connection
            .load_extension_disable()
            .map_err(rusqlite_error)?;
    }
    connection
        .busy_timeout(Duration::from_millis(timeout.into()))
        .map_err(rusqlite_error)?;
    connection
        .execute_batch(if foreign_keys {
            "PRAGMA foreign_keys = ON"
        } else {
            "PRAGMA foreign_keys = OFF"
        })
        .map_err(rusqlite_error)?;

    for (config, active) in [
        (DbConfig::SQLITE_DBCONFIG_DQS_DML, double_quoted_strings),
        (DbConfig::SQLITE_DBCONFIG_DQS_DDL, double_quoted_strings),
        (DbConfig::SQLITE_DBCONFIG_DEFENSIVE, defensive),
    ] {
        connection
            .set_db_config(config, active)
            .map_err(rusqlite_error)?;
    }

    Ok(state.borrow_mut::<Resources>().add_connection(connection))
}

#[op2(fast)]
fn op_sqlite_close(state: &mut OpState, #[smi] id: u32) -> Result<(), JsErrorBox> {
    state.borrow_mut::<Resources>().close_connection(id)
}

#[op2(nofast)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "op2 shared OpState parameter must be owned by value"
)]
fn op_sqlite_exec(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[string] sql: &str,
) -> Result<(), JsErrorBox> {
    let sql = CString::new(sql).map_err(|_| {
        error(
            "ERR_INVALID_ARG_VALUE",
            "The SQL query contains a null byte.",
        )
    })?;
    let connection = { state.borrow().borrow::<Resources>().connection(id)? };
    // SAFETY: `connection` is kept alive by the local `Rc` for the whole op,
    // and releasing the `RefCell` borrow lets JS callbacks re-enter the DB.
    let handle = unsafe { connection.borrow().handle() };
    let mut message: *mut c_char = ptr::null_mut();
    let rc = {
        let _installed = callbacks::install(&state);
        // SAFETY: `handle` and `sql` are alive for the whole call, and
        // `message` is only written by SQLite.
        unsafe {
            ffi::sqlite3_exec(
                handle,
                sql.as_ptr(),
                None,
                ptr::null_mut(),
                &raw mut message,
            )
        }
    };
    let failure = if rc == ffi::SQLITE_OK {
        None
    } else {
        let text = if message.is_null() {
            None
        } else {
            // SAFETY: the null case is handled above; SQLite returns a
            // NUL-terminated message allocated with `sqlite3_malloc`.
            let text = unsafe { CStr::from_ptr(message) }
                .to_string_lossy()
                .into_owned();
            // SAFETY: `message` was allocated by `sqlite3_exec` and is freed
            // exactly once here.
            unsafe { ffi::sqlite3_free(message.cast::<c_void>()) };
            Some(text)
        };
        Some(sqlite_error(rc, &text.unwrap_or_else(|| errstr(rc))))
    };
    callbacks::finish(&state, failure)
}

#[op2(fast)]
fn op_sqlite_is_autocommit(state: &OpState, #[smi] id: u32) -> Result<bool, JsErrorBox> {
    let connection = state.borrow::<Resources>().connection(id)?;
    Ok(connection.borrow().is_autocommit())
}

#[cfg(test)]
mod tests;
