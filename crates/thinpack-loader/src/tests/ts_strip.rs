use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use thinpack_core::{BuiltinSources, Runtime, file_url, js_string_literal};
use thinpack_engine::Extension;
use thinpack_ops::{OpDecl, op2};

use crate::{Main, ModuleFs, esm_loader, init, run};

static STRIP_CALLS: AtomicUsize = AtomicUsize::new(0);

#[op2]
#[string]
fn op_module_strip_typescript_types(#[string] code: &str, #[string] _filename: &str) -> String {
    STRIP_CALLS.fetch_add(1, Ordering::Relaxed);
    code.replace(": number", "").replace(": string", "")
}

fn mock_ts_strip_extension() -> Extension {
    const OPS: &[OpDecl] = &[op_module_strip_typescript_types()];
    Extension {
        name: "mock_ts_strip",
        ops: Cow::Borrowed(OPS),
        ..Default::default()
    }
}

struct FixtureDir(PathBuf);

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> FixtureDir {
    let directory = std::env::temp_dir().join(format!(
        "thinpack-loader-ts-strip-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).expect("create fixture dir");
    FixtureDir(directory)
}

fn write(directory: &FixtureDir, name: &str, source: &str) -> PathBuf {
    let path = directory.0.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(&path, source).expect("write fixture file");
    path
}

fn runtime(with_ts_strip: bool) -> Runtime {
    let module_fs = ModuleFs::Host;
    let main = Main::Eval(String::new());
    let mut extensions = vec![init(main, module_fs.clone())];
    if with_ts_strip {
        extensions.push(mock_ts_strip_extension());
    }
    let builtins = BuiltinSources::collect(&mut extensions);
    let loader = esm_loader(module_fs, builtins.clone());
    let mut runtime = Runtime::new(extensions, builtins, loader).expect("start QuickJS");
    run(&mut runtime).expect("install eval require");
    runtime
}

fn path_literal(path: &Path) -> String {
    js_string_literal(path.to_str().expect("UTF-8 fixture path"))
}

fn url_literal(path: &Path) -> String {
    js_string_literal(file_url(path).expect("file URL").as_str())
}

fn run_loop(runtime: &mut Runtime) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("tokio runtime")
        .block_on(runtime.run_event_loop())
        .expect("run event loop");
}

#[test]
fn without_ts_strip_host_typescript_still_throws_unknown_extension() {
    let directory = fixture("absent");
    let ts_file = write(
        &directory,
        "config.ts",
        "const x: number = 1;\nmodule.exports = x;\n",
    );
    let mts_file = write(&directory, "config.mts", "export const x: number = 2;\n");
    let cts_file = write(
        &directory,
        "config.cts",
        "const x: number = 3;\nmodule.exports = x;\n",
    );

    let mut runtime = runtime(false);
    runtime
        .execute_script(
            "<check-no-strip>",
            &format!(
                r"
const assertError = (fn) => {{
  let caught;
  try {{ fn(); }} catch (error) {{ caught = error; }}
  if (!caught || caught.code !== 'ERR_UNKNOWN_FILE_EXTENSION') {{
    throw new Error('expected ERR_UNKNOWN_FILE_EXTENSION, got ' + caught);
  }}
  if (!caught.message.includes('TypeScript outside the packed payload is not type-stripped')) {{
    throw new Error('unexpected message: ' + caught.message);
  }}
}};
assertError(() => require({ts_path}));
assertError(() => require({mts_path}));
assertError(() => require({cts_path}));
globalThis.__done = false;
Promise.all([
  import({ts_url}).then(() => 'unexpected', (error) => error),
  import({mts_url}).then(() => 'unexpected', (error) => error),
  import({cts_url}).then(() => 'unexpected', (error) => error),
]).then((errors) => {{
  for (const error of errors) {{
    if (!error || error.code !== 'ERR_UNKNOWN_FILE_EXTENSION') {{
      throw new Error('expected ERR_UNKNOWN_FILE_EXTENSION on import, got ' + error);
    }}
  }}
  globalThis.__done = true;
}});
",
                ts_path = path_literal(&ts_file),
                mts_path = path_literal(&mts_file),
                cts_path = path_literal(&cts_file),
                ts_url = url_literal(&ts_file),
                mts_url = url_literal(&mts_file),
                cts_url = url_literal(&cts_file),
            ),
        )
        .expect("check error without ts_strip");
    run_loop(&mut runtime);
    runtime
        .execute_script(
            "<verify-done>",
            "if (!globalThis.__done) throw new Error('imports did not settle');",
        )
        .expect("imports rejected with ERR_UNKNOWN_FILE_EXTENSION");
}

#[test]
fn with_ts_strip_loads_host_ts_mts_and_cts_respecting_module_type() {
    STRIP_CALLS.store(0, Ordering::Relaxed);
    let directory = fixture("present");
    let cjs_ts = write(
        &directory,
        "cjs/value.ts",
        "#!/usr/bin/env node\nconst answer: number = 41;\nexports.answer = answer + 1;\n",
    );
    let cts = write(
        &directory,
        "cjs/helper.cts",
        "globalThis.__ctsLoads = (globalThis.__ctsLoads || 0) + 1;\nconst label: string = 'cts';\nexports.label = label;\n",
    );
    let _esm_pkg = write(&directory, "esm/package.json", r#"{"type":"module"}"#);
    let esm_ts = write(
        &directory,
        "esm/value.ts",
        "export const answer: number = 99;\n",
    );
    let mts = write(
        &directory,
        "cjs/helper.mts",
        "#!/usr/bin/env node\nexport const label: string = 'mts';\n",
    );
    let tsx = write(&directory, "cjs/view.tsx", "export const view = 1;\n");

    let mut runtime = runtime(true);
    runtime
        .execute_script(
            "<check-with-strip>",
            &format!(
                r"
const cjs = require({cjs_ts_path});
if (cjs.answer !== 42) throw new Error('cjs .ts mismatch: ' + cjs.answer);
const esmViaRequire = require({esm_ts_path});
if (esmViaRequire.answer !== 99) throw new Error('esm .ts via require mismatch');
const mtsViaRequire = require({mts_path});
if (mtsViaRequire.label !== 'mts') throw new Error('mts via require mismatch');

let tsxErr;
try {{ require({tsx_path}); }} catch (error) {{ tsxErr = error; }}
if (!tsxErr || tsxErr.code !== 'ERR_UNKNOWN_FILE_EXTENSION') {{
  throw new Error('expected .tsx to throw ERR_UNKNOWN_FILE_EXTENSION, got ' + tsxErr);
}}

globalThis.__done = false;
Promise.all([
  import({cts_url}),
  import({esm_ts_url}),
  import({mts_url}),
]).then(([ctsMod, esmMod, mtsMod]) => {{
  if (ctsMod.label !== 'cts') throw new Error('cts import mismatch: ' + ctsMod.label);
  const ctsViaRequire = require({cts_path});
  if (ctsViaRequire.label !== 'cts' || globalThis.__ctsLoads !== 1) {{
    throw new Error('cts cache mismatch: loads=' + globalThis.__ctsLoads);
  }}
  if (esmMod.answer !== 99 || mtsMod.label !== 'mts') {{
    throw new Error('esm import mismatch');
  }}
  if (esmMod !== esmViaRequire || mtsMod !== mtsViaRequire) {{
    throw new Error('esm cache mismatch');
  }}
  globalThis.__done = true;
}});
",
                cjs_ts_path = path_literal(&cjs_ts),
                esm_ts_path = path_literal(&esm_ts),
                mts_path = path_literal(&mts),
                cts_path = path_literal(&cts),
                tsx_path = path_literal(&tsx),
                cts_url = url_literal(&cts),
                esm_ts_url = url_literal(&esm_ts),
                mts_url = url_literal(&mts),
            ),
        )
        .expect("check host ts loading");
    run_loop(&mut runtime);
    runtime
        .execute_script(
            "<verify-done>",
            "if (!globalThis.__done) throw new Error('imports did not settle');",
        )
        .expect("all host ts/mts/cts imports passed");
    // cjs/value.ts (1) + esm/value.ts (1) + cjs/helper.mts (1) + cjs/helper.cts (1)
    assert_eq!(STRIP_CALLS.load(Ordering::Relaxed), 4);
}

#[test]
fn custom_require_extension_takes_precedence_over_ts_strip() {
    let directory = fixture("custom-ext");
    let ts_file = write(&directory, "custom.ts", "const value: number = 1;");
    let mut runtime = runtime(true);
    runtime
        .execute_script(
            "<custom-ext>",
            &format!(
                r"
require.extensions['.ts'] = (module, filename) => {{
  module.exports = 'custom:' + filename.endsWith('custom.ts');
}};
const result = require({path});
if (result !== 'custom:true') throw new Error('unexpected custom result: ' + result);
",
                path = path_literal(&ts_file),
            ),
        )
        .expect("custom require.extensions['.ts'] took precedence");
}
