# Unified rquickjs op probe

This is the consolidated probe from the rquickjs op-driver experiment. It keeps the Deno
fork's `op_driver`, future arena, async stubs, Promise handling, timers, immediates,
lifecycle hooks and `op2` lowering while evaluating JavaScript with `rquickjs 0.15.0`.
It is an experiment, not a production runtime change.

## Scope

The probe exercises the following seams together:

- Tokio `current_thread` + `LocalSet` driving the borrowed futures-unordered op driver.
- A local `deno_ops` macro crate lowered to rquickjs callbacks for synchronous and
  `async(lazy)` `#[op2]` declarations, with runtime regression tests in
  `src/op2_tests.rs` that install the ops through `Extension` and execute them in a
  real rquickjs `Runtime`/`Context`. `compile_fail/` is a small trybuild package
  that checks the custom compile-time diagnostics for rejected signatures.
- Deno's `00_primordials.js`, `00_infra.js`, `02_timers.js`, async stub, promise ring and
  task queue code, with rquickjs job draining and promise-rejection tracking.
  `Deno.core.cancelOpPromise(promise)` uses `Deno.core.promiseIdSymbol` and a
  Rust-side pending-op registry to cancel pending `async(lazy)` ops.
- `Extension`/op installation over `Deno.core.ops`, including per-runtime state and
  extension composition. Pending `async(lazy)` ops submitted through the probe's
  `submit_lazy`/`submit_lazy_infallible` path are cancellable: cancellation drops
  the captured driver future synchronously (running its `Drop` resources) and
  rejects the JS promise with an `AbortError` (`The operation was aborted`).
- Isolated-runtime worker coverage: a test spawns two OS threads, each with its own
  rquickjs `Runtime`/`Context`, `OpState`, promise IDs/op driver and current-thread
  Tokio runtime, and exercises concurrent cancellation in one worker alongside
  channel-gated normal completion in the other. Promise IDs/state are independent
  and there is no cross-worker cancellation or result leakage.
- Thinpack's pack format, VFS, resolver, CommonJS/ESM loading, `node:fs` JavaScript
  bindings and built-in source compression, using trimmed support copies of the
  `thinpack-*` crates that pull in no `deno_core`, `v8`, `v8x` or `serde_v8`.
- `fs.stat`/`lstat` sync and async ops, host file writes, `crypto` hashes, `os`
  interfaces, child processes, WHATWG URL and UTF-8/hex binding helpers.
- Node 26.13.1 acceptance checks for timers, immediates, lifecycle/top-level await,
  event ordering, rejections, stat, prettier, terser, semver and js-yaml CLI behavior.
  Those checks used release fixtures and a bwrap sandbox; they are recorded in the
  original experiment logs and are not part of this directory.

## Verification

From `experiments/rquickjs-op-driver`:

```sh
cargo test --offline
```

Expected: 122 tests pass — the probe's 76 harness tests (`arena`, `op_driver`, `os`,
`web_timeout`, `builtin_sources`, `op2_tests`), the 45 support-crate tests, and the
`op2-compile-fail-tests` target (1 test building 5 UI cases).
The 11 `op2_tests` tests cover sync scalar/string/Cow/Option/`Result`/BigInt/buffer
behavior (including `ArrayBuffer`/`DataView`/offset views, `Option` buffers and
non-u8 typed arrays) and `async(lazy)` scalar/string/Cow/Option/BigInt/buffer/`Result`/
state/`fast` behavior through the extension installation, driver and promise-resolution
path. They exercise JS-visible error classes, BigInt type/range checks, typed-array and
ArrayBuffer return values, argument-copy and mutation behavior, view-offset preservation
and pre-driver rejection. The 4 cancellation/worker tests cover cancellation before
polling (both fallible `submit_lazy` and infallible `submit_lazy_infallible` futures
with synchronously dropped `Drop` sentinels), cancellation after polling for
infallible and fallible ops with sibling completion, `AbortError` name/message checks,
unknown/settled/double-cancel idempotency, argument-conversion rejection behavior,
`pendingOps()` draining to zero, and two isolated runtime workers on separate OS
threads cancelling and completing concurrently with independent promise IDs/state
(using a `tokio::sync::oneshot` channel-gated op and long `tokio::time::sleep` ops).
The probe's release/debug binary can be built
with the same command using `cargo build --offline`.

The sandbox verification logs also recorded Node-parity results for the integrated
features listed above. They are not checked in as test fixtures because the release
binaries and npm application fixtures are external artifacts.

## Known limits

- The prototype is Linux x64 exploratory code, not a supported cross-platform runtime.
- `op2` lowering now supports:
  - Sync strings: `String`, `&str`, `Cow<'_, str>` arguments and `String`/`Cow<'_, str>`
    returns; `Option<String>`, `Option<&str>` and `Option<Cow<'_, str>>` arguments and
    `Option<String>`/`Option<Cow<'_, str>>` returns. String returns are normalized to
    owned JS strings.
  - Sync BigInt: `#[bigint]` on `i64`/`u64`/`isize`/`usize` arguments and return values
    (returns also require the function-level `#[bigint]` attribute), validating the JS
    value is a BigInt and that it fits the Rust type. Wrong types throw `TypeError`;
    out-of-range integers throw `RangeError`. Works through `Result<T, E: JsErrorClass>`
    as well.
  - Sync buffers: `#[buffer]` typed-array sources for `u8` and the other rquickjs
    typed-array elements (`i8`, `i16`, `u16`, `i32`, `u32`, `u64`, `i64`, `f32`, `f64`)
    with borrowed `&[T]`/`&mut [T]` slices, copied `Vec<T>`/`Box<[T]>` arguments, and
    owned `Vec<T>`/`Box<[T]>` returns. `#[arraybuffer]` accepts raw `ArrayBuffer`
    sources and returns `ArrayBuffer`; `#[anybuffer]` accepts `ArrayBuffer`, any
    supported `TypedArray` (including `Uint8ClampedArray`) or `DataView`, preserves view
    offsets/lengths, and returns a `Uint8Array`. Both `ArrayBuffer` and `Any` sources
    currently accept only `u8` Rust element types. `Option` buffer forms
    (`Option<Vec<u8>>`/`Option<Box<[u8]>>` inputs and returns, plus borrowed sync
    `Option<&[u8]>` slices) map JS `null`/`undefined` to `None` and `None` returns to
    `undefined`.
  - Sync other forms: `&OpState`/`&mut OpState`/`Rc<RefCell<OpState>>`; bool and
    numeric scalars (including `#[number]` and `Option` scalars); `Result<T,
    E: JsErrorClass>` preserving JS error class/message/additional properties; harmless
    `fast`/`nofast` flags.
  - `async(lazy)`: `Rc<RefCell<OpState>>`; bool/numeric arguments and returns;
    `#[bigint]` `i64`/`u64`/`isize`/`usize` arguments and returns; `String`/`&str`/
    `Cow<'_, str>` and `Option<String>`/`Option<&str>`/`Option<Cow<'_, str>>` arguments
    copied to owned values before the future is created, and `String`/`Cow`/
    `Option<String>`/`Option<Cow<'_, str>>` returns; copied `Vec<u8>`/`Box<[u8]>` and
    typed-array `Vec<T>` inputs; `#[buffer]`/`#[arraybuffer]`/`#[anybuffer]`
    `Option<Vec<u8>>` copy inputs and owned `u8` returns (ArrayBuffer source resolves to
    `ArrayBuffer`, buffer/Any source resolves to `Uint8Array`); infallible or
    `Result<_, JsErrorBox>` forms; harmless `fast`/`nofast` flags. Argument conversion
    failures reject the returned promise before the op enters the driver.
  - Compile-fail UI coverage in `compile_fail/tests/ui/`: async without `(lazy)`,
    generic async op, unsupported argument type, nested `Result` return, and too many
    visible sync arguments.
- Remaining `op2` limits:
  - No `#[smi]` support; raw pointer arguments and raw pointer buffer types are
    rejected with explicit diagnostics.
  - Optional `#[bigint]` (`#[bigint] Option<i64>`) is rejected, and async optional
    numeric scalars are not implemented; async `Result` error types must be
    `JsErrorBox` (sync accepts `impl JsErrorClass`).
  - rquickjs 0.15's `BigInt::to_i64` is coercive/modular and has no `to_u64`, so
    `#[bigint]` extraction validates the type with `rquickjs::BigInt` and checks the
    exact range by parsing its decimal string; arbitrary-precision BigInt values are
    not supported.
  - Buffer limits: borrowed slices are not supported in async ops (use
    `#[buffer(copy)]` owned inputs); non-u8 elements require `#[buffer]` typed-array
    sources (`ArrayBuffer`/`Any` reject non-u8), and async non-u8 buffer returns are
    rejected; `&[T]`/`&mut [T]` buffer returns, `bytes::Bytes`/`BytesMut`/`V8Slice`/
    `JsBuffer`, `unsafe`/`detach` buffer modes and DataView returns are not supported;
    `#[string(onebyte)] Cow<[u8]>` strings are not supported.
  - Async ops cannot be generic or declare named lifetimes (elided `&str`/`Cow<'_,
    str>` lifetimes work); serde/webidl/v8 local/ref types, `this`/varargs/cppgc,
    object methods, and async(deferred)/fake variants are unsupported; rquickjs limits
    callbacks to 7 visible sync arguments and 6 visible async arguments; `None` option
    returns map to `undefined` and JS `null`/`undefined` option inputs map to `None`.
- Cancellation is limited to pending `async(lazy)` ops submitted through the probe's
  `submit_lazy`/`submit_lazy_infallible` path and addressed via
  `Deno.core.cancelOpPromise(promise)` (PromiseId from `Deno.core.promiseIdSymbol`).
  It drops the captured future synchronously and rejects with a minimal `AbortError`
  (`name`/`message` only, not a full `DOMException`/`AbortSignal` integration). The
  canceled driver wrapper itself is reaped on the driver's next poll and late results
  are suppressed; `pendingOps()` counts active non-canceled registry entries so it
  drops immediately, while `driver.len()` drains on the next poll. Sync ops,
  eager/deferred scheduling, automatic cancellation on runtime teardown/promise GC,
  and argument-conversion failures (rejected before submission) are not cancellable;
  cancellation shares the existing caveat that a pending PromiseId reused after a
  full 2^31 ID wrap would collide in the promise map/registry.
- Worker coverage is test-only isolated-runtime coverage: separate rquickjs
  `Runtime`/`Context`, `OpState`, promise IDs/op driver and current-thread Tokio
  runtime per OS thread. There is no `node:worker_threads` implementation, worker
  messaging/transferables, shared memory/Atomics, worker lifecycle management or
  shared module/global state, and complete Node event-loop phases and complete
  `node:fs` public APIs are still not implemented.
- This directory is an isolated Cargo workspace and is excluded from the root
  workspace's lint and test gates.

## Upstream eval-filename patch

The rquickjs 0.15.0 crate evaluates `eval` sources with the synthetic filename
`<input>`. The sandbox used a small `rquickjs-sys` patch to inherit the current bytecode
filename in error stacks; it is kept in `../patches/rquickjs-sys-eval-filename.patch`
for reference. The probe builds and its unit tests pass against the unmodified
crates.io `rquickjs-sys 0.15.0`; apply the patch to `rquickjs-sys` when reproducing the
full error-stack acceptance checks.
