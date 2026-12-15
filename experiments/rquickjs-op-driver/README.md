# rquickjs op-driver prototype

This directory tracks the experimental rquickjs integration that reuses Deno's
`op_driver`, future arena, Tokio event loop wiring and extension/op installation pattern
without depending on `deno_core`, V8, v8x or `serde_v8` in the probe's dependency tree.
The borrowed runtime pieces come from the pinned Thinpack Deno fork
(`894c3bbc9b5a16a43f8fc3c53fbd7698fa8f2eb9`); the runtime bridge is rquickjs 0.15.0.

The experiment is a tracking branch, not a production replacement for the current
runtime. The main Thinpack crates and runtime are unchanged.

## Layout

- `probe/` — the consolidated `unified-op-probe` crate:
  - `src/op_driver/`, `src/arena/` — adapted Deno op driver and arena code.
  - `src/op_cancel.rs` — probe-level cancellable future wrapper and pending-op
    registry for the async(lazy) op path.
  - `src/main.rs`, `src/public_fs.rs`, `src/crypto.rs`, `src/os.rs`,
  `src/child*.rs`, `src/package.rs`, `src/loader.js`, `src/*_*.js` — rquickjs host
    runtime and JavaScript compatibility slices.
  - `deno_ops/` — local `op2` procedural-macro copy lowered to rquickjs callbacks.
- `support/crates/` — trimmed copies of `thinpack-core`, `thinpack-pack`,
  `thinpack-vfs`, `thinpack-resolve` and `thinpack-cjs-lexer` that provide the payload
  and VFS pieces without dragging the production engine dependency into the probe.
- `patches/` — optional `rquickjs-sys` eval-filename patch used by the full sandbox
  error-stack checks.

## What the probe covers

The probe composes the slices built during the experiment:

1. Borrowed async op driver and future arena with Tokio `LocalSet` polling.
2. `Extension`/`#[op2]` installation over `Deno.core.ops`, including async stubs,
   promise ring, task queues and rquickjs job draining.
3. Generalized `op2` lowering for sync and async(lazy) ops: bool/numeric scalars,
   `#[bigint]` `i64`/`u64`/`isize`/`usize` with exact JS type/range validation,
   `String`/`&str`/`Cow<str>` and `Option` string forms (including async
   conversion to owned values), `#[buffer]` typed arrays with non-u8 elements,
   `#[arraybuffer]` and `#[anybuffer]` byte sources including ArrayBuffer,
   TypedArray and DataView views with offsets, `Option` buffers, owned
   `Vec`/`Box<[u8]>`/`Vec<T>`/`Box<[T]>` returns, `Result` errors preserving JS
   error class/message/properties, and harmless `fast`/`nofast` flags.
4. Runtime regression tests that compile `#[op2]` declarations and exercise them
   through a real rquickjs `Runtime`/`Context`, `Extension` installation, the op
   driver and promise resolution (sync/async success and error paths, string/Cow
   and Option forms, BigInt ranges, typed arrays and ArrayBuffer/DataView/offset
   views, Option buffers, argument-copy/mutation semantics and pre-driver
   rejection).
5. Async(lazy) cancellation through `Deno.core.cancelOpPromise(promise)` and the
   `Deno.core.promiseIdSymbol` PromiseId machinery: pending fallible and
   infallible lazy futures are wrapped by a probe-level registry so cancellation
   synchronously drops the captured driver future and rejects the JS promise with
   an `AbortError` (`The operation was aborted`). Tests cover cancellation before
   and after polling, Drop sentinels, idempotency for settled/unknown/double
   cancellation, non-cancelled sibling completion, pre-submission argument errors
   and rejected result suppression.
6. Isolated worker-runtime test coverage: two separate OS threads each own an
   rquickjs `Runtime`/`Context`, `OpState`, promise-ID counter/op driver and
   current-thread Tokio runtime. One worker cancels a long-running op while the
   other completes a normal channel-gated op, verifying identical-but-independent
   promise ID sequences, independent cancellation registries, and isolated
   results/errors. This is isolated-runtime coverage, not a `node:worker_threads`
   implementation.
7. Compile-fail UI tests (`probe/compile_fail`, using `trybuild`) covering the
   custom lowering diagnostics for async without `(lazy)`, generic async ops,
   unsupported arguments, nested `Result` returns and too many visible arguments.
8. CJS/ESM module loading over Thinpack's pack, resolver, VFS and CommonJS cache.
9. Timers, immediates, `nextTick`/microtask ordering, top-level-await lifetime,
   `beforeExit`/`exit`, unref/reref and unhandled-rejection behavior.
10. Public Node-compatible slices: `node:fs` script bindings and VFS, `stat`/`lstat`,
   file writes, `crypto` hashes, `os`, child processes, `url`, Buffer helpers and
   compressed built-in sources.

The earlier standalone probes that led to this crate remain historical sandbox work;
this PR tracks the consolidated current state and its next steps.

## Verify

The isolated workspace is intentionally separate from the root Cargo workspace:

```sh
cd experiments/rquickjs-op-driver
cargo test --offline
```

The isolated workspace tests pass: 122 tests in total — 76 probe harness tests
(including 11 runtime `op2` tests), 45 tests in the trimmed support crates, and 1
compile-fail harness test in `probe/compile_fail` that builds 5 UI failure cases
(`trybuild` also runs in the isolated workspace). Node 26.13.1 acceptance comparisons for the integrated
slices were run in the original sandbox on Linux x64; their release binaries and npm fixtures are external
artifacts and are not committed here. See `probe/README.md` for the recorded scope and
known limits.

## Next work

- Extend `op2` lowering to the remaining Deno signature surface: optional `#[bigint]`
  values and async optional numeric scalars, non-u8 `ArrayBuffer`/`Any` and async
  non-u8 buffer returns, borrowed async buffers, `bytes`/`JsBuffer`/`V8Slice` and raw
  pointer buffers, `#[string(onebyte)] Cow<[u8]>`, serde/webidl/v8 types, object
  methods and async(deferred)/fake variants.
- Extend cancellation beyond the probe-level `async(lazy)` PromiseId hook (for
  example `AbortSignal` integration and cleanup on runtime teardown) and grow the
  worker prototype from isolated-runtime test coverage toward real
  `node:worker_threads` APIs/message passing.
- Separate the engine bridge into a small explicit backend seam so the borrowed op
  driver and Tokio event-loop state can host other engines without V8-shaped types.
- Decide which pieces can be admitted into production `thinpack-core` without growing
  the packed runtime.
