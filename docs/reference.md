# Usage and runtime reference

[English README](../README.md) · [简体中文 README](../README.zh-CN.md) · [Benchmarks](benchmarks.md)

## Downloads and runtime choices

The installer fetches the [latest published release](https://github.com/thinpack-js/thinpack.js/releases/latest), not a build of `main`. Check the release assets for your OS, architecture, and backend. Archives can be checked against `SHA256SUMS`. Unpacked distributions are placed under `${XDG_DATA_HOME:-~/.local/share}/thinpack/dist-<sha256>` and only the `thinpack` executable is symlinked into `~/.local/bin/thinpack`. Set `THINPACK_INSTALL_DIR` to change the command symlink directory, `THINPACK_DATA_DIR` to change the unpacked distribution directory, or `THINPACK_VERSION` to pin a published release.

`thinpack-release.toml` lists each archive's backend, target, and minimum glibc version where applicable. The installer uses it to choose a compatible archive.

Releases use QuickJS-NG through rquickjs. For releases that contain matching archives, **Static Linux:** `THINPACK_STATIC=1` selects the musl archive for older Linux distributions. Its resolver reads `/etc/hosts` and `/etc/resolv.conf`; no NSS or mDNS.

Each distribution includes a [link kit](link-kit.md) for its target and engine.
`thinpack pack hello.js -o hello` analyzes the app, links the runtime with the required
built-ins and embeds the app's sources and assets. On Linux, the shell installer, npm
launcher (`npx thinpack`), and Homebrew formula (`brew install thinpack-js/tap/thinpack`)
prefer the GNU distribution when the host glibc is `>= 2.36` and fall back to static
musl on older glibc or non-glibc hosts. Static musl builds cannot `dlopen` shared
libraries and ship only GNU `ld`, so they do not support cross-platform packing
(`--target`) or Node-API (`.node`) native addons (WebAssembly is supported via
statically linked `libiwasm.a`).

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
| `pack [entry] [-o <out>]` | analyze the module graph and write a single-file artifact; `<entry>` may be a file, a package directory (such as `.`), or omitted when configured in `thinpack.json` / `package.json#thinpack`; `-o` creates missing parent directories automatically |
| `run [options] <entry> [args...]` | run `<entry>` using a cached shared dev runtime (all kit-supported capabilities) so edit-run loops skip relinking; place Thinpack flags before `<entry>` and pass script arguments directly after `<entry>` (an explicit `--` right after `<entry>` is stripped) |
| `--exact-capabilities` | (`run`) link and run with only the entry's exact derived capability closure instead of the shared dev runtime (also implied when `--without` is passed) |
| `cache <dir\|info\|prune\|clean>` | print the cache root (`dir`), show per-bucket disk usage (`info` / `status`), prune stale templates, LRU-cap current-version templates (`--max-templates`, `--max-template-mb`), prune older fetched kits, and LRU-trim `.qbc` bytecode (`--max-bytecode-mb`) (`prune`), or delete cache buckets (`clean [--templates] [--bytecode] [--wasm] [--kits] [--launcher] [--all]`) |
| `target <list\|add\|remove>` | list supported targets and installation status (`list`), download and verify a standalone link kit into the cache (`add <target> [--offline]`), or remove a cached target kit (`remove <target>`) |
| `warm-cache <packed-executable>` | pre-compile the artifact's CJS and ESM modules into the opt-in on-disk `.qbc` bytecode cache (when packed with `--bytecode-cache` or when `THINPACK_BC_CACHE_DIR` is set) without running app code |
| `templates` | list cached linked runtimes with sizes and capability summaries |
| `capabilities` | list the module names accepted by this CLI |
| `--root <path>` | set the project root explicitly; it must be a directory containing the entry |
| `--config <path>` `--no-config` | load an explicit `thinpack.json` or `package.json` configuration, or ignore project configuration files |
| `--target <triple\|alias>` | (`pack`) pack for another supported target using a canonical triple or short alias (`linux-x64`, `darwin-arm64`, `windows-x64`, …); automatically downloads a missing standalone kit unless `--offline` or `--link-kit` is passed |
| `--link-kit <path>` | (`pack`) use an explicit target link kit directory |
| `--offline` | (`pack`, `target add`) refuse automatic network downloads of missing link kits (also `THINPACK_OFFLINE=1`) |
| `--full` | (`pack`) skip static capability pruning and pack all capabilities supported by the target kit (~8.8 MiB runtime; shares the cached dev runtime template with `thinpack run` for zero `run`/`pack` divergence; `--without` still applies) |
| `--asset <key>=<path>` | (`pack`) embed a `node:sea` asset and opt into `isSea()` |
| `--include <path\|glob>` | (`pack`) pack extra files, directories, or glob patterns (for example `assets/**/*.json`) relative to the project root; matched JavaScript files are analyzed too |
| `--with <module>` `--without <module>` | override the derived capability set (comma-separated or repeated). `--without` enforces dependency invariants: ambient modules cannot be removed, and removing a dependency of another included module fails naming all transitive dependents. |
| `--allow-missing <package>` | (`pack`, `run`) allow a missing package (turns it into a warning); use only for dependencies an inactive feature branch loads |
| `--conditions <name>` `-C <name>` | add custom `exports`/`imports` conditions, like Node's `--conditions`; the payload records them for runtime resolution |
| `--compression <fast\|balanced\|max>` | (`pack`) compress the app payload. `balanced` is the default. `fast` favors packing speed and `max` compresses the whole payload with solid Brotli for size (and disables pack-time bytecode precompilation unless `--precompile` is also passed). |
| `--precompile` `--no-precompile` | (`pack`) embed or skip pack-time precompiled QuickJS-NG bytecode (CJS and ESM) in the payload for zero-disk-write warm startup; enabled by default for `fast`/`balanced`, off by default for `--compression max`. Precompiled bytecode strips function source text (`JS_WRITE_OBJ_STRIP_SOURCE`) while keeping exact stack line/column locations; pass `--no-precompile` if code relies on `fn.toString()` reflection |
| `--bytecode-cache` `--no-bytecode-cache` | (`pack`) opt into or disable the end-user on-disk `.qbc` bytecode cache for the packed executable; defaults to **off** (`bytecode_cache: false` in the payload manifest) so packed executables write zero files to `$HOME/.cache/thinpack/bytecode/` by default |
| `--strict` | a `require`/`import` that cannot be statically evaluated is an error; missing optional dependencies only warn |
| `--list-capabilities` | (`pack`) print the derived capability provenance table (`module`, `builtins`, `required by`) and exit |

### Project configuration (`thinpack.json` and `package.json#thinpack`)

`pack` and `run` automatically discover project configuration unless `--no-config` is passed.
When `--config <path>` is given, that file is loaded directly (`package.json` reads its `"thinpack"`
object). Otherwise Thinpack checks candidate directories (explicit `--root`, entry ancestors up to
the working directory, nearest non-`node_modules` `package.json`, and project root), preferring
`thinpack.json` over `package.json`'s `"thinpack"` field in each directory.

```json
{
  "entry": "dist/cli.js",
  "output": "build/my-cli",
  "root": ".",
  "compression": "balanced",
  "strict": true,
  "full": false,
  "conditions": ["production"],
  "with": ["fs"],
  "without": ["http2"],
  "allowMissing": ["optional-peer"],
  "include": ["assets/**/*.json"],
  "assets": { "template": "data/template.html" },
  "bytecodeCache": false,
  "precompile": true
}
```

Unknown fields are rejected. Relative paths in config are resolved against the directory containing
the config file. CLI flags always take precedence:

- Scalar CLI flags (`<entry>`, `-o`, `--root`, `--compression`, `--strict`, `--full`,
  `--bytecode-cache`, `--no-bytecode-cache`, `--precompile`, `--no-precompile`) override config
  values.
- List and map fields (`conditions`, `allowMissing`, `include`, `assets`) merge with CLI flags;
  duplicate `--asset` keys on the CLI replace the config entry.
- CLI `--without` cancels matching entries from config `with`, and CLI `--with` cancels matching
  entries from config `without`.

Passing a directory as `<entry>` (such as `thinpack pack .`) resolves the entry file in order:

1. `<dir>/thinpack.json` `"entry"` (unless `--no-config`)
2. `<dir>/package.json` `"thinpack".entry` (unless `--no-config`)
3. `<dir>/package.json` `"bin"` (string or single-key object; a multi-key object fails listing all
   available bins)
4. `<dir>/package.json` `"main"`

### Fast development loop (`thinpack run`)

By default, `thinpack run` links and caches one shared dev runtime containing all capabilities
supported by the host kit (or reuses a sibling `thinpack-rt` binary in local Cargo dev builds), so
adding or removing imports while iterating does not trigger a relink. Pass `--exact-capabilities`
(or `--without`) to link and test against the entry's exact derived capability closure instead.
Place Thinpack options before `<entry>`; every argument after `<entry>` — including flags like
`--help`, `--strict`, or `--config` — forwards verbatim to your script.

An ordinary packed app is not a Node single-executable application: `node:sea.isSea()`
returns `false`, and `getAsset`/`getRawAsset`/`getAssetAsBlob`/`getAssetKeys` throw
`ERR_NOT_IN_SINGLE_EXECUTABLE_APPLICATION` like Node outside SEA. Passing at least one
`--asset` (or config `"assets"`) embeds an asset blob and makes `isSea()` return `true` for those APIs.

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
`--include` paths/globs, and discovered directory scans stay confined to it.

The installed target kit (`link-kit/`) and host linker tool (`host/`) sit beside the CLI
executable and determine the engine. Thinpack follows installer symlinks to find them. The
CLI checks the kit's version, target and runtime API, and reuses a runtime linked for the
same kit ID and capability set across all platforms (Linux, macOS, and Windows). The packed
runtime verifies the payload's version, backend and capability-set hash at startup.

### Cache layout and management

Cache root precedence is `THINPACK_CACHE`, then `$XDG_CACHE_HOME/thinpack`, then
`%LOCALAPPDATA%\thinpack\cache` (Windows) or `~/.cache/thinpack` (Unix). Five buckets live under
that root:

- `link-kits/<kit-id>/<caps-hash>/`: cached linked runtime templates and `meta.json` (LRU-capped automatically after new links and by `thinpack cache prune`; defaults to `16` templates via `THINPACK_TEMPLATE_CACHE_MAX_ENTRIES` and `128` MiB via `THINPACK_TEMPLATE_CACHE_MAX_MB`; set either env var to `0` to disable that limit)
- `bytecode/`: opt-in QuickJS `.qbc` compiled bytecode files for CJS and ESM modules (disabled by default; populated only for `--bytecode-cache` executables or `THINPACK_BC_CACHE_DIR`, LRU-capped at `THINPACK_BC_CACHE_MAX_MB`, default `64` MiB)
- `wasm/`: legacy/dev-override bucket for materialized dynamic WAMR shared libraries (link-kit builds statically link `libiwasm.a` and never write here)
- `kits/<version>/<triple>/`: downloaded standalone cross-compilation link kits
- `launcher/`: release distributions cached by the `npm`/`npx` launcher

Use `thinpack cache dir`, `thinpack cache info`, `thinpack cache prune [--max-templates <n>] [--max-template-mb <mb>] [--max-bytecode-mb <mb>]`
(removes templates from older versions/inactive kits, LRU-evicts current-version templates down to
the entry/byte caps, removes fetched kits from older Thinpack versions, and LRU-trims `.qbc` files
to `THINPACK_BC_CACHE_MAX_MB`), and `thinpack cache clean` (`--templates`, `--bytecode`, `--wasm`,
`--kits`, `--launcher`, or `--all`) to inspect and reclaim disk space.

## Cross-compiling

`thinpack pack --target <triple|alias>` builds an executable for another supported target. The
host CLI uses its bundled `host/bin/lld` (or `host/bin/lld.exe` on Windows) to link precompiled
native runtime objects/archives from a target kit (`lld --gc-sections --icf=safe` on Linux GNU,
finishing cold links in milliseconds at ~70–90 MiB RSS with no pack-time LTO); it never executes
target binaries.

| Canonical target triple | Accepted aliases |
| --- | --- |
| `x86_64-unknown-linux-gnu` | `linux-x64` |
| `aarch64-unknown-linux-gnu` | `linux-arm64` |
| `x86_64-unknown-linux-musl` | `linux-x64-musl` |
| `aarch64-unknown-linux-musl` | `linux-arm64-musl` |
| `x86_64-apple-darwin` | `darwin-x64`, `macos-x64` |
| `aarch64-apple-darwin` | `darwin-arm64`, `macos-arm64` |
| `x86_64-pc-windows-gnullvm` | `windows-x64` |

`x86_64-pc-windows-msvc` is intentionally rejected rather than aliased: Windows link kits target
LLVM-MinGW + UCRT (`x86_64-pc-windows-gnullvm` / `windows-x64`), not the MSVC C++ ABI (important
for native addon compatibility). Windows ARM64 (`windows-arm64`, `aarch64-pc-windows-*`) is not
supported yet.

```sh
# Auto-downloads and SHA-256 verifies the standalone Darwin arm64 link kit on first use:
thinpack pack app.js --target darwin-arm64 -o app-macos

# Or manage cached target kits explicitly:
thinpack target list
thinpack target add windows-x64
thinpack target remove windows-x64

# Or supply a local kit directory offline:
thinpack pack app.js --target darwin-arm64 --link-kit /path/to/link-kit --offline -o app-macos
```

Link-kit lookup order for a cross-pack target is:

1. Explicit `--link-kit <dir>` (when `--target` is omitted, `--link-kit` infers the target from `kit.json`).
2. Bundled `<exe-dir>/link-kits/<triple>/` (or adjacent `<exe-dir>/link-kit/` if its `kit.json` matches).
3. Cached standalone kit at `<cache>/kits/<version>/<triple>/`.
4. Automatic download of `thinpack-link-kit-<version>-<triple>.tar.gz` verified against
   `SHA256SUMS` from GitHub Releases (or `THINPACK_BASE_URL`, which supports `https://`, `http://`,
   and `file://` mirrors), unless `--offline` or `THINPACK_OFFLINE=1` is set.

Linked target runtimes are cached by `(kit ID, capability set)` on **every target including macOS**:
on repeat macOS packs (native or cross-packed), Thinpack skips `lld`, injects the payload into a
`__THINPACK,__thinpack` Mach-O segment, and writes a SHA-256 ad-hoc `LC_CODE_SIGNATURE` in pure
Rust.

The bundled host LLD supports the GNU, Darwin, and COFF link formats, so a Linux GNU host
distribution that ships `host/bin/lld` can cross-pack every target kit. Static musl
distributions ship only the static `host/bin/ld` linker: they link musl apps natively and
cannot cross-pack. On hosts with `host/bin/lld`, musl kits use their GNU-compatible link
arguments with that host LLD (GNU flavor); on a native musl host they use `host/bin/ld`.
Only `pack` accepts `--target`, `--link-kit`, and `--offline`; `run` and `warm-cache` resolve host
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

Use the narrowest include paths or glob patterns (for example `--include "assets/**/*.json"`)
that cover the files the app loads. An included file appears under `/__thinpack__` at its path
relative to the project root. A directory include also packs its other files and analyzes their
imports. `--include` symlinks escaping the project root are rejected (whereas module resolution
canonicalizes package/monorepo symlinks and preserves virtual symlinks in `/__thinpack__`), and
glob expansion skips `.git` and (unless explicitly referenced) `node_modules`. To check that a packed CLI is standalone, copy it
and its runtime inputs to a directory outside the build project with no `node_modules`.

If a packed app reports `ENOENT` for a shipped resource at a computed path under `/__thinpack__`,
remove the `/__thinpack__/` prefix and pass the remaining path to `--include`.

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
are packed under `/__thinpack__`.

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
./babel --no-babelrc --config-file /__thinpack__/babel.config.mjs input.ts
```

For a JSON config outside the project root, include both the config and the selected preset
directory and pass the packed config path with `--no-babelrc` so Babel reads it from `/__thinpack__`.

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
`dist/worker.js`, and an offline install links dependencies. jest-worker's `path().resolve(__dirname, './threadChild.js')` follows the same rule. A capability
that merely pulls `worker_threads` into the closure does not arm it.

A zero-argument same-file class method called as `new Worker(this.getWorkerPath())` is
followed when its return expression is `new URL` over a template built from
`import.meta.url`, `path.dirname`/`path.extname`, and stable literal bindings (npkill's
worker script). A relative literal or rooted path passed to `new threads.Worker('./worker')`
(or a `Worker` named import from `threads`) joins the module graph, following the caller
module's directory as `threads` does at run time. A worker script selected by runtime state,
or built from a path the analyzer cannot evaluate, can leave no static edge to follow;
packing then emits no warning about it. Add it with `--include`; the file lands at the
`/__thinpack__` path the worker opens.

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

### Bytecode precompilation and opt-in disk cache

By default, packed executables start warm with **zero disk writes**:

- **Pack-time bytecode precompilation (`--precompile` / `--no-precompile`, config `"precompile"`):**
  Enabled by default for `--compression fast` and `--compression balanced`; disabled by default for
  `--compression max` (to minimize binary size). `thinpack pack` precompiles both CommonJS scripts
  and ES modules into QuickJS-NG bytecode with function source text stripped
  (`JS_WRITE_OBJ_STRIP_SOURCE`, preserving function names and exact stack line/column locations)
  and embeds the bytecode slices directly inside the payload (format-v8 manifest, template API
  level 4), eliminating cold-start JS parsing without writing any files to disk. Built-in runtime
  scripts and modules are also precompiled at build time into the runtime binary (`thinpack-js`).
  Pass `--no-precompile` (or `"precompile": false`) if application code relies on
  `Function.prototype.toString()` source reflection. Huge generated functions near QuickJS's 16-bit
  lexical-scope limit, ES modules with static import attributes, JSON/non-UTF-8 files, and
  unparseable optional files fall back cleanly to source.
- **Opt-in on-disk `.qbc` bytecode cache (`--bytecode-cache` / `--no-bytecode-cache`, config
  `"bytecodeCache"`):** Defaults to **off** (`bytecode_cache: false` in the format-v8 manifest), so
  packed executables write zero files to `$HOME/.cache/thinpack/bytecode/` unless explicitly
  enabled. Pass `--bytecode-cache` (or `"bytecodeCache": true`) to opt an artifact into on-disk
  caching under `<cache-root>/bytecode` (useful when combining `--compression max` with disk
  caching), or set `THINPACK_BC_CACHE_DIR` at run time; set `THINPACK_NO_BC_CACHE=1` (any value
  other than empty, `0`, `false`, `no`, or `off`) to force-disable disk caching. The disk cache
  stores both CommonJS scripts and ES modules under versioned SipHash-2-4-128 keys
  (`thinpack-qbc-v2`: Thinpack version, QuickJS-NG version, QuickJS bytecode format version, OS,
  architecture, pointer width, endianness, script-vs-module kind, specifier, and source), with an
  automatic LRU size cap (`THINPACK_BC_CACHE_MAX_MB`, default `64` MiB, pruned periodically on
  writes and via `thinpack cache prune`).

`thinpack warm-cache <packed-executable>` pre-compiles both CommonJS and ES modules in the payload
into the on-disk `.qbc` cache at deploy time without running app code (active when the artifact was
packed with `--bytecode-cache` or when `THINPACK_BC_CACHE_DIR` is set). It looks for a linked
runtime that matches the artifact's Thinpack version, backend and exact capability-set hash. On a
cache miss it links one with the installed kit, which must match the artifact's backend and the
current target.

### Module format

Entry and dependency formats follow Node.js: `.mjs` is an ES module, `.cjs` is CommonJS, and a
`.js` file is CommonJS unless the nearest `package.json` declares `"type": "module"`. A `.js`
file in a package without a `type` that contains ESM syntax is detected silently as an ES module
at pack time, and the detected format is recorded in the payload so the loader agrees. If the
package explicitly declares `"type": "commonjs"`, the file still fails at pack time: the error
names the file and both remedies — rename it to `.mjs` or add `"type": "module"` — and the mirror
case points at `.cjs` and at removing the declaration. `.cjs` and `.mjs` fix their format by
extension and keep the parser's own diagnostic. The runtime keeps the same check for modules that
reach it another way.

Both `thinpack run` and `thinpack pack` support **Node.js-style strip-only TypeScript** for
`.ts`, `.mts`, and `.cts` modules via OXC (`thinpack-ts-strip`), erasing type syntax in place
while preserving line numbers:

- `thinpack pack` strips `.ts`/`.mts`/`.cts` modules into JavaScript at pack time before writing
  the payload (so packed executables do not need the `ts_strip` runtime capability unless user
  code calls `node:module.stripTypeScriptTypes` or dynamically loads unstripped host `.ts` files).
- Only erasable TypeScript syntax is accepted. Transform-only constructs (`enum`, runtime
  `namespace`, constructor parameter properties, legacy decorators), `.tsx`/`.jsx`,
  `tsconfig.json` `paths`/`baseUrl`, `NodeNext` `.js` → `.ts` extension remapping, extensionless
  `.ts` imports, and TypeScript modules under `node_modules`
  (`ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING`) are rejected with actionable diagnostics.
- Use explicit on-disk `.ts`/`.mts`/`.cts` import extensions for strip-only projects, or
  pre-compile with `tsc`, `esbuild`, or `tsdown` and pack the emitted JavaScript entry:

```sh
npm run build
thinpack pack dist/cli.js -o my-cli
```

A `.d.ts` declaration file that a packed JavaScript tool names and that sits beside it (such as
the TypeScript compiler's bundled standard library declarations) still joins the payload byte-for-byte
as data when referenced. `node:module.stripTypeScriptTypes` is exposed when the optional
`ts_strip` capability is linked (static reference or `--with ts_strip`).

### Native addons

A Node-API `.node` file resolved by `require` or `import` is packed as data without parsing.
The runtime loads the host file when it exists outside `/__thinpack__`, or the payload bytes
(staged in a private temporary file for `dlopen`), and bridges Node-API calls onto
QuickJS. No extra flag is needed for a project or dependency `.node` file:

```sh
thinpack pack main.js -o app
```

To embed a `.node` addon explicitly as a `node:sea` asset, pass `--asset addon=addon.node`
(and `--with napi` if no `.node` file, `process.dlopen`, or addon loader package is statically
referenced), read its bytes with `node:sea.getRawAsset('addon')`, write them to a temporary `.node`
file, and `require` that file. Both symbol-based (`napi_register_module_v1`) and legacy
`napi_module_register` registration are supported. Packing inspects `.node` symbol tables
for ELF/Mach-O/PE: required legacy V8/NAN addons fail with a path-specific diagnostic, and
optional/guarded references warn and are omitted from the payload so `require()` throws a
catchable error and the package can use its fallback. Explicit `--include` entries are
required and follow the same rejection. Legacy V8/NAN addons,
automatic native-library discovery, `napi_get_uv_event_loop` and experimental Node-API
entry points are unsupported; see [Compatibility gaps](gaps.md#native-addons).
Node-API support is capability-gated behind `[modules.napi]`: unless `.node` files,
`process.dlopen`, dynamic addon loader packages (`node-gyp-build`, `node-pre-gyp`,
`@mapbox/node-pre-gyp`, `bindings`, `require-addon`, `prebuild-install`), or `--with napi`
select `napi`, **zero** dynamic `napi_*` / `node_api_*` symbols are exported by the packed
executable. When `napi` is selected, `thinpack-link` exports the canonical symbol list from
`crates/thinpack-napi/napi-symbols.txt` on Linux GNU ELF, macOS, and Windows PE (validated
during kit builds). Static musl cannot `dlopen` shared libraries and does not support `.node`
addons. Linux runtime addon loading is exercised with real addons; macOS and Windows export
configuration is build-validated, while native addon execution there is not verified locally.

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

On-demand runtime capabilities (selected by global references, static analysis, or `--with`):

- `encoding`: legacy WHATWG encodings (CJK, ISO-2022-JP, single-byte tables) backed by
  `encoding_rs`, selected by the analyzer when non-UTF/non-latin1 `TextDecoder` labels are
  referenced (UTF-8, UTF-16LE, UTF-16BE, and `windows-1252`/`latin1` stay built in).
- `fetch`: `crates/node/fetch` (`thinpack-node-fetch`) — native Rust pooled async HTTP/1.1 +
  `tokio-rustls` client with native root certs + `NODE_EXTRA_CA_CERTS`, streaming
  `gzip`/`deflate`/`deflate-raw`/`br` decompression, redirects, env proxy, `AbortSignal`, optional
  lazy `node:http2` fallback, and a thin WHATWG Fetch JS veneer (`fetch`, `Headers`, `Request`,
  `Response`, `FormData`, and `--experimental-eventsource` `EventSource`). Does not pull in `http`,
  `net`, `tls`, `zlib`, `async_hooks`, or `diagnostics_channel`.
- `websocket`: standalone RFC 6455 + WHATWG `WebSocket` client
  (`crates/node/builtins/src/websocket/websocket.js`) over `node:net`, `node:tls`, and `node:crypto`
  (with optional `permessage-deflate` via `node:zlib`), split out from `fetch` into
  `[modules.websocket]` so `fetch`-only apps do not link `WebSocket` or `net`/`tls`/`crypto`.
- `intl`: optional ECMA-402 `Intl` capability (`crates/node/intl`, `thinpack-node-intl`) backed by
  embedded CLDR 48.0 tables and Jiff IANA time-zone rules, selected when `Intl` is referenced or
  locale-sensitive prototype methods (`toLocaleString`, `toLocaleDateString`, `toLocaleTimeString`,
  `localeCompare`) are called with arguments (or `--with intl`). Uses honest ECMA-402 locale
  resolution (`supportedLocalesOf` and `resolvedOptions().locale` report supported English/CLDR
  locales rather than echoing unsupported non-English tags).
- `napi`: optional Node-API (`.node`) native addon host bridge (`[modules.napi]`), selected when
  `.node` files, `process.dlopen`, or addon loader packages are referenced (or `--with napi`).
  Exports zero dynamic `napi_*` / `node_api_*` symbols unless selected.
- `wasm`: `WebAssembly`, statically linked from WAMR 2.4.6 (`inputs/libiwasm.a`) in link-kit builds
  only when `WebAssembly` is referenced or `--with wasm` is passed — dead-code eliminated to 0 bytes
  otherwise, with no runtime `.so`/`.dylib`/`.dll` extraction (works on static musl and `noexec`
  mounts). Supports host `Memory.grow()`, imported `Memory`, host `Table.grow()`, and trap stack
  frames.
- `ts_strip`: optional runtime OXC strip-only pass powering `node:module.stripTypeScriptTypes` and
  runtime loading of unstripped host `.ts`/`.mts`/`.cts` files (linked when referenced, for
  `thinpack run` / `--full`, or via `--with ts_strip`; packed `.ts`/`.mts`/`.cts` modules are
  already stripped at pack time so they do not require `ts_strip` at runtime).

`http2` and `sqlite` are optional: a package probing for them does not fail the pack. A module
that was not compiled in throws `ERR_UNKNOWN_BUILTIN_MODULE` on `require`, matching Node.

### `process.versions`

`process.versions` is lazily populated and strictly capability-gated (unlinked entries are absent
from `Object.keys`, `in`, `Object.hasOwn`, object spread, and `process.report.getReport()`):

- **Always present (3 identity markers):** `node` (`26.13.1`), `thinpack` (current Thinpack release
  version), `modules` (`147`).
- **Capability-gated (14 fields — present only when linked):** `amaro` (`ts_strip`), `ares`
  (`dns`), `brotli` / `zlib` / `zstd` (`zlib`), `libffi` (`ffi`), `llhttp` (`http` compatibility
  marker), `napi` (`napi`), `ncrypto` / `openssl` (`crypto`), `nghttp2` (`http2`), `sqlite`
  (`sqlite`), `undici` (`fetch` compatibility marker), `v8` (`v8`).
- **Omitted absent subsystems (15):** `uv` (no libuv; `process.features.uv` is `false`), `icu`,
  `cldr`, `tz`, `unicode`, `uvwasi`, `nghttp3`, `ngtcp2`, `acorn`, `ada`, `lief`, `merve`,
  `nbytes`, `simdjson`, `simdutf`.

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
  thinpack-ts-strip/ strip-only TypeScript pass (OXC, matching amaro semantics)
  thinpack-analyze/  oxc static analysis: module graph and capability closure
  thinpack-pack/     payload format (v8, template API 4: symlinks & precompiled bytecode), compression, trailer, and Mach-O injection/ad-hoc signing
  thinpack-link/     kit manifest, native linker invocation, standalone kit fetcher, and registry objects
  thinpack-vfs/      virtual file system of an artifact (virtual root /__thinpack__, with VFS symlinks)
  thinpack-secure-fs/  private cache and staging directory validation
  thinpack-blocklist/  IP BlockList shared layer for net and dgram
  thinpack-glob/     glob matching shared by fs and path
  thinpack-child/    spawned-process table, stdio pipes and IPC channel shared by child_process and cluster
  thinpack-napi/     capability-gated Node-API (`.node`) bridge onto QuickJS
  thinpack-wasm/     WAMR 2.4.6 WebAssembly wrapper (static `libiwasm.a` in link kits; dynamic dev fallback)
  thinpack-js/       proc macro: minify, precompile QuickJS-NG bytecode, and brotli-compress embedded JavaScript at build time
  thinpack-node-internals/  vendored Node internals: primordials, errors, inspect, encoding bindings
  thinpack-cli/      the thinpack CLI (links rquickjs for pack-time bytecode precompilation)
  thinpack-rt/       the thinpack-rt runtime binary
  node/builtins/     consolidated JS Node built-ins plus streaming Rust HTTP/1.1 parser & standalone WebSocket
  node/fetch/        native Rust HTTP/1.1 + rustls WHATWG fetch client (`thinpack-node-fetch`)
  node/intl/         optional ECMA-402 Intl capability (`thinpack-node-intl`)
  node/x509/         shared X.509 certificate parser used by crypto and tls
  node/<name>/       other Node built-ins with Rust code
```

The runtime uses `rquickjs` 0.15 with unmodified QuickJS-NG 0.18 sources (no QuickJS C patches are
carried). Link kits build WAMR 2.4.6 from pinned upstream sources as a static archive
(`inputs/libiwasm.a`, `static-wamr`) with Thinpack's four host-side patches
(`scripts/link-kit/wamr/{table-grow,memory-grow,memory-import,silent-trap}.patch`), which linker GC drops to
0 bytes unless the `wasm` capability is selected. `thinpack-engine` owns the engine seam and its
`rquickjs` implementation (`crates/thinpack-engine/src/rquickjs/`); capability crates declare
engine-neutral `thinpack_engine::Extension` values; `capabilities.toml` is the single source of
module metadata, and `cargo xtask gen` generates the module table and the feature blocks.
A capability that needs per-isolate state receives `thinpack_core::IsolateInputs` in its
initializer; the packed FS mount and the FFI engine use that path.

## Development

```sh
cargo test
cargo test -p thinpack-rt --test node   # Node.js compatibility suite
cargo xtask gen --check                 # are generated files and release versions in sync?
cargo xtask lint                        # fmt + version-sync + clippy, the commit gate
cargo xtask size <executable>           # measure raw and gzip bytes
cargo xtask apps                        # pack tests/apps, check the size baseline
cargo xtask dist                        # build, verify and archive a release
```

The compatibility suite ports Node.js' own tests unchanged and records known skips in
`tests/node/config.toml`; `tests/node/README.md` covers the layout, filters and the procedure
for adding a module.

## Known limits

Thinpack is a QuickJS-NG runtime for shipping CLI and developer tools, not a drop-in Node.js
replacement. **[Compatibility gaps](gaps.md)** is the single authoritative catalogue of per-API
differences, implementation limits, and source locations. At a high level:

- **Interpreter & performance ([Engine](gaps.md#engine)):** Unmodified QuickJS-NG 0.18 has no JIT,
  no native source-text capture for error snippets, and a backtracking regex engine. Compute-heavy
  JS and regex/parser-heavy workloads run slower than V8/JSC. Pack-time bytecode precompilation
  (`--precompile`, default for `fast`/`balanced`, off for `--compression max`) removes cold-start
  parse overhead for precompiled modules without disk writes and strips function source text
  (`JS_WRITE_OBJ_STRIP_SOURCE`, keeping exact stack line/column locations; pass `--no-precompile`
  if code relies on `fn.toString()` reflection), while pre-bundling large multi-file CLIs
  (`esbuild` / `rolldown` / `tsdown`) further cuts per-file module loading overhead and payload
  size.
- **Internationalization & Web APIs ([Internationalization](gaps.md#internationalization),
  [Globals](gaps.md#globals)):** No full ICU dataset and no `Temporal`. `Intl` is an optional
  capability (`[modules.intl]`) with honest ECMA-402 locale resolution (`supportedLocalesOf` and
  `resolvedOptions().locale` report supported English/CLDR locales rather than echoing unsupported
  non-English tags): `Intl.DateTimeFormat` (Jiff/IANA + CLDR 48.0 English) and `Intl.DisplayNames`
  (CLDR 48.0 English) are English-only; `NumberFormat`, `PluralRules`, `RelativeTimeFormat`, and
  `ListFormat` cover bundled major locales with `"en-US"` fallback; `Collator` implements
  DUCET/UCA-aligned English/Latin collation weights without non-English ICU tailorings; `Locale`
  and `DurationFormat` remain English approximations. `URLPattern` is implemented (global and
  `node:url`), and `EventSource` is implemented over native Rust `fetch` behind
  `--experimental-eventsource`.
- **WebAssembly ([Engine](gaps.md#engine)):** Link-kit builds statically embed WAMR 2.4.6
  (`inputs/libiwasm.a`, built from pinned upstream sources +
  `scripts/link-kit/wamr/{table-grow,memory-grow,memory-import,silent-trap}.patch`) only when
  `wasm` is selected — 0 bytes otherwise, with no runtime shared-library extraction, working on
  static musl and `noexec` mounts. Host `Memory.grow()`, imported `Memory`, host `Table.grow()`,
  silent trap handling, and trap stack frames are supported, while imported tables, snapshotted
  numeric-only imported globals, and `v128`/`funcref` call marshalling remain limited by WAMR's
  wasm-c-api.
- **TypeScript & modules ([TypeScript](gaps.md#typescript),
  [Modules and module resolution](gaps.md#modules-and-module-resolution)):** Both `thinpack run`
  and `thinpack pack` support Node.js-style strip-only TypeScript (`.ts`/`.mts`/`.cts`, erasable
  syntax only, explicit `.ts`/`.mts`/`.cts` extensions); pre-compile with `tsc`, `esbuild`, or
  `tsdown` for `enum`, runtime `namespace`, parameter properties, decorators, `.tsx`/`.jsx`,
  `tsconfig.json` paths, `NodeNext` `.js` → `.ts` remapping, or TS under `node_modules`. Module
  resolution canonicalizes symlinks by default (preserving virtual symlinks in `/__thinpack__`,
  including `node:fs` `lstat`/`readlink`/`realpath`), runtime `require` monkey-patching
  (`Module._resolveFilename` / `module.paths`) is unsupported, and packed files live under the
  read-only `/__thinpack__` virtual mount.
- **Native addons & platform ([Native addons](gaps.md#native-addons),
  [Process and platform](gaps.md#process-and-platform),
  [Child processes](gaps.md#child-processes), [Worker threads](gaps.md#worker-threads)):**
  Node-API (`.node`) addons are capability-gated behind `[modules.napi]` (zero dynamic `napi_*`
  symbols exported unless native addons or `process.dlopen` are referenced; Linux runtime verified;
  static musl cannot `dlopen`; legacy V8/NAN addons are unsupported). Packed executables ignore host
  `NODE_OPTIONS` and do not dispatch external `argv[1]` `/__thinpack__` paths as scripts. Static
  musl distributions cannot cross-pack (but do support WebAssembly via static `libiwasm.a`).
- **Networking, crypto, & tooling ([TLS](gaps.md#tls),
  [Streams and codecs](gaps.md#streams-and-codecs), [Crypto](gaps.md#crypto),
  [Networking](gaps.md#networking), [Inspector](gaps.md#inspector), [REPL](gaps.md#repl),
  [Test runner](gaps.md#test-runner), [vm](gaps.md#vm)):** See each section in
  [Compatibility gaps](gaps.md) for exact crypto algorithm/PEM support, TLS/rustls details,
  streaming codecs, `inspector` stubs, and `repl` / `node:test` / `vm` coverage. The compatibility
  suite ports Node.js tests unchanged and records skips in `tests/node/config.toml`.
