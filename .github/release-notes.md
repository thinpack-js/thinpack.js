## What's new in 0.8.0

- **Runtime compatibility across real Node.js CLIs and apps.** Fixed `require(esm)` interop for literal `'module.exports'` exports (c8/yargs), `process` identity and EventEmitter compatibility (axios and environment detection), `util.promisify(dns.lookup)`, Unix `process` signal listeners for graceful shutdown, RSA and Ed25519 signing, `vm` timeout enforcement, missing `http2` server classes used by Hono's Node adapter, `worker_threads` `{ eval: true }` workers and message draining before exit, dual-stack default `listen` addresses, `fetch` `Content-Encoding: deflate` decoding, and a fail-fast guard against packed `tsx` self-re-execution loops.
- **Safer, more predictable packing.** `node:fs` now routes `/app/**` lexically to the payload mount (missing reads return `ENOENT`, writes return `EROFS`) instead of falling through to the host filesystem. Cwd-relative static asset paths emit a warning instead of packing the wrong file. The resolver stops cyclic `package.json` `main`/`imports` lookups and validates `imports` targets against package boundaries. `child_process` rejects NUL bytes, honors an explicit empty `env`, and ignores stdin `EPIPE` after a child exits.
- **Hardened payloads and native staging.** Solid Brotli payloads use length-prefixed frames with bounded decompression (payload format version 7; legacy version 6 payloads remain readable). Empty cache environment variables are ignored, `node_modules` package entries get the correct project root, and Node-API/WAMR temporary staging uses private directories with owner-only files and TOCTOU-resistant loading.
- **Documentation.** Rewrote the English and Chinese README opener with a measured comparison table, corrected documentation links, and refreshed the GitHub Actions example.

## Upgrading from 0.7.x

Upgrade the CLI and its adjacent link kit together. New artifacts use payload format version 7; the new runtime still reads version 6 artifacts, but older runtimes cannot read new artifacts. No CLI flag changes are required. Packed executables treat Node CLI options (`--require`, `--import`, `--loader`) as app arguments, and repeated self-re-execution chains fail fast instead of spawning without bound. Windows signal delivery remains unimplemented.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.0/scripts/install.sh | THINPACK_VERSION=v0.8.0 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI and link kit together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.7.1...v0.8.0)
