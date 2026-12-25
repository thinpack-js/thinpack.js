# Usage and runtime reference

[English README](../README.md) · [简体中文 README](../README.zh-CN.md) · [Benchmarks](benchmarks.md)

## Downloads and runtime choices

The installer fetches the [latest published release](https://github.com/thinpack-js/thinpack.js/releases/latest), not a build of `main`. Check the release assets for your OS, architecture, and backend. Archives can be checked against `SHA256SUMS`. Set `THINPACK_INSTALL_DIR` to change the install directory or `THINPACK_VERSION` to pin a published release.

`thinpack-release.toml` lists each archive's backend, target, and minimum glibc version where applicable. The installer uses it to choose a compatible archive.

Releases use QuickJS-NG through rquickjs. For releases that contain matching archives, **Static Linux:** `THINPACK_STATIC=1` selects the musl archive for older Linux distributions. Its resolver reads `/etc/hosts` and `/etc/resolv.conf`; no NSS or mDNS.

Each distribution includes a [link kit](link-kit.md) for its target and engine.
`thinpack pack hello.js -o hello` analyzes the app, links the runtime with the required
built-ins and embeds the app's sources and assets. On Linux, the installer selects static
QuickJS when the GNU archive requires a newer glibc.

## Build from source

Building from source requires:

- `rustup` (or a Rust/Cargo toolchain matching the pinned `1.99.1` channel in `rust-toolchain.toml`; older system Cargo versions fail)
- A C and C++20 compiler (C++20 is needed by `thinpack-cjs-lexer`)
- `libclang` (needed by `rquickjs` bindgen)
- CMake

The release scripts build the CLI and its link kit together. Use the instructions for
your platform, then run the CLI in the staging directory under `dist/`.
[Build and verify a release archive](link-kit.md#build-and-verify-the-release-archive)

## Commands

| Command / option | Effect |
| --- | --- |
| `pack <entry> [-o <out>]` | analyze the module graph and write a single-file artifact |
| `run <entry> [-- <args>...]` | run the entry with a linked runtime |
| `--root <path>` | set the project root explicitly; it must be a directory containing the entry |
| `--target <triple>` | pack for another supported target using that target's link kit |
| `--link-kit <path>` | use an explicit target link kit directory for `pack` |
| `warm-cache <packed-executable>` | pre-compile the artifact's modules into the bytecode cache without running app code |
| `templates` | list cached linked runtimes |
| `capabilities` | list the module names accepted by this CLI |
| `--backend <quickjs>` | require the installed kit to use the QuickJS engine for `pack` or `run` |
| `--asset <key>=<path>` | embed a `node:sea` asset and opt into `isSea()` |
| `--include <path>` | pack extra files or directories (`.d.ts`, templates, computed imports); paths are relative to the project root, and JavaScript and TypeScript are analyzed too |
| `--with <module>` `--without <module>` | override the derived capability set. Both accept comma-separated lists or repeated flags. |
| `--allow-missing <package>` | pack despite a missing package (it becomes a warning); use only for dependencies an inactive feature branch loads |
| `--conditions <name>` | add custom `exports`/`imports` conditions, like Node's `--conditions`; the payload records them for runtime resolution |
| `--compression <fast\|balanced\|max>` | compress the app payload. `balanced` is the default. `fast` favors packing speed and `max` compresses the whole payload for size. |
| `--strict` | a `require`/`import` that cannot be statically evaluated is an error; missing optional dependencies only warn |
| `--list-capabilities` | print the derived capability set and exit |

An ordinary packed app is not a Node single-executable application: `node:sea.isSea()`
returns `false`, and `getAsset`/`getRawAsset`/`getAssetAsBlob`/`getAssetKeys` throw
`ERR_NOT_IN_SINGLE_EXECUTABLE_APPLICATION` like Node outside SEA. Passing at least one
`--asset` embeds an asset blob and makes `isSea()` return `true` for those APIs.

By default the project root is the entry package's workspace root when a workspace
declaration includes the package: `workspaces` in a root `package.json` (npm, Yarn,
Bun) or a `pnpm-workspace.yaml` `packages` list (pnpm). This lets hoisted
dependencies under the workspace's `node_modules` resolve and pack. A declaration
that does not include the entry's package is a boundary, so detection does not climb
past it, and it does not widen an installed package inside `node_modules`. Otherwise
the entry's nearest `package.json` outside `node_modules` is the root (falling back
to the package's own manifest under `node_modules`). Pass `--root <path>` to choose
the root explicitly, for example in a nonstandard layout or to pack a subdirectory
of a workspace. The path must be a directory containing the entry; the payload,
`--include` paths, and discovered directory scans stay confined to it.

The installed target kit (`link-kit/`) and host linker tool (`host/`) sit beside the CLI
executable and determine the engine. Thinpack follows installer symlinks to find them. The
CLI checks the kit's version, target and runtime API, and reuses a runtime linked for the
same kit ID and capability set. The packed runtime verifies the payload's version, backend
and capability-set hash at startup.

`$THINPACK_CACHE` and `$XDG_CACHE_HOME/thinpack` override the default cache directory.
The default is `~/.cache/thinpack` on Unix and `%LOCALAPPDATA%\thinpack\cache` on
Windows. Linked runtimes are under `link-kits/<kit-id>/<caps-hash>` and their metadata
records the target triple.

## Cross-compiling

`thinpack pack --target <triple>` builds an executable for another supported target. The
host CLI uses its bundled `host/bin/lld` (or `host/bin/lld.exe` on Windows) to link the
relocatable runtime inputs from a target kit; it never executes target binaries. Pass the
target kit with `--link-kit <dir>`, or place it at `<exe-dir>/link-kits/<triple>/`. Without
`--target`, `--link-kit` infers the target from `kit.json`. The adjacent `link-kit/` remains
the default for the host target.

```sh
thinpack pack app.js --target aarch64-apple-darwin \
  --link-kit /path/to/thinpack-aarch64-apple-darwin/link-kit \
  -o app-macos
```

The bundled host LLD supports the GNU, Darwin, and COFF link formats, so a Linux GNU host
distribution that ships `host/bin/lld` can cross-pack every target kit. Static musl
distributions ship only the static `host/bin/ld` linker: they link musl apps natively and
cannot cross-pack. On hosts with `host/bin/lld`, musl kits use their GNU-compatible link
arguments with that host LLD (GNU flavor); on a native musl host they use `host/bin/ld`.
Only `pack` accepts `--target` and `--link-kit`; `run` and `warm-cache` resolve host
runtimes. Cross-packing uses the same payload analysis as native
packing, and the target runtime provides its own `process.platform`, architecture and
built-in modules. Platform-specific native addons and optional dependencies must be
installed for the target in the project's `node_modules` tree (for example with npm's
`--os`/`--cpu` or pnpm's `supportedArchitectures`); the analyzer packs files from that
tree as-is. The release workflow cross-packs a smoke executable for every target on Linux
and runs those artifacts on their native platforms.

### Static analysis and asset detection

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
is packed only when it is below the project root and not `node_modules`; a package root is included
when `path.dirname(require.resolve("<package>"))` is assigned to an object property, because
Node-RED scans its `@node-red/nodes` package tree that way. Other project package roots and
arbitrary directories still need `--include`. `path.join`, `path.resolve`, string concatenation, and
single-assignment bindings of them are evaluated. A literal
`new URL('./asset', import.meta.url)` is packed as data when it is held in a stable plain binding or
an object property, even if a later runtime key selects which property is used; the `URL`
constructor and `import.meta.url` must be unmodified. A relative
`new URL('<file>', import.meta.resolve('<package>/package.json'))` resolves against the resolved
package file URL, including through `fileURLToPath(...)`. Using `import.meta` as a value (for
example `typeof import.meta` or passing it to a function) does not by itself disable these paths;
direct writes and writes through aliases to `import.meta.url`, `dirname`, or `filename` do.
TypeScript-compiled
`(0, path_1.join)(...)` and `(0, path_1.resolve)(...)` call forms are evaluated like direct path
calls, including `const path_1 = require('path')` aliases. A `require` of one constant path built
that way packs the named file. A binding initialized from `createRequire(import.meta.url)`,
including a zero-argument factory result such as `(() => createRequire(import.meta.url))()`, is
followed like `require`. A chained `createRequire(import.meta.url).resolve('pkg/subpath')`
follows the literal target like `require.resolve`, with the same `import.meta.url` stability
requirement. A computed `require`/`import` whose loaded binding has a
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

A shipped asset directory can also be returned by a small exported helper in another module:
for example Pi's `getExportTemplateDir()` walks up from its module directory with `existsSync`,
`join`, `dirname` and `basename`, then appends `dist/core/export-html`. The analyzer evaluates
that deterministic path subset across a static import, so the six template files are carried
without `--include`. A helper that depends on an environment override or computed value only
contributes its deterministic default; unresolved values never become guessed files. A
`require.resolve` or `import.meta.resolve` target is still not parsed when it names data, a
manifest or another non-JavaScript file. A JavaScript target can be passed to a later load
(Jest's runner and test environment do this), so its module graph is packed too.

When a computed `require`/`import` inside an installed dependency package under `node_modules`
cannot be analyzed but names a package-local target (a relative path or one rooted at the module
location), Thinpack automatically packs that package's shipped runtime files, including files
loaded by their imports. Tests, docs, TypeScript declarations, and source maps are excluded from
this fallback. Dependencies reached only through fallback files are optional, so a dead file in a
third-party package warns instead of failing the pack. A computed load that may name another
package keeps its warning. `--include` remains available for app-owned files and assets and for
adding files the analyzer cannot see. Every loaded dependency package also carries its root
`package.json`, so packages that locate their own manifest at run time work without `--include`.
An optional module that cannot be parsed stays in the payload as raw data with a warning; if a
required edge later reaches it, the parse error still fails the pack.

Directories selected at run time by common package loaders are followed without `--include`:
yargs `commandDir(...)` calls on a `yargs` value (including a command `builder(yargs)` parameter)
and direct `require-directory(...)` calls pack the referenced command directory, resolving a
relative directory against the calling module. yargs' default direct `.js` files, and
`require-directory`'s recursive `.js`/`.json` defaults, are matched case-insensitively; literal
`recurse` and `extensions` options are honored. For `node-gyp-build` calls, packing selects the
addon the pack target's runtime would load: the first compatible `.node` in `build/Release`
(or `build/Debug`), otherwise the winning `.node` from the matching
`prebuilds/<platform>-<arch>` tuple and tag set for the target platform, architecture and libc.
Other platform binaries and non-`.node` build artifacts stay out. A statically named directory
or the expected prebuild path with no usable addon produces a warning; dynamically computed
directories stay unanalyzed.

Package manifests that declare runtime assets are followed automatically. Legacy
`pkg.assets` / `@yao-pkg/pkg` glob patterns are expanded relative to the declaring package
root (other legacy pkg fields such as `pkg.scripts` are not interpreted). An oclif package's
`oclif.commands`, `oclif.helpClass`, `oclif.hooks`, and `oclif.plugins` entries carry the
command modules, custom help, hooks, and plugin packages without `--include`. Explicit asset
patterns can still pull in files the code never names; use `--allow-missing`/`--without` for
unwanted optional capabilities.

Literal pino transport targets such as `pino({ transport: { target: 'pino-pretty' } })` or
`pino.transport({ targets: [{ target: 'pino-pretty' }] })` are packed as module edges even
though pino resolves them through `createRequire` at run time; a literal target that is not
installed produces a non-strict warning naming it. A deferred `require` or dynamic `import()`
of a non-JavaScript file (for example a `.woff2` font inside a function or concise arrow body
that is not called at startup) is packed as data instead of being parsed as JavaScript. A
deferred dynamic `import()` gives its target subtree optional reachability, so a missing
dependency reached only through that lazy import warns instead of failing the pack. A
dependency that cannot be resolved inside a function body or catch handler only warns,
matching Node's lazy resolution; top-level missing dependencies still fail the pack.

A bundled non-JavaScript helper file named by a rooted `path.join`/`path.resolve` binding
(for example node-jq's `path.join(__dirname, '..', 'bin', 'jq')`) is carried as data even when
another module spawns it. A filesystem `existsSync` probe of a literal suffix beneath a
module-directory function parameter, such as `@apiscope/collector`'s search for its vendored
`proto/opentelemetry` tree, includes the matching existing ancestor directory. A computed
`require.resolve` inside an installed package that declares platform-specific
`optionalDependencies` matching the pack target includes those packages automatically and
warns non-strictly. `createRequire` aliases through a `module` namespace follow literal
module loads, including statically concatenated sources such as `'u' + 'rl'`.

Use the narrowest include paths that cover the files the app loads. An included file appears
under `/app` at its path relative to the project root. A directory include also packs its other
files and analyzes their imports. To check that a packed CLI is standalone, copy it and its
runtime inputs to a directory outside the build project with no `node_modules`.

If a packed app reports `ENOENT` for a shipped resource at a computed path under `/app`,
remove the `/app/` prefix and pass the remaining path to `--include`.

### App recipes

Pi 1.5.0 and 1.8.0 compute their HTML export directory through
`getExportTemplateDir()`, which the analyzer evaluates across the static import from
`config.js`. The default pack carries the six export template files and vendor scripts
without explicit includes. Run from the npm project where
`@earendil-works/pi-coding-agent` is installed, using a saved `session.jsonl`:

```sh
thinpack pack node_modules/@earendil-works/pi-coding-agent/dist/cli.js -o pi-packed
./pi-packed --export session.jsonl export.html
```

When there is no enclosing project `package.json` or workspace declaration, the nearest
package manifest under `node_modules` is the project root, so package-relative imports
are packed under `/app`.

If an older or modified bundle computes the directory in a way the analyzer cannot prove,
the six files can still be supplied with `--include "$export_dir/template.html"`,
`template.css`, `template.js` and `vendor/{marked,marked-cjk-friendly,highlight}.min.js`.

Node-RED 5.0.10 resolves `@node-red/nodes` and stores
`path.dirname(require.resolve("@node-red/nodes"))` on an object property before scanning that
package root for node `.js`/`.html` pairs and walking its `examples` tree. That assignment records
the dependency package directory as scanned data, so a plain default pack carries the package
tree and a headless HTTP flow starts without `--include`:

```sh
thinpack pack node_modules/node-red/red.js -o node-red
```

If you want to narrow a custom pack, `--include node_modules/@node-red/nodes/core` and
`--include node_modules/@node-red/nodes/examples` cover the default nodes and examples.
If the editor is enabled, also pass `--include node_modules/@node-red/editor-client/templates`.
Those templates are in a separate package; including all of `@node-red/nodes` does not include them.
The editor may load additional assets depending on the configuration.

A JSON Babel config in the project root (`.babelrc`, `.babelrc.json` or
`babel.config.json`) names presets and plugins as packages without importing them. Packing
reads those string names, standardizes them the way Babel does and carries each resolved package
for the project root, so Babel 8.1.0 with `.babelrc` containing
`{ "presets": ["@babel/preset-typescript"] }` works from a plain pack. Babel resolves the name
from the config directory at run time; when that standalone lookup misses, the runtime falls back
to the requiring Babel module's packed `node_modules` tree. The host `.babelrc` and input file stay
on the host file system:

```sh
thinpack pack node_modules/@babel/cli/bin/babel.js -o babel
```
```json
{ "presets": ["@babel/preset-typescript"] }
```
```sh
./babel input.ts
```

A JavaScript Babel config is not read at pack time. Import presets statically from a
`babel.config.mjs` and include the config; this works for Babel 7 or 8:

```js
// babel.config.mjs
import typescript from '@babel/preset-typescript';

export default { presets: [typescript] };
```

```sh
thinpack pack node_modules/@babel/cli/bin/babel.js \
  --include babel.config.mjs -o babel
./babel --no-babelrc --config-file /app/babel.config.mjs input.ts
```

For a JSON config outside the project root, include both the config and the selected preset
directory and pass the packed config path with `--no-babelrc` so Babel reads it from `/app`.

For Marp CLI 4.5.1 HTML output, the default pack follows the same-file loader that reads
`lib/bespoke.js` and `lib/watch.js`, so no `--include` is needed. Marp references `emitter` in a
fallback for `require('events')` that this workflow does not use; `batch` does not declare
`emitter` in its own manifest, so the missing optional branch is a warning and the rest of the
pack succeeds without `--allow-missing`. For file input, use `--no-stdin`:

```sh
thinpack pack node_modules/@marp-team/marp-cli/marp-cli.js -o marp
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

### Workers and optional dependencies

A worker started from a module-relative `new URL('./worker.js', import.meta.url)` is a
static module edge when `Worker` is provably `worker_threads`'s constructor — a named or
destructured import/require binding, or a member of a default or namespace `worker_threads`
import or a `require('worker_threads')` namespace — and `URL` is the named import from
`node:url` (`url` also works) or the untouched global `URL`: the worker and every module it
imports join the payload. The worker must be inside the project root, and options are
followed only when they cannot set `eval: true`. A module that writes the global `URL`
(directly or through `globalThis`) proves nothing, and neither does a local lookalike or a
non-`worker_threads` `Worker`.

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
worker script). A relative literal or rooted path passed to `new threads.Worker('./worker')`
(or a `Worker` named import from `threads`) joins the module graph, following the caller
module's directory as `threads` does at run time. A worker script selected by runtime state,
or built from a path the analyzer cannot evaluate, can leave no static edge to follow;
packing then emits no warning about it. Add it with `--include`; the file lands at the
`/app` path the worker opens.

A dependency's `package.json` loaded through `require` is metadata: a missing file is a
warning, because version checks and feature detection own the failure. The app's own relative
manifests stay required. A missing dependency loaded only inside a conditional branch
(`if`, `?:`, `&&`, `||`, `??`) is likewise a warning: Node only fails if that branch runs,
and a package such as `union` can statically name an optional plugin in an inactive
`if (options.spdy)` branch. A dependency reached outside a conditional branch still fails
the pack unless it is guarded by `try`, declared under `optionalDependencies`, or excluded
with `--allow-missing`. A dependency package that imports a bare package its own manifest does
not declare also warns when that package is missing inside a function body or catch handler,
because Node resolves it lazily only if that code path executes; PM2 6.0.13's `@pm2/blessed`
terminal widget names `pty.js` inside its bootstrap method, and Marp's `batch` names `emitter`
in a catch fallback. A top-level undeclared import still fails because loading the package could
not initialize under Node either.

The optionality of a guarded `require`/`import()` or an `optionalDependencies` entry extends
through the static dependencies it reaches: a missing module there becomes a warning, and the
handled import fails at run time as it does under Node. A file also reached by a required edge
is still required, so its missing dependencies fail the pack.

### Bytecode cache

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
behind `amaro`), so the executable carries JavaScript and links no TypeScript parser unless the
`ts_strip` capability is selected for `module.stripTypeScriptTypes` (a static reference selects it;
dynamic access can request it with `--with ts_strip`). Only
erasable syntax is accepted: `enum`, `namespace`, parameter properties, `import x = require()`,
`export =` and `.tsx` fail at pack time, as they do in Node without
`--experimental-transform-types`. TypeScript under `node_modules` is not stripped either: Node
refuses it with `ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING`, so packing rejects it instead of
building an artifact that behaves differently. TypeScript outside the payload is not stripped at
run time unless a `require.extensions` handler compiles it (for example `ts-node`) or the code
calls `module.stripTypeScriptTypes` explicitly. A declaration
file that a packed module names and that sits beside it joins the payload
as data, so the TypeScript compiler finds its standard library without `--include`.

If your project uses syntax that needs transformation, such as enums, parameter
properties, or JSX in `.tsx` files, run your usual TypeScript build first. Pass
the emitted JavaScript entry point to Thinpack, not
the TypeScript source. For example, if your build emits `dist/cli.js`:

```sh
npm run build
thinpack pack dist/cli.js -o my-cli
```

### Native addons

A Node-API `.node` file resolved by `require` or `import` is packed as data without parsing.
The runtime loads the host file when it exists outside `/app`, or the payload bytes
(staged in a private temporary file for `dlopen`), and bridges Node-API calls onto
QuickJS. No extra flag is needed for a project or dependency `.node` file:

```sh
thinpack pack main.js -o app
```

To embed a `.node` addon explicitly as a `node:sea` asset, pass `--asset addon=addon.node`,
read its bytes with `node:sea.getRawAsset('addon')`, write them to a temporary `.node`
file, and `require` that file. Both symbol-based (`napi_register_module_v1`) and legacy
`napi_module_register` registration are supported. Packing inspects `.node` symbol tables
for ELF/Mach-O/PE: required legacy V8/NAN addons fail with a path-specific diagnostic, and
optional/guarded references warn and are omitted from the payload so `require()` throws a
catchable error and the package can use its fallback. Explicit `--include` entries are
required and follow the same rejection. Legacy V8/NAN addons,
automatic native-library discovery, `napi_get_uv_event_loop` and experimental Node-API
entry points are unsupported; see [Compatibility gaps](gaps.md#native-addons).
Linux ELF, macOS and Windows QuickJS link kits export the canonical `napi_*` and
`node_api_*` symbol list from `crates/thinpack-napi/napi-symbols.txt`
(validated during kit builds). Linux runtime addon loading is exercised with real addons;
macOS and Windows export configuration is build-validated, while native addon execution
there is not verified locally. In a packed executable Jest uses the loader's
`unrs-resolver` JavaScript fallback because the native binding resolves paths against the
host file system, while an unpacked runtime loads the real binding.

## Built-in modules and capabilities

Ambient (every linked runtime): `console`, `process`, `timers`, `buffer`, `url`, plus their hard
dependencies `util` and `querystring`.

On-demand Node.js built-ins: `assert`, `async_hooks`, `child_process`, `cluster`, `constants`,
`crypto`, `dgram`, `diagnostics_channel`, `dns`, `domain`, `events`, `ffi`, `fs`, `http`, `http2`,
`https`, `inspector`, `module`, `net`, `os`, `path`, `perf_hooks`, `punycode`, `readline`, `repl`,
`sea`, `sqlite`, `stream`, `string_decoder`, `test`, `tls`, `tty`, `v8`, `vm`, `worker_threads`,
`zlib`.
Subpaths (`fs/promises`, `stream/web`, `path/posix`, `util/types`, …) ship with their module.
`_http_common` is a compatibility subset of Node.js' private builtin that ships with `http` and
exposes `_checkIsHttpToken` and `_checkInvalidHeaderChar`.

On-demand runtime capabilities (selected by global references or `--with`):

- `fetch`: Node's vendored undici (`fetch`, `Headers`, `Request`, `Response`, `FormData`,
  `WebSocket`).
- `wasm`: `WebAssembly`, backed by a WAMR 2.4.6 shared library embedded in the payload and loaded
  dynamically only when selected (0 bytes added to apps that do not use WebAssembly; unsupported on
  static musl).
- `ts_strip`: runtime SWC type-stripping for `module.stripTypeScriptTypes` (pack-time `.ts`/`.mts`/`.cts`
  stripping requires no runtime SWC).

`http2` and `sqlite` are optional: a package probing for them does not fail the pack. A module
that was not compiled in throws `ERR_UNKNOWN_BUILTIN_MODULE` on `require`, matching Node.

## Architecture

```text
crates/
  thinpack-engine/   engine seam, Tokio event loop, and rquickjs backend (`src/rquickjs/`)
  thinpack-ops/      op dispatch primitives and runtime state
  thinpack-ops-macros/  `#[op2]` proc macro lowering directly to rquickjs
  thinpack-core/     runtime bootstrap, isolate inputs, and shared stdio ops
  thinpack-caps/     capability table (generated from capabilities.toml, engine-free)
  thinpack-resolve/  Node resolution algorithm (over FileSystem, shared by compile and run time)
  thinpack-loader/   CJS and ESM module system
  thinpack-cjs-lexer/  CommonJS static export lexer
  thinpack-ts-strip/ strip-only TypeScript pass (SWC)
  thinpack-analyze/  oxc static analysis: module graph and capability closure
  thinpack-pack/     payload format, compression, and executable trailer
  thinpack-link/     kit manifest, native linker invocation, and registry selection objects
  thinpack-vfs/      virtual file system of an artifact (virtual root /app)
  thinpack-glob/     glob matching shared by fs and path
  thinpack-child/    spawned-process table, stdio pipes and IPC channel shared by child_process and cluster
  thinpack-napi/     Node-API (`.node`) bridge onto QuickJS
  thinpack-wasm/     optional dynamic WAMR 2.4.6 WebAssembly wrapper
  thinpack-js/       proc macro: brotli-compress the embedded JavaScript at build time
  thinpack-node-internals/  vendored Node internals: primordials, errors, inspect, encoding bindings
  thinpack-cli/      the thinpack CLI, links no JS engine
  thinpack-rt/       the thinpack-rt runtime binary
  node/builtins/     consolidated JavaScript-only Node built-ins
  node/<name>/       Node built-ins with Rust code
```

The runtime uses `rquickjs` 0.15 with unmodified QuickJS-NG 0.18 sources (no QuickJS C patches are
carried). WebAssembly is not linked into runtime templates; link kits build WAMR 2.4.6 from pinned
upstream sources with a single host-side `wasm_table_grow` patch
(`scripts/link-kit/wamr/table-grow.patch`). `thinpack-engine` owns the engine seam and its
`rquickjs` implementation (`crates/thinpack-engine/src/rquickjs/`); capability crates declare
engine-neutral `thinpack_engine::Extension` values; `capabilities.toml` is the single source of
module metadata, and `cargo xtask gen` generates the module table and the feature blocks.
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

Thinpack is a QuickJS-based runtime for CLI and developer tools, not a drop-in
Node.js replacement. The [compatibility gaps catalogue](gaps.md) records
implementation-specific differences and their source locations. The main
limits are:

### Runtime and APIs

- QuickJS-NG 0.18 is an interpreter: there is no JIT and no native
  backtrace/source text. Its 16-bit lexical scope id is handled by rewriting
  safe `if`/`else` blocks in over-limit functions as arrow IIFEs; unsafe blocks
  left in a function still hit the limit. `Atomics.waitAsync` is a polling
  compatibility layer, so a wake without a shared-memory value change is not
  observed. `process.versions` exposes Node 26.13.1-compatible metadata, with
  capability-gated fields omitted when the matching builtin is absent.
- There is no full ICU data and no `Temporal`, no inspector protocol, and no
  `EventSource` implementation (`EventSource` is hidden by default and throws
  `ERR_NOT_IMPLEMENTED` when the experimental Node flag is requested).
  `Intl.DateTimeFormat` uses Jiff/IANA time-zone rules for IANA and fixed-offset
  zones, DST, host default time zone and `TZ`, and CLDR 48 English data for
  requested components, `formatToParts`, `resolvedOptions`, hour cycles,
  fractional seconds, date/time styles and `timeZoneName` short/long/offset/generic
  styles. Non-English locales format with English patterns/names while preserving
  the requested locale tag; `calendar`/`numberingSystem` remain `gregory`/`latn`;
  `formatRange`/`formatRangeToParts`, the `dayPeriod` component option and
  historical metazone changes are not implemented. `Intl.DisplayNames` uses
  embedded CLDR 48 English display names and matches Node 26 for `of()`,
  `resolvedOptions()` and its options. Other `Intl` constructors are
  deterministic English approximations with Node's call/`new` rules.
- `fetch`, `WebSocket` and their types are Node's vendored undici; `node:http`
  and undici share the pure-JavaScript HTTP/1.1 parser in
  `node:thinpack/internal/llhttp`. `fetch`/`WebSocket` references select the
  `fetch` capability. `MessageEvent`, `CloseEvent`, `ErrorEvent` and
  `reportError` use the shared event implementation; `Blob`/`File` are present
  with a JS reader. HTTP server timeouts use direct per-request timers instead
  of Node's sampled `connectionsCheckingInterval`.
- `crypto` covers RSA/RSA-PSS, EC (P-256/P-384/P-521/secp256k1, named or
  explicit parameters), Ed25519 and X25519 plus secret keys for HMAC, ciphers
  and HKDF. DSA, DH, Ed448 and X448 keys are rejected; RSA-PSS hash/MGF1/salt
  selection during key generation is unsupported and imported PSS restrictions
  are not enforced during signing; encrypted PKCS#8, PKCS#1 and SEC1 PEM use
  AES-CBC (`aes-128-cbc`, `aes-192-cbc`, `aes-256-cbc`). Streaming
  `Cipheriv`/`Decipheriv` and zlib/Brotli/zstd transforms are implemented, with
  `finishFlush` variations not differentiated.
- `WebAssembly` dynamically loads a WAMR 2.4.6 shared library (upstream sources
  plus a minimal host-side `wasm_table_grow` patch) through the `wasm`
  capability; no WAMR C code is linked into runtime templates. Packed runtimes
  materialize it in a private cache file; static musl binaries cannot load it
  and packing WebAssembly apps for musl reports that limitation. Upstream
  wasm-c-api gaps (host memory grow, imported memories/tables, snapshotted
  imported globals, `v128`/`funcref` call marshalling, generic compile errors,
  no trap stack frames) are documented in `crates/thinpack-wasm/README.md` and
  [Compatibility gaps](gaps.md).
- TLS works over byte-mode `Duplex` transports and Unix sockets on Unix.
  Windows named-pipe/non-socket descriptors are unsupported; rustls sessions
  are represented with Deno's synthetic buffer scheme rather than exposing real
  resumption state; `default`/`system`/`bundled` CA queries share the native
  root store instead of shipping a separate Mozilla bundle.
- Node-API (`.node`) addons load from a host path or the packed payload through
  the QuickJS bridge; both `napi_register_module_v1` and
  `napi_module_register` registration are supported. Linux runtime loading is
  verified with real addons (including `better-sqlite3`, `@swc/core`,
  `unrs-resolver` and prebuilt `usb` addons); macOS and Windows link kits export
  the same canonical symbol list but addon execution there has not been
  verified locally. Legacy V8/NAN addons, automatic native-library discovery,
  `napi_get_uv_event_loop`, experimental N-API entry points and static-musl
  `dlopen` are unsupported; Node-API async contexts/callback scopes are not
  wired to `async_hooks`, and `napi_fatal_exception` surfaces as a pending
  exception on the next callback. A packed Jest run uses the loader's
  pure-JavaScript `unrs-resolver` fallback because the native binding resolves
  paths on the host file system rather than the virtual `/app` tree.
- Unix `process` signals are delivered as Node's `(signal, number)` events;
  Windows has no console control handler, so signal listeners are not invoked
  by OS signals. `process.memoryUsage()` and `v8.getHeapStatistics()` expose
  QuickJS heap data and tracked ArrayBuffer/SharedArrayBuffer storage, with
  `heap_size_limit` derived from the configured memory limit or machine memory.
  `domain` propagates timer/promise contexts but not EventEmitter domain
  interception or `uncaughtExceptionCaptureCallback`. `async_hooks` destroy
  drain can keep the process alive one extra turn. `dgram` cluster UDP handles
  are not shared and Windows `bind({ fd })` reports `ENOTSUP`.

### Packaging, modules, and processes

- The analyzer does not execute ESM loader hooks; it determines formats from
  extensions, package scope and syntax on disk, so hook-added modules must be
  included with `pack --include`. At runtime `module.register` hooks run in
  their own loader isolate, `module.registerHooks` stays synchronous on the app
  isolate, and `require()` does not use asynchronous hooks.
- Runtime `require` hooks and custom module-path monkey-patching are not
  supported: Thinpack resolves modules with Node's standard algorithm over the
  project tree and payload and does not replay `Module._resolveFilename`,
  `Module.wrap`, or `module.paths` mutations. Packages injecting extra lookup
  paths (such as `requizzle` in JSDoc 4.0.5) fail to pack or run.
- `/app/**` comes from the payload: `fs` reads it, writes return `EROFS`, and
  modules under it are the bundled ones; anything outside `/app` goes to the
  host file system, including modules computed at run time.
- The payload is rooted at the detected project root: the entry's workspace root
  when its `workspaces`/`pnpm-workspace.yaml` patterns include the entry's
  package, otherwise the nearest non-`node_modules` `package.json` (or an
  installed package's own manifest), unless `--root <path>` overrides it. A
  required dependency resolved above that root fails the pack with a
  diagnostic suggesting `--root`; an optional one is omitted with a warning.
  `--root` must be a directory containing the entry, and automatic workspace
  detection never climbs past the nearest workspace declaration that does not
  include the package.
- Resolution is lexical (Node's `--preserve-symlinks` semantics): the payload
  records the path a symlink names, so linked package lookups and
  `require.resolve` see the link location. Run Node with `--preserve-symlinks`
  when comparing a pnpm/workspace layout. Legacy `pkg.assets` /
  `@yao-pkg/pkg` asset globs are honored relative to the declaring package root;
  other legacy pkg fields (such as `pkg.scripts`) are not interpreted. Assets
  that are not statically traceable (including `||`/`??` fallbacks rooted at
  `__dirname`) or declared by `pkg.assets` can still be added with
  `--include`/`--asset`.
- Cross-target packing (`--target`) requires a compatible target link kit; `run` and
  `warm-cache` are host-only, and target-specific native addons or optional dependencies
  must already be present in the host project tree.
- The artifact's `process.argv` is `[execPath, entryPath, ...args]`, matching
  Node's `[execPath, scriptPath, ...args]` shape. Arguments go to the app except
  when the first one (or the one after a leading `--`) names an existing
  JavaScript file: a payload `/app/...` script is executed as the main module,
  extensionless paths resolve through `.js`/`.json`/`.node` like Node, and a
  self-spawn through `process.execPath` also accepts a host script path (so
  commander external subcommands and wrapper launchers dispatch to their
  script). Node CLI options (`--require`, `--import`, `--loader`) are still not
  runtime flags, and a nested self-execution through `process.execPath` carrying
  them fails fast ([Compatibility gaps](gaps.md#child-processes)).
- `child_process` and worker gaps are documented in
  [Compatibility gaps](gaps.md#child-processes): Windows extra stdio slots and
  loopback IPC do not interoperate with native Node peers, advanced IPC uses
  the QuickJS serializer and interoperates only between Thinpack processes,
  handle passing is unsupported, packed executables do not interpret Node CLI
  flags, packed workers resolve relative filenames against the host cwd, and
  eval workers parse module syntax without `type` as CommonJS. Payload
  executables referenced directly by absolute `/app/...` path are staged to a
  private temporary tree before spawning, existing payload file arguments and
  ancestor `package.json` manifests are staged alongside them at matching
  relative paths, and payload files report executable mode bits so launchers
  skip `chmod` on the read-only mount; shell command lines are not rewritten.
- `require.extensions` handlers are invoked for required files (a custom handler
  replaces the default compile/parse path); `require.main`, `process.mainModule`
  and `require.cache` are available. `require.cache` contains only file modules,
  as in Node.

### Tooling

- `node:test` supports registration, hooks, subtests, mock trackers including
  timers, test-context assertions/snapshots, `run()`/`TestsStream` and the
  `tap`/`spec`/`dot` reporters, but not the `--test` CLI, per-file child
  isolation, name/tag filters, watch mode, coverage thresholds, global
  setup/teardown, rerun failures or `junit`/`lcov`/`v8-serializer` reporters.
  `run()` executes files in-process and caches ESM imports, and `t.assert.ok`
  omits the source-expression line because QuickJS error stacks lack source
  text.
- `repl.start()` provides an interactive readline loop and core dot-commands,
  custom commands, multiline input, prompts and `replMode`, but not tab
  completion, top-level `await`, history persistence, `.save`/`.load`, editor
  mode, stack filtering or syntax highlighting.
- `vm.createContext` copies sandbox descriptors and synchronizes at
  `runInContext`/`compileFunction` boundaries rather than proxying live
  property access; `vm.Module` is absent so `importModuleDynamically` callbacks
  receive namespace-like objects, are keyed by compilation filename, and
  `vm.Script` cached data remains stubbed (while `vm.compileFunction` supports
  QuickJS bytecode cached data).
- The compatibility suite ports Node.js tests unchanged and records known skips
  in `tests/node/config.toml`; see [Compatibility gaps](gaps.md) for per-module
  details and source locations.
