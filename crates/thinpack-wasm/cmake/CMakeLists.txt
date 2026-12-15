cmake_minimum_required(VERSION 3.14)
project(thinpack_wamr C)

# Interpreter-only WAMR static library driver for thinpack-wasm. The source
# tree in ../vendor/wamr is unmodified upstream WAMR; no WAMR source files are
# patched or generated here.
get_filename_component(WAMR_ROOT_DIR "${CMAKE_CURRENT_LIST_DIR}/../vendor/wamr" ABSOLUTE)

if (NOT DEFINED WAMR_BUILD_PLATFORM)
  string(TOLOWER ${CMAKE_HOST_SYSTEM_NAME} WAMR_BUILD_PLATFORM)
endif ()

if (NOT DEFINED WAMR_BUILD_TARGET)
  if (CMAKE_SYSTEM_PROCESSOR MATCHES "^(arm64|aarch64)")
    set(WAMR_BUILD_TARGET "AARCH64")
  elseif (CMAKE_SIZEOF_VOID_P EQUAL 8)
    set(WAMR_BUILD_TARGET "X86_64")
  else ()
    set(WAMR_BUILD_TARGET "X86_32")
  endif ()
endif ()

set(WAMR_BUILD_INTERP 1)
set(WAMR_BUILD_FAST_INTERP 1)
set(WAMR_BUILD_AOT 0)
set(WAMR_BUILD_JIT 0)
set(WAMR_BUILD_LIBC_BUILTIN 1)
set(WAMR_BUILD_LIBC_WASI 0)
set(WAMR_BUILD_MULTI_MODULE 0)
set(WAMR_BUILD_REF_TYPES 1)
set(WAMR_BUILD_SIMD 1)
set(WAMR_BUILD_BULK_MEMORY 1)
set(WAMR_BUILD_DUMP_CALL_STACK 1)
# Standard 64 KiB linear-memory pages are preferable for host-visible
# WebAssembly.Memory; upstream supports turning its standalone shrinking
# optimization off.
set(WAMR_BUILD_SHRUNK_MEMORY 0)
# Hardware bound checks install SIGSEGV/SIGBUS handlers and mmap tricks that
# conflict with host signal handling. Use upstream's software bound checks.
set(WAMR_DISABLE_HW_BOUND_CHECK 1)
set(WAMR_DISABLE_STACK_HW_BOUND_CHECK 1)
set(WAMR_DISABLE_WRITE_GS_BASE 1)

include(${WAMR_ROOT_DIR}/build-scripts/runtime_lib.cmake)

add_library(vmlib STATIC ${WAMR_RUNTIME_LIB_SOURCE})
# WASM_API_EXTERN= so wasm-c-api symbols are plain (no dllexport).
target_compile_definitions(vmlib PRIVATE WASM_API_EXTERN=)
