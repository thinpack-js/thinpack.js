## What's new in 0.8.1

- **Node.js compatibility across real CLIs and apps.** `Intl.DateTimeFormat` now supports IANA and fixed-offset time zones, DST, host default zone and `TZ`, requested components, `formatToParts`, `resolvedOptions`, styles and `timeZoneName` using Jiff time-zone rules and embedded CLDR 48 English data. CommonJS stack frames report filesystem paths (fixing `yargs.commandDir`/`get-caller-file`), `process.versions` exposes Node 26.13.1-compatible metadata, and prebuilt addons using legacy `napi_module_register` registration load through the expanded Node-API bridge. Also added `node:test` `run()`/`TestsStream`/reporters and context assertions, an interactive `repl.start()`, extra `child_process` stdio slots and advanced IPC framing, TLS peer certificate objects plus Unix-domain and `Duplex` transports, streaming ciphers/zlib/Brotli/zstd, VM cached data and dynamic import callbacks, `fs.rm` retries and `openAsBlob`, HTTP server timeouts, worker ESM eval/environment data, `dns.lookup` hints and expanded `dgram`, web event globals, and Node-API symbol exports on every link kit.
- **Safer packing and diagnostics.** Packing now inspects ELF/Mach-O/PE `.node` symbols: required legacy V8/NAN addons fail with a path-specific diagnostic, while guarded optional ones warn and remain packed as data. Bogus static-asset warnings from unrelated call arguments are gone, and static analysis traces `||`/`??` fallback paths rooted at `__dirname` so those assets are included. Legacy `pkg`/`package.json` configuration is still not interpreted.
- **Security hardening.** Extended 0.8.0 temp-file and cache hardening to non-Unix Node-API addon staging, embedded WAMR library materialization, private bytecode caches and link-runtime caches: private directories, random temporary names, verified contents and held handles during load.
- **Documentation and size baseline.** Rewrote the compatibility gaps catalogue and Known limits reference, and refreshed the pinned app size baseline for the Intl/Jiff runtime data (artifacts grow by roughly 2–7%).

## Upgrading from 0.8.0

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required. `process.versions.thinpack` reports `0.8.1`. Packed artifacts include new Intl time-zone/CLDR data and are modestly larger; see [Compatibility gaps](https://github.com/thinpack-js/thinpack.js/blob/v0.8.1/docs/gaps.md) for remaining limitations.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.1/scripts/install.sh | THINPACK_VERSION=v0.8.1 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI and link kit together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.0...v0.8.1)
