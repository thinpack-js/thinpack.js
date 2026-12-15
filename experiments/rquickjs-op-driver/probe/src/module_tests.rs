use crate::test_support::{TestEnv, vfs_from_sources};

fn start_esm_import(env: &TestEnv, specifier: &str) {
    env.eval(&format!(
        r#"
        try {{
          globalThis.entryCompletion = import({specifier:?});
          globalThis.entryCompletion.then(
            (namespace) => {{ globalThis.importNamespace = namespace; }},
            (error) => {{ globalThis.importFailure = String(error?.message ?? error); }},
          );
          globalThis.entryCompletion.catch(() => {{}});
        }} catch (error) {{
          globalThis.importFailure = String(error?.message ?? error);
          globalThis.entryCompletion = Promise.reject(error);
          globalThis.entryCompletion.catch(() => {{}});
        }}
        "#
    ));
}

#[test]
fn esm_static_imports_exports_cjs_facade_and_import_meta() {
    let files = vfs_from_sources(&[
        ("/app/package.json", r#"{"type":"module"}"#),
        (
            "/app/lib.js",
            r#"
            export const value = 7;
            export function add(a, b) { return a + b; }
            export default "lib-default";
            "#,
        ),
        (
            "/app/data.cjs",
            r#"
            module.exports = { kind: "cjs", count: 3 };
            "#,
        ),
        (
            "/app/entry.js",
            r#"
            import libDefault, { add, value as renamed } from "./lib.js";
            import * as namespace from "./lib.js";
            import cjs from "./data.cjs";
            const awaited = await Promise.resolve("tla");
            export const result = {
              sum: add(20, 22),
              renamed,
              libDefault,
              namespaceKeys: Object.keys(namespace).sort().join(","),
              namespaceDefault: namespace.default,
              cjs,
              awaited,
              url: import.meta.url,
            };
            "#,
        ),
    ]);
    let env = TestEnv::new(files, true);
    start_esm_import(&env, "/app/entry.js");
    env.drain_jobs();
    env.eval(
        r#"
        if (globalThis.importFailure) throw new Error(globalThis.importFailure);
        const namespace = globalThis.importNamespace;
        if (!namespace) throw new Error("ESM import did not settle");
        const result = namespace.result;
        const check = (label, actual, expected) => {
          if (actual !== expected) throw new Error(`${label}: ${actual} !== ${expected}`);
        };
        check("sum", result.sum, 42);
        check("renamed", result.renamed, 7);
        check("libDefault", result.libDefault, "lib-default");
        check("namespaceKeys", result.namespaceKeys, "add,default,value");
        check("namespaceDefault", result.namespaceDefault, "lib-default");
        check("cjs kind", result.cjs.kind, "cjs");
        check("cjs count", result.cjs.count, 3);
        check("awaited", result.awaited, "tla");
        check("import.meta.url", result.url, "file:///app/entry.js");
        "#,
    );
}

#[tokio::test(flavor = "current_thread")]
async fn esm_top_level_await_completes_through_timer_event_loop() {
    let files = vfs_from_sources(&[
        (
            "/app/delay.mjs",
            r#"
            export const delay = (ms, value) =>
              new Promise((resolve) => setTimeout(() => resolve(value), ms));
            "#,
        ),
        (
            "/app/entry.mjs",
            r#"
            import { delay } from "./delay.mjs";
            const value = await delay(5, "timer-awaited");
            globalThis.tlaResult = value;
            export default value;
            "#,
        ),
    ]);
    let env = TestEnv::new(files, true);
    start_esm_import(&env, "/app/entry.mjs");
    let exit = env.run_event_loop().await;
    assert_eq!(exit, 0);
    assert_eq!(
        env.eval_value::<String>("String(globalThis.importFailure ?? '')"),
        ""
    );
    assert_eq!(
        env.eval_value::<String>("String(globalThis.tlaResult)"),
        "timer-awaited"
    );
    assert_eq!(
        env.eval_value::<String>("String(globalThis.importNamespace?.default)"),
        "timer-awaited"
    );
}

#[test]
fn esm_top_level_await_rejection_propagates() {
    let files = vfs_from_sources(&[(
        "/app/entry.mjs",
        r#"
        await Promise.resolve();
        throw new Error("tla rejected");
        "#,
    )]);
    let env = TestEnv::new(files, true);
    start_esm_import(&env, "/app/entry.mjs");
    env.drain_jobs();
    assert_eq!(
        env.eval_value::<String>("String(globalThis.importFailure ?? '')"),
        "tla rejected"
    );
    assert!(env.eval_value::<bool>("globalThis.importNamespace === undefined"));
}

#[test]
fn commonjs_require_cache_cycles_builtins_and_missing_modules() {
    let files = vfs_from_sources(&[
        (
            "/app/a.cjs",
            r#"
            exports.value = 41;
            globalThis.aLoads = (globalThis.aLoads ?? 0) + 1;
            "#,
        ),
        (
            "/app/cycle-a.cjs",
            r#"
            exports.name = "a";
            const b = require("./cycle-b.cjs");
            exports.bName = b.name;
            exports.bSawA = b.sawA;
            "#,
        ),
        (
            "/app/cycle-b.cjs",
            r#"
            const a = require("./cycle-a.cjs");
            exports.name = "b";
            exports.sawA = a.name;
            "#,
        ),
        (
            "/app/entry.cjs",
            r#"
            const a = require("./a.cjs");
            const cycle = require("./cycle-a.cjs");
            const buffer = require("node:buffer");
            const path = require("node:path");
            let missing = null;
            try {
              require("./missing.cjs");
            } catch (error) {
              missing = [error.code, String(error.message).includes("Cannot find module")];
            }
            globalThis.cjsResult = {
              a,
              sameA: require("./a.cjs") === a,
              cycle,
              builtinSame: buffer === require("node:buffer"),
              pathJoin: path.posix.join("x", "y"),
              cacheEntry: globalThis.__thinpack_require_cache?.[__filename]?.exports === module.exports,
              moduleFilename: __filename,
              moduleDirname: __dirname,
              mainIsModule: require.main === module,
              missing,
            };
            "#,
        ),
    ]);
    let env = TestEnv::new(files, true);
    env.install_cjs_entry("/app/entry.cjs");
    env.eval(
        r#"
        try {
          __thinpack_run_main();
          globalThis.entryCompletion = Promise.resolve();
        } catch (error) {
          globalThis.entryCompletion = Promise.reject(error);
        }
        globalThis.entryCompletion.catch(() => {});
        "#,
    );
    env.drain_jobs();
    env.eval(
        r#"
        const r = globalThis.cjsResult;
        if (!r) throw new Error("CJS entry did not run");
        const check = (label, actual, expected) => {
          if (actual !== expected) throw new Error(`${label}: ${actual} !== ${expected}`);
        };
        check("a value", r.a.value, 41);
        check("a cached", r.sameA, true);
        check("a loads once", globalThis.aLoads, 1);
        check("cycle a", r.cycle.name, "a");
        check("cycle b sees a", r.cycle.bSawA, "a");
        check("cycle a sees b", r.cycle.bName, "b");
        check("builtin cached", r.builtinSame, true);
        check("path join", r.pathJoin, "x/y");
        check("require cache", r.cacheEntry, true);
        check("filename", r.moduleFilename, "/app/entry.cjs");
        check("dirname", r.moduleDirname, "/app");
        check("require.main", r.mainIsModule, true);
        check("missing code", r.missing[0], "MODULE_NOT_FOUND");
        check("missing message", r.missing[1], true);
        "#,
    );
}

#[test]
fn dynamic_import_from_commonjs_settles_top_level_await() {
    let files = vfs_from_sources(&[
        (
            "/app/dynamic.mjs",
            r#"
            export const value = 99;
            export default "dynamic-default";
            export const url = import.meta.url;
            await Promise.resolve();
            "#,
        ),
        (
            "/app/entry.cjs",
            r#"
            globalThis.entryCompletion = import("./dynamic.mjs").then(
              (namespace) => {
                globalThis.dynamicResult = {
                  value: namespace.value,
                  def: namespace.default,
                  url: namespace.url,
                };
                return namespace;
              },
              (error) => {
                globalThis.dynamicFailure = String(error?.message ?? error);
                throw error;
              },
            );
            globalThis.entryCompletion.catch(() => {});
            "#,
        ),
    ]);
    let env = TestEnv::new(files, true);
    env.install_cjs_entry("/app/entry.cjs");
    env.eval(
        r#"
        try { __thinpack_run_main(); } catch (error) {
          globalThis.entryCompletion = Promise.reject(error);
          globalThis.entryCompletion.catch(() => {});
        }
        "#,
    );
    env.drain_jobs();
    env.eval(
        r#"
        if (globalThis.dynamicFailure) throw new Error(globalThis.dynamicFailure);
        const r = globalThis.dynamicResult;
        if (!r) throw new Error("dynamic import did not settle");
        const check = (label, actual, expected) => {
          if (actual !== expected) throw new Error(`${label}: ${actual} !== ${expected}`);
        };
        check("dynamic value", r.value, 99);
        check("dynamic default", r.def, "dynamic-default");
        check("dynamic url", r.url, "file:///app/dynamic.mjs");
        "#,
    );
}

#[test]
fn commonjs_require_of_esm_and_require_resolve() {
    let files = vfs_from_sources(&[
        (
            "/app/esm.mjs",
            r#"
            export const value = 123;
            export default "esm-default";
            "#,
        ),
        (
            "/app/async.mjs",
            r#"
            await new Promise(() => {});
            export const never = true;
            "#,
        ),
        (
            "/app/entry.cjs",
            r#"
            const namespace = require("./esm.mjs");
            const again = require("./esm.mjs");
            let resolved;
            try {
              resolved = require.resolve("./esm.mjs");
            } catch (error) {
              resolved = `ERR:${error?.message}`;
            }
            let missingResolve = null;
            try {
              require.resolve("./missing.mjs");
            } catch (error) {
              missingResolve = [error?.code, error?.message];
            }
            let asyncError = null;
            try {
              require("./async.mjs");
            } catch (error) {
              asyncError = [error?.code, error?.message];
            }
            globalThis.requireEsmResult = {
              value: namespace.value,
              def: namespace.default,
              cached: again === namespace,
              resolved,
              missingResolve,
              asyncError,
            };
            "#,
        ),
    ]);
    let env = TestEnv::new(files, true);
    env.install_cjs_entry("/app/entry.cjs");
    env.eval(
        r#"
        try {
          __thinpack_run_main();
          globalThis.entryCompletion = Promise.resolve();
        } catch (error) {
          globalThis.entryCompletion = Promise.reject(error);
        }
        globalThis.entryCompletion.catch(() => {});
        "#,
    );
    env.drain_jobs();
    env.eval(
        r#"
        const r = globalThis.requireEsmResult;
        if (!r) throw new Error("CJS entry did not run");
        const check = (label, actual, expected) => {
          if (actual !== expected) throw new Error(`${label}: ${actual} !== ${expected}`);
        };
        check("esm value", r.value, 123);
        check("esm default", r.def, "esm-default");
        check("esm cached", r.cached, true);
        check("esm resolved", r.resolved, "/app/esm.mjs");
        check("missing resolve code", r.missingResolve[0], "MODULE_NOT_FOUND");
        check(
          "missing resolve message",
          r.missingResolve[1],
          "Cannot find module './missing.mjs'",
        );
        check("async esm code", r.asyncError[0], "ERR_REQUIRE_ASYNC_MODULE");
        check(
          "async esm message",
          String(r.asyncError[1]).startsWith("require() cannot be used on an ES module with top-level await:"),
          true,
        );
        "#,
    );
}
