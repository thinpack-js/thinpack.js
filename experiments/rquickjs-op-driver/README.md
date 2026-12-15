# rquickjs op-driver prototype

This directory tracks the experimental rquickjs integration. It adapts the internal
op-driver, future arena, Tokio event-loop wiring and extension/op installation pattern
borrowed from the pinned Thinpack runtime fork
(`894c3bbc9b5a16a43f8fc3c53fbd7698fa8f2eb9`), without depending on `deno_core`, V8,
v8x or `serde_v8` in the probe's dependency tree. The runtime bridge is rquickjs
0.15.0.

Thinpack targets Node.js; the probe exposes only a hidden internal `__thinpack`
binding and does not provide a `Deno` global or Deno API compatibility layer. The
experiment is a tracking branch, not a production replacement for the current
runtime. The main Thinpack crates and runtime are unchanged.

## Layout

- `probe/` — the consolidated `unified-op-probe` crate:
  - `src/op_driver/`, `src/arena/` — adapted internal op driver and arena code.
  - `src/op_cancel.rs` — probe-level cancellable future wrapper and pending-op
    registry for pending async ops (eager, lazy and deferred scheduling).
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

1. Internal async op driver and future arena with Tokio `LocalSet` polling.
2. `Extension`/`#[op2]` installation over the probe's internal op namespace,
   including async stubs, promise ring, task queues and rquickjs job draining.
3. Generalized `op2` lowering for sync and eager/lazy/deferred async ops: bool and
   numeric scalars including `Option` forms, `#[bigint]` `i64`/`u64`/`isize`/`usize`
   with exact JS type/range validation and optional forms, `String`/`&str`/`Cow<str>`
   and `Option` string forms (including async conversion to owned values), `#[buffer]`
   typed arrays with u8 and non-u8 elements (including asynchronous returns),
   `#[arraybuffer]` and `#[anybuffer]` byte sources including ArrayBuffer, TypedArray
   and DataView views with offsets, `Option` buffers, owned
   `Vec`/`Box<[u8]>`/`Vec<T>`/`Box<[T]>` returns, copied `bytes::Bytes`/`BytesMut`
   inputs and owned returns, `Result` errors preserving JS error
   class/message/properties (including `Result<Option<T>, E>`), and harmless
   `fast`/`nofast` flags.
4. Runtime regression tests that compile `#[op2]` declarations and exercise them
   through a real rquickjs `Runtime`/`Context`, `Extension` installation, the op
   driver and promise resolution: sync/async success and error paths across eager,
   lazy and deferred scheduling (including immediate eager completion versus pending
   operations), string/Cow and Option forms, optional BigInt ranges, async optional
   numeric forms, typed arrays and ArrayBuffer/DataView/offset views, Option buffers,
   `bytes::Bytes`/`BytesMut`, non-u8 async buffer returns, argument-copy/mutation
   semantics and pre-driver rejection.
5. Pending async-op cancellation through the probe's internal
   `cancelOpPromise(promise)` hook and PromiseId machinery: pending fallible and
   infallible futures across eager, lazy and deferred scheduling are wrapped by a
   probe-level registry so cancellation synchronously drops the captured driver future
   and rejects the JS promise with an `AbortError` (`The operation was aborted`). Tests
   cover cancellation before and after polling, Drop sentinels, immediate eager
   results being non-cancellable, idempotency for settled/unknown/double cancellation,
   non-cancelled sibling completion, pre-submission argument errors and rejected result
   suppression.
6. Isolated worker-runtime test coverage: two separate OS threads each own an
   rquickjs `Runtime`/`Context`, `OpState`, promise-ID counter/op driver and
   current-thread Tokio runtime. One worker cancels a long-running op while the
   other completes a normal channel-gated op, verifying identical-but-independent
   promise ID sequences, independent cancellation registries, and isolated
   results/errors. This is isolated-runtime coverage, not a `node:worker_threads`
   implementation.
7. Compile-fail UI tests (`probe/compile_fail`, using `trybuild`) covering the
   custom lowering diagnostics for fake async, generic async ops, unsupported
   arguments, nested `Result` returns and too many visible arguments.
8. CJS/ESM module loading over Thinpack's pack, resolver, VFS and CommonJS cache,
   including in-memory pack/VFS integration tests through `PackageModules` in a real
   rquickjs `Runtime`/`Context`: ESM static imports/exports, `import.meta.url` and
   CJS facades, top-level await completion through a timer and rejection propagation,
   CommonJS `require` cache/cycles/built-ins/missing-module errors, dynamic import,
   synchronous `require(esm)` with async-module rejection, and `require.resolve`.
9. Timers, immediates, `nextTick`/microtask ordering, top-level-await lifetime,
   `beforeExit`/`exit`, unref/reref and unhandled-rejection behavior, with integration
   tests driving the existing primordials/infra/task-queue/timer/immediate/process
   bootstrap and the Tokio reactor through the probe event loop.
10. Public Node-compatible slices: `node:fs` script bindings and VFS, `stat`/`lstat`,
    file writes, `crypto` hashes, `os`, child processes, `url`, Buffer helpers and
    compressed built-in sources, with an integration test covering virtual `node:fs`
    sync/async reads, stats and read-only errors, UTF-8/hex Buffer helpers, `node:crypto`
    hashes, `node:os`, and WHATWG `node:url` over packed VFS fixtures.

The earlier standalone probes that led to this crate remain historical sandbox work;
this PR tracks the consolidated current state and its next steps.

## Verify

The isolated workspace is intentionally separate from the root Cargo workspace:

```sh
cd experiments/rquickjs-op-driver
cargo test --offline
```

The isolated workspace tests pass: 143 tests in total — 97 probe harness tests
(including 17 runtime `op2` tests and 15 integration tests: 6 module-loading, 8
timers/task-queue/lifecycle/process-event, and 1 Node-like API slice test), 45 tests in
the trimmed support crates, and 1 compile-fail harness test in `probe/compile_fail` that
builds 5 UI failure cases (`trybuild` also runs in the isolated workspace). Node 26.13.1
acceptance comparisons for the integrated slices were run in the original sandbox on
Linux x64; their release binaries and npm fixtures are external artifacts and are not
committed here.
See `probe/README.md` for the recorded scope and known limits.

## Next work

- Extend the internal `op2` lowering to the remaining signature surface: borrowed
  async buffers, non-u8 `ArrayBuffer`/`Any` elements, fake async variants,
  `JsBuffer`/`V8Slice` and raw pointer buffers, `#[string(onebyte)] Cow<[u8]>`,
  serde/webidl/v8 types and object methods.
- Extend cancellation beyond the probe-level PromiseId hook (for example
  `AbortSignal` integration and cleanup on runtime teardown) and grow the worker
  prototype from isolated-runtime test coverage toward real `node:worker_threads`
  APIs/message passing.
- Separate the engine bridge into a small explicit backend seam so the borrowed op
  driver and Tokio event-loop state can host other engines without V8-shaped types.
- Decide which pieces can be admitted into production `thinpack-core` without growing
  the packed runtime.
