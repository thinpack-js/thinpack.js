#!/usr/bin/env python3
"""Fetch, patch, build, verify, and cache a standalone static slim LLD 23.1.8 host linker."""

import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess as sp
import sys
import tarfile
import tempfile
import time
import urllib.request


ROOT = Path(__file__).resolve().parents[2]
PATCH_DIR = ROOT / "scripts/link-kit/lld"
STUBS_DIR = PATCH_DIR / "stubs"

CACHE_SCHEMA_VERSION = "v1"

LLVM_VERSION = "23.1.8"
LLVM_NAME = f"llvm-project-{LLVM_VERSION}.src"
LLVM_URL = (
    f"https://github.com/llvm/llvm-project/releases/download/"
    f"llvmorg-{LLVM_VERSION}/{LLVM_NAME}.tar.xz"
)
LLVM_SHA256 = "3c29e3e3f31b01df916fabbbf3590bb1901e6e88f96daa1891f9722a33916433"
LLVM_EXTRACT_PREFIXES = (
    f"{LLVM_NAME}/cmake/",
    f"{LLVM_NAME}/llvm/",
    f"{LLVM_NAME}/lld/",
    f"{LLVM_NAME}/libc/",
    f"{LLVM_NAME}/libunwind/include/",
    f"{LLVM_NAME}/third-party/",
)
LLVM_EXTRACT_FILES = frozenset({f"{LLVM_NAME}/LICENSE.TXT"})
LLVM_EXCLUDE_PREFIXES = (
    f"{LLVM_NAME}/llvm/test/",
    f"{LLVM_NAME}/llvm/unittests/",
    f"{LLVM_NAME}/llvm/docs/",
    f"{LLVM_NAME}/llvm/examples/",
    f"{LLVM_NAME}/llvm/benchmarks/",
    f"{LLVM_NAME}/lld/test/",
    f"{LLVM_NAME}/lld/unittests/",
    f"{LLVM_NAME}/libc/test/",
    f"{LLVM_NAME}/libc/docs/",
    f"{LLVM_NAME}/libc/benchmarks/",
    f"{LLVM_NAME}/third-party/unittest/",
    f"{LLVM_NAME}/third-party/benchmark/",
)

ZLIB_VERSION = "1.3.1"
ZLIB_NAME = f"zlib-{ZLIB_VERSION}"
ZLIB_URL = f"https://github.com/madler/zlib/releases/download/v{ZLIB_VERSION}/{ZLIB_NAME}.tar.gz"
ZLIB_SHA256 = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"

LINUX_ALLOWED_NEEDED = frozenset({
    "libc.so.6",
    "libm.so.6",
    "libpthread.so.0",
    "libdl.so.2",
    "librt.so.1",
    "ld-linux-x86-64.so.2",
    "ld-linux-aarch64.so.1",
})
DARWIN_ALLOWED_DYLIBS = frozenset({
    "/usr/lib/libSystem.B.dylib",
    "/usr/lib/libc++.1.dylib",
    "/usr/lib/libz.1.dylib",
})
WINDOWS_FORBIDDEN_DLL_RE = re.compile(
    r"^(vcruntime|msvcp\d|msvcr[\dt]|concrt|ucrtbased|libllvm|libc\+\+|libunwind|libwinpthread|zlib)",
    re.I,
)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def platform_for(target):
    if target.endswith("-unknown-linux-gnu"):
        return "linux"
    if target.endswith("-apple-darwin"):
        return "darwin"
    if target == "x86_64-pc-windows-gnullvm":
        return "windows"
    raise ValueError(f"unsupported slim LLD host target: {target}")


def exe_name(platform):
    return "lld.exe" if platform == "windows" else "lld"


def download(url, digest, destination, *, max_attempts=4):
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.is_file() and sha256(destination) == digest:
        return
    for attempt in range(1, max_attempts + 1):
        temporary = destination.with_name(f"{destination.name}.{os.getpid()}.tmp")
        try:
            request = urllib.request.Request(url, headers={"User-Agent": "thinpack-link-kit"})
            with urllib.request.urlopen(request, timeout=300) as response, temporary.open("wb") as output:
                shutil.copyfileobj(response, output)
            actual = sha256(temporary)
            if actual != digest:
                raise ValueError(f"{url}: SHA-256 mismatch (expected {digest}, got {actual})")
            temporary.replace(destination)
            return
        except Exception:
            temporary.unlink(missing_ok=True)
            if attempt == max_attempts:
                raise
            time.sleep(2 ** attempt)


def extract_llvm_subset(archive, dest):
    """Extract only the subdirectories required to configure and build lld."""
    dest.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive, "r:xz") as tf:
        selected = []
        for member in tf.getmembers():
            name = member.name.lstrip("./")
            if name.startswith(LLVM_EXCLUDE_PREFIXES):
                continue
            if name in LLVM_EXTRACT_FILES or name.startswith(LLVM_EXTRACT_PREFIXES):
                selected.append(member)
        if sys.version_info >= (3, 12):
            tf.extractall(dest, members=selected, filter="data")
        else:
            tf.extractall(dest, members=selected)
    root = dest / LLVM_NAME
    if not (root / "llvm/CMakeLists.txt").is_file() or not (root / "lld/CMakeLists.txt").is_file():
        raise ValueError(f"{archive}: extracted LLVM tree is incomplete")
    return root


def extract_tar_gz(archive, dest, expected_dir):
    dest.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive, "r:gz") as tf:
        if sys.version_info >= (3, 12):
            tf.extractall(dest, filter="data")
        else:
            tf.extractall(dest)
    root = dest / expected_dir
    if not root.is_dir():
        raise ValueError(f"{archive}: missing expected directory {expected_dir}")
    return root


def apply_patch(source_root, patch):
    lines = patch.read_text(encoding="utf-8").splitlines()
    index = 0
    target = None
    while index < len(lines):
        line = lines[index]
        if line.startswith("+++ b/"):
            target = source_root / line[6:]
            index += 1
            continue
        if not line.startswith("@@ "):
            index += 1
            continue
        if target is None:
            raise ValueError(f"{patch}: hunk before file header")
        index += 1
        old_lines = []
        new_lines = []
        while index < len(lines):
            hunk_line = lines[index]
            if hunk_line.startswith(("@@ ", "--- ", "+++ ", "diff --git ")):
                break
            if hunk_line.startswith("\\ No newline"):
                index += 1
                continue
            prefix = hunk_line[:1]
            text = hunk_line[1:]
            if prefix == " ":
                old_lines.append(text)
                new_lines.append(text)
            elif prefix == "-":
                old_lines.append(text)
            elif prefix == "+":
                new_lines.append(text)
            elif hunk_line == "":
                old_lines.append("")
                new_lines.append("")
            else:
                raise ValueError(f"{patch}: malformed hunk line {hunk_line!r}")
            index += 1
        old_text = "\n".join(old_lines) + "\n"
        new_text = "\n".join(new_lines) + "\n"
        source = target.read_text(encoding="utf-8")
        if source.count(old_text) != 1:
            raise ValueError(f"{patch}: hunk does not match {target} exactly once")
        target.write_text(source.replace(old_text, new_text, 1), encoding="utf-8", newline="\n")


def apply_lld_patches(llvm_root):
    lld_root = llvm_root / "lld"
    for stub in sorted(STUBS_DIR.rglob("*")):
        if stub.is_file():
            rel = stub.relative_to(STUBS_DIR)
            dest = lld_root / rel
            if not dest.is_file():
                raise ValueError(f"stub target missing in upstream LLD tree: {dest}")
            shutil.copyfile(stub, dest)
    for patch in sorted(PATCH_DIR.glob("*.patch")):
        apply_patch(llvm_root, patch)


def sanitized_env():
    """Strip target-kit compiler flags and capture hooks before running host CMake."""
    drop = {"CFLAGS", "CXXFLAGS", "LDFLAGS", "THINPACK_KIT_CAPTURE"}
    return {k: v for k, v in os.environ.items() if k not in drop}


def run_checked(args, *, env=None, quiet=False):
    if quiet:
        result = sp.run(args, text=True, capture_output=True, env=env)
        if result.returncode != 0:
            sys.stderr.write(result.stdout)
            sys.stderr.write(result.stderr)
            raise sp.CalledProcessError(result.returncode, args)
        return result.stdout
    sp.run(args, check=True, env=env)
    return ""


def host_abi_fingerprint(platform):
    """Distinguish host C library / OS ABIs when sharing a local cache directory."""
    if platform == "linux":
        try:
            return sp.check_output(["getconf", "GNU_LIBC_VERSION"], text=True).strip()
        except (OSError, sp.CalledProcessError):
            try:
                return sp.check_output(["ldd", "--version"], text=True).splitlines()[0].strip()
            except (OSError, sp.CalledProcessError):
                return "linux-unknown"
    if platform == "darwin":
        return "darwin-11.0"
    return "windows-gnullvm-ucrt"


def cache_key(target, platform):
    digest = hashlib.sha256()
    for token in (
        CACHE_SCHEMA_VERSION,
        LLVM_VERSION,
        LLVM_SHA256,
        ZLIB_VERSION,
        ZLIB_SHA256,
        target,
        host_abi_fingerprint(platform),
    ):
        digest.update(token.encode("utf-8"))
        digest.update(b"\0")
    digest.update(Path(__file__).read_bytes())
    digest.update(b"\0")
    for path in sorted(PATCH_DIR.rglob("*")):
        if path.is_file():
            digest.update(path.relative_to(PATCH_DIR).as_posix().encode("utf-8"))
            digest.update(b"\0")
            digest.update(path.read_bytes())
            digest.update(b"\0")
    return f"{target}-{digest.hexdigest()[:16]}"


def cmake_generator_args():
    generator = os.environ.get("CMAKE_GENERATOR")
    if generator:
        return ["-G", generator]
    if shutil.which("ninja"):
        return ["-G", "Ninja"]
    return []


def parallel_jobs():
    value = os.environ.get("THINPACK_LLD_JOBS", "").strip()
    if value:
        return value
    return str(os.cpu_count() or 4)


def find_system_static_zlib():
    """Locate system static libz.a + zlib.h + license on Linux (e.g. Debian zlib1g-dev)."""
    cc = os.environ.get("CC") or shutil.which("cc") or shutil.which("gcc") or shutil.which("clang")
    if not cc:
        return None
    try:
        raw = sp.check_output([cc, "-print-file-name=libz.a"], text=True).strip()
    except (OSError, sp.CalledProcessError):
        return None
    lib = Path(raw)
    header = Path("/usr/include/zlib.h")
    if not lib.is_absolute() or not lib.is_file() or not header.is_file():
        return None
    license_candidates = (
        Path("/usr/share/doc/zlib1g-dev/copyright"),
        Path("/usr/share/licenses/zlib/LICENSE"),
        Path("/usr/share/licenses/zlib-static/LICENSE"),
    )
    license_path = next((p for p in license_candidates if p.is_file()), None)
    if license_path is None:
        return None
    return lib, header.parent, license_path


def build_static_zlib(scratch, platform, env, jobs):
    """Fetch and build pinned upstream zlib 1.3.1 as a static archive."""
    source_override = os.environ.get("THINPACK_ZLIB_SOURCE")
    if source_override:
        # Copy so zlib's CMakeLists zconf.h rename never mutates a caller-provided tree.
        zlib_src = scratch / ZLIB_NAME
        shutil.copytree(Path(source_override), zlib_src)
    else:
        tarball_dir = Path(os.environ.get("THINPACK_LLD_TARBALL_CACHE") or (scratch / "tarballs"))
        archive = tarball_dir / f"{ZLIB_NAME}.tar.gz"
        download(ZLIB_URL, ZLIB_SHA256, archive)
        zlib_src = extract_tar_gz(archive, scratch / "zlib-extract", ZLIB_NAME)

    build_dir = scratch / "zlib-build"
    options = [
        "cmake",
        "-S", str(zlib_src),
        "-B", str(build_dir),
        *cmake_generator_args(),
        "-DCMAKE_POLICY_VERSION_MINIMUM=3.5",
        "-DCMAKE_BUILD_TYPE=MinSizeRel",
        "-DZLIB_BUILD_EXAMPLES=OFF",
        "-DCMAKE_C_FLAGS=-ffunction-sections -fdata-sections -fno-unwind-tables -fno-asynchronous-unwind-tables",
    ]
    toolchain = os.environ.get("CMAKE_TOOLCHAIN_FILE")
    if platform == "windows" and toolchain:
        options.append(f"-DCMAKE_TOOLCHAIN_FILE={Path(toolchain).as_posix()}")

    run_checked(options, env=env, quiet=True)
    run_checked(
        ["cmake", "--build", str(build_dir), "--target", "zlibstatic", "--parallel", jobs],
        env=env,
        quiet=True,
    )

    candidates = [
        p for pattern in ("libz.a", "libzlibstatic.a", "zlibstatic.lib")
        for p in sorted(build_dir.rglob(pattern))
    ]
    if not candidates:
        raise ValueError("static zlib build did not produce a static archive")
    prefix = scratch / "zlib-prefix"
    inc = prefix / "include"
    lib_dir = prefix / "lib"
    inc.mkdir(parents=True)
    lib_dir.mkdir(parents=True)
    shutil.copyfile(zlib_src / "zlib.h", inc / "zlib.h")
    shutil.copyfile(build_dir / "zconf.h", inc / "zconf.h")
    lib_dest = lib_dir / "libz.a"
    shutil.copyfile(candidates[0], lib_dest)
    license_file = zlib_src / "LICENSE"
    return lib_dest, inc, (license_file if license_file.is_file() else None)


def resolve_darwin_sdk():
    sdkroot = os.environ.get("SDKROOT")
    if sdkroot:
        return Path(sdkroot)
    try:
        raw = sp.check_output(["/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-path"], text=True).strip()
        return Path(raw) if raw else None
    except (OSError, sp.CalledProcessError):
        return None


def resolve_zlib(scratch, platform, env, jobs):
    """Return (extra_cmake_args, zlib_license_path_or_None)."""
    if platform == "darwin":
        # macOS ships /usr/lib/libz.1.dylib in the dyld shared cache; pin the SDK
        # stub so Homebrew/MacPorts/Nix cannot shadow Apple's system zlib.
        args = ["-DLLVM_ENABLE_ZLIB=FORCE_ON"]
        sdk = resolve_darwin_sdk()
        if sdk is not None:
            tbd = sdk / "usr/lib/libz.tbd"
            inc = sdk / "usr/include"
            if tbd.is_file() and (inc / "zlib.h").is_file():
                args.extend([
                    f"-DZLIB_LIBRARY={tbd.as_posix()}",
                    f"-DZLIB_INCLUDE_DIR={inc.as_posix()}",
                ])
        return args, None
    if platform == "linux":
        system_zlib = find_system_static_zlib()
        if system_zlib is not None:
            lib_path, inc_dir, license_path = system_zlib
            return [
                "-DLLVM_ENABLE_ZLIB=FORCE_ON",
                f"-DZLIB_LIBRARY={lib_path.as_posix()}",
                f"-DZLIB_INCLUDE_DIR={inc_dir.as_posix()}",
            ], license_path
    lib_path, inc_dir, license_path = build_static_zlib(scratch, platform, env, jobs)
    return [
        "-DLLVM_ENABLE_ZLIB=FORCE_ON",
        f"-DZLIB_LIBRARY={lib_path.as_posix()}",
        f"-DZLIB_INCLUDE_DIR={inc_dir.as_posix()}",
    ], license_path


def strip_and_sign(binary, platform):
    if platform == "linux":
        strip_tool = shutil.which("strip") or shutil.which("llvm-strip")
        if not strip_tool:
            raise ValueError("missing strip / llvm-strip to strip host lld")
        run_checked([strip_tool, "--strip-all", str(binary)], quiet=True)
    elif platform == "darwin":
        run_checked(["/usr/bin/strip", str(binary)], quiet=True)
        run_checked(["/usr/bin/codesign", "--force", "--sign", "-", str(binary)], quiet=True)
    elif platform == "windows":
        llvm_bin = os.environ.get("LLVM_MINGW_BIN")
        strip_tool = (
            str(Path(llvm_bin) / "llvm-strip.exe")
            if llvm_bin and (Path(llvm_bin) / "llvm-strip.exe").is_file()
            else (shutil.which("llvm-strip") or shutil.which("strip"))
        )
        if not strip_tool:
            raise ValueError("missing llvm-strip.exe to strip host lld.exe")
        run_checked([strip_tool, "--strip-all", str(binary)], quiet=True)


def verify_binary(binary, platform):
    """Verify binary dynamic dependencies and multi-flavor driver dispatch."""
    if not binary.is_file():
        raise ValueError(f"host lld binary missing: {binary}")

    if platform == "linux":
        output = sp.check_output(
            ["readelf", "-d", str(binary)],
            text=True,
            env={**os.environ, "LC_ALL": "C"},
        )
        needed = set(re.findall(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]", output))
        if not needed:
            raise ValueError(f"{binary}: could not parse any ELF NEEDED entries from readelf -d")
        unexpected = needed - LINUX_ALLOWED_NEEDED
        if unexpected:
            raise ValueError(
                f"{binary}: unexpected Linux shared library dependencies {sorted(unexpected)} "
                f"(allowed: {sorted(LINUX_ALLOWED_NEEDED)})"
            )
    elif platform == "darwin":
        output = sp.check_output(["/usr/bin/otool", "-L", str(binary)], text=True)
        deps = set()
        for line in output.splitlines()[1:]:
            stripped = line.strip()
            if stripped:
                deps.add(stripped.split(" (", 1)[0])
        if not deps:
            raise ValueError(f"{binary}: could not parse any Darwin dylib dependencies from otool -L")
        unexpected = deps - DARWIN_ALLOWED_DYLIBS
        if unexpected:
            raise ValueError(
                f"{binary}: unexpected Darwin dylib dependencies {sorted(unexpected)} "
                f"(allowed: {sorted(DARWIN_ALLOWED_DYLIBS)})"
            )
        run_checked(["/usr/bin/codesign", "--verify", "--strict", str(binary)], quiet=True)
    elif platform == "windows":
        llvm_bin = Path(os.environ["LLVM_MINGW_BIN"]).resolve(strict=True)
        readobj = llvm_bin / "llvm-readobj.exe"
        system = Path(os.environ["SystemRoot"]) / "System32"
        output = sp.check_output([str(readobj), "--coff-imports", str(binary)], text=True)
        imports = {dll.lower() for dll in re.findall(r"^\s*Name: (\S+\.dll)$", output, re.M | re.I)}
        if not imports:
            raise ValueError(f"{binary}: could not parse any PE DLL imports from llvm-readobj")
        for dll in imports:
            if WINDOWS_FORBIDDEN_DLL_RE.match(dll):
                raise ValueError(f"{binary}: forbidden runtime/LLVM DLL import {dll}")
            if not dll.startswith(("api-ms-", "ext-ms-")) and not (system / dll).is_file():
                raise ValueError(f"{binary}: non-System32 DLL import {dll}")

    # Verify ELF/MinGW, Darwin, and COFF drivers respond cleanly with an empty library env.
    clean_env = {"SystemRoot": os.environ["SystemRoot"]} if platform == "windows" else {}
    for flavor in ("gnu", "darwin", "link"):
        version = sp.check_output(
            [str(binary), "-flavor", flavor, "--version"], text=True, env=clean_env
        )
        if "LLD" not in version:
            raise ValueError(f"{binary} -flavor {flavor} --version returned unexpected output: {version!r}")


def compile_lld(target, platform, cache_entry):
    env = sanitized_env()
    jobs = parallel_jobs()
    cache_entry.parent.mkdir(parents=True, exist_ok=True)
    tmp_parent = os.environ.get("THINPACK_LLD_TMPDIR") or str(cache_entry.parent)

    with tempfile.TemporaryDirectory(prefix=".thinpack-lld-", dir=tmp_parent) as scratch_name:
        scratch = Path(scratch_name)
        source_override = os.environ.get("THINPACK_LLVM_SOURCE")
        if source_override:
            orig = Path(source_override).resolve(strict=True)
            llvm_root = scratch / LLVM_NAME
            llvm_root.mkdir()
            for item in ("cmake", "llvm", "libc", "libunwind", "third-party", "LICENSE.TXT"):
                src_item = orig / item
                if src_item.exists():
                    if platform == "windows":
                        if src_item.is_dir():
                            shutil.copytree(src_item, llvm_root / item)
                        else:
                            shutil.copyfile(src_item, llvm_root / item)
                    else:
                        (llvm_root / item).symlink_to(src_item)
            shutil.copytree(orig / "lld", llvm_root / "lld")
        else:
            tarball_dir = Path(os.environ.get("THINPACK_LLD_TARBALL_CACHE") or (scratch / "tarballs"))
            archive = tarball_dir / f"{LLVM_NAME}.tar.xz"
            download(LLVM_URL, LLVM_SHA256, archive)
            llvm_root = extract_llvm_subset(archive, scratch / "src")

        apply_lld_patches(llvm_root)
        zlib_cmake_args, zlib_license = resolve_zlib(scratch, platform, env, jobs)

        c_flags = "-ffunction-sections -fdata-sections -fno-unwind-tables -fno-asynchronous-unwind-tables"
        if platform == "linux":
            exe_ldflags = "-static-libstdc++ -static-libgcc -Wl,--gc-sections"
        elif platform == "darwin":
            exe_ldflags = "-Wl,-dead_strip"
        else:
            exe_ldflags = "-static -Wl,--gc-sections"

        build_dir = scratch / "build"
        cmake_args = [
            "cmake",
            "-S", str(llvm_root / "llvm"),
            "-B", str(build_dir),
            *cmake_generator_args(),
            f"-DPython3_EXECUTABLE={Path(sys.executable).as_posix()}",
            "-DCMAKE_BUILD_TYPE=MinSizeRel",
            f"-DCMAKE_C_FLAGS={c_flags}",
            f"-DCMAKE_CXX_FLAGS={c_flags}",
            f"-DCMAKE_EXE_LINKER_FLAGS={exe_ldflags}",
            "-DLLVM_ENABLE_PROJECTS=lld",
            "-DLLVM_TARGETS_TO_BUILD=",
            "-DLLVM_BUILD_LLVM_DYLIB=OFF",
            "-DLLVM_LINK_LLVM_DYLIB=OFF",
            "-DLLVM_BUILD_TOOLS=OFF",
            "-DLLVM_INCLUDE_TOOLS=ON",
            "-DLLVM_INCLUDE_UTILS=OFF",
            "-DLLVM_INCLUDE_TESTS=OFF",
            "-DLLVM_INCLUDE_BENCHMARKS=OFF",
            "-DLLVM_INCLUDE_EXAMPLES=OFF",
            "-DLLVM_INCLUDE_DOCS=OFF",
            "-DLLVM_ENABLE_ASSERTIONS=OFF",
            "-DLLVM_ENABLE_BACKTRACES=OFF",
            "-DLLVM_ENABLE_CRASH_OVERRIDES=OFF",
            "-DLLVM_ENABLE_PLUGINS=OFF",
            "-DLLVM_EXPORT_SYMBOLS_FOR_PLUGINS=OFF",
            "-DLLVM_ENABLE_BINDINGS=OFF",
            "-DLLVM_ENABLE_OCAMLDOC=OFF",
            "-DLLVM_ENABLE_ZSTD=OFF",
            "-DLLVM_ENABLE_LIBXML2=OFF",
            "-DLLVM_ENABLE_LIBEDIT=OFF",
            "-DLLVM_ENABLE_LIBPFM=OFF",
            "-DLLVM_ENABLE_TERMINFO=OFF",
            "-DLLVM_ENABLE_CURL=OFF",
            "-DLLVM_ENABLE_HTTPLIB=OFF",
            "-DLLVM_ENABLE_Z3_SOLVER=OFF",
            "-DLLVM_ENABLE_DIA_SDK=OFF",
            "-DLLVM_ENABLE_TELEMETRY=OFF",
            "-DLLVM_ENABLE_RPMALLOC=OFF",
            *zlib_cmake_args,
        ]
        if platform == "darwin":
            arch = "arm64" if target.startswith("aarch64-") else "x86_64"
            cmake_args.extend([
                f"-DCMAKE_OSX_ARCHITECTURES={arch}",
                "-DCMAKE_OSX_DEPLOYMENT_TARGET=11.0",
            ])
        elif platform == "windows":
            toolchain = os.environ.get("CMAKE_TOOLCHAIN_FILE")
            if toolchain:
                cmake_args.append(f"-DCMAKE_TOOLCHAIN_FILE={Path(toolchain).as_posix()}")

        print(f"Building slim standalone LLD {LLVM_VERSION} for {target} (jobs={jobs})...", flush=True)
        run_checked(cmake_args, env=env, quiet=True)
        run_checked(
            ["cmake", "--build", str(build_dir), "--target", "lld", "--parallel", jobs],
            env=env,
            quiet=True,
        )

        built = build_dir / "bin" / exe_name(platform)
        if not built.is_file():
            raise ValueError(f"slim LLD build did not produce {built}")
        strip_and_sign(built, platform)
        verify_binary(built, platform)

        # Populate binary-only cache entry atomically.
        cache_entry.parent.mkdir(parents=True, exist_ok=True)
        stage = Path(tempfile.mkdtemp(prefix=f".{cache_entry.name}-", dir=cache_entry.parent))
        try:
            (stage / "bin").mkdir()
            shutil.copy2(built, stage / "bin" / exe_name(platform))
            llvm_lic = stage / "licenses/llvm"
            llvm_lic.mkdir(parents=True)
            shutil.copyfile(llvm_root / "LICENSE.TXT", llvm_lic / "LICENSE.TXT")
            shutil.copyfile(llvm_root / "lld/LICENSE.TXT", llvm_lic / "lld-LICENSE.TXT")
            if zlib_license is not None and zlib_license.is_file():
                zlib_lic = stage / "licenses/zlib"
                zlib_lic.mkdir(parents=True)
                shutil.copyfile(zlib_license, zlib_lic / "LICENSE")
            if cache_entry.exists():
                shutil.rmtree(stage, ignore_errors=True)
            else:
                stage.rename(cache_entry)
        finally:
            if stage.exists():
                shutil.rmtree(stage, ignore_errors=True)


def install_from_cache(cache_entry, host, platform):
    bin_dir = Path(host) / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    name = exe_name(platform)
    dest = bin_dir / name
    shutil.copy2(cache_entry / "bin" / name, dest)
    licenses_src = cache_entry / "licenses"
    if licenses_src.is_dir():
        shutil.copytree(licenses_src, Path(host) / "licenses", dirs_exist_ok=True)
    verify_binary(dest, platform)
    return dest


def build_host(host, target):
    """Ensure the slim standalone host lld binary and its licenses are staged in `host/`."""
    platform = platform_for(target)
    name = exe_name(platform)
    prebuilt = os.environ.get("THINPACK_LLD_PREBUILT")
    if prebuilt:
        source = Path(prebuilt).resolve(strict=True)
        bin_dir = Path(host) / "bin"
        bin_dir.mkdir(parents=True, exist_ok=True)
        dest = bin_dir / name
        shutil.copy2(source, dest)
        verify_binary(dest, platform)
        return dest

    cache_root = Path(os.environ.get("THINPACK_LLD_CACHE") or (Path.home() / ".cache/thinpack-lld"))
    entry = cache_root / cache_key(target, platform)
    cached_bin = entry / "bin" / name
    if not cached_bin.is_file():
        compile_lld(target, platform, entry)
    return install_from_cache(entry, host, platform)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", required=True, type=Path, help="Output host/ directory")
    parser.add_argument("--target", required=True, help="Host Rust target triple")
    args = parser.parse_args(argv)
    output = build_host(args.host, args.target)
    print(f"{output} ({output.stat().st_size} B)")


if __name__ == "__main__":
    main()
