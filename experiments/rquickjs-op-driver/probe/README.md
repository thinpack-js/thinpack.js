# Unified rquickjs op probe

This is the consolidated probe from the rquickjs op-driver experiment. It keeps the
adapted op driver, future arena, async stubs, Promise handling, timers, immediates,
lifecycle hooks and `op2` lowering while evaluating JavaScript with `rquickjs 0.15.0`.
It is an experiment, not a production runtime change. Thinpack targets Node.js; the
probe uses a hidden internal `__thinpack` binding rather than exposing or emulating
Deno globals/APIs.

## Scope

The probe exercises the following seams together:

- Tokio `current_thread` + `LocalSet` driving the adapted futures-unordered op driver.
- A local `deno_ops` macro crate lowered to rquickjs callbacks for synchronous and
  eager/`async(lazy)`/`async(deferred)` `#[op2]` declarations, with runtime regression
  tests in `src/op2_tests.rs` that install the ops through `Extension` and execute them
  in a real rquickjs `Runtime`/`Context`. `compile_fail/` is a small trybuild package
  that checks the custom compile-time diagnostics for rejected signatures.
- The probe's internal JS bootstrap (`00_primordials.js`, `00_infra.js`, `02_timers.js`),
  async stub, promise ring and task queue code, with rquickjs job draining and
  promise-rejection tracking. The internal `cancelOpPromise(promise)` hook uses the
  probe's `promiseIdSymbol` and a Rust-side pending-op registry to cancel pending
  eager/deferred/lazy ops.
- `Extension`/op installation over the probe's internal op namespace, including
  per-runtime state and extension composition. Pending ops submitted through the
  probe's scheduled submission path are cancellable across eager, lazy and deferred
  scheduling: cancellation drops the captured driver future synchronously (running its
  `Drop` resources) and rejects the JS promise with an `AbortError` (`The operation was
  aborted`), while immediate eager completions never enter the registry or allocate a
  promise ID.
- Isolated-runtime worker coverage: a test spawns two OS threads, each with its own
  rquickjs `Runtime`/`Context`, `OpState`, promise IDs/op driver and current-thread
  Tokio runtime, and exercises concurrent cancellation in one worker alongside
  channel-gated normal completion in the other. Promise IDs/state are independent
  and there is no cross-worker cancellation or result leakage.
- Thinpack's pack format, VFS, resolver, CommonJS/ESM loading, `node:fs` JavaScript
  bindings and built-in source compression, using trimmed support copies of the
  `thinpack-*` crates that pull in no `deno_core`, `v8`, `v8x` or `serde_v8`.
  In-repo integration tests build in-memory pack/VFS fixtures and load them through
  `PackageModules` in a real rquickjs `Runtime`/`Context`, covering ESM static
  imports/exports, `import.meta.url`, CJS facades, top-level await completion and
  rejection, CommonJS require cache/cycles/built-ins/missing-module errors, dynamic
  import, synchronous `require(esm)` and `require.resolve` (including
  `ERR_REQUIRE_ASYNC_MODULE` for still-pending top-level await). `PackageModules`
  now installs the `op_require_esm`, `op_require_resolve` and `op_module_file_url`
  hooks that `commonjs.js` already called.
- Timers, immediates, `nextTick`/microtask ordering, lifecycle and process events,
  tested against the existing primordials/infra/task-queue/timer/immediate/process
  bootstrap with the Tokio reactor and the probe event loop: `nextTick` before
  microtasks, timer args/clear/interval/ref/reref, immediate batches/clear/unref,
  `lifecycle.mjs` `beforeExit`/timer/`nextTick`/unref/`exitCode`/`exit` flows, process
  listener management, and unhandled-rejection fatal vs listener-handled paths.
  Clearing an interval from its own callback no longer reinserts the destroyed timer.
- `fs.stat`/`lstat` sync and async ops, host file writes, `crypto` hashes, `os`
  interfaces, child processes, WHATWG URL and UTF-8/hex binding helpers. A compact
  integration test exercises virtual `node:fs` sync/async reads, stats, missing and
  read-only errors, UTF-8/hex Buffer helpers, `node:crypto` sha256/sha1/md5 hashes,
  `node:os`, and `node:url` (WHATWG URL/URLSearchParams, `pathToFileURL`,
  `fileURLToPath`, `domainToASCII`).
- Node 26.13.1 acceptance checks for timers, immediates, lifecycle/top-level await,
  event ordering, rejections, stat, prettier, terser, semver and js-yaml CLI behavior.
  Those checks used release fixtures and a bwrap sandbox; they are recorded in the
  original experiment logs and are not part of this directory.

## Verification

From `experiments/rquickjs-op-driver`:

```sh
cargo test --offline
```

Expected: 143 tests pass — the probe's 97 harness tests (`arena`, `op_driver`, `os`,
`web_timeout`, `builtin_sources`, `op2_tests`, plus 15 integration tests in
`module_tests`, `timer_tests` and `node_api_tests`), the 45 support-crate tests, and the
`op2-compile-fail-tests` target (1 test building 5 UI cases).
The 17 `op2_tests` tests cover sync scalar/string/Cow/Option/`Result`/BigInt/buffer
behavior (including optional BigInt forms, `bytes::Bytes`/`BytesMut`, `ArrayBuffer`/
`DataView`/offset views, `Option` buffers and non-u8 typed arrays), eager/lazy/deferred
async scalar/string/Cow/Option/BigInt/buffer/`Result`/state/`fast` behavior through the
extension installation, driver and promise-resolution path (including immediate eager
results with no promise ID allocation, pending eager/deferred results and errors, and
async optional numeric/BigInt forms), and non-u8 async buffer returns. They exercise
JS-visible error classes, BigInt type/range checks, typed-array and ArrayBuffer return
values, argument-copy and mutation behavior, view-offset preservation and pre-driver
rejection. The 5 cancellation/worker tests cover cancellation before
polling (both fallible `submit_lazy` and infallible `submit_lazy_infallible` futures
with synchronously dropped `Drop` sentinels), cancellation after polling for
infallible and fallible ops with sibling completion, cancellation of pending eager and
deferred ops (including a deferred future whose result was already queued),
`AbortError` name/message checks, unknown/settled/double-cancel idempotency,
argument-conversion rejection behavior, `pendingOps()` draining to zero, and two
isolated runtime workers on separate OS threads cancelling and completing concurrently
with independent promise IDs/state (using a `tokio::sync::oneshot` channel-gated op and
long `tokio::time::sleep` ops). The probe's release/debug binary can be built
with the same command using `cargo build --offline`.

The sandbox verification logs also recorded Node-parity results for the integrated
features listed above. They are not checked in as test fixtures because the release
binaries and npm application fixtures are external artifacts.

## Known limits

- The prototype is Linux x64 exploratory code, not a supported cross-platform runtime.
- `op2` lowering now supports:
  - Sync and async strings: `String`, `&str`, `Cow<'_, str>` arguments and
    `String`/`Cow<'_, str>` returns; `Option<String>`, `Option<&str>` and
    `Option<Cow<'_, str>>` arguments and `Option<String>`/`Option<Cow<'_, str>>`
    returns. String returns are normalized to owned JS strings.
  - BigInt: `#[bigint]` on `i64`/`u64`/`isize`/`usize` arguments and return values
    (returns also require the function-level `#[bigint]` attribute) and optional
    `Option<i64>`/`Option<u64>`/`Option<isize>`/`Option<usize>` forms for sync and
    async arguments and returns. Validation checks the JS value is a BigInt and that
    it fits the Rust type. Wrong types throw `TypeError`; out-of-range integers throw
    `RangeError`. `null`/`undefined` map to `None` and `None` returns map to
    `undefined`. Works through `Result<T, E: JsErrorClass>` as well, including
    `Result<Option<T>, E>`.
  - Async scheduling: default eager `#[op2]`/`#[op2(async)]`, `#[op2(async(lazy))]`
    and `#[op2(async(deferred))]`, with optional harmless `fast`/`nofast` flags. Pending
    futures resolve or reject through the promise ring. Eager futures that complete on
    their first poll return a settled Promise directly (including `undefined` results)
    and do not allocate a promise ID or cancellation entry; eager runtime errors reject
    the returned Promise. Eager pending results, lazy results and deferred results
    (even immediately ready futures) allocate a promise ID and remain cancellable.
    Argument conversion failures reject the returned Promise before the op enters the
    driver, consistently across all scheduling modes.
  - Sync and async scalars: bool and numeric arguments and returns, including
    `Option<i32>`, `Option<u32>`, `Option<f64>`, `Option<bool>` and the other optional
    numeric scalars. `null`/`undefined` map to `None` and `None` returns map to
    `undefined`.
  - Buffers: `#[buffer]` typed-array sources for `u8` and the other rquickjs
    typed-array elements (`i8`, `i16`, `u16`, `i32`, `u32`, `u64`, `i64`, `f32`, `f64`)
    with borrowed `&[T]`/`&mut [T]` slices, copied `Vec<T>`/`Box<[T]>` arguments, and
    owned `Vec<T>`/`Box<[T]>` returns for both sync and async ops (async non-u8
    returns produce the corresponding typed-array element type). `#[arraybuffer]`
    accepts raw `ArrayBuffer` sources and returns `ArrayBuffer`; `#[anybuffer]` accepts
    `ArrayBuffer`, any supported `TypedArray` (including `Uint8ClampedArray`) or
    `DataView`, preserves view offsets/lengths, and returns a `Uint8Array`. Both
    `ArrayBuffer` and `Any` elements are currently still limited to `u8` Rust element
    types. `Option` buffer forms (`Option<Vec<u8>>`/`Option<Box<[u8]>>` inputs and
    returns, borrowed sync `Option<&[u8]>` slices, and optional non-u8 typed-array
    forms) map JS `null`/`undefined` to `None` and `None` returns to `undefined`.
    Copied `bytes::Bytes`/`bytes::BytesMut` inputs for `#[buffer(copy)]`/
    `#[arraybuffer(copy)]`/`#[anybuffer(copy)]` and owned `Bytes`/`BytesMut` returns
    are supported in sync and async ops, including optional forms; returns produce a
    typed array for `#[buffer]`/`#[anybuffer]` and an `ArrayBuffer` for
    `#[arraybuffer]`.
  - Other forms: `&OpState`/`&mut OpState`/`Rc<RefCell<OpState>>`; `Result<T,
    E: JsErrorClass>` preserving JS error class/message/additional properties;
    `Result<Option<T>, E>` nesting for the supported value types; harmless
    `fast`/`nofast` flags.
  - Compile-fail UI coverage in `compile_fail/tests/ui/`: `async(fake)`, generic async
    op, unsupported argument type, nested `Result` return, and too many visible sync
    arguments.
- Remaining `op2` limits:
  - No `#[smi]` support; raw pointer arguments and raw pointer buffer types are
    rejected with explicit diagnostics.
  - Async `Result` error types must be `JsErrorBox` (sync accepts
    `impl JsErrorClass`); async ops cannot be generic or declare named lifetimes
    (elided `&str`/`Cow<'_, str>` lifetimes work); `async(fake)` is rejected.
  - rquickjs 0.15's `BigInt::to_i64` is coercive/modular and has no `to_u64`, so
    `#[bigint]` extraction validates the type with `rquickjs::BigInt` and checks the
    exact range by parsing its decimal string; arbitrary-precision BigInt values are
    not supported.
  - Buffer limits: borrowed slices are not supported in async ops (use
    `#[buffer(copy)]` owned inputs); non-u8 elements require `#[buffer]` typed-array
    sources (`ArrayBuffer`/`Any` reject non-u8); `&[T]`/`&mut [T]` buffer returns,
    `V8Slice`/`JsBuffer`, `bytes` `unsafe`/`detach` modes, borrowed `Bytes`/`BytesMut`
    and DataView returns are not supported; `#[string(onebyte)] Cow<[u8]>` strings are
    not supported.
  - serde/webidl/v8 local/ref types, `this`/varargs/cppgc, object methods, and fake
    async variants are unsupported; rquickjs limits callbacks to 7 visible sync
    arguments and 6 visible async arguments; `None` option returns map to `undefined`
    and JS `null`/`undefined` option inputs map to `None`.
- Cancellation is limited to pending async ops submitted through the probe's
  scheduled submission path and addressed via the internal `cancelOpPromise(promise)`
  hook (PromiseId from `promiseIdSymbol`). It drops the captured future synchronously
  and rejects with a minimal `AbortError` (`name`/`message` only, not a full
  `DOMException`/`AbortSignal` integration). The canceled driver wrapper itself is
  reaped on the driver's next poll and late results are suppressed; `pendingOps()`
  counts active non-canceled registry entries so it drops immediately, while
  `driver.len()` drains on the next poll. Sync ops, immediate eager completions,
  fake async ops, automatic cancellation on runtime teardown/promise GC, and
  argument-conversion failures (rejected before submission) are not cancellable;
  cancellation shares the existing caveat that a pending PromiseId reused after a
  full 2^31 ID wrap would collide in the promise map/registry.
- Worker coverage is test-only isolated-runtime coverage: separate rquickjs
  `Runtime`/`Context`, `OpState`, promise IDs/op driver and current-thread Tokio
  runtime per OS thread. There is no `node:worker_threads` implementation, worker
  messaging/transferables, shared memory/Atomics, worker lifecycle management or
  shared module/global state, and complete Node event-loop phases and complete
  `node:fs` public APIs are still not implemented.
- Module-loading limits: JSON imports are intentionally rejected by the probe loader;
  `require.resolve` with `options.paths` and `require.resolve.paths` are not wired
  because `op_module_lookup_paths`/`op_require_resolve_paths` are not installed, and
  custom `require.extensions` hooks/`Module._compile` are not covered. Synchronous
  `require(esm)` runs QuickJS jobs to settle the module: an ESM whose top-level await
  settles within microtasks can resolve, while a still-pending evaluation throws
  `ERR_REQUIRE_ASYNC_MODULE`.
- Node-like API limits: `public_fs` installs the UTF-8/hex binding helpers
  (`op_binding_utf8_length`/`write`/`slice`, `op_binding_hex_slice`) used by the
  covered paths, but the ASCII, base64, latin1/ucs2, hex-decode, compare, indexOf and
  swap ops expected by `node:thinpack/internal/binding/buffer` are not installed, so
  Buffer coverage is limited to UTF-8/hex/byteLength/subarray/concat paths; packed
  virtual files are read-only and virtual directory writes/mutations return `EROFS`.
- This directory is an isolated Cargo workspace and is excluded from the root
  workspace's lint and test gates.

## Upstream eval-filename patch

The rquickjs 0.15.0 crate evaluates `eval` sources with the synthetic filename
`<input>`. The sandbox used a small `rquickjs-sys` patch to inherit the current bytecode
filename in error stacks; it is kept in `../patches/rquickjs-sys-eval-filename.patch`
for reference. The probe builds and its unit tests pass against the unmodified
crates.io `rquickjs-sys 0.15.0`; apply the patch to `rquickjs-sys` when reproducing the
full error-stack acceptance checks.
