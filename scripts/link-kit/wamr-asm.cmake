# WAMR's Windows platform unconditionally enables ASM_MASM even when compiling
# for MinGW/LLVM-MinGW, which only provides a GNU assembler. Redirect that
# language request to ASM.
if (MINGW)
  macro(enable_language language)
    if ("${language}" STREQUAL "ASM_MASM")
      _enable_language(ASM)
    elseif ("${language}" STREQUAL "CXX")
      # The only C++ source is win_atomic.cpp, which the driver removes; no
      # C++ language or runtime is needed for the DLL.
    else ()
      _enable_language(${language})
    endif ()
  endmacro()
endif ()
