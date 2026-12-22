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
                OpValue::Text("CREATE TABLE t(id INTEGER); INSERT INTO t VALUES (1);".to_owned()),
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
