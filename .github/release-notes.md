## What's new in 0.8.16

- **Minimalist static analyzer, runtime tracer & dev/pack parity (#742).** Replaced 20 fragile package-specific heuristic modules in `thinpack-analyze` with a minimal, sound, provenance-tracked static core (`-24.5%` production LOC; `_tsc.js` analysis time cut from `2,250 ms` to `134 ms`, a **16.8× speedup**) plus compact universal adapters for prebuild native addons and known bundler/CLI patterns. Added a zero-overhead opt-in runtime tracer (`THINPACK_INTERNAL_TRACE` / `thinpack trace --out <file>`), `--trace-file <file>` merge support in `thinpack pack`, `--list-files` and `--explain <file|capability>` provenance inspection, and `thinpack run --check-pack` to surface missing dynamically-loaded builtins or files before packing.
- **Node.js `v26.15.1` compatibility suite expansion (+974 tests, 3.75× coverage) & runtime fixes (#741).** Synced the upstream Node.js compatibility baseline to **`v26.15.1`** (`941629326e97`) and expanded active passing tests from `354` to **`1,329`** across 20 core modules (`fs`, `stream`, `http`, `net`, `child_process`, `worker_threads`, `tls`, `diagnostics_channel`, `process`, `zlib`, `module`, `crypto`, `async_hooks`, `http2`, `https`, `perf_hooks`, `sqlite`, `assert`, `readline`, `dns`). Fixed exposed runtime bugs including `NodeError.prototype.toString` and `a`/`an` error articles, `tls`/`https` `listen` callback `this` binding and large-write backpressure (`Writable` drain), callable-without-`new` constructors (`http.Server`, `https.Server`, `tls.Server`, `tls.TLSSocket`, `net.Socket`, and 11 `zlib` classes), `WriteFileJob` `ArrayBufferView`/`SharedArrayBuffer` writes, `fs.watch` `close()` delivery cancellation, `EventEmitter.removeListener` unwrapping `once` wrappers, and `sqlite` Buffer NUL-byte rejection.
- **Major Windows runtime compatibility improvements (#741).** Populated real Windows `dev`/`ino`/`nlink` via `GetFileInformationByHandle` and matched libuv file modes (`0o666`/`0o777` + `open` readonly attributes); fixed `cpSyncCheckPaths` zero-inode identity checks, `internalModuleStat` symlink following, Windows `symlink` `DIR`/`JUNCTION` flag forwarding and pre-probe path validation, `unlink` on directory symlinks/junctions, `chown`/`lchown`/`fchown` libuv parity, `mkdir` `toNamespacedPath`/`ENOTDIR`/`EPERM` behavior, `rmdir` `ENOENT` on files, read-only fd write `EBADF`, and overlong path `ENOENT` mapping. Fixed `child_process` Windows `cmd.exe /d /s /c` verbatim quoting (`CommandExt::raw_arg`), CVE-2024-27980 `.bat`/`.cmd` spawn rejection, and terminated signal reporting; fixed IPv6 `::` bind conflict fallback, Windows named pipe `ERROR_PIPE_BUSY` retries and non-pipe path validation; and added `SIGKILL`/`SIGWINCH` to the Windows signal table.

## Upgrading from 0.8.15

Upgrade the CLI, `host/` tool, and adjacent link kit together to pick up the minimalist analyzer, runtime tracer (`thinpack trace` / `--trace-file`), and cross-platform runtime fixes. `TEMPLATE_API` remains `4`, and `process.versions.thinpack` reports `0.8.16`.

## Install

```sh
npx thinpack pack hello.js -o hello
# or via Homebrew (macOS & Linux)
brew install thinpack-js/tap/thinpack
# or via shell script
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.16/scripts/install.sh | THINPACK_VERSION=v0.8.16 sh
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.15...v0.8.16)
