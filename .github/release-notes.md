## What's new in 0.7.1

- **More Node.js CLI packages work out of the box.** The Node-API bridge now covers buffer and typed-array calls, UTF-16 strings, async-work cancellation, handle scopes, and threadsafe-function lifecycle, so native addons such as Rollup's platform binding can load. The analyzer follows package-relative static helper paths, required CLI factory wrappers, `fileURLToPath(new URL(...))` config assets, template-literal paths, and `require('import-lazy')(require)` deferred requires.
- **Expanded runtime compatibility.** Added `child_process` advanced IPC serialization, `perf_hooks` histograms and `timerify`, `process.binding('natives')` and `process.binding('constants')`, `timers/promises.scheduler`, `util.aborted`, `net.BlockList`, `node:buffer`/`node:process` ESM named exports, `process.sourceMapsEnabled`, stdout/stderr `cork`/`uncork`, `node:module` source-map APIs, and `node:v8` `Serializer`/`Deserializer`.
- **ESM, standard library, and WebAssembly fixes.** Dynamic imports now handle already-evaluated modules and graphs with top-level await, including pre-evaluation link validation; `/v` regular expressions preserve group prefixes before literal punctuation; and the bundled WAMR library patch enables host `WebAssembly.Table.grow` for wasm-bindgen modules.
- **Smaller, faster packed executables.** The CommonJS lexer now provides the minimal C++ allocation symbols it needs directly, removing the `libstdc++` shared-library dependency from Linux packed executables. Hello startup drops about 6%, and the Linux link-kit archive shrinks by about 0.75 MB.

## Upgrading from 0.7.0

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required. Dynamic optional packages or platform-specific native addons that cannot be discovered statically (for example `standard` configs or the Rollup platform addon) still need `--include`/`--with`; `npm-check` needs `--allow-missing babel-runtime` while its unused ES5 branch is analyzed.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.7.1/scripts/install.sh | THINPACK_VERSION=v0.7.1 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI and link kit together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.7.0...v0.7.1)
