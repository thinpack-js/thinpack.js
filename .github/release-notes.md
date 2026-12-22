## What's new in 0.8.6

- **Packing fixes.** Bare `sqlite`, `test`, `sea` and `ffi` specifiers now resolve as npm packages, matching Node where only the `node:`-prefixed names are builtins. Analysis discovers native addons loaded through `bindings` across build, compiled and node-pre-gyp layouts, and follows immutable destructured `require` bindings for `path` helpers and `Worker` constructors. Together these fix packed `@logsn/cli` output and remove the ~10 s pino/thread-stream exit stall.

## Upgrading from 0.8.5

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required for existing commands. `process.versions.thinpack` reports `0.8.6`.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.6/scripts/install.sh | THINPACK_VERSION=v0.8.6 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.5...v0.8.6)
