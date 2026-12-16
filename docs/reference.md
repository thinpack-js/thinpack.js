# Usage and runtime reference

[English quick start](../README.md) · [简体中文](../README.zh-CN.md) · [Benchmarks](benchmarks.md)

## Downloads and runtime choices

The installer fetches the [latest published release](https://github.com/thinpack-js/thinpack.js/releases/latest), not a build of `main`. Check the release assets for your OS, architecture, and backend. Archives can be checked against `SHA256SUMS`. Set `THINPACK_INSTALL_DIR` to change the install directory or `THINPACK_VERSION` to pin a published release.

`thinpack-release.toml` lists each archive's backend, target, and minimum glibc version where applicable. The installer uses it to choose a compatible archive.

Releases use QuickJS-NG through rquickjs. For releases that contain matching archives, **Static Linux:** `THINPACK_STATIC=1` selects the musl archive for older Linux distributions. Its resolver reads `/etc/hosts` and `/etc/resolv.conf`; no NSS or mDNS.

Each distribution includes a [link kit](link-kit.md) for its target and engine.
`thinpack pack hello.js -o hello` analyzes the app, links the runtime with the required
built-ins and embeds the app's sources and assets. On Linux, the installer selects static
QuickJS when the GNU archive requires a newer glibc.

## Build from source

Building a distribution requires Rust 1.99.1 (pinned by `rust-toolchain.toml`), a C
toolchain and CMake. The release scripts build the CLI and its link kit together.
Use the instructions for your platform, then run the CLI in the staging directory
under `dist/`. [Build and verify a release archive](link-kit.md#build-and-verify-the-release-archive)

## Commands

| Command / option | Effect |
| --- | --- |
| `pack <entry> [-o <out>]` | analyze the module graph and write a single-file artifact |
| `run <entry> [-- <args>...]` | run the entry with a linked runtime |
| `warm-cache <packed-executable>` | pre-compile the artifact's modules into the bytecode cache without running app code |
| `templates` | list cached linked runtimes |
| `capabilities` | list the module names accepted by this CLI |
| `--backend <quickjs>` | require the installed kit to use the QuickJS engine for `pack` or `run` |
| `--asset <key>=<path>` | embed an asset, readable through `node:sea` |
| `--include <path>` | pack extra files (`.d.ts`, templates, computed imports); paths are relative to the project root, and JavaScript and TypeScript are analyzed too |
| `--with <module>` `--without <module>` | override the derived capability set. Both accept comma-separated lists or repeated flags. |
| `--allow-missing <package>` | pack despite a missing package (it becomes a warning); use only for dependencies an inactive feature branch loads |
| `--conditions <name>` | add custom `exports`/`imports` conditions, like Node's `--conditions`; the payload records them for runtime resolution |
| `--compression <fast\|balanced\|max>` | compress the app payload. `balanced` is the default. `fast` favors packing speed and `max` compresses the whole payload for size. |
| `--strict` | a `require`/`import` that cannot be statically evaluated is an error; missing optional dependencies only warn |
| `--list-capabilities` | print the derived capability set and exit |

The installed kit sits beside the CLI executable and determines the engine.
Thinpack follows installer symlinks to find it. The CLI checks the kit's
version, target and runtime API, and reuses a runtime linked for the
same kit ID and capability set. The packed runtime verifies the payload's
version, backend and capability-set hash at startup.

`$THINPACK_CACHE` and `$XDG_CACHE_HOME/thinpack` override the default cache directory.
The default is `~/.cache/thinpack` on Unix and `%LOCALAPPDATA%\thinpack\cache` on
Windows. Linked runtimes are under `link-kits/<kit-id>/<caps-hash>`.

The analyzer follows conditional `require` calls when both branches name modules. For module names
supplied at runtime, use `--with` to include the required built-ins explicitly. `--strict` makes
unresolved dynamic requests an error during packing. When a computed module load selects a literal
`pkg.bin[name]` from a resolved package manifest, packing also carries that declared target, so a
launcher that selects a package bin at run time works without `--include`.

A path built from `__dirname` can name files the module never imports: files read through
`readFileSync`, `readFile`, `createReadStream`, or `fs.promises.readFile` are packed as data, and so
is every file under a directory listed with `fs.readdir`, `readdirSync`, or `fs.promises.readdir`.
A path segment that reads a property of a plain object literal is evaluated when the property has
a literal string value. In this module the binding also has to be stable: no alias, member write,
reassignment, or direct `eval`. PM2 7.1.2 keeps `PM2_BANNER` in `constants.js`; the default pack
follows `path.join(__dirname, opts.PM2_BANNER)` to `lib/motd`. A computed, duplicated, or spread
property is not evaluated; add the named file with `--include`. A directly required module
contributes the literal values it contains; an assignment to one of its properties after the
literal is not tracked.
A direct read evaluates its literal `__dirname` path; a read inside a same-file stable function is
evaluated once per direct call that supplies literal string arguments, so a non-literal call leaves
its path unknown and an exported function or a non-call reference leaves the whole read unknown.
The promise API and that function inference require the `fs` namespace bound once by `require('fs')`
or `require('node:fs')`; a direct read keeps its previous receiver-independent behavior.
Enumeration likewise counts only on that binding. Enumeration names entries; it does not load
them, so those files are payload data and their imports are not analyzed. An enumerated directory
is packed only when it is below the project root and is neither a package root nor `node_modules`;
anything broader still needs `--include`. `path.join`, `path.resolve`, string concatenation, and
single-assignment bindings of them are evaluated. A `require` of one constant path built that way
packs the named file. A computed `require`/`import` whose loaded binding has a
`path.join`/`path.resolve` call with a literal `__dirname` directory and one final computed
segment, whose argument is a concatenation such as `'./plugins/' + name`, or whose argument is a
template literal naming ``./commands/${command}.js``, makes that directory's matching files module
roots: their imports are analyzed, and a real missing dependency still fails the pack. A
concatenated prefix has to end with `/` (otherwise it can name a sibling, as in
`'./plugins' + name`), and a literal suffix after the computed segment has to be an extension
(`.js` in `name + '.js'`); a suffix that is not an extension, such as `'/index.js'` in
`'./plugins/' + name + '/index.js'`, names a path below the directory and stays diagnostic. The
filter keeps the files matching the segment's literal suffix, or JavaScript modules when it has
none; other computed module paths still need `--include`. A path segment that is a property of a
plain object literal — in this module or a directly required module — is evaluated when the
property has a literal string value, as in `path.join(__dirname, constants.BANNER)`. The local
binding must be stable; a directly required module contributes only the literals it contains, so
a later assignment there is not tracked. A computed, duplicated, aliased, spread, or reassigned
local property still needs `--include`.

Use the narrowest include paths that cover the files the app loads. An included file appears
under `/app` at its path relative to the project root. A directory include also packs its other
files and analyzes their imports. To check that a packed CLI is standalone, copy it and its
runtime inputs to a directory outside the build project with no `node_modules`.

If a packed app reports `ENOENT` for a shipped resource at a computed path under `/app`,
remove the `/app/` prefix and pass the remaining path to `--include`.

Pi 1.5.0 and 1.8.0 compute their HTML export directory at runtime and need six explicit
includes. Run the following from the npm project where `@earendil-works/pi-coding-agent`
is installed, using a saved `session.jsonl`.

```sh
pi_dir=node_modules/@earendil-works/pi-coding-agent
export_dir="$pi_dir/dist/core/export-html"
thinpack pack "$pi_dir/dist/cli.js" \
  --include "$export_dir/template.html" \
  --include "$export_dir/template.css" \
  --include "$export_dir/template.js" \
  --include "$export_dir/vendor/marked.min.js" \
  --include "$export_dir/vendor/marked-cjk-friendly.min.js" \
  --include "$export_dir/vendor/highlight.min.js" \
  -o pi-packed
./pi-packed --export session.jsonl export.html
```

If an app scans a package directory at run time, include that directory explicitly. Node-RED 5.0.10
resolves `@node-red/nodes`, then scans that package root for node `.js`/`.html` pairs and walks its
`examples` tree. A bare pack carries only the resolved entry, so startup fails on the missing
`examples` tree and, once that is supplied, the node `.js`/`.html` pairs are still absent. Include
the whole package:

```sh
thinpack pack node_modules/node-red/red.js \
  --include node_modules/@node-red/nodes -o node-red
```

For a headless HTTP-only flow, you can narrow the include to
`node_modules/@node-red/nodes/core` and `node_modules/@node-red/nodes/examples`.
If the editor is enabled, also pass `--include node_modules/@node-red/editor-client/templates`.
Those templates are in a separate package; including all of `@node-red/nodes` does not include them.
The editor may load additional assets depending on the configuration.

A config file can also select a package. Packing follows static imports, not package
names written in JSON data, and Babel resolves preset and plugin names relative to the
config file's own directory. A `.babelrc` left in the host working directory therefore
resolves against the host file system, outside the standalone artifact; the packed
payload lives under `/app`.

For Babel 7 or 8, import `@babel/preset-typescript` statically from a standard
`babel.config.mjs` and include only the config. The static import packs the preset with
the config:

```js
// babel.config.mjs
import typescript from '@babel/preset-typescript';

export default { presets: [typescript] };
```

```sh
thinpack pack node_modules/@babel/cli/bin/babel.js \
  --include babel.config.mjs -o babel
```

The packed app reads the config at `/app/babel.config.mjs`; the input file stays on
the host, relative to the working directory. Pass the packed path with `--no-babelrc`
so Babel does not also look for a `.babelrc` beside the input:

```sh
./babel --no-babelrc --config-file /app/babel.config.mjs input.ts
```

If you keep a JSON `.babelrc`, its preset names are resolved at run time. Include
both the config and the selected preset directory, and pass the packed config path.
Without the packed config path, a host `.babelrc` still looks for the preset from its
host directory, even when the preset itself is packed:

```sh
thinpack pack node_modules/@babel/cli/bin/babel.js \
  --include .babelrc --include node_modules/@babel/preset-typescript -o babel
./babel --no-babelrc --config-file /app/.babelrc input.ts
```

For Marp CLI 4.5.1 HTML output, the default pack follows the same-file loader that reads
`lib/bespoke.js` and `lib/watch.js`, so no `--include` is needed. Marp references `emitter` in a
fallback for `require('events')` that this workflow does not use. That fallback is still treated
as a required dependency, so `--allow-missing emitter` is required; it does not supply the module
if that branch runs. A bare pack without it still fails on `emitter`. For file input, use
`--no-stdin`:

```sh
thinpack pack node_modules/@marp-team/marp-cli/marp-cli.js \
  --allow-missing emitter -o marp
./marp --no-stdin -o slides.html slides.md
```

For webpack 5.102.1 and webpack-cli 6.0.1, production and lazy-chunk builds work without
manual flags. The CLI loads its plugin through `tryRequireThenImport`, a same-file method
whose parameter is the module request; the literal arguments of its direct calls join the
graph. That carries the CLI plugin and webpack itself, and the worker script follows the
worker rule below:

```sh
thinpack pack node_modules/webpack/bin/webpack.js -o webpack
./webpack --config webpack.config.js
```

The same rule follows a `require`, `require.resolve`, or `import` through a same-file
function or class-method parameter: every direct call in the module supplies one literal
target. An exported or reassigned wrapper keeps its warning, and a parameter reached from
outside the module stays unknown. Object-literal methods are not covered; use a function or
a class method.

A worker started from a module-relative `new URL('./worker.js', import.meta.url)` is a
static module edge when the `Worker` and `URL` constructors are static named imports of
`node:worker_threads` and `node:url` (`worker_threads` and `url` also work): the worker and
every module it imports join the payload. The worker must be inside the project root, and
options are followed only when they cannot set `eval: true`. A bare `URL` proves nothing
because `globalThis.URL` is writable; neither does a `require` or a namespace import.

A module whose own source loads `worker_threads` also carries an existing JavaScript file
named by a rooted `path.join`/`path.resolve` expression when it is either the first argument
of a `Worker`-named constructor, or the value of a static object property. This covers
wrappers that store the script in an options object: pnpm 10.34.9 builds
`path.join(__dirname, "worker.js")`, stores it in its worker pool, and constructs
`new Worker()` from that field; packaging `node_modules/pnpm/bin/pnpm.cjs` carries
`dist/worker.js`, and an offline install links dependencies. jest-worker's
`path().resolve(__dirname, './threadChild.js')` follows the same rule. A capability that
merely pulls `worker_threads` into the closure, such as the `fetch` bundle, does not arm it.

A zero-argument same-file class method called as `new Worker(this.getWorkerPath())` is
followed when its return expression is `new URL` over a template built from
`import.meta.url`, `path.dirname`/`path.extname`, and stable literal bindings (npkill's
worker script). A worker script selected by runtime state, or built from a path the
analyzer cannot evaluate, can leave no static edge to follow; packing then emits no
warning about it. Add it with `--include`; the file lands at the `/app` path the worker
opens.

A dependency's `package.json` loaded through `require` is metadata: a missing file is a
warning, because version checks and feature detection own the failure. The app's own relative
manifests stay required. A missing dependency loaded only inside a conditional branch
(`if`, `?:`, `&&`, `||`, `??`) is likewise a warning: Node only fails if that branch runs,
and a package such as `union` can statically name an optional plugin in an inactive
`if (options.spdy)` branch. A dependency reached outside a conditional branch still fails
the pack unless it is guarded by `try`, declared under `optionalDependencies`, or excluded
with `--allow-missing`.

The optionality of a guarded `require`/`import()` or an `optionalDependencies` entry extends
through the static dependencies it reaches: a missing module there becomes a warning, and the
handled import fails at run time as it does under Node. A file also reached by a required edge
is still required, so its missing dependencies fail the pack.

QuickJS caches compiled module bytecode under `<cache-root>/bytecode`. Set
`THINPACK_BC_CACHE_DIR` to use a different directory or `THINPACK_NO_BC_CACHE=1`
to disable the cache.
`thinpack warm-cache <packed-executable>` pre-compiles the payload's modules at deploy time
without running app code. It looks for a linked runtime that matches the artifact's
Thinpack version, backend and exact capability-set hash. On a cache miss it links one
with the installed kit, which must match the artifact's backend and the current target.

On macOS with QuickJS, a cold pack links only the app. A later `warm-cache`
links the standalone runtime when needed.

### Module format

Entry and dependency formats follow Node.js: `.mjs` is an ES module, `.cjs` is CommonJS, and a
`.js` file is CommonJS unless the nearest `package.json` declares `"type": "module"`. A `.js`
file in a package without a `type` that contains ESM syntax is detected as an ES module at pack
time, with a warning that names the file and suggests `"type": "module"`; the detected format is
recorded in the payload so the loader agrees. If the package explicitly declares
`"type": "commonjs"`, the file still fails at pack time: the error names the file and both
remedies — rename it to `.mjs` or add `"type": "module"` — and the mirror case points at `.cjs`
and at removing the declaration. `.cjs` and `.mjs` fix their format by extension and keep the
parser's own diagnostic. The runtime keeps the same check for modules that reach it another way.

TypeScript follows the same format rules: `.mts` and `.cts` fix the format, and `.ts` reads the
package scope like `.js`. Packing strips the types with Node's strip-only pass (the SWC engine
behind `amaro`), so the executable carries JavaScript and links no TypeScript parser. Only
erasable syntax is accepted: `enum`, `namespace`, parameter properties, `import x = require()`,
`export =` and `.tsx` fail at pack time, as they do in Node without
`--experimental-transform-types`. TypeScript under `node_modules` is not stripped either: Node
refuses it with `ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING`, so packing rejects it instead of
building an artifact that behaves differently. TypeScript outside the payload is not stripped at
run time. A declaration file that a packed module names and that sits beside it joins the payload
as data, so the TypeScript compiler finds its standard library without `--include`.

If your project uses syntax that needs transformation, such as enums, parameter
properties, or JSX in `.tsx` files, run your usual TypeScript build first. Pass
the emitted JavaScript entry point to Thinpack, not
the TypeScript source. For example, if your build emits `dist/cli.js`:

```sh
npm run build
thinpack pack dist/cli.js -o my-cli
```

## Built-in modules

Ambient (every linked runtime): `console`, `process`, `timers`, `buffer`, `url`, plus `util` because
`console` formats through it.

On demand: `assert`, `async_hooks`, `child_process`, `constants`, `crypto`, `dgram`,
`diagnostics_channel`, `dns`, `events`, `fetch`, `ffi`, `fs`, `http`, `http2`, `https`,
`inspector`, `module`, `net`, `os`, `path`, `perf_hooks`, `querystring`, `readline`, `sea`,
`sqlite`, `stream`, `string_decoder`, `test`, `tls`, `tty`, `util`, `v8`, `vm`, `worker_threads`,
`zlib`.
Subpaths (`fs/promises`, `stream/web`, `path/posix`, `util/types`, …) ship with their module.

`http2` and `sqlite` are optional: a package probing for them does not fail the pack. A module
that was not compiled in throws `ERR_UNKNOWN_BUILTIN_MODULE` on `require`, matching Node.

## Architecture

```text
crates/
  thinpack-core/     engine lifecycle, event loop, backend selection, shared stdio ops
  thinpack-caps/     capability table (generated from capabilities.toml, engine-free)
  thinpack-resolve/  Node resolution algorithm (over FileSystem, shared by compile and run time)
  thinpack-loader/   CJS and ESM module system
  thinpack-analyze/  oxc static analysis: module graph and capability closure
  thinpack-pack/     payload format, compression, and executable trailer
  thinpack-link/     kit manifest, native linker invocation, and registry selection objects
  thinpack-vfs/      virtual file system of an artifact (virtual root /app)
  thinpack-glob/     glob matching shared by fs and path
  thinpack-child/    spawned-process table, stdio pipes and IPC channel shared by child_process and cluster
  thinpack-js/       proc macro: brotli-compress the embedded JavaScript at build time
  thinpack-node-internals/  vendored Node internals: primordials, errors, inspect, encoding bindings
  thinpack-cli/      the thinpack CLI, links no JS engine
  thinpack-rt/       the thinpack-rt runtime binary
  node/builtins/     consolidated JavaScript-only Node built-ins
  node/<name>/       Node built-ins with Rust code
```

The runtime uses `rquickjs` 0.15 with unmodified QuickJS-NG 0.18 sources. No
QuickJS or WAMR C patches are carried. The engine seam lives in `thinpack-engine`
with the `rquickjs` implementation in `thinpack-engine-rquickjs`; capability crates
declare engine-neutral `thinpack_engine::Extension` values and never depend on a
specific backend; `capabilities.toml` is the single source of module metadata, and
`cargo xtask gen` generates the module table and the feature blocks.
A capability that needs per-isolate state receives `thinpack_core::IsolateInputs` in its
initializer; the packed FS mount and the FFI engine use that path.

## Development

```sh
cargo test
cargo test -p thinpack-rt --test node   # Node.js compatibility suite
cargo xtask gen --check                 # are generated files stale?
cargo xtask lint                        # fmt + clippy, the commit gate
cargo xtask size <executable>           # measure raw and gzip bytes
cargo xtask apps                        # pack tests/apps, check the size baseline
cargo xtask dist                        # build, verify and archive a release
```

The compatibility suite ports Node.js' own tests unchanged and records known skips in
`tests/node/config.toml`; `tests/node/README.md` covers the layout, filters and the procedure
for adding a module.

## Known limits

- No full Intl data, no Temporal, no inspector protocol, no native backtraces;
  `Intl.Segmenter` and the core `Intl` constructors (`Collator`, `DateTimeFormat`,
  `NumberFormat`, `ListFormat`, `PluralRules`, `RelativeTimeFormat`, `Locale`,
  `DurationFormat`) are lazy deterministic fallbacks on QuickJS. They preserve
  Node's call/`new` rules and basic APIs, but formatting and collation use
  generic English/UTC approximations rather than locale data; `DateTimeFormat`
  always emits the legacy numeric UTC format.
- `fetch`, `WebSocket` and their types are Node's own undici, vendored from
  `deps/undici/undici.js`, so they behave as Node does; `EventSource`, `MessageEvent`,
  `CloseEvent` and `ErrorEvent` are absent. `Blob`, `File` and `reportError` are present.
  The bundle belongs to the `fetch` capability: `node:http` and undici's client share a
  pure-JavaScript HTTP/1.1 parser in `node:thinpack/internal/llhttp`. A `fetch` or
  `WebSocket` reference selects the same capability and bundle. Omitting it omits both
  globals. [Compatibility gaps](gaps.md)
- No N-API or native addon loading; code that needs native code goes through `node:ffi`.
  Jest 30.2.0's defaults (`jest-environment-node`, `jest-circus/runner`) are packed by the
  constant rule, but its `unrs-resolver` native addon still requires Node; run Jest under Node.
- On Linux x64, the v0.4.0 release pack command succeeds for PM2 7.1.2 without extra
  flags. PM2 6.0.13 can fail packing because its terminal UI dependency imports
  undeclared packages such as `pty.js`. Use 7.1.2 if you need to pack PM2. This verifies
  packaging only; daemon and terminal behavior have not been verified.
- QuickJS stores a lexical scope id in 16 bits. AJV's standalone validator for a large
  schema creates more than 65,535 scopes in one function; Serverless 3.40.0 then fails with
  `ReferenceError: data911 is not defined`. The engine needs a wider scope operand or an
  explicit limit error.
- `crypto` key material covers RSA/RSA-PSS, EC (P-256/P-384/P-521/secp256k1), Ed25519 and
  X25519, plus secret keys from `createSecretKey` for HMAC, ciphers and HKDF. DSA, DH,
  Ed448 and X448 keys are rejected; encrypted PKCS#1/SEC1 PEM is not supported (PKCS#8
  encryption is).
- `WebAssembly` dynamically loads an external unmodified WAMR 2.4.6 shared library via
  `THINPACK_WAMR_LIB`, next to the executable, or the platform loader path; no WAMR code is
  embedded in Thinpack binaries. The library is opened lazily on first WebAssembly use;
  without it, operations fail with a clear runtime-unavailable error. Upstream wasm-c-api
  gaps are documented in `crates/thinpack-wasm/README.md` and [Compatibility gaps](gaps.md).
- The analyzer does not run ESM loader hooks. It determines formats from the file extension,
  package scope and syntax on disk. A hook cannot make a module analyzable or add it to the
  payload. To include a hook file inside the project, use `pack --include`. At runtime,
  `module.register` hooks run in their own loader isolate, as Node's loader thread does, so
  they may await I/O; the isolate has the app's capabilities and payload but its own globals.
  `module.registerHooks` stays synchronous on the app's isolate, and `require()` (including
  `require(esm)`) does not use the asynchronous hooks.
- `/app/**` comes from the payload: `fs` reads it, writes return `EROFS`, and modules under
  it are the bundled ones; anything outside `/app` goes to the host file system, including a
  module the app computes at run time (a project ESLint config, say), as it does under Node.
- The payload is rooted at the entry's nearest `package.json`. A required dependency resolved
  above that root (a hoisted monorepo install) fails the pack; an optional one is left out with
  a warning, and the app must handle its absence.
- Resolution is lexical, i.e. Node's `--preserve-symlinks` semantics: the payload records the
  path a symlink names, so `__dirname`, `require.resolve` and a linked package's own dependency
  lookup see the link location rather than the real path. Run Node with `--preserve-symlinks`
  when comparing a pnpm/workspace layout.
- The artifact's `process.argv` is `[execPath, invoked path, ...args]` (same shape as Node
  SEA); every argument goes to the app.
- `require.extensions` handlers are invoked for required files (a custom handler replaces the
  default compile/parse path); `require.main` and `require.cache` are available. See
  [Compatibility gaps](gaps.md) for the recorded gaps.
