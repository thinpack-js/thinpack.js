mod ops;
pub mod sysinfo;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

use crate::ops::OPS;

#[must_use]
pub fn init() -> Extension {
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node/process",
        thinpack_js::js_script!("process.js"),
    )];
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed("node:process", thinpack_js::js!("process_module.js")),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/process/env_flags",
            thinpack_js::js!("env_flags.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/process/permission",
            thinpack_js::js!("permission.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/process/report",
            thinpack_js::js!("report.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_process",
        deps: &["thinpack_io", "thinpack_node_internals"],
        ops: Cow::Borrowed(OPS),
        js_files: Cow::Borrowed(STARTUP),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::rc::Rc;

    use thinpack_core::{BuiltinSources, Runtime, io};
    use thinpack_engine::{
        Extension, ExtensionFileSource, JsError, ModuleHost, ModuleLoader, ModuleSource,
        ResolvedModule,
    };
    use thinpack_ops::{OpDecl, OpState, op2};

    use super::init;

    struct NoopModuleLoader;

    impl ModuleLoader for NoopModuleLoader {
        fn resolve(
            &self,
            specifier: &str,
            _referrer: &str,
            _host: &dyn ModuleHost,
        ) -> Result<ResolvedModule, JsError> {
            Err(JsError::new(
                "TypeError",
                format!("module `{specifier}` cannot be loaded"),
            ))
        }

        fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
            Err(JsError::new(
                "TypeError",
                format!("module `{specifier}` cannot be loaded"),
            ))
        }
    }

    #[op2]
    #[string]
    fn op_builtin_modules(state: &OpState) -> String {
        state.borrow::<BuiltinSources>().names().join("\0")
    }

    #[op2]
    #[string]
    fn op_module_strip_typescript_types(#[string] code: &str, #[string] _filename: &str) -> String {
        code.to_owned()
    }

    #[op2]
    fn op_napi_available() -> bool {
        true
    }

    fn loader_stub() -> Extension {
        const OPS: &[OpDecl] = &[op_builtin_modules()];
        const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new(
            "thinpack:test/loader-stub",
            r#"
Object.defineProperty(globalThis, "__thinpack_on_finish", {
  value: () => {},
  writable: true,
  enumerable: false,
  configurable: true,
});
Object.defineProperty(globalThis, "__thinpack_builtin_modules", {
  configurable: true,
  enumerable: false,
  get() {
    const value = globalThis.__thinpack.core.ops.op_builtin_modules().split("\0").filter(Boolean);
    Object.defineProperty(globalThis, "__thinpack_builtin_modules", {
      value,
      enumerable: false,
    });
    return value;
  },
});
"#,
        )];
        Extension {
            name: "thinpack_test_loader_stub",
            ops: Cow::Borrowed(OPS),
            js_files: Cow::Borrowed(STARTUP),
            ..Default::default()
        }
    }

    fn stub_builtins_extension(builtins: &[&'static str]) -> Extension {
        let files: Vec<ExtensionFileSource> = builtins
            .iter()
            .map(|specifier| ExtensionFileSource::new(specifier, "module.exports = {};\n"))
            .collect();
        Extension {
            name: "thinpack_test_builtins",
            lazy_loaded_js_files: Cow::Owned(files),
            ..Default::default()
        }
    }

    fn stub_ts_strip_extension() -> Extension {
        const OPS: &[OpDecl] = &[op_module_strip_typescript_types()];
        Extension {
            name: "thinpack_test_ts_strip",
            ops: Cow::Borrowed(OPS),
            ..Default::default()
        }
    }

    fn stub_napi_extension() -> Extension {
        const OPS: &[OpDecl] = &[op_napi_available()];
        Extension {
            name: "thinpack_test_napi",
            ops: Cow::Borrowed(OPS),
            ..Default::default()
        }
    }

    fn process_runtime(
        extra_builtins: &[&'static str],
        with_ts_strip: bool,
        with_napi: bool,
    ) -> Runtime {
        let mut extensions = vec![loader_stub(), io::init(), init()];
        if !extra_builtins.is_empty() {
            extensions.push(stub_builtins_extension(extra_builtins));
        }
        // Register `ts_strip` and `napi` alongside `process`, mirroring `registry_entries.rs`.
        if with_ts_strip {
            extensions.push(stub_ts_strip_extension());
        }
        if with_napi {
            extensions.push(stub_napi_extension());
        }
        let builtins = BuiltinSources::collect(&mut extensions);
        Runtime::new(extensions, builtins, Rc::new(NoopModuleLoader)).expect("start runtime")
    }

    #[test]
    fn minimal_closure_exposes_only_baseline_process_versions() {
        let mut runtime = process_runtime(&[], false, false);
        runtime
            .execute_script(
                "<check-minimal-versions>",
                r#"
const keys = Object.keys(process.versions).sort();
const expected = ["modules", "node", "thinpack"];
if (keys.join(",") !== expected.join(",")) {
  throw new Error(`unexpected minimal versions keys: ${keys.join(",")}`);
}
if (
  process.versions.node !== "26.13.1" ||
  process.versions.thinpack !== "0.8.16" ||
  process.versions.modules !== "147"
) {
  throw new Error(`unexpected baseline values: ${JSON.stringify(process.versions)}`);
}
if (process.features.uv !== false) {
  throw new Error(`expected process.features.uv === false, got ${process.features.uv}`);
}
for (const omitted of [
  "amaro", "ares", "brotli", "libffi", "llhttp", "napi", "ncrypto", "nghttp2",
  "openssl", "sqlite", "undici", "uv", "v8", "zlib", "zstd",
  "acorn", "ada", "cldr", "icu", "lief", "merve", "nbytes",
  "nghttp3", "ngtcp2", "simdjson", "simdutf", "tz", "unicode", "uvwasi",
]) {
  if (omitted in process.versions || Object.hasOwn(process.versions, omitted) || process.versions[omitted] !== undefined) {
    throw new Error(`expected ${omitted} to be omitted in minimal closure`);
  }
}
const spreadKeys = Object.keys({ ...process.versions }).sort();
if (spreadKeys.join(",") !== expected.join(",")) {
  throw new Error(`unexpected spread keys: ${spreadKeys.join(",")}`);
}
"#,
            )
            .expect("minimal closure versions");
    }

    #[test]
    fn linked_capabilities_expose_only_matching_process_versions() {
        let mut runtime = process_runtime(
            &["node:zlib", "node:http2", "node:http", "node:dns"],
            true,
            true,
        );
        runtime
            .execute_script(
                "<check-selective-versions>",
                r#"
const expected = {
  amaro: "1.1.11",
  ares: "1.34.9",
  brotli: "1.2.1",
  llhttp: "9.4.4",
  modules: "147",
  napi: "10",
  nghttp2: "1.70.0",
  node: "26.13.1",
  thinpack: "0.8.16",
  zlib: "1.3.2.1-motley-456ae73",
  zstd: "1.5.7",
};
const keys = Object.keys(process.versions).sort();
const expectedKeys = Object.keys(expected).sort();
if (keys.join(",") !== expectedKeys.join(",")) {
  throw new Error(`key mismatch: got [${keys.join(",")}], expected [${expectedKeys.join(",")}]`);
}
for (const [name, value] of Object.entries(expected)) {
  if (process.versions[name] !== value) {
    throw new Error(`value mismatch for ${name}: ${process.versions[name]} !== ${value}`);
  }
}
for (const absent of ["openssl", "ncrypto", "undici", "uv", "libffi", "sqlite", "v8", "icu", "uvwasi"]) {
  if (absent in process.versions || process.versions[absent] !== undefined) {
    throw new Error(`expected ${absent} to stay absent`);
  }
}
"#,
            )
            .expect("selective linked capabilities");
    }

    #[test]
    fn v8_crypto_fetch_ffi_and_sqlite_gates_follow_builtins() {
        let mut runtime = process_runtime(
            &[
                "node:crypto",
                "node:ffi",
                "node:sqlite",
                "node:thinpack/internal/undici",
                "node:v8",
            ],
            false,
            false,
        );
        runtime
            .execute_script(
                "<check-remaining-gates>",
                r#"
const expected = {
  libffi: "3.8.0",
  modules: "147",
  ncrypto: "0.0.1",
  node: "26.13.1",
  openssl: "3.5.9",
  sqlite: "3.54.1",
  thinpack: "0.8.16",
  undici: "8.12.4",
  v8: "14.6.202.34-node.40",
};
const keys = Object.keys(process.versions).sort();
const expectedKeys = Object.keys(expected).sort();
if (keys.join(",") !== expectedKeys.join(",")) {
  throw new Error(`key mismatch: got [${keys.join(",")}], expected [${expectedKeys.join(",")}]`);
}
for (const [name, value] of Object.entries(expected)) {
  if (process.versions[name] !== value) {
    throw new Error(`value mismatch for ${name}: ${process.versions[name]} !== ${value}`);
  }
}
for (const absent of ["amaro", "napi", "uv", "zlib"]) {
  if (absent in process.versions || process.versions[absent] !== undefined) {
    throw new Error(`unlinked ${absent} must stay absent`);
  }
}
"#,
            )
            .expect("v8/crypto/fetch/ffi/sqlite gates");
    }

    #[test]
    fn process_global_internal_markers_are_non_enumerable() {
        let mut runtime = process_runtime(&[], false, false);
        runtime
            .execute_script(
                "<check-global-this-leaks>",
                r#"
const leaked = Object.keys(globalThis).filter((key) => key.startsWith("__thinpack"));
if (leaked.length !== 0) {
  throw new Error(`unexpected enumerable globalThis keys: ${leaked.join(",")}`);
}
const desc = Object.getOwnPropertyDescriptor(globalThis, "__thinpack_async_hooks_active");
if (!desc || desc.enumerable !== false || desc.writable !== true || desc.value !== 0) {
  throw new Error(`bad __thinpack_async_hooks_active descriptor: ${JSON.stringify(desc)}`);
}
globalThis.__thinpack_async_hooks_active = 1;
if (Object.keys(globalThis).includes("__thinpack_async_hooks_active")) {
  throw new Error("__thinpack_async_hooks_active became enumerable after write");
}
if (!Object.keys(globalThis).includes("process")) {
  throw new Error("globalThis.process must remain enumerable");
}
"#,
            )
            .expect("process globalThis hygiene");
    }

    #[op2]
    #[string]
    fn op_thinpack_argv0() -> String {
        "custom-argv0-override".to_owned()
    }

    fn argv0_override_extension() -> Extension {
        const OPS: &[OpDecl] = &[op_thinpack_argv0()];
        Extension {
            name: "thinpack_test_argv0_override",
            ops: Cow::Borrowed(OPS),
            ..Default::default()
        }
    }

    fn expected_exec_path() -> String {
        let path = std::env::current_exe().expect("current_exe");
        #[cfg(target_os = "macos")]
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn exec_path_uses_current_exe_while_argv0_preserves_raw_argv0() {
        let expected_exec = expected_exec_path();
        let expected_argv0 = std::env::args_os()
            .next()
            .map(|arg| arg.to_string_lossy().into_owned())
            .unwrap_or_default();
        assert!(
            std::path::Path::new(&expected_exec).is_absolute(),
            "current_exe should be absolute: {expected_exec}"
        );
        assert!(
            std::fs::metadata(&expected_exec).is_ok(),
            "current_exe should exist on disk: {expected_exec}"
        );

        let mut runtime = process_runtime(&[], false, false);
        runtime
            .execute_script(
                "<check-exec-path>",
                &format!(
                    r"
const expectedExec = {expected_exec:?};
const expectedArgv0 = {expected_argv0:?};
if (process.execPath !== expectedExec) {{
  throw new Error(`execPath mismatch: ${{process.execPath}} !== ${{expectedExec}}`);
}}
if (process.argv[0] !== expectedExec) {{
  throw new Error(`argv[0] mismatch: ${{process.argv[0]}} !== ${{expectedExec}}`);
}}
if (process.argv0 !== expectedArgv0) {{
  throw new Error(`argv0 mismatch: ${{process.argv0}} !== ${{expectedArgv0}}`);
}}
"
                ),
            )
            .expect("execPath and argv0");
    }

    #[test]
    fn argv0_override_preserves_resolved_exec_path() {
        let expected_exec = expected_exec_path();
        let mut extensions = vec![
            loader_stub(),
            argv0_override_extension(),
            io::init(),
            init(),
        ];
        let builtins = BuiltinSources::collect(&mut extensions);
        let mut runtime =
            Runtime::new(extensions, builtins, Rc::new(NoopModuleLoader)).expect("start runtime");
        runtime
            .execute_script(
                "<check-argv0-override>",
                &format!(
                    r#"
const expectedExec = {expected_exec:?};
if (process.execPath !== expectedExec || process.argv[0] !== expectedExec) {{
  throw new Error(`execPath/argv[0] mismatch: ${{process.execPath}} / ${{process.argv[0]}}`);
}}
if (process.argv0 !== "custom-argv0-override") {{
  throw new Error(`argv0 override mismatch: ${{process.argv0}}`);
}}
"#
                ),
            )
            .expect("argv0 override");
    }

    #[test]
    fn next_tick_validates_callback_and_bypasses_queue_microtask() {
        let mut runtime = process_runtime(&[], false, false);
        runtime
            .execute_script(
                "<check-next-tick-queue>",
                r#"
let threwCode = null;
try {
  process.nextTick("not-a-function");
} catch (error) {
  if (!(error instanceof TypeError)) {
    throw new Error(`expected TypeError, got ${error}`);
  }
  threwCode = error.code;
}
if (threwCode !== "ERR_INVALID_ARG_TYPE") {
  throw new Error(`unexpected error code: ${threwCode}`);
}

let microtaskCalled = 0;
const originalQueueMicrotask = globalThis.queueMicrotask;
globalThis.queueMicrotask = (...args) => {
  microtaskCalled += 1;
  return originalQueueMicrotask(...args);
};
try {
  process.nextTick(() => {});
  process.nextTick(() => {});
} finally {
  globalThis.queueMicrotask = originalQueueMicrotask;
}
if (microtaskCalled !== 0) {
  throw new Error(`process.nextTick must not delegate to queueMicrotask (called ${microtaskCalled} times)`);
}
"#,
            )
            .expect("nextTick validation and dedicated queue");
    }

    #[op2]
    #[buffer]
    fn op_require_source_bytes(#[string] url: &str) -> Vec<u8> {
        url.as_bytes().to_vec()
    }

    #[test]
    fn dlopen_validates_arguments_and_delegates_to_load_native_addon() {
        const OPS: &[OpDecl] = &[op_require_source_bytes()];
        let source_bytes_ext = Extension {
            name: "thinpack_test_source_bytes",
            ops: Cow::Borrowed(OPS),
            ..Default::default()
        };
        let mut extensions = vec![loader_stub(), source_bytes_ext, io::init(), init()];
        let builtins = BuiltinSources::collect(&mut extensions);
        let mut runtime =
            Runtime::new(extensions, builtins, Rc::new(NoopModuleLoader)).expect("start runtime");
        runtime
            .execute_script(
                "<check-dlopen>",
                r#"
if (typeof process.dlopen !== "function") {
  throw new Error("expected process.dlopen to be a function");
}
for (const badModule of [null, undefined, 42, "str"]) {
  let code = null;
  try {
    process.dlopen(badModule, "/__thinpack__/a.node");
  } catch (error) {
    code = error.code;
  }
  if (code !== "ERR_INVALID_ARG_TYPE") {
    throw new Error(`expected ERR_INVALID_ARG_TYPE for module ${String(badModule)}, got ${code}`);
  }
}
for (const badFilename of [null, undefined, 42, {}]) {
  let code = null;
  try {
    process.dlopen({ exports: {} }, badFilename);
  } catch (error) {
    code = error.code;
  }
  if (code !== "ERR_INVALID_ARG_TYPE") {
    throw new Error(`expected ERR_INVALID_ARG_TYPE for filename ${String(badFilename)}, got ${code}`);
  }
}

let message = "";
try {
  process.dlopen({ exports: {} }, "/__thinpack__/addon.node");
} catch (error) {
  message = String(error.message);
}
if (!message.includes("/__thinpack__/addon.node") || !message.includes("require the `napi` capability")) {
  throw new Error(`unexpected dlopen error: ${message}`);
}
"#,
            )
            .expect("process.dlopen behavior");
    }

    #[test]
    fn features_gate_tls_and_typescript_on_linked_capabilities() {
        let mut minimal = process_runtime(&[], false, false);
        minimal
            .execute_script(
                "<check-minimal-features>",
                r#"
const expected = {
  inspector: false,
  debug: false,
  uv: false,
  ipv6: true,
  tls_alpn: false,
  tls_sni: false,
  tls_ocsp: false,
  tls: false,
  openssl_is_boringssl: false,
  sea: false,
  cached_builtins: false,
  require_module: true,
  dtls: false,
  quic: false,
  typescript: false,
};
const keys = Object.keys(process.features).sort();
const expectedKeys = Object.keys(expected).sort();
if (keys.join(",") !== expectedKeys.join(",")) {
  throw new Error(`feature key mismatch: ${keys.join(",")} !== ${expectedKeys.join(",")}`);
}
for (const [k, v] of Object.entries(expected)) {
  if (process.features[k] !== v) {
    throw new Error(`minimal feature ${k}: got ${process.features[k]}, expected ${v}`);
  }
}
"#,
            )
            .expect("minimal process.features");

        let mut full = process_runtime(&["node:tls"], true, false);
        full.execute_script(
            "<check-tls-ts-features>",
            r#"
if (
  process.features.tls !== true ||
  process.features.tls_alpn !== true ||
  process.features.tls_sni !== true ||
  process.features.typescript !== "strip"
) {
  throw new Error(`unexpected linked features: ${JSON.stringify(process.features)}`);
}
"#,
        )
        .expect("linked process.features");
    }

    #[op2]
    #[string]
    fn op_loader_resolve_builtin(#[string] id: &str) -> Option<String> {
        match id {
            "fs" | "node:fs" => Some("node:fs".to_owned()),
            "node:sqlite" => Some("node:sqlite".to_owned()),
            _ => None,
        }
    }

    #[op2]
    fn op_test_recorded_exit_code(state: &OpState) -> i32 {
        state
            .try_borrow::<thinpack_core::ProcessExitCode>()
            .and_then(|code| code.0)
            .unwrap_or(-1)
    }

    #[test]
    fn get_builtin_module_validates_and_resolves() {
        const RESOLVE_OPS: &[OpDecl] = &[op_loader_resolve_builtin()];

        let mut fallback_rt = process_runtime(&["node:fs", "node:sqlite"], false, false);
        fallback_rt
            .execute_script(
                "<check-get-builtin-fallback>",
                r#"
const loaded = {};
globalThis.__thinpack_require__ = (id) => {
  if (id === "node:thinpack/internal/errors") {
    return {
      codes: {
        ERR_INVALID_ARG_TYPE: class extends TypeError {
          constructor(name) {
            super(name);
            this.code = "ERR_INVALID_ARG_TYPE";
          }
        },
      },
    };
  }
  return (loaded[id] ??= { id });
};

let badCode = null;
try {
  process.getBuiltinModule(123);
} catch (error) {
  badCode = error.code;
}
if (badCode !== "ERR_INVALID_ARG_TYPE") {
  throw new Error(`expected ERR_INVALID_ARG_TYPE, got ${badCode}`);
}
if (process.getBuiltinModule("node:thinpack/internal/errors") !== undefined) {
  throw new Error("internal node:thinpack/* must return undefined");
}
if (process.getBuiltinModule("thinpack/internal/errors") !== undefined) {
  throw new Error("internal thinpack/* must return undefined");
}
if (process.getBuiltinModule("sqlite") !== undefined) {
  throw new Error("node:-only sqlite must return undefined without node: prefix");
}
if (process.getBuiltinModule("node:sqlite")?.id !== "node:sqlite") {
  throw new Error("node:sqlite should resolve");
}
if (process.getBuiltinModule("fs")?.id !== "node:fs") {
  throw new Error("fs should resolve to node:fs");
}
if (process.getBuiltinModule("missing") !== undefined) {
  throw new Error("unknown builtin must return undefined");
}
"#,
            )
            .expect("getBuiltinModule fallback");

        let resolver_ext = Extension {
            name: "thinpack_test_resolve_builtin",
            ops: Cow::Borrowed(RESOLVE_OPS),
            ..Default::default()
        };
        let mut extensions = vec![loader_stub(), resolver_ext, io::init(), init()];
        let builtins = BuiltinSources::collect(&mut extensions);
        let mut op_rt =
            Runtime::new(extensions, builtins, Rc::new(NoopModuleLoader)).expect("start runtime");
        op_rt
            .execute_script(
                "<check-get-builtin-op>",
                r#"
globalThis.__thinpack_require__ = (id) => ({ resolved: id });
if (process.getBuiltinModule("fs")?.resolved !== "node:fs") {
  throw new Error("expected fs to delegate to op_loader_resolve_builtin");
}
if (process.getBuiltinModule("sqlite") !== undefined) {
  throw new Error("expected unresolvable sqlite to return undefined");
}
if (process.getBuiltinModule("node:sqlite")?.resolved !== "node:sqlite") {
  throw new Error("expected node:sqlite to resolve");
}
"#,
            )
            .expect("getBuiltinModule via op_loader_resolve_builtin");
    }

    #[test]
    fn load_env_file_reads_file_preserves_existing_and_reports_errors() {
        let dir = std::env::temp_dir().join(format!(
            "thinpack-node-process-env-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let env_file = dir.join("sample.env");
        std::fs::write(
            &env_file,
            "THINPACK_NEW_VAR=hello\nTHINPACK_EXISTING=overwritten\n",
        )
        .expect("write env file");
        let missing_file = dir.join("missing.env");
        let env_path = env_file.to_string_lossy().into_owned();
        let missing_path = missing_file.to_string_lossy().into_owned();

        let mut runtime = process_runtime(&[], false, false);
        runtime
            .execute_script(
                "<check-load-env-file>",
                &format!(
                    r#"
globalThis.__thinpack_require__ = (id) => {{
  if (id === "node:thinpack/internal/errors") {{
    return {{
      codes: {{
        ERR_INVALID_ARG_TYPE: class extends TypeError {{
          constructor(name) {{
            super(name);
            this.code = "ERR_INVALID_ARG_TYPE";
          }}
        }},
      }},
      UVException: class extends Error {{
        constructor(ctx) {{
          super(`${{ctx.syscall}} ${{ctx.errno}} ${{ctx.path}}`);
          this.errno = ctx.errno;
          this.syscall = ctx.syscall;
          this.path = ctx.path;
        }}
      }},
    }};
  }}
  if (id === "node:thinpack/internal/binding/util") {{
    return {{
      parseEnv(content) {{
        const out = Object.create(null);
        for (const line of content.split("\n")) {{
          const eq = line.indexOf("=");
          if (eq > 0) out[line.slice(0, eq)] = line.slice(eq + 1);
        }}
        return out;
      }},
    }};
  }}
  throw new Error(`unexpected require: ${{id}}`);
}};

if (process.loadEnvFile.length !== 0) {{
  throw new Error(`expected loadEnvFile.length === 0, got ${{process.loadEnvFile.length}}`);
}}
process.env.THINPACK_EXISTING = "kept";
process.loadEnvFile({env_path:?});
if (process.env.THINPACK_NEW_VAR !== "hello") {{
  throw new Error(`expected THINPACK_NEW_VAR=hello, got ${{process.env.THINPACK_NEW_VAR}}`);
}}
if (process.env.THINPACK_EXISTING !== "kept") {{
  throw new Error(`existing env var was overwritten: ${{process.env.THINPACK_EXISTING}}`);
}}

let missingErr = null;
try {{
  process.loadEnvFile({missing_path:?});
}} catch (error) {{
  missingErr = error;
}}
if (!missingErr || missingErr.syscall !== "open" || missingErr.path !== {missing_path:?}) {{
  throw new Error(`unexpected missing env file error: ${{missingErr}}`);
}}

let badTypeCode = null;
try {{
  process.loadEnvFile(42);
}} catch (error) {{
  badTypeCode = error.code;
}}
if (badTypeCode !== "ERR_INVALID_ARG_TYPE") {{
  throw new Error(`expected ERR_INVALID_ARG_TYPE, got ${{badTypeCode}}`);
}}
"#
                ),
            )
            .expect("process.loadEnvFile");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exit_code_records_in_op_state_on_finish() {
        const OPS: &[OpDecl] = &[op_test_recorded_exit_code()];
        const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new(
            "thinpack:test/finish-runner",
            r#"
const finishHooks = [];
Object.defineProperty(globalThis, "__thinpack_on_finish", {
  value: (fn) => finishHooks.push(fn),
  writable: true,
  enumerable: false,
  configurable: true,
});
globalThis.__thinpack_run_finish = () => {
  for (const fn of finishHooks) fn();
};
"#,
        )];
        let hook_ext = Extension {
            name: "thinpack_test_finish_hooks",
            ops: Cow::Borrowed(OPS),
            js_files: Cow::Borrowed(STARTUP),
            ..Default::default()
        };
        let mut extensions = vec![hook_ext, io::init(), init()];
        let builtins = BuiltinSources::collect(&mut extensions);
        let mut runtime =
            Runtime::new(extensions, builtins, Rc::new(NoopModuleLoader)).expect("start runtime");
        runtime
            .execute_script(
                "<check-exit-code-finish>",
                r"
process.exitCode = 42;
globalThis.__thinpack_run_finish();
const recorded = globalThis.__thinpack.core.ops.op_test_recorded_exit_code();
if (recorded !== 42) {
  throw new Error(`expected ProcessExitCode(42), got ${recorded}`);
}
",
            )
            .expect("exitCode recorded via op_process_set_exit_code");
    }
}
