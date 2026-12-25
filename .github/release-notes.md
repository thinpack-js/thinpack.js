## What's new in 0.8.13

- **Precompiled Linux GNU link kit & binary size overhaul (#730).** Switched the Linux GNU link kit to precompiled native objects linked with `lld --gc-sections --icf=safe`, replacing 40–85 s / >1 GiB pack-time LTO with ~25–35 ms cold links at ~80 MiB RSS. Combined with `oxc_*` / `aho-corasick` `opt-level = "z"` link-kit overrides, WAMR size trims, and core runtime/crypto/fs bloat cleanup, Hello World shrinks by ~480 KiB to **2.21 MiB** raw (**1.20 MiB** gzip).
- **Native Rust `fetch`, streaming HTTP/1.1 parser, and standalone `WebSocket` (#730).** Replaced ~440 KB of vendored pure-JS undici with a native Rust HTTP/1.1 + rustls TLS client (`thinpack-node-fetch`) with connection pooling, streaming request/response bodies, stacked gzip/deflate/brotli decompression, redirect handling, proxy support, and `AbortSignal` cancellation — shrinking the `fetch` capability closure from 22 to 10 capabilities and cutting `fetch` cold start from ~111 ms to ~12 ms. Replaced the JS HTTP/1.1 parser with a streaming Rust `httparse` parser and replaced the undici WebSocket bundle with a standalone RFC 6455 `WebSocket` capability (`[modules.websocket]`).
- **Capability-gated `napi` & `Intl` and extracted `thinpack-blocklist` (#730).** Gated Node-API exports behind `[modules.napi]` (exporting zero dynamic `napi_*` symbols unless `.node` native addons or `process.dlopen` are used), gated `[modules.intl]` with honest ECMA-402 locale resolution (`supportedLocalesOf` and `resolvedOptions().locale`), and extracted `net.BlockList` into `thinpack-blocklist`.
- **Pack-time bytecode precompilation & opt-in on-disk `.qbc` cache (#730).** Added pack-time QuickJS-NG bytecode precompilation (`--precompile` / `--no-precompile`, enabled by default for `fast`/`balanced` compression and off for `--compression max`), switched the end-user on-disk `.qbc` cache to opt-in (`--bytecode-cache`, so packed executables write zero files to `$HOME/.cache` by default), and fixed ES module `.qbc` caching and `warm-cache` using versioned SipHash-128 keys.
- **Static WAMR 2.4.6 across all 7 targets (#730).** Embedded static `libiwasm.a` across all 7 targets (eliminated to 0 bytes unless `WebAssembly` / `--with wasm` is linked), removing runtime `.so`/`.dylib`/`.dll` extraction and enabling full `WebAssembly` support on static musl and `noexec` mounts, alongside `WebAssembly.Memory.grow()` and imported `WebAssembly.Memory` support.
- **Core runtime correctness, symlinks & security isolation (#730).** Resolved `process.execPath` via `current_exe()`, moved `process.nextTick` onto a dedicated queue draining ahead of microtasks, added `structuredClone` support for `Error` subclasses and `DOMException`, added pnpm/monorepo symlink canonicalization and VFS symlinks (including `node:fs` `lstat`/`readlink`/`realpath` and canonical `file:` URL identity across symlinked roots), isolated packed executables from host `NODE_OPTIONS` and external `argv[1]`, and removed the hardcoded `unrs-resolver` hijack.
- **Installer, launcher & CLI polish (#730).** Moved unpacked distributions in `scripts/install.sh` to `${XDG_DATA_HOME:-~/.local/share}/thinpack` (leaving only a symlink in `~/.local/bin`), eliminated process spawning on Linux in `npm/thinpack/bin/thinpack.js` via direct ELF `PT_INTERP` libc detection, added `thinpack cache clean --kits --launcher`, expanded `thinpack templates` detail, and clarified JavaScript-only positioning across docs and packaging metadata.

## Upgrading from 0.8.12

Upgrade the CLI, `host/` tool, and adjacent link kit together: this release bumps the link-kit template API to `4` (`TEMPLATE_API = 4`). Packed executables now embed precompiled QuickJS-NG bytecode by default (`--precompile` enabled for `fast`/`balanced`, off for `--compression max`) and leave the end-user on-disk `.qbc` cache disabled by default (pass `--bytecode-cache` to opt in). `process.versions.thinpack` reports `0.8.13`.

## Install

```sh
npx thinpack pack hello.js -o hello
# or via Homebrew (macOS & Linux)
brew install thinpack-js/tap/thinpack
# or via shell script
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.13/scripts/install.sh | THINPACK_VERSION=v0.8.13 sh
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.12...v0.8.13)
