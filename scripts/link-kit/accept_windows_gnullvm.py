"""Exercise an extracted Windows QuickJS distribution on native Windows."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess as sp
import sys
import tomllib

from manifest import file_hash


ROOT = Path(__file__).resolve().parents[2]
LINKER_DLLS = {"libc++.dll", "libunwind.dll", "libllvm-23.dll"}
APP = """
const fs = require('node:fs');
const { getAsset } = require('node:sea');
const { DatabaseSync } = require('node:sqlite');
fs.writeFileSync(process.env.THINPACK_APP_MARKER, 'executed');
const db = new DatabaseSync(':memory:');
const { answer } = db.prepare('SELECT 42 AS answer').get();
db.close();
const file = fs.readFileSync(__dirname + '/message.txt', 'utf8');
const asset = Buffer.from(getAsset('seed')).toString('utf8');
console.log(JSON.stringify({ answer, file, asset }));
"""


def run(*args, **options):
    try:
        return sp.check_output(args, text=True, timeout=180, **options)
    except sp.CalledProcessError as error:
        print(error.output, end="", file=sys.stderr)
        raise


def check_pe(readobj, path, system, kit_dlls=()):
    dump = run(readobj, "--file-headers", "--coff-imports", path)
    if "Machine: IMAGE_FILE_MACHINE_AMD64" not in dump or "Magic: 0x20B" not in dump:
        raise ValueError(f"{path}: expected an AMD64 PE32+ image")
    imports = {dll.lower() for dll in re.findall(r"^\s*Name: (\S+\.dll)$", dump, re.M | re.I)}
    if not any(dll.startswith("api-ms-win-crt-") or dll == "ucrtbase.dll" for dll in imports):
        raise ValueError(f"{path}: expected a Windows system UCRT import")
    for dll in imports:
        if re.match(r"^(vcruntime|msvcp\d|msvcr[\dt]|concrt|ucrtbased)", dll):
            raise ValueError(f"{path}: unexpected runtime import {dll}")
        if dll not in kit_dlls and not dll.startswith(("api-ms-", "ext-ms-")) and not (system / dll).is_file():
            raise ValueError(f"{path}: import outside System32 and the allowed linker DLLs: {dll}")
    print(f"{path.name}: {path.stat().st_size} B, SHA-256 {file_hash(path)}, imports {sorted(imports)}",
          flush=True)
    return imports


def capabilities(exe, env, cwd):
    backend, *lines = run(exe, "--capabilities", env=env, cwd=cwd).splitlines()
    if backend != "backend quickjs":
        raise ValueError(f"{exe}: unexpected backend {backend}")
    return {line.removeprefix("module ") for line in lines if line.startswith("module ")}


def capability_listing(cli, entry, env, cwd, link_kit):
    lines = run(cli, "pack", entry.name, *link_kit, "--list-capabilities", env=env, cwd=cwd).splitlines()
    return {line.split()[0] for line in lines[1:] if line.strip()}


def cached_runtime(cache, expected, version, env, cwd, purpose):
    runtimes = list((cache / "link-kits").glob("*/*/thinpack-rt.exe"))
    matches = [runtime for runtime in runtimes if capabilities(runtime, env, cwd) == expected]
    if len(matches) != 1:
        raise ValueError(f"{purpose}: expected one cached runtime with {sorted(expected)}, got {matches}")
    metadata = dict(line.split(maxsplit=1) for line in
                    run(matches[0], "--template-info", env=env, cwd=cwd).splitlines() if " " in line)
    if metadata.get("version") != version:
        raise ValueError(f"{purpose}: runtime version differs from the release kit: {metadata}")
    return matches[0]


def require_single_cached_runtime(cache, purpose):
    runtimes = list((cache / "link-kits").glob("*/*/thinpack-rt.exe"))
    if len(runtimes) != 1:
        raise ValueError(f"{purpose}: expected one freshly cached runtime, got {runtimes}")


def check_overlay(runtime, output):
    template = runtime.read_bytes()
    image = output.read_bytes()
    prefix = template + bytes(-len(template) % 8)
    trailer = struct.Struct("<Q8sII")
    size, magic, version, reserved = trailer.unpack_from(image, len(image) - trailer.size)
    if ((magic, version, reserved) != (b"THINPACK", 6, 0) or size == 0
            or len(image) != len(prefix) + size + trailer.size or not image.startswith(prefix)):
        raise ValueError(f"{output}: expected the selected PE with a Thinpack payload overlay")


def pack_case(cli, case, env, filename, source, required, excluded, assets=(), link_kit=()):
    entry = case / filename
    entry.write_text(source, encoding="utf-8")
    output = entry.with_suffix(".exe")
    cache = case / "cold cache"
    env = {**env, "THINPACK_CACHE": str(cache)}
    expected = {line.split()[0] for line in
                run(cli, "pack", entry.name, *link_kit, "--list-capabilities", *assets,
                    env=env, cwd=case).splitlines()[1:]}
    if cache.exists():
        raise ValueError(f"{filename}: capability listing created the pack cache")
    print(run(cli, "pack", entry.name, *link_kit, *assets, "-o", output,
              env=env, cwd=case), end="", flush=True)
    [runtime] = (cache / "link-kits").glob("*/*/thinpack-rt.exe")
    selected = capabilities(runtime, env, case)
    if selected != expected or not required <= selected or excluded & selected:
        raise ValueError(f"{filename}: unexpected selected capabilities {sorted(selected)}")
    check_overlay(runtime, output)
    entry.unlink()
    print(f"{filename} closure {sorted(selected)}", flush=True)
    return runtime, output


def retired_template_rejection(cli, mode, link_kit, entry, packed, env):
    rejected_output = mode / "retired-template.exe"
    commands = [
        ([cli, "pack", entry.name, *link_kit, "--template", "retired-runtime.exe", "-o", rejected_output],
         rejected_output),
        ([cli, "run", entry.name, *link_kit, "--template", "retired-runtime.exe"], None),
        ([cli, "warm-cache", packed, *link_kit, "--template", "retired-runtime.exe"], None),
    ]
    for args, created_output in commands:
        result = sp.run(args, cwd=mode, env=env, capture_output=True, text=True, timeout=180)
        if result.returncode != 2 or "unknown option `--template`" not in result.stderr:
            raise ValueError(f"expected retired --template rejection, got exit {result.returncode}: {result.stderr}")
        if created_output is not None and created_output.exists():
            raise ValueError(f"retired --template command created {created_output}")


def accept_windows_examples(cli, mode, env, readobj, system, empty):
    examples = {
        "hello-fs.js": ({"fs"}, ("hello from fs", "isFile: true")),
        "hello-os.js": ({"os"}, ("platform: win32", "cpus: true", "totalmem: true", "interfaces: true")),
        "hello-pipe.js": ({"net"}, ("listening", "server connection", "connected", 'client end: "pipe ok"')),
        "hello-cluster.js": ({"cluster"}, ("cluster start: primary=true", "forked", "worker branch",
                                             "worker sent", "primary: worker online",
                                             "worker exit: code=0 signal=null")),
    }
    for filename, (required, expected_output) in examples.items():
        case = mode / f"{Path(filename).stem} pack"
        case.mkdir()
        runtime, artifact = pack_case(
            cli, case, env, filename, (ROOT / "examples" / filename).read_text(encoding="utf-8"),
            required, {"inspector"},
        )
        imports = check_pe(readobj, runtime, system)
        artifact = standalone(artifact)
        output = run(artifact, env=env, cwd=empty)
        if not all(text in output for text in expected_output):
            raise ValueError(f"{filename}: unexpected output:\n{output}")
        if filename == "hello-fs.js":
            mtime = re.search(r"^mtimeMs: ([0-9.]+)$", output, re.M)
            if mtime is None or abs(float(mtime[1]) - 2_000_000) > 1:
                raise ValueError(f"hello-fs.js reported an unexpected mtime: {output}")
        if check_pe(readobj, artifact, system) != imports:
            raise ValueError(f"{artifact}: packing changed PE imports")
    print("PASS packed Windows examples", flush=True)


def accept_windows_run(cli, mode, env, link_kit, version):
    entry = mode / "loose-run.cjs"
    entry.write_text("console.log('loose run')\n", encoding="utf-8")
    cache = mode / "run cache"
    run_env = {**env, "THINPACK_CACHE": str(cache)}
    expected = capability_listing(cli, entry, run_env, mode, link_kit)
    if run(cli, "run", entry.name, *link_kit, env=run_env, cwd=mode).strip() != "loose run":
        raise ValueError("thinpack run did not execute the loose source")
    cached_runtime(cache, expected, version, run_env, mode, "loose run")
    require_single_cached_runtime(cache, "loose run")


def require_rejection(cli, entry, env, diagnostic):
    output = entry.with_suffix(".exe")
    result = sp.run([cli, "pack", entry, "-o", output], cwd=entry.parent, env=env,
                    capture_output=True, text=True, timeout=180)
    if result.returncode != 1 or output.exists() or diagnostic not in result.stderr:
        raise ValueError(f"expected {diagnostic!r}, got exit {result.returncode}: {result.stderr}")


def standalone(output):
    folder = output.parent / "standalone"
    folder.mkdir()
    return output.rename(folder / output.name)


def accept(distribution, work, readobj, seed_size=None):
    system_root = os.environ["SystemRoot"]
    system = Path(system_root) / "System32"
    empty = work / "empty path"
    empty.mkdir()
    env = {"SystemRoot": system_root, "PATH": str(empty), "TEMP": str(work), "TMP": str(work),
           "THINPACK_CACHE": str(work / "fresh execution cache")}
    source_kit = distribution / "link-kit"
    if (distribution / "thinpack-rt.exe").exists():
        raise ValueError("release distribution unexpectedly ships a sibling runtime")
    manifest = json.loads((source_kit / "kit.json").read_text(encoding="utf-8"))
    expected = (2, "x86_64-pc-windows-gnullvm", "gnu-pe-ucrt", "quickjs", "lld")
    if tuple(manifest[key] for key in ("format", "target", "abi", "backend", "linker")) != expected:
        raise ValueError(f"unexpected kit manifest {manifest}")
    catalog = set(tomllib.loads((ROOT / "capabilities.toml").read_text(encoding="utf-8"))["modules"])
    if set(manifest["modules"]) != catalog:
        raise ValueError("release kit manifest does not carry the full capability catalog")
    sums = (source_kit / "SHA256SUMS").read_bytes()
    actual = {path.relative_to(source_kit).as_posix() for path in source_kit.rglob("*") if path.is_file()}
    actual -= {"SHA256SUMS", "kit.json"}
    listed = set()
    for line in sums.decode("utf-8").splitlines():
        digest, relative = line.split("  ", 1)
        if relative in listed or relative not in actual or file_hash(source_kit / relative) != digest:
            raise ValueError(f"unexpected checksum entry {relative}")
        listed.add(relative)
    if listed != actual or hashlib.sha256(sums).hexdigest() != manifest["id"]:
        raise ValueError("kit inventory or ID does not match SHA256SUMS")
    notice = (source_kit / "NOTICE").read_text(encoding="utf-8")
    if {line.split(" <- ")[0] for line in notice.splitlines() if " <- " in line} != {
            path for path in actual if path.startswith("inputs/")}:
        raise ValueError("Windows NOTICE does not cover the staged link inputs")
    print(notice, flush=True)
    for path in sorted(actual):
        if path.startswith("licenses/"):
            print(f"License: {path}", flush=True)
    files = listed | {"kit.json", "SHA256SUMS"}
    print(f"Raw kit: {sum((source_kit / path).stat().st_size for path in files)} B", flush=True)

    detached = work / "relocated distribution"
    kit = detached / "link-kit"
    shutil.copytree(source_kit, kit)
    cli = detached / "thinpack.exe"
    shutil.copyfile(distribution / cli.name, cli)
    explicit_home = work / "explicit distribution"
    explicit_home.mkdir()
    explicit_cli = explicit_home / cli.name
    shutil.copy2(cli, explicit_cli)
    explicit_kit = work / "explicit kit"
    shutil.copytree(source_kit, explicit_kit)
    check_pe(readobj, cli, system)
    bin_files = sorted((kit / "bin").iterdir())
    if {path.name.lower() for path in bin_files} != LINKER_DLLS | {"ld.lld.exe"}:
        raise ValueError(f"unexpected bundled linker host files {bin_files}")
    for path in bin_files:
        check_pe(readobj, path, system, LINKER_DLLS)

    default_mode = work / "default mode"
    default_mode.mkdir()
    explicit_mode = work / "explicit mode"
    explicit_mode.mkdir()
    link_modes = [
        ("default", cli, [], default_mode),
        ("explicit", explicit_cli, ["--link-kit", str(explicit_kit)], explicit_mode),
    ]
    version = manifest["version"]

    # Keep the original full artifact smoke alongside the general release flow.
    hello = work / "hello case"
    hello.mkdir()
    hello_runtime, hello_exe = pack_case(
        cli, hello, env, "hello.js", (ROOT / "examples/hello.js").read_text(encoding="utf-8"),
        {"console"}, {"fs", "sea", "sqlite", "inspector"},
    )
    if not set(manifest["modules"]) >= capabilities(hello_runtime, env, hello):
        raise ValueError("selected hello runtime exceeds the kit capability manifest")
    hello_imports = check_pe(readobj, hello_runtime, system)
    hello_exe = standalone(hello_exe)
    greeting, microtask = run(hello_exe, env=env, cwd=empty).splitlines()
    if "answer: 42" not in greeting or microtask != "microtask completed":
        raise ValueError("hello failed to print the answer and drain its microtask")

    artifacts = [hello_exe]
    for name, mode_cli, link_kit, mode in link_modes:
        mode_env = {**env, "THINPACK_CACHE": str(mode / "base cache")}
        accept_windows_run(mode_cli, mode, mode_env, link_kit, version)
        if name == "default":
            examples = mode / "examples"
            examples.mkdir()
            accept_windows_examples(mode_cli, examples, mode_env, readobj, system, empty)

        app = mode / "app case"
        app.mkdir()
        (app / "message.txt").write_bytes(b"from fs")
        (app / "asset.bin").write_bytes(b"from SEA")
        app_runtime, app_exe = pack_case(
            mode_cli, app, mode_env, "app.cjs", APP, {"fs", "sea", "sqlite"}, {"inspector"},
            ("--asset", "seed=asset.bin"), link_kit,
        )
        if not capabilities(app_runtime, mode_env, app) <= set(manifest["modules"]):
            raise ValueError(f"{name}: selected app runtime exceeds the kit capability manifest")
        app_imports = check_pe(readobj, app_runtime, system)
        (app / "message.txt").unlink()
        (app / "asset.bin").unlink()
        app_exe = standalone(app_exe)

        marker = app / "app executed.marker"
        warm_env = {**mode_env, "THINPACK_CACHE": str(app / "warm cache"),
                    "THINPACK_APP_MARKER": str(marker)}
        warm_result = run(mode_cli, "warm-cache", app_exe, *link_kit, env=warm_env, cwd=empty)
        if not warm_result.startswith("warmed "):
            raise ValueError(f"{name}: warm-cache did not report completion: {warm_result!r}")
        if marker.exists() or "from fs" in warm_result or "from SEA" in warm_result:
            raise ValueError(f"{name}: warm-cache executed the packed app")
        bytecode = app / "warm cache" / "bytecode"
        if not bytecode.is_dir() or not any(path.is_file() for path in bytecode.rglob("*")):
            raise ValueError(f"{name}: cold QuickJS warm-cache did not create bytecode cache files")
        warm_runtime = cached_runtime(app / "warm cache", capabilities(app_runtime, mode_env, app),
                                      version, warm_env, empty, f"{name} warm-cache")
        require_single_cached_runtime(app / "warm cache", f"{name} warm-cache")
        warm_imports = check_pe(readobj, warm_runtime, system)
        if warm_imports != app_imports:
            raise ValueError(f"{name}: warm-cache linked different PE imports from pack")

        if json.loads(run(app_exe, env=warm_env, cwd=empty)) != {
                "answer": 42, "file": "from fs", "asset": "from SEA"} or not marker.is_file():
            raise ValueError(f"{name}: packed app did not preserve FS, SEA, and SQLite behavior")
        if check_pe(readobj, app_exe, system) != app_imports:
            raise ValueError(f"{app_exe}: packing changed PE imports")
        artifacts.append(app_exe)

        retired_entry = mode / "retired-entry.cjs"
        retired_entry.write_text("console.log('never run')\n", encoding="utf-8")
        retired_template_rejection(mode_cli, mode, link_kit, retired_entry, app_exe, mode_env)

    for artifact in artifacts:
        if seed_size is not None and artifact.stat().st_size >= seed_size:
            raise ValueError(f"{artifact}: packed PE is at least as large as the private all-module seed")
    if check_pe(readobj, hello_exe, system) != hello_imports:
        raise ValueError(f"{hello_exe}: packing changed PE imports")

    denied = work / "denied.cjs"
    denied.write_text("console.log('would require a cold link');\n", encoding="utf-8")
    manifest_path = kit / "kit.json"
    manifest_path.write_text(json.dumps({**manifest, "abi": "msvc"}), encoding="utf-8")
    require_rejection(cli, denied, env, "unsupported link kit ABI msvc")
    shutil.copyfile(source_kit / manifest_path.name, manifest_path)
    (kit / "bin" / "ld.lld.exe").unlink()
    require_rejection(cli, denied, env, "cannot run kit linker")
    print("PASS detached default pack, ABI rejection, and missing-linker rejection", flush=True)
