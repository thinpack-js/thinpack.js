# Vendored dependencies

## WebAssembly Micro Runtime (WAMR)

`vendor/wamr` is a pruned, **unmodified** copy of upstream WAMR:

- Upstream repository: <https://github.com/bytecodealliance/wasm-micro-runtime>
- Tag: `WAMR-2.4.6`
- Commit: `0fa421193212b3fb45c7f59ec53662cc2851fcc7`
- Version header: 2.4.6 (`core/version.h`)

No upstream file in `vendor/wamr` is edited or patched. The CMake driver lives
outside the upstream tree in `cmake/CMakeLists.txt`. The `v8x` custom patches
and `v82jsc_*` APIs are intentionally not used. Upstream's official build
flags used by the driver are `WAMR_BUILD_INTERP`, `WAMR_BUILD_FAST_INTERP`,
`WAMR_BUILD_AOT`, `WAMR_BUILD_JIT`, `WAMR_BUILD_LIBC_BUILTIN`,
`WAMR_BUILD_LIBC_WASI`, `WAMR_BUILD_MULTI_MODULE`, `WAMR_BUILD_REF_TYPES`,
`WAMR_BUILD_SIMD`, `WAMR_BUILD_BULK_MEMORY`, `WAMR_BUILD_DUMP_CALL_STACK`,
`WAMR_BUILD_SHRUNK_MEMORY`, `WAMR_DISABLE_HW_BOUND_CHECK`,
`WAMR_DISABLE_STACK_HW_BOUND_CHECK`, and `WAMR_DISABLE_WRITE_GS_BASE`; all are
present in upstream `build-scripts/config_common.cmake` 2.4.6.

Pruning: tests, samples, docs, language bindings, fast-JIT, AOT/JIT compiler
sources, classic/mini interpreters, GC sources, debug/thread/WASI/non-builtin
libc libraries and non-desktop platform ports are omitted.
`core/iwasm/aot/aot_runtime.h` and `core/iwasm/compilation/aot.h` are retained
only because some interpreter/common headers include them unconditionally.
Every retained file is byte-identical to the upstream tag; their paths are the
same as upstream. Upstream license and attribution files are kept untouched
in `vendor/wamr/LICENSE` and `vendor/wamr/ATTRIBUTIONS.md`. Verification was
performed against a fresh `git clone --depth 1 --branch WAMR-2.4.6` by
comparing every file under `vendor/wamr` with `cmp` against the corresponding
path in the tag checkout (160 files checked, 0 differences, 0 non-upstream
files).

## SIMDe

`vendor/simde` is the header-only SIMDe v0.8.2 source tree (MIT) used by
upstream WAMR's `core/iwasm/libraries/simde/simde.cmake` FetchContent rule.
It is vendored to keep builds offline; `build.rs` sets
`FETCHCONTENT_SOURCE_DIR_SIMDE` to this directory. The license is in
`vendor/simde/COPYING`.

See `vendor/NOTICE` for the combined notice.
