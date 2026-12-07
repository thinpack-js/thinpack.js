## What's new in 0.5.0

- `pack`, `run`, and `warm-cache` now use the link kit shipped next to the Thinpack CLI. Packing still works offline after installation without Rust, Cargo, or Node.js.
- Dependency analysis now processes independent modules in parallel and skips unnecessary parser analysis where possible.
- `thinpack pack --compression fast|balanced|max` lets you choose the trade-off between pack time and executable size. `balanced` is the default; use `max` when payload size matters most.
- The runtime fixes Node compatibility issues in buffers, encodings, HTTP/2, and other built-ins. The packed Pi CLI starts again, and macOS JavaScriptCore now exposes `atob` and `btoa`.

## Upgrading from 0.4.x

Upgrade the CLI and its adjacent link kit together. Remove `--template` and `--link-kit` from packaging scripts and use plain `thinpack pack` instead. QuickJS remains the default, with JavaScriptCore available on macOS.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.5.0/scripts/install.sh | THINPACK_VERSION=v0.5.0 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI and link kit together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.4.0...v0.5.0)
