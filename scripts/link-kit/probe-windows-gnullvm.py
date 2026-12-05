"""Capture, replay, and prototype a native QuickJS GNU PE link kit."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess as sp
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[2]
RUST_TARGET = "x86_64-pc-windows-gnullvm"
TOOLCHAIN = f"1.99.1-{RUST_TARGET}"
LINKER_FILES = {"ld.lld.exe", "libc++.dll", "libunwind.dll", "libllvm-23.dll"}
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
    env = {**os.environ, "CC_PRINT_OPTIONS": "1",
           "CC_PRINT_OPTIONS_FILE": str(record / "clang.log")}
    # Keep rustc's arguments (including any @file) and let Clang expand them.
    sp.run([os.environ["CC"], *args, "-Xlinker", f"{TRACE}{(record / 'opened.rsp').as_posix()}"],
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


def copy_linker(linker, llvm_bin, kit):
    system = Path(os.environ["SystemRoot"]) / "System32"
    readobj = llvm_bin / "llvm-readobj.exe"
    bin_dir = kit / "bin"
    bin_dir.mkdir()
    pending = [linker]
    copied = set()
    while pending:
        source = pending.pop()
        if source in copied:
            continue
        if source.resolve(strict=True).parent != llvm_bin:
            raise ValueError(f"linker host input is outside pinned LLVM-MinGW bin: {source}")
        pe = sp.check_output([readobj, "--coff-imports", source], text=True)
        for dll in re.findall(r"^\s*Name: (.+\.dll)$", pe, re.M | re.I):
            if (not re.fullmatch(r"[A-Za-z0-9_.+-]+", dll)
                    or re.match(r"^(vcruntime|msvcp\d|msvcr\d|concrt)", dll, re.I)):
                raise ValueError(f"unapproved linker host import {dll}")
            if (llvm_bin / dll).is_file():
                pending.append(llvm_bin / dll)
            elif not dll.lower().startswith(("api-ms-", "ext-ms-")) and not (system / dll).is_file():
                raise ValueError(f"unavailable linker host import {dll}")
        shutil.copyfile(source, bin_dir / source.name)
        copied.add(source)
        print(f"host {source.name}")
    return bin_dir / linker.name


def stage_link(record, kit, env, selection=None):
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
        directory = directories.setdefault(source.parent, Path("inputs") / str(len(directories)))
        relative = directory / source.name
        dest = kit / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, dest)
        inputs[source] = relative
        print(f"input {relative.as_posix()} <- {origin}/{source.relative_to(roots[origin]).as_posix()}")

    args = relocate(args, cwd, inputs, directories, selection)
    expected = {(kit / name).resolve(strict=True) for name in inputs.values()}
    return copy_linker(linker, llvm_bin, kit), args, expected


def detached_env(temp):
    temp.mkdir()
    return {"SystemRoot": os.environ["SystemRoot"], "PATH": "", "TEMP": str(temp), "TMP": str(temp)}


def check_trace(trace, expected):
    actual = set(opened_paths(trace))
    if actual != expected:
        raise ValueError(f"relocated LLD inputs differ: extra={actual - expected}, missing={expected - actual}")


def replay(record, kit):
    tool, args, expected = stage_link(record, kit, os.environ)
    response = sp.list2cmdline(args)
    (kit / RESPONSE).write_text(response + "\n", encoding="utf-8")
    print(f"{tool.name} @{RESPONSE}\n{response}")
    env = detached_env(kit / "tmp")
    sp.run([tool, f"@{RESPONSE}"], cwd=kit, env=env, check=True)
    check_trace(kit / "opened.rsp", expected)
    print(f"PASS relocated GNU PE link opened exactly {len(expected)} staged inputs")


def build_environment(scratch):
    llvm_bin = Path(os.environ["LLVM_MINGW_BIN"]).resolve(strict=True)
    cc = (llvm_bin / "x86_64-w64-mingw32-clang.exe").as_posix()
    env = {key: value for key, value in os.environ.items()
           if key not in {"INCLUDE", "LIB", "LIBPATH", "THINPACK_KIT_CAPTURE"}}
    env.update({
        "CC": cc,
        "CXX": (llvm_bin / "x86_64-w64-mingw32-clang++.exe").as_posix(),
        "AR": (llvm_bin / "llvm-ar.exe").as_posix(),
        "RANLIB": (llvm_bin / "llvm-ranlib.exe").as_posix(),
        "CXXFLAGS_x86_64_pc_windows_gnullvm": "-stdlib=libc++",
        "CXXSTDLIB_x86_64_pc_windows_gnullvm": "c++",
        "CXXSTDLIB_STATIC_x86_64_pc_windows_gnullvm": "1",
        "CARGO_TARGET_DIR": str(scratch / "target"),
        "CARGO_INCREMENTAL": "0",
        "CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER": cc,
        "CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUSTFLAGS":
            "-C link-self-contained=no -C target-feature=+crt-static",
        "RUST_TARGET": RUST_TARGET,
    })
    return env


def build(output):
    if os.name != "nt":
        raise ValueError("the GNU PE kit prototype requires native Windows x64")
    if output.exists():
        raise ValueError(f"expected a fresh output directory: {output}")
    import tomllib

    from manifest import finish

    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".gnu-pe-", dir=output.parent) as staging:
        scratch = Path(staging)
        env = build_environment(scratch)
        rustup = ["rustup", "run", TOOLCHAIN]
        env["THINPACK_PROBE_RUST_LIB"] = sp.check_output(
            [*rustup, "rustc", "--print", "target-libdir", "--target", RUST_TARGET],
            cwd=ROOT, env=env, text=True).strip()
        winpthreads = Path(sp.check_output(
            [env["CC"], "--print-file-name=libwinpthread.a"], env=env, text=True).strip())
        llvm_bin = Path(env["LLVM_MINGW_BIN"]).resolve(strict=True)
        if not winpthreads.is_absolute() or not winpthreads.resolve(strict=True).is_relative_to(llvm_bin.parent):
            raise ValueError(f"expected the pinned LLVM-MinGW winpthreads archive, got {winpthreads}")
        symbols = sp.check_output([llvm_bin / "llvm-nm.exe", "--defined-only", winpthreads],
                                  env=env, text=True)
        if not re.search(r"\sT clock_gettime64$", symbols, re.M):
            raise ValueError(f"{winpthreads} does not define clock_gettime64")

        cargo_args = ["--locked", "-j4", "--release", "--target", RUST_TARGET]
        sp.run([*rustup, "cargo", "build", *cargo_args, "-p", "xtask", "-p", "thinpack-cli"],
               cwd=ROOT, env=env, check=True)
        release = Path(env["CARGO_TARGET_DIR"]) / RUST_TARGET / "release"
        xtask = release / "xtask.exe"
        selection = scratch / "seed.o"
        sp.run([xtask, "link-selection", RUST_TARGET, selection], env=env, check=True)
        record = scratch / "record"
        record.mkdir()
        capture_env = {
            **env,
            "THINPACK_PROBE_RECORD": str(record),
            "THINPACK_KIT_CAPTURE": str(Path(__file__).resolve()),
            "THINPACK_KIT_PYTHON": sys.executable,
        }
        sp.run([*rustup, "cargo", "rustc", *cargo_args, "-p", "thinpack-rt", "--bin", "thinpack-rt",
                "--no-default-features", "--features", "link-kit,backend-quickjs", "--",
                "-C", f"link-arg={winpthreads.as_posix()}", "-C", f"link-arg={selection.as_posix()}",
                "-C", f"linker={xtask.as_posix()}", "-C", "save-temps"],
               cwd=ROOT, env=capture_env, check=True)

        distribution = scratch / "distribution"
        distribution.mkdir()
        kit = distribution / "link-kit"
        tool, args, expected = stage_link(record, kit, env, selection.resolve(strict=True))
        if {path.name.lower() for path in tool.parent.iterdir()} != LINKER_FILES:
            raise ValueError(f"unexpected LLVM-MinGW linker host closure in {tool.parent}")
        if any("\n" in arg or "\r" in arg for arg in args):
            raise ValueError("link kit arguments cannot contain newlines")
        (kit / "link.args").write_text("\n".join(args) + "\n", encoding="utf-8", newline="\n")
        seed = distribution / OUTPUT
        trace = scratch / "seed.rsp"
        clean = detached_env(scratch / "tmp")
        sp.run([tool, selection, *args, "-o", seed, f"{TRACE}{trace.as_posix()}"],
               cwd=kit, env=clean, check=True)
        check_trace(trace, expected | {selection.resolve(strict=True)})
        print(f"PASS GNU PE seed opened exactly {len(expected)} staged inputs plus its selection")
        modules = tomllib.loads((ROOT / "capabilities.toml").read_text(encoding="utf-8"))["modules"]
        capabilities = sp.check_output([seed, "--capabilities"], cwd=distribution, env=clean, text=True)
        reported = [line.removeprefix("module ") for line in capabilities.splitlines()
                    if line.startswith("module ")]
        if sorted(reported) != sorted(modules):
            raise ValueError(f"seed modules don't match capabilities.toml: {reported}")
        print(f"Seed capability catalog ({len(reported)} modules): {', '.join(sorted(reported))}")
        manifest_env = {**clean, "THINPACK_KIT_TARGET": RUST_TARGET, "THINPACK_KIT_BACKEND": "quickjs"}
        libraries = json.loads(sp.check_output([xtask, "pe-imports", seed], env=env, text=True))
        finish(kit, modules, seed, "gnu-pe-ucrt", "lld", libraries, env=manifest_env)
        shutil.copyfile(release / "thinpack.exe", distribution / "thinpack.exe")
        distribution.rename(output)


if __name__ == "__main__":
    if sys.argv[1] == "capture":
        capture(sys.argv[2:])
    elif sys.argv[1] == "build":
        [output] = sys.argv[2:]
        build(Path(output).resolve())
    else:
        replay(*(Path(arg).resolve() for arg in sys.argv[1:]))
