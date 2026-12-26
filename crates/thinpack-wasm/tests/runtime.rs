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
    Error, ExternKind, ExternType, FuncType, Function, GlobalType, Imports, Limits, PAGE_SIZE,
    ValType, Value, WasmEngine, WasmStore,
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
        // HOST_MEMORY_MODULE declares (memory 1 2) with no internal memory.grow.
        assert_eq!(memory.grow(1), Ok(1));
        assert_eq!(memory.size(), 2);
        assert_eq!(memory.data_size(), 2 * PAGE_SIZE);
        assert_eq!(memory.read(10, 3).expect("read after grow"), vec![7, 8, 9]);
        memory.write(PAGE_SIZE + 5, &[42]).expect("write new page");
        assert_eq!(
            read8
                .call(&[Value::I32(i32::try_from(PAGE_SIZE + 5).expect("offset"))])
                .expect("read8 grown page")
                .as_slice(),
            &[Value::I32(42)]
        );
        // Growing past declared max (2) must fail.
        assert!(matches!(memory.grow(1), Err(Error::MemoryGrowFailed)));
        assert_eq!(memory.size(), 2);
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
fn trap_does_not_pollute_stdout() {
    const CHILD_ENV: &str = "THINPACK_WASM_SILENT_TRAP_CHILD";
    const TRAP_MODULE: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // header
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type () -> ()
        0x03, 0x03, 0x02, 0x00, 0x00, // two funcs of type 0
        0x07, 0x08, 0x01, 0x04, b'b', b'o', b'o', b'm', 0x00, 0x00, // export "boom"
        0x0a, 0x0a, 0x02, // code section: 2 bodies
        0x04, 0x00, 0x10, 0x01, 0x0b, // boom: call 1; end
        0x03, 0x00, 0x00, 0x0b, // inner: unreachable; end
    ];

    if std::env::var_os(CHILD_ENV).is_some() {
        with_store(|store| {
            let module = store.compile(TRAP_MODULE).expect("compile");
            let instance = store
                .instantiate(&module, Imports::new())
                .expect("instantiate");
            let boom = instance.func("boom").expect("boom");
            let error = boom.call(&[]).expect_err("boom must trap");
            match error {
                Error::Trap { message, frames } => {
                    assert!(message.contains("unreachable"), "{message}");
                    assert!(frames.len() >= 2, "expected trap frames, got {frames:?}");
                }
                other => panic!("expected Error::Trap, got {other:?}"),
            }
        });
        return;
    }

    if engine().is_none() {
        return;
    }

    let exe = std::env::current_exe().expect("current test executable");
    let output = std::process::Command::new(exe)
        .args(["--exact", "trap_does_not_pollute_stdout", "--nocapture"])
        .env(CHILD_ENV, "1")
        .output()
        .expect("spawn child test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "child failed: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    assert!(
        !stdout.contains("#00:") && !stdout.contains(" - boom") && !stdout.contains("$f1"),
        "WAMR trap backtrace polluted stdout:\n{stdout}"
    );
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

fn push_u32_leb(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let mut byte = u8::try_from(value & 0x7f).expect("7-bit value");
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn push_i32_sleb(out: &mut Vec<u8>, mut value: i32) {
    loop {
        let mut byte = u8::try_from(value & 0x7f).expect("7-bit value");
        value >>= 7;
        let done = (value == 0 && (byte & 0x40) == 0) || (value == -1 && (byte & 0x40) != 0);
        if !done {
            byte |= 0x80;
        }
        out.push(byte);
        if done {
            break;
        }
    }
}

fn push_section(module: &mut Vec<u8>, id: u8, payload: &[u8]) {
    module.push(id);
    push_u32_leb(module, u32::try_from(payload.len()).expect("section len"));
    module.extend_from_slice(payload);
}

fn push_name(out: &mut Vec<u8>, name: &str) {
    push_u32_leb(out, u32::try_from(name.len()).expect("name len"));
    out.extend_from_slice(name.as_bytes());
}

fn push_limits(out: &mut Vec<u8>, min: u32, max: Option<u32>) {
    if let Some(max) = max {
        out.push(0x01);
        push_u32_leb(out, min);
        push_u32_leb(out, max);
    } else {
        out.push(0x00);
        push_u32_leb(out, min);
    }
}

/// Builds a module that imports `env.mem` with `(min, max)`, optionally
/// initializes `data` at `data_offset`, re-exports `memory`, and exports
/// `load8(i32) -> i32`, `store8(i32, i32)`, `size() -> i32`, and `grow(i32) -> i32`.
fn build_imported_memory_module(
    min: u32,
    max: Option<u32>,
    active_data: Option<(u32, &[u8])>,
    include_grow_op: bool,
) -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

    // Type section:
    // 0: (i32) -> (i32)  [load8, grow]
    // 1: (i32, i32) -> () [store8]
    // 2: () -> (i32)     [size]
    push_section(
        &mut wasm,
        1,
        &[
            3, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 2, 0x7f, 0x7f, 0, 0x60, 0, 1, 0x7f,
        ],
    );

    // Import section: env.mem (memory min [max])
    let mut import_sec = vec![1];
    push_name(&mut import_sec, "env");
    push_name(&mut import_sec, "mem");
    import_sec.push(0x02); // memory
    push_limits(&mut import_sec, min, max);
    push_section(&mut wasm, 2, &import_sec);

    // Function section
    let func_types: &[u8] = if include_grow_op {
        &[4, 0, 1, 2, 0]
    } else {
        &[3, 0, 1, 2]
    };
    push_section(&mut wasm, 3, func_types);

    // Export section
    let mut export_sec = vec![if include_grow_op { 5 } else { 4 }];
    push_name(&mut export_sec, "memory");
    export_sec.extend_from_slice(&[0x02, 0]);
    push_name(&mut export_sec, "load8");
    export_sec.extend_from_slice(&[0x00, 0]);
    push_name(&mut export_sec, "store8");
    export_sec.extend_from_slice(&[0x00, 1]);
    push_name(&mut export_sec, "size");
    export_sec.extend_from_slice(&[0x00, 2]);
    if include_grow_op {
        push_name(&mut export_sec, "grow");
        export_sec.extend_from_slice(&[0x00, 3]);
    }
    push_section(&mut wasm, 7, &export_sec);

    // Code section
    let mut code_sec = vec![if include_grow_op { 4 } else { 3 }];
    // load8: local.get 0; i32.load8_u 0 0; end
    code_sec.extend_from_slice(&[7, 0, 0x20, 0, 0x2d, 0, 0, 0x0b]);
    // store8: local.get 0; local.get 1; i32.store8 0 0; end
    code_sec.extend_from_slice(&[9, 0, 0x20, 0, 0x20, 1, 0x3a, 0, 0, 0x0b]);
    // size: memory.size 0; end
    code_sec.extend_from_slice(&[4, 0, 0x3f, 0, 0x0b]);
    if include_grow_op {
        // grow: local.get 0; memory.grow 0; end
        code_sec.extend_from_slice(&[6, 0, 0x20, 0, 0x40, 0, 0x0b]);
    }
    push_section(&mut wasm, 10, &code_sec);

    // Optional active data segment
    if let Some((offset, bytes)) = active_data {
        let mut data_sec = vec![1, 0x00, 0x41];
        push_i32_sleb(&mut data_sec, i32::try_from(offset).expect("i32 offset"));
        data_sec.push(0x0b);
        push_u32_leb(&mut data_sec, u32::try_from(bytes.len()).expect("data len"));
        data_sec.extend_from_slice(bytes);
        push_section(&mut wasm, 11, &data_sec);
    }

    wasm
}

/// Builds a module with a defined exported memory `(min, max)` and no
/// `memory.grow` opcode, plus `load8(i32) -> i32` and `size() -> i32`.
fn build_defined_memory_module(min: u32, max: Option<u32>) -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    push_section(&mut wasm, 1, &[2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7f]);
    push_section(&mut wasm, 3, &[2, 0, 1]);
    let mut mem_sec = vec![1];
    push_limits(&mut mem_sec, min, max);
    push_section(&mut wasm, 5, &mem_sec);
    let mut export_sec = vec![3];
    push_name(&mut export_sec, "memory");
    export_sec.extend_from_slice(&[0x02, 0]);
    push_name(&mut export_sec, "load8");
    export_sec.extend_from_slice(&[0x00, 0]);
    push_name(&mut export_sec, "size");
    export_sec.extend_from_slice(&[0x00, 1]);
    push_section(&mut wasm, 7, &export_sec);
    push_section(
        &mut wasm,
        10,
        &[2, 7, 0, 0x20, 0, 0x2d, 0, 0, 0x0b, 4, 0, 0x3f, 0, 0x0b],
    );
    wasm
}

#[test]
fn host_memory_grow_preserves_page_count_without_wasm_grow_opcode() {
    with_store(|store| {
        let wasm = build_defined_memory_module(2, Some(4));
        let module = store.compile(&wasm).expect("compile");
        let instance = store
            .instantiate(&module, Imports::new())
            .expect("instantiate");
        let memory = instance.memory("memory").expect("memory");
        let size_fn = instance.func("size").expect("size");
        let load8 = instance.func("load8").expect("load8");

        assert_eq!(memory.size(), 2);
        assert_eq!(memory.data_size(), 2 * PAGE_SIZE);
        assert_eq!(
            memory.ty().limits,
            Limits {
                min: 2,
                max: Some(4)
            }
        );
        assert_eq!(
            size_fn.call(&[]).expect("size").as_slice(),
            &[Value::I32(2)]
        );

        assert_eq!(memory.grow(0), Ok(2));
        assert_eq!(memory.grow(2), Ok(2));
        assert_eq!(memory.size(), 4);
        assert_eq!(memory.data_size(), 4 * PAGE_SIZE);
        assert_eq!(
            size_fn.call(&[]).expect("size").as_slice(),
            &[Value::I32(4)]
        );

        let offset = 3 * PAGE_SIZE + 17;
        memory.write(offset, &[0x5a]).expect("write page 3");
        assert_eq!(
            load8
                .call(&[Value::I32(i32::try_from(offset).expect("offset"))])
                .expect("load8")
                .as_slice(),
            &[Value::I32(0x5a)]
        );
        assert_eq!(memory.grow(1), Err(Error::MemoryGrowFailed));
        assert_eq!(memory.size(), 4);
    });
}

fn call_i32(func: &Function, args: &[Value]) -> i32 {
    match func.call(args).expect("call wasm func").as_slice() {
        [Value::I32(value)] => *value,
        other => panic!("expected single i32 result, got {other:?}"),
    }
}

#[test]
fn host_memory_import_and_multi_instance_sharing() {
    with_store(|store| {
        let host_mem = store
            .host_memory(Limits {
                min: 1,
                max: Some(3),
            })
            .expect("host memory");
        assert_eq!(host_mem.size(), 1);
        assert_eq!(host_mem.data_size(), PAGE_SIZE);
        assert_eq!(
            host_mem.ty().limits,
            Limits {
                min: 1,
                max: Some(3)
            }
        );
        host_mem.write(4, &[11, 22, 33]).expect("seed host memory");

        let writer_mod = store
            .compile(&build_imported_memory_module(
                1,
                Some(3),
                Some((64, b"hello")),
                true,
            ))
            .expect("compile writer");
        let reader_mod = store
            .compile(&build_imported_memory_module(1, None, None, false))
            .expect("compile reader");

        let mut writer_imports = Imports::new();
        writer_imports.define("env", "mem", host_mem.try_clone().expect("clone writer"));
        let writer = store
            .instantiate(&writer_mod, writer_imports)
            .expect("instantiate writer");

        let mut reader_imports = Imports::new();
        reader_imports.define("env", "mem", host_mem.try_clone().expect("clone reader"));
        let reader = store
            .instantiate(&reader_mod, reader_imports)
            .expect("instantiate reader");

        let w_load = writer.func("load8").expect("writer load8");
        let w_store = writer.func("store8").expect("writer store8");
        let w_size = writer.func("size").expect("writer size");
        let w_grow = writer.func("grow").expect("writer grow");
        let r_load = reader.func("load8").expect("reader load8");
        let r_store = reader.func("store8").expect("reader store8");
        let r_size = reader.func("size").expect("reader size");

        // Pre-instantiation bytes and active data segment are visible everywhere.
        assert_eq!(host_mem.read(64, 5).expect("read active data"), b"hello");
        assert_eq!(call_i32(&w_load, &[Value::I32(5)]), 22);
        assert_eq!(call_i32(&r_load, &[Value::I32(64)]), i32::from(b'h'));

        // Writes in writer are visible in reader and host handle.
        w_store
            .call(&[Value::I32(100), Value::I32(0x7e)])
            .expect("store8");
        assert_eq!(host_mem.read(100, 1).expect("read"), vec![0x7e]);
        assert_eq!(call_i32(&r_load, &[Value::I32(100)]), 0x7e);

        // Host grow updates both instances and re-exported memory.
        let exported = writer.memory("memory").expect("re-exported memory");
        assert_eq!(host_mem.grow(1), Ok(1));
        assert_eq!(exported.size(), 2);
        assert_eq!(call_i32(&w_size, &[]), 2);
        assert_eq!(call_i32(&r_size, &[]), 2);

        // Wasm memory.grow in writer updates host handle and reader.
        assert_eq!(call_i32(&w_grow, &[Value::I32(1)]), 2);
        assert_eq!(host_mem.size(), 3);
        assert_eq!(exported.size(), 3);
        assert_eq!(call_i32(&r_size, &[]), 3);

        let page2_addr = i32::try_from(2 * PAGE_SIZE + 9).expect("offset");
        r_store
            .call(&[Value::I32(page2_addr), Value::I32(0xab)])
            .expect("store page 2");
        assert_eq!(
            host_mem.read(2 * PAGE_SIZE + 9, 1).expect("read page 2"),
            vec![0xab]
        );
        assert_eq!(call_i32(&w_load, &[Value::I32(page2_addr)]), 0xab);

        // Exceeding max fails in both host and Wasm.
        assert_eq!(host_mem.grow(1), Err(Error::MemoryGrowFailed));
        assert_eq!(call_i32(&w_grow, &[Value::I32(1)]), -1);
    });
}

#[test]
fn zero_page_host_memory_grows_and_writes() {
    with_store(|store| {
        let zero_mem = store
            .host_memory(Limits {
                min: 0,
                max: Some(2),
            })
            .expect("zero-page host memory");
        assert_eq!(zero_mem.size(), 0);
        assert_eq!(zero_mem.data_size(), 0);
        assert!(zero_mem.data_ptr().is_null());
        assert_eq!(zero_mem.grow(0), Ok(0));
        assert_eq!(zero_mem.grow(1), Ok(0));
        assert_eq!(zero_mem.size(), 1);
        assert!(!zero_mem.data_ptr().is_null());
        zero_mem.write(0, &[99]).expect("write after grow from 0");
        assert_eq!(zero_mem.read(0, 1).expect("read"), vec![99]);
    });
}

#[test]
fn imported_memory_limits_and_store_validation() {
    let Some(engine) = engine() else {
        return;
    };
    let store = engine.store().expect("store");
    let need_2_4 = store
        .compile(&build_imported_memory_module(2, Some(4), None, false))
        .expect("compile need_2_4");

    // 1. min too small fails, then succeeds after growing from 1 -> 2.
    let small_mem = store
        .host_memory(Limits {
            min: 1,
            max: Some(4),
        })
        .expect("small mem");
    let mut bad_min = Imports::new();
    bad_min.define("env", "mem", small_mem.try_clone().expect("clone"));
    assert!(matches!(
        store.instantiate(&need_2_4, bad_min),
        Err(Error::ImportTypeMismatch { .. })
    ));
    assert_eq!(small_mem.grow(1), Ok(1));
    let mut grown_ok = Imports::new();
    grown_ok.define("env", "mem", small_mem);
    let inst = store
        .instantiate(&need_2_4, grown_ok)
        .expect("grown memory satisfies min");
    assert_eq!(
        inst.func("size")
            .expect("size")
            .call(&[])
            .expect("call")
            .as_slice(),
        &[Value::I32(2)]
    );

    // 2. max larger than required fails.
    let wide_mem = store
        .host_memory(Limits {
            min: 2,
            max: Some(8),
        })
        .expect("wide mem");
    let mut bad_max = Imports::new();
    bad_max.define("env", "mem", wide_mem);
    assert!(matches!(
        store.instantiate(&need_2_4, bad_max),
        Err(Error::ImportTypeMismatch { .. })
    ));

    // 3. unbounded memory cannot satisfy bounded import (even max = 65536).
    let unbounded = store
        .host_memory(Limits { min: 2, max: None })
        .expect("unbounded mem");
    let mut bad_unbounded = Imports::new();
    bad_unbounded.define("env", "mem", unbounded.try_clone().expect("clone"));
    assert!(matches!(
        store.instantiate(&need_2_4, bad_unbounded),
        Err(Error::ImportTypeMismatch { .. })
    ));
    let need_2_65536 = store
        .compile(&build_imported_memory_module(2, Some(65_536), None, false))
        .expect("compile need_2_65536");
    let mut bad_unbounded_65536 = Imports::new();
    bad_unbounded_65536.define("env", "mem", unbounded);
    assert!(matches!(
        store.instantiate(&need_2_65536, bad_unbounded_65536),
        Err(Error::ImportTypeMismatch { .. })
    ));

    // 4. cross-store memory import is rejected.
    let other_store = engine.store().expect("other store");
    let foreign_mem = other_store
        .host_memory(Limits {
            min: 2,
            max: Some(4),
        })
        .expect("foreign mem");
    let mut cross_store = Imports::new();
    cross_store.define("env", "mem", foreign_mem);
    assert!(matches!(
        store.instantiate(&need_2_4, cross_store),
        Err(Error::StoreMismatch)
    ));
}

#[test]
fn exported_memory_import_isolation_and_failed_instantiation() {
    with_store(|store| {
        // Exported memory from one instance imported into another instance.
        let def_mod = store
            .compile(&build_defined_memory_module(1, Some(3)))
            .expect("compile def");
        let def_inst = store
            .instantiate(&def_mod, Imports::new())
            .expect("instantiate def");
        let def_mem = def_inst.memory("memory").expect("def memory");
        def_mem.write(3, &[0x42]).expect("write def memory");
        let imp_mod = store
            .compile(&build_imported_memory_module(1, Some(3), None, true))
            .expect("compile imp");
        let mut imp_imports = Imports::new();
        imp_imports.define("env", "mem", def_mem.try_clone().expect("clone def_mem"));
        let imp_inst = store
            .instantiate(&imp_mod, imp_imports)
            .expect("instantiate imp with exported memory");
        assert_eq!(
            imp_inst
                .func("load8")
                .expect("load8")
                .call(&[Value::I32(3)])
                .expect("call")
                .as_slice(),
            &[Value::I32(0x42)]
        );
        assert_eq!(
            imp_inst
                .func("grow")
                .expect("grow")
                .call(&[Value::I32(1)])
                .expect("call")
                .as_slice(),
            &[Value::I32(1)]
        );
        assert_eq!(def_mem.size(), 2);

        // Re-instantiating the same module with two independent memories keeps them isolated.
        let first_mem = store
            .host_memory(Limits {
                min: 1,
                max: Some(3),
            })
            .expect("first_mem");
        let second_mem = store
            .host_memory(Limits {
                min: 1,
                max: Some(3),
            })
            .expect("second_mem");
        let mut first_imports = Imports::new();
        first_imports.define("env", "mem", first_mem.try_clone().expect("clone"));
        let first_inst = store
            .instantiate(&imp_mod, first_imports)
            .expect("first_inst");
        let mut second_imports = Imports::new();
        second_imports.define("env", "mem", second_mem.try_clone().expect("clone"));
        let second_inst = store
            .instantiate(&imp_mod, second_imports)
            .expect("second_inst");
        first_inst
            .func("store8")
            .expect("store8")
            .call(&[Value::I32(0), Value::I32(0x11)])
            .expect("store first");
        second_inst
            .func("store8")
            .expect("store8")
            .call(&[Value::I32(0), Value::I32(0x22)])
            .expect("store second");
        assert_eq!(first_mem.read(0, 1).expect("read first"), vec![0x11]);
        assert_eq!(second_mem.read(0, 1).expect("read second"), vec![0x22]);

        // Out-of-bounds active data segment fails instantiation without freeing host memory.
        let oob_mod = store
            .compile(&build_imported_memory_module(
                1,
                Some(3),
                Some((u32::try_from(PAGE_SIZE).expect("page"), b"x")),
                false,
            ))
            .expect("compile oob");
        let mut oob_imports = Imports::new();
        oob_imports.define("env", "mem", first_mem.try_clone().expect("clone"));
        assert!(store.instantiate(&oob_mod, oob_imports).is_err());
        assert_eq!(
            first_mem.read(0, 1).expect("read first after failed inst"),
            vec![0x11]
        );
    });
}
