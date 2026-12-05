"""Exercise an in-place MSVC relink on a disposable Windows runner."""

import hashlib
import json
import os
import re
from pathlib import Path, PureWindowsPath
import runpy
import shutil
import struct
import subprocess as sp
import sys
import tempfile
import tomllib


TARGET = "x86_64-pc-windows-msvc"
REVISION = "1167d792072f964e0397adc729c9e9503b2b9a98"
CRT_FLAGS = "-C target-feature=+crt-static"
LEGACY_STDIO = "legacy_stdio_definitions.lib"
CXX_CRT = "libcpmt.lib"
CRT_LIBS = {LEGACY_STDIO, CXX_CRT, "libcmt.lib", "libucrt.lib", "libvcruntime.lib",
            "msvcrt.lib", "msvcprt.lib", "ucrt.lib", "vcruntime.lib", "oldnames.lib"}
CRT_SYMBOLS = {"mainCRTStartup", "__scrt_common_main_seh", "__security_init_cookie",
               "__acrt_iob_func", "__stdio_common_vfprintf", "__CxxFrameHandler3",
               "__CxxFrameHandler4", "malloc", "printf"}

# The driver lives in the proposal checkout. Reuse helpers from the frozen product checkout.
product = Path(os.environ["THINPACK_PROBE_PRODUCT"]) if sys.argv[1:2] == ["capture"] else Path.cwd()
sys.path.insert(0, str(product / "scripts/link-kit"))
import native


def build(backend):
    if os.name != "nt" or not os.environ.get("LIB"):
        raise SystemExit("Run in a native x64 Visual Studio developer prompt")
    if sp.check_output(["git", "rev-parse", "HEAD"], text=True).strip() != REVISION:
        raise SystemExit(f"Expected product checkout {REVISION}")
    rustc = ["rustup", "run", native.TOOLCHAIN, "rustc"]
    version = sp.check_output([*rustc, "-vV"], text=True)
    print(version, end="")
    if f"host: {TARGET}" not in version.splitlines():
        raise SystemExit(f"Expected native Rust toolchain for {TARGET}")
    sysroot = sp.check_output([*rustc, "--print", "sysroot"], text=True).strip()

    with tempfile.TemporaryDirectory(prefix="tp-win-") as folder:
        scratch = Path(folder).resolve()
        env = {**native.without_capture(), "CARGO_TARGET_DIR": str(scratch / "target")}
        env.pop("CARGO_ENCODED_RUSTFLAGS", None)
        native.cargo("build", "--locked", "-p", "xtask", env=env)
        xtask = scratch / "target/debug/xtask.exe"
        native.cargo(
            "build", "--locked", "--release", "--target", TARGET, "-p", "thinpack-cli",
            env={**env, "RUSTFLAGS": f"{CRT_FLAGS} -C link-arg=/IGNORE:4098"},
        )
        print(f"PASS {backend}: release CLI build")
        native.cargo(
            "rustc", "--locked", "-j4", "--release", "--target", TARGET, "-p", "thinpack-rt",
            "--no-default-features", "--features", f"link-kit,backend-{backend}", "--",
            "-C", f"linker={xtask}", "-C", "linker-flavor=lld-link",
            env={
                **env,
                "RUSTFLAGS": CRT_FLAGS,
                "THINPACK_KIT_CAPTURE": str(Path(__file__).resolve()),
                "THINPACK_KIT_PYTHON": sys.executable,
                "THINPACK_KIT_XTASK": str(xtask),
                "THINPACK_KIT_STAGE": str(scratch),
                "THINPACK_KIT_SYSROOT": sysroot,
                "THINPACK_KIT_BACKEND": backend,
                "THINPACK_KIT_TARGET": TARGET,
                "THINPACK_PROBE_PRODUCT": str(native.ROOT),
            },
        )


def capture(args):
    scratch = Path(os.environ["THINPACK_KIT_STAGE"])
    xtask = Path(os.environ["THINPACK_KIT_XTASK"])
    sysroot = Path(os.environ["THINPACK_KIT_SYSROOT"])
    backend = os.environ["THINPACK_KIT_BACKEND"]
    cli = scratch / "target" / TARGET / "release/thinpack.exe"
    kit = cli.with_name("link-kit")
    (kit / "bin").mkdir(parents=True)
    lld = kit / "bin/rust-lld.exe"
    shutil.copyfile(sysroot / "lib/rustlib" / TARGET / "bin/rust-lld.exe", lld)
    for dll in (sysroot / "bin").glob("*LLVM*.dll"):
        shutil.copyfile(dll, lld.with_name(dll.name))

    argv = list(native.arguments(args, msvc=True))
    if argv[:2] == ["-flavor", "link"]:
        del argv[:2]
    [seed] = [Path(arg[5:]).resolve() for arg in argv if arg.lower().startswith("/out:")]
    relink = ["/lldignoreenv", "/noimplib"]
    for arg in argv:
        lower = arg.lower()
        if lower.startswith(("/out:", "/pdb", "/debug", "/natvis:")):
            continue
        if lower.startswith("/libpath:"):
            arg = f"/libpath:{Path(arg[9:]).resolve()}"
        elif not arg.startswith("/") and Path(arg).is_file():
            arg = str(Path(arg).resolve())
        relink.append(arg)
    relink.extend(f"/libpath:{Path(path).resolve()}" for path in os.environ["LIB"].split(os.pathsep) if path)
    searches = [Path(arg[9:]) for arg in relink if arg.lower().startswith("/libpath:")]
    roots = [(label, Path(path).resolve()) for label, variable in (
        ("msvc", "VCToolsInstallDir"), ("sdk", "WindowsSdkDir"), ("ucrt", "UniversalCRTSdkDir"),
    ) if (path := os.environ.get(variable))]
    roots.extend([("rust", sysroot), ("build", scratch), *(("search", path) for path in searches)])
    present = report_libraries("baseline", "present", (path / name for path in searches for name in CRT_LIBS
                                                      if (path / name).is_file()), roots)
    for name in sorted(CRT_LIBS - present):
        print(f"LINK baseline absent-in-search {name}")
    for kind, name in sorted({library_arg(arg) for arg in relink}):
        if name in CRT_LIBS or (kind == "nodefaultlib" and not name):
            print(f"LINK baseline argument {kind} {name}".rstrip())

    empty_path = scratch / "empty-path"
    empty_path.mkdir()
    env = {
        "SystemRoot": os.environ["SystemRoot"],
        "PATH": str(empty_path),
        "TEMP": str(scratch),
        "TMP": str(scratch),
    }
    selection = scratch / "selection.o"
    native.run(xtask, "link-selection", TARGET, selection, env=native.without_capture())
    if not link_seed(lld, selection, seed, kit, env, relink, roots, "baseline"):
        raise SystemExit("Baseline seed link failed")
    modules = tomllib.loads((native.ROOT / "capabilities.toml").read_text())["modules"]
    os.environ.pop("THINPACK_KIT_CAPTURE")
    native.finish(kit, modules, seed, "msvc", "lld", [])
    verify(cli, kit, seed, backend, xtask, env)

    excluded = (LEGACY_STDIO, CXX_CRT) if backend == "v8" else (LEGACY_STDIO,)
    candidate = scratch / "exclude"
    candidate_kit = candidate / "link-kit"
    candidate_kit.mkdir(parents=True)
    candidate_seed = candidate / "seed.exe"
    if not link_seed(lld, selection, candidate_seed, candidate_kit, env, relink, roots, "exclude", excluded):
        if len(excluded) == 2:
            for name in excluded:
                single = scratch / f"without-{name}"
                single.mkdir()
                link_seed(lld, selection, single / "seed.exe", single, env, relink, roots, single.name, (name,))
        raise SystemExit("Exclusion seed link failed")
    candidate_cli = candidate / cli.name
    shutil.copyfile(cli, candidate_cli)
    shutil.copytree(kit / "bin", candidate_kit / "bin")
    native.finish(candidate_kit, modules, candidate_seed, "msvc", "lld", [])
    verify(candidate_cli, candidate_kit, candidate_seed, backend, xtask, env)


def library_arg(arg):
    flag, colon, value = arg.partition(":")
    flag = flag[1:].lower() if flag.startswith(("/", "-")) else ""
    if flag in {"defaultlib", "nodefaultlib", "wholearchive"}:
        name = PureWindowsPath(value).name.lower()
        return flag, name if not name or name.endswith(".lib") else f"{name}.lib"
    name = PureWindowsPath(arg).name.lower()
    return ("direct", name) if name.endswith(".lib") and not (flag and colon) else ("", "")


def link_seed(lld, selection, seed, kit, env, args, roots, label, excluded=()):
    print(f"LINK {label} exclude {' '.join(excluded) or '(none)'}")
    relink = []
    for arg in args:
        kind, name = library_arg(arg)
        if kind != "nodefaultlib" and name in excluded:
            continue
        relink.append(arg)
    relink.extend(f"/nodefaultlib:{name}" for name in excluded)
    # Keep captured inputs in place while rustc's temporary objects still exist.
    (kit / "relink.rsp").write_text(sp.list2cmdline(relink) + "\n", encoding="utf-8")
    (kit / "link.args").write_text("@relink.rsp\n", encoding="utf-8")
    opened = kit.parent / f"{label}-opened.rsp"
    result = sp.run([lld, "-flavor", "link", selection, "@relink.rsp", f"/OUT:{seed}",
                     f"/linkreprofullpathrsp:{opened}", "/verbose", "/demangle:no", "/errorlimit:16"],
                    cwd=kit, env=env, text=True, errors="replace", stdout=sp.PIPE, stderr=sp.STDOUT)
    loaded = {}
    for archive, symbol in re.findall(r"Loaded (.+?)\([^\n]*\) for (\S+)", result.stdout):
        name = PureWindowsPath(archive).name.lower()
        if ((name in CRT_LIBS or symbol in CRT_SYMBOLS) and re.fullmatch(r"[\w.+-]+", name)
                and re.fullmatch(r"[\w?$@.]+", symbol)):
            loaded.setdefault(name, set()).add(symbol)
    for name, symbols in sorted(loaded.items()):
        sample = sorted(symbols & CRT_SYMBOLS) + sorted(symbols - CRT_SYMBOLS)[:3]
        print(f"LINK {label} loaded {name} for {', '.join(sample)} ({len(symbols)} traced symbols)")
    if result.returncode:
        for symbol in dict.fromkeys(re.findall(r"undefined symbol: ([\w?$@.]+)\s*$", result.stdout, re.M)):
            print(f"LINK {label} undefined {symbol}")
        for path in re.findall(r"could not open '([^']+)'", result.stdout):
            print(f"LINK {label} could not open {PureWindowsPath(path).name}")
        if "too many errors emitted" in result.stdout:
            print(f"LINK {label} diagnostics truncated")
        print(f"LINK {label} failed ({result.returncode})")
        return False
    opened_libs = report_libraries(label, "opened", opened_paths(opened), roots)
    if opened_libs.intersection(excluded):
        raise ValueError(f"{label}: an excluded library still opened")
    print(f"PASS {label}: all-module COFF seed build ({seed.stat().st_size} raw bytes)")
    return True


def opened_paths(opened):
    for line in opened.read_text(encoding="utf-8").splitlines():
        if not (line.startswith('"') and line.endswith('"')):
            raise ValueError("unexpected LLD input record")
        record = line[1:-1]
        for prefix in ("/defaultlib:", "/wholearchive:"):
            if record.lower().startswith(prefix):
                record = record[len(prefix):]
                break
        yield Path(record)


def report_libraries(label, state, paths, roots):
    summary = set()
    for path in paths:
        if path.suffix.lower() != ".lib" or not re.fullmatch(r"[A-Za-z0-9_.+-]+", path.name):
            continue
        path = path.resolve()
        origin = next((origin for origin, root in roots if path.is_relative_to(root)), "other")
        if origin == "sdk" and "ucrt" in (part.lower() for part in path.parts):
            origin = "ucrt"
        summary.add((origin, path.name.lower()))
    if state == "opened" and not summary:
        raise ValueError("no .lib files in the successful LLD input trace")
    for origin, name in sorted(summary):
        print(f"LINK {label} {state} {origin} {name}")
    return {name for _, name in summary}


def verify(cli, kit, seed, backend, xtask, env):
    verifier = runpy.run_path(str(native.ROOT / "scripts/link-kit/verify-release.py"))
    run = verifier["run"]
    verifier["verify_sums"](kit, kit / "SHA256SUMS")
    app = kit.parent / "app"
    app.mkdir()
    env = {**env, "THINPACK_CACHE": str(kit.parent / "pack-cache")}
    entry = app / "app.cjs"
    message = app / "message.txt"
    asset = app / "asset.bin"
    entry.write_text(verifier["APP"], encoding="utf-8")
    message.write_bytes(b"from fs")
    asset.write_bytes(b"from SEA")
    packed = app / "app.exe"
    print(run(cli, "pack", entry.name, "--asset", "seed=asset.bin", "-o", packed, cwd=app, env=env), end="")
    [linked] = list(Path(env["THINPACK_CACHE"]).glob("link-kits/*/*/thinpack-rt.exe"))
    print(f"PASS {backend}: pack linked a fresh runtime with an empty PATH")

    runtime = linked.read_bytes()
    image = packed.read_bytes()
    size, magic, version, reserved = struct.unpack_from("<Q8sII", image, len(image) - 24)
    prefix = runtime + bytes(-len(runtime) % 8)
    if ((magic, version, reserved) != (b"THINPACK", 6, 0) or size == 0
            or len(image) != len(prefix) + size + 24 or not image.startswith(prefix)):
        raise ValueError("packed PE does not contain the expected payload overlay")
    print(f"PASS {backend}: payload overlay ({size} payload bytes, {len(image)} raw exe bytes)")

    for source in (entry, message, asset):
        source.unlink()
    expected = {"answer": 42, "greeting": "from fs", "hash": hashlib.sha256(b"from SEA").hexdigest()}
    if json.loads(run(packed, cwd=env["PATH"], env=env)) != expected:
        raise ValueError("packed executable did not preserve its files, SEA asset and SQLite result")
    print(f"PASS {backend}: generated executable launched with an empty PATH")

    metadata = run(linked, "--template-info", env=env).splitlines()
    selected = run(linked, "--capabilities", env=env).splitlines()
    if f"backend {backend}" not in metadata or "module sqlite" not in selected or "module inspector" in selected:
        raise ValueError(f"unexpected linked runtime metadata: {metadata}, {selected}")
    print(f"{backend} raw bytes: CLI {cli.stat().st_size}, all modules {seed.stat().st_size}, "
          f"selected runtime {len(runtime)}, packed app {len(image)}")
    if len(runtime) >= seed.stat().st_size:
        raise ValueError("selected runtime is no smaller than the all-module seed")
    for removed in ("--rebuild", "--source"):
        result = sp.run([cli, "pack", entry.name, removed], text=True, capture_output=True, cwd=app, env=env)
        if result.returncode != 2 or f"unknown option `{removed}`" not in result.stderr:
            raise ValueError(f"retired pack option still exposed: {removed}")
    tools = kit / "bin"
    verifier["platform_checks"](
        [cli, seed, linked, packed, tools / "rust-lld.exe", *tools.glob("*.dll")], TARGET, xtask,
    )
    print(f"PASS {backend}: capability selection, raw size, retired options and PE imports")


if __name__ == "__main__":
    if sys.argv[1:2] == ["capture"]:
        capture(sys.argv[2:])
    elif sys.argv[1:] in (["quickjs"], ["v8"]):
        build(sys.argv[1])
    else:
        raise SystemExit("Usage: probe-windows.py <quickjs|v8>")
