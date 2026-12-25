#![allow(
    unused_crate_dependencies,
    reason = "library dependencies belong to thinpack-wasm, not this integration test"
)]

use std::cell::Cell;
use std::ffi::c_void;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use thinpack_wasm::{
    Error, ExternKind, ExternType, FuncType, Function, GlobalType, Imports, ValType, Value,
    WasmEngine, WasmStore,
};

const RETURN_42: [u8; 34] = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f, 0x03,
    0x02, 0x01, 0x00, 0x07, 0x05, 0x01, 0x01, 0x66, 0x00, 0x00, 0x0a, 0x06, 0x01, 0x04, 0x00, 0x41,
    0x2a, 0x0b,
];

const HOST_MEMORY_MODULE: [u8; 85] = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x06, 0x01, 0x60, 0x01, 0x7f, 0x01, 0x7f,
    0x02, 0x0c, 0x01, 0x03, 0x65, 0x6e, 0x76, 0x04, 0x68, 0x6f, 0x73, 0x74, 0x00, 0x00, 0x03, 0x03,
    0x02, 0x00, 0x00, 0x05, 0x04, 0x01, 0x01, 0x01, 0x02, 0x07, 0x18, 0x03, 0x06, 0x6d, 0x65, 0x6d,
    0x6f, 0x72, 0x79, 0x02, 0x00, 0x03, 0x72, 0x75, 0x6e, 0x00, 0x01, 0x05, 0x72, 0x65, 0x61, 0x64,
    0x38, 0x00, 0x02, 0x0a, 0x10, 0x02, 0x06, 0x00, 0x20, 0x00, 0x10, 0x00, 0x0b, 0x07, 0x00, 0x20,
    0x00, 0x2d, 0x00, 0x00, 0x0b,
];

const FUNCREF_TABLE_MODULE: [u8; 49] = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f, 0x03,
    0x02, 0x01, 0x00, 0x04, 0x05, 0x01, 0x70, 0x01, 0x02, 0x04, 0x07, 0x0d, 0x02, 0x01, 0x66, 0x00,
    0x00, 0x05, 0x74, 0x61, 0x62, 0x6c, 0x65, 0x01, 0x00, 0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, 0x2a,
    0x0b,
];

const EXTERNREF_TABLE_MODULE: [u8; 26] = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x04, 0x05, 0x01, 0x6f, 0x01, 0x01, 0x02, 0x07,
    0x09, 0x01, 0x05, 0x74, 0x61, 0x62, 0x6c, 0x65, 0x01, 0x00,
];

const V128_FUNC_MODULE: [u8; 36] = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x60, 0x02, 0x7b, 0x7b, 0x01,
    0x7b, 0x03, 0x02, 0x01, 0x00, 0x07, 0x05, 0x01, 0x01, 0x76, 0x00, 0x00, 0x0a, 0x06, 0x01, 0x04,
    0x00, 0x20, 0x00, 0x0b,
];

// `recurse(n)` has 32 i32 locals and recurses to depth `n`, consuming far more
// than WAMR's old 32 KiB operand stack. The exported memory must keep its
// declared one-page size because the operand stack lives on WAMR's global heap.
const DEEP_STACK_MODULE: [u8; 75] = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x06, 0x01, 0x60, 0x01, 0x7f, 0x01, 0x7f,
    0x03, 0x02, 0x01, 0x00, 0x05, 0x04, 0x01, 0x01, 0x01, 0x01, 0x07, 0x14, 0x02, 0x07, 0x72, 0x65,
    0x63, 0x75, 0x72, 0x73, 0x65, 0x00, 0x00, 0x06, 0x6d, 0x65, 0x6d, 0x6f, 0x72, 0x79, 0x02, 0x00,
    0x0a, 0x19, 0x01, 0x17, 0x01, 0x20, 0x7f, 0x20, 0x00, 0x45, 0x04, 0x7f, 0x41, 0x00, 0x05, 0x20,
    0x00, 0x41, 0x01, 0x6b, 0x10, 0x00, 0x41, 0x01, 0x6a, 0x0b, 0x0b,
];

const GLOBALS_MODULE: [u8; 32] = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x06, 0x0b, 0x02, 0x7f, 0x01, 0x41, 0x07, 0x0b,
    0x7e, 0x00, 0x42, 0x09, 0x0b, 0x07, 0x09, 0x02, 0x01, 0x67, 0x03, 0x00, 0x01, 0x63, 0x03, 0x01,
];

fn engine() -> Option<WasmEngine> {
    let explicit_library =
        std::env::var_os("THINPACK_WAMR_LIB").is_some_and(|value| !value.is_empty());
    match WasmEngine::new() {
        Ok(engine) => Some(engine),
        Err(Error::RuntimeUnavailable(_)) if !explicit_library => {
            eprintln!(
                "skipping thinpack-wasm runtime test: WAMR shared library unavailable \
                 (set THINPACK_WAMR_LIB to a compatible libiwasm)"
            );
            None
        }
        Err(error) => panic!("failed to initialize WAMR: {error}"),
    }
}

fn with_store(test: impl FnOnce(&WasmStore)) {
    let Some(engine) = engine() else {
        return;
    };
    let store = engine.store().expect("store");
    test(&store);
}

fn assert_externref_roundtrip(store: &WasmStore, func: &Function, marker: u8, label: &str) {
    assert_eq!(
        func.call(&[Value::ExternRef(None)])
            .expect("null externref")
            .as_slice(),
        &[Value::ExternRef(None)]
    );
    let info = (&raw const marker).cast_mut().cast::<c_void>();
    let reference = store.extern_ref(info);
    let result = func
        .call(&[Value::ExternRef(Some(reference))])
        .expect(label);
    match result.as_slice() {
        [Value::ExternRef(Some(returned))] => assert_eq!(returned.host_info(), info),
        other => panic!("unexpected {label} result: {other:?}"),
    }
}

#[test]
fn compile_validate_instantiate_and_call() {
    with_store(|store| {
        assert!(store.validate(&RETURN_42));

        let module = store.compile(&RETURN_42).expect("compile");
        assert_eq!(module.imports().len(), 0);
        assert_eq!(module.exports().len(), 1);
        assert_eq!(module.exports()[0].name, "f");
        assert_eq!(
            module.exports()[0].ty,
            ExternType::Func(FuncType::new([], [ValType::I32]))
        );

        let instance = store
            .instantiate(&module, Imports::new())
            .expect("instantiate");
        let function = instance.func("f").expect("export f");
        assert_eq!(function.ty(), &FuncType::new([], [ValType::I32]));
        assert_eq!(
            function.call(&[]).expect("call f").as_slice(),
            &[Value::I32(42)]
        );
        assert!(matches!(
            instance.func("missing"),
            Err(Error::ExportNotFound(_))
        ));
    });
}

#[test]
fn deep_operand_stack_does_not_overflow_or_change_memory_size() {
    with_store(|store| {
        let module = store.compile(&DEEP_STACK_MODULE).expect("compile");
        let instance = store
            .instantiate(&module, Imports::new())
            .expect("instantiate");
        let memory = instance.memory("memory").expect("memory");
        assert_eq!(memory.size(), 1);
        assert_eq!(memory.data_size(), 65_536);
        let recurse = instance.func("recurse").expect("recurse");
        assert_eq!(
            recurse
                .call(&[Value::I32(512)])
                .expect("deep call")
                .as_slice(),
            &[Value::I32(512)]
        );
    });
}

#[test]
fn invalid_module_fails_validation_and_compile() {
    with_store(|store| {
        let invalid = [
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01,
        ];
        assert!(!store.validate(&invalid));
        let error = store.compile(&invalid).expect_err("invalid module");
        assert!(matches!(error, Error::Compile(_)));
        assert_ne!(error.to_string(), "");
        assert!(!store.validate(&[]));
        assert!(matches!(store.compile(&[]), Err(Error::Compile(_))));
    });
}

#[test]
fn host_function_and_memory_operations() {
    with_store(|store| {
        let seen = Rc::new(Cell::new(0));
        let seen_in_callback = Rc::clone(&seen);
        let host = store
            .host_func(
                FuncType::new([ValType::I32], [ValType::I32]),
                move |args| match args {
                    [Value::I32(value)] => {
                        seen_in_callback.set(*value);
                        if *value == 0 {
                            return Err(Error::trap("boom"));
                        }
                        Ok(vec![Value::I32(value * 2)])
                    }
                    _ => Err(Error::trap("unexpected host args")),
                },
            )
            .expect("host function");
        let mut imports = Imports::new();
        imports.define("env", "host", host);

        let module = store.compile(&HOST_MEMORY_MODULE).expect("compile");
        assert_eq!(module.imports().len(), 1);
        assert_eq!(module.imports()[0].module, "env");
        assert_eq!(module.imports()[0].name, "host");
        assert_eq!(
            module.imports()[0].ty,
            ExternType::Func(FuncType::new([ValType::I32], [ValType::I32]))
        );

        let instance = store.instantiate(&module, imports).expect("instantiate");
        let run = instance.func("run").expect("run");
        assert_eq!(
            run.call(&[Value::I32(21)]).expect("run host").as_slice(),
            &[Value::I32(42)]
        );
        assert_eq!(seen.get(), 21);
        let trap = run.call(&[Value::I32(0)]).expect_err("host trap");
        assert!(matches!(trap, Error::Trap { .. }));
        assert!(trap.to_string().contains("boom"));

        let read8 = instance.func("read8").expect("read8");
        let memory = instance.memory("memory").expect("memory");
        assert_eq!(memory.size(), 1);
        assert_eq!(memory.data_size(), 65_536);
        let base = memory.data_ptr();
        assert!(!base.is_null());

        memory.write(10, &[7, 8, 9]).expect("write memory");
        assert_eq!(memory.read(10, 3).expect("read memory"), vec![7, 8, 9]);
        assert_eq!(
            read8.call(&[Value::I32(10)]).expect("read8").as_slice(),
            &[Value::I32(7)]
        );

        assert!(matches!(
            memory.read(65_535, 2),
            Err(Error::MemoryOutOfBounds { .. })
        ));
        assert!(matches!(
            memory.write(65_536, &[1]),
            Err(Error::MemoryOutOfBounds { .. })
        ));

        assert_eq!(memory.data_ptr(), base);
        assert_eq!(memory.read(10, 3).expect("read memory"), vec![7, 8, 9]);
        // Upstream WAMR 2.4.6's wasm-c-api does not expose host-side memory grow.
        assert!(matches!(memory.grow(1), Err(Error::MemoryGrowFailed)));
    });
}

#[test]
fn function_references_and_table_growth() {
    with_store(|store| {
        let module = store.compile(&FUNCREF_TABLE_MODULE).expect("compile");
        let instance = store
            .instantiate(&module, Imports::new())
            .expect("instantiate");
        let function = instance.func("f").expect("f");
        let table = instance.table("table").expect("table");
        assert_eq!(table.ty().element, ValType::FuncRef);
        assert_eq!(table.size(), 2);
        assert_eq!(table.get(0).expect("null slot"), Value::FuncRef(None));

        let reference = function.as_func_ref().expect("funcref");
        table
            .set(0, Value::FuncRef(Some(reference)))
            .expect("set funcref");
        let loaded = table.get(0).expect("get funcref");
        assert!(matches!(loaded, Value::FuncRef(Some(_))));

        assert_eq!(table.grow(2, None), Ok(2));
        assert_eq!(table.size(), 4);
        assert!(matches!(table.get(2), Ok(Value::FuncRef(None))));
        let grown_reference = function.as_func_ref().expect("funcref");
        table
            .set(2, Value::FuncRef(Some(grown_reference)))
            .expect("set grown funcref");
        assert!(matches!(table.get(2), Ok(Value::FuncRef(Some(_)))));
        assert!(matches!(table.get(9), Err(Error::IndexOutOfBounds { .. })));
    });
}

#[test]
fn extern_references_in_tables() {
    with_store(|store| {
        let module = store.compile(&EXTERNREF_TABLE_MODULE).expect("compile");
        let instance = store
            .instantiate(&module, Imports::new())
            .expect("instantiate");
        let table = instance.table("table").expect("table");
        assert_eq!(table.ty().element, ValType::ExternRef);
        assert_eq!(
            table.get(0).expect("null externref"),
            Value::ExternRef(None)
        );

        let marker = 0x1234_u32;
        let host_info = (&raw const marker).cast_mut().cast::<c_void>();
        let reference = store.extern_ref(host_info);
        assert_eq!(reference.host_info(), host_info);
        table
            .set(0, Value::ExternRef(Some(reference.clone())))
            .expect("set externref");
        let loaded = table.get(0).expect("get externref");
        match loaded {
            Value::ExternRef(Some(loaded)) => assert_eq!(loaded.host_info(), host_info),
            other => panic!("unexpected externref value: {other:?}"),
        }
        table
            .set(0, Value::ExternRef(None))
            .expect("clear externref");
        assert_eq!(
            table.get(0).expect("cleared externref"),
            Value::ExternRef(None)
        );
        assert_eq!(
            table.grow(2, Some(Value::ExternRef(Some(reference)))),
            Ok(1)
        );
        assert_eq!(table.size(), 3);
        match table.get(2).expect("grown externref") {
            Value::ExternRef(Some(loaded)) => assert_eq!(loaded.host_info(), host_info),
            other => panic!("unexpected grown externref value: {other:?}"),
        }
    });
}

#[test]
fn v128_function_calls_report_upstream_limit() {
    with_store(|store| {
        let module = store.compile(&V128_FUNC_MODULE).expect("compile");
        let instance = store
            .instantiate(&module, Imports::new())
            .expect("instantiate");
        let function = instance.func("v").expect("v");
        assert_eq!(
            function.ty(),
            &FuncType::new([ValType::V128, ValType::V128], [ValType::V128])
        );
        let value = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210_u128;
        assert!(matches!(
            function.call(&[Value::V128(value), Value::V128(!value)]),
            Err(Error::UnsupportedValue(ValType::V128))
        ));
    });
}

#[test]
fn globals_get_set_and_mutability() {
    with_store(|store| {
        let module = store.compile(&GLOBALS_MODULE).expect("compile");
        let instance = store
            .instantiate(&module, Imports::new())
            .expect("instantiate");
        let global = instance.global("g").expect("g");
        assert_eq!(
            global.ty(),
            GlobalType {
                value: ValType::I32,
                mutable: true
            }
        );
        assert_eq!(global.get().expect("get g"), Value::I32(7));
        global.set(Value::I32(99)).expect("set g");
        assert_eq!(global.get().expect("get updated g"), Value::I32(99));
        assert!(matches!(
            global.set(Value::F32(1.0)),
            Err(Error::TypeMismatch { .. })
        ));

        let constant = instance.global("c").expect("c");
        assert_eq!(constant.get().expect("get c"), Value::I64(9));
        assert!(matches!(
            constant.set(Value::I64(10)),
            Err(Error::ImmutableGlobal)
        ));

        let kinds: Vec<ExternKind> = module
            .exports()
            .iter()
            .map(|export| export.ty.kind())
            .collect();
        assert_eq!(kinds, vec![ExternKind::Global, ExternKind::Global]);
    });
}

#[test]
fn host_global_import_provides_initial_value() {
    with_store(|store| {
        let ty = GlobalType {
            value: ValType::I32,
            mutable: true,
        };
        let global = store.host_global(ty, Value::I32(5)).expect("host global");
        let mut imports = Imports::new();
        imports.define("env", "g", global);

        let module = store
            .compile(&[
                0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01,
                0x7f, 0x02, 0x0a, 0x01, 0x03, 0x65, 0x6e, 0x76, 0x01, 0x67, 0x03, 0x7f, 0x01, 0x03,
                0x02, 0x01, 0x00, 0x07, 0x08, 0x01, 0x04, 0x72, 0x65, 0x61, 0x64, 0x00, 0x00, 0x0a,
                0x06, 0x01, 0x04, 0x00, 0x23, 0x00, 0x0b,
            ])
            .expect("compile global import");
        assert_eq!(module.imports()[0].ty, ExternType::Global(ty));
        let instance = store.instantiate(&module, imports).expect("instantiate");
        let read = instance.func("read").expect("read");
        assert_eq!(
            read.call(&[]).expect("read global").as_slice(),
            &[Value::I32(5)]
        );

        let error = store
            .host_global(
                GlobalType {
                    value: ValType::ExternRef,
                    mutable: false,
                },
                Value::ExternRef(None),
            )
            .expect_err("non-numeric host global");
        assert!(matches!(error, Error::UnsupportedValue(ValType::ExternRef)));
        assert!(matches!(
            store.host_global(ty, Value::I64(1)),
            Err(Error::TypeMismatch { .. })
        ));
    });
}

#[test]
fn host_function_v128_is_rejected() {
    with_store(|store| {
        let error = store
            .host_func(FuncType::new([ValType::V128], [ValType::V128]), |_| {
                Ok(vec![Value::V128(0)])
            })
            .expect_err("v128 host signature");
        assert!(matches!(error, Error::UnsupportedValue(ValType::V128)));
    });
}

#[test]
fn externref_function_calls() {
    with_store(|store| {
        let module = store
            .compile(&[
                0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x06, 0x01, 0x60, 0x01, 0x6f,
                0x01, 0x6f, 0x03, 0x02, 0x01, 0x00, 0x07, 0x06, 0x01, 0x02, 0x69, 0x64, 0x00, 0x00,
                0x0a, 0x06, 0x01, 0x04, 0x00, 0x20, 0x00, 0x0b,
            ])
            .expect("compile externref identity");
        let instance = store
            .instantiate(&module, Imports::new())
            .expect("instantiate");
        let identity = instance.func("id").expect("id");
        assert_externref_roundtrip(store, &identity, 7_u8, "externref identity");
    });
}

#[test]
fn host_function_externref_values() {
    with_store(|store| {
        let host = store
            .host_func(
                FuncType::new([ValType::ExternRef], [ValType::ExternRef]),
                |args| match args {
                    [Value::ExternRef(reference)] => Ok(vec![Value::ExternRef(reference.clone())]),
                    _ => Err(Error::trap("unexpected externref args")),
                },
            )
            .expect("externref host");
        let mut imports = Imports::new();
        imports.define("env", "id", host);
        let module = store
            .compile(&[
                0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x06, 0x01, 0x60, 0x01, 0x6f,
                0x01, 0x6f, 0x02, 0x0a, 0x01, 0x03, 0x65, 0x6e, 0x76, 0x02, 0x69, 0x64, 0x00, 0x00,
                0x03, 0x02, 0x01, 0x00, 0x07, 0x08, 0x01, 0x04, 0x77, 0x72, 0x61, 0x70, 0x00, 0x01,
                0x0a, 0x08, 0x01, 0x06, 0x00, 0x20, 0x00, 0x10, 0x00, 0x0b,
            ])
            .expect("compile externref host");
        let instance = store.instantiate(&module, imports).expect("instantiate");
        let wrap = instance.func("wrap").expect("wrap");
        assert_externref_roundtrip(store, &wrap, 9_u8, "host externref");
    });
}

#[test]
fn missing_import_is_reported() {
    with_store(|store| {
        let module = store.compile(&HOST_MEMORY_MODULE).expect("compile");
        let error = store
            .instantiate(&module, Imports::new())
            .expect_err("missing import");
        assert!(matches!(error, Error::ImportMissing { .. }));
    });
}

#[test]
fn llhttp_wasm_payload_compiles() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let candidates = [
        manifest_dir.join("../node/builtins/src/http/vendor/llhttp-wasm.js"),
        manifest_dir.join("../../tests/apps/pi/node_modules/undici/lib/llhttp/llhttp-wasm.js"),
    ];
    let Some(path) = candidates.iter().find(|path| path.is_file()) else {
        eprintln!("skipping llhttp payload test: wasm fixture is not present");
        return;
    };
    let source = fs::read_to_string(path).expect("read llhttp wasm payload");
    let formats = [("module.exports = \"", '"'), ("const wasmBase64 = '", '\'')];
    let Some((prefix, quote)) = formats
        .into_iter()
        .find(|(prefix, _)| source.contains(prefix))
    else {
        eprintln!("skipping llhttp payload test: unrecognized wasm fixture format");
        return;
    };
    let start = source.find(prefix).expect("payload prefix") + prefix.len();
    let end = start + source[start..].find(quote).expect("payload end");
    let wasm = decode_base64(&source[start..end]);
    assert!(wasm.starts_with(b"\0asm"));

    with_store(|store| {
        assert!(store.validate(&wasm));
        let module = store.compile(&wasm).expect("compile llhttp");
        assert!(module.imports().iter().any(|import| import.module == "env"));
        assert!(
            module
                .exports()
                .iter()
                .any(|export| export.name == "llhttp_execute")
        );
    });
}

fn decode_base64(input: &str) -> Vec<u8> {
    let mut output = Vec::new();
    let mut accumulator = 0_u32;
    let mut bits = 0_u32;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => u32::from(byte - b'A'),
            b'a'..=b'z' => u32::from(byte - b'a') + 26,
            b'0'..=b'9' => u32::from(byte - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        accumulator = (accumulator << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let decoded = u8::try_from((accumulator >> bits) & 0xFF).expect("base64 byte");
            output.push(decoded);
        }
    }
    output
}

#[test]
fn table_set_rejects_cross_store_funcref() {
    let Some(engine) = engine() else {
        return;
    };
    let store_a = engine.store().expect("store a");
    let module_a = store_a.compile(&FUNCREF_TABLE_MODULE).expect("compile a");
    let instance_a = store_a
        .instantiate(&module_a, Imports::new())
        .expect("instantiate a");
    let table_a = instance_a.table("table").expect("table a");

    // Create a funcref in store B, then drop store B's handle so `foreign_ref`
    // is the sole remaining owner of store B.
    let foreign_ref = {
        let store_b = engine.store().expect("store b");
        let module_b = store_b.compile(&RETURN_42).expect("compile b");
        let instance_b = store_b
            .instantiate(&module_b, Imports::new())
            .expect("instantiate b");
        let func_b = instance_b.func("f").expect("func b");
        func_b.as_func_ref().expect("funcref b")
    };

    assert_eq!(
        table_a.set(0, Value::FuncRef(Some(foreign_ref))),
        Err(Error::StoreMismatch)
    );
}

#[test]
fn host_func_env_stays_alive_across_funcref_after_original_function_drops() {
    let Some(engine) = engine() else {
        return;
    };
    let resolved = {
        let store = engine.store().expect("store");
        let host = store
            .host_func(
                FuncType::new([ValType::I32], [ValType::I32]),
                |args| match args {
                    [Value::I32(value)] => Ok(vec![Value::I32(value + 10)]),
                    _ => Err(Error::trap("unexpected args")),
                },
            )
            .expect("host func");
        let funcref = host.as_func_ref().expect("as_func_ref");
        drop(host);
        drop(store);
        funcref.as_function().expect("as_function")
    };

    assert_eq!(
        resolved
            .call(&[Value::I32(32)])
            .expect("call resolved")
            .as_slice(),
        &[Value::I32(42)]
    );
}

#[test]
fn trap_captures_stack_frames() {
    // (module
    //   (func $outer (export "outer") call $inner)
    //   (func $inner unreachable))
    const TRAP_MODULE: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // header
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type () -> ()
        0x03, 0x03, 0x02, 0x00, 0x00, // two funcs of type 0
        0x07, 0x09, 0x01, 0x05, b'o', b'u', b't', b'e', b'r', 0x00, 0x00, // export "outer"
        0x0a, 0x0a, 0x02, // code section: 2 bodies
        0x04, 0x00, 0x10, 0x01, 0x0b, // outer: call 1; end
        0x03, 0x00, 0x00, 0x0b, // inner: unreachable; end
    ];

    with_store(|store| {
        let module = store.compile(TRAP_MODULE).expect("compile");
        let instance = store
            .instantiate(&module, Imports::new())
            .expect("instantiate");
        let outer = instance.func("outer").expect("outer");
        let error = outer.call(&[]).expect_err("outer must trap");
        match error {
            Error::Trap { message, frames } => {
                assert!(
                    message.contains("unreachable"),
                    "unexpected trap message: {message}"
                );
                assert!(
                    frames.len() >= 2,
                    "expected at least 2 trap frames, got {frames:?}"
                );
                assert_eq!(frames[0].func_index, 1, "frames: {frames:?}");
                assert_eq!(frames[1].func_index, 0, "frames: {frames:?}");
                assert!(
                    frames[0].module_offset > 0 || frames[0].func_offset > 0,
                    "expected non-zero offset in {frames:?}"
                );
            }
            other => panic!("expected Error::Trap, got {other:?}"),
        }
    });
}

#[test]
fn extern_ref_keeps_store_alive_and_rejects_cross_store_table_set() {
    let Some(engine) = engine() else {
        return;
    };
    let marker = 0x5678_u32;
    let host_info = (&raw const marker).cast_mut().cast::<c_void>();
    let detached_ref = {
        let store = engine.store().expect("create store");
        let reference = store.extern_ref(host_info);
        drop(store);
        reference
    };
    assert_eq!(detached_ref.host_info(), host_info);
    let formatted = format!("{detached_ref:?}");
    assert!(formatted.contains("ExternRef"), "{formatted}");

    let other_store = engine.store().expect("create second store");
    let module = other_store
        .compile(&EXTERNREF_TABLE_MODULE)
        .expect("compile");
    let instance = other_store
        .instantiate(&module, Imports::new())
        .expect("instantiate");
    let table = instance.table("table").expect("table");
    assert_eq!(
        table.set(0, Value::ExternRef(Some(detached_ref))),
        Err(Error::StoreMismatch)
    );
}
