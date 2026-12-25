## What's new in 0.8.11

- **Output executable permissions.** Kept cached linked runtimes private (`0o700`) while setting output executable permissions from the process umask (`0o777 & !umask`, so `0o755` under umask `022`) on Linux and Windows (#688, #702).
- **Intl parity & tzdata-legacy independence.** Added modern IANA zoneinfo fallbacks and `Etc/GMT*` resolution so `Intl.DateTimeFormat` handles `Asia/Kolkata`, `Asia/Calcutta`, `Europe/Kyiv`, `Europe/Dublin`, and Unix `TZ` overrides cleanly without `tzdata-legacy` symlinks (#691, #702). Implemented `Intl.supportedValuesOf` matching Node.js v26.13.1 across all six keys (`calendar` 18, `collation` 12, `currency` 162, `numberingSystem` 78, `timeZone` 418, `unit` 45) and aligned constructor option validation and `resolvedOptions()` (#698, #702).
- **Uncaught exception formatting aligned with Node.js.** Deduplicated repeated error headers, unshifted CJS line-1 column numbers for the module wrapper prefix in stacks and `CallSite.getColumnNumber()`, added Node-style source line and caret (`^`) snippets, formatted non-Error throws without fabricating `Error:`, rendered `[cause]`, `AggregateError` `[errors]`, and custom enumerable properties, filtered internal loader frames, and reported CJS top-level frames as `Object.<anonymous>` (#697, #702).
- **`--conditions` / `-C` & resolver parity.** Forwarded `thinpack run -C/--conditions` to host runs, `child_process.fork()`, `cluster.fork()`, self-exec, and `worker_threads` without exposing internal env vars (#702). Aligned `thinpack-resolve` conditional `exports`/`#imports` resolution with Node.js v26.13.1 (matched `null` targets block immediately, fallback array semantics, default `"node-addons"` condition, and additive custom conditions) (#702).
- **CLI & analyzer diagnostics.** Improved the missing cross-target link-kit error (#690), missing entry/output-directory errors (#696), missing-dependency hint (`npm install` before `--allow-missing`, #693), suppressed false warnings for included `/app/...` assets (#694) and runtime-written `fs` paths such as `examples/hello-fs.js` (#695), and routed payload file warnings through `--strict` (#702).
- **Docs.** Updated `js-yaml.mjs` example (#689), cross-pack `--link-kit` instructions (#690), `npx` first-run download/cache size note (#692), GitHub Actions pins to `v0.8.10` (#699), and source-build prerequisites (`rustup` 1.99.1, C++20 compiler, `libclang`, #700) (#702).
- **Architecture cleanup (#701).** Extracted shared `thinpack-secure-fs` (`effective_uid`, `prepare_private_directory`, `cache_root`), contained `rquickjs` behind `thinpack-engine` (`is_esm_syntax` and shared `JsModuleHost`), added typed errors in `thinpack-caps`/`thinpack-link` and single-source `thinpack_core::internal_env` (#702); decoupled `thinpack-pack` from `thinpack-resolve`, separated `thinpack-analyze` diagnostics from CLI flags, and unified link-kit build orchestration in `xtask/src/dist/kit.rs` (#703).

## Upgrading from 0.8.10

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required for existing commands (`-C` is now supported as a short alias for `--conditions`). `process.versions.thinpack` reports `0.8.11`.

## Install

```sh
npx thinpack pack hello.js -o hello
# or via Homebrew (macOS & Linux)
brew install thinpack-js/tap/thinpack
# or via shell script
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.11/scripts/install.sh | THINPACK_VERSION=v0.8.11 sh
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.10...v0.8.11)
