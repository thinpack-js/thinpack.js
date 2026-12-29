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
| `run [options] <entry> [args...]` | run `<entry>` (or `-e`/`--eval <code>`, `-p`/`--print <code>`, `--input-type=<module\|commonjs>`, or `-`/piped stdin) using a cached shared dev runtime (all kit-supported capabilities) so edit-run loops skip relinking; place Thinpack flags before `<entry>` and pass script arguments directly after `<entry>` (an explicit `--` right after `<entry>` is stripped) |
| `--exact-capabilities` | (`run`) link and run with only the entry's exact derived capability closure instead of the shared dev runtime (also implied when `--without` is passed) |
| `--check-pack` | (`run`) trace the execution using the cached dev runtime and report any runtime files or capabilities missed by static pack analysis; combine with `--strict` to exit non-zero on parity gaps |
| `trace [options] <entry> [-- <args...>]` | run `<entry>` with runtime tracing enabled and write a portable `thinpack.trace.json` manifest (override path with `-o <path>`; combine multiple workflows with `--merge`) |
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
| `--full` | (`pack`) skip static capability pruning and pack all capabilities supported by the target kit (~9.4 MiB runtime; shares the cached dev runtime template with `thinpack run` for zero `run`/`pack` divergence; `--without` still applies) |
| `--asset <key>=<path>` | (`pack`) embed a `node:sea` asset and opt into `isSea()` |
| `--include <path\|glob>` | (`pack`) pack extra files, directories, or glob patterns (for example `assets/**/*.json`) relative to the project root; matched JavaScript files are analyzed too |
| `--trace-file <path>` | (`pack`) apply a runtime trace manifest generated by `thinpack trace` (repeatable; also configurable via `"traceFiles"` in `thinpack.json`) |
| `--with <module>` `--without <module>` | override the derived capability set (comma-separated or repeated). `--without` enforces dependency invariants: ambient modules cannot be removed, and removing a dependency of another included module fails naming all transitive dependents. |
| `--allow-missing <package>` | (`pack`, `run`) allow a missing package (turns it into a warning); use only for dependencies an inactive feature branch loads |
| `--conditions <name>` `-C <name>` | add custom `exports`/`imports` conditions, like Node's `--conditions`; the payload records them for runtime resolution |
| `--compression <fast\|balanced\|max>` | (`pack`) compress the app payload. `balanced` is the default. `fast` favors packing speed and `max` compresses the whole payload with solid Brotli for size (and disables pack-time bytecode precompilation unless `--precompile` is also passed). |
| `--precompile` `--no-precompile` | (`pack`) embed or skip pack-time precompiled QuickJS-NG bytecode (CJS and ESM) in the payload for zero-disk-write warm startup; enabled by default for `fast`/`balanced`, off by default for `--compression max`. Precompiled bytecode preserves `Function.prototype.toString()` source text and exact stack line/column locations |
| `--bytecode-cache` `--no-bytecode-cache` | (`pack`) opt into or disable the end-user on-disk `.qbc` bytecode cache for the packed executable; defaults to **off** (`bytecode_cache: false` in the payload manifest) so packed executables write zero files to `$HOME/.cache/thinpack/bytecode/` by default |
| `--strict` | a `require`/`import` or dynamic global access that cannot be statically evaluated is an error; missing optional dependencies only warn; paired with `run --check-pack`, exits non-zero when runtime dependencies are missing from static analysis |
| `--list-capabilities` | (`pack`) print the derived capability provenance table (`module`, `builtins`, `required by`) and exit |
| `--list-files` | (`pack`) print every packed module, data file, and manifest with its file provenance and exit |
| `--explain <query>` | (`pack`) explain why matching files or capabilities are included in the pack and exit |
| `-q` `--quiet` | suppress progress lines and human summary output (keep errors and explicit query output) |
| `-v` `--verbose` | print extra diagnostics (template cache hits, kit source, compression mode, etc.) on `stderr` |
| `--json` | emit structured JSON on `stdout` (`pack`, `--list-capabilities`, `--list-files`, `--explain`, `capabilities`, `templates`, `cache`, `target`, `warm-cache`) |

### Project configuration (`thinpack.json` and `package.json#thinpack`)

`pack`, `run`, and `trace` automatically discover project configuration unless `--no-config` is passed.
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
  "traceFiles": ["thinpack.trace.json"],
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
- List and map fields (`conditions`, `allowMissing`, `include`, `traceFiles`, `assets`) merge with
  CLI flags; duplicate `--asset` keys on the CLI replace the config entry.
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
adding or removing imports while iterating does not trigger a relink. Pass `--check-pack` to trace
the run without relinking and verify that every module, project-root asset, and capability accessed
at run time is covered by static pack analysis (combine with `--strict` as a CI parity gate), or
pass `--exact-capabilities` (or `--without`) to link and test against the entry's exact derived
capability closure directly.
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

### Static analysis, packaging conventions, and runtime tracing

Thinpack intentionally uses a **sound, predictable static analyzer** instead of package-specific
AST hacks. Everything included in a packed artifact carries structured provenance inspectable via
`--list-capabilities`, `--list-files`, and `--explain <path-or-capability>`.

#### 1. Sound static core

A single bounded expression evaluator (`oxc` AST + semantic scopes) traces:

- **Module graph edges:** static ESM `import` / `export ... from`, `require(...)`, `require.resolve(...)`,
  `import(...)`, `import.meta.resolve(...)`, `module.require(...)`, `process.getBuiltinModule(...)`,
  and `createRequire(import.meta.url)` (including `.resolve`). Standard compiler/bundler CJS outputs
  (UMD IIFEs, TypeScript `(0, mod.fn)(...)` / interop helpers, esbuild `__require` wrappers,
  browserify module tables, and confined `new Function("s", "return import(s)")` late-import
  factories) are handled cleanly.
- **Bounded value & path evaluation:** string/template concatenation, `String.raw`, `path.join`,
  `path.resolve`, `path.dirname`, `__dirname`, `__filename`, `import.meta.dirname`,
  `import.meta.filename`, `import.meta.url`, `new URL(rel, import.meta.url)`, `fileURLToPath(...)`,
  `pathToFileURL(...)`, proven local plain object literals and arrays (including `for..of` over
  static arrays), conditional/logical branches, dead-branch elimination for `process.platform` and
  `process.arch`, and bounded same-file parameter propagation (up to depth 2) for unmutated
  functions and class methods. Unresolved properties or receiver-blind names are never guessed.
- **Directory globs:** a computed `require(...)` / `import(...)` or `fs` read whose path has a
  rooted prefix and one unknown trailing segment (such as ``path.join(__dirname, 'commands', `${cmd}.js`)``)
  expands matching files inside that directory under the project root.
- **Proven asset sinks:** files read through `fs.readFile` / `readFileSync` / `createReadStream` /
  `fs.promises.readFile`, directories enumerated through `fs.readdir` / `readdirSync` /
  `fs.promises.readdir`, and existing package files named by `new URL('./asset', import.meta.url)`
  or `fileURLToPath(...)`. Paths written, created, or deleted by `fs` write calls in the same module
  are recognized as runtime host paths and do not trigger missing-asset warnings.
- **Workers:** `new Worker(new URL('./worker.js', import.meta.url))` and `new Worker(rootedPath)`
  join the module graph when `Worker` is provably `worker_threads`'s constructor and options cannot
  set `eval: true`.
- **Capabilities:** Node built-in specifiers, unshadowed capability globals (`fetch`, `WebSocket`,
  `WebAssembly`, `Intl`, `performance`, `CompressionStream`, etc. — ignoring `typeof X` feature
  probes), non-built-in `TextDecoder` encodings (`encoding`), `process.dlopen` (`napi`),
  `stripTypeScriptTypes` (`ts_strip`), and ECMA-402 locale-sensitive prototype method calls
  (`toLocaleString`, `toLocaleDateString`, `toLocaleTimeString`, `localeCompare`).

#### 2. Standard npm packaging conventions

Outside the core static graph, Thinpack follows only standardized npm/Node packaging conventions
(no framework- or CLI-specific AST recipes):

- **Dependency `package.json#thinpack`:** any installed dependency package can declare runtime
  files and capabilities directly in its own `package.json`:
  ```json
  {
    "thinpack": {
      "include": ["dist/templates/**", "bin/helper"],
      "with": ["zlib"]
    }
  }
  ```
  Paths/globs stay confined to the declaring package root (no `..` escapes or `node_modules`).
- **Legacy `package.json#pkg.assets`:** glob patterns declared under `pkg.assets` are expanded
  relative to the declaring package root as payload data.
- **Native addon loaders & platform optional packages:** `node-gyp-build` (`@aminya/node-gyp-build`),
  `node-pre-gyp` (`@mapbox/node-pre-gyp`), `bindings`, `require-addon`, and platform-filtered
  `optionalDependencies` select only the `.node` addon matching the pack target's `(os, arch, libc)`.
- **`node_modules` package-local fallback:** when an unanalyzable computed `require`/`import` inside
  an installed `node_modules` package names a package-local path, Thinpack packs that package's
  shipped runtime files (excluding tests, docs, declarations, and source maps) as optional entries
  with a warning. Every loaded dependency package also carries its root `package.json`.

#### 3. Dynamic apps: `thinpack trace`, `--include`, and `--check-pack`

Static analysis cannot see arbitrary runtime-computed paths, plugin registries, framework config
loaders (such as `.babelrc`, `pino` transports, `yargs.commandDir`, `oclif`, `tsc`'s `lib.*.d.ts`,
or dynamic `import(\`node:${name}\`)`). Instead of fragile heuristics, Thinpack gives you four
transparent, deterministic workflows:

1. **Runtime tracing (`thinpack trace` + `pack --trace-file`):** run your CLI once (or across
   several subcommands with `--merge`) inside Thinpack's own runtime to record the exact modules,
   project-root assets, spawned local binaries, native addons, and capabilities touched at run time:
   ```sh
   thinpack trace src/cli.js -o thinpack.trace.json -- --help
   thinpack trace src/cli.js --merge -o thinpack.trace.json -- build fixture.ts
   thinpack pack src/cli.js --trace-file thinpack.trace.json -o my-cli
   ```
   Or commit `"traceFiles": ["thinpack.trace.json"]` in `thinpack.json`.
2. **Explicit includes (`--include` / `thinpack.json#include`):** pass the narrowest paths or globs
   relative to the project root, for example:
   ```sh
   thinpack pack node_modules/typescript/bin/tsc \
     --include "node_modules/typescript/lib/lib.*.d.ts" -o tsc
   thinpack pack node_modules/prettier/bin/prettier.cjs \
     --include node_modules/prettier/internal -o prettier
   ```
   Matched files appear under `/__thinpack__` at their path relative to the project root; matched
   JavaScript files are also analyzed for imports. `--include` symlinks escaping the project root
   are rejected, and glob expansion skips `.git` and (unless explicitly referenced) `node_modules`.
3. **Dev/pack parity check (`thinpack run --check-pack`):** run your CLI with the fast cached dev
   runtime and immediately see if anything accessed at run time is missing from static analysis:
   ```sh
   thinpack run --check-pack --strict src/cli.js -- test-args
   ```
4. **Provenance inspection (`--list-files`, `--list-capabilities`, `--explain`):**
   ```sh
   thinpack pack src/cli.js --list-files
   thinpack pack src/cli.js --explain sqlite
   thinpack pack src/cli.js --explain templates/export.html
   ```

If a packed app reports `ENOENT` for a shipped resource at a computed path under `/__thinpack__`,
remove the `/__thinpack__/` prefix and pass the remaining path to `--include` (or capture it with
`thinpack trace`).

### Optional dependencies and reachability

A dependency's `package.json` loaded through `require` is metadata: a missing file warns because
version checks and feature detection own the failure. A missing dependency loaded only inside a
conditional branch (`if`, `?:`, `&&`, `||`, `??`), inside a function body or catch handler, or via
`require.resolve` likewise warns rather than failing the pack. A top-level unconditional missing
dependency still fails unless it is guarded by `try`, declared under `optionalDependencies`, or
excluded with `--allow-missing`.

The optionality of a guarded `require`/`import()`, a deferred dynamic `import()`, or an
`optionalDependencies` entry extends through its reachable subtree: missing transitive modules warn
instead of failing the pack, while any file also reachable via a required edge remains required.

### Bytecode precompilation and opt-in disk cache

By default, packed executables start warm with **zero disk writes**:

- **Pack-time bytecode precompilation (`--precompile` / `--no-precompile`, config `"precompile"`):**
  Enabled by default for `--compression fast` and `--compression balanced`; disabled by default for
  `--compression max` (to minimize binary size). `thinpack pack` precompiles both CommonJS scripts
  and ES modules into QuickJS-NG bytecode (preserving `Function.prototype.toString()` source text,
  function names, and exact stack line/column locations)
  and embeds the bytecode slices directly inside the payload (format-v8 manifest, template API
  level 4), eliminating cold-start JS parsing without writing any files to disk. Built-in runtime
  scripts and modules are also precompiled at build time into the runtime binary (`thinpack-js`).
  Huge generated functions near QuickJS's 16-bit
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

Entry and dependency formats follow Node.js: `.mjs`/`.mts` is an ES module, `.cjs`/`.cts` is CommonJS, and a
`.js`/`.ts` file is CommonJS unless the nearest `package.json` declares `"type": "module"`. A `.js`/`.ts`
file in a package without a `type` that contains ESM syntax is detected silently as an ES module
both at pack time (recording the detected format in the payload) and at run time (`thinpack run` and
host modules). If the
package explicitly declares `"type": "commonjs"`, the file still fails: the error
names the file and both remedies — rename it to `.mjs` (or `.mts` for TypeScript) or add `"type": "module"` — and the mirror
case points at `.cjs` (or `.cts`) and at removing the declaration. `.cjs`, `.cts`, `.mjs`, and `.mts` fix their format by
extension and keep the parser's own diagnostic.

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

Declaration files (`.d.ts`) are carried byte-for-byte as data when included via `--include`
(for example `--include "node_modules/typescript/lib/lib.*.d.ts"` for `tsc`), `thinpack trace`,
or a proven static `fs` read. `node:module.stripTypeScriptTypes` is exposed when the optional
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
