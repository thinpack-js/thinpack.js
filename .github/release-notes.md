## What's new in 0.8.12

- **Cross-packing DX & standalone link kits (#710, #725).** Added target aliases (`linux-x64`, `linux-arm64`, `linux-x64-musl`, `linux-arm64-musl`, `darwin-arm64`, `darwin-x64`, `windows-x64`), automatic SHA-256-verified standalone link-kit downloads (use `--link-kit <dir> --offline` for air-gapped builds), `thinpack target {list,add,remove}`, standalone link-kit release archives, and the optional `target` input on the GitHub Action.
- **macOS Mach-O template caching (#707, #724).** Cached linked Mach-O templates and added pure-Rust payload injection with SHA-256 ad-hoc signing so repeat packs on macOS skip relinking.
- **CLI ergonomics, project config, and cache management (#708, #716, #717, #726).** Added `thinpack pack .` and project config (`thinpack.json` / `package.json#thinpack`), reusable dev runtime support for `thinpack run`, `thinpack cache {dir,info,prune,clean}`, and improved bytecode cache handling.
- **ECMA-402 Intl & runtime parity (#709, #711–#715, #718, #722).** Implemented `Intl.NumberFormat`, `Intl.PluralRules`, `Intl.RelativeTimeFormat`, `Intl.Segmenter`, and `Intl.ListFormat` (#709); gated `process.versions` fields by linked capabilities (#714); moved the virtual filesystem root to `/__thinpack__`; fixed WAMR `noexec` fallback; added `--no-bytecode-cache` / `THINPACK_NO_BC_CACHE` (#718); enforced `--without` invariants with full transitive dependent reporting (#711); fixed `--asset` hints (#712); hardened the npm launcher (#713); and updated the Homebrew formula to prefer Linux GNU builds (`glibc >= 2.36`) with musl fallback (#715).
- **Performance & OXC TypeScript stripping (#721).** Switched TypeScript stripping to OXC in-place stripping, applied zero-copy and cold-startup optimizations across core crates and Node built-ins, pruned unused dependencies, and added an offline core-path microbenchmark harness.
- **TypeScript diagnostics & docs (#719, #720, #727).** Improved TypeScript diagnostics, reconciled documentation across README/docs, and added an `xtask` version-sync check.

## Upgrading from 0.8.11

Upgrade the CLI, `host/` tool, and adjacent link kit together: this release bumps the pack format to v8 and link-kit template API to 3, and moves the virtual filesystem root to `/__thinpack__`. `process.versions.thinpack` reports `0.8.12`.

## Install

```sh
npx thinpack pack hello.js -o hello
# or via Homebrew (macOS & Linux)
brew install thinpack-js/tap/thinpack
# or via shell script
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.12/scripts/install.sh | THINPACK_VERSION=v0.8.12 sh
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.11...v0.8.12)
