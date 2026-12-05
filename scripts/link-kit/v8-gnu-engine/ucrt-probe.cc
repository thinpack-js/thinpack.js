#include <cstdio>

#if !defined(__MINGW32__) || !defined(__x86_64__) || defined(_MSC_VER) || \
    !defined(_LIBCPP_VERSION) || !defined(_UCRT)
#error Expected the x64 MinGW C++ ABI, libc++, and UCRT headers
#endif

int main() {
  return std::puts("Windows x64 GNU/UCRT GN toolchain") < 0;
}
