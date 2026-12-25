"""Capture, replay, and package a native QuickJS GNU PE link kit."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess as sp
import sys

from symbols import check_napi_exports, napi_symbols
from wamr import build_static as build_static_wamr


ROOT = Path(__file__).resolve().parents[2]
RUST_TARGET = "x86_64-pc-windows-gnullvm"
LINKER_FILES = {"ld.lld.exe", "libc++.dll", "libunwind.dll", "libllvm-23.dll"}
HOST_LINKER = "lld.exe"
TRACE = "--Xlink=/linkreprofullpathrsp:"
OUTPUT = "thinpack-rt.exe"
RESPONSE = "replay.rsp"
FLAGS = frozenset("""
    -s -S -Bstatic -Bdynamic --as-needed --no-as-needed --start-group --end-group
    --push-state --pop-state --whole-archive --no-whole-archive --gc-sections
    --no-gc-sections --strip-all --strip-debug --no-undefined --no-demangle
    --enable-auto-image-base --disable-auto-image-base --dynamicbase --nxcompat
    --high-entropy-va --large-address-aware --no-insert-timestamp --insert-timestamp
    --disable-auto-import --guard-cf --no-guard-cf --tsaware --pic-executable
""".split())
VALUE_FLAGS = {"-m", "--subsystem", "-e", "--entry", "-u", "--undefined", "--require-defined",
               "--exclude-symbols", "--exclude-libs", "--major-image-version",
               "--minor-image-version", "--stack", "--build-id", "--icf", "--error-limit"}


def capture(args):
    record = Path(os.environ["THINPACK_PROBE_RECORD"])
    (record / "cwd.txt").write_text(str(Path.cwd()), encoding="utf-8")
    wamr_archive = build_static_wamr(record / "wamr", RUST_TARGET, copy_notices=True)
    env = {**os.environ, "CC_PRINT_OPTIONS": "1",
           "CC_PRINT_OPTIONS_FILE": str(record / "clang.log")}
    # Keep rustc's arguments (including any @file) and let Clang expand them.
    sp.run([os.environ["CC"], *args, str(wamr_archive), "-Xlinker",
            f"{TRACE}{(record / 'opened.rsp').as_posix()}"],
           env=env, check=True)


def clang_words(text):
    # Clang quotes every word and backslash-escapes it in CC_PRINT_OPTIONS.
    words = re.findall(r'"((?:[^"\\]|\\.)*)"', text)
    if re.sub(r'"(?:[^"\\]|\\.)*"', "", text).strip():
        raise ValueError("unexpected Clang command log syntax")
    return [re.sub(r"\\(.)", r"\1", word) for word in words]


def clang_command(log):
    _, header, jobs = log.partition("[Logging clang options]\n")
    if not header or not jobs.strip():
        raise ValueError("Clang did not log its final linker command")
    command, *response = jobs.strip().splitlines()
    linker, *args = clang_words(command)
    if response:
        header, *body, end = response
        if (header.strip() != "Arguments passed via response file:"
                or end.strip() != "(end of response file)" or len(args) != 1
                or not args[0].startswith("@")):
            raise ValueError("unexpected Clang response log")
        args = clang_words("\n".join(body))
    return linker, args


def opened_paths(trace):
    for line in trace.read_text(encoding="utf-8").splitlines():
        if not (line.startswith('"') and line.endswith('"')):
            raise ValueError(f"unexpected LLD input record {line!r}")
        record = line[1:-1]
        if record.startswith("/defaultlib:"):
            raise ValueError(f"implicit COFF library is outside this probe: {record}")
        path = Path(record.removeprefix("/wholearchive:"))
        if not path.is_absolute():
            raise ValueError(f"expected an explicit LLD input, got {line!r}")
        yield path.resolve(strict=True)


def windows_rs_archive(path, cargo_home):
    if not path.is_relative_to(cargo_home):
        return False
    parts = path.relative_to(cargo_home).parts
    return (len(parts) == 6 and parts[:2] == ("registry", "src")
            and re.fullmatch(r"index[.]crates[.]io-[0-9a-f]+", parts[2])
            and parts[3:] == ("windows_x86_64_gnullvm-0.52.6", "lib", "libwindows.0.52.0.a")
            and hashlib.sha256(path.read_bytes()).hexdigest()
            == "7d7617eae9e20e8026c39861f3c59906772bc8370996b9de45d12f53e4c78465")


def input_origin(path, roots):
    for origin, root in roots.items():
        if windows_rs_archive(path, root) if origin == "windows-rs" else path.is_relative_to(root):
            break
    else:
        raise ValueError(f"LLD opened an unapproved input {path}")
    suffix = path.suffix.lower()
    rust_import = (origin == "project" and path.parent.name.startswith("rustc")
                   and path.name.lower().endswith(("_imports.lib", "_imports_indirect.lib")))
    if suffix not in {".o", ".obj", ".a", ".rlib"} and not rust_import:
        raise ValueError(f"unapproved link input type {path}")
    if suffix in {".a", ".rlib", ".lib"}:
        with path.open("rb") as archive:
            if archive.read(8) != b"!<arch>\n":
                raise ValueError(f"expected a self-contained archive {path}")
    return origin


def relocate(args, cwd, inputs, directories, selection=None):
    output = []
    arguments = iter(args)
    machine = None
    outputs = traces = selections = 0
    for arg in arguments:
        flag, equals, value = arg.partition("=")
        if arg == "-o":
            if Path(next(arguments)).suffix.lower() != ".exe":
                raise ValueError("expected a PE executable output")
            if selection is None:
                output.extend(["-o", OUTPUT])
            outputs += 1
        elif arg.startswith(TRACE):
            traces += 1
        elif flag == "--sysroot" and equals:
            # MinGW LLD ignores this Clang driver option.
            continue
        elif arg.startswith("-L"):
            directory = (cwd / (arg[2:] or next(arguments))).resolve()
            if directory in directories:
                output.append(f"-L{directories[directory].as_posix()}")
        elif flag in VALUE_FLAGS:
            value = value if equals else next(arguments)
            if not re.fullmatch(r"[\w$@?.+,-]+", value):
                raise ValueError(f"unexpected LLD option value {arg!r} {value!r}")
            if flag == "-m":
                machine = value
            output.extend([arg] if equals else [arg, value])
        elif arg.startswith(("/export:", "-export:")):
            name = arg.split(":", 1)[1]
            if name not in set(napi_symbols()):
                raise ValueError(f"unexpected COFF export {arg!r}")
            # Keep /export flags out of packaged kit/link.args so non-napi apps
            # export zero N-API symbols; thinpack-link emits them when `napi` is
            # selected, while standalone replay reproduces the captured link.
            if selection is None:
                output.append(arg)
        elif arg in FLAGS or re.fullmatch(r"-O[0-3]|-l:?[\w.+-]+", arg):
            output.append(arg)
        elif not arg.startswith(("-", "@")):
            source = (cwd / arg).resolve()
            if source == selection:
                selections += 1
            elif source in inputs:
                output.append(inputs[source].as_posix())
            else:
                raise ValueError(f"unopened GNU PE argument {arg!r}")
        else:
            raise ValueError(f"unsupported or unopened GNU PE argument {arg!r}")
    if machine != "i386pep" or outputs != 1 or traces != 1:
        raise ValueError("expected a single traced i386pep executable link")
    if selection is not None and selections != 1:
        raise ValueError("expected exactly one seed selection argument")
    # No implicit .drectve library lookup is needed: opened_paths rejects /defaultlib.
    output.append("--Xlink=/nodefaultlib")
    if selection is None:
        output.append(f"{TRACE}opened.rsp")
    return output


def copy_linker(linker, llvm_bin, host):
    system = Path(os.environ["SystemRoot"]) / "System32"
    readobj = llvm_bin / "llvm-readobj.exe"
    bin_dir = host / "bin"
    bin_dir.mkdir(parents=True)
    pending = [linker]
    copied = set()
    while pending:
        source = pending.pop()
        if source in copied:
            continue
        if source.resolve(strict=True).parent != llvm_bin or source.name.lower() not in LINKER_FILES:
            raise ValueError(f"unapproved linker host input: {source}")
        pe = sp.check_output([readobj, "--coff-imports", source], text=True)
        for dll in re.findall(r"^\s*Name: (.+\.dll)$", pe, re.M | re.I):
            if (not re.fullmatch(r"[A-Za-z0-9_.+-]+", dll)
                    or re.match(r"^(vcruntime|msvcp\d|msvcr\d|concrt)", dll, re.I)):
                raise ValueError(f"unapproved linker host import {dll}")
            if (llvm_bin / dll).is_file():
                pending.append(llvm_bin / dll)
            elif not dll.lower().startswith(("api-ms-", "ext-ms-")) and not (system / dll).is_file():
                raise ValueError(f"unavailable linker host import {dll}")
        destination = bin_dir / (HOST_LINKER if source == linker else source.name)
        shutil.copyfile(source, destination)
        copied.add(source)
        print(f"host {destination.name}")
    return bin_dir / HOST_LINKER


def stage_link(record, kit, host, env, selection=None, audit=None):
    cwd = Path((record / "cwd.txt").read_text(encoding="utf-8"))
    llvm_bin = Path(env["LLVM_MINGW_BIN"]).resolve(strict=True)
    cargo_home = Path(env.get("CARGO_HOME", Path.home() / ".cargo")).resolve(strict=True)
    roots = {
        "windows-rs": cargo_home,
        "llvm-mingw": llvm_bin.parent,
        "rust": Path(env["THINPACK_PROBE_RUST_LIB"]).resolve(strict=True),
        "project": (Path(env["CARGO_TARGET_DIR"]) / env["RUST_TARGET"]
                    / "release").resolve(strict=True),
    }
    wamr_root = record / "wamr"
    if wamr_root.is_dir():
        roots["wamr"] = wamr_root.resolve(strict=True)
    exe, args = clang_command((record / "clang.log").read_text(encoding="utf-8-sig"))
    linker = cwd / exe
    if linker.name.lower() == "ld.lld":
        linker = linker.with_name("ld.lld.exe")
    if linker.resolve(strict=True).parent != llvm_bin or linker.name.lower() != "ld.lld.exe":
        raise ValueError(f"expected the pinned GNU PE LLD, got {linker}")
    kit.mkdir()
    print(f"capture cwd {cwd}\nreplay cwd {kit}")
    directories = {}
    inputs = {}
    opened = dict.fromkeys(opened_paths(record / "opened.rsp"))
    if selection is not None:
        if selection not in opened:
            raise ValueError("the captured link did not open the seed selection")
        del opened[selection]
    for source in opened:
        origin = input_origin(source, roots)
        if origin == "wamr":
            if source.name != "libiwasm.a":
                raise ValueError(f"unexpected WAMR input {source}")
            relative = Path("inputs/libiwasm.a")
            source_name = Path("libiwasm.a")
        else:
            directory = directories.setdefault(source.parent, Path("inputs") / str(len(directories)))
            relative = directory / source.name
            source_name = source.relative_to(roots[origin])
        if audit is not None:
            audit(origin, source_name, relative)
        dest = kit / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, dest)
        inputs[source] = relative
        print(f"input {relative.as_posix()} <- {origin}/{source_name.as_posix()}")

    args = relocate(args, cwd, inputs, directories, selection)
    expected = {(kit / name).resolve(strict=True) for name in inputs.values()}
    return copy_linker(linker, llvm_bin, host), args, expected


def detached_env(temp):
    temp.mkdir()
    return {"SystemRoot": os.environ["SystemRoot"], "PATH": "", "TEMP": str(temp), "TMP": str(temp)}


def check_trace(trace, expected):
    actual = set(opened_paths(trace))
    if actual != expected:
        raise ValueError(f"relocated LLD inputs differ: extra={actual - expected}, missing={expected - actual}")


def replay(record, kit):
    host = kit.with_name("host")
    tool, args, expected = stage_link(record, kit, host, os.environ)
    response = sp.list2cmdline(args)
    (kit / RESPONSE).write_text(response + "\n", encoding="utf-8")
    print(f"{tool.name} @{RESPONSE}\n{response}")
    env = detached_env(kit / "tmp")
    sp.run([tool, "-flavor", "gnu", f"@{RESPONSE}"], cwd=kit, env=env, check=True)
    check_trace(kit / "opened.rsp", expected)
    print(f"PASS relocated GNU PE link opened exactly {len(expected)} staged inputs")


def package(record, scratch, selection, xtask, channel):
    if os.name != "nt":
        raise ValueError("the GNU PE release requires native Windows x64")
    import tomllib

    from accept_windows_gnullvm import check_pe
    from manifest import finish
    from windows_gnullvm_notice import Notice

    env = {**os.environ, "RUST_TARGET": RUST_TARGET}
    llvm_bin = Path(env["LLVM_MINGW_BIN"]).resolve(strict=True)
    kit = scratch / "kit"
    host = scratch / "host"
    notice = Notice()
    tool, args, expected = stage_link(
        record, kit, host, env, selection.resolve(strict=True), notice.add,
    )
    expected_host = (LINKER_FILES - {"ld.lld.exe"}) | {HOST_LINKER}
    if {path.name.lower() for path in tool.parent.iterdir()} != expected_host:
        raise ValueError(f"unexpected LLVM-MinGW linker host closure in {tool.parent}")
    if any("\n" in arg or "\r" in arg for arg in args):
        raise ValueError("link kit arguments cannot contain newlines")
    (kit / "link.args").write_text("\n".join(args) + "\n", encoding="utf-8", newline="\n")
    seed = scratch / OUTPUT
    trace = scratch / "seed.rsp"
    clean = detached_env(scratch / "tmp")
    napi_exports = [f"/export:{symbol}" for symbol in napi_symbols()]
    sp.run([tool, "-flavor", "gnu", selection, *args, *napi_exports, "-o", seed,
            f"{TRACE}{trace.as_posix()}"], cwd=kit, env=clean, check=True)
    check_trace(trace, expected | {selection.resolve(strict=True)})
    check_napi_exports(xtask, seed)
    print(f"PASS GNU PE seed opened exactly {len(expected)} staged inputs plus its selection")
    modules = tomllib.loads((ROOT / "capabilities.toml").read_text(encoding="utf-8"))["modules"]
    manifest_env = {
        **clean,
        "THINPACK_KIT_TARGET": RUST_TARGET,
        "THINPACK_KIT_BACKEND": os.environ.get("THINPACK_KIT_BACKEND", "quickjs"),
    }
    libraries = json.loads(sp.check_output([xtask, "pe-imports", seed], env=env, text=True))
    readobj = llvm_bin / "llvm-readobj.exe"
    system = Path(os.environ["SystemRoot"]) / "System32"
    if check_pe(readobj, seed, system) != {dll.lower() for dll in libraries}:
        raise ValueError("seed imports differ from the kit manifest")
    wamr_licenses = record / "wamr/licenses"
    if wamr_licenses.is_dir():
        shutil.copytree(wamr_licenses, kit / "licenses", dirs_exist_ok=True)
    notice.write(kit, ROOT, env, channel)
    finish(kit, modules, seed, "gnu-pe-ucrt", "lld", libraries, env=manifest_env)


if __name__ == "__main__":
    if sys.argv[1] == "capture":
        capture(sys.argv[2:])
    elif sys.argv[1] == "package":
        record, scratch, selection, xtask, channel = sys.argv[2:]
        package(
            Path(record).resolve(),
            Path(scratch).resolve(),
            Path(selection).resolve(),
            Path(xtask).resolve(),
            channel,
        )
    else:
        replay(*(Path(arg).resolve() for arg in sys.argv[1:]))
