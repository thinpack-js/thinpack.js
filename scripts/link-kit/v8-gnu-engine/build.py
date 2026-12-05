"""Build the Windows GNU/UCRT V8 diagnostic in a fresh runner temp directory."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tomllib
from urllib.request import urlopen
from zipfile import ZipFile

LANE = Path(__file__).resolve().parent
REPO = LANE.parents[2]
V8_VERSION = "150.4.0"
V8_SHA256 = "42a978ff11f15b24e5c05a7123cf2b68f41e763546699781a924ef4e2cf43a49"
LLVM_VERSION = "20261117"
LLVM_PACKAGE = f"llvm-mingw-{LLVM_VERSION}-ucrt-x86_64"
LLVM_SHA256 = "4d002e330a0f703625aa5ccbc37e96f8f824413e163bfc7336774aabd2c3a412"
TOOLCHAIN = "//build/toolchain/thinpack_win_gnu:x64"


def run(*args, cwd=REPO, capture=False):
    command = [str(arg) for arg in args]
    print(f"[{cwd}] {subprocess.list2cmdline(command)}", flush=True)
    result = subprocess.run(
        command, cwd=cwd, check=True, text=True,
        encoding="utf-8", errors="replace",
        stdout=subprocess.PIPE if capture else None,
    )
    return result.stdout


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def download(url, destination, expected):
    print(f"Downloading {url}", flush=True)
    with urlopen(url, timeout=120) as response, destination.open("wb") as file:
        shutil.copyfileobj(response, file)
    actual = sha256(destination)
    if actual != expected:
        raise ValueError(f"{destination.name} SHA-256 {actual}, expected {expected}")
    print(f"{destination.name} SHA-256 {actual}", flush=True)


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def prepare_source(root, revision):
    if run("git", "rev-parse", "HEAD", capture=True).strip() != revision:
        raise ValueError(f"Expected Thinpack HEAD at {revision}")
    packages = tomllib.loads((REPO / "Cargo.lock").read_text(encoding="utf-8"))
    if not any(
        package["name"] == "v8"
        and package["version"] == V8_VERSION
        and package.get("source") == "registry+https://github.com/rust-lang/crates.io-index"
        and package.get("checksum") == V8_SHA256
        for package in packages["package"]
    ):
        raise ValueError(f"Cargo.lock must pin crates.io v8 {V8_VERSION} at {V8_SHA256}")

    crate = root / f"v8-{V8_VERSION}.crate"
    download(f"https://static.crates.io/crates/v8/{crate.name}", crate, V8_SHA256)
    run("tar.exe", "-xf", crate, "-C", root)
    source = root / f"v8-{V8_VERSION}"
    deps_hash = sha256(source / "v8/DEPS")
    print(f"v8/DEPS SHA-256 {deps_hash}", flush=True)

    patches = [LANE / name for name in (
        "win32-ucrt.patch", "chromium-gn.patch", "win-gnu-export-template.patch",
        "win-gnu-libbase.patch",
    )]
    patch_hashes = {patch.name: sha256(patch) for patch in patches}
    print(f"Patch SHA-256 {patch_hashes}", flush=True)
    run("git", "apply", "--check", "--whitespace=error", *patches, cwd=source)
    run("git", "apply", "--whitespace=error", *patches, cwd=source)
    toolchain_dir = source / "build/toolchain/thinpack_win_gnu"
    toolchain_dir.mkdir()
    shutil.copyfile(LANE / "win-gnu-toolchain.gn", toolchain_dir / "BUILD.gn")
    shutil.copyfile(LANE / "ucrt-probe.cc", source / "ucrt-probe.cc")
    with (source / "BUILD.gn").open("a", encoding="utf-8") as build:
        build.write('\nexecutable("thinpack_ucrt_probe") {\n  sources = [ "ucrt-probe.cc" ]\n}\n')

    (root / "source_root.txt").write_text(str(source) + "\n", encoding="utf-8")
    return source, {
        "schema": 1,
        "product_revision": revision,
        "source_root": str(source),
        "crate_version": V8_VERSION,
        "crate_sha256": V8_SHA256,
        "deps_sha256": deps_hash,
        "patch_sha256": patch_hashes,
    }


def prepare_tools(root, source):
    package = root / f"{LLVM_PACKAGE}.zip"
    download(
        f"https://github.com/mstorsjo/llvm-mingw/releases/download/{LLVM_VERSION}/{package.name}",
        package,
        LLVM_SHA256,
    )
    with ZipFile(package) as archive:
        archive.extractall(root)
    llvm = root / LLVM_PACKAGE
    llvm_bin = llvm / "bin"
    paths = [
        path for path in os.environ["PATH"].split(os.pathsep)
        if "microsoft visual studio" not in path.lower() and "windows kits" not in path.lower()
    ]
    os.environ["PATH"] = os.pathsep.join([str(llvm_bin), *paths])
    for variable in ("INCLUDE", "LIB", "LIBPATH", "CPATH", "CPLUS_INCLUDE_PATH", "C_INCLUDE_PATH"):
        os.environ.pop(variable, None)
    run(llvm_bin / "x86_64-w64-mingw32-clang++.exe", "--version")

    # The crate's downloader resolves the GN and Ninja pins in its own v8/DEPS.
    tools = root / "tools"
    run(sys.executable, "tools/ninja_gn_binaries.py", "--dir", tools, cwd=source, capture=True)
    gn = tools / "gn/gn.exe"
    ninja = tools / "ninja/ninja.exe"
    run(gn, "--version")
    run(ninja, "--version")
    return llvm, gn, ninja


def describe(gn, source, out, label):
    output = run(gn, "desc", out, label, "--format=json", cwd=source, capture=True)
    target = json.loads(output)[label]
    if target["toolchain"] != TOOLCHAIN:
        raise ValueError(f"{label} uses unexpected toolchain {target['toolchain']}")
    return target


def verify_ucrt_pe(readobj, path):
    output = run(readobj, "--file-headers", "--coff-imports", path, capture=True)
    imports = re.findall(r"^\s*Name: (\S+\.dll)$", output, flags=re.M | re.I)
    imported = {name.lower() for name in imports}
    print(f"{path.name} imports {sorted(imported)}", flush=True)
    if (
        "Machine: IMAGE_FILE_MACHINE_AMD64" not in output
        or not any(name == "ucrtbase.dll" or name.startswith("api-ms-win-crt-") for name in imported)
        or any(re.match(r"(?:msvcrt\.dll|(?:msvcr|msvcp|vcruntime|concrt)\d)", name) for name in imported)
    ):
        raise ValueError(f"{path.name} is not an AMD64 PE with UCRT imports")
    return sorted(imported)


def build(root, revision, stage):
    print("Stage 1: verify pinned source and apply patches", flush=True)
    source, metadata = prepare_source(root, revision)
    print("Stage 2: provision pinned native tools", flush=True)
    llvm, gn, ninja = prepare_tools(root, source)
    llvm_bin = llvm / "bin"

    print("Stage 3: generate and inspect the Windows GNU GN graph", flush=True)
    out = source / "out/gnu"
    out.mkdir(parents=True)
    args = (LANE / "args.gn").read_text(encoding="utf-8")
    (out / "args.gn").write_text(f'{args}clang_base_path = "{llvm.as_posix()}"\n', encoding="utf-8")
    run(gn, "gen", out, f"--script-executable={Path(sys.executable).as_posix()}",
        "--fail-on-unused-args", cwd=source)

    target = describe(gn, source, out, "//:rusty_v8")
    snapshot = describe(gn, source, out, "//v8:run_mksnapshot_default")
    write_json(root / "rusty-v8-target.json", target)
    write_json(root / "snapshot-action.json", snapshot)
    required_defines = {"V8_TARGET_OS_WIN", "V8_TARGET_ARCH_X64", "V8_TYPED_ARRAY_MAX_SIZE_IN_HEAP=0"}
    if not required_defines.issubset(target["defines"]):
        raise ValueError("GN rusty_v8 target is missing the expected Windows x64 defines")
    if (
        snapshot["args"][0] != "./mksnapshot.exe"
        or "--target_os=win" not in snapshot["args"]
        or "--target_arch=x64" not in snapshot["args"]
        or "--startup_src" not in snapshot["args"]
    ):
        raise ValueError(f"Unexpected mksnapshot recipe {snapshot['args']}")
    metadata.update({
        "target": "x86_64-pc-windows-gnullvm",
        "toolchain": TOOLCHAIN,
        "llvm_bin": str(llvm_bin),
        "llvm_sha256": LLVM_SHA256,
        "out_dir": str(out),
        "generated_headers": str(out / "gen"),
        "args_gn": str(out / "args.gn"),
        "build_config": str(out / "v8_build_config.json"),
        "target_description": str(root / "rusty-v8-target.json"),
        "snapshot_action": str(root / "snapshot-action.json"),
    })
    run(ninja, "-C", out, "-v", "v8_dump_build_config")
    write_json(root / "engine.json", metadata)
    if stage == "configure":
        return

    print("Stage 4: build and execute the GN UCRT control, then compile V8 libbase", flush=True)
    run(ninja, "-C", out, "-v", "thinpack_ucrt_probe")
    readobj = llvm_bin / "llvm-readobj.exe"
    probe = out / "thinpack_ucrt_probe.exe"
    verify_ucrt_pe(readobj, probe)
    run(probe, cwd=out)
    jobs = str(os.cpu_count() or 1)
    run(ninja, "-C", out, "-j", jobs, "v8_libbase")
    if stage == "base":
        return

    print("Stage 5: build and inspect the native Windows mksnapshot", flush=True)
    run(ninja, "-C", out, "-j", jobs, "mksnapshot")
    mksnapshot = out / "mksnapshot.exe"
    imports = verify_ucrt_pe(readobj, mksnapshot)

    print("Stage 6: generate embedded startup data using native Windows mksnapshot", flush=True)
    run(ninja, "-C", out, "-v", "run_mksnapshot_default")
    startup = [out / name for name in ("gen/v8/snapshot.cc", "gen/v8/embedded.S")]
    metadata["snapshot"] = {
        "mode": "embedded",
        "producer": "native Windows x64 GNU/UCRT",
        "mksnapshot": str(mksnapshot),
        "mksnapshot_sha256": sha256(mksnapshot),
        "pe_imports": imports,
        "generated": {str(path): sha256(path) for path in startup},
    }
    write_json(root / "engine.json", metadata)

    print("Stage 7: build and verify the complete GNU archive", flush=True)
    run(ninja, "-C", out, "-j", jobs, "rusty_v8")
    archive = out / "obj/librusty_v8.a"
    with archive.open("rb") as file:
        if file.read(8) != b"!<arch>\n":
            raise ValueError(f"Expected a regular static archive at {archive}")
    members = run(llvm_bin / "llvm-ar.exe", "t", archive, capture=True).splitlines()
    if not {"binding.o", "snapshot.o", "embedded.o"}.issubset(members):
        raise ValueError(f"{archive} does not contain the C++ glue and embedded startup objects")
    metadata["archive"] = str(archive)
    metadata["archive_sha256"] = sha256(archive)
    write_json(root / "engine.json", metadata)
    print(f"Runner-local engine metadata at {root / 'engine.json'}", flush=True)
    print(f"{archive.name}: {len(members)} members, SHA-256 {metadata['archive_sha256']}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--revision", required=True, help="Exact checked-out Thinpack commit")
    parser.add_argument("--root", required=True, type=Path, help="New runner-local output directory")
    parser.add_argument("--stage", choices=("configure", "base", "engine"), default="engine")
    args = parser.parse_args()
    if sys.platform != "win32" or platform.machine().lower() not in {"amd64", "x86_64"}:
        parser.error("the producer requires native Windows x64")
    root = args.root.resolve()
    root.mkdir()
    build(root, args.revision, args.stage)


if __name__ == "__main__":
    main()
