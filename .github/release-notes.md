## What's new in 0.8.8

- **QuickJS release optimization level.** Added `[profile.release.package.rquickjs-sys] opt-level = 3` so Clang release builds (macOS and Windows) compile unmodified QuickJS-NG with `-O3` instead of inheriting `opt-level = "z"` (`-Oz`), matching `v0.5.0`'s `v8x` configuration (#677, refs #676). Linux release builds intentionally keep `-Os` in `CFLAGS` for now to preserve the size baseline.
- **Docs.** Updated the GitHub Actions example to `v0.8.7` (#675).

## Upgrading from 0.8.7

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required for existing commands. `process.versions.thinpack` reports `0.8.8`.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.8/scripts/install.sh | THINPACK_VERSION=v0.8.8 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.7...v0.8.8)
