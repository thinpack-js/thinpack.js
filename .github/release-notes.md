## What's new in 0.8.3

- **Cross-target packing.** `thinpack pack --target <triple> --link-kit <dir>` now links executables and libraries for every supported target from one host. Target kits are portable format-3 data (`link-kit/`), separate from the host LLD tool (`host/`), so ELF, Mach-O, and GNU PE outputs can be produced on Linux, macOS, or Windows without executing target binaries. Native musl distributions ship the static GNU `ld` for native musl linking; musl kits use their GNU-compatible link arguments with host LLD when cross-packing from a GNU host. Bundled link kits now export the full Node-API symbol surface on every target, and docs cover the archive layout and cross-compilation workflow.
- **Runtime compatibility.** `http.Agent` and `https.Agent` now implement the full pooling API (`createConnection`, `getName`, `addRequest`, `createSocket`, `removeSocket`, `keepSocketAlive`, `reuseSocket`, `destroy`) with live `globalAgent` instances, protocol validation, idle timeouts and TLS session caching. `crypto.X509Certificate` implements the Node certificate properties, hostname/email/IP checks, signature verification and legacy conversion helpers over a shared X.509 parser used by TLS, accepting standard PEM Base64 line widths. `net.SocketAddress` is available and accepted by `BlockList.addAddress`/`addRange`/`addSubnet`. Lazy `events`/`stream` async-hook paths use the internal implementation without adding the public `async_hooks` capability to every pack.
- **Smarter packing with fewer false inclusions.** Static analysis follows literal `new URL(..., import.meta.url)` assets kept in bindings and object properties, chained `createRequire(...).resolve(...)`, and TypeScript's `(0, path_1.join)(...)` calls. Computed asset reads and directory scans rooted at `__dirname` pack their fixed directory prefix, including package-relative directories such as `fonts/`, `templates/` or GUI asset trees, with a package runtime-asset fallback when only the package root is provable. Package `exports` resolution accepts the `module-sync` condition for synchronous ESM `require()`. yargs `commandDir` and `require-directory` command trees and `node-gyp-build` native build/prebuild directories are packed for the requested target, honoring literal loader options and selecting only the compatible target addon. Browserify-style module wrappers contribute their builtin requirements even when their local `require` parameter shadows the global one. Guarded legacy V8/NAN addons are omitted from payloads so `require()` fails catchably and package fallbacks work, while required or explicitly included ones still fail at pack time. Payloads over the runtime's 256 MiB limit are rejected before compression or output creation.
- **Release and CI hardening.** The release workflow builds native archives, cross-packs a smoke executable for all targets on Linux, and runs native smoke tests with Windows GNU PE kit verification. Windows release-kit smoke builds are cached and run on main/labelled PRs; several macOS/Windows portability fixes cover paths, PEM fixtures, cache metadata and overwrite-safe relinks.

## Upgrading from 0.8.1

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required for existing commands. `run` and `warm-cache` remain host-only; `pack` accepts `--target` and `--link-kit`. `process.versions.thinpack` reports `0.8.3`.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.3/scripts/install.sh | THINPACK_VERSION=v0.8.3 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.1...v0.8.3)
