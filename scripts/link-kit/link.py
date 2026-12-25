#!/usr/bin/env python3
"""Build-time rustc linker driver for the ELF link kits."""

import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tomllib

from manifest import finish
from symbols import check_napi_exports, napi_symbols
from wamr import build_static as build_static_wamr

CRT_OBJECTS = {
    "crt1.o", "crt1S.o", "rcrt1.o", "Scrt1.o", "crti.o", "crtn.o",
    "crtbegin.o", "crtbeginS.o", "crtend.o", "crtendS.o",
}
MUSL_SYSTEM_INPUTS = frozenset({
    "libc.a", "libm.a", "libpthread.a", "librt.a", "libdl.a", "libutil.a",
    "libatomic.a", "libunwind.a", "crtend.o", "crtendS.o", "crtn.o",
})
SHARED = {
    "atomic": "libatomic.so.1",
    "c": "libc.so.6",
    "dl": "libdl.so.2",
    "gcc_s": "libgcc_s.so.1",
    "m": "libm.so.6",
    "pthread": "libpthread.so.0",
    "rt": "librt.so.1",
    "stdc++": "libstdc++.so.6",
    "util": "libutil.so.1",
}


def gnu_flags(x64):
    return [
        "-m", "elf_x86_64" if x64 else "aarch64linux", "-pie",
        "--dynamic-linker=" + ("/lib64/ld-linux-x86-64.so.2" if x64 else "/lib/ld-linux-aarch64.so.1"),
        "-O2", "--hash-style=gnu",
        "--as-needed", "--gc-sections", "--icf=safe", "--eh-frame-hdr", "--strip-all",
        "-z", "noexecstack", "-z", "relro", "-z", "now", "-z", "pack-relative-relocs",
    ]


def napi_export_flags():
    # Node-API native addons resolve these entry points from the host executable
    # when dlopen loads the .node shared library. Kept off static kit/link.args
    # and supplied only when linking the all-module seed or when `napi` is selected.
    return [f"--export-dynamic-symbol={symbol}" for symbol in napi_symbols()]


def compiler_file(name):
    path = Path(sp.check_output([os.environ.get("CC", "gcc"), f"-print-file-name={name}"], text=True).strip())
    if not path.is_absolute() or not path.is_file():
        raise ValueError(f"missing native toolchain input {name}")
    return path


def rust_inputs(args):
    inputs = []
    libraries = []
    output = None
    remaining = iter(args)
    for arg in remaining:
        if arg in {"-flavor", "-L", "-z"}:
            next(remaining)
        elif arg == "-o":
            output = Path(next(remaining)).resolve()
        elif arg.startswith("-l"):
            name = arg[2:]
            # The cjs lexer provides its tiny C++ allocation runtime itself;
            # keeping libstdc++ would load a multi-megabyte shared library at
            # every packed process startup.
            if name != "stdc++":
                libraries.append(SHARED[name])
        elif Path(arg).suffix in {".rlib", ".a", ".o"}:
            inputs.append(Path(arg).resolve())
        elif arg not in {
            "--as-needed", "-Bstatic", "-Bdynamic", "--eh-frame-hdr",
            "--gc-sections", "-pie", "--strip-all", "--strip-debug",
        } and not arg.startswith("--thinpack-kit-stage="):
            raise ValueError(f"unexpected rustc kit link argument {arg!r}")
    if output is None:
        raise ValueError("missing -o output path in rustc kit link arguments")
    return inputs, list(dict.fromkeys(libraries)), output


def compile_seed(stage, target):
    seed = stage / "seed.o"
    sp.run([os.environ["THINPACK_KIT_XTASK"], "link-selection", target, seed], check=True)
    return seed


def is_elf(path):
    with path.open("rb") as stream:
        return stream.read(4) == b"\x7fELF"


def strip_eh_frame(path):
    with path.open("rb") as stream:
        magic = stream.read(8)
    if not (magic.startswith(b"\x7fELF") or magic == b"!<arch>\n"):
        return
    # Rust panic=abort and the exception-free C++ lexer need no unwind metadata.
    # Dropping std's FDEs also lets --gc-sections discard their LSDA tables.
    sp.run(["objcopy", "--remove-section=.eh_frame", path], check=True)


def extract_archive_objects(path, directory, index, stage, archive_members):
    members = sp.check_output(["ar", "t", path], text=True).splitlines()
    objects = [name for name in members if name.endswith(".o")]
    if not objects:
        return
    unique_names = len(objects) == len(set(objects))
    if unique_names:
        sp.run(["ar", "x", path, *objects], cwd=directory, check=True)
    counts = {}
    for seq, name in enumerate(objects):
        if not unique_names:
            occurrence = counts.get(name, 0) + 1
            counts[name] = occurrence
            sp.run(["ar", "xN", str(occurrence), path, name], cwd=directory, check=True)
        obj = directory / name
        if not is_elf(obj):
            raise ValueError(f"non-ELF archive member {name} in {path}")
        unique = obj.with_name(f"{index:03}-{seq:03}-{name}")
        obj.rename(unique)
        archive_members.append(unique.relative_to(stage))


STRIP_NATIVE_SECTIONS = (
    "--remove-section=.eh_frame",
    "--remove-section=.llvmbc",
    "--remove-section=.llvmcmd",
    "--strip-debug",
)


def collect_native(inputs, stage, kit):
    archive_members = []
    explicit_objects = []
    for index, path in enumerate(inputs):
        if path.suffix == ".o":
            if not is_elf(path):
                raise ValueError(f"non-ELF object input {path}")
            name = f"inputs/{index:03}-{path.name}"
            if path.name == "symbols.o":
                # Replace rustc's synthetic descriptor references with the
                # per-app selection's relocations at the final link.
                sp.run([
                    "objcopy", "--wildcard",
                    "--strip-symbol=THINPACK_LINK_MODULE_*",
                    "--strip-symbol=THINPACK_LINK_LAYER_*",
                    *STRIP_NATIVE_SECTIONS,
                    path, kit / name,
                ], check=True)
            else:
                sp.run(["objcopy", *STRIP_NATIVE_SECTIONS, path, kit / name], check=True)
            explicit_objects.append(name)
        else:
            directory = stage / f"archive-{index:03}"
            directory.mkdir()
            extract_archive_objects(path, directory, index, stage, archive_members)
    if not archive_members:
        raise ValueError("no native archive members collected for GNU link kit")
    archive = kit / "inputs/native.a"
    sp.run(["ar", "crsD", archive, *archive_members], cwd=stage, check=True)
    sp.run(["objcopy", *STRIP_NATIVE_SECTIONS, archive], check=True)
    return explicit_objects


def host_dirs(stage):
    host = stage / "host"
    for directory in ("bin", "lib"):
        (host / directory).mkdir(parents=True, exist_ok=True)
    return host


def is_musl_system_input(name):
    return (
        name in MUSL_SYSTEM_INPUTS
        or (name.startswith("liblibc-") and name.endswith(".rlib"))
        or (name.startswith("libunwind-") and name.endswith(".rlib"))
        or (name.startswith("libcompiler_builtins-") and name.endswith(".rlib"))
        or (name.startswith("libgcc") and name.endswith(".a"))
    )


def musl_link_plan(args, resolve_lib, store_path):
    remaining = iter(args)
    link_args = []
    libraries = []
    output = None
    first_system_lib = None
    for arg in remaining:
        if arg in {"-flavor", "-L"}:
            next(remaining)
        elif arg == "-o":
            output = Path(next(remaining)).resolve()
        elif arg in {"-lstdc++", "-l:libstdc++.a", "-lstdc++.a"}:
            # The cjs lexer provides the six C++ allocation symbols it needs.
            pass
        elif arg.startswith("-l"):
            if first_system_lib is None:
                first_system_lib = len(link_args)
            name = arg[3:] if arg.startswith("-l:") else f"lib{arg[2:]}.a"
            link_args.append(store_path(resolve_lib(name)))
            libraries.append(name)
        elif Path(arg).suffix in {".a", ".o", ".rlib"}:
            path = Path(arg).resolve()
            if first_system_lib is None and is_musl_system_input(path.name):
                first_system_lib = len(link_args)
            link_args.append(store_path(path))
        elif not arg.startswith("--thinpack-kit-stage="):
            link_args.append(arg)
    if output is None:
        raise ValueError("missing -o output path in rustc musl link arguments")
    # GNU ld scans static archives left-to-right in a single pass: place
    # libiwasm.a after Rust objects/rlibs (so `wasm_*` refs are visible and
    # --gc-sections drops it when `wasm` is unselected) and before C-runtime
    # and system archives (liblibc-*.rlib, libc.a, libm.a, libunwind, libgcc).
    insert_at = len(link_args) if first_system_lib is None else first_system_lib
    link_args.insert(insert_at, "inputs/libiwasm.a")
    return link_args, libraries, output


def build_musl(args, stage, kit, seed, modules, target):
    cc = os.environ["CC"]
    configured = sp.check_output([cc, "-print-prog-name=ld"], text=True).strip()
    linker = shutil.which(configured, path=str(Path(cc).resolve().parent))
    if linker is None:
        raise ValueError(f"cannot locate the musl linker reported by {cc}: {configured}")
    tool = Path(linker).resolve()
    if "INTERP" in sp.check_output(["readelf", "-lW", tool], text=True):
        raise ValueError(f"musl kit linker is dynamic: {tool}")
    (kit / "inputs").mkdir(parents=True, exist_ok=True)
    host = host_dirs(stage)
    shutil.copy2(tool, host / "bin/ld")
    search = [Path(args[i + 1]) for i, arg in enumerate(args) if arg == "-L"]
    inputs = {}

    def resolve_lib(name):
        path = next((directory / name for directory in search if (directory / name).is_file()), None)
        return compiler_file(name) if path is None else path

    def store(path):
        if path not in inputs:
            name = f"inputs/{len(inputs):03}-{path.name}"
            inputs[path] = name
            shutil.copyfile(path, kit / name)
            # CRT startup objects keep .eh_frame: crtbegin registers it itself and
            # GNU objcopy cannot remove that section from it.
            if Path(name).suffix in {".a", ".o", ".rlib"} and path.name not in CRT_OBJECTS:
                strip_eh_frame(kit / name)
        return inputs[path]

    link_args, libraries, output = musl_link_plan(args, resolve_lib, store)
    wamr_archive = build_static_wamr(kit, target)
    strip_eh_frame(wamr_archive)
    (kit / "link.args").write_text("\n".join(link_args) + "\n")
    probe = stage / "seed"
    sp.run([host / "bin/ld", seed, *link_args, "-o", probe], cwd=kit, check=True)
    if "INTERP" in sp.check_output(["readelf", "-lW", probe], text=True):
        raise ValueError("the musl seed executable is dynamically linked")
    finish(kit, modules, probe, "musl-static", "gnu-ld", libraries)
    shutil.copy2(probe, output)


def build_gnu(args, stage, kit, seed, modules, target):
    x64 = target.startswith("x86_64-")
    flags = gnu_flags(x64)
    rust = Path(os.environ["THINPACK_KIT_SYSROOT"])
    lld = rust / f"lib/rustlib/{target}/bin/rust-lld"
    llvm = next((rust / "lib").glob("libLLVM.so.*"))
    inputs, libraries, output = rust_inputs(args)
    for directory in ("inputs", "sysroot"):
        (kit / directory).mkdir(parents=True, exist_ok=True)
    host = host_dirs(stage)
    shutil.copy2(lld, host / "bin/lld")
    shutil.copyfile(llvm, host / "lib" / llvm.name)
    shutil.copyfile(compiler_file("libz.so.1"), host / "lib/libz.so.1")

    crt_start = ["Scrt1.o", "crti.o", "crtbeginS.o"]
    crt_end = ["crtendS.o", "crtn.o"]
    loader = "ld-linux-x86-64.so.2" if x64 else "ld-linux-aarch64.so.1"
    syslibs = [*libraries, "libc_nonshared.a", loader]
    for name in dict.fromkeys(crt_start + crt_end + syslibs):
        shutil.copyfile(compiler_file(name), kit / "sysroot" / name)
    start, dynamic, end = ([f"sysroot/{name}" for name in group]
                           for group in (crt_start, syslibs, crt_end))

    explicit_objects = collect_native(inputs, stage, kit)
    wamr_archive = build_static_wamr(kit, target)
    sp.run(["objcopy", *STRIP_NATIVE_SECTIONS, wamr_archive], check=True)
    link_args = [
        *flags, *start, *explicit_objects, "inputs/native.a", "inputs/libiwasm.a", *dynamic, *end,
    ]
    if any("\n" in arg or "\r" in arg for arg in link_args):
        raise ValueError("link kit arguments cannot contain newlines")
    (kit / "link.args").write_text("\n".join(link_args) + "\n", encoding="utf-8", newline="\n")

    probe = stage / "seed"
    sp.run(
        [host / "bin/lld", "-flavor", "gnu", seed, *link_args, *napi_export_flags(), "-o", probe],
        cwd=kit,
        env={"LD_LIBRARY_PATH": str(host / "lib")},
        check=True,
    )

    check_napi_exports(os.environ["THINPACK_KIT_XTASK"], probe)
    finish(kit, modules, probe, "glibc-2.36", "lld", syslibs)
    shutil.copy2(probe, output)


def capture(args):
    target = os.environ["THINPACK_KIT_TARGET"]
    source = Path(__file__).resolve().parents[2]
    stage = Path(os.environ["THINPACK_KIT_STAGE"]).resolve()
    modules = tomllib.loads((source / "capabilities.toml").read_text())["modules"]
    seed = compile_seed(stage, target)
    kit = stage / "kit"
    kit.mkdir()
    if target.endswith("-musl"):
        build_musl(args, stage, kit, seed, modules, target)
    else:
        build_gnu(args, stage, kit, seed, modules, target)


if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.argv[1] != "capture":
        raise SystemExit("usage: link.py capture <linker-args...>")
    capture(sys.argv[2:])
