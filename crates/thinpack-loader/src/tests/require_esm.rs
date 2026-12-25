use std::fs;

use super::harness::{FixtureDir, eval_runtime, path_literal, run_event_loop, url_literal};
use crate::{Main, ModuleFs, esm_loader, init, run};
use thinpack_core::{BuiltinSources, Runtime, file_url};
use thinpack_resolve::FileSystem as _;

fn runtime() -> Runtime {
    eval_runtime(Vec::new())
}

#[test]
fn require_esm_returns_namespace_and_shares_cache_with_dynamic_import() {
    let directory = FixtureDir::new("require-esm-cache");
    let dependency = directory.write(
        "dependency.mjs",
        "globalThis.__esmEvals = (globalThis.__esmEvals || 0) + 1;\n\
         export const value = 7;\n",
    );
    let path = path_literal(&dependency);
    let url = url_literal(&dependency);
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
if (require.cache[require.resolve({path})].exports !== first) throw new Error('require cache mismatch');
globalThis.__requiredNamespace = first;
Promise.resolve(import({url})).then((namespace) => {{
  globalThis.__importedNamespace = namespace;
}});
"
            ),
        )
        .expect("require the ES module");
    run_event_loop(&mut runtime, "run module event loop");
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
    let directory = FixtureDir::new("require-esm-module-exports");
    let lib = directory.write(
        "lib.mjs",
        "const fn = (x) => x + 1;\n\
         fn.answer = 42;\n\
         export default fn;\n\
         export { fn as 'module.exports' };\n",
    );
    let value = directory.write(
        "value.mjs",
        "const value = { answer: 9 };\nexport { value as 'module.exports' };\n",
    );
    let plain = directory.write("plain.mjs", "export const value = 7;\nexport default 1;\n");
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
if (require.cache[require.resolve({lib_path})].exports !== lib) {{
  throw new Error('require.cache did not store the module.exports value');
}}

const value = require({value_path});
if (typeof value !== 'object' || value.answer !== 9) {{
  throw new Error('non-default module.exports export was not returned');
}}
if (require.cache[require.resolve({value_path})].exports !== value) {{
  throw new Error('require.cache did not store the non-default module.exports value');
}}

const plain = require({plain_path});
if (typeof plain !== 'object' || plain.value !== 7 || plain.default !== 1) {{
  throw new Error('normal ES module did not return its namespace');
}}
if (require.cache[require.resolve({plain_path})].exports !== plain) {{
  throw new Error('require.cache did not store the namespace');
}}
"
            ),
        )
        .expect("require ES modules with and without a module.exports export");
}

#[test]
fn require_esm_reports_tla_and_caches_evaluation_failures() {
    let directory = FixtureDir::new("require-esm-errors");
    let tla = directory.write(
        "tla.mjs",
        "await Promise.resolve();\nexport const value = 1;\n",
    );
    let throwing = directory.write(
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
if (require.cache[require.resolve({tla_path})] !== undefined) throw new Error('TLA failure poisoned require.cache');

let throwFailure;
try {{ require({throw_path}); }} catch (error) {{ throwFailure = error; }}
if (!(throwFailure instanceof TypeError) || throwFailure.code !== 'ERR_ESM_BOOM' ||
    throwFailure.message !== 'esm boom') {{
  throw new Error('require did not preserve the module exception', {{ cause: throwFailure }});
}}
if (require.cache[require.resolve({throw_path})] !== undefined) throw new Error('eval failure poisoned require.cache');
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
    let directory = FixtureDir::new("require-esm-compile");
    let module = directory.write("module.mjs", "export const = ;\n");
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
    let directory = FixtureDir::new("require-esm-cycle");
    let entry = directory.write(
        "a.mjs",
        "import common from './b.cjs';\n\
         export const value = 'a';\n\
         export const seen = common.namespace;\n",
    );
    let _b = directory.write(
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
    let directory = FixtureDir::new("require-esm-import-first");
    let dependency = directory.write(
        "dependency.mjs",
        "globalThis.__importFirstEvals = (globalThis.__importFirstEvals || 0) + 1;\n\
         export const value = 11;\n",
    );
    let missing = directory.0.join("missing.mjs");
    let url = url_literal(&dependency);
    let missing_url = url_literal(&missing);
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
    run_event_loop(&mut runtime, "run event loop");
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
fn require_esm_facade_matches_node_interop_and_live_bindings() {
    let directory = FixtureDir::new("require-esm-facade");
    let facade = directory.write(
        "facade.mjs",
        "export let count = 0;\n\
         export function bump() { count += 1; }\n\
         export default function greet(name) { return 'hello ' + name; }\n\
         export const named = 'value';\n",
    );
    let nodefault = directory.write("nodefault.mjs", "export const value = 7;\n");
    let overridden = directory.write(
        "override.mjs",
        "export const __esModule = false;\nexport default 3;\n",
    );
    let facade_path = path_literal(&facade);
    let nodefault_path = path_literal(&nodefault);
    let override_path = path_literal(&overridden);
    let facade_url = url_literal(&facade);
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
    run_event_loop(&mut runtime, "run module event loop");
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

fn assert_host_cjs_import(prefix: &str, overwrite: Option<&str>, expected: u32, reason: &str) {
    let directory = FixtureDir::new(prefix);
    let cjs = directory.write("dep.cjs", "#!/usr/bin/env node\nexports.answer = 42;\n");
    let canonical_cjs = ModuleFs::Host.realpath(&cjs).expect("canonical cjs path");
    let url = file_url(&canonical_cjs).expect("cjs file URL");
    let url_lit = url_literal(&cjs);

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
    if let Some(updated) = overwrite {
        fs::write(&cjs, updated).expect("overwrite host CJS file with updated source");
    }

    runtime
        .execute_script(
            "<import-cjs>",
            &format!(
                r"
globalThis.__cjsAnswer = undefined;
globalThis.__cjsDefault = undefined;
import({url_lit}).then((namespace) => {{
  globalThis.__cjsAnswer = namespace.answer;
  globalThis.__cjsDefault = namespace.default.answer;
}});
"
            ),
        )
        .expect("start dynamic import of CJS module");
    run_event_loop(&mut runtime, "evaluate CJS facade");
    runtime
        .execute_script(
            "<check-cjs>",
            &format!(
                r"
if (globalThis.__cjsAnswer !== {expected} || globalThis.__cjsDefault !== {expected}) {{
  throw new Error('unexpected CJS exports: ' + String(globalThis.__cjsAnswer) + '/' + String(globalThis.__cjsDefault));
}}
"
            ),
        )
        .expect("CJS exports matched");
    assert!(loader.take_cjs_source(url.as_str()).is_none(), "{reason}");
}

#[test]
fn esm_import_of_unmodified_host_commonjs_consumes_one_shot_source() {
    assert_host_cjs_import(
        "require-esm-cjs-one-shot",
        None,
        42,
        "stashed CJS source must be removed once consumed",
    );
}

#[test]
fn esm_import_of_modified_host_commonjs_does_not_serve_stale_source() {
    assert_host_cjs_import(
        "require-esm-cjs-stale-host",
        Some("#!/usr/bin/env node\nexports.answer = 999;\n"),
        999,
        "stale CJS source entry must have been discarded",
    );
}

#[cfg(unix)]
#[test]
fn symlinked_directory_shares_require_and_import_module_identity() {
    use std::os::unix::fs::symlink;

    let directory = FixtureDir::new("symlink-root-identity");
    let real = directory.0.join("real");
    let sym = directory.0.join("sym");
    let esm_first = directory.write(
        "real/esm-first.mjs",
        "globalThis.__symEsmFirst = (globalThis.__symEsmFirst || 0) + 1;\n\
         export const url = import.meta.url;\n",
    );
    let req_first = directory.write(
        "real/req-first.mjs",
        "globalThis.__symReqFirst = (globalThis.__symReqFirst || 0) + 1;\n\
         export const url = import.meta.url;\n",
    );
    let helper_cjs = directory.write(
        "real/helper.cjs",
        "globalThis.__symCjsLoads = (globalThis.__symCjsLoads || 0) + 1;\n\
         exports.filename = __filename;\n",
    );
    symlink(&real, &sym).expect("create symlinked root");

    let real_esm_first = ModuleFs::Host.realpath(&esm_first).expect("real esm-first");
    let real_req_first = ModuleFs::Host.realpath(&req_first).expect("real req-first");
    let real_helper_cjs = ModuleFs::Host
        .realpath(&helper_cjs)
        .expect("real helper.cjs");
    let sym_esm_first = sym.join("esm-first.mjs");
    let sym_req_first = sym.join("req-first.mjs");
    let sym_helper_cjs = sym.join("helper.cjs");

    let mut runtime = runtime();
    runtime
        .execute_script(
            "<symlink-identity>",
            &format!(
                r"
globalThis.__done = false;
const reqFirst = require({sym_req_first_path});
if (require.cache[{sym_req_first_path}] !== undefined) {{
  throw new Error('require.cache unexpectedly keyed by unresolved symlink path');
}}
if (require.cache[require.resolve({sym_req_first_path})].exports !== reqFirst) {{
  throw new Error('require.cache did not store canonical realpath key');
}}
if (reqFirst.url !== {real_req_first_url}) {{
  throw new Error('require(esm) import.meta.url was not canonical: ' + reqFirst.url);
}}

Promise.all([
  import({sym_req_first_url}),
  import({real_req_first_url}),
  import({sym_esm_first_url}),
  import({sym_helper_cjs_url}),
]).then(([impReqSym, impReqReal, impEsmFirst, impCjs]) => {{
  if (impReqSym !== reqFirst || impReqReal !== reqFirst || globalThis.__symReqFirst !== 1) {{
    throw new Error('require-then-import did not share canonical ESM module');
  }}
  const reqEsmFirst = require({sym_esm_first_path});
  if (reqEsmFirst !== impEsmFirst || globalThis.__symEsmFirst !== 1) {{
    throw new Error('import-then-require did not share canonical ESM module');
  }}
  if (impEsmFirst.url !== {real_esm_first_url}) {{
    throw new Error('import(fileUrl) import.meta.url was not canonical: ' + impEsmFirst.url);
  }}
  if (require.cache[require.resolve({sym_esm_first_path})].exports !== reqEsmFirst) {{
    throw new Error('import-then-require cache key mismatch');
  }}
  const reqCjs = require({sym_helper_cjs_path});
  if (globalThis.__symCjsLoads !== 1 || impCjs.default !== reqCjs) {{
    throw new Error('import-then-require CJS loaded twice: loads=' + globalThis.__symCjsLoads);
  }}
  if (reqCjs.filename !== {real_helper_cjs_path}) {{
    throw new Error('CJS __filename was not canonical: ' + reqCjs.filename);
  }}
  globalThis.__done = true;
}});
",
                sym_req_first_path = path_literal(&sym_req_first),
                sym_req_first_url = url_literal(&sym_req_first),
                real_req_first_url = url_literal(&real_req_first),
                sym_esm_first_path = path_literal(&sym_esm_first),
                sym_esm_first_url = url_literal(&sym_esm_first),
                real_esm_first_url = url_literal(&real_esm_first),
                sym_helper_cjs_path = path_literal(&sym_helper_cjs),
                sym_helper_cjs_url = url_literal(&sym_helper_cjs),
                real_helper_cjs_path = path_literal(&real_helper_cjs),
            ),
        )
        .expect("start symlink identity checks");
    run_event_loop(&mut runtime, "run symlink identity event loop");
    runtime
        .execute_script(
            "<verify-symlink-identity>",
            "if (!globalThis.__done) throw new Error('symlink identity checks did not settle');",
        )
        .expect("all symlink identity checks passed");
}

#[cfg(unix)]
#[test]
fn symlinked_directory_preserves_query_fragment_and_missing_url() {
    use std::os::unix::fs::symlink;
    use thinpack_core::js_string_literal;

    let directory = FixtureDir::new("symlink-root-query");
    let real = directory.0.join("real");
    let sym = directory.0.join("sym");
    let query_mod = directory.write("real/query.mjs", "export const url = import.meta.url;\n");
    symlink(&real, &sym).expect("create symlinked root");

    let real_query_mod = ModuleFs::Host.realpath(&query_mod).expect("real query.mjs");
    let sym_query_mod = sym.join("query.mjs");
    let sym_missing = sym.join("missing.mjs");
    let sym_query_url = format!(
        "{}?v=1#frag",
        file_url(&sym_query_mod).expect("sym query url")
    );
    let real_query_url = format!(
        "{}?v=1#frag",
        file_url(&real_query_mod).expect("real query url")
    );

    let mut runtime = runtime();
    runtime
        .execute_script(
            "<symlink-query-missing>",
            &format!(
                r"
globalThis.__done = false;
Promise.all([
  import({sym_query_url}),
  import({real_query_url}),
  import({sym_missing_url}).then(() => null, (error) => [error.code, error.url].join('|')),
]).then(([impQuerySym, impQueryReal, missingErr]) => {{
  if (impQuerySym !== impQueryReal || impQuerySym.url !== {real_query_url}) {{
    throw new Error('query/fragment file URL canonicalization mismatch: ' + impQuerySym.url);
  }}
  if (missingErr !== 'ERR_MODULE_NOT_FOUND|' + {sym_missing_url}) {{
    throw new Error('unexpected missing file URL error: ' + String(missingErr));
  }}
  globalThis.__done = true;
}});
",
                sym_query_url = js_string_literal(&sym_query_url),
                real_query_url = js_string_literal(&real_query_url),
                sym_missing_url = url_literal(&sym_missing),
            ),
        )
        .expect("start symlink query/missing checks");
    run_event_loop(&mut runtime, "run symlink query/missing event loop");
    runtime
        .execute_script(
            "<verify-symlink-query-missing>",
            "if (!globalThis.__done) throw new Error('symlink query/missing checks did not settle');",
        )
        .expect("symlink query/fragment and missing URL checks passed");
}
