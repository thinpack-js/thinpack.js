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
  real rquickjs `Runtime`/`Context`.
- Deno's `00_primordials.js`, `00_infra.js`, `02_timers.js`, async stub, promise ring and
  task queue code, with rquickjs job draining and promise-rejection tracking.
- `Extension`/op installation over `Deno.core.ops`, including per-runtime state and
  extension composition.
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

Expected: the probe's 68 harness tests pass (`arena`, `op_driver`, `os`,
`web_timeout`, `builtin_sources`, `op2_tests`), alongside the support crates' tests.
The `op2_tests` suite covers sync scalar/string/Option/`Result`/buffer behavior and
`async(lazy)` scalar/string/buffer/`Result`/state/`fast` behavior through the
extension installation, driver and promise-resolution path (including JS-visible error
classes, typed-array return values, argument-copy behavior and pre-driver rejection).
The probe's release/debug binary can be built with the same command using
`cargo build --offline`.

The sandbox verification logs also recorded Node-parity results for the integrated
features listed above. They are not checked in as test fixtures because the release
binaries and npm application fixtures are external artifacts.

## Known limits

- The prototype is Linux x64 exploratory code, not a supported cross-platform runtime.
- `op2` lowering now supports:
  - Sync: `&OpState`/`&mut OpState`/`Rc<RefCell<OpState>>`; bool and numeric scalars
    (including `#[number]`, excluding `#[bigint]`); owned/ref `String`/`&str` and
    `Option` scalars/strings; `#[buffer]` `Uint8Array`-backed u8 slices (read-only and
    mutable), copied `Vec<u8>`/`Box<[u8]>` arguments, and owned `Vec<u8>`/`Box<[u8]>`
    returns; `Result<T, E: JsErrorClass>` preserving JS error class/message/additional
    properties; harmless `fast`/`nofast` flags.
  - `async(lazy)`: `Rc<RefCell<OpState>>`; bool/numeric arguments and returns; owned
    `String` arguments/returns; copied and returned `Vec<u8>`/`Box<[u8]>` buffers;
    infallible or `Result` forms; harmless `fast`/`nofast` flags. Argument conversion
    failures reject the returned promise before the op enters the driver.
- Remaining `op2` limits: no `#[bigint]`, `Cow` strings, `ArrayBuffer`/`DataView`/`Any`
    buffer sources, non-u8 typed arrays, `Option` buffers, async `Option`/ref strings,
    serde/webidl/v8 local/ref types, `this`/varargs/cppgc, object methods, or
    async(deferred)/fake variants; async ops cannot be generic; fallible ops require
    `JsErrorClass` errors; rquickjs limits callbacks to 7 visible sync arguments and 6
    visible async arguments; `None` option returns map to `undefined`.
- Cancellation, workers, complete Node event-loop phases and complete `node:fs` public
  APIs are not implemented.
- This directory is an isolated Cargo workspace and is excluded from the root
  workspace's lint and test gates.

## Upstream eval-filename patch

The rquickjs 0.15.0 crate evaluates `eval` sources with the synthetic filename
`<input>`. The sandbox used a small `rquickjs-sys` patch to inherit the current bytecode
filename in error stacks; it is kept in `../patches/rquickjs-sys-eval-filename.patch`
for reference. The probe builds and its unit tests pass against the unmodified
crates.io `rquickjs-sys 0.15.0`; apply the patch to `rquickjs-sys` when reproducing the
full error-stack acceptance checks.
