#!/usr/bin/env python3
"""Produce a relocatable kit using the native Darwin or MSVC toolchain."""

from collections import defaultdict
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess as sp
import sys
import tempfile
import tomllib

from manifest import finish


ROOT = Path(__file__).resolve().parents[2]
TOOLCHAIN = "1.99.1"


def run(*args, **kwargs):
    sp.run(args, check=True, **kwargs)


def cargo(*args, **kwargs):
    run("rustup", "run", TOOLCHAIN, "cargo", *args, cwd=ROOT, **kwargs)


def build(output, target, backend, xtask):
    target_root = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    sysroot = Path(sp.check_output(
        ["rustup", "run", TOOLCHAIN, "rustc", "--print", "sysroot"], text=True,
    ).strip())
    msvc = target.endswith("-msvc")
    env = {
        **os.environ,
        "THINPACK_KIT_TARGET": target,
        "THINPACK_KIT_BACKEND": backend,
        "THINPACK_KIT_XTASK": str(xtask),
        "THINPACK_KIT_SYSROOT": str(sysroot),
        "THINPACK_KIT_PYTHON": sys.executable,
        "THINPACK_KIT_CAPTURE": str(Path(__file__).resolve()),
        "CARGO_TARGET_DIR": str(target_root / "link-kit"),
        "RUSTFLAGS": "-C target-feature=+crt-static" if msvc else "-C force-unwind-tables=no",
    }
    if msvc:
        approved_crt()
    else:
        env["SDKROOT"] = sp.check_output(
            ["/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-path"], text=True,
        ).strip()
    with tempfile.TemporaryDirectory(dir=output, prefix=".build.") as scratch:
        env["THINPACK_KIT_STAGE"] = scratch
        # Cargo must invoke the capture driver for each clean staging directory.
        cargo(
            "rustc", "--locked", "-j4", "--release", "--target", target, "-p", "thinpack-rt",
            "--no-default-features", "--features", f"link-kit,backend-{backend}", "--",
            "-C", f"linker={xtask}", "-C", "linker-flavor=" + ("lld-link" if msvc else "ld64.lld"),
            "-C", f"link-arg=--thinpack-kit-stage={scratch}", env=env,
        )
        shutil.move(Path(scratch) / "kit", output / "link-kit")


def arguments(args, msvc):
    for arg in args:
        if arg.startswith("@"):
            raw = Path(arg[1:]).read_bytes()
            text = raw.decode("utf-16" if raw.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8-sig")
            if msvc:
                yield from windows_response(text)
            else:
                import shlex
                yield from shlex.split(text)
        elif not arg.startswith("--thinpack-kit-stage="):
            yield arg


def windows_response(text):
    # Use Windows argv quoting rules for rustc's MSVC response file.
    import ctypes as c

    count = c.c_int()
    parse = c.windll.shell32.CommandLineToArgvW
    parse.argtypes = [c.c_wchar_p, c.POINTER(c.c_int)]
    parse.restype = c.POINTER(c.c_wchar_p)
    free = c.windll.kernel32.LocalFree
    free.argtypes = [c.c_void_p]
    free.restype = c.c_void_p
    vector = parse("link.exe " + " ".join(text.splitlines()), c.byref(count))
    if not vector:
        raise OSError("CommandLineToArgvW could not parse rustc's response file")
    try:
        return vector[1:count.value]
    finally:
        free(vector)


def capture(args):
    target = os.environ["THINPACK_KIT_TARGET"]
    xtask = os.environ["THINPACK_KIT_XTASK"]
    stage = Path(os.environ["THINPACK_KIT_STAGE"])
    sysroot = Path(os.environ["THINPACK_KIT_SYSROOT"])
    kit = stage / "kit"
    kit.mkdir()
    for directory in ("bin", "inputs", "lib", "licenses"):
        (kit / directory).mkdir()
    rust_docs = sysroot / "share/doc/rust"
    shutil.copytree(rust_docs / "licenses", kit / "licenses/rust")
    for notice in rust_docs.glob("COPYRIGHT*"):
        shutil.copyfile(notice, kit / "licenses" / notice.name)

    msvc = target.endswith("-msvc")
    linker_name = "rust-lld.exe" if msvc else "rust-lld"
    lld = sysroot / "lib/rustlib" / target / "bin" / linker_name
    shutil.copy2(lld, kit / "bin" / linker_name)
    for library in (sysroot / ("bin" if msvc else "lib")).glob("*LLVM*"):
        if library.is_file() and (library.name.endswith(".dll") or library.name.endswith(".dylib")):
            shutil.copyfile(library, kit / ("bin" if msvc else "lib") / library.name)

    selection = stage / "seed.o"
    run(xtask, "link-selection", target, selection, env=without_capture())
    argv = list(arguments(args, msvc))
    if argv[:1] == ["-flavor"]:
        del argv[:2]
    if msvc:
        packed_args, probe, output, libraries = msvc_kit(lld, argv, stage, kit, selection)
        abi = "msvc"
    else:
        packed_args, probe, output, libraries = darwin_kit(lld, argv, stage, kit, selection, target, xtask)
        abi = "darwin"

    if any("\n" in arg or "\r" in arg for arg in packed_args):
        raise ValueError("link kit arguments cannot contain newlines")
    (kit / "link.args").write_text("\n".join(packed_args) + "\n", encoding="utf-8", newline="\n")
    modules = tomllib.loads((ROOT / "capabilities.toml").read_text())["modules"]
    finish(kit, modules, probe, abi, "lld", libraries)
    shutil.copy2(probe, output)


def without_capture():
    return {key: value for key, value in os.environ.items() if key != "THINPACK_KIT_CAPTURE"}


class Inputs:
    def __init__(self, kit):
        self.kit = kit
        self.paths = {}

    def add(self, source):
        source = source.resolve(strict=True)
        if source not in self.paths:
            path = f"inputs/{len(self.paths):03}-{source.name}"
            shutil.copyfile(source, self.kit / path)
            self.paths[source] = path
        return self.paths[source]


def darwin_kit(lld, argv, stage, kit, selection, target, xtask):
    args = iter(argv)
    portable = []
    inputs = Inputs(kit)
    sdk = None
    while (arg := next(args, None)) is not None:
        if arg == "-o":
            output = Path(next(args)).resolve()
        elif arg == "-syslibroot":
            sdk = Path(next(args)).resolve()
        elif arg in {"-L", "-F", "-framework", "-weak_framework", "-needed_framework"}:
            next(args)
        elif arg.startswith(("-l", "-L", "-F", "-weak-l", "-needed-l")):
            pass
        elif arg in {"-force_load", "-hidden-l"}:
            if arg == "-hidden-l":
                raise ValueError("unresolved hidden Darwin library in rustc link")
            portable.extend([arg, inputs.add(Path(next(args)))])
        elif arg in {"-arch", "-platform_version"}:
            count = 1 if arg == "-arch" else 3
            portable.extend([arg, *(next(args) for _ in range(count))])
        elif arg in {"-dead_strip", "-dead_strip_dylibs", "-no_compact_unwind", "-no_uuid"}:
            portable.append(arg)
        elif arg in {"-adhoc_codesign", "-no_adhoc_codesign", "-S", "-x"}:
            pass
        elif not arg.startswith("-") and Path(arg).suffix in {".a", ".o", ".rlib"}:
            portable.append(inputs.add(Path(arg)))
        else:
            raise ValueError(f"unsupported Darwin link argument {arg!r}")

    if sdk is None:
        sdk = Path(os.environ["SDKROOT"]).resolve()
        argv = [*argv, "-syslibroot", str(sdk)]
    for source in inputs.paths:
        if source.is_relative_to(sdk):
            raise ValueError(f"the link kit cannot distribute SDK object code: {source}")

    probe = stage / "seed"
    seed_args = argv.copy()
    seed_args[seed_args.index("-o") + 1] = str(probe)
    run(lld, "-flavor", "darwin", selection, *seed_args)
    interfaces = json.loads(sp.check_output(
        [xtask, "macho-imports", probe], env=without_capture(), text=True,
    ))
    portable.extend(darwin_interfaces(interfaces, target, kit))

    detached = stage / "detached"
    run(kit / "bin/rust-lld", "-flavor", "darwin", selection, *portable,
        "-adhoc_codesign", "-o", detached, cwd=kit,
        env={"DYLD_LIBRARY_PATH": str(kit / "lib")})
    run("/usr/bin/codesign", "--verify", "--strict", detached)
    return [*portable, "-S", "-x"], detached, output, [library[0] for library in interfaces[0]]


def darwin_interfaces(interfaces, target, kit):
    libraries, imports = interfaces
    dylibs = defaultdict(set)
    for library, name in imports:
        if not library:
            raise ValueError(f"seed imports {name} without a two-level dylib identity")
        dylibs[library].add(name)

    def version(value):
        return f"{value >> 16}.{(value >> 8) & 255}.{value & 255}"

    arch = "x86_64" if target.startswith("x86_64") else "arm64"
    args = []
    # Use the seed's system interfaces. No Apple SDK stub or framework is archived.
    for index, (library, current, compatibility, weak) in enumerate(libraries):
        if not library.startswith(("/usr/lib/", "/System/Library/Frameworks/")):
            raise ValueError(f"non-system Darwin dependency {library} in the runtime")
        stub = f"lib/{index:03}.tbd"
        (kit / stub).write_text(
            "--- !tapi-tbd\ntbd-version: 4\n"
            f"targets: [{arch}-macos]\ninstall-name: {json.dumps(library)}\n"
            f"current-version: {version(current)}\ncompatibility-version: {version(compatibility)}\n"
            f"exports:\n  - targets: [{arch}-macos]\n"
            f"    symbols: {json.dumps(sorted(dylibs.pop(library, ())))}\n...\n",
            encoding="utf-8",
        )
        if weak:
            args.append("-weak_library")
        args.append(stub)
    if dylibs:
        raise ValueError(f"missing Mach-O load commands for {sorted(dylibs)}")
    return args


def approved_crt():
    directory = os.environ.get("THINPACK_MSVC_RELINK_LIBS")
    if not directory or not Path(directory).is_dir():
        raise ValueError("MSVC kit requires THINPACK_MSVC_RELINK_LIBS containing approved CRT relink inputs")
    return Path(directory).resolve()


def msvc_kit(lld, argv, stage, kit, selection):
    approved = approved_crt()
    inputs = Inputs(kit)
    portable = ["/lldignoreenv", "/libpath:lib", "/noimplib"]
    searches = [Path(path) for path in os.environ.get("LIB", "").split(os.pathsep) if path]
    searches.extend(Path(arg[9:]) for arg in argv if arg.lower().startswith("/libpath:"))
    lib_dir = kit / "lib"
    # Approved inputs also cover library directives embedded in the native objects.
    for source in approved.glob("*.lib"):
        shutil.copyfile(source, lib_dir / source.name)
    libraries = set()
    for arg in argv:
        lower = arg.lower()
        if lower.startswith("/out:"):
            output = Path(arg[5:]).resolve()
        elif lower.startswith(("/libpath:", "/pdb", "/debug", "/natvis:")):
            continue
        elif lower.startswith("/defaultlib:"):
            name = arg[len("/defaultlib:"):]
            if not name.lower().endswith(".lib"):
                name += ".lib"
            libraries.add(name)
            portable.append(f"/defaultlib:{name}")
        elif not arg.startswith("/") and Path(arg).suffix.lower() in {".lib", ".rlib", ".o", ".obj"}:
            source = Path(arg)
            if source.is_file() and not any(
                source.resolve().is_relative_to(directory.resolve()) for directory in searches
            ):
                portable.append(inputs.add(source))
            else:
                libraries.add(source.name)
                portable.append(source.name)
        elif lower.startswith(("/nologo", "/nxcompat", "/opt:", "/dynamicbase", "/nodefaultlib:",
                               "/ignore:", "/subsystem:", "/guard:", "/highentropyva", "/machine:",
                               "/alternatename:", "/include:", "/delay:", "/entry:")):
            portable.append(arg)
        else:
            raise ValueError(f"unsupported MSVC link argument {arg!r}")

    for name in sorted(libraries):
        if (lib_dir / name).is_file():
            continue
        source = next((directory / name for directory in searches if (directory / name).is_file()), None)
        if source is None:
            raise ValueError(f"missing system import interface {name}")
        make_import_library(lld, source, stage, lib_dir / name)

    probe = stage / "seed.exe"
    run(kit / "bin/rust-lld.exe", "-flavor", "link", *portable, selection,
        f"/OUT:{probe}", cwd=kit)
    return portable, probe, output, sorted(libraries)


def make_import_library(lld, source, stage, output):
    """Regenerate a short COFF import library from public DLL identities, without archiving SDK objects."""
    definitions = defaultdict(list)
    archive = source.read_bytes()
    if not archive.startswith(b"!<arch>\n"):
        raise ValueError(f"invalid MSVC library {source}")
    index = 8
    while index < len(archive):
        header = archive[index:index + 60]
        length = int(header[48:58])
        data = archive[index + 60:index + 60 + length]
        index += 60 + length + (length % 2)
        if header[:16].strip() in {b"/", b"//"}:
            continue
        if data[:4] != b"\0\0\xff\xff":
            # Only import-table descriptor/thunk objects are replaced by the generator.
            machine, count = struct.unpack_from("<HH", data)
            sections = [data[20 + 40 * i:28 + 40 * i] for i in range(count)]
            if machine != 0x8664 or not sections or any(not s.startswith(b".idata") for s in sections):
                raise ValueError(f"{source} contains native code; supply a licensed relink input")
            continue
        _, _, _, machine, _, _, ordinal, flags = struct.unpack_from("<HHHHIIHH", data)
        if machine != 0x8664:
            raise ValueError(f"{source} has a non-x64 import object")
        symbol, dll, *rest = data[20:].decode("ascii").split("\0")
        name_type = (flags >> 2) & 7
        if name_type == 0:
            export = f"{symbol} @{ordinal} NONAME"
        elif name_type == 1:
            export = symbol
        elif name_type == 4 and rest[0]:
            export = f"{symbol}={rest[0]}"
        else:
            raise ValueError(f"{source}: unsupported import name type {name_type} for {symbol}")
        if flags & 3:
            export += " DATA"
        definitions[dll].append(export)

    if not definitions:
        raise ValueError(f"{source} contains no recognized DLL import interface")
    parts = []
    for index, (dll, exports) in enumerate(definitions.items()):
        spec = stage / "imports.def"
        spec.write_text(f"LIBRARY {dll}\nEXPORTS\n" + "\n".join(exports) + "\n", encoding="ascii")
        part = stage / f"import-part-{index}.lib"
        run(lld, "-flavor", "link", "/lib", "/machine:x64", f"/def:{spec}", f"/out:{part}")
        parts.append(part)
    run(lld, "-flavor", "link", "/lib", "/machine:x64", f"/out:{output}", *parts)


if __name__ == "__main__":
    if sys.argv[1] == "capture":
        capture(sys.argv[2:])
    else:
        build(Path(sys.argv[1]).resolve(), sys.argv[2], sys.argv[3], Path(sys.argv[4]).resolve())
