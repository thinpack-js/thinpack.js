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


def check_overlay(runtime, output):
    template = runtime.read_bytes()
    image = output.read_bytes()
    prefix = template + bytes(-len(template) % 8)
    trailer = struct.Struct("<Q8sII")
    size, magic, version, reserved = trailer.unpack_from(image, len(image) - trailer.size)
    if ((magic, version, reserved) != (b"THINPACK", 6, 0) or size == 0
            or len(image) != len(prefix) + size + trailer.size or not image.startswith(prefix)):
        raise ValueError(f"{output}: expected the selected PE with a Thinpack payload overlay")


def pack_case(cli, case, env, filename, source, required, excluded, assets=()):
    entry = case / filename
    entry.write_text(source, encoding="utf-8")
    output = entry.with_suffix(".exe")
    cache = case / "cold cache"
    env = {**env, "THINPACK_CACHE": str(cache)}
    expected = {line.split()[0] for line in
                run(cli, "pack", entry.name, "--list-capabilities", *assets, env=env, cwd=case).splitlines()[1:]}
    if cache.exists():
        raise ValueError(f"{filename}: capability listing created the pack cache")
    print(run(cli, "pack", entry.name, *assets, "-o", output, env=env, cwd=case), end="", flush=True)
    [runtime] = (cache / "link-kits").glob("*/*/thinpack-rt.exe")
    selected = capabilities(runtime, env, case)
    if selected != expected or not required <= selected or excluded & selected:
        raise ValueError(f"{filename}: unexpected selected capabilities {sorted(selected)}")
    check_overlay(runtime, output)
    entry.unlink()
    print(f"{filename} closure {sorted(selected)}", flush=True)
    return runtime, output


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


def accept(distribution, work, readobj):
    system_root = os.environ["SystemRoot"]
    system = Path(system_root) / "System32"
    empty = work / "empty path"
    empty.mkdir()
    env = {"SystemRoot": system_root, "PATH": str(empty), "TEMP": str(work), "TMP": str(work),
           "THINPACK_CACHE": str(work / "fresh execution cache")}
    source_kit = distribution / "link-kit"
    manifest = json.loads((source_kit / "kit.json").read_text(encoding="utf-8"))
    expected = (2, "x86_64-pc-windows-gnullvm", "gnu-pe-ucrt", "quickjs", "lld")
    if tuple(manifest[key] for key in ("format", "target", "abi", "backend", "linker")) != expected:
        raise ValueError(f"unexpected kit manifest {manifest}")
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
    seed = distribution / "thinpack-rt.exe"
    catalog = set(tomllib.loads((ROOT / "capabilities.toml").read_text(encoding="utf-8"))["modules"])
    if capabilities(seed, env, empty) != catalog or set(manifest["modules"]) != catalog:
        raise ValueError("seed and kit must carry the full capability catalog")
    check_pe(readobj, cli, system)
    if check_pe(readobj, seed, system) != {dll.lower() for dll in manifest["system_libraries"]}:
        raise ValueError("seed imports differ from the kit manifest")
    bin_files = sorted((kit / "bin").iterdir())
    if {path.name.lower() for path in bin_files} != LINKER_DLLS | {"ld.lld.exe"}:
        raise ValueError(f"unexpected bundled linker host files {bin_files}")
    for path in bin_files:
        check_pe(readobj, path, system, LINKER_DLLS)

    hello = work / "hello case"
    hello.mkdir()
    hello_runtime, hello_exe = pack_case(
        cli, hello, env, "hello.js", (ROOT / "examples/hello.js").read_text(encoding="utf-8"),
        {"console"}, {"fs", "sea", "sqlite", "inspector"},
    )
    hello_exe = standalone(hello_exe)
    greeting, microtask = run(hello_exe, env=env, cwd=empty).splitlines()
    if "answer: 42" not in greeting or microtask != "microtask completed":
        raise ValueError("hello failed to print the answer and drain its microtask")

    app = work / "app case"
    app.mkdir()
    (app / "message.txt").write_bytes(b"from fs")
    (app / "asset.bin").write_bytes(b"from SEA")
    app_runtime, app_exe = pack_case(
        cli, app, env, "app.cjs", APP, {"fs", "sea", "sqlite"}, {"inspector"},
        ("--asset", "seed=asset.bin"),
    )
    (app / "message.txt").unlink()
    (app / "asset.bin").unlink()
    app_exe = standalone(app_exe)
    if json.loads(run(app_exe, env=env, cwd=empty)) != {"answer": 42, "file": "from fs", "asset": "from SEA"}:
        raise ValueError("packed app did not preserve FS, SEA, and SQLite behavior")
    for runtime, artifact in ((hello_runtime, hello_exe), (app_runtime, app_exe)):
        if check_pe(readobj, runtime, system) != check_pe(readobj, artifact, system):
            raise ValueError(f"{artifact}: packing changed PE imports")
        if artifact.stat().st_size >= seed.stat().st_size:
            raise ValueError(f"{artifact}: packed PE is at least as large as the all-module seed")

    shutil.copyfile(seed, detached / seed.name)
    denied = work / "denied.cjs"
    denied.write_text("console.log('would require a cold link');\n", encoding="utf-8")
    if run(cli, "run", denied, env=env, cwd=empty).strip() != "would require a cold link":
        raise ValueError("thinpack run did not use its sibling runtime")
    manifest_path = kit / "kit.json"
    manifest_path.write_text(json.dumps({**manifest, "abi": "msvc"}), encoding="utf-8")
    require_rejection(cli, denied, env, "unsupported link kit ABI msvc")
    shutil.copyfile(source_kit / manifest_path.name, manifest_path)
    (kit / "bin" / "ld.lld.exe").unlink()
    require_rejection(cli, denied, env, "cannot run kit linker")
    print("PASS detached default pack, ABI rejection, and missing-linker rejection", flush=True)
