## What's new in 0.6.0

- **Linux Node-API addons.** Thinpack now loads `.node` addons from host paths and packed payloads (including `node:sea` assets) through a Node-API bridge on the QuickJS backend. The real `unrs-resolver` binding works for sync and async resolution, and cleanup hooks match Node. Packed Jest uses a pure-JS resolver fallback because native bindings resolve host paths rather than virtual `/app`.
- **More Node.js apps work out of the box.** Pi's HTML export templates and vendor assets are included automatically; Serverless AJV validators with over-limit lexical scopes are rewritten safely; PM2's optional `pty.js` is a warning instead of a pack error; Babel resolves presets declared in `.babelrc`; packed Jest 30.2 starts and runs a basic suite; Node-RED includes `@node-red/nodes/examples`; and Garden loads its WebAssembly module through an external WAMR `libiwasm.so`.
- **Packer and runtime fixes.** Packing no longer overwrites its own entry file, follows `import.meta.dirname` static assets and split esbuild require shims, handles bounded optional dynamic imports, shares cold runtime links across pack processes, and prunes unused capability roots before GNU LTO. Warm-cache now writes QuickJS bytecode for CommonJS modules, and parent worker environments are inherited correctly.
- **Runtime core.** The runtime and built-ins run on the engine-agnostic core with the native QuickJS backend; legacy V8/Deno runtime dependencies are gone.

## Upgrading from 0.5.x

Upgrade the CLI and its adjacent link kit together. Linux Node-API addon loading is supported for `.node` files; legacy V8/NAN addons, automatic native-library discovery, and macOS/Windows addon loading remain unsupported. In packed executables Jest uses the pure-JS resolver fallback; an unpacked runtime loads the native `.node` binding.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.6.0/scripts/install.sh | THINPACK_VERSION=v0.6.0 sh
thinpack pack hello.js -o hello
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI and link kit together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.5.0...v0.6.0)
