# Link kits

[English README](../README.md) · [简体中文 README](../README.zh-CN.md) · [Usage and runtime reference](reference.md)

A distribution ships the `thinpack` executable and a link kit for its target and JavaScript
engine. Keep the kit next to the executable when moving an unpacked archive. The Unix
installer places them together and exposes the command through a symlink.

```sh
thinpack run app.mjs
thinpack pack app.mjs -o app
thinpack warm-cache ./app
./app
```

The CLI analyzes the application and links a runtime for its selected built-ins. Packing
runs offline. The output executable is the file to distribute to compatible systems. The
CLI caches linked runtimes by kit ID and capability set. On macOS, the linker
lays out the app data in a Mach-O section and signs the final image. Use
`--compression fast` to favor packing speed or `--compression max` to favor
payload size. The default is `balanced`.

## Build and verify the release archive

The [Release workflow](../.github/workflows/release.yml) tests one archive per target and
engine on a native runner. It verifies checksums, extracts the archive, and exercises
`run`, `pack`, and `warm-cache` with build tools off PATH. It also installs and
exercises the archive on Unix.
Windows verification cold-packs Hello and an FS, SEA, and SQLite fixture with an empty
PATH. It checks the DLL imports and runs each standalone executable after removing the
loose sources. macOS verification checks that the embedded signature covers the payload.

For the GNU builds, use the Debian 12 builder on the target architecture:

```sh
scripts/link-kit/dist.sh dist x86_64-unknown-linux-gnu quickjs
python3 scripts/link-kit/verify-release.py dist/*.tar.gz
```

On the matching macOS or musl build host, use
`cargo xtask dist --target <triple> --backend quickjs --out dist`. The musl jobs use the
checksum-pinned toolchain from Release. Link kit builds read the Rust channel
from `rust-toolchain.toml`. The macOS kit builder derives dylib interfaces from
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

Windows consumers extract the archive and keep the kit beside `thinpack.exe`.
Packing uses the bundled linker and requires Windows x64 with the system UCRT.
The packed executable uses Windows system DLLs.

The kit also carries `lib/libiwasm.so` (or `.dylib` / `iwasm.dll`) plus WAMR and SIMDe
licenses. Kit builders fetch and build the pinned upstream WAMR 2.4.6 and SIMDe 0.8.2
sources with `scripts/link-kit/wamr.py`; the shared library is not linked into the runtime
template. `thinpack pack` embeds it in the payload only when the app selects the `wasm`
capability from a `WebAssembly` reference or `--with wasm`. The static musl distribution
omits the library because static musl binaries cannot `dlopen`.

The registry object contains a little-endian 64-bit descriptor count followed by one pointer
slot per selected descriptor. The layer slots precede the builtin slots, which follow
constructor order. The writer emits absolute 64-bit relocations in ELF, Mach-O or COFF.
Rust owns the descriptors. Platform and engine validation, cache identity and linked runtime
metadata checks are shared.
