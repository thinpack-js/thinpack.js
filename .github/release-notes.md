## What's new in 0.8.5

- **Runtime compatibility.** Legacy `RegExp` static properties (`RegExp.input`/`$_`, `lastMatch`/`$&`, `lastParen`/`$+`, `leftContext`, `rightContext`/`$'`, `$1`–`$9`) now update after successful matches like Node. `Error.captureStackTrace` starts stacks at the caller, fixing `CallSite.getFileName()` consumers such as `bindings` and `better-sqlite3`. Virtual payload files report executable mode and platform binaries staged before spawning work without mutating `/app`. The Rust dependency set was refreshed, including oxc 0.163, syn 3, libffi 5.3 and libloading 0.9.
- **Smarter packing.** Static analysis now follows interop-reassigned module namespace bindings (figlet's full font directory), `createRequire` through a `module` namespace alias and concatenated specifiers (node-datachannel prebuilds), literal worker scripts passed to `threads.Worker`, ancestor directories found by `existsSync` probes (`@apiscope/collector` proto tree), rooted non-JavaScript helper files kept in bindings (node-jq's bundled `jq`), concise-arrow lazy binary requires (`.woff2` assets), deferred dynamic imports with optional reachability (including deferred bare-package imports), and platform-matching `optionalDependencies` when an installed package has an unanalyzed computed `require.resolve`.
- **Release and CI hardening.** The Windows GNU PE link kit reviews the `psm` and `stacker` link inputs and ships their notices, and the TypeScript strip runtime is gated behind the `ts_strip` capability so SWC is only linked when `stripTypeScriptTypes` is referenced. The app size baseline was refreshed for 0.8.5.

## Upgrading from 0.8.4

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required for existing commands. `process.versions.thinpack` reports `0.8.5`.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.5/scripts/install.sh | THINPACK_VERSION=v0.8.5 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.4...v0.8.5)
