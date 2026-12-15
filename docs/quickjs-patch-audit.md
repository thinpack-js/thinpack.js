# QuickJS patch audit for the native rquickjs migration

## Scope and policy

This audit inventories all 93 `patches/quickjs-*.patch` files carried by the
`thinpack-js/v8x` checkout at commit
`/home/tw/.cargo/git/checkouts/v8x-3921f41add1f62af/0b06c56/patches/` and compares
their behavior with the unmodified QuickJS-NG sources vendored by
`rquickjs-sys 0.15.0` at
`/home/tw/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/rquickjs-sys-0.15.0/quickjs/`.

**No-patch decision:** Thinpack will use unmodified upstream QuickJS-NG 0.18 as
vendored by `rquickjs-sys` 0.15.0. The vendored QuickJS C sources must remain
untouched: do not apply, port, carry, or fork any `quickjs-*.patch`. Every
remaining behavior must be handled in Thinpack's Rust/JS layer, through public
upstream rquickjs/QuickJS-NG APIs, or documented as an accepted Node
compatibility gap.

The vendored source identifies itself as QuickJS-NG 0.18.0 in
`quickjs/quickjs.h` (`QJS_VERSION_MAJOR 0`, `QJS_VERSION_MINOR 18`,
`QJS_VERSION_PATCH 0`). v8x's patches are against QuickJS-NG 0.15.1
(`v8x/vendor/quickjs-ng/quickjs.h` reports minor 15), so several old fixes are
already present in 0.18 and several remaining patches target only v8x's
V8-C-API emulation or its V8 snapshot tape format.

### Disposition codes

For a behavior still missing in unmodified 0.18:

- **U** — already present upstream in unmodified 0.18; drop the v8x patch.
- **(a)** — already handled or replaceable in Thinpack's rquickjs/Rust/JS layer
  or engine facade (bootstrap script, loader, `node:*` adapter, host exception
  formatting, or a Thinpack-owned Rust module). Do not edit QuickJS.
- **(b)** — implementable using a feature/API already exposed by upstream
  QuickJS-NG 0.18 or rquickjs (`quickjs/quickjs.h` and/or the bindings in
  `rquickjs-sys-0.15.0/src/bindings/x86_64-unknown-linux-gnu.rs`), even if
  rquickjs's high-level Rust API needs a raw `rquickjs::qjs` call or a thin
  upstream rquickjs binding.
- **(c)** — observable Node/V8 compatibility gap that cannot be reproduced
  through the public unmodified engine API; accept/document it, or design around
  it in JS/Rust (for example by normalizing errors at the node:vm/loader
  boundary). This category includes V8-specific async stack stitching, exact
  engine wording for arbitrary user-caught errors, and engine memory/layout
  limits.
- **(d)** — nonessential/perf-only or dead v8x infrastructure; drop it.
- **Drop** in the priority column means the patch has no work item on the
  no-patch plan. A missing-behavior row can be `(c)`/P2 (accepted gap)
  or `(a)`/P1 (a JS/Rust shim is still optional).

Priority meanings:

- **P0** — required for the main packed/module/Node suite or basic correctness
  at cutover; there is an existing test or a core runtime/workload that depends
  on the behavior.
- **P1** — required for broad Node compatibility or a named capability; implement
  in the rquickjs/Rust/JS layer after P0.
- **P2** — edge case, cosmetic, or optional compatibility; accept/document or
  implement a JS shim when a test demands it.
- **Drop** — no task: upstream, snapshot-only, inspector-only, debug-only, or
  otherwise unused by Thinpack.

### Upstream API/binding facts used below

- `rquickjs-sys`'s binding file already exposes the public 0.18 APIs that matter
  for no-patch module/promise work: `JS_SetModuleLoaderFunc2`,
  `JS_SetModuleNormalizeFunc2`, `JS_SetDynamicImportFunc`,
  `JS_FinishDynamicImport`, `JS_LoadModule`, `JS_GetImportMeta`,
  `JS_GetModuleName`, `JS_GetModuleNamespace`, `JS_SetPromiseHook`,
  `JS_GetPendingJobContext`, `JS_PromiseThen`, `JS_PromiseMarkAsHandled`,
  `JS_PromiseState`, `JS_PromiseResult`, `JS_IsAsyncFunction`,
  `JS_GetClassID`, `JS_SetMemoryLimit`, `JS_GetTypedArrayBuffer`, and
  `JS_SetCanBlock`.
- The v8x-added `v82jsc_*` symbols and functions such as
  `JS_SetJobContextHooks`, `JS_SetPrepareStackTraceCallback`,
  `JS_VisitStackFrames`, `JS_SetMemoryLimitHandler`, `JS_ClearKeptObjects`,
  `JS_SetPreciseCoverageEnabled`, `JS_TriggerInterrupt`,
  `JS_SetDynamicImportHook`, and `JS_SetImportMetaHook` are not in the
  vendored 0.18 header or bindings.
  They must not be added to the QuickJS source.
- rquickjs 0.15.0 (`rquickjs-core-0.15.0/src/runtime/base.rs`) publicly exposes
  `set_loader`, `set_promise_hook`, `set_host_promise_rejection_tracker`,
  `set_interrupt_handler`, `set_memory_limit`, `set_max_stack_size`,
  `set_gc_threshold`, `run_gc`, and `memory_usage`. rquickjs's `Module` has
  public `declare`, `eval`, `meta`, `namespace`, and `import`; `Promise` has
  `state`, `result`, and `finish`. The loader trait currently has a synchronous
  `load` callback and attribute-aware `Resolver`/`Loader` signatures.
- v8x builds QuickJS with `NDEBUG`; rquickjs-sys does not define `NDEBUG`
  unless its `disable-assertions` Cargo feature is enabled. That is a build
  configuration choice (not a source patch), and debug assertions in the
  vendored 0.18 source must be kept in mind when exercising bytecode/object
  paths.

## 1. Snapshot, serializer, and v8x V8-C-API-only patches

These patches support v8x's V8 SnapshotCreator tape, V8 heap/profiler shims, or
the V8 C ABI facade. Thinpack's rquickjs/runtime migration uses none of that V8
C ABI and should not port the snapshot machinery. The production rquickjs
serializer (`__thinpack.core.serialize`/`deserialize`, worker `postMessage`,
loader hooks) is a Thinpack-owned Rust/JS implementation and is explicitly
listed as missing stubs in `crates/thinpack-engine-rquickjs/src/core.rs` and
`docs/engine-agnostic-core.md`; it must be implemented separately without
patching QuickJS.

| Patch | What it changes | Unmodified 0.18 | No-patch disposition / Thinpack evidence | Priority |
| --- | --- | --- | --- | --- |
| `quickjs-17-global-lexicals.patch` | Exposes QuickJS's internal `global_var_obj` for v8x snapshot serialization of global lexical bindings. | Not exposed upstream. | **(d)** V8 snapshot tape only; no Node runtime consumer. Drop with `src/quickjs/snapshot.rs`'s V8 API glue. | Drop |
| `quickjs-18-constructor-receiver.patch` | Adds `v82jsc_is_constructor_call` and a receiver-preserving `JS_CFUNC_constructor_or_func_magic_receiver` enum used by v8x's V8 function shim. | Not upstream. | **(d)** V8 C-API glue only (`v8x/src/quickjs/function.rs`); rquickjs/Rust does not use this enum. | Drop |
| `quickjs-18-function-closures.patch` | Adds ~2,100 lines of V8 snapshot tags: bytecode/C/bound function objects, closure cells, host objects, intrinsics registry, snapshot object/array/global/context, WeakMap/WeakSet/FinalizationRegistry/Proxy/module-namespace graph serialization and host callbacks. | Not in 0.18 (v8x snapshot format is custom). | **(d)** Snapshot-only V8 tape infrastructure. Structured clone needs only a Thinpack-owned serializer using public JS/QuickJS APIs; do not port any snapshot tags. | Drop |
| `quickjs-18-heap-object-enumeration.patch` | Adds `v82jsc_heap_objects`/`v82jsc_free_heap_objects` for V8 heap profiler snapshots. | Not upstream. | **(d)** V8 heap profiler glue; `memoryUsage` can use public `Runtime::memory_usage` (`rquickjs-core`), and there is no heap-snapshot Node feature in Thinpack's capability surface. | Drop |
| `quickjs-21-host-function-state.patch` | Snapshot serialization of host/C-function state (skips builtin function props, avoids prototypes). | Not upstream. | **(d)** Snapshot-only; no production consumer. | Drop |
| `quickjs-27-snapshot-builtin-helpers.patch` | Registers snapshot helper C functions (`call`, `hasOwnEnumProperty`, `getOwnPropertyKeys`) in the V8 intrinsic registry. | Not upstream. | **(d)** Snapshot-only. | Drop |
| `quickjs-29-structured-clone-objects.patch` | Makes `JS_WriteObject` write a plain object when bytecode/reference flags are absent, for v8x's serializer. | **U** for the behavior used by 0.18: 0.18's `JS_WriteObjectTag` already writes `BC_TAG_OBJECT` enumerable own properties; the v8x snapshot-object path does not exist upstream. | Drop. Implement the rquickjs structured-clone serializer in Rust/JS (`crates/thinpack-engine-rquickjs`, `crates/node/worker-threads`, loader hook bridge) rather than relying on V8 flags. Existing stubs are explicit in `crates/thinpack-engine-rquickjs/src/core.rs`; packed worker/hook tests exercise this. | Drop for patch; serializer P0 (separate) |
| `quickjs-47-native-weakref.patch` | Adds `v82jsc_new_weak_ref` and `v82jsc_weak_ref_is_live` for V8 C-API WeakRef handles. | Not upstream. | **(d)** V8 shim-only API; native JS `WeakRef` exists. | Drop |
| `quickjs-61-native-weakref-target.patch` | Adds `v82jsc_weak_ref_target` for the V8 shim. | Not upstream. | **(d)** V8 shim-only API. | Drop |
| `quickjs-67-snapshot-native-function-state.patch` | Snapshot serialization of native C-function object properties. | Not upstream. | **(d)** Snapshot-only. | Drop |
| `quickjs-68-snapshot-native-error-prototypes.patch` | Registers native error prototypes as snapshot intrinsics. | Not upstream. | **(d)** Snapshot-only. | Drop |
| `quickjs-78-preserve-private-snapshot-atoms.patch` | Serializes/deserializes private atoms in snapshot bytecode (`JS_WriteObjectAtoms`/`JS_ReadObjectAtoms`). | Not upstream; 0.18 still asserts/rejects `JS_ATOM_TYPE_PRIVATE` in the object atom table. | **(d)** Snapshot/V8-private-symbol glue. Avoid serializing private-symbol-keyed values through the embedder's C helper; ordinary JS class private fields are handled internally. If a Thinpack bytecode/serialized-value path ever hits the assert, keep it in JS/Rust rather than changing QuickJS. | Drop |
| `quickjs-98-reader-object-lifetimes.patch` | Refcounts objects in `BCReaderState.objects` and releases them in `bc_reader_free` (snapshot/reference reader lifetime fix). | Not present in 0.18 (`BC_add_object_ref1`, `JS_ReadTypedArray`, and `bc_reader_free` lack the extra refs). | **(d)/(c)** intended for v8x snapshot reference graphs. Thinpack's structured clone should not use QuickJS reference-mode object-graph decode as its primary graph representation; implement clone/transfer/cycle handling in the Thinpack serializer layer. Re-test any public `JS_ReadObject` reference use for cycles, and avoid it if it leaks/crashes. | P2 (verify, avoid) |
| `quickjs-100-snapshot-source-interning.patch` | Bytecode format version 28 deduplicates repeated function source strings in snapshots/bytecode. | Not upstream; 0.18 has `BC_VERSION 29` and writes source per function. | **(d)** Size/perf optimization for cached bytecode/snapshots; no behavioral Node test. Drop unless a future bytecode-size budget demands a Thinpack-owned compaction layer. | Drop |
| `quickjs-101-runtime-malloc-size.patch` | Adds `v82jsc_malloc_size` helper for the V8 memory accounting shim. | Not upstream. | **(d)** Use public `Runtime::memory_usage()`/`JS_ComputeMemoryUsage` in rquickjs; no V8 C-API helper. | Drop |

## 2. Module loading, TLA, import.meta, and synthetic modules

Thinpack's current loader (`crates/thinpack-loader/src/esm.rs`,
`crates/thinpack-loader/src/module.js`, `crates/thinpack-loader/src/module-hooks.js`,
`crates/thinpack-loader/src/hooks.js`) is built around `deno_core`/V8 module APIs.
The rquickjs backend already tracks module sources and `ModuleStatus` in
`ModuleStore` (`crates/thinpack-engine-rquickjs/src/lib.rs`) and uses
`Module::declare`/`Module::eval`/`Module::import`. Packed tests that make module
behavior a gate include `packed::esm-link-error`, `packed::esm-large-link-error`,
`packed::esm-dynamic-link-error`, `packed::esm-resolution-error`,
`packed::esm-hook-awaits-io`, `packed::esm-register-require-stays-sync`,
`packed::esm-hook-error`, `packed::esm-hashbang-nested-require-hooks`,
`packed::builtin-named-exports`, `packed::fs-named-exports`,
`packed::cjs-named-exports`, and `packed::esm-js-in-module-package` in
`crates/thinpack-rt/tests/packed.rs`.

| Patch | What it changes | Unmodified 0.18 | No-patch disposition / Thinpack evidence | Priority |
| --- | --- | --- | --- | --- |
| `quickjs-01-module-introspection.patch` | Adds `v82jsc_module_is_evaluated`, `v82jsc_module_eval_started`, `v82jsc_module_is_evaluating_async`, `has_loaded_module`, `get_loaded_module` for the v8x `Module::Evaluate` shim and stalled-TLA messages. | Helpers are absent; 0.18 has module status fields internally and `JS_GetModuleName`/`JS_GetModuleNamespace`, but no public "is evaluated" API. | **(a)** Do not port. Track module lifecycle in Thinpack/Rust `ModuleStore` from `Module::eval()` promises, `Promise::state()/result()`, and `Module::import` (the existing rquickjs backend already does this); declare each module once in the rquickjs loader to preserve the single-definition/no-rerun contract. Deduplicate loaded module requests in Thinpack's resolver/loader. | P1 |
| `quickjs-08-dynamic-import-hook.patch` | Adds an embedder `v82jsc_dyn_import_hook` called by `import()` with function/basename/specifier/attributes/resolving functions. | **U as public API but different shape:** 0.18 has `JS_SetDynamicImportFunc` and `JS_FinishDynamicImport`. Both are in `quickjs/quickjs.h` and already declared in `rquickjs-sys`'s x86_64 binding. rquickjs's high-level `Loader` trait currently only returns a synchronous module; it does not expose an async host dynamic-import callback. | **(b)** Wire dynamic imports to Thinpack's loader using the public `JS_SetDynamicImportFunc`/`JS_FinishDynamicImport` path through `rquickjs::qjs` raw FFI in `thinpack-engine-rquickjs` (or a thin upstream rquickjs integration). This is needed for async `module.register` hooks and dynamic loader errors; do not add `JS_SetDynamicImportHook`. Existing at-risk tests include `packed::esm-hook-awaits-io`, `packed::esm-dynamic-resolution-error`, and `packed::esm-dynamic-link-error`. Fallback synchronous `JS_LoadModule` is enough only for simple imports without async host hooks. | P0 |
| `quickjs-24-import-attribute-modules.patch` | Stops module-request dedup by name alone and respects import attributes in loaded-module identity; serializes attributes in module bytecode. | **Mostly U:** 0.18 has attribute-aware `js_module_attributes_equal`, `JSReqModuleEntry.attributes`, `js_find_loaded_module(name, attributes)`, `JS_SetModuleLoaderFunc2`, and `JS_SetModuleNormalizeFunc2`; rquickjs's `Resolver`/`Loader` traits already pass `ImportAttributes`. The one missing part is serializing `rme->attributes` in `JS_WriteModule`/`JS_ReadModule`. | **(b)/(a)** Use rquickjs's attribute-aware loader API. For the bytecode-cache edge case, skip QuickJS module bytecode caching for sources whose static imports carry non-default attributes, or make the cache key include attributes and redeclare from source; `Module::write` cannot represent per-request attributes in unmodified 0.18. Thinpack's loader already carries import attributes through its hook bridge (`encodeAttributes`/`parseAttributes` in `thinpack-loader/src/module-hooks.js`). | P1 (loader wiring); P2 cache caveat |
| `quickjs-34-import-error-location.patch` | Reports V8-style "The requested module '…' does not provide an export named '…'" and marks the importer module for the link-error stack. | Not upstream; 0.18's `js_resolve_export_throw_error` still produces `Could not find export '…' in module '…'` and does not set the importer `fileName`. | **(a)** Implement Node-style module-graph validation in the Thinpack Rust loader before/around Compile/Link, producing the `SyntaxError` message, `fileName`, and importer stack frame. The loader already has source and resolver hooks; use an existing workspace parser (`thinpack-analyze` already depends on `oxc_parser`, or add the parser to `thinpack-loader`) or source-offset scanning to identify the original specifier/import line, then throw from JS/Rust with a constructed stack. This is required by `packed::esm-link-error`, `packed::esm-large-link-error`, `packed::esm-dynamic-link-error`, and `packed::fs-named-exports-missing` (which assert exact messages and `file:///app/importer.mjs:1`/`:2` locations). Also update `crates/thinpack-loader/src/module.js`'s CJS compile failure stack handling to use the facade. | P0 |
| `quickjs-35-stalled-tla-location.patch` | Records the suspended async-module frame and exposes `v82jsc_module_stalled_location` for `GetStalledTopLevelAwaitMessages`. | Not upstream. | **(a)/(c)** Detect pending/stalled modules from the `Module::eval()` promise state in `ModuleStore` and report the module specifier (and TLA error) in JS/Rust. Exact source line/column of the stalled `await` is not available through public 0.18 APIs; accept less precise location if a message requires it, or document the gap. No current Thinpack test asserts the line/column. | P2 |
| `quickjs-39-promise-mark-handled.patch` | Marks synchronous module evaluation rejection promises as handled (engine internal) and exposes `JS_PromiseMarkAsHandled`. | **U:** 0.18 has `JS_PromiseMarkAsHandled` and calls `js_promise_set_handled` in `js_execute_sync_module`; the public symbol is in `quickjs.h` and the rquickjs binding, and `rquickjs::Promise::result` already marks rejected promises handled. | Drop. Use `Promise::result()`/`JS_PromiseMarkAsHandled` in the rquickjs backend's module/evaluation plumbing; the existing `thinpack-engine-rquickjs` rejection tracking already removes handled rejections (`crates/thinpack-engine-rquickjs/src/lib.rs`). | Drop |
| `quickjs-40-module-evaluation-exception.patch` | Exposes `v82jsc_module_get_exception` for reading `JSModuleDef.eval_exception`. | Not upstream; 0.18 stores `eval_exception` internally and surfaces it through the module's evaluation promise rejection. | **(a)** Use the `Module::eval()` promise's rejection result / `Promise::state()` in the Rust `ModuleStore` to populate `ModuleStatus::Rejected(ExceptionInfo)`; no C accessor needed. Existing contract tests in `crates/thinpack-engine-contract/src/cases/modules.rs` cover sync/TLA/syntax module rejection. | P1 |
| `quickjs-42-module-namespace-constructor.patch` | Adds `v82jsc_new_module_namespace` and `v82jsc_module_namespace_set` to create/set exports on V8 synthetic module namespaces. | Not upstream. 0.18 has public C-module APIs `JS_NewCModule`/`JS_AddModuleExport`/`JS_SetModuleExport` (already bound), and rquickjs exposes `Module::declare_def`/`Module::namespace`; pure JS modules expose real `JS_GetModuleNamespace`. | **(a)/(b)** Do not create raw namespace objects. Continue Thinpack's existing pattern of generating JS facade module sources for CommonJS/builtin/JSON (`module_from_format` in `crates/thinpack-loader/src/esm.rs` already emits JS wrappers for `commonjs` and `builtin`; emit a JS module for `json`, or use `Module::declare_def`/`JS_NewCModule` through public API where a native module is cleaner). Check packed named-export tests (`builtin-named-exports`, `fs-named-exports`, `cjs-named-exports`) and module namespace identity/immutability. | P1 (loader migration) |
| `quickjs-49-reexport-error-location.patch` | Refactors re-export missing-export errors to report the requesting module and specifier/import name. | Not upstream; 0.18 still reports the re-exported target module in `js_build_module_ns`/multi-level cases. | **(a)** Include re-exports in the Rust loader's ESM graph validation/error construction (same action as patch 34). This gives V8-style messages and importer locations without QuickJS source changes. | P1 |
| `quickjs-50-v8-undefined-export-message.patch` | Changes missing local export compile error to V8's `"Export 'x' is not defined in module"`. | Not upstream; 0.18 uses `"exported variable '%s' does not exist"` in `add_module_variables`. | **(a)/(c)** Translate the message at the loader/compilation boundary when compiling Thinpack-managed modules (inspect the `SyntaxError.message` in Rust/JS and rethrow a Node-shaped `SyntaxError` before user code sees it), or accept/document as an engine wording difference if a user evaluates module source directly. No current packed/local test requires the new wording. | P2 |
| `quickjs-63-host-import-meta.patch` | Adds `JS_SetImportMetaHook`/`v82jsc_mark_import_meta_initialized` so the host populates `import.meta` lazily once per module. | Hook is not upstream. 0.18 has public `JS_GetImportMeta`/`JS_GetImportMeta(ctx, m)` and rquickjs exposes `Module::meta()`; `import.meta` object is already created lazily/owned by the module. | **(a)/(b)** Populate `import.meta` from the Thinpack rquickjs loader when declaring/loading each module: call `Module::meta()` and set `url`, `filename`, `dirname`, `main`, and any supported `resolve` fields before evaluation. For statically imported modules, the rquickjs `Loader::load` callback receives the normalized name and returns the declared `Module`, so it can initialize metadata there; for root modules the same happens at declare time. Existing at-risk references are widespread (`crates/thinpack-rt/tests/packed.rs` uses `import.meta.url` in worker, module, and hook tests; `crates/thinpack-core/src/runtime.rs` uses `import.meta.main`). | P0 |

## 3. Error stacks, CallSite, async stacks, and error locations

Unmodified 0.18 has QuickJS's own `Error.stack` accessor and
`Error.prepareStackTrace`/`Error.captureStackTrace` implementation, producing
`    at ...` frame lines from `build_backtrace`. It does not prepend the V8
`name: message` header, does not add the rest of V8's `CallSite` methods, does
not stitch suspended async frames, and has the old QuickJS column/location
behavior. Thinpack's old stack formatting was largely in v8x
`src/quickjs/exception.rs` (V8 C-API callbacks, source-line column correction,
CallSite formatting, host stack boundaries) plus these C patches. In the
no-patch world, the replacement belongs in a Thinpack JS bootstrap
(`crates/thinpack-engine-rquickjs/src/core.rs`'s injected scripts or a shared
runtime bootstrap) for JS-visible `Error.prototype.stack`/`prepareStackTrace` and
in Rust exception conversion (`crates/thinpack-engine-rquickjs/src/lib.rs` and
`crates/thinpack-engine`'s `ExceptionInfo`) for host-visible `ExceptionInfo`.
The JS bootstrap can obtain QuickJS's real CallSite prototype from a temporary
`Error.prepareStackTrace = (_, frames) => frames` capture and add missing methods
to that prototype; it must preserve user-defined `Error.prepareStackTrace`.

Existing Node-compat tests that depend on stack shape include
`tests/node/compat/test/parallel/test-events-uncaught-exception-stack.js`
(asserts the first stack line is `Error` and subsequent lines start `    at`),
`test-util-getcallsites.js`, `test-util-getcallsites-preparestacktrace.js`
(currently ignored with reason "util.getCallSites does not honor
prepareStackTrace the way Node does"), and `test-util-exception-with-host-port.js`.
Packed tests assert stack locations in `packed::esm-link-error`,
`packed::esm-dynamic-link-error`, `packed::vm-compile-function-options`, and
loader hook errors.

| Patch | What it changes | Unmodified 0.18 | No-patch disposition / Thinpack evidence | Priority |
| --- | --- | --- | --- | --- |
| `quickjs-09-callsite-api.patch` | Captures `this_val` on frames and adds the remaining V8 CallSite surface (`getThis`, `getTypeName`, `getMethodName`, `getScriptNameOrSourceURL`, `getEvalOrigin`, `getPromiseIndex`, `getPosition`, enclosing line/column, `isEval`, `isToplevel`, `isAsync`, `isPromiseAll`, `toString`). | Base methods exist (`isNative`, `isConstructor`, `getFileName`, `getFunction`, `getFunctionName`, `getLineNumber`, `getColumnNumber`); the rest are absent. | **(a)/(c)** JS bootstrap can extend the CallSite prototype with faithful aliases/implementations for methods derivable from the base data (`getScriptNameOrSourceURL` → `getFileName`; JS `toString`; `getEvalOrigin`/`getPromiseIndex`/enclosing positions placeholders) and approximations for the rest. Data not exposed by native 0.18 (`this_val`, exact `isToplevel`/`isAsync`/`getMethodName`) is an accepted gap; Thinpack tests only consume `getFunctionName/getFileName/getLineNumber/getColumnNumber` in `crates/thinpack-node-internals/src/binding_util.js`'s `getCallSites`. | P1 |
| `quickjs-11-error-stack-header.patch` | Prepends V8's `name: message` header to Error stacks (lazily for genuine Errors) and filters derived Error constructor frames. | Not upstream; 0.18's `js_error_get_stack` returns raw frames, and `js_error_constructor` skips only the first level. | **(a)** Wrap the `Error.prototype.stack` accessor in the JS bootstrap to compute/prepend `<name>: <message>` using the error's current `name`/`message`, without double-prefixing frames/prepared results and preserving assignment semantics; normalize host-boundary `ExceptionInfo.stack` in Rust too. This is needed by `test-events-uncaught-exception-stack.js`, console/assert output, and loader error formatting. Derived-constructor frame filtering cannot be done perfectly after capture; accept that minor frame difference. | P0 (existing Node stack test + basic output) |
| `quickjs-16-async-stack-frame.patch` | Injects synthetic `at async file:line:col` frames on rejected Errors propagated through `await`, appends synthetic CallSite data for deno_core's private symbol, and adds await keyword source locations. | Not upstream; `js_async_function_resolve_call`/parser have no async-frame stitching or await source-loc capture. | **(c)** No public 0.18 API exposes suspended async frames or opcode source locations; reconstructing V8 async stacks would require engine instrumentation (or source rewriting of async functions). Accept/document the absence of V8 async stack frames. Synchronous stacks and loader/link error stacks are handled by the facade. No current Thinpack test asserts `at async` frames; `test-util-callbackify` is already ignored for child stack-format differences. | P2 (accept/document) |
| `quickjs-19-v8-property-errors.patch` | Changes null/undefined property read/write TypeError messages to V8's `"Cannot read properties of ..."` wording. | Not upstream; 0.18 still uses `"cannot read property ... of null"` / `"cannot set property ..."`. | **(c)** Engine-thrown errors caught by arbitrary user JS cannot be globally retranslated without a source transform or engine change. Translate only at host/loader/op boundaries where Thinpack owns the error object if a test requires it; otherwise document the wording gap. No current manifest entry asserts these exact messages. | P2 (accept/document) |
| `quickjs-20-callsite-constructor.patch` | Returns `null` from CallSite `getLineNumber`/`getColumnNumber` when the frame has no source position. | **U:** 0.18's `js_callsite_getnumber` already returns `JS_NULL` when `*field < 0`. | Drop. | Drop |
| `quickjs-25-async-await-column.patch` | Corrects 1-based await column tracking for async stack frames. | Not upstream; 0.18 has no await source-location capture for async stacks. | **(c)** Part of the async-stack gap; accept/document. VM line/column offsets are handled separately in `node:vm` adapter. | P2 |
| `quickjs-26-eval-origin-filename.patch` | Makes JS `eval` inherit the calling frame's filename instead of `"<input>"`. | Not upstream (`JS_EvalObject` still passes `"<input>"`). | **(a)/(c)** Host-evaluated scripts via rquickjs `Ctx::eval_with_options` / `JS_Eval` already take a filename; Thinpack can pass the real filename from `core.evalContext`/`node:vm`. Direct JS `eval` calls inside functions will still show `<input>` unless we wrap `eval` (direct eval semantics make a global JS wrapper unsafe); accept/document that edge. | P2 |
| `quickjs-30-error-stack-values.patch` | Lets `Error.prototype.stack` setter accept arbitrary values and sets an own property on the home `Error.prototype` object. | Not upstream; 0.18's setter rejects non-strings and setting the home object. | **(a)** Replacing the stack accessor in the JS bootstrap can accept arbitrary values (define/update own property where possible) for user code; home-object edge case can be documented. Existing `test-util-inspect.js` exercises `err.stack = value` and is currently ignored anyway. | P2 |
| `quickjs-36-preserve-error-stack.patch` | Avoids rebuilding/overwriting an Error that already has a stack when thrown; adds `v82jsc_clear_error_backtrace`. | No explicit guard upstream, but 0.18's `can_store_error_stack` refuses to overwrite an Error with non-undefined `u.object_data`, so the main "don't clobber existing stack" outcome is mostly native behavior. The V8 clear helper is V8-glue specific. | **(a)** Verify with JS-bootstrap stack wrapper tests that rethrowing/catching an existing Error preserves its stack and custom stacks; avoid introducing a JS wrapper that overwrites own `stack` properties. Test `test-events-uncaught-exception-stack.js` and loader error stack propagation. | P1 |
| `quickjs-37-embedder-prepare-stack.patch` | Adds a separate embedder `prepareStackTrace` callback and defers user prepare callback lazily until `.stack` is read; adds get/set callback APIs. | Not upstream as an embedder hook. 0.18 does expose the native JS `Error.prepareStackTrace` property and calls it eagerly during `build_backtrace`; it has no separate C callback. | **(a)/(c)** Use the native JS `Error.prepareStackTrace` behavior, wrapping it in the bootstrap as needed to format V8-style CallSites and to keep `getCallSites` from invoking unrelated user callbacks by temporarily swapping/restoring the property as `binding_util.js` already does. Exact V8 lazy-on-first-read timing and a native source-map-aware C callback are not available; implement Rust-side source-map/stack normalization in the `ExceptionInfo` path and document lazy timing differences. | P1 |
| `quickjs-38-preserve-custom-async-stack.patch` | Preserves prototype stack accessor/custom stack when appending async frames. | Not upstream (no async frame appending). | **(c)** Async stack gap; accept/document. JS bootstrap stack wrappers must not overwrite custom own stack properties. | P2 |
| `quickjs-41-call-expression-typeerror.patch` | Calls a Rust V8-error helper with the call expression source location to format/locate `"not a function"` TypeErrors. | Not upstream; 0.18 raises generic `TypeError: not a function`. | **(c)** Exact call-expression error location/wording for user-caught engine TypeErrors is engine-specific; Rust can normalize host-op errors, and loader/vm boundaries can wrap compile/eval errors, but arbitrary JS `x()` remains QuickJS wording. Accept/document. | P2 |
| `quickjs-44-dynamic-import-location.patch` | Adds async-frame skip markers and object-literal source locations for dynamic import rejection stacks; adds `v82jsc_ensure_error_backtrace`. | Not upstream. | **(c)** Dynamic import errors surfaced by Thinpack's loader should carry Node-shaped messages/stacks via the Rust loader wrapper (P0 action for patch 34). Async importer stitching and object-literal locations remain V8-only gaps; accept/document. | P2 |
| `quickjs-45-constructor-source-location.patch` | Emits `new` keyword line/column for constructor call stack frames. | Not upstream. | **(c)** Column differences in V8 `new X()` stack frames are not reproducible without engine instrumentation; the JS/Rust stack facade can use source lines for basic formatting/correction where available, otherwise accept/document. No current test asserts this exact column. | P2 |
| `quickjs-46-compile-function-line-offset.patch` | Adjusts compiled function bytecode line numbers after compile for `ScriptOrigin` line offsets. | Not upstream; QuickJS `COMPILE_ONLY` does not apply V8 script-origin offsets. | **(a)** Implement `node:vm` compile options in Thinpack's `crates/node/vm` rquickjs adapter/JS layer: construct the compiled function in the selected context with a wrapper/source that accounts for `lineOffset`/`columnOffset` (prepend newlines/spaces before the body or maintain a source-offset map), and ensure thrown errors get the expected filename/line. `packed::vm-compile-function-options` explicitly asserts `/app/example.test.js:11` from a `lineOffset: 10` compiled function; `vm.compileFunction` options are documented as currently JSC-gated but QuickJS-supported in `docs/gaps.md`. Do not implement via a QuickJS C patch. | P0 (packed vm test) |
| `quickjs-51-v8-await-parse-error.patch` | Formats dynamic-module await parse error as V8's folded `"Unexpected reserved word at file:line:col"` message. | Not upstream; 0.18 uses `"unexpected 'await' keyword"`. | **(a)/(c)** If the parse error is surfaced through Thinpack's loader/module compilation boundary, catch and rewrite the SyntaxError message/location in Rust/JS; direct user `eval` parse errors remain engine wording. No current test requires it. | P2 |
| `quickjs-52-promise-all-async-frame.patch` | Appends `at async Promise.all (index N)` frames and structured CallSites on `Promise.all` rejections. | Not upstream. | **(c)** Async stack stitching gap; accept/document. `Promise.any` AggregateError message can be shimmed in JS if needed (see patch 12). | P2 |
| `quickjs-53-async-return-frame.patch` | Appends async function return sites on promise rejections from async functions. | Not upstream. | **(c)** Async stack gap; accept/document. | P2 |
| `quickjs-57-nested-call-location.patch` | Emits property/member call source locations for nested calls (and changes property-name line scan). | Not upstream. | **(c)** CallSite/stack column differences; accept/document, optionally approximate formatting in Rust from source text. | P2 |
| `quickjs-58-error-own-stack.patch` | Gives Error instances an own native stack accessor and makes captureStackTrace/set-stack preserve it, matching V8's lazy own-property behavior. | Not upstream; 0.18 uses prototype `Error.prototype.stack` accessor backed by internal `u.object_data`, and `can_store_error_stack` rejects existing own stack properties. | **(a)/(c)** JS bootstrap can install/emulate own stack properties on user-constructed Errors via wrapping Error constructors/accessor; exact lazy own-accessor behavior for engine-thrown errors and descriptors is a gap. Ensure `Error.captureStackTrace` wrapper updates/defines stack correctly for Node assert/util and the loader's hook bridge. `test-util-inspect.js` has many stack assignment/delete checks but is currently ignored for an unrelated binding dependency. | P1 |
| `quickjs-59-module-evaluation-async-stack.patch` | Suppresses async importer frames when module evaluation rejects and appends newline cleanly. | Not upstream. | **(c)** Async stack gap; loader link/evaluation errors should be constructed with Node-shaped stacks in the Rust loader wrapper (see patch 34), and importer stitching is accepted as unavailable. | P2 |
| `quickjs-64-deduplicate-async-site.patch` | Deduplicates repeated async stack sites (including text-stack fallback). | Not upstream (no async frame appending). | **(c)** Part of async stack gap; accept/document. | P2 |
| `quickjs-65-lazy-async-callsite.patch` | Stores structured pending async CallSites while prepare-stack is deferred. | Not upstream (no async frames/prepare hook). | **(c)** Async stack gap; accept/document. | P2 |
| `quickjs-77-preserve-stackless-async-errors.patch` | Avoids adding async frames to errors whose stack is explicitly null/empty and avoids synthesizing a header for stackless AggregateErrors. | Not upstream (no async frame appending); JS bootstrap header wrapper must respect explicit empty/null stack values after translation. | **(a)** Implement this guard in the JS stack wrapper/facade: if the underlying stack is null or explicitly empty, do not prepend a header or fabricate frames. This avoids breaking deliberate stackless errors in Node code. | P2 |
| `quickjs-99-lazy-error-stack-recapture.patch` | Makes `Error.captureStackTrace` replace an existing Error's internal stack while preserving lazy native accessor semantics. | Not upstream; 0.18's `js_error_capture_stack_trace` defines an own stack data property through `build_backtrace` behavior. | **(a)** Wrap `Error.captureStackTrace` in the JS bootstrap to call the native implementation and then normalize/replace `stack` on user-visible errors as needed (preserving header and filter behavior). V8's exact lazy recapture/accessor semantics remain a `(c)` edge gap. Needed by Node assert/console/loader utilities which call `Error.captureStackTrace`. | P1 |

## 4. Promises, async context, and job hooks

| Patch | What it changes | Unmodified 0.18 | No-patch disposition / Thinpack evidence | Priority |
| --- | --- | --- | --- | --- |
| `quickjs-23-job-context-hooks.patch` | Adds runtime capture/set hooks for embedder context retained across queued jobs and promise reactions (`JS_SetJobContextHooks`). | Not upstream. 0.18 has `JS_GetPendingJobContext(rt)` (returns the machine `JSContext*`, not embedder data) but no per-job capture/set callbacks. | **(c)** This is the engine mechanism behind V8 continuation-preserved embedder data used by Thinpack's async context. Without patching QuickJS, `core.getAsyncContext`/`setAsyncContext` cannot automatically follow every internal promise reaction/`await` continuation. Design around in the Thinpack layer: keep explicit scope propagation for timers/immediates/ops (`crates/node/builtins/src/stream/async_context_frame.js`, `crates/node/builtins/src/timers/timers.js`, `async_hooks.js`), and accept/document the remaining engine-continuation gap if the local async-local tests cannot pass. Existing at-risk tests: `tests/node/compat/test/parallel/test-thinpack-async-local-storage.js`, `test-thinpack-async-resource.js`, `test-timers-clearImmediate-als.js` (ignored for another reason), and the Node suite's async context expectations. JSC already skips async-local propagation; do not add a QuickJS patch. | P1 (high-risk Node gap; accept/document or design at JS layer) |
| `quickjs-71-intrinsic-promise-then.patch` | Exposes `JS_PromiseThen`, creating an intrinsic promise result without consulting `Promise.prototype.then`/species. | **U:** `JS_PromiseThen` exists in 0.18's `quickjs.h`/`quickjs.c` and in the x86_64 binding. | Drop. Use public API/raw `qjs` if the rquickjs facade needs intrinsic then; no v8x extra symbol. | Drop |
| `quickjs-72-promise-hook-continuations.patch` | Fires promise hooks for async/await continuation plans, marks rejected promises resolved, uses a separate `hook_promise` for before/after, and emits resolve on rejection. | Not upstream. 0.18's `JS_SetPromiseHook` only fires `INIT` on promise creation, `RESOLVE` for fulfilled promises, and `BEFORE`/`AFTER` around thenable `.then` job calls; `promise_reaction_job` and `perform_promise_then` have no before/after hooks. rquickjs exposes `Runtime::set_promise_hook` publicly, so the hook API is reachable, but the 0.18 event coverage is incomplete. | **(b)/(c)** Use rquickjs's public `set_promise_hook` wiring for available events (init/resolve) in the rquickjs backend/async_hooks bridge; do not expect full per-reaction before/after semantics from unmodified 0.18. Implement Node promise hook JS-side behavior as far as available events permit, and document/accept the continuation gap unless an upstream rquickjs/QuickJS-NG public feature is added. This is coupled to patch 23 and affects `async_hooks.js` (`op_set_promise_hooks`) and the local async-local tests. | P1 (same at-risk tests as patch 23) |

## 5. Builtins, GC, TypedArray limits, Intl/Date, and startup behavior

| Patch | What it changes | Unmodified 0.18 | No-patch disposition / Thinpack evidence | Priority |
| --- | --- | --- | --- | --- |
| `quickjs-12-console-preview.patch` | Adds `v82jsc_iterator_preview` (non-consuming Map/Set/WeakMap/WeakSet iterator preview), `v82jsc_function_kind` helper, and `Promise.any` AggregateError message. | Preview and function-kind helpers are absent. 0.18 still constructs AggregateError for `Promise.any` without a default message. | **(a)/(c)** `Promise.any` message can be fixed by a small JS bootstrap wrapper around `Promise.any`/AggregateError (set `"All promises were rejected"` on the rejection when appropriate; `promise.any` JS code in `quickjs.c` does not expose a hook but wrapping the built-in method in JS is simple). Function-kind inspection can use public `JS_IsAsyncFunction`/prototype checks in JS/Rust (`util.types` needs a small JS helper); non-consuming Map/Set *iterator* preview is not available through public 0.18 APIs — `binding_util.js` currently handles Map/Set containers via JS iteration and returns empty for iterator previews; accept/document cosmetic `util.inspect` differences. | P2 |
| `quickjs-13-array-fromasync-enumerable.patch` | Updates embedded `Array.fromAsync` implementation to only close the iterator on error and regenerates its bytecode header (also characterized by the patch's name). | Not upstream; 0.18's `builtin-array-fromasync.js` still uses `try/finally` around iteration. | **(a)** If Node's `Array.fromAsync` behavior is needed, override `globalThis.Array.fromAsync` in the Thinpack JS bootstrap with a spec-compliant async JS implementation (or wrapper) — no C patch. No current Thinpack test uses `Array.fromAsync`. | P2 |
| `quickjs-22-icu-locale-compare.patch` | Redirects `String.prototype.localeCompare` to a Rust `v82jsc_locale_compare_utf32` ICU4X collator symbol. | Not upstream; 0.18 performs simple codepoint comparison using NFC-normalized UTF-32 (`js_string_localeCompare` in `quickjs.c`) and has no host collation hook. | **(a)** Keep ICU4X collation in Thinpack's Rust/JS layer if `localeCompare` parity matters: either override `String.prototype.localeCompare` in the JS bootstrap via a host op/function callable through public QuickJS C APIs, or accept/document the engine collation difference. `hasIntl` is `false` in `crates/thinpack-node-internals/src/binding_config.js`; currently only incidental calls such as sort comparators in ignored `test-util-inspect.js`. Do not add a C callback. | P2 |
| `quickjs-43-weakref-kept-objects.patch` | Adds runtime `kept_objects` and `JS_ClearKeptObjects` so `WeakRef` constructor/deref targets survive until kept objects are cleared. | Not upstream (`JS_ClearKeptObjects`/kept-object list absent). | **(c)/(a)** GC timing/spec nuance. Could be approximated by a JS bootstrap `WeakRef` wrapper keeping strong refs until a host turn/job boundary clears them, but wrapping native WeakRef risks identity/performance issues; no active non-ignored Thinpack test depends on it (`test-timers-async-store-leak.js` using `WeakRef` is ignored). Prefer accept/document unless a dedicated Node test requires it. | P2 |
| `quickjs-48-array-hole-memory.patch` | Counts logical array holes in `JS_ComputeMemoryUsage` like V8. | Not upstream. | **(d)** Memory statistics only; Thinpack's `process.memoryUsage`/`memoryUsage` facade should report real public `Runtime::memory_usage` totals. Drop. | Drop |
| `quickjs-54-global-prototype-tostring-tag.patch` | Removes the global object's own `[Symbol.toStringTag] = "global"` property. | Not upstream; 0.18's `js_global_funcs` includes `JS_PROP_STRING_DEF("[Symbol.toStringTag]", "global", JS_PROP_CONFIGURABLE)`. | **(a)** Delete the configurable own property in the JS bootstrap if own-property parity is needed (the property is exposed by `Object.getOwnPropertySymbols(globalThis)`/inspect). This is a one-line JS bootstrap cleanup; verify no internal Node code relies on it. | P2 |
| `quickjs-56-date-timezone-name.patch` | Includes the local timezone abbreviation in `Date.prototype.toString`/`toTimeString` (`(UTC)`, etc.). | Not upstream; 0.18's `get_date_string` has `/* XXX: tack the time zone code? */` and omits the name. | **(a)** Wrap `Date.prototype.toString`/`toTimeString` in the JS bootstrap or implement in the runtime's JS compatibility layer using `Intl.DateTimeFormat`/host timezone data; preserve spec formatting and avoid breaking Date parsing tests. Node tests rarely require exact local zone names (container environments typically use UTC); implement only if a failing test demands it. | P2 |
| `quickjs-60-weak-finalization-token.patch` | Holds FinalizationRegistry unregister tokens weakly (and fixes related weak-ref record cleanup) instead of strongly marking the token. | Not upstream; 0.18 stores/marks `fre->token` strongly in `js_finrec_mark` and frees it in `js_finrec_free`. | **(c)** GC edge case; cannot make the engine treat a token as weak without patching QuickJS, and a JS wrapper around FinalizationRegistry cannot delegate GC callbacks. Accept/document; no current Node compat test relies on token collection timing. | P2 |
| `quickjs-61-memory-limit-handler.patch` | Adds a `JS_SetMemoryLimitHandler` callback invoked before malloc failures and exposes it. | Not upstream. 0.18 has public `JS_SetMemoryLimit`/`JS_SetMaxStackSize`/`JS_SetGCThreshold`; rquickjs exposes `Runtime::set_memory_limit`, `set_max_stack_size`, `memory_usage`. | **(d)** V8 near-heap-limit callback glue for `v8x/src/quickjs/isolate.rs` and `v8x/src/quickjs/misc.rs` is not part of Node's JS behavior in Thinpack. Use public rquickjs runtime limits if needed; an allocation failure surfaces as a JS exception/OOM. Drop callback patch. | Drop |
| `quickjs-66-suspended-varrefs.patch` | Keeps closures capturing suspended async/generator frames alive across GC with explicit owner links; adds coroutine var-ref GC handling. | **U:** 0.18 has the equivalent `cur_gc_obj`/`is_coro` design in `JSStackFrame`/`JSVarRef`, `free_var_ref`, `mark_children`, `get_var_ref`, `set_stack_frame_gc_owner`, and tests `tests/suspended-generator-closure-gc.js`, `tests/suspended-coroutine-closure-gc.js`, `tests/suspended-coroutine-mapped-arguments-gc.js`. | Drop. No action needed; validate with the existing rquickjs/contract async tests. | Drop |
| `quickjs-76-weak-collection-kept-objects.patch` | Adds `WeakMap`/`WeakSet` keys to the runtime kept-objects list via `js_keep_object`. | Not upstream (no kept-objects list). | **(d)** V8 GC emulation detail; standard JS WeakMap keys are not specified to be kept alive. Do not attempt to emulate with strong JS wrappers (would leak); accept/document if GC timing is observable. | Drop |
| `quickjs-79-v8-constructor-property-order.patch` | Reorders Array constructor/prototype methods and constructor `name`/`length`/`prototype` properties to V8's property order; adds Array.fromAsync ordering. | Not upstream; 0.18 still uses the older `JS_NewCConstructor` assignment order and older Array prototype method order (`js_array_funcs`/`js_array_proto_funcs`). | **(c)/(a)** Property enumeration order is observable through `Object.getOwnPropertyNames(Array)`/`Array.prototype`; reordering native built-in property tables from JS is possible only awkwardly (delete/redefine configurable properties) and can perturb optimized code. Accept/document the minor own-property order difference unless a specific test demands it; a JS bootstrap could reorder a small set of configurable properties if needed. Do not patch C. | P2 |
| `quickjs-80-v8-from-async-function-kind.patch` | Wraps the JS-evaluated `Array.fromAsync` async function in a C-function data wrapper so its native function kind/name matches V8. | Not upstream; 0.18 still evaluates `Array.fromAsync` as an async JS function. | **(a)** Override `Array.fromAsync` in Thinpack's JS bootstrap with a normal JS function (with the desired `name`/`length` and spec behavior) rather than relying on the engine's generated async function. This is the no-patch replacement; no current test uses it. | P2 |
| `quickjs-81-large-array-buffers.patch` | Widens `JSArrayBuffer` lengths/offsets to `size_t`/`int64_t` and typed-array offsets/lengths to `size_t`; adds `sab_alloc_zeroed` fast path. | Not upstream; 0.18 still stores `int byte_length`/`int max_byte_length` and `uint32_t` typed-array offsets/lengths, limiting ArrayBuffer/TypedArray to ~2 GiB; `JSSharedArrayBufferFunctions` has no `sab_alloc_zeroed` field. | **(c)** Unmodified QuickJS cannot allocate >2 GiB ArrayBuffers/TypedArrays; Thinpack already records this in `tests/node/config.toml` (`test-buffer-tostring-4gb.js` ignored: "QuickJS typed arrays cannot allocate 4 GB") and `docs/gaps.md` context. Accept/document; no JS/Rust shim can lift the engine's internal limit. The `sab_alloc_zeroed` fast path is a performance/zeroing detail, not needed for correctness (unmodified 0.18 zeroes SAB memory itself). Do not apply the ABI-changing patch. | P2 (accept/document) |
| `quickjs-83-large-typedarray-length.patch` | Returns `js_uint32` instead of `js_int32` for `TypedArray.prototype.length` so lengths above 2^31-1 stay positive. | Not upstream; 0.18's `js_typed_array_get_length` returns `js_int32(p->u.array.count)`. | **(c)** Same engine 32-bit length/2 GiB allocation limit as patch 81; no public API can lift it. Accept/document with the existing ignored 4 GB Buffer test; do not pin false expectations. | P2 (accept/document) |
| `quickjs-89-intl-collator-options.patch` | Passes the `{ numeric: true }` option from `String.prototype.localeCompare` to the Rust ICU4X comparator. | Not upstream; 0.18's `js_string_localeCompare` ignores the options argument and uses simple normalized codepoint comparison. | **(a)** If needed, implement `localeCompare` option handling in a JS bootstrap/Rust host function using ICU4X or JS collation (`Intl.Collator` isn't native in QuickJS; Thinpack has `intl_fallback.js` and `hasIntl:false`). No active Thinpack test requires numeric collation; accept/document by default. Do not patch C. | P2 |
| `quickjs-103-thinpack-startup.patch` | (1) O(1) identifier/error column tracking (upstream backport); (2) custom hash-table lookups keyed by name+scope for very large parser scopes; updates `has_with`. | **Part 1 U:** 0.18 already tracks `JSToken.line_start`/`JSParseState.line_start` and uses it in `js_parse_postfix_expr`/`js_parse_error` (visible in `quickjs.c`), so the quadratic minified-line column scan is fixed upstream. **Part 2 missing:** 0.18 has `vars_htab` for local vars but `find_var_in_child_scope`, `find_lexical_decl`, and `resolve_scope_var` still walk scope chains linearly; no `find_scoped_var_htab`/`hash_var`. | **(d)** Part 1 needs nothing; part 2 is a parser performance optimization for pathological huge single-function scopes (50,000 declarations in `large_scope_source()` in `crates/thinpack-rt/tests/packed.rs`). No-patch options: accept/document a startup regression, or relax/adjust that micro-benchmark fixture/threshold, or (if startup budget demands) add pack-time/precompiled bytecode warming so parsing happens outside executable cold start — do not add parser patches. `packed::minified-cold-startup` should benefit from upstream O(1) columns. | P2 (perf-only; see at-risk startup gate) |

## 6. Inspector, debugger, coverage, REPL, and debug-only patches

Thinpack's `node:inspector` exposes stubs (`crates/node/builtins/src/inspector/inspector.js`;
`docs/gaps.md` section "Inspector"), `process.js` reports `inspector: false`, there is
no `NODE_V8_COVERAGE` implementation, and there are no inspector/coverage tests in
`tests/node/config.toml` or `crates/thinpack-rt/tests/packed.rs`. v8x's inspector
implementation lives in `src/quickjs/inspector.rs` and is engine-facade code, not
a Node runtime requirement for this migration.

| Patch | What it changes | Unmodified 0.18 | No-patch disposition / Thinpack evidence | Priority |
| --- | --- | --- | --- | --- |
| `quickjs-03-debug-uninit.patch` | Debug-only `QJS_DBG_UNINIT` stderr traces in uninitialized-reference error paths. | Not upstream. | **(d)** Debug tracing for v8x developers; production behavior unchanged. Drop. | Drop |
| `quickjs-28-cpu-profile-stack.patch` | Adds `JS_VisitStackFrames` for the V8 CpuProfiler/inspector shim. | Not upstream. | **(d)** Inspector/profiler glue (`v8x/src/quickjs/inspector.rs`); Thinpack has no inspector protocol implementation. Drop; if profiling is added later, design a Thinpack-side JS/Rust profiler using public stack/promise APIs, not this C helper. | Drop |
| `quickjs-31-precise-coverage.patch` | Adds `OP_coverage` bytecode instrumentation and precise V8-style coverage callbacks/ranges; also incidental static-initializer/method-name parser tweaks. | Not upstream (no `OP_coverage`, no `v82jsc_coverage_*` callbacks). | **(d)** Coverage machinery is only consumed by v8x `inspector.rs`; no coverage feature/tests in Thinpack. Drop. If coverage is ever required, implement external source instrumentation or a JS/Rust coverage layer rather than patching QuickJS. | Drop |
| `quickjs-73-debugger-statement-hook.patch` | Adds `OP_debugger` opcode and `v82jsc_debugger_statement` callback. | Not upstream; `TOK_DEBUGGER` in 0.18 is still skipped at parse time. | **(d)** Debugger/inspector-only; no consumer. Drop. | Drop |
| `quickjs-74-inspector-step-hook.patch` | Adds `JS_TriggerInterrupt(ctx)` to force an inspector step interrupt. | Not upstream; 0.18 has `JS_SetInterruptHandler` and event-loop polling, and rquickjs exposes `set_interrupt_handler`. | **(d)** Inspector stepping only. Drop. (Thinpack's worker/timeout termination can use public `set_interrupt_handler` if/when implemented.) | Drop |
| `quickjs-84-throw-on-side-effect.patch` | Adds debug-evaluate "throw on side effect" mode and `v82jsc_eval_no_side_effect`. | Not upstream. | **(d)** Inspector debugger evaluation only; no consumer. Drop. | Drop |
| `quickjs-85-module-live-edit.patch` | Live-edits module closures by replacing bytecode (`v82jsc_live_edit_module`). | Not upstream. | **(d)** Inspector only; `node:inspector` connect/post are stubs. Drop. | Drop |
| `quickjs-86-repl-mode.patch` | Adds REPL-mode top-level `let` redeclaration behavior (`v82jsc_eval_repl`). | Not upstream. | **(d)** Inspector REPL only; no consumer. Drop. | Drop |
| `quickjs-90-coverage-register-nested.patch` | Recursively registers nested bytecode functions for precise coverage. | Not upstream (no coverage machinery). | **(d)** Coverage-only. Drop. | Drop |
| `quickjs-91-coverage-return-finally.patch` | Adds coverage ranges around `return` and `finally` statements. | Not upstream (no coverage machinery). | **(d)** Coverage-only. Drop. | Drop |
| `quickjs-92-coverage-return-boundary.patch` | Adjusts return coverage boundary position. | Not upstream (no coverage machinery). | **(d)** Coverage-only. Drop. | Drop |
| `quickjs-93-coverage-catch-range.patch` | Adds coverage ranges for catch/finally blocks. | Not upstream (no coverage machinery). | **(d)** Coverage-only. Drop. | Drop |
| `quickjs-94-coverage-if-body-boundary.patch` | Adjusts coverage range start for `if` body. | Not upstream (no coverage machinery). | **(d)** Coverage-only. Drop. | Drop |
| `quickjs-100-runtime-coverage-flag.patch` | Moves precise-coverage enable flag to per-runtime state and adds direct-dispatch coverage hooks. | Not upstream (no coverage machinery). | **(d)** Coverage-only. Drop. | Drop |
| `quickjs-102-coverage-direct-dispatch.patch` | Optimizes direct-dispatch coverage instrumentation. | Not upstream (no coverage machinery). | **(d)** Coverage-only. Drop. | Drop |

## 7. Parser, builtins, and engine-message parity

These are small compatibility/message patches. Unmodified 0.18 keeps the older
QuickJS parser wording/behavior in the places noted; without source patches,
only errors crossing a Thinpack-controlled boundary (module compile in the
loader, `node:vm` compile/run ops, host-op errors) can be cleanly rewritten to
V8 wording. Arbitrary engine-thrown JS errors caught by user code remain `(c)`
accepted wording differences unless a JS wrapper naturally owns the API.

| Patch | What it changes | Unmodified 0.18 | No-patch disposition / Thinpack evidence | Priority |
| --- | --- | --- | --- | --- |
| `quickjs-32-strict-method-names.patch` | Only rejects strict reserved words for function names in statement/var/expr functions, allowing method names that V8 accepts. | Not upstream; 0.18's `js_parse_function_check_names` still checks `js_invalid_strict_name(func_name)` without the function-type guard. | **(c)** Rare parser conformance difference for reserved-word method names in strict code. No Thinpack test exercises it; accept/document. A source preprocessor/transpiler would be disproportionate scope. | P2 |
| `quickjs-33-method-outer-binding.patch` | Fixes parser `is_expr` flag for method function definitions so method name binding/capture uses the correct outer scope. | Not upstream; 0.18's `js_parse_function_decl2` still passes `is_expr` for all non-statement/var function forms. | **(c)** Edge parser correctness case; no current test. Accept/document unless a real bundle exhibits it, then consider a narrow source transform or upstream QuickJS-NG fix request (not a local C patch). | P2 |
| `quickjs-62-v8-parser-errors.patch` | Aligns three parser messages: missing semicolon, return outside function, and missing `from` clause. | Not upstream; 0.18 still uses `"expecting ';'"`, `"return not in a function"`, and `"from clause expected"` in those paths. | **(a)/(c)** Translate compile/parse errors at the Thinpack module loader, `node:vm`, and `core.evalContext` boundaries when tests assert V8 wording; user-level `eval`/script parse errors remain engine wording. Low priority unless tests require exact text. | P2 |
| `quickjs-75-regenerate-lazy-builtins.patch` | Binary-only regeneration of `builtin-array-fromasync.h`, `builtin-iterator-zip.h`, and `builtin-iterator-zip-keyed.h`. | Not applicable upstream (0.18 ships its own generated headers and builtin JS). | **(d)** Generated-artifact/tooling patch; never apply. If a built-in JS behavior needs changing without patching QuickJS, replace the global in Thinpack's JS bootstrap (e.g., `Array.fromAsync`). | Drop |
| `quickjs-87-expression-eof-message.patch` | Reports `"Unexpected end of input"` instead of `"unexpected token in expression"` for EOF in expression position. | Not upstream; 0.18's `js_parse_postfix_expr` default still formats `"unexpected token in expression: ..."`. | **(a)/(c)** Translate parse errors at loader/vm boundaries; otherwise accept/document wording difference. No current test asserts it. | P2 |
| `quickjs-88-nonextensible-assignment-message.patch` | Reports V8-style `"Cannot add property X, object is not extensible"` when assigning to a non-extensible object. | Not upstream; 0.18 uses `JS_ThrowTypeErrorOrFalse(..., "object is not extensible")`. | **(c)** Engine-thrown property error wording; accept/document or translate only at owned API boundaries. | P2 |
| `quickjs-97-readonly-object-assignment-message.patch` | Reports V8-style `"Cannot assign to read only property 'x' of object '#<Object>'"` for plain-object readonly properties. | Not upstream; 0.18 uses `JS_ThrowTypeErrorReadOnly`/`"Cannot assign to read only property"`. | **(c)** Engine-thrown property error wording; accept/document or translate at owned API boundaries. | P2 |

## 8. v8x `src/quickjs/**` Rust glue classification

These files are engine-support/Rust glue, not QuickJS C patches. They are
replaced or superseded by Thinpack's rquickjs backend and capability crates;
none should be copied into QuickJS-NG or used as a reason to patch QuickJS.

- **V8 C-API / deno_core facade (replace or retire):**
  - `src/quickjs/core.rs` — isolate/context lifecycle, V8 handle/context
    bootstrap, script/module callbacks, op/job integration, and hooks to C
    patches (dynamic import hook, promise hook, memory limit callback, etc.).
  - `src/quickjs/isolate.rs` — V8 isolate state, terminate/interrupt/stack
    limits, promise hooks, continuation context, SAB allocator, external
    references. Much of this becomes Thinpack rquickjs `Runtime`/`Context` state
    and public rquickjs APIs.
  - `src/quickjs/module.rs` — 6,200-line V8 Module/Script/Compiler facade over
    QuickJS module defs, synthetic namespaces, loader hooks, import.meta,
    bytecode cache, live-edit/repl hooks. Replace with `rquickjs` module loader
    + Thinpack's ESM/CJS loader; do not port its C helpers.
  - `src/quickjs/exception.rs` — V8 Error/Message/StackTrace/TryCatch/Promise
    C-ABI shims plus V8 stack formatting/call-site normalization. The V8 C ABI
    is retired, but its useful V8 stack-formatting concepts should inform
    Thinpack's JS/Rust exception facade (header, CallSite methods, stack
    preservation).
  - `src/quickjs/function.rs`, `object.rs`, `value.rs`, `primitive.rs`,
    `property.rs`, `string.rs`, `arraybuffer.rs` — V8 type/C-API shims over
    QuickJS. `string.rs` also holds ICU4X collation (`locale_compare`) and
    UTF-16 conversion; keep any needed locale/string behavior in
    Thinpack/Rust, not as a QuickJS callback patch. `arraybuffer.rs` shows the
    old SAB allocator glue (patch 81's `sab_alloc_zeroed` is v8x-specific).
  - `src/quickjs/init.rs`, `runtime.rs`, `shims.rs`, `cli_extra.rs` — inert V8
    platform/init, locale environment glue, and unavoidable `unimplemented!`
    V8 symbols. No QuickJS C patch.
  - `src/quickjs/mod.rs` and `quickjs_sys.rs` — V8 C-ABI entry points and
    hand-maintained FFI declarations for v8x's `v82jsc_*` additions; both are
    v8x-only and disappear with the v8x dependency.
- **Thinpack-specific engine features with separate owners:**
  - `src/quickjs/serializer.rs` — V8 `ValueSerializer`/`ValueDeserializer`
    implemented over `JS_WriteObject`/`JS_ReadObject` plus a custom graph/transfer
    format. Thinpack's rquickjs backend needs its own serializer (currently
    explicit throwing stubs in `crates/thinpack-engine-rquickjs/src/core.rs`);
    this is a Rust/JS implementation task, not a QuickJS patch.
  - `src/quickjs/snapshot.rs` — v8x V8 snapshot tape over the V8 C ABI and
    `JS_WriteObject`/`JS_ReadObject`. Thinpack's native rquickjs runtime does
    not use V8 SnapshotCreator; drop this glue (and its C-patch dependencies).
  - `src/quickjs/wasm.rs` — WAMR wasm-c-api integration and V8 WebAssembly
    facade (`v82jsc_wasm_*` symbols are Rust-side exports/callbacks, while WAMR
    has separate `patches/wamr-*.patch` files outside this QuickJS audit).
    `docs/native-engine-migration.md` plans a future Thinpack-owned `thinpack-wasm`
    crate with unmodified WAMR interpreter-only; no QuickJS C patch is needed for wasm
    and the wrapper/source-acquisition lands in a separate PR.
  - `src/quickjs/temporal.rs` — Rust `temporal_rs` + bundled zoneinfo polyfill
    host function and bytecode cache, not a QuickJS patch. Keep Temporal
    behavior in Thinpack JS/Rust if required by workload; no QuickJS patch.
  - `src/quickjs/simdutf.rs` — pure-Rust `simdutf__*` V8 FFI helpers; no
    QuickJS patch.
  - `src/quickjs/allocator.rs` — V8 ArrayBuffer allocator shim; no QuickJS C
    patch.
  - `src/quickjs/inspector.rs` — V8 inspector/debugger/profiler/coverage shim
    driving the coverage/debugger/live-edit C patches; Thinpack's inspector
    protocol is unimplemented and these patches are dropped.
- **Other non-QuickJS engine glue:** v8x's `src/jsc/**`, `src/quickjs/snapshot.rs`,
  `src/quickjs/wasm.rs`, `src/quickjs/serializer.rs`, and unrelated
  `patches/rusty_v8-*`, `patches/wamr-*`, and `patches/webkit-*` are outside this
  audit's patch list; WAMR/RustyV8/WebKit patches only matter if their
  respective components are kept (WAMR is separately planned for optional
  wasm, RustyV8/WebKit leave with V8/JSC).

## 9. Prioritized no-patch action plan

**Hard invariant:** vendored QuickJS at
`rquickjs-sys-0.15.0/quickjs/**` stays unmodified. Do not add patch files, a
`quickjs` fork/vendor directory, `[patch]` overrides, or C-level fallbacks. Every
action below lands in Thinpack Rust/JS crates or uses public upstream
rquickjs/QuickJS-NG APIs already in the vendored header/bindings.

### P0 — implement in Thinpack layers first

1. **Error/stack compatibility facade in JS bootstrap + Rust exception
   conversion.**
   - Location: rquickjs bootstrap (extend `crates/thinpack-engine-rquickjs/src/core.rs`'s
     injected scripts or share a production bootstrap in `crates/thinpack-core`/
     `thinpack-rt` so all contexts/realm contexts get it); host conversion in
     `crates/thinpack-engine-rquickjs/src/lib.rs` and `ExceptionInfo` consumers.
   - Actions: wrap the native `Error.prototype.stack` getter to prepend
     `<name>: <message>` lazily and preserve existing/custom/null stacks; extend
     the native CallSite prototype (obtained via a temporary
     `Error.prepareStackTrace` capture) with the missing base/derivable V8
     methods; wrap `Error.captureStackTrace` and `Error.prepareStackTrace` for
     Node/assert/loader behavior without clobbering user values; normalize
     stacks at the host boundary.
   - Why P0: `test-events-uncaught-exception-stack.js` asserts the header/frame
     format; console/assert/util inspect and loader errors surface stacks;
     `test-util-getcallsites.js` currently passes through
     `crates/thinpack-node-internals/src/binding_util.js` and must continue to.
   - At-risk/accept `(c)`: exact lazy prepareStackTrace timing, full `getThis`/
     `getMethodName`/`getTypeName` CallSite fields, derived-constructor frame
     filtering, V8 async stack frames. Document these in `docs/gaps.md` rather
     than patching.

2. **Node-style ESM graph validation and link errors in the Thinpack loader.**
   - Location: `crates/thinpack-loader` ESM resolver/loader + rquickjs backend
     module integration (`crates/thinpack-engine-rquickjs/src/lib.rs`); reuse
     workspace parser infrastructure (`oxc_parser` already in
     `crates/thinpack-analyze`, or a small source-offset scanner) to record
     import/export names, original specifiers, reexports, and line/column
     offsets.
   - Actions: validate missing exports (direct and re-export) before/alongside
     QuickJS link, construct Node-shaped `SyntaxError` messages
     (`The requested module '…' does not provide an export named '…'`) with
     importer `fileName` and stack location; translate QuickJS's native
     `Could not find export…`/`exported variable…` errors at the loader
     boundary.
   - Why P0: `packed::esm-link-error`, `packed::esm-large-link-error`,
     `packed::esm-dynamic-link-error`, and `packed::fs-named-exports-missing`
     assert exact messages and frames (`crates/thinpack-rt/tests/packed.rs`).

3. **Populate `import.meta` through public rquickjs Module API.**
   - Location: rquickjs loader integration in `crates/thinpack-engine-rquickjs`
     / production `thinpack-loader`.
   - Actions: call `Module::meta()` on declared/loaded modules and set `url`,
     `filename`, `dirname`, `main`, and supported `resolve` fields before
     evaluation; keep behavior identical for root, static, and dynamic imports.
   - Why P0: `packed::worker-url`, `packed::worker-relative-url`,
     `packed::module-paths`, `packed::esm-*`, and `import.meta.main` in
     `crates/thinpack-core/src/runtime.rs` depend on it. Do not add
     `JS_SetImportMetaHook`.

4. **Wire async dynamic import + async loader hooks through public
   `JS_SetDynamicImportFunc`/`JS_FinishDynamicImport`.**
   - Location: `crates/thinpack-engine-rquickjs` rquickjs loader/raw `qjs`
     boundary; if high-level rquickjs lacks the hook, call the already-bound
     public symbols or contribute a generic rquickjs loader extension (not a
     QuickJS patch).
   - Actions: route `import()`/dynamic link jobs to Thinpack's async hook host
     and resolve/reject the returned promise, preserving import attributes and
     error stacks. Ensure `require(esm)` stays synchronous and bypasses async
     hooks as today.
   - Why P0: `packed::esm-hook-awaits-io`,
     `packed::esm-register-require-stays-sync`, `packed::esm-hook-error`,
     loader hook tests, and `node:module` `register`/`registerHooks`.

5. **Implement `node:vm` compile options and context behavior in the rquickjs
   adapter.**
   - Location: `crates/node/vm/src/ops.rs` and `crates/node/vm/src/vm.js`
     rquickjs path.
   - Actions: support `lineOffset`/`columnOffset` (and `contextExtensions`) by
     constructing source/wrapper offsets and preserving parsing-context
     SyntaxError identity; verify thrown stack filename/line. `cachedData`/
     `produceCachedData` remain explicit stub behavior until a public bytecode
     design is added.
   - Why P0: `packed::vm-compile-function-options` asserts
     `/app/example.test.js:11`; `packed::vm-context`, `vm-compile-function`,
     and `vm-cached-data-short-contexts` are packed gates. Do not add
     `v82jsc_adjust_function_line_number`.

6. **Deliver the Thinpack rquickjs structured-clone/transfer serializer.**
   - Location: `crates/thinpack-engine-rquickjs/src/core.rs` (`serialize`/
     `deserialize` currently throw), `crates/node/worker-threads`,
     `crates/thinpack-loader/src/module-hooks.js`/`hooks.js`, and
     `crates/thinpack-core/src/worker.rs`/SAB store integration.
   - Actions: serialize/deserialize ordinary values, cycles, ArrayBuffers/
     transfer lists, SharedArrayBuffers, MessagePorts, host objects, and loader
     hook data over public JS/QuickJS APIs or a Rust graph format; avoid relying
     on QuickJS reference-mode `JS_ReadObject` for arbitrary graph semantics.
   - Why P0: packed worker tests (`worker-vfs`, `worker-url`,
     `worker-message-terminate-lifecycle`, `worker-error-*`), loader hook
     registration (`module.register` uses `core.serialize`), and `sab_store`
     tests need this once production runtime/loader moves off deno_core's V8
     serializer. The patch-29 audit confirms no C patch is needed.

### P1 — broad Node compatibility and capability migration

7. **Module facade migration without synthetic namespace C APIs.**
   - Use JS facade modules (existing `module_from_format` pattern) or public
     rquickjs C-module APIs for CommonJS/builtin/JSON modules; route module
     evaluation/rejection/status through `Module::eval()` promises and
     `ModuleStore`; support import attributes via rquickjs `ImportAttributes`
     and skip/invalidate module bytecode caches for attributed imports.
   - Covers patches 01/24/39/40/42/49 and reinforces 34/63. Check
     `packed::builtin-named-exports`, `fs-named-exports`, `cjs-named-exports`,
     `module-paths`, `esm-js-in-module-package`, and module rejection contract
     cases (`crates/thinpack-engine-contract/src/cases/modules.rs`).

8. **Promise hooks / async context best-effort.**
   - Wire `Runtime::set_promise_hook` through the rquickjs backend where
     Thinpack's `async_hooks.js` currently calls `op_set_promise_hooks`, and
     keep explicit async-context propagation in timers/immediates/op dispatch
     (`async_context_frame.js`, `timers.js`, `crates/thinpack-engine-rquickjs`
     timer/op paths). Use the available `INIT`/`RESOLVE` and thenable hooks;
     document that unmodified 0.18 lacks per-reaction before/after and
     job-context hooks, so async-local propagation across native promise/`await`
     continuations may remain partial. Treat `test-thinpack-async-local-storage.js`
     and `test-thinpack-async-resource.js` as explicit verification targets and
     record any accepted skips in `docs/gaps.md`/manifest with concrete reasons
     (JSC already has an analogous skip).
   - Covers patches 23/72 and the promise-hook parts of `async_hooks.js`.

9. **JS bootstrap compatibility shims (single shared script).**
   - Add a versioned, non-enumerable bootstrap to all Thinpack contexts that:
     removes the global `Symbol.toStringTag` if desired; wraps
     `Promise.any`/AggregateError message; optionally replaces `Array.fromAsync`
     with a normal spec-compliant JS function; provides `Date.prototype.toString`/
     `toTimeString` timezone abbreviation if tests need it; and optionally hosts
     a JS `localeCompare`/`Intl` fallback or WeakRef kept-object turn-boundary
     shim if required. Keep these shims small and reviewable, and install them
     in vm contexts as well.
   - Covers patches 12/13/54/56/79/80/89/43 (only where tests justify).

10. **Preserve stack/own-property semantics and utility call-site behavior.**
    - Add JS bootstrap wrappers for `Error.captureStackTrace`/`Error.prototype.stack`
      setter and CallSite prototype; validate `test-util-getcallsites.js` and
      the currently ignored `test-util-getcallsites-preparestacktrace.js` (which
      should be reconsidered if the bootstrap makes it pass), Node assert/console
      stack output, and loader hook error reconstruction
      (`crates/thinpack-loader/src/hooks.js`, `module-hooks.js`). No C patch.

### P2 — accept/document or optional JS shims

- Accept/document engine wording differences for arbitrary user-caught errors
  (patches 19/41/50/62/87/88/97): QuickJS messages cannot be globally rewritten
  without an engine/source rewrite. Rewrite only at Thinpack-owned boundaries
  (module loader, `node:vm`, host ops, loader hook bridge) if a named test
  requires exact text.
- Accept/document V8 async stack stitching and precise async/await columns
  (patches 16/25/44/45/52/53/57/59/64/65/77/38/36 edge semantics); synchronous
  stack formatting and loader/dynamic-import error stacks are handled in the
  facade.
- Accept/document QuickJS's ~2 GiB ArrayBuffer/TypedArray ceiling and typed-array
  length signedness (patches 81/83); existing ignored tests already document
  4 GB limits. Do not import the ABI-changing `sab_alloc_zeroed` or large-buffer
  patches.
- Accept/document GC/WeakRef/FinalizationRegistry timing edge cases (patches
  43/60/76) unless a dedicated Node test forces a JS-level approximation.
- Accept/document parser/property-order/Intl/Date/memory-stat differences
  (patches 22/32/33/48/54/56/60/61-memory/78/79/89/98); use JS bootstrap
  shims only for low-risk observable cases.
- Drop all snapshot/V8-tape/serializer C helpers (17/18-*/21/27/29/47/61-native/
  67/68/78/98/100-snapshot/101), regenerated builtin header patch (75), and all
  inspector/coverage/debugger/REPL patches (03/28/31/73/74/84/85/86/90-94/
  100-runtime-coverage/102) with their v8x `src/quickjs` glue.
- **Startup perf-only risk:** `quickjs-103` part 1 (O(1) token columns) is
  already upstream 0.18, but its custom large-scope hash tables are not.
  `packed::large-lexical-scope-startup` (50,000 `const` declarations in one
  function generated by `large_scope_source()` in
  `crates/thinpack-rt/tests/packed.rs`) may exceed its 1 s startup limit on
  unmodified 0.18. No-patch options are to document/re-baseline that
  pathological fixture/threshold or add pack-time/precompiled bytecode warming;
  do not patch the parser. Verify `packed::minified-cold-startup` separately
  since it should benefit from upstream O(1) columns.

## 10. Verification gates after each no-patch batch

Run gates from `repo_root` with the default QuickJS feature set (and keep the
existing JSC gates if that backend is still built):

1. **Lint/commit gate:** `cargo xtask lint` (rustfmt + workspace
   `clippy --workspace --all-targets` over QuickJS; macOS also checks JSC).
2. **Workspace/unit/contract suites:** `cargo test --workspace -- --test-threads 8`
   (the CI job; includes `thinpack-engine`, `thinpack-engine-rquickjs`'s shared
   contract suite, ops tests, packed/node suites, and capability tests). Narrow
   iteration: `cargo test -p thinpack-engine -p thinpack-engine-rquickjs`,
   `cargo test -p thinpack-ops -p thinpack-ops-macros`.
3. **Node compatibility suite:** `cargo test -p thinpack-rt --test node`
   (`crates/thinpack-rt/tests/node.rs` + `tests/node/config.toml`). Useful
   focused filters:
   - `-- events` (includes `test-events-uncaught-exception-stack.js`)
   - `-- util` (`test-util-getcallsites.js`, `getcallsites-preparestacktrace`,
     inspect/format/exception tests; use `--list` to see ignore reasons)
   - `-- async_hooks` (`test-thinpack-async-local-storage.js`,
     `test-thinpack-async-resource.js` and upstream async-hooks tests if added)
   - `-- module` / `-- worker_threads` / `-- buffer` / `-- timers` / `-- cluster`
   - `-- --exact module::test-thinpack-cjs-reexport-alias-cycle.mjs` etc.
   Use `-- --ignored` to audit known ignored tests; do not silently add ignores
   without recording a concrete reason in `docs/gaps.md`/manifest.
4. **Packed/runtime tests:** `cargo test -p thinpack-rt --test node -- packed`
   (or individual filters such as `packed::esm-`, `packed::vm-`,
   `packed::worker-`, `packed::module-`, `packed::bytecode-cache-env`,
   `packed::large-lexical-scope-startup`, `packed::minified-cold-startup`).
   These are the primary gates for loader/module/import.meta/stack/vm/worker
   behavior in `crates/thinpack-rt/tests/packed.rs`.
5. **SAB and core regression tests:**
   `cargo test -p thinpack-core --test sab_store --test shared_sab` (names from
   `crates/thinpack-core/tests/`), plus `cargo test -p thinpack-cli` for pack
   regressions when loader/runtime wiring changes.
6. **Release/packaging/acceptance gates after runtime cutover:**
   - `cargo xtask dist --backend quickjs` (and use
     `scripts/link-kit/dist.sh` where applicable);
   - `python3 scripts/link-kit/verify-release.py dist/*.tar.gz`;
   - `cargo xtask apps --dist <unpacked> --summary ...` (artifact baselines in
     `tests/apps/baseline.toml`);
   - `python3 tests/benchmarks/run.py --thinpack <thinpack> --output ...`
     (performance workflow);
   - `cargo xtask gen --check` to keep generated capability metadata clean.
   CI workflows `.github/workflows/ci.yml`, `size.yml`, `performance.yml`,
   `pack-action.yml`, and `native-acceptance.yml` mirror these gates; the
   Windows jobs run `cargo test --workspace --no-fail-fast` and the native
   release-kit verification is platform/target-specific.
7. **No-patch guard in review:** confirm no new `quickjs-*.patch` files, no
   QuickJS fork/vendor directory, no `[patch]` entry for QuickJS/rquickjs-sys,
   and that every workaround lives in documented Rust/JS code or public
   rquickjs/QuickJS-NG APIs. Keep `rquickjs = "=0.15.0"` pinned (existing
   `Cargo.toml`) and leave `rquickjs-sys`'s vendored `quickjs/` sources
   untouched.
