param([Parameter(Mandatory)][string]$Out)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64' -or -not $IsWindows) {
  throw 'The Windows distribution requires a native Windows x64 build host'
}

$package = 'llvm-mingw-20261117-ucrt-x86_64'
$scratch = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
$root = (New-Item -ItemType Directory -Path (Join-Path $scratch "thinpack-gnu-pe-$PID")).FullName
try {
  $zip = Join-Path $root "$package.zip"
  Invoke-WebRequest -Uri "https://github.com/mstorsjo/llvm-mingw/releases/download/20261117/$package.zip" -OutFile $zip
  $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash
  if ($hash -ne '4d002e330a0f703625aa5ccbc37e96f8f824413e163bfc7336774aabd2c3a412') {
    throw "LLVM-MinGW SHA-256 mismatch ($hash)"
  }
  Write-Host "$package SHA-256 $hash"
  Expand-Archive -LiteralPath $zip -DestinationPath $root
  $env:LLVM_MINGW_BIN = (Join-Path $root "$package/bin").Replace('\', '/')

  $msys = 'C:\msys64\usr\bin'
  $path = $env:Path -split ';' | Where-Object { $_ -notmatch 'Microsoft Visual Studio|Windows Kits' }
  $env:Path = "$env:LLVM_MINGW_BIN;$msys;$($path -join ';')"
  $env:MSYSTEM = 'MSYS'
  Remove-Item -Path @('Env:INCLUDE', 'Env:LIB', 'Env:LIBPATH', 'Env:RUSTFLAGS', 'Env:CARGO_ENCODED_RUSTFLAGS') -ErrorAction SilentlyContinue
  & (Join-Path $msys 'pacman.exe') -S --needed --noconfirm make
  & (Join-Path $msys 'pacman.exe') -Q bash coreutils make
  Get-Command -Name @('sh.exe', 'cp.exe', 'make.exe', 'cmake.exe', 'ninja.exe', 'python.exe', 'rustup.exe') |
    Select-Object -Property @('Name', 'Source') | Out-Host
  python.exe -B -c "import sys; assert sys.version_info >= (3, 12), sys.version"
  cmake.exe --version
  ninja.exe --version

  $target = 'x86_64-pc-windows-gnullvm'
  $toolchainConfig = Join-Path $PSScriptRoot '../../rust-toolchain.toml'
  $channel = python.exe -B -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], ''rb''))[''toolchain''][''channel''])' $toolchainConfig
  $toolchain = "$channel-$target"
  rustup toolchain install $toolchain --profile minimal --no-self-update
  $rust = rustup run $toolchain rustc -vV
  $rust | Out-Host
  if ($rust -notcontains 'host: x86_64-pc-windows-gnullvm' -or
      $rust -notcontains 'LLVM version: 23.1.1') {
    throw 'Unexpected Rust host or LLVM version'
  }

  $env:CC = "$env:LLVM_MINGW_BIN/x86_64-w64-mingw32-clang.exe"
  $env:CXX = "$env:LLVM_MINGW_BIN/x86_64-w64-mingw32-clang++.exe"
  $env:AR = "$env:LLVM_MINGW_BIN/llvm-ar.exe"
  $env:RANLIB = "$env:LLVM_MINGW_BIN/llvm-ranlib.exe"
  $env:CXXFLAGS_x86_64_pc_windows_gnullvm = '-stdlib=libc++'
  $env:CXXSTDLIB_x86_64_pc_windows_gnullvm = 'c++'
  $env:CXXSTDLIB_STATIC_x86_64_pc_windows_gnullvm = '1'
  $env:CARGO_INCREMENTAL = '0'
  $env:CARGO_TARGET_DIR = Join-Path $root 'target'
  $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER = $env:CC
  $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUSTFLAGS = '-C link-self-contained=no -C target-feature=+crt-static'

  $env:CMAKE_GENERATOR = 'Ninja'
  $env:CMAKE_TOOLCHAIN_FILE = (Join-Path $root 'llvm-mingw.cmake').Replace('\', '/')
  @'
set(CMAKE_C_COMPILER "$ENV{CC}")
set(CMAKE_CXX_COMPILER "$ENV{CXX}")
set(CMAKE_ASM_COMPILER "$ENV{CC}")
set(CMAKE_AR "$ENV{AR}")
set(CMAKE_RANLIB "$ENV{RANLIB}")
set(CMAKE_RC_COMPILER "$ENV{LLVM_MINGW_BIN}/x86_64-w64-mingw32-windres.exe")
set(CMAKE_PROJECT_wamrvm_INCLUDE "${CMAKE_CURRENT_LIST_DIR}/wamr-asm.cmake")
'@ | Set-Content -LiteralPath $env:CMAKE_TOOLCHAIN_FILE
  @'
if(MINGW)
  macro(enable_language language)
    if("${language}" STREQUAL "ASM_MASM")
      _enable_language(ASM)
    else()
      _enable_language(${ARGV})
    endif()
  endmacro()
endif()
'@ | Set-Content -LiteralPath (Join-Path $root 'wamr-asm.cmake')

  $env:THINPACK_UPSTREAM_NOTICES = (New-Item -ItemType Directory -Path "$root/notices").FullName
  foreach ($component in @("lld", "libcxx", "libcxxabi", "libunwind", "compiler-rt")) {
    Invoke-WebRequest -Uri "https://raw.githubusercontent.com/llvm/llvm-project/llvmorg-23.1.6/$component/LICENSE.TXT" `
      -OutFile "$env:THINPACK_UPSTREAM_NOTICES/$component.txt"
  }
  Invoke-WebRequest -Uri 'https://raw.githubusercontent.com/simd-everywhere/simde/v0.8.2/COPYING' `
    -OutFile "$env:THINPACK_UPSTREAM_NOTICES/SIMDe-COPYING"

  rustup run $toolchain cargo build --locked --jobs 4 --release --target $target --package xtask --package thinpack-cli
  $xtask = Join-Path $env:CARGO_TARGET_DIR "$target/release/xtask.exe"
  & $xtask dist --target $target --backend quickjs --out $Out
} finally {
  Remove-Item -LiteralPath $root -Recurse -Force
}
