use std::fs;
use std::path::{Path, PathBuf};

use crate::{Main, ModuleFs, esm_loader, init, run};
use thinpack_core::{BuiltinSources, Runtime, file_url, js_string_literal};

struct FixtureDir(PathBuf);

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> FixtureDir {
    let directory = std::env::temp_dir().join(format!(
        "thinpack-require-esm-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).expect("create a fixture directory");
    FixtureDir(directory)
}

fn write(directory: &FixtureDir, name: &str, source: &str) -> PathBuf {
    let path = directory.0.join(name);
    fs::write(&path, source).expect("write fixture module");
    path
}

fn runtime() -> Runtime {
    let module_fs = ModuleFs::Host;
    let main = Main::Eval(String::new());
    let mut extensions = vec![init(main, module_fs.clone())];
    let builtins = BuiltinSources::collect(&mut extensions);
    let loader = esm_loader(module_fs, builtins.clone());
    let mut runtime = Runtime::new(extensions, builtins, loader).expect("start QuickJS");
    run(&mut runtime).expect("install the eval entry's require");
    runtime
}

fn path_literal(path: &Path) -> String {
    js_string_literal(path.to_str().expect("UTF-8 fixture path"))
}

#[test]
fn require_esm_returns_namespace_and_shares_cache_with_dynamic_import() {
    let directory = fixture("cache");
    let dependency = write(
        &directory,
        "dependency.mjs",
        "globalThis.__esmEvals = (globalThis.__esmEvals || 0) + 1;\n\
         export const value = 7;\n",
    );
    let path = path_literal(&dependency);
    let url = js_string_literal(file_url(&dependency).expect("file URL").as_str());
    let mut runtime = runtime();
    runtime
        .execute_script(
            "<require-esm>",
            &format!(
                r"
const first = require({path});
const second = require({path});
if (first.value !== 7 || first !== second) throw new Error('namespace mismatch');
if (globalThis.__esmEvals !== 1) throw new Error('require evaluated twice');
if (require.cache[{path}].exports !== first) throw new Error('require cache mismatch');
globalThis.__requiredNamespace = first;
Promise.resolve(import({url})).then((namespace) => {{
  globalThis.__importedNamespace = namespace;
}});
"
            ),
        )
        .expect("require the ES module");
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("tokio runtime")
        .block_on(runtime.run_event_loop())
        .expect("run module event loop");
    runtime
        .execute_script(
            "<check-import-cache>",
            r"
if (globalThis.__importedNamespace !== globalThis.__requiredNamespace) {
  throw new Error('import did not reuse the required module namespace');
}
if (globalThis.__esmEvals !== 1) throw new Error('import evaluated the module twice');
",
        )
        .expect("dynamic import shared module cache");
}

#[test]
fn require_esm_honors_module_exports_export() {
    let directory = fixture("module-exports");
    let lib = write(
        &directory,
        "lib.mjs",
        "const fn = (x) => x + 1;\n\
         fn.answer = 42;\n\
         export default fn;\n\
         export { fn as 'module.exports' };\n",
    );
    let value = write(
        &directory,
        "value.mjs",
        "const value = { answer: 9 };\nexport { value as 'module.exports' };\n",
    );
    let plain = write(
        &directory,
        "plain.mjs",
        "export const value = 7;\nexport default 1;\n",
    );
    let lib_path = path_literal(&lib);
    let value_path = path_literal(&value);
    let plain_path = path_literal(&plain);
    let mut runtime = runtime();
    runtime
        .execute_script(
            "<require-esm-module-exports>",
            &format!(
                r"
const lib = require({lib_path});
if (typeof lib !== 'function' || lib.answer !== 42 || lib(1) !== 2) {{
  throw new Error('module.exports export was not returned directly');
}}
if (require({lib_path}) !== lib) throw new Error('module.exports export was not cached');
if (require.cache[{lib_path}].exports !== lib) {{
  throw new Error('require.cache did not store the module.exports value');
}}

const value = require({value_path});
if (typeof value !== 'object' || value.answer !== 9) {{
  throw new Error('non-default module.exports export was not returned');
}}
if (require.cache[{value_path}].exports !== value) {{
  throw new Error('require.cache did not store the non-default module.exports value');
}}

const plain = require({plain_path});
if (typeof plain !== 'object' || plain.value !== 7 || plain.default !== 1) {{
  throw new Error('normal ES module did not return its namespace');
}}
if (require.cache[{plain_path}].exports !== plain) {{
  throw new Error('require.cache did not store the namespace');
}}
"
            ),
        )
        .expect("require ES modules with and without a module.exports export");
}

#[test]
fn require_esm_reports_tla_and_caches_evaluation_failures() {
    let directory = fixture("errors");
    let tla = write(
        &directory,
        "tla.mjs",
        "await Promise.resolve();\nexport const value = 1;\n",
    );
    let throwing = write(
        &directory,
        "throw.mjs",
        "const error = new TypeError('esm boom');\nerror.code = 'ERR_ESM_BOOM';\nthrow error;\n",
    );
    let tla_path = path_literal(&tla);
    let throw_path = path_literal(&throwing);
    let mut runtime = runtime();
    runtime
        .execute_script(
            "<require-esm-errors>",
            &format!(
                r"
let tlaFailure;
try {{ require({tla_path}); }} catch (error) {{ tlaFailure = error; }}
if (tlaFailure?.code !== 'ERR_REQUIRE_ASYNC_MODULE') {{
  throw new Error('expected ERR_REQUIRE_ASYNC_MODULE', {{ cause: tlaFailure }});
}}
if (!String(tlaFailure.message).startsWith(
  'require() cannot be used on an ES module with top-level await: ',
)) {{
  throw new Error('unexpected TLA message: ' + tlaFailure.message);
}}
if (require.cache[{tla_path}] !== undefined) throw new Error('TLA failure poisoned require.cache');

let throwFailure;
try {{ require({throw_path}); }} catch (error) {{ throwFailure = error; }}
if (!(throwFailure instanceof TypeError) || throwFailure.code !== 'ERR_ESM_BOOM' ||
    throwFailure.message !== 'esm boom') {{
  throw new Error('require did not preserve the module exception', {{ cause: throwFailure }});
}}
if (require.cache[{throw_path}] !== undefined) throw new Error('eval failure poisoned require.cache');
let repeated;
try {{ require({throw_path}); }} catch (error) {{ repeated = error; }}
if (!(repeated instanceof TypeError) || repeated.code !== 'ERR_ESM_BOOM') {{
  throw new Error('repeated require did not preserve failure', {{ cause: repeated }});
}}
"
            ),
        )
        .expect("report TLA and evaluation failures");
}

#[test]
fn require_esm_cleans_up_after_a_compile_failure() {
    let directory = fixture("compile");
    let module = write(&directory, "module.mjs", "export const = ;\n");
    let path = path_literal(&module);
    let mut runtime = runtime();
    runtime
        .execute_script(
            "<require-invalid>",
            &format!(
                r"
let failure;
try {{ require({path}); }} catch (error) {{ failure = error; }}
if (!(failure instanceof SyntaxError)) {{
  throw new Error('expected SyntaxError', {{ cause: failure }});
}}
"
            ),
        )
        .expect("report the compile failure");
    fs::write(&module, "export const value = 5;\n").expect("repair fixture module");
    runtime
        .execute_script(
            "<require-repaired>",
            &format!(
                r"
const namespace = require({path});
if (namespace.value !== 5) throw new Error('repaired module was not loaded');
"
            ),
        )
        .expect("retry the repaired module");
}

#[test]
fn require_esm_handles_a_cycle_through_commonjs() {
    let directory = fixture("cycle");
    let entry = write(
        &directory,
        "a.mjs",
        "import common from './b.cjs';\n\
         export const value = 'a';\n\
         export const seen = common.namespace;\n",
    );
    let _b = write(
        &directory,
        "b.cjs",
        "module.exports = { namespace: require('./a.mjs') };\n",
    );
    let path = path_literal(&entry);
    let mut runtime = runtime();
    runtime
        .execute_script(
            "<require-esm-cycle>",
            &format!(
                r"
const namespace = require({path});
if (namespace.value !== 'a') throw new Error('cycle namespace missing export');
if (namespace.seen !== namespace) throw new Error('cycle did not reuse the module namespace');
"
            ),
        )
        .expect("require the cyclic module graph");
}

#[test]
fn dynamic_import_then_require_shares_cache_and_reports_loader_error_fields() {
    let directory = fixture("import-first");
    let dependency = write(
        &directory,
        "dependency.mjs",
        "globalThis.__importFirstEvals = (globalThis.__importFirstEvals || 0) + 1;\n\
         export const value = 11;\n",
    );
    let missing = directory.0.join("missing.mjs");
    let url = js_string_literal(file_url(&dependency).expect("file URL").as_str());
    let missing_url = js_string_literal(file_url(&missing).expect("missing URL").as_str());
    let path = path_literal(&dependency);
    let mut runtime = runtime();
    runtime
        .execute_script(
            "<import-before-require>",
            &format!(
                r"
globalThis.__imported = undefined;
globalThis.__missingFailure = undefined;
Promise.all([
  import({url}).then((namespace) => {{
    globalThis.__imported = namespace;
  }}),
  import({missing_url}).then(undefined, (error) => {{
    globalThis.__missingFailure = [error.name, error.code, error.url].join('|');
  }}),
]);
"
            ),
        )
        .expect("start dynamic imports");
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("tokio runtime")
        .block_on(runtime.run_event_loop())
        .expect("run event loop");
    runtime
        .execute_script(
            "<require-after-import>",
            &format!(
                r"
const namespace = require({path});
if (namespace !== globalThis.__imported) throw new Error('require did not reuse imported namespace');
if (namespace.value !== 11 || globalThis.__importFirstEvals !== 1) {{
  throw new Error('module evaluated twice');
}}
const expectedUrl = {missing_url};
if (globalThis.__missingFailure !== 'Error|ERR_MODULE_NOT_FOUND|' + expectedUrl) {{
  throw new Error('unexpected loader error fields: ' + String(globalThis.__missingFailure));
}}
"
            ),
        )
        .expect("require the imported module and check loader error fields");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one script checks the facade descriptor, live bindings, and Node interop branches together"
)]
fn require_esm_facade_matches_node_interop_and_live_bindings() {
    let directory = fixture("facade");
    let facade = write(
        &directory,
        "facade.mjs",
        "export let count = 0;\n\
         export function bump() { count += 1; }\n\
         export default function greet(name) { return 'hello ' + name; }\n\
         export const named = 'value';\n",
    );
    let nodefault = write(&directory, "nodefault.mjs", "export const value = 7;\n");
    let overridden = write(
        &directory,
        "override.mjs",
        "export const __esModule = false;\nexport default 3;\n",
    );
    let facade_path = path_literal(&facade);
    let nodefault_path = path_literal(&nodefault);
    let override_path = path_literal(&overridden);
    let facade_url = js_string_literal(file_url(&facade).expect("file URL").as_str());
    let mut runtime = runtime();
    runtime
        .execute_script(
            "<require-esm-facade>",
            &format!(
                r"
const facade = require({facade_path});
const keys = '__esModule,bump,count,default,named';
if (Object.keys(facade).join(',') !== keys) {{
  throw new Error('unexpected facade keys: ' + Object.keys(facade).join(','));
}}
if (Object.getOwnPropertyNames(facade).join(',') !== keys) {{
  throw new Error('unexpected facade own names: ' + Object.getOwnPropertyNames(facade).join(','));
}}
const marker = Object.getOwnPropertyDescriptor(facade, '__esModule');
if (!marker || marker.value !== true || marker.writable !== true ||
    marker.enumerable !== true || marker.configurable !== false) {{
  throw new Error('unexpected __esModule descriptor');
}}
if (Object.getPrototypeOf(facade) !== null || Object.isExtensible(facade)) {{
  throw new Error('facade is not a sealed null-prototype module namespace');
}}
if (Object.prototype.toString.call(facade) !== '[object Module]') {{
  throw new Error('facade is not a Module namespace');
}}
const tag = Object.getOwnPropertyDescriptor(facade, Symbol.toStringTag);
if (!tag || tag.value !== 'Module' || tag.writable !== false ||
    tag.enumerable !== false || tag.configurable !== false) {{
  throw new Error('unexpected Symbol.toStringTag descriptor');
}}
const __importDefault = (mod) => mod && mod.__esModule ? mod : {{ default: mod }};
if (__importDefault(facade).default('world') !== 'hello world') {{
  throw new Error('__importDefault did not see the default export');
}}
if (facade.count !== 0 || facade.count === undefined) {{
  throw new Error('facade initial live binding was wrong');
}}
facade.bump();
if (facade.count !== 1) throw new Error('facade did not preserve live bindings');
let rejected = false;
try {{
  (function () {{ 'use strict'; facade.count = 9; }})();
}} catch (error) {{
  rejected = error instanceof TypeError;
}}
if (!rejected || facade.count !== 1) throw new Error('facade namespace was writable');

const plain = require({nodefault_path});
if (Object.hasOwn(plain, '__esModule') || Object.keys(plain).join(',') !== 'value') {{
  throw new Error('module without default should stay the raw namespace');
}}

const override = require({override_path});
if (!Object.hasOwn(override, '__esModule') || override.__esModule !== false ||
    Object.keys(override).join(',') !== '__esModule,default') {{
  throw new Error('explicit __esModule export was not preserved');
}}

globalThis.__requireFacade = facade;
Promise.resolve(import({facade_url})).then((namespace) => {{
  globalThis.__importedFacade = namespace;
}});
"
            ),
        )
        .expect("require ES module facades");
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("tokio runtime")
        .block_on(runtime.run_event_loop())
        .expect("run module event loop");
    runtime
        .execute_script(
            "<check-require-esm-facade>",
            r"
const requiredFacade = globalThis.__requireFacade;
const importedFacade = globalThis.__importedFacade;
if (requiredFacade === importedFacade) {
  throw new Error('require facade reused the import namespace');
}
if (Object.hasOwn(importedFacade, '__esModule')) {
  throw new Error('import namespace gained require __esModule marker');
}
if (importedFacade.default('z') !== 'hello z' || importedFacade.named !== 'value') {
  throw new Error('import namespace lost exports');
}
",
        )
        .expect("check import namespace stays separate from require facade");
}

#[test]
fn esm_import_of_unmodified_host_commonjs_consumes_one_shot_source() {
    let directory = fixture("cjs-one-shot");
    let cjs = write(
        &directory,
        "dep.cjs",
        "#!/usr/bin/env node\nexports.answer = 42;\n",
    );
    let url = file_url(&cjs).expect("cjs file URL");
    let url_literal = js_string_literal(url.as_str());

    let module_fs = ModuleFs::Host;
    let main = Main::Eval(String::new());
    let mut extensions = vec![init(main, module_fs.clone())];
    let builtins = BuiltinSources::collect(&mut extensions);
    let loader = esm_loader(module_fs, builtins.clone());
    let state_loader = loader.clone();
    let mut runtime =
        Runtime::with_state_init(extensions, builtins, loader.clone(), move |state| {
            state.put(state_loader);
        })
        .expect("start QuickJS");
    run(&mut runtime).expect("install the eval entry's require");

    // Precompiling the CJS module builds its ESM facade and stashes its source.
    runtime.precompile_esm(&cjs).expect("precompile CJS facade");

    runtime
        .execute_script(
            "<import-cjs-one-shot>",
            &format!(
                r"
globalThis.__cjsAnswer = undefined;
globalThis.__cjsDefault = undefined;
import({url_literal}).then((namespace) => {{
  globalThis.__cjsAnswer = namespace.answer;
  globalThis.__cjsDefault = namespace.default.answer;
}});
"
            ),
        )
        .expect("start dynamic import of CJS module");
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("tokio runtime")
        .block_on(runtime.run_event_loop())
        .expect("evaluate CJS facade from stashed source");
    runtime
        .execute_script(
            "<check-cjs-one-shot>",
            r"
if (globalThis.__cjsAnswer !== 42 || globalThis.__cjsDefault !== 42) {
  throw new Error('unexpected CJS exports: ' + String(globalThis.__cjsAnswer) + '/' + String(globalThis.__cjsDefault));
}
",
        )
        .expect("CJS exports matched");
    assert!(
        loader.take_cjs_source(url.as_str()).is_none(),
        "stashed CJS source must be removed once consumed"
    );
}

#[test]
fn esm_import_of_modified_host_commonjs_does_not_serve_stale_source() {
    let directory = fixture("cjs-stale-host");
    let cjs = write(
        &directory,
        "dep.cjs",
        "#!/usr/bin/env node\nexports.answer = 42;\n",
    );
    let url = file_url(&cjs).expect("cjs file URL");
    let url_literal = js_string_literal(url.as_str());

    let module_fs = ModuleFs::Host;
    let main = Main::Eval(String::new());
    let mut extensions = vec![init(main, module_fs.clone())];
    let builtins = BuiltinSources::collect(&mut extensions);
    let loader = esm_loader(module_fs, builtins.clone());
    let state_loader = loader.clone();
    let mut runtime =
        Runtime::with_state_init(extensions, builtins, loader.clone(), move |state| {
            state.put(state_loader);
        })
        .expect("start QuickJS");
    run(&mut runtime).expect("install the eval entry's require");

    // Precompiling stashes the original source with its host metadata fingerprint.
    runtime.precompile_esm(&cjs).expect("precompile CJS facade");
    // Modify the host file on disk before evaluation: the stale cache entry must
    // be discarded so evaluation reads the updated source from disk.
    fs::write(&cjs, "#!/usr/bin/env node\nexports.answer = 999;\n")
        .expect("overwrite host CJS file with updated source");

    runtime
        .execute_script(
            "<import-cjs-modified>",
            &format!(
                r"
globalThis.__cjsAnswer = undefined;
globalThis.__cjsDefault = undefined;
import({url_literal}).then((namespace) => {{
  globalThis.__cjsAnswer = namespace.answer;
  globalThis.__cjsDefault = namespace.default.answer;
}});
"
            ),
        )
        .expect("start dynamic import of modified CJS module");
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("tokio runtime")
        .block_on(runtime.run_event_loop())
        .expect("evaluate CJS facade with fresh disk source");
    runtime
        .execute_script(
            "<check-cjs-modified>",
            r"
if (globalThis.__cjsAnswer !== 999 || globalThis.__cjsDefault !== 999) {
  throw new Error('served stale CJS exports: ' + String(globalThis.__cjsAnswer) + '/' + String(globalThis.__cjsDefault));
}
",
        )
        .expect("CJS exports reflected the modified host file");
    assert!(
        loader.take_cjs_source(url.as_str()).is_none(),
        "stale CJS source entry must have been discarded"
    );
}
