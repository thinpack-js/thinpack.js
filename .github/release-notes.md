## What's new in 0.8.4

- **Runtime compatibility.** Built-in modules no longer share `require.cache`, so evicting a built-in with `stealthy-require` cannot register duplicate errors; `process.mainModule` reports the packed CommonJS entry; Linux `os.freemem()` reads `MemAvailable`; `node:v8.getHeapSnapshot()` and `node:module` named exports including `stripTypeScriptTypes` are available; N-API function/class names accept trailing NUL lengths; and self-spawning `process.execPath` with a JavaScript payload script dispatches that script with Node's `process.argv` shape. `node:module.stripTypeScriptTypes` is gated behind the `ts_strip` capability, selected by a static reference or `--with ts_strip`, so SWC is not linked into runtimes that never use it.
- **Smarter packing.** Analysis follows `require-addon` / `require.addon` target prebuilds, sibling computed module directories, `.concat(...)` and receiver-derived computed requires, and `fileURLToPath(import.meta.url)` / `__filename` data assets, while keeping missing or computed targets bounded to the requested package.
- **Release and CI hardening.** The Windows GNU PE release kit reviews `stacker`'s link input and ships its license notices, and the workspace lockfile tracks the `thinpack-ts-strip` crate version.

## Upgrading from 0.8.3

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required for existing commands. `process.versions.thinpack` reports `0.8.4`.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.4/scripts/install.sh | THINPACK_VERSION=v0.8.4 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.3...v0.8.4)
