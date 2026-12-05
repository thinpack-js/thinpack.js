#!/usr/bin/env python3
"""Verify a release archive and exercise normal pack on the matching native OS."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess as sp
import tarfile
import tempfile
import tomllib


ROOT = Path(__file__).resolve().parents[2]
APP = """
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const { getAsset } = require('node:sea');
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(':memory:');
const { answer } = db.prepare('SELECT 42 AS answer').get();
const greeting = fs.readFileSync(__dirname + '/message.txt', 'utf8');
const hash = createHash('sha256').update(Buffer.from(getAsset('seed'))).digest('hex');
console.log(JSON.stringify({ answer, greeting, hash }));
"""


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify_sums(directory, sums):
    for record in sums.read_text().splitlines():
        expected, relative = record.split("  ", 1)
        path = directory / relative
        if sha256(path) != expected:
            raise ValueError(f"{path}: checksum mismatch")


def run(*args, **options):
    return sp.check_output(args, text=True, **options)


def platform_checks(runtimes, target, xtask):
    if target.endswith("-musl"):
        for runtime in runtimes:
            if "INTERP" in run("readelf", "-lW", runtime):
                raise ValueError(f"{runtime}: static distribution contains an ELF interpreter")
    elif target.endswith("-darwin"):
        for runtime in runtimes:
            sp.run(["/usr/bin/codesign", "--verify", "--strict", runtime.resolve()], check=True)
        headers = run("/usr/bin/otool", "-l", runtimes[-1])
        section = re.search(r"sectname __thinpack\s+segname __DATA_CONST\s+addr \S+\s+size (\S+)\s+offset (\d+)", headers)
        signature = re.search(r"cmd LC_CODE_SIGNATURE\s+cmdsize \d+\s+dataoff (\d+)\s+datasize (\d+)", headers)
        if section is None or signature is None:
            raise ValueError("missing Mach-O payload section or embedded signature")
        if (int(section[2]) + int(section[1], 16) > int(signature[1]) or
                int(signature[1]) + int(signature[2]) != runtimes[-1].stat().st_size):
            raise ValueError("Mach-O payload is outside the signed image")
    elif target.endswith("-msvc"):
        for runtime in runtimes:
            dlls = json.loads(run(xtask, "pe-imports", runtime))
            print(f"{runtime.name} DLLs: {', '.join(dlls)}")
            if any(dll.lower().startswith(("vcruntime", "msvcp", "msvcr", "ucrtbased", "concrt")) for dll in dlls):
                raise ValueError(f"{runtime}: unexpected VC++ redistributable dependency")


def verify_linked_runtime(linked, backend, env):
    metadata = run(linked, "--template-info", env=env).splitlines()
    if f"backend {backend}" not in metadata:
        raise ValueError(f"linked runtime reports the wrong engine: {metadata}")
    selected = run(linked, "--capabilities", env=env).splitlines()
    if "module sqlite" not in selected or "module inspector" in selected:
        raise ValueError(f"unexpected derived capability set: {selected}")


def detached(distribution, workspace, target, backend, xtask):
    windows = target.endswith("-msvc")
    suffix = ".exe" if windows else ""
    cli = distribution / f"thinpack{suffix}"
    prebuilt = cli.with_name(f"thinpack-rt{suffix}")
    workspace.mkdir()
    empty_path = workspace / "empty-path"
    empty_path.mkdir()
    cache = workspace / "cache"
    env = {
        "PATH": str(empty_path),
        "HOME": str(workspace),
        "LOCALAPPDATA": str(workspace),
        "TMPDIR": str(workspace),
        "TEMP": str(workspace),
        "TMP": str(workspace),
        "THINPACK_CACHE": str(cache),
    }
    if windows:
        env["SystemRoot"] = os.environ["SystemRoot"]

    (workspace / "app.cjs").write_text(APP, encoding="utf-8")
    (workspace / "message.txt").write_text("from fs", encoding="utf-8", newline="")
    (workspace / "asset.bin").write_bytes(b"from SEA")
    output = workspace / f"app{suffix}"
    print(run(cli, "pack", "app.cjs", "--asset", "seed=asset.bin", "-o", output, env=env, cwd=workspace))
    runtimes = list((cache / "link-kits").glob(f"*/*/thinpack-rt{suffix}"))
    lazy_quickjs_darwin = target.endswith("-darwin") and backend == "quickjs"
    if lazy_quickjs_darwin:
        if runtimes:
            raise ValueError(f"Darwin QuickJS pack eagerly linked a runtime: {runtimes}")
    elif len(runtimes) != 1:
        raise ValueError(f"expected a freshly linked runtime, got {runtimes}")
    else:
        verify_linked_runtime(runtimes[0], backend, env)
    expected = {"answer": 42, "greeting": "from fs", "hash": hashlib.sha256(b"from SEA").hexdigest()}
    (workspace / "message.txt").unlink()
    (workspace / "asset.bin").unlink()
    if json.loads(run(output, env=env, cwd=empty_path)) != expected:
        raise ValueError("packed executable did not preserve its files, SEA asset and SQLite result")
    run(cli, "warm-cache", output, env=env, cwd=empty_path)
    if lazy_quickjs_darwin:
        runtimes = list((cache / "link-kits").glob(f"*/*/thinpack-rt{suffix}"))
        if len(runtimes) != 1:
            raise ValueError(f"expected warm-cache to link one runtime, got {runtimes}")
        verify_linked_runtime(runtimes[0], backend, env)
    linked = runtimes[0]

    (workspace / "loose.cjs").write_text("console.log('loose')\n", encoding="utf-8")
    if run(cli, "run", workspace / "loose.cjs", env=env).strip() != "loose":
        raise ValueError("ordinary thinpack run did not use its sibling runtime")
    for removed in ("--rebuild", "--source"):
        result = sp.run([cli, "pack", "app.cjs", removed], text=True, capture_output=True, env=env, cwd=workspace)
        if result.returncode != 2 or f"unknown option `{removed}`" not in result.stderr:
            raise ValueError(f"retired pack option still exposed: {removed}")
    runtime_files = [cli, prebuilt, linked, output]
    if target.endswith("-musl"):
        runtime_files.insert(0, cli.resolve().with_name("link-kit") / "bin/ld")
    if windows:
        tools = cli.with_name("link-kit") / "bin"
        runtime_files.extend([tools / "rust-lld.exe", *tools.glob("*.dll")])
    platform_checks(runtime_files, target, xtask)

    if target == "aarch64-unknown-linux-gnu":
        # Exercise the libffi closure allocator that needed the C atomic helper.
        (workspace / "callback.cjs").write_text("""
const { dlopen } = require('node:ffi');
const { lib } = dlopen('libc.so.6', {});
try {
  const callback = lib.registerCallback({ arguments: ['i32'], return: 'i32' }, value => value + 1);
  if (typeof callback !== 'bigint' || callback === 0n) throw new Error('missing callback pointer');
  lib.unregisterCallback(callback);
  console.log('ffi callback ok');
} finally {
  lib.close();
}
""", encoding="utf-8")
        callback = workspace / "callback"
        run(cli, "pack", "callback.cjs", "-o", callback, env=env, cwd=workspace)
        if run(callback, env=env, cwd=empty_path).strip() != "ffi callback ok":
            raise ValueError("linked runtime could not allocate and release an FFI callback")


def verify(archive, xtask, skip_install):
    dist = archive.parent
    stem = archive.name.removesuffix(".tar.gz")
    sums = dist / f"{archive.name}.sha256"
    metadata = dist / f"{stem}.release.toml"
    digest = sha256(archive)
    if sums.read_text().splitlines() != [f"{digest}  {archive.name}"]:
        raise ValueError(f"{archive}: checksum mismatch")
    print(f"{archive.name}: {archive.stat().st_size} B, SHA-256 {digest}", flush=True)
    [asset] = tomllib.loads(metadata.read_text())["asset"]
    if asset["archive"] != archive.name:
        raise ValueError("release metadata does not identify the verified archive")
    target, backend = asset["target"], asset["backend"]
    print(f"Testing {target}/{backend}", flush=True)
    with tempfile.TemporaryDirectory(prefix="thinpack release ") as scratch:
        workspace = Path(scratch)
        with tarfile.open(archive) as file:
            file.extractall(workspace / "unpacked", filter="data")
        extracted = workspace / "unpacked" / stem
        kit = extracted / "link-kit"
        manifest = json.loads((kit / "kit.json").read_text())
        if (manifest["target"], manifest["backend"]) != (target, backend):
            raise ValueError("the link kit and release manifest name different targets")
        if target == "x86_64-pc-windows-gnullvm":
            from accept_windows_gnullvm import accept

            if (stem != f"thinpack-{manifest['version']}-x86_64-pc-windows-msvc"
                    or "min_glibc" in asset):
                raise ValueError("unexpected Windows archive filename or metadata")
            readobj = Path(os.environ["LLVM_MINGW_BIN"]).resolve(strict=True) / "llvm-readobj.exe"
            accept(extracted, workspace, readobj)
            return
        verify_sums(kit, kit / "SHA256SUMS")
        if target.endswith("-linux-gnu") and manifest["abi"] != f"glibc-{asset['min_glibc']}":
            raise ValueError("the glibc floor differs between the release and its kit")

        detached(extracted, workspace / "archive smoke", target, backend, xtask)
        if not skip_install and os.name != "nt":
            shutil.rmtree(extracted)
            shutil.rmtree(workspace / "archive smoke")
            mirror = workspace / "mirror"
            mirror.mkdir()
            shutil.copyfile(archive, mirror / archive.name)
            shutil.copyfile(sums, mirror / "SHA256SUMS")
            shutil.copyfile(metadata, mirror / "thinpack-release.toml")
            install = workspace / "installed"
            install_env = {
                **os.environ,
                "THINPACK_VERSION": manifest["version"],
                "THINPACK_BASE_URL": mirror.as_uri(),
                "THINPACK_BACKEND": backend,
                "THINPACK_STATIC": "1" if target.endswith("-musl") else "0",
                "THINPACK_INSTALL_DIR": str(install),
                "TMPDIR": str(workspace),
            }
            sp.run(["sh", ROOT / "scripts/install.sh"], env=install_env, check=True)
            detached(install, workspace / "installed smoke", target, backend, xtask)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("archive", type=Path)
    parser.add_argument("--xtask", type=Path, default=ROOT / "target/debug/xtask.exe")
    parser.add_argument("--skip-install", action="store_true")
    options = parser.parse_args()
    verify(options.archive.resolve(), options.xtask.resolve(), options.skip_install)
