cmake_minimum_required(VERSION 3.14)
project(thinpack_wamr C)

if (NOT WAMR_ROOT_DIR OR NOT SIMDE_ROOT_DIR)
  message(FATAL_ERROR "WAMR_ROOT_DIR and SIMDE_ROOT_DIR are required")
endif ()

option(THINPACK_WAMR_STATIC "Build static libiwasm.a instead of a shared library" OFF)

set(FETCHCONTENT_SOURCE_DIR_SIMDE "${SIMDE_ROOT_DIR}" CACHE PATH "" FORCE)

if (NOT DEFINED WAMR_BUILD_PLATFORM)
  if (WIN32)
    set(WAMR_BUILD_PLATFORM "windows")
  elseif (APPLE)
    set(WAMR_BUILD_PLATFORM "darwin")
  else ()
    set(WAMR_BUILD_PLATFORM "linux")
  endif ()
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
set(WAMR_BUILD_LIBC_BUILTIN 0)
set(WAMR_BUILD_LIBC_WASI 0)
set(WAMR_BUILD_MULTI_MODULE 0)
set(WAMR_BUILD_REF_TYPES 1)
set(WAMR_BUILD_SIMD 1)
set(WAMR_BUILD_BULK_MEMORY 1)
set(WAMR_BUILD_DUMP_CALL_STACK 1)
set(WAMR_BUILD_SHRUNK_MEMORY 0)
set(WAMR_DISABLE_HW_BOUND_CHECK 1)
set(WAMR_DISABLE_STACK_HW_BOUND_CHECK 1)
set(WAMR_DISABLE_WAKEUP_BLOCKING_OP 1)
set(WAMR_DISABLE_WRITE_GS_BASE 1)
if (WIN32)
  set(WAMR_BUILD_INVOKE_NATIVE_GENERAL 1)
endif ()

include(${WAMR_ROOT_DIR}/build-scripts/runtime_lib.cmake)

if (WIN32)
  # win_atomic.cpp only has code with shared memory enabled, which Thinpack's
  # WAMR build does not need; keeping the library C-only avoids a C++ runtime
  # dependency.
  list(FILTER WAMR_RUNTIME_LIB_SOURCE EXCLUDE REGEX "win_atomic\\.cpp$")
endif ()

if (THINPACK_WAMR_STATIC)
  add_library(vmlib STATIC ${WAMR_RUNTIME_LIB_SOURCE})
  target_compile_definitions(vmlib PRIVATE
    WASM_API_EXTERN=
    WASM_RUNTIME_API_EXTERN=
  )
else ()
  add_library(vmlib SHARED ${WAMR_RUNTIME_LIB_SOURCE})
  if (WIN32)
    target_compile_definitions(vmlib PRIVATE
      "WASM_API_EXTERN=__declspec(dllexport)"
      COMPILING_WASM_RUNTIME_API
    )
  else ()
    target_compile_definitions(vmlib PRIVATE WASM_API_EXTERN=)
  endif ()
endif ()

# Use compact switch dispatch instead of the 256-entry computed-goto pointer
# table (`handle_table`), avoiding writable relocations and reducing code size.
target_compile_definitions(vmlib PRIVATE WASM_ENABLE_LABELS_AS_VALUES=0)

if (CMAKE_C_COMPILER_ID MATCHES "GNU|Clang")
  if (CMAKE_C_COMPILER_ID MATCHES "Clang"
      OR CMAKE_C_COMPILER_VERSION VERSION_GREATER_EQUAL 12.0)
    target_compile_options(vmlib PRIVATE -Oz)
  else ()
    target_compile_options(vmlib PRIVATE -Os)
  endif ()
  target_compile_options(vmlib PRIVATE
    -ffunction-sections
    -fdata-sections
    -fno-asynchronous-unwind-tables
    -fno-unwind-tables
    -fno-jump-tables
    -fmerge-all-constants
    -fno-ident
  )
  if (NOT WIN32)
    target_compile_options(vmlib PRIVATE -fPIC)
    if (THINPACK_WAMR_STATIC)
      target_compile_options(vmlib PRIVATE -fvisibility=hidden)
    endif ()
  endif ()
endif ()

set_target_properties(vmlib PROPERTIES OUTPUT_NAME iwasm)

if (THINPACK_WAMR_STATIC)
  if (WIN32 AND MINGW)
    set_target_properties(vmlib PROPERTIES PREFIX "lib" SUFFIX ".a")
  endif ()
elseif (WIN32)
  set_target_properties(vmlib PROPERTIES PREFIX "")
  # win_clock.c calls NtQueryTimerResolution from ntdll. MinGW's clock_gettime
  # resolves to clock_gettime64 from winpthreads, which the clang driver does
  # not link implicitly. Link the static archive by path: `-lwinpthread`
  # could select an import library and make the DLL depend on a runtime DLL
  # that packed applications do not ship.
  if (MINGW)
    if (NOT WAMR_WINPTHREAD_LIBRARY)
      message(FATAL_ERROR "WAMR_WINPTHREAD_LIBRARY is required for MinGW builds")
    endif ()
    target_link_libraries(vmlib PRIVATE ws2_32 ntdll "${WAMR_WINPTHREAD_LIBRARY}")
    # wasm_export.h's WASM_RUNTIME_API_EXTERN falls back to ELF visibility
    # attributes under MinGW rather than dllexport, so export the remaining
    # runtime API symbols from the PE DLL explicitly.
    target_link_options(vmlib PRIVATE -Wl,--export-all-symbols)
  else ()
    target_link_libraries(vmlib PRIVATE ws2_32 ntdll)
  endif ()
elseif (APPLE)
  set_target_properties(vmlib PROPERTIES INSTALL_NAME_DIR "@rpath")
  target_link_options(vmlib PRIVATE -Wl,-dead_strip)
else ()
  target_link_libraries(vmlib PRIVATE m)
  target_link_options(vmlib PRIVATE
    -Wl,--no-undefined
    -Wl,--gc-sections
    -Wl,--strip-all
    -Wl,-z,noexecstack
  )
endif ()
