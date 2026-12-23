## What's new in 0.8.7

- **Bytecode caching & runtime performance.** Lowered `#[op2]` calls directly to `rquickjs` via `JS_NewCFunctionData` (#664), added disk `.qbc` bytecode caching for `node:` and `thinpack:` scripts (#670; warm `hello` startup drops from `6.9 ms` to `3.4 ms`), optimized Rust↔JS FFI boundaries, builtins (`crypto`, `buffer`, `encoding`, `fs`, `net`, `zlib`, `fetch`, `http`), and the CLI profile (#668), and restored fast base64 while gating `encoding_rs` and legacy op dispatch (#665).
- **Node.js & SEA compatibility.** Closed compatibility gaps across `process.report` (#656), `navigator` and `node:sea` `isSea` gating (#641), `inspector/promises` and Node 26 HTTP helpers (#643, #666), proxy/signals/`EventSource`/crypto/vm/worker/wasm/ts-strip (#669), 1 GiB pack, N-API, `Intl`, WebLocks, `domain`, REPL, `node:test`, `Atomics`, and `zlib` streaming (#671), RSA/BLAKE2 (#642), WHATWG `TextDecoder` labels (#645), `require(esm)` and non-TTY stdin (#616), `readline` (#617), `worker_threads` queued messages (#654), `import.meta.main` and package resolution (#639), analyzer tracking for `getBuiltinModule`, `String.raw`, UMD wrappers, worker URLs, `createRequire` aliases, and resolve-relative assets (#618, #646, #655), `--` script dispatch (#644), `node_modules` fallback and WAMR stack size (#619), and `Intl.DisplayNames` (#640).
- **Runtime cache fix.** Tightened cached `thinpack-rt` (`0o700`) and `runtime.lock` (`0o600`) permissions on Unix so permissive umasks (`0002` / `0000`) no longer cause repeated runtime cache misses and relinks on every `thinpack pack` (#673).
- **Architecture & cleanup.** Unified `JsError` on the single `rquickjs` backend (#663), extracted `thinpack-napi` with `HandleArena` and a bigint fast path (#661), modularized `thinpack-analyze` (#660), replaced `blake2` and hid C++ symbols (#659), and completed a workspace safety/cleanup audit (#658, #662).
- **Docs & benchmarks.** Tightened READMEs (#667) and refreshed the Debian 12 size baseline, 15-workload benchmark suite, and comparison chart (#672).

## Upgrading from 0.8.6

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required for existing commands. `process.versions.thinpack` reports `0.8.7`.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.7/scripts/install.sh | THINPACK_VERSION=v0.8.7 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.6...v0.8.7)
