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
3. CJS/ESM module loading over Thinpack's pack, resolver, VFS and CommonJS cache.
4. Timers, immediates, `nextTick`/microtask ordering, top-level-await lifetime,
   `beforeExit`/`exit`, unref/reref and unhandled-rejection behavior.
5. Public Node-compatible slices: `node:fs` script bindings and VFS, `stat`/`lstat`,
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

The isolated workspace tests pass: 65 harness tests cover the probe
(op driver, arena, timers and built-in source compression), plus the trimmed support
crates' own tests (110 total). Node 26.13.1 acceptance comparisons for the integrated
slices were run in the original sandbox on Linux x64; their release binaries and npm fixtures are external
artifacts and are not committed here. See `probe/README.md` for the recorded scope and
known limits.

## Next work

- Generalize `op2` lowering beyond the signatures exercised by this probe.
- Add cancellation and Worker coverage for the async op path.
- Separate the engine bridge into a small explicit backend seam so the borrowed op
  driver and Tokio event-loop state can host other engines without V8-shaped types.
- Decide which pieces can be admitted into production `thinpack-core` without growing
  the packed runtime.
