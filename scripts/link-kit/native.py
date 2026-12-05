#!/usr/bin/env python3
"""Produce a relocatable kit using the native Darwin toolchain."""

from collections import defaultdict
import json
import os
from pathlib import Path
import shlex
import shutil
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
    env = {
        **os.environ,
        "THINPACK_KIT_TARGET": target,
        "THINPACK_KIT_BACKEND": backend,
        "THINPACK_KIT_XTASK": str(xtask),
        "THINPACK_KIT_SYSROOT": str(sysroot),
        "THINPACK_KIT_PYTHON": sys.executable,
        "THINPACK_KIT_CAPTURE": str(Path(__file__).resolve()),
        "CARGO_TARGET_DIR": str(target_root / "link-kit"),
        "RUSTFLAGS": "-C force-unwind-tables=no",
        "SDKROOT": sp.check_output(
            ["/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-path"], text=True,
        ).strip(),
    }
    with tempfile.TemporaryDirectory(dir=output, prefix=".build.") as scratch:
        env["THINPACK_KIT_STAGE"] = scratch
        # Cargo must invoke the capture driver for each clean staging directory.
        cargo(
            "rustc", "--locked", "-j4", "--release", "--target", target, "-p", "thinpack-rt",
            "--no-default-features", "--features", f"link-kit,backend-{backend}", "--",
            "-C", f"linker={xtask}", "-C", "linker-flavor=ld64.lld",
            "-C", f"link-arg=--thinpack-kit-stage={scratch}", env=env,
        )
        shutil.move(Path(scratch) / "kit", output / "link-kit")


def arguments(args, msvc=False):
    for arg in args:
        if arg.startswith("@"):
            raw = Path(arg[1:]).read_bytes()
            text = raw.decode("utf-16" if raw.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8-sig")
            if msvc:
                yield from windows_response(text)
            else:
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

    lld = sysroot / "lib/rustlib" / target / "bin/rust-lld"
    shutil.copy2(lld, kit / "bin/rust-lld")
    for library in (sysroot / "lib").glob("*LLVM*.dylib"):
        if library.is_file():
            shutil.copyfile(library, kit / "lib" / library.name)

    selection = stage / "seed.o"
    run(xtask, "link-selection", target, selection, env=without_capture())
    argv = list(arguments(args))
    if argv[:1] == ["-flavor"]:
        del argv[:2]
    packed_args, probe, output, libraries = darwin_kit(lld, argv, stage, kit, selection, target, xtask)

    if any("\n" in arg or "\r" in arg for arg in packed_args):
        raise ValueError("link kit arguments cannot contain newlines")
    (kit / "link.args").write_text("\n".join(packed_args) + "\n", encoding="utf-8", newline="\n")
    modules = tomllib.loads((ROOT / "capabilities.toml").read_text())["modules"]
    finish(kit, modules, probe, "darwin", "lld", libraries)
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
    args = enumerate(argv)
    portable = []
    inputs = Inputs(kit)
    library_paths = []
    sdk = None
    for index, arg in args:
        if arg == "-o":
            output_index, path = next(args)
            output = Path(path).resolve()
        elif arg == "-syslibroot":
            sdk = Path(next(args)[1]).resolve()
        elif arg.startswith("-L"):
            end, path = next(args) if arg == "-L" else (index, arg[2:])
            library_paths.append((index, end + 1, Path(path)))
        elif arg in {"-F", "-framework", "-weak_framework", "-needed_framework"}:
            next(args)
        elif arg.startswith(("-l", "-F", "-weak-l", "-needed-l")):
            pass
        elif arg in {"-force_load", "-hidden-l"}:
            if arg == "-hidden-l":
                raise ValueError("unresolved hidden Darwin library in rustc link")
            portable.extend([arg, inputs.add(Path(next(args)[1]))])
        elif arg in {"-arch", "-platform_version"}:
            count = 1 if arg == "-arch" else 3
            portable.extend([arg, *(next(args)[1] for _ in range(count))])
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
    seed_args[output_index] = str(probe)
    for start, end, path in reversed(library_paths):
        if path.exists() or (path.is_absolute() and (sdk / path.relative_to(path.anchor)).is_dir()):
            continue
        del seed_args[start:end]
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


if __name__ == "__main__":
    if sys.argv[1] == "capture":
        capture(sys.argv[2:])
    else:
        build(Path(sys.argv[1]).resolve(), sys.argv[2], sys.argv[3], Path(sys.argv[4]).resolve())
