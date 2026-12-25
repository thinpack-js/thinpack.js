param([Parameter(Mandatory)][string]$Out, [switch]$SkipVerify)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64' -or -not $IsWindows) {
  throw 'The Windows distribution requires a native Windows x64 build host'
}

function Invoke-DownloadWithRetry {
  param(
    [Parameter(Mandatory)][string]$Uri,
    [Parameter(Mandatory)][string]$OutFile,
    [int]$MaxAttempts = 5
  )

  for ($attempt = 1; $attempt -le $MaxAttempts; $attempt++) {
    try {
      Invoke-WebRequest -Uri $Uri -OutFile $OutFile
      return
    } catch {
      $err = $_
      Remove-Item -LiteralPath $OutFile -Force -ErrorAction SilentlyContinue
      $responseProp = $err.Exception.PSObject.Properties['Response']
      $response = if ($null -ne $responseProp) { $responseProp.Value } else { $null }
      $status = if ($null -ne $response -and $null -ne $response.StatusCode) { [int]$response.StatusCode } else { $null }
      $nonRetryable = $null -ne $status -and $status -ge 400 -and $status -lt 500 -and $status -notin @(408, 429)
      if ($nonRetryable -or $attempt -eq $MaxAttempts) {
        throw
      }
      $delay = [int][Math]::Pow(2, $attempt)
      Write-Warning "Download failed ($attempt/$MaxAttempts) for ${Uri}: $($err.Exception.Message). Retrying in ${delay}s..."
      Start-Sleep -Seconds $delay
    }
  }
}

$package = 'llvm-mingw-20261117-ucrt-x86_64'
$scratch = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
$root = (New-Item -ItemType Directory -Path (Join-Path $scratch "thinpack-gnu-pe-$PID")).FullName
try {
  $zip = Join-Path $root "$package.zip"
  Invoke-DownloadWithRetry -Uri "https://github.com/mstorsjo/llvm-mingw/releases/download/20261117/$package.zip" -OutFile $zip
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
  if (-not $env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR = Join-Path $root 'target'
  }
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
'@ | Set-Content -LiteralPath $env:CMAKE_TOOLCHAIN_FILE

  $env:THINPACK_UPSTREAM_NOTICES = (New-Item -ItemType Directory -Path "$root/notices").FullName
  foreach ($component in @("lld", "libcxx", "libcxxabi", "libunwind", "compiler-rt")) {
    Invoke-DownloadWithRetry -Uri "https://raw.githubusercontent.com/llvm/llvm-project/llvmorg-23.1.6/$component/LICENSE.TXT" `
      -OutFile "$env:THINPACK_UPSTREAM_NOTICES/$component.txt"
  }

  rustup run $toolchain cargo build --locked --jobs 4 --release --target $target --package xtask --package thinpack-cli
  $xtask = Join-Path $env:CARGO_TARGET_DIR "$target/release/xtask.exe"
  $distArgs = @("dist", "--target", $target, "--backend", "quickjs", "--out", $Out)
  if ($SkipVerify) { $distArgs += "--skip-verify" }
  & $xtask @distArgs
} finally {
  Remove-Item -LiteralPath $root -Recurse -Force
}
