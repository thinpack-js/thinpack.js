use std::cell::RefCell;
use std::rc::Rc;

use thinpack_engine::{
    CallbackId, Extension, HostCallbackError, HostCallbacks, OpOutcome, OpValue, RuntimeCore,
};

use super::OPS;
use crate::callbacks::Pending;
use crate::resources::Resources;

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

struct Harness {
    core: RuntimeCore,
    host: Rc<RecordingHost>,
}

impl Harness {
    fn new() -> Self {
        let mut core = RuntimeCore::new().expect("runtime");
        let host = Rc::new(RecordingHost::default());
        let host_cb: Rc<dyn HostCallbacks> = host.clone();
        core.op_state_mut().set_host(host_cb);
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
        Self { core, host }
    }

    fn call(&mut self, name: &str, args: &[OpValue]) -> OpValue {
        let id = self
            .core
            .op_id(name)
            .unwrap_or_else(|| panic!("missing op {name}"));
        match self.core.invoke(id, args.to_vec()).expect("sync invoke") {
            OpOutcome::Value(value) => value,
            OpOutcome::Promise(_) => panic!("expected sync op {name}"),
        }
    }

    fn open_memory(&mut self) -> f64 {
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
        self.host.take_released()
    }
}

#[test]
fn failed_function_registrations_do_not_double_free_and_release_callbacks() {
    let mut harness = Harness::new();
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
    let mut harness = Harness::new();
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
    let mut harness = Harness::new();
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
fn fused_run_and_get_bind_and_return_direct_js_values() {
    let mut harness = Harness::new();
    let db = harness.open_memory();
    let sql = "CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT, raw BLOB)".to_owned();
    assert_eq!(
        harness.call("op_sqlite_exec", &[OpValue::Number(db), OpValue::Text(sql)]),
        OpValue::Void
    );

    let OpValue::Number(insert_stmt) = harness.call(
        "op_sqlite_prepare",
        &[
            OpValue::Number(db),
            OpValue::Text("INSERT INTO items(label, raw) VALUES (?, ?)".to_owned()),
            OpValue::Bool(false),
        ],
    ) else {
        panic!("expected statement id");
    };
    assert_eq!(
        harness.call(
            "op_sqlite_run",
            &[
                OpValue::Number(insert_stmt),
                OpValue::Bool(false),
                OpValue::Array(vec![
                    OpValue::Text("alpha".to_owned()),
                    OpValue::Bytes(vec![1, 2, 3])
                ]),
                OpValue::Bool(false),
            ],
        ),
        OpValue::Object(vec![
            ("changes".to_owned(), OpValue::Number(1.0)),
            ("lastInsertRowid".to_owned(), OpValue::Number(1.0)),
        ])
    );
    assert_eq!(
        harness.call(
            "op_sqlite_run",
            &[
                OpValue::Number(insert_stmt),
                OpValue::Bool(true),
                OpValue::Array(vec![
                    OpValue::Number(1.0),
                    OpValue::Text("beta".to_owned()),
                    OpValue::Number(2.0),
                    OpValue::Bytes(vec![4, 5]),
                ]),
                OpValue::Bool(true),
            ],
        ),
        OpValue::Object(vec![
            ("changes".to_owned(), OpValue::BigInt("1".to_owned())),
            (
                "lastInsertRowid".to_owned(),
                OpValue::BigInt("2".to_owned())
            ),
        ])
    );

    let OpValue::Number(select_stmt) = harness.call(
        "op_sqlite_prepare",
        &[
            OpValue::Number(db),
            OpValue::Text("SELECT id, label, raw FROM items WHERE id = ?".to_owned()),
            OpValue::Bool(false),
        ],
    ) else {
        panic!("expected statement id");
    };
    let get = |h: &mut Harness, id: f64| {
        h.call(
            "op_sqlite_get",
            &[
                OpValue::Number(select_stmt),
                OpValue::Bool(false),
                OpValue::Bool(false),
                OpValue::Array(vec![OpValue::Number(id)]),
                OpValue::Bool(false),
            ],
        )
    };
    assert_eq!(
        get(&mut harness, 2.0),
        OpValue::Object(vec![
            ("id".to_owned(), OpValue::Number(2.0)),
            ("label".to_owned(), OpValue::Text("beta".to_owned())),
            ("raw".to_owned(), OpValue::Bytes(vec![4, 5])),
        ])
    );
    assert_eq!(get(&mut harness, 99.0), OpValue::Void);
    let _ = harness.call("op_sqlite_close", &[OpValue::Number(db)]);
}

#[test]
fn serialize_deserialize_and_backup_handle_errors_cleanly() {
    let mut harness = Harness::new();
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
