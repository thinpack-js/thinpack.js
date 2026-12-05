#!/usr/bin/env python3
"""Build-time rustc linker driver for the Debian 12 QuickJS kit."""

import ctypes as c
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tomllib

TARGET = "x86_64-unknown-linux-gnu"
SHARED = {
    "c": "libc.so.6",
    "dl": "libdl.so.2",
    "gcc_s": "libgcc_s.so.1",
    "m": "libm.so.6",
    "pthread": "libpthread.so.0",
    "rt": "librt.so.1",
    "stdc++": "libstdc++.so.6",
    "util": "libutil.so.1",
}

FLAGS = [
    "-m", "elf_x86_64", "-pie", "--dynamic-linker=/lib64/ld-linux-x86-64.so.2",
    "--as-needed", "--gc-sections", "--eh-frame-hdr", "--strip-all",
    "-z", "noexecstack", "-z", "relro", "-z", "now", "-z", "pack-relative-relocs",
    "--threads=4", "--lto-O2", "-mllvm", "-enable-merge-functions",
]


def compiler_file(name):
    path = Path(sp.check_output(["gcc", f"-print-file-name={name}"], text=True).strip())
    if not path.is_absolute() or not path.is_file():
        raise ValueError(f"missing Debian 12 sysroot input {name}")
    return path


def rust_inputs(args):
    inputs = []
    libraries = []
    remaining = iter(args)
    for arg in remaining:
        if arg in {"-flavor", "-L", "-z"}:
            next(remaining)
        elif arg == "-o":
            output = Path(next(remaining)).resolve()
        elif arg.startswith("-l"):
            libraries.append(SHARED[arg[2:]])
        elif Path(arg).suffix in {".rlib", ".a", ".o"}:
            inputs.append(Path(arg).resolve())
        elif arg not in {
            "--as-needed", "-Bstatic", "-Bdynamic", "--eh-frame-hdr",
            "--gc-sections", "-pie", "--strip-all", "--strip-debug",
            "-plugin-opt=O2", "-plugin-opt=mcpu=x86-64",
        } and not arg.startswith("--thinpack-kit-stage="):
            raise ValueError(f"unexpected rustc kit link argument {arg!r}")
    return inputs, libraries, output


def compile_seed(stage, modules):
    # The seed gets every descriptor into the preopt IR. It lives only in CI.
    layers = {layer for entry in modules.values() for layer in entry.get("layers", [])}
    symbols = [f"THINPACK_LINK_LAYER_{layer.upper().replace('-', '_')}" for layer in sorted(layers)]
    symbols += [f"THINPACK_LINK_MODULE_{name.upper()}" for name in sorted(modules)]
    source = [
        '.section .data.rel.ro.thinpack,"aw",@progbits',
        ".p2align 3",
        ".global THINPACK_LINK_REGISTRY",
        "THINPACK_LINK_REGISTRY:",
        f".quad {len(symbols)}, .Ldescriptors",
        ".Ldescriptors:",
        *(f".quad {symbol}" for symbol in symbols),
        '.section .note.GNU-stack,"",@progbits',
    ]
    seed = stage / "seed.o"
    sp.run(["gcc", "-c", "-x", "assembler", "-o", seed, "-"], input="\n".join(source) + "\n",
           text=True, check=True)
    return seed


def premerge(llvm_path, bitcode, ir, output):
    # Use rust-lld's LLVM for every phase, including the one-time CI premerge.
    llvm = c.CDLL(str(llvm_path))
    ptr, text, int_ = c.c_void_p, c.c_char_p, c.c_int

    def api(name, result, *args):
        fn = getattr(llvm, name)
        fn.restype = result
        fn.argtypes = args
        return fn

    create_context = api("LLVMContextCreate", ptr)
    context = create_context()
    read = api("LLVMCreateMemoryBufferWithContentsOfFile", int_, text, c.POINTER(ptr), ptr)
    parse = api("LLVMParseBitcodeInContext2", int_, ptr, ptr, c.POINTER(ptr))
    dispose = api("LLVMDisposeMemoryBuffer", None, ptr)
    layout = api("LLVMGetDataLayoutStr", text, ptr)
    set_layout = api("LLVMSetDataLayout", None, ptr, text)
    merge = api("LLVMLinkModules2", int_, ptr, ptr)
    dest = None
    for path in bitcode:
        buf, module = ptr(), ptr()
        if read(os.fsencode(path), c.byref(buf), None) or parse(context, buf, c.byref(module)):
            raise ValueError(f"could not read LLVM bitcode {path}")
        dispose(buf)
        if dest is None:
            dest = module
        else:
            # LLD also writes a regular LTO module without a layout when all inputs use ThinLTO.
            if not layout(module):
                set_layout(module, layout(dest))
            if merge(dest, module):
                raise ValueError(f"could not merge LLVM bitcode {path}")
    if dest is None:
        raise ValueError("the kit seed link emitted no LLVM bitcode")

    options = api("LLVMCreatePassBuilderOptions", ptr)()
    run = api("LLVMRunPasses", ptr, ptr, text, ptr, ptr)
    if error := run(dest, b"mergefunc", None, options):
        message = api("LLVMGetErrorMessage", text, ptr)(error)
        raise ValueError(f"LLVM mergefunc failed: {message.decode()}")
    # LLVM 23 can serialize stale ThinLTO value GUIDs after the merge pass.
    # Reparse the merged IR to serialize only the values that are still present.
    message = c.c_char_p()
    if api("LLVMPrintModuleToFile", int_, ptr, text, c.POINTER(text))(
        dest, os.fsencode(ir), c.byref(message)
    ):
        raise ValueError(f"could not write LLVM IR: {message.value.decode()}")
    api("LLVMDisposeModule", None, ptr)(dest)
    api("LLVMContextDispose", None, ptr)(context)

    context = create_context()
    buf, module = ptr(), ptr()
    parse_ir = api("LLVMParseIRInContext2", int_, ptr, ptr, c.POINTER(ptr), c.POINTER(text))
    if read(os.fsencode(ir), c.byref(buf), c.byref(message)) or parse_ir(
        context, buf, c.byref(module), c.byref(message)
    ):
        raise ValueError(f"could not reparse LLVM IR: {message.value.decode()}")
    dispose(buf)
    if api("LLVMWriteBitcodeToFile", int_, ptr, text)(module, os.fsencode(output)):
        raise ValueError(f"could not write {output}")


def is_elf(path):
    with path.open("rb") as stream:
        return stream.read(4) == b"\x7fELF"


def collect_native(inputs, stage, kit):
    archive_members = []
    explicit_objects = []
    for index, path in enumerate(inputs):
        if path.suffix == ".o":
            if is_elf(path):
                name = f"inputs/{path.name}"
                shutil.copyfile(path, kit / name)
                explicit_objects.append(name)
        else:
            directory = stage / f"archive-{index}"
            directory.mkdir()
            sp.run(["ar", "x", path], cwd=directory, check=True)
            for obj in sorted(directory.glob("*.o")):
                if is_elf(obj):
                    unique = obj.with_name(f"{index}-{obj.name}")
                    obj.rename(unique)
                    archive_members.append(unique)
    sp.run(["ar", "crsD", kit / "inputs/native.a", *archive_members], check=True)
    return explicit_objects


def file_hash(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def build(args):
    source = Path(__file__).resolve().parents[2]
    stage = Path(os.environ["THINPACK_KIT_STAGE"])
    rust = Path(os.environ["THINPACK_KIT_SYSROOT"])
    lld = rust / f"lib/rustlib/{TARGET}/bin/rust-lld"
    llvm = next((rust / "lib").glob("libLLVM.so.*"))
    inputs, libraries, output = rust_inputs(args)
    modules = tomllib.loads((source / "capabilities.toml").read_text())["modules"]
    seed = compile_seed(stage, modules)

    kit = stage / "kit"
    for directory in ["bin", "lib", "inputs", "sysroot"]:
        (kit / directory).mkdir(parents=True, exist_ok=True)
    shutil.copy2(lld, kit / "bin/rust-lld")
    shutil.copyfile(llvm, kit / "lib" / llvm.name)
    shutil.copyfile(compiler_file("libz.so.1"), kit / "lib/libz.so.1")

    crt_start = ["Scrt1.o", "crti.o", "crtbeginS.o"]
    crt_end = ["crtendS.o", "crtn.o"]
    syslibs = [*libraries, "libc_nonshared.a", "ld-linux-x86-64.so.2"]
    for name in dict.fromkeys(crt_start + crt_end + syslibs):
        shutil.copyfile(compiler_file(name), kit / "sysroot" / name)
    start, dynamic, end = ([f"sysroot/{name}" for name in group]
                           for group in (crt_start, syslibs, crt_end))

    # LLD writes each preopt module beside its input. Copy inputs into scratch
    # before the seed link so the Cargo cache and compiler sysroot stay intact.
    seed_inputs = stage / "seed-inputs"
    seed_inputs.mkdir()
    copied = []
    for index, path in enumerate(inputs):
        name = seed_inputs / f"{index:03}-{path.name}"
        shutil.copyfile(path, name)
        copied.append(name)
    probe = stage / "seed"
    sp.run(
        [lld, "-flavor", "gnu", *FLAGS, "--save-temps=preopt", "-o", probe,
         *start, seed, *copied, *dynamic, *end],
        cwd=kit, check=True,
    )
    fields = dict(line.split(maxsplit=1) for line in
                  sp.check_output([probe, "--template-info"], text=True).splitlines())
    runtime_bc = "inputs/runtime.bc"
    bitcode = sorted(seed_inputs.glob("*.0.preopt.bc")) + sorted(stage.glob("*.0.preopt.bc"))
    premerge(llvm, bitcode, stage / "runtime.ll", kit / runtime_bc)
    explicit_objects = collect_native(inputs, stage, kit)
    link_args = [*FLAGS, *start, *explicit_objects, runtime_bc, "inputs/native.a", *dynamic, *end]
    (kit / "link.args").write_text("\n".join(link_args) + "\n")

    checksums = "\n".join(f"{file_hash(path)}  {path.relative_to(kit)}" for path in
                          sorted(kit.rglob("*")) if path.is_file()) + "\n"
    manifest = {
        "format": 1,
        "target": TARGET,
        "abi": "glibc-2.36",
        "backend": fields["backend"],
        "version": fields["version"],
        "template_api": fields["template-api"],
        "modules": sorted(modules),
        "id": hashlib.sha256(checksums.encode()).hexdigest(),
    }
    (kit / "kit.json").write_text(json.dumps(manifest, indent=2) + "\n")
    (kit / "SHA256SUMS").write_text(checksums)
    shutil.copy2(probe, output)


if __name__ == "__main__":
    build(sys.argv[1:])
