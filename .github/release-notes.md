## What's new in 0.8.15

- **Unix pipe `EPIPE`, stdio Stream parity & encoding fixes (#738).** Stopped swallowing `BrokenPipe` errors in `thinpack-core::io` so `cli | head` terminates immediately instead of spinning and `process.stdout`/`process.stderr` emit standard Node `EPIPE` `ErrnoException` events (`code: 'EPIPE'`, `errno: -32`, `syscall: 'write'`). Lazily wired `stream.Writable.prototype` / `stream.Readable.prototype` into `process.stdout`/`stderr`/`stdin`, honored `stdout.write(chunk, encoding)` and `stdin.setEncoding(...)` across all Node Buffer encodings (`hex`, `base64`, `base64url`, `utf8`, `utf16le`, `latin1`, `ascii`) without requiring the legacy `encoding` capability, added `process.loadEnvFile([path])`, made `process.features` lazy and capability-gated (`tls`/`tls_alpn`/`tls_sni`, `typescript`, `require_module`), fixed `process.getBuiltinModule(id)` to enforce `node:`-only builtins and return `undefined` without throwing for unknown/unlinked IDs, and guarded VFS virtual file descriptors (`FIRST_VIRTUAL_FD`) from leaking into OS syscalls with proper `EBADF` `ErrnoException` errors.
- **ECMA-402 `Intl` prototype wiring & multi-locale support (#738).** Lazily wired `Number.prototype.toLocaleString`, `BigInt.prototype.toLocaleString`, `Date.prototype.toLocale{String,DateString,TimeString}`, `String.prototype.localeCompare`, `Array.prototype.toLocaleString`, and `%TypedArray%.prototype.toLocaleString` in `intl_globals.js` with zero startup overhead; added compact CLDR 48.0 formatting/name tables for 13 major locales (`en`, `en-GB`, `zh`, `zh-TW`, `zh-HK`, `ja`, `ko`, `de`, `fr`, `es`, `pt`, `it`, `ru`) to `Intl.DateTimeFormat`; and updated `Intl.Segmenter` Han word segmentation to UAX #29 per-ideograph boundaries.
- **Zero `/tmp` temp-dir leaks & QuickJS runtime teardown fix (#738).** Added an exit temp-dir cleanup registry invoked by `op_process_exit`, recorded `process.exitCode` cleanly in `OpState` instead of calling `std::process::exit`, and broke a `rquickjs::Runtime` ↔ `realmCreate` reference cycle so `JS_FreeRuntime` and `OpState` `Drop` run cleanly on normal isolate/worker exit (cleaning staged payload executables and N-API addons).
- **Host typeless ESM `.js`/`.ts`, preserved `Function.prototype.toString()`, analyzer precision & CLI DX (#738).** Added host ESM syntax detection for typeless `.js`/`.ts` files without `package.json#type` (with `.mts` diagnostics for explicit-CJS `.ts`); preserved `Function.prototype.toString()` source text in default `--precompile` and `--full` packed executables (removing `JS_WRITE_OBJ_STRIP_SOURCE`); stopped pure `typeof` feature probes (`typeof fetch`/`WebAssembly`/`WebSocket`/`Intl`) and TypeScript inline type-only `node:*` imports from pulling unused capabilities; added `-e`/`--eval`, `-p`/`--print`, `--input-type`, and stdin (`-`/piped) to `thinpack run` and `thinpack-rt`; sanitized minified `thinpack:node/*` internal stack frames; and fixed `beforeExit`, `Timeout.prototype.refresh()`/`_repeat`, timer duration warnings, `console` diagnostics channels, and `cluster` `cwd` worker resolution.

## Upgrading from 0.8.14

Upgrade the CLI, `host/` tool, and adjacent link kit together to pick up the runtime, `Intl`, stdio/EPIPE, and pack-time bytecode fixes. `TEMPLATE_API` remains `4`, and `process.versions.thinpack` reports `0.8.15`.

## Install

```sh
npx thinpack pack hello.js -o hello
# or via Homebrew (macOS & Linux)
brew install thinpack-js/tap/thinpack
# or via shell script
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.15/scripts/install.sh | THINPACK_VERSION=v0.8.15 sh
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.14...v0.8.15)
