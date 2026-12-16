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
mod tests {
    use std::cell::RefCell;
    use std::fmt;
    use std::rc::Rc;

    use thinpack_engine::{
        CallbackId, EngineBackend, EngineError, ExceptionInfo, Extension, HostCallbackError,
        HostCallbacks, InstalledOp, ModuleLoader, ModuleStatus, OpError, OpValue, PromiseId,
        RuntimeCore,
    };

    use super::OPS;
    use crate::callbacks::Pending;
    use crate::resources::Resources;

    #[derive(Debug)]
    struct TestError;

    impl fmt::Display for TestError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("test error")
        }
    }

    impl std::error::Error for TestError {}

    impl EngineError for TestError {
        fn exception(&self) -> Option<&ExceptionInfo> {
            None
        }
    }

    #[derive(Default)]
    struct RecordingHost {
        released: RefCell<Vec<u32>>,
    }

    impl RecordingHost {
        fn take_released(&self) -> Vec<u32> {
            std::mem::take(&mut *self.released.borrow_mut())
        }
    }

    impl HostCallbacks for RecordingHost {
        fn call_callback(
            &self,
            _callback: CallbackId,
            _args: &[OpValue],
        ) -> Result<OpValue, HostCallbackError> {
            Ok(OpValue::Number(0.0))
        }

        fn release_callback(&self, callback: CallbackId) {
            self.released.borrow_mut().push(callback.0);
        }
    }

    struct TestRuntime {
        host: Rc<RecordingHost>,
        ops: Vec<InstalledOp>,
    }

    struct TestBackend;

    impl EngineBackend for TestBackend {
        type Runtime = TestRuntime;
        type Error = TestError;

        fn create_runtime(&mut self) -> Result<Self::Runtime, Self::Error> {
            Ok(TestRuntime {
                host: Rc::new(RecordingHost::default()),
                ops: Vec::new(),
            })
        }

        fn host(&self, runtime: &Self::Runtime) -> Option<Rc<dyn HostCallbacks>> {
            let host = Rc::clone(&runtime.host);
            Some(host)
        }

        fn install_ops(
            &mut self,
            runtime: &mut Self::Runtime,
            bindings: &[InstalledOp],
        ) -> Result<(), Self::Error> {
            runtime.ops.extend(bindings.iter().cloned());
            Ok(())
        }

        fn eval_script(
            &mut self,
            _runtime: &mut Self::Runtime,
            _source: &str,
        ) -> Result<OpValue, Self::Error> {
            Ok(OpValue::Void)
        }

        fn register_module(
            &mut self,
            _runtime: &mut Self::Runtime,
            _specifier: &str,
            _source: &str,
        ) -> Result<(), Self::Error> {
            Ok(())
        }

        fn evaluate_module(
            &mut self,
            _runtime: &mut Self::Runtime,
            _specifier: &str,
        ) -> Result<(), Self::Error> {
            Ok(())
        }

        fn module_status(
            &mut self,
            _runtime: &mut Self::Runtime,
            _specifier: &str,
        ) -> Result<ModuleStatus, Self::Error> {
            Ok(ModuleStatus::Evaluated)
        }

        fn set_module_loader(
            &mut self,
            _runtime: &mut Self::Runtime,
            _loader: Rc<dyn ModuleLoader>,
        ) -> Result<(), Self::Error> {
            Ok(())
        }

        fn resolve_promise(
            &mut self,
            _runtime: &mut Self::Runtime,
            _promise: PromiseId,
            _value: OpValue,
        ) -> Result<(), Self::Error> {
            Ok(())
        }

        fn reject_promise(
            &mut self,
            _runtime: &mut Self::Runtime,
            _promise: PromiseId,
            _error: OpError,
        ) -> Result<(), Self::Error> {
            Ok(())
        }

        fn drain_jobs(&mut self, _runtime: &mut Self::Runtime) -> Result<usize, Self::Error> {
            Ok(0)
        }
    }

    struct Harness {
        core: RuntimeCore<TestBackend>,
    }

    impl Harness {
        fn new() -> Self {
            let mut core = RuntimeCore::new(TestBackend).expect("runtime");
            let extension = Extension {
                name: "test_sqlite",
                ops: std::borrow::Cow::Borrowed(OPS),
                op_state_fn: Some(Box::new(|state| {
                    state.put(Resources::default());
                    state.put(Pending::default());
                })),
                ..Default::default()
            };
            core.register_extension(extension).expect("extension");
            Self { core }
        }

        fn call(&self, name: &str, args: &[OpValue]) -> OpValue {
            let op = self
                .core
                .runtime()
                .ops
                .iter()
                .find(|op| op.name() == name)
                .unwrap_or_else(|| panic!("missing op {name}"));
            op.invoke_sync(args).expect("sync invoke")
        }

        fn open_memory(&self) -> f64 {
            let OpValue::Number(id) = self.call(
                "op_sqlite_open",
                &[
                    OpValue::Text(":memory:".to_owned()),
                    OpValue::Bool(false),
                    OpValue::Bool(true),
                    OpValue::Bool(false),
                    OpValue::Bool(true),
                    OpValue::Bool(false),
                    OpValue::Number(0.0),
                ],
            ) else {
                panic!("expected db id");
            };
            id
        }

        fn take_released(&self) -> Vec<u32> {
            self.core.runtime().host.take_released()
        }
    }

    #[test]
    fn failed_function_registrations_do_not_double_free_and_release_callbacks() {
        let harness = Harness::new();
        let db = harness.open_memory();
        let overlong = "a".repeat(300);

        // Scalar failure: SQLite invokes `xDestroy` internally on error (>255-byte name).
        let scalar_err = harness.call(
            "op_sqlite_create_function",
            &[
                OpValue::Number(db),
                OpValue::Text(overlong.clone()),
                OpValue::Number(1.0),
                OpValue::Number(0.0),
                OpValue::Bool(false),
                OpValue::Bool(false),
                OpValue::Bool(false),
                OpValue::Number(11.0),
                OpValue::Number(0.0),
                OpValue::Number(0.0),
                OpValue::Null,
                OpValue::Null,
            ],
        );
        assert!(matches!(scalar_err, OpValue::Error(_)));
        assert_eq!(harness.take_released(), vec![11]);

        // Window aggregate failure: SQLite invokes `xDestroy` internally, releasing all 4 callbacks.
        let window_err = harness.call(
            "op_sqlite_create_function",
            &[
                OpValue::Number(db),
                OpValue::Text(overlong),
                OpValue::Number(1.0),
                OpValue::Number(1.0),
                OpValue::Bool(false),
                OpValue::Bool(false),
                OpValue::Bool(false),
                OpValue::Number(21.0),
                OpValue::Number(22.0),
                OpValue::Number(23.0),
                OpValue::Null,
                OpValue::Number(24.0),
            ],
        );
        assert!(matches!(window_err, OpValue::Error(_)));
        let mut released = harness.take_released();
        released.sort_unstable();
        assert_eq!(released, vec![21, 22, 23, 24]);

        let _ = harness.call("op_sqlite_close", &[OpValue::Number(db)]);
    }

    #[test]
    fn authorizer_module_and_function_callbacks_release_on_replace_and_close() {
        let harness = Harness::new();
        let db = harness.open_memory();

        assert_eq!(
            harness.call(
                "op_sqlite_set_authorizer",
                &[OpValue::Number(db), OpValue::Number(101.0)],
            ),
            OpValue::Void
        );
        assert_eq!(harness.take_released(), Vec::<u32>::new());

        // Replacing the authorizer must release the previous callback id.
        assert_eq!(
            harness.call(
                "op_sqlite_set_authorizer",
                &[OpValue::Number(db), OpValue::Number(102.0)],
            ),
            OpValue::Void
        );
        assert_eq!(harness.take_released(), vec![101]);

        // Register a function and a module; overwriting module releases old callback.
        assert_eq!(
            harness.call(
                "op_sqlite_create_function",
                &[
                    OpValue::Number(db),
                    OpValue::Text("my_fn".to_owned()),
                    OpValue::Number(0.0),
                    OpValue::Number(0.0),
                    OpValue::Bool(true),
                    OpValue::Bool(false),
                    OpValue::Bool(false),
                    OpValue::Number(103.0),
                    OpValue::Number(0.0),
                    OpValue::Number(0.0),
                    OpValue::Null,
                    OpValue::Null,
                ],
            ),
            OpValue::Void
        );
        assert_eq!(
            harness.call(
                "op_sqlite_create_module",
                &[
                    OpValue::Number(db),
                    OpValue::Text("my_mod".to_owned()),
                    OpValue::Text("CREATE TABLE x(a INT)".to_owned()),
                    OpValue::Number(104.0),
                ],
            ),
            OpValue::Void
        );
        assert_eq!(
            harness.call(
                "op_sqlite_create_module",
                &[
                    OpValue::Number(db),
                    OpValue::Text("my_mod".to_owned()),
                    OpValue::Text("CREATE TABLE x(a INT)".to_owned()),
                    OpValue::Number(105.0),
                ],
            ),
            OpValue::Void
        );
        assert_eq!(harness.take_released(), vec![104]);

        // Closing the DB must release the remaining authorizer, function, and module callbacks.
        assert_eq!(
            harness.call("op_sqlite_close", &[OpValue::Number(db)]),
            OpValue::Void
        );
        let mut released = harness.take_released();
        released.sort_unstable();
        assert_eq!(released, vec![102, 103, 105]);
    }

    #[test]
    fn all_returns_object_and_array_rows_with_hoisted_columns() {
        let harness = Harness::new();
        let db = harness.open_memory();
        assert_eq!(
            harness.call(
                "op_sqlite_exec",
                &[
                    OpValue::Number(db),
                    OpValue::Text(
                        "CREATE TABLE t(id INTEGER, name TEXT); INSERT INTO t VALUES (1, 'a'), (2, 'b');"
                            .to_owned()
                    ),
                ],
            ),
            OpValue::Void
        );

        let OpValue::Number(stmt) = harness.call(
            "op_sqlite_prepare",
            &[
                OpValue::Number(db),
                OpValue::Text("SELECT id, name FROM t ORDER BY id".to_owned()),
                OpValue::Bool(false),
            ],
        ) else {
            panic!("expected statement id");
        };
        let rows = harness.call(
            "op_sqlite_all",
            &[
                OpValue::Number(stmt),
                OpValue::Bool(false),
                OpValue::Bool(false),
            ],
        );
        assert_eq!(
            rows,
            OpValue::Array(vec![
                OpValue::Object(vec![
                    ("id".to_owned(), OpValue::Number(1.0)),
                    ("name".to_owned(), OpValue::Text("a".to_owned())),
                ]),
                OpValue::Object(vec![
                    ("id".to_owned(), OpValue::Number(2.0)),
                    ("name".to_owned(), OpValue::Text("b".to_owned())),
                ]),
            ])
        );
        let array_rows = harness.call(
            "op_sqlite_all",
            &[
                OpValue::Number(stmt),
                OpValue::Bool(false),
                OpValue::Bool(true),
            ],
        );
        assert_eq!(
            array_rows,
            OpValue::Array(vec![
                OpValue::Array(vec![OpValue::Number(1.0), OpValue::Text("a".to_owned())]),
                OpValue::Array(vec![OpValue::Number(2.0), OpValue::Text("b".to_owned())]),
            ])
        );
        let _ = harness.call("op_sqlite_close", &[OpValue::Number(db)]);
    }

    #[test]
    fn serialize_deserialize_and_backup_handle_errors_cleanly() {
        let harness = Harness::new();
        let db = harness.open_memory();
        assert_eq!(
            harness.call(
                "op_sqlite_exec",
                &[
                    OpValue::Number(db),
                    OpValue::Text(
                        "CREATE TABLE t(id INTEGER); INSERT INTO t VALUES (1);".to_owned()
                    ),
                ],
            ),
            OpValue::Void
        );

        // Serialize -> deserialize roundtrip and error path (invalid schema `"temp"` must not double-free).
        let OpValue::Bytes(snapshot) = harness.call(
            "op_sqlite_serialize",
            &[OpValue::Number(db), OpValue::Text("main".to_owned())],
        ) else {
            panic!("expected serialized bytes");
        };
        assert_ne!(snapshot.len(), 0);

        let invalid_deserialize = harness.call(
            "op_sqlite_deserialize",
            &[
                OpValue::Number(db),
                OpValue::Bytes(snapshot.clone()),
                OpValue::Text("temp".to_owned()),
                OpValue::Bool(false),
            ],
        );
        assert!(matches!(invalid_deserialize, OpValue::Error(_)));

        let db2 = harness.open_memory();
        assert_eq!(
            harness.call(
                "op_sqlite_deserialize",
                &[
                    OpValue::Number(db2),
                    OpValue::Bytes(snapshot),
                    OpValue::Text("main".to_owned()),
                    OpValue::Bool(false),
                ],
            ),
            OpValue::Void
        );

        // Backup error reports destination error cleanly when source schema doesn't exist.
        let backup_err = harness.call(
            "op_sqlite_backup",
            &[
                OpValue::Number(db),
                OpValue::Text(":memory:".to_owned()),
                OpValue::Text("nonexistent_schema".to_owned()),
                OpValue::Text("main".to_owned()),
                OpValue::Number(10.0),
                OpValue::Null,
            ],
        );
        assert!(matches!(backup_err, OpValue::Error(_)));

        let _ = harness.call("op_sqlite_close", &[OpValue::Number(db)]);
        let _ = harness.call("op_sqlite_close", &[OpValue::Number(db2)]);
    }
}
