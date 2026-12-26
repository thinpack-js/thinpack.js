## What's new in 0.8.14

- **Standalone static LLD 23.1.8 & ~5× smaller release archives (#734).** Replaced bundled `rust-lld` + `libLLVM.{so,dylib,dll}` (74–199 MiB) with a standalone static, zero-target, LTO/CodeGen/Wasm-stripped LLD 23.1.8 host linker (`scripts/link-kit/lld.py`), cutting Linux x64 `host/` from ~210 MiB to **~9.6 MiB** raw (**~3.5 MiB** gzip) and full release archives from **78.40 MiB** to **~14.8 MiB** compressed while preserving identical ELF/Mach-O/PE cross-linking and `--gc-sections --icf=safe` performance. Stripped debug info from static musl link-kit objects and updated `thinpack-link` to set `LD_LIBRARY_PATH` / `DYLD_LIBRARY_PATH` only when `host/lib` exists.
- **Core runtime correctness, async semantics & cross-platform stack sizing (#733).** Fixed `AsyncLocalStorage` context restoration and propagation across promises, `await`, timers, immediates, and `nextTick` via QuickJS promise hooks; enforced Node.js microtask checkpoint atomicity (`process.nextTick` drains ahead of and after full microtask checkpoints); added exit code `13` warning for unsettled top-level `await` in entry ES modules; replaced polling with native ref'd `Atomics.waitAsync` / `Atomics.notify`; extended OS-bounded JS stack guards (up to 6 MiB with 512 KiB headroom) across Linux, macOS, and Windows; flushed synchronous IPC `process.send()` before `process.exit()`; made `globalThis.__thinpack_*` hooks non-enumerable; and made `process.versions` / `process.features.uv` strictly reflect linked capabilities.
- **Built-in parity & Source Maps v3 (#733).** Implemented WHATWG `URLPattern`, WebCrypto `Ed25519` / `X25519` and expanded `crypto.subtle` support, `util.parseEnv`, UCA-backed `Intl.Collator`, HTTPS `http2.connect`, silent WAMR trap propagation, VFS `0644` file modes, and Source Maps v3 (`process.setSourceMapsEnabled` / `module.setSourceMapsSupport`) with accurate line-1 column offsets on precompiled CommonJS modules.
- **Build-time builtin bytecode, analyzer hardening & CLI DX (#733).** Precompiled embedded built-in JS modules to stripped QuickJS-NG bytecode at build time; hardened static capability analysis, constant folding, and WHATWG ESM URL resolution with structured capability provenance; added template cache LRU management and `thinpack pack --full`; added explicit ABI diagnostics for `x86_64-pc-windows-msvc`; and updated `cargo xtask apps` and benchmark docs to report both default (`--precompile`) and `--compression max` modes clearly.

## Upgrading from 0.8.13

Upgrade the CLI, `host/` tool, and adjacent link kit together to pick up the standalone static LLD 23.1.8 host linker (no `host/lib/` required) and runtime fixes. `TEMPLATE_API` remains `4`, and `process.versions.thinpack` reports `0.8.14`.

## Install

```sh
npx thinpack pack hello.js -o hello
# or via Homebrew (macOS & Linux)
brew install thinpack-js/tap/thinpack
# or via shell script
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.14/scripts/install.sh | THINPACK_VERSION=v0.8.14 sh
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.13...v0.8.14)
