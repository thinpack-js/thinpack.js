## What's new in 0.7.0

- **More Node.js packages work out of the box.** The dependency-package fallback now covers local dynamic loads, analyzes fallback files with optional reachability so dead package files cannot fail packing, and resolves static template-literal `require(...)` calls. TypeScript UMD factory wrappers now trace their `require(...)` calls, fixing packages such as `jsonc-parser` and `markdownlint-cli2`.
- **Runtime and loader compatibility.** CommonJS modules now expose `module.require`; `process.stdin`, `process.stdout`, and `process.stderr` implement the EventEmitter surface needed by `Readable.pipe(process.stdout)` and libraries such as `ora`; and a `repl` capability stub lets packages such as `ts-node` load without an interactive REPL. Bare unsupported Node.js builtins are reported as builtins instead of missing npm packages, and cluster worker disconnects wait for the primary's acknowledgement.
- **Internal refactoring and hot-path performance.** Thinpack now uses standard ecosystem crates for argument parsing, error handling, hashing, globbing, compression, and file walking; oversized op modules are split into focused modules; and hot paths across crypto, filesystem, networking, streams, timers, buffers, and the runtime are optimized while retaining the existing test coverage.

## Upgrading from 0.6.x

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required. The `repl` capability is a stub: packages that eagerly require it load, while `repl.start()` throws `ERR_NOT_IMPLEMENTED` until an interactive REPL is implemented.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.7.0/scripts/install.sh | THINPACK_VERSION=v0.7.0 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI and link kit together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.6.1...v0.7.0)
