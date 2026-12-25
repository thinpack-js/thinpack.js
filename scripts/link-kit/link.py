#!/usr/bin/env python3
"""Build-time rustc linker driver for the ELF link kits."""

import ctypes as c
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tomllib

from manifest import finish
from symbols import check_napi_exports, napi_symbols
from wamr import build as build_wamr

CRT_OBJECTS = {
    "crt1.o", "crt1S.o", "rcrt1.o", "Scrt1.o", "crti.o", "crtn.o",
    "crtbegin.o", "crtbeginS.o", "crtend.o", "crtendS.o",
}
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
        "--as-needed", "--gc-sections", "--icf=safe", "--eh-frame-hdr", "--strip-all",
        "-z", "noexecstack", "-z", "relro", "-z", "now", "-z", "pack-relative-relocs",
        "--lto-O2", "-mllvm", "-enable-merge-functions",
        # Node-API native addons resolve these entry points from the host executable
        # when dlopen loads the .node shared library.
        *[f"--export-dynamic-symbol={symbol}" for symbol in napi_symbols()],
    ]


def compiler_file(name):
    path = Path(sp.check_output([os.environ.get("CC", "gcc"), f"-print-file-name={name}"], text=True).strip())
    if not path.is_absolute() or not path.is_file():
        raise ValueError(f"missing native toolchain input {name}")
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
        } and not arg.startswith(("--thinpack-kit-stage=", "-plugin-opt=")):
            raise ValueError(f"unexpected rustc kit link argument {arg!r}")
    return inputs, libraries, output


def compile_seed(stage, target):
    seed = stage / "seed.o"
    sp.run([os.environ["THINPACK_KIT_XTASK"], "link-selection", target, seed], check=True)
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
    # Debug info makes LLVM emit CFI for every function in this whole-program
    # LTO module; release binaries are stripped anyway. Rust's panic=abort code
    # still tags functions with a personality, which likewise forces FDEs even
    # when the function cannot unwind.
    api("LLVMStripModuleDebugInfo", int_, ptr)(module)
    rust_eh = api("LLVMGetNamedFunction", ptr, ptr, text)(module, b"rust_eh_personality")
    if rust_eh:
        nounwind = api("LLVMGetEnumAttributeKindForName", c.c_uint, text, c.c_size_t)(
            b"nounwind", len(b"nounwind"))
        first_fn = api("LLVMGetFirstFunction", ptr, ptr)
        next_fn = api("LLVMGetNextFunction", ptr, ptr)
        has_personality = api("LLVMHasPersonalityFn", int_, ptr)
        personality = api("LLVMGetPersonalityFn", ptr, ptr)
        enum_attribute = api("LLVMGetEnumAttributeAtIndex", ptr, ptr, c.c_uint, c.c_uint)
        set_personality = api("LLVMSetPersonalityFn", None, ptr, ptr)
        first_bb = api("LLVMGetFirstBasicBlock", ptr, ptr)
        next_bb = api("LLVMGetNextBasicBlock", ptr, ptr)
        terminator = api("LLVMGetBasicBlockTerminator", ptr, ptr)
        is_invoke = api("LLVMIsAInvokeInst", ptr, ptr)

        def has_invoke(fn):
            bb = first_bb(fn)
            while bb:
                if is_invoke(terminator(bb)):
                    return True
                bb = next_bb(bb)
            return False

        fn = first_fn(module)
        while fn:
            if (has_personality(fn) and personality(fn) == rust_eh
                    and enum_attribute(fn, 0xFFFFFFFF, nounwind)
                    and not has_invoke(fn)):
                set_personality(fn, None)
            fn = next_fn(fn)
    if api("LLVMWriteBitcodeToFile", int_, ptr, text)(module, os.fsencode(output)):
        raise ValueError(f"could not write {output}")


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


def collect_native(inputs, stage, kit, x64):
    archive_members = []
    explicit_objects = []
    for index, path in enumerate(inputs):
        if path.suffix == ".o":
            if is_elf(path):
                name = f"inputs/{path.name}"
                if x64 and path.name == "symbols.o":
                    # Replace rustc's synthetic descriptor references with the
                    # per-app selection's relocations at the final link.
                    sp.run(["objcopy", "--wildcard",
                            "--strip-symbol=THINPACK_LINK_MODULE_*",
                            "--strip-symbol=THINPACK_LINK_LAYER_*",
                            "--remove-section=.eh_frame", path, kit / name], check=True)
                else:
                    shutil.copyfile(path, kit / name)
                    strip_eh_frame(kit / name)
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
    archive = kit / "inputs/native.a"
    sp.run(["ar", "crsD", archive, *archive_members], check=True)
    strip_eh_frame(archive)
    return explicit_objects


def host_dirs(stage):
    host = stage / "host"
    for directory in ("bin", "lib"):
        (host / directory).mkdir(parents=True, exist_ok=True)
    return host


def build_musl(args, stage, kit, seed, modules):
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

    remaining = iter(args)
    link_args = []
    libraries = []
    for arg in remaining:
        if arg in {"-flavor", "-L"}:
            next(remaining)
        elif arg == "-o":
            output = Path(next(remaining)).resolve()
        elif arg in {"-lstdc++", "-l:libstdc++.a", "-lstdc++.a"}:
            # The cjs lexer provides the six C++ allocation symbols it needs.
            pass
        elif arg.startswith("-l"):
            name = arg[3:] if arg.startswith("-l:") else f"lib{arg[2:]}.a"
            path = next((directory / name for directory in search if (directory / name).is_file()), None)
            if path is None:
                path = compiler_file(name)
            link_args.append(store(path))
            libraries.append(name)
        elif Path(arg).suffix in {".a", ".o", ".rlib"}:
            link_args.append(store(Path(arg).resolve()))
        elif not arg.startswith("--thinpack-kit-stage="):
            link_args.append(arg)
    (kit / "link.args").write_text("\n".join(link_args) + "\n")
    probe = stage / "seed"
    sp.run([host / "bin/ld", seed, *link_args, "-o", probe], cwd=kit, check=True)
    if "INTERP" in sp.check_output(["readelf", "-lW", probe], text=True):
        raise ValueError("the musl seed executable is dynamically linked")
    # Static musl binaries have no dynamic loader, so there is no shared WAMR
    # library to dlopen; WebAssembly packing reports that when selected.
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
        [lld, "-flavor", "gnu", *flags, "--save-temps=preopt", "-o", probe,
         *start, seed, *copied, *dynamic, *end],
        cwd=kit, check=True,
    )
    runtime_bc = "inputs/runtime.bc"
    bitcode = sorted(seed_inputs.glob("*.0.preopt.bc")) + sorted(stage.glob("*.0.preopt.bc"))
    premerge(llvm, bitcode, stage / "runtime.ll", kit / runtime_bc)
    explicit_objects = collect_native(inputs, stage, kit, x64)
    link_args = [*flags, *start, *explicit_objects, runtime_bc, "inputs/native.a", *dynamic, *end]
    (kit / "link.args").write_text("\n".join(link_args) + "\n")
    build_wamr(kit, target)

    check_napi_exports(os.environ["THINPACK_KIT_XTASK"], probe)
    finish(kit, modules, probe, "glibc-2.36", "lld", syslibs)
    shutil.copy2(probe, output)


def capture(args):
    target = os.environ["THINPACK_KIT_TARGET"]
    source = Path(__file__).resolve().parents[2]
    stage = Path(os.environ["THINPACK_KIT_STAGE"])
    modules = tomllib.loads((source / "capabilities.toml").read_text())["modules"]
    seed = compile_seed(stage, target)
    kit = stage / "kit"
    kit.mkdir()
    if target.endswith("-musl"):
        build_musl(args, stage, kit, seed, modules)
    else:
        build_gnu(args, stage, kit, seed, modules, target)


if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.argv[1] != "capture":
        raise SystemExit("usage: link.py capture <linker-args...>")
    capture(sys.argv[2:])
