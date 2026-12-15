#![allow(
    unused_crate_dependencies,
    reason = "integration tests only link the dependencies they exercise"
)]

use std::rc::Rc;

use thinpack_core::{BuiltinSources, Runtime};
use thinpack_engine::{
    Extension, ModuleError, ModuleHost, ModuleLoader, ModuleSource, OpValue, ResolvedModule,
};

struct NoopModuleLoader;

impl ModuleLoader for NoopModuleLoader {
    fn resolve(
        &self,
        specifier: &str,
        _referrer: &str,
        _host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, ModuleError> {
        Err(ModuleError::new(
            "TypeError",
            format!("module `{specifier}` cannot be loaded"),
        ))
    }

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, ModuleError> {
        Err(ModuleError::new(
            "TypeError",
            format!("module `{specifier}` cannot be loaded"),
        ))
    }
}

fn runtime() -> Runtime {
    let mut extensions: Vec<Extension> = Vec::new();
    let builtins = BuiltinSources::collect(&mut extensions).unwrap();
    Runtime::new(extensions, builtins, Rc::new(NoopModuleLoader)).unwrap()
}

fn evaluate(runtime: &mut Runtime, source: &str) -> OpValue {
    runtime
        .core_mut()
        .evaluate_named("<shared-sab>", source)
        .expect("evaluate script")
}

fn bytes_literal(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn shared_array_buffer_crosses_isolates() {
    let mut rt_a = runtime();
    let mut rt_b = runtime();

    let serialized = evaluate(
        &mut rt_a,
        "globalThis.sab = new SharedArrayBuffer(8);
         Atomics.store(new Int32Array(globalThis.sab), 0, 42);
         globalThis.__thinpack.core.serialize({ sab: globalThis.sab })",
    );
    let OpValue::Bytes(bytes) = serialized else {
        panic!("expected serialized bytes, got {serialized:?}");
    };

    let value = evaluate(
        &mut rt_b,
        &format!(
            "const {{ sab }} = globalThis.__thinpack.core.deserialize(
               new Uint8Array([{}])
             );
             const view = new Int32Array(sab);
             const before = Atomics.load(view, 0);
             Atomics.store(view, 0, 43);
             before",
            bytes_literal(&bytes)
        ),
    );
    assert_eq!(value, OpValue::Number(42.0));

    assert_eq!(
        evaluate(&mut rt_a, "Atomics.load(new Int32Array(globalThis.sab), 0)"),
        OpValue::Number(43.0),
        "shared stores must be visible across isolates"
    );
}

#[test]
fn atomics_wait_notify_across_threads() {
    let mut main = runtime();
    let serialized = evaluate(
        &mut main,
        "globalThis.sab = new SharedArrayBuffer(8);
         globalThis.__thinpack.core.serialize({ sab: globalThis.sab })",
    );
    let OpValue::Bytes(bytes) = serialized else {
        panic!("expected serialized bytes, got {serialized:?}");
    };

    let worker = std::thread::spawn(move || {
        let mut runtime = runtime();
        let script = format!(
            "const {{ sab }} = globalThis.__thinpack.core.deserialize(
               new Uint8Array([{}])
             );
             const view = new Int32Array(sab);
             while (Atomics.load(view, 1) === 0) {{
               Atomics.notify(view, 0, 1);
             }}",
            bytes_literal(&bytes)
        );
        evaluate(&mut runtime, &script);
    });

    let status = evaluate(
        &mut main,
        "const view = new Int32Array(globalThis.sab);
         const status = Atomics.wait(view, 0, 0, 5000);
         Atomics.store(view, 1, 1);
         status",
    );
    worker.join().unwrap();
    assert_eq!(
        status,
        OpValue::Text("ok".to_owned()),
        "Atomics.wait must be woken by another thread"
    );
}
