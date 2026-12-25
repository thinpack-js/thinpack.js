#!/usr/bin/env python3
"""Fetch and build the pinned WAMR shared or static library for a link kit."""

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tarfile
import tempfile
import urllib.request


ROOT = Path(__file__).resolve().parents[2]
WAMR_NAME = "wamr-2.4.6"
WAMR_URL = (
    "https://github.com/bytecodealliance/wasm-micro-runtime/archive/"
    "0fa421193212b3fb45c7f59ec53662cc2851fcc7.tar.gz"
)
WAMR_SHA256 = "b88e781ec4b27fc568de0f758a87dd1be13e8b275efaa32bcf9d5046493dc9e7"
SIMDE_NAME = "simde-0.8.2"
SIMDE_URL = "https://github.com/simd-everywhere/simde/archive/refs/tags/v0.8.2.tar.gz"
SIMDE_SHA256 = "ed2a3268658f2f2a9b5367628a85ccd4cf9516460ed8604eed369653d49b25fb"


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def download(url, digest, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.is_file() and sha256(destination) == digest:
        return
    temporary = destination.with_name(destination.name + f".{os.getpid()}.tmp")
    try:
        request = urllib.request.Request(url, headers={"User-Agent": "thinpack-link-kit"})
        with urllib.request.urlopen(request, timeout=180) as response, temporary.open("wb") as output:
            shutil.copyfileobj(response, output)
        if sha256(temporary) != digest:
            raise ValueError(f"{url}: downloaded archive checksum mismatch")
        temporary.replace(destination)
    finally:
        temporary.unlink(missing_ok=True)


def source_tree(name, url, digest, cache):
    archive = cache / f"{name}.tar.gz"
    download(url, digest, archive)
    root = cache / f"{name}-{digest[:16]}"
    if root.is_dir():
        return root
    scratch = Path(tempfile.mkdtemp(prefix=f".{name}-", dir=cache))
    try:
        with tarfile.open(archive, "r:gz") as file:
            if sys.version_info >= (3, 12):
                file.extractall(scratch, filter="data")
            else:
                file.extractall(scratch)
        members = [path for path in scratch.iterdir() if path.is_dir()]
        if len(members) != 1:
            raise ValueError(f"{archive}: expected one top-level directory")
        members[0].rename(root)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    return root


def platform_for(target, *, static=False):
    if target.endswith("-unknown-linux-gnu"):
        return "linux"
    if static and target.endswith("-unknown-linux-musl"):
        return "linux"
    if target.endswith("-apple-darwin"):
        return "darwin"
    if target == "x86_64-pc-windows-gnullvm":
        return "windows"
    return None


def wamr_target(target):
    if target.startswith("x86_64-"):
        return "X86_64"
    if target.startswith("aarch64-"):
        return "AARCH64"
    raise ValueError(f"unsupported WAMR target {target}")


def run_quiet(arguments):
    result = sp.run(arguments, text=True, capture_output=True)
    if result.returncode != 0:
        sys.stderr.write(result.stdout)
        sys.stderr.write(result.stderr)
        raise sp.CalledProcessError(result.returncode, arguments)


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
        target.write_text(source.replace(old_text, new_text), encoding="utf-8")


def patched_source_tree(wamr_root, cache):
    patches = sorted((ROOT / "scripts/link-kit/wamr").glob("*.patch"))
    if not patches:
        return wamr_root
    digest = hashlib.sha256(wamr_root.name.encode())
    for patch in patches:
        digest.update(patch.read_bytes())
    patched_root = cache / f"{wamr_root.name}-patched-{digest.hexdigest()[:16]}"
    if patched_root.is_dir():
        return patched_root
    scratch = Path(tempfile.mkdtemp(prefix=f".{patched_root.name}-", dir=cache))
    try:
        source = scratch / "source"
        shutil.copytree(wamr_root, source, symlinks=True)
        for patch in patches:
            apply_patch(source, patch)
        source.rename(patched_root)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    return patched_root


def build(kit, target, *, copy_notices=True, static=False):
    platform = platform_for(target, static=static)
    if platform is None:
        return None
    cache = Path(os.environ.get("THINPACK_WAMR_CACHE", Path.home() / ".cache" / "thinpack-wamr"))
    cache.mkdir(parents=True, exist_ok=True)
    wamr_source = os.environ.get("THINPACK_WAMR_SOURCE")
    simde_source = os.environ.get("THINPACK_SIMDE_SOURCE")
    wamr_root = Path(wamr_source) if wamr_source else source_tree(WAMR_NAME, WAMR_URL, WAMR_SHA256, cache)
    simde_root = Path(simde_source) if simde_source else source_tree(SIMDE_NAME, SIMDE_URL, SIMDE_SHA256, cache)
    wamr_root = patched_source_tree(wamr_root, cache)
    if not (wamr_root / "build-scripts/runtime_lib.cmake").is_file():
        raise ValueError(f"{wamr_root}: not a WAMR source tree")
    if not (simde_root / "simde").is_dir():
        raise ValueError(f"{simde_root}: not a SIMDe source tree")

    with tempfile.TemporaryDirectory(prefix="thinpack-wamr-") as scratch:
        build_dir = Path(scratch) / "build"
        options = [
            "cmake",
            "-S", str(ROOT / "scripts/link-kit/wamr"),
            "-B", str(build_dir),
            "-DCMAKE_BUILD_TYPE=MinSizeRel",
            f"-DTHINPACK_WAMR_STATIC={'ON' if static else 'OFF'}",
            f"-DWAMR_ROOT_DIR={wamr_root}",
            f"-DSIMDE_ROOT_DIR={simde_root}",
            f"-DWAMR_BUILD_PLATFORM={platform}",
            f"-DWAMR_BUILD_TARGET={wamr_target(target)}",
        ]
        generator = os.environ.get("CMAKE_GENERATOR")
        if generator:
            options.extend(["-G", generator])
        if platform == "windows":
            options.append(
                f"-DCMAKE_PROJECT_thinpack_wamr_INCLUDE={(ROOT / 'scripts/link-kit/wamr-asm.cmake').as_posix()}"
            )
            if not static:
                compiler = os.environ.get("CC") or "x86_64-w64-mingw32-clang"
                archive = Path(sp.check_output(
                    [compiler, "--print-file-name=libwinpthread.a"], text=True).strip())
                if not archive.is_absolute() or not archive.is_file():
                    raise ValueError(f"cannot locate LLVM-MinGW static winpthreads archive via {compiler}")
                options.append(f"-DWAMR_WINPTHREAD_LIBRARY={archive.as_posix()}")
            toolchain = os.environ.get("CMAKE_TOOLCHAIN_FILE")
            if toolchain:
                options.append(f"-DCMAKE_TOOLCHAIN_FILE={Path(toolchain).as_posix()}")
        run_quiet(options)
        jobs = os.environ.get("CARGO_BUILD_JOBS", "4")
        run_quiet(
            ["cmake", "--build", str(build_dir), "--config", "MinSizeRel", "--parallel", jobs]
        )
        if static:
            name = "libiwasm.a"
            candidates = sorted(build_dir.rglob(name))
            subdir = "inputs"
        elif platform == "windows":
            name = "iwasm.dll"
            candidates = sorted(build_dir.rglob(name))
            subdir = "lib"
        elif platform == "darwin":
            name = "libiwasm.dylib"
            candidates = sorted(build_dir.rglob(name))
            subdir = "lib"
        else:
            name = "libiwasm.so"
            candidates = sorted(build_dir.rglob(name))
            subdir = "lib"
        if not candidates:
            raise ValueError(f"WAMR build did not produce {name}")
        destination = Path(kit) / subdir / name
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(candidates[0], destination)
        if not static and platform == "darwin":
            # Arm64's linker ad-hoc signs the dylib already, so `codesign --force`
            # prints "replacing existing signature" to stderr. Cargo forwards the
            # linker driver's stderr as a warning, which release builds deny;
            # silence the expected notice while still failing on a real error.
            sp.run(
                ["/usr/bin/codesign", "--force", "--sign", "-", str(destination)],
                check=True,
                stdout=sp.DEVNULL,
                stderr=sp.DEVNULL,
            )
    if copy_notices:
        licenses = Path(kit) / "licenses"
        for source, relative in (
            (wamr_root / "LICENSE", "wamr/LICENSE"),
            (wamr_root / "ATTRIBUTIONS.md", "wamr/ATTRIBUTIONS.md"),
            (simde_root / "COPYING", "simde/COPYING"),
        ):
            if source.is_file():
                target_path = licenses / relative
                target_path.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(source, target_path)
    return destination


def build_static(kit, target, *, copy_notices=True):
    """Build the static `libiwasm.a` archive for a link kit."""
    return build(kit, target, copy_notices=copy_notices, static=True)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kit", required=True, help="Output link-kit directory")
    parser.add_argument("--target", required=True, help="Rust target triple")
    parser.add_argument(
        "--static",
        action="store_true",
        help="Build static inputs/libiwasm.a instead of a shared library",
    )
    parser.add_argument(
        "--no-notices",
        action="store_true",
        help="Skip copying WAMR/SIMDe license notices",
    )
    args = parser.parse_args(argv)
    output = build(
        args.kit,
        args.target,
        copy_notices=not args.no_notices,
        static=args.static,
    )
    if output is not None:
        print(output)


if __name__ == "__main__":
    main()
