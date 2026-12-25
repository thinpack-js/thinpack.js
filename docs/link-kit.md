# Link kits

[English README](../README.md) · [简体中文 README](../README.zh-CN.md) · [Usage and runtime reference](reference.md)

A distribution ships the `thinpack` executable, a host linker tool (`host/`), and a target
link kit (`link-kit/`) for its target and JavaScript engine. Keep both directories next to
the executable when moving an unpacked archive. The Unix installer places them together under
`${XDG_DATA_HOME:-~/.local/share}/thinpack/dist-<sha256>` (override with
`THINPACK_DATA_DIR`) and exposes only the `thinpack` command through a symlink in
`~/.local/bin` (override with `THINPACK_INSTALL_DIR`). The target kit is relocatable data; the host tool is
the `lld` driver plus its host runtime libraries, or the static GNU `ld` in a native musl
distribution.

```sh
thinpack run app.mjs
thinpack pack app.mjs -o app
thinpack warm-cache ./app
./app
```

The CLI analyzes the application and links a runtime for its selected built-ins. Native
packing runs offline. The output executable is the file to distribute to compatible
systems. The CLI caches linked runtimes by kit ID and capability set across **all targets
including macOS**: on macOS, repeat packs reuse the cached Mach-O template, inject the
payload into a `__THINPACK,__thinpack` segment, and write a SHA-256 ad-hoc
`LC_CODE_SIGNATURE` in pure Rust without re-running `lld`. Use `--compression fast` to
favor packing speed or `--compression max` to favor payload size. The default is
`balanced`.

## Cross-compiling

The host tool supports the GNU, Darwin, and COFF link flavors, so a Linux GNU host CLI
with `host/bin/lld` can link any target kit. `--target` accepts both canonical Rust target
triples and ergonomic short aliases (`linux-x64`, `linux-arm64`, `linux-x64-musl`,
`linux-arm64-musl`, `darwin-x64` / `macos-x64`, `darwin-arm64` / `macos-arm64`,
`windows-x64` / `x86_64-pc-windows-msvc`).

```sh
# Downloads and SHA-256 verifies thinpack-link-kit-<version>-<triple>.tar.gz into the cache:
thinpack pack app.mjs --target darwin-arm64 -o app-macos

# Or manage cached standalone kits explicitly:
thinpack target list
thinpack target add windows-x64
thinpack target remove windows-x64
```

Target kits are resolved in order: explicit `--link-kit <path>` (which also infers
`--target` from `kit.json`), bundled `<exe-dir>/link-kits/<triple>/` (or matching adjacent
`link-kit/`), cached `<cache>/kits/<version>/<triple>/`, and finally automatic download
verified against `SHA256SUMS` (override the mirror with `THINPACK_BASE_URL`, supporting
`https://`, `http://`, and `file://`, or pass `--offline` / `THINPACK_OFFLINE=1` to
forbid network access). `run` and `warm-cache` remain host-only. Native musl distributions
ship only `host/bin/ld`, so they link musl targets natively and cannot cross-pack; musl
kits cross-pack from hosts with `host/bin/lld` (GNU flavor) using their GNU-compatible
`link.args`.

`kit.json` format 3 describes only target data: target, ABI, backend, version, template API,
modules, linker flavor, and ID. `link-kit/SHA256SUMS` covers the kit files. `link-kit/link.args`
uses relative paths and target inputs; `host/bin/lld` (or the static `host/bin/ld` in a
native musl distribution) is supplied separately by the CLI installation. Host runtime
libraries live in `host/lib` (or beside `lld.exe` on Windows).

## Build and verify the release archive

The [Release workflow](../.github/workflows/release.yml) builds one archive per target and
engine on a native runner with `--skip-verify`, smoke-tests each native archive, then
cross-packs a smoke executable for every target on one Linux runner
(`scripts/link-kit/cross-pack.py`) and executes those artifacts on matching native runners.
Native kit builders still validate the seed, exports, imports, and macOS signature while
producing each kit. The full
`scripts/link-kit/verify-release.py` acceptance suite (archive checksums, extracted
install, `run`, `pack`, `warm-cache`, native fixture pack and execution) remains available
for local and native acceptance runs.

`cargo xtask dist` is the single orchestrator for all target link-kit builds: it reads the
pinned Rust channel from `rust-toolchain.toml`, configures the target compiler/linker flags,
routes `rustc -C linker=<xtask>` uniformly through its `THINPACK_KIT_CAPTURE` trampoline to
the platform capture driver (`scripts/link-kit/{link,native,probe-windows-gnullvm}.py`),
verifies `link-kit/SHA256SUMS`, and archives the distribution. `scripts/link-kit/dist.sh`
and `scripts/link-kit/dist-windows.ps1` only bootstrap the Debian 12 glibc 2.36 container
and Windows LLVM-MinGW toolchain before invoking `cargo xtask dist`.

For the GNU builds, use the Debian 12 builder on the target architecture:

```sh
scripts/link-kit/dist.sh dist x86_64-unknown-linux-gnu quickjs
python3 scripts/link-kit/verify-release.py dist/*.tar.gz
```

On the matching macOS or musl build host, use
`cargo xtask dist --target <triple> --backend quickjs --out dist`. The musl jobs use the
checksum-pinned toolchain from Release. The macOS kit builder derives dylib interfaces from
the native seed and keeps Apple SDK files out of the archive.

CI and Release use the same producer on Windows x64.

```powershell
pwsh -NoProfile -File scripts/link-kit/dist-windows.ps1 -Out dist
```

The build runs on the GitHub-hosted Windows 2025 image with PowerShell 7, Rustup,
Python 3.12 or later, MSYS2, CMake, and Ninja. It uses pinned LLVM-MinGW and Rust
to produce the `x86_64-pc-windows-gnullvm` QuickJS archive. The archive keeps the
published `-x86_64-pc-windows-msvc.tar.gz` filename for compatibility. The release
manifest and `kit.json` record the build target. The extracted
`link-kit/NOTICE` and `link-kit/licenses/` document the relink inputs.

Windows consumers extract the archive and keep `host/` and `link-kit/` beside
`thinpack.exe`. Packing uses the bundled `host/bin/lld.exe` and requires Windows x64
with the system UCRT. The packed executable uses Windows system DLLs.

The kit also carries `lib/libiwasm.so` (or `.dylib` / `iwasm.dll`) plus WAMR and SIMDe
licenses. Kit builders fetch and build the pinned upstream WAMR 2.4.6 (with Thinpack's
single host-side `scripts/link-kit/wamr/table-grow.patch`) and SIMDe 0.8.2 sources with
`scripts/link-kit/wamr.py`; the shared library is not linked into the runtime template. `thinpack pack` embeds it in the payload only when the app selects the `wasm`
capability from a `WebAssembly` reference or `--with wasm`. The static musl distribution
omits the library because static musl binaries cannot `dlopen`.

The registry object contains a little-endian 64-bit descriptor count followed by one pointer
slot per selected descriptor. The layer slots precede the builtin slots, which follow
constructor order. The writer emits absolute 64-bit relocations in ELF, Mach-O or COFF.
Rust owns the descriptors. Platform and engine validation, cache identity and linked runtime
metadata checks are shared.
