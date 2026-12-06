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
fs.writeFileSync(process.env.THINPACK_APP_MARKER, 'executed');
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


def runtime_capabilities(runtime, env):
    return {line.removeprefix("module ") for line in
            run(runtime, "--capabilities", env=env).splitlines()
            if line.startswith("module ")}


def verify_linked_runtime(linked, backend, version, expected, env):
    metadata = dict(line.split(maxsplit=1) for line in
                    run(linked, "--template-info", env=env).splitlines() if " " in line)
    if metadata.get("backend") != backend or metadata.get("version") != version:
        raise ValueError(f"linked runtime reports unexpected metadata: {metadata}")
    selected = runtime_capabilities(linked, env)
    if selected != expected:
        raise ValueError(f"{linked}: expected capabilities {sorted(expected)}, got {sorted(selected)}")


def cached_runtimes(cache, suffix):
    return list((cache / "link-kits").glob(f"*/*/thinpack-rt{suffix}"))


def verify_cached_runtime(cache, suffix, backend, version, expected, env, purpose):
    runtimes = cached_runtimes(cache, suffix)
    if len(runtimes) != 1:
        raise ValueError(f"{purpose}: expected one freshly cached runtime, got {runtimes}")
    verify_linked_runtime(runtimes[0], backend, version, expected, env)
    return runtimes[0]


def list_capabilities(cli, entry, env, cwd, link_kit):
    args = [cli, "pack", entry.name, "--list-capabilities", *link_kit]
    lines = run(*args, env=env, cwd=cwd).splitlines()
    return {line.split()[0] for line in lines[1:] if line.strip()}


def usage_rejection(args, cwd, env, output=None):
    result = sp.run(args, cwd=cwd, text=True, capture_output=True, env=env)
    if result.returncode != 2 or "unknown option `--template`" not in result.stderr:
        raise ValueError(f"expected retired --template rejection, got exit {result.returncode}: {result.stderr}")
    if output is not None and output.exists():
        raise ValueError(f"retired --template command created {output}")


def detached(distribution, workspace, target, backend, xtask):
    windows = target.endswith("-msvc")
    suffix = ".exe" if windows else ""
    cli = distribution / f"thinpack{suffix}"
    workspace.mkdir()
    if cli.with_name(f"thinpack-rt{suffix}").exists():
        raise ValueError("release distribution unexpectedly ships a sibling runtime")
    adjacent_kit = distribution / "link-kit"
    explicit_home = workspace / "explicit distribution"
    explicit_home.mkdir()
    explicit_cli = explicit_home / cli.name
    shutil.copy2(cli, explicit_cli)
    explicit_kit = workspace / "explicit kit"
    shutil.copytree(adjacent_kit, explicit_kit)

    modes = [
        ("default", cli, []),
        ("explicit", explicit_cli, ["--link-kit", str(explicit_kit)]),
    ]
    all_runtime_files = [cli]
    lazy_quickjs_darwin = target.endswith("-darwin") and backend == "quickjs"
    expected_app = {"answer": 42, "greeting": "from fs", "hash": hashlib.sha256(b"from SEA").hexdigest()}
    version = json.loads((adjacent_kit / "kit.json").read_text())["version"]

    for name, mode_cli, link_kit in modes:
        mode = workspace / name
        mode.mkdir()
        empty_path = mode / "empty-path"
        empty_path.mkdir()

        def fresh_env(label):
            root = mode / label
            root.mkdir()
            env = {
                "PATH": str(empty_path),
                "HOME": str(root),
                "LOCALAPPDATA": str(root),
                "TMPDIR": str(root),
                "TEMP": str(root),
                "TMP": str(root),
                "THINPACK_CACHE": str(root / "cache"),
            }
            if windows:
                env["SystemRoot"] = os.environ["SystemRoot"]
            return env, root / "cache"

        loose = mode / "loose.cjs"
        loose.write_text("console.log('loose')\n", encoding="utf-8")
        run_env, run_cache = fresh_env("run")
        run_expected = list_capabilities(mode_cli, loose, run_env, mode, link_kit)
        if "console" not in run_expected:
            raise ValueError("loose run did not derive the console capability")
        if run(mode_cli, "run", loose.name, *link_kit, env=run_env, cwd=mode).strip() != "loose":
            raise ValueError(f"{name} thinpack run did not execute the source")
        run_runtime = verify_cached_runtime(run_cache, suffix, backend, version, run_expected,
                                            run_env, f"{name} run")
        all_runtime_files.append(run_runtime)

        pack_env, pack_cache = fresh_env("pack")
        (mode / "app.cjs").write_text(APP, encoding="utf-8")
        (mode / "message.txt").write_text("from fs", encoding="utf-8", newline="")
        (mode / "asset.bin").write_bytes(b"from SEA")
        app_expected = list_capabilities(mode_cli, mode / "app.cjs", pack_env, mode, link_kit)
        if not {"fs", "sea", "sqlite"} <= app_expected or "inspector" in app_expected:
            raise ValueError(f"unexpected application capability set: {sorted(app_expected)}")
        output = mode / f"app{suffix}"
        print(run(mode_cli, "pack", "app.cjs", *link_kit, "--asset", "seed=asset.bin",
                  "-o", output, env=pack_env, cwd=mode), end="", flush=True)
        pack_runtimes = cached_runtimes(pack_cache, suffix)
        if lazy_quickjs_darwin and name == "default":
            if pack_runtimes:
                raise ValueError(f"Darwin QuickJS pack eagerly linked a runtime: {pack_runtimes}")
        else:
            packed_runtime = verify_cached_runtime(pack_cache, suffix, backend, version, app_expected,
                                                   pack_env, f"{name} pack")
            all_runtime_files.append(packed_runtime)

        marker = mode / "app executed.marker"
        (mode / "message.txt").unlink()
        (mode / "asset.bin").unlink()
        launch_env = {**pack_env, "THINPACK_APP_MARKER": str(marker)}
        if json.loads(run(output, env=launch_env, cwd=empty_path)) != expected_app or not marker.is_file():
            raise ValueError(f"{name} packed executable did not preserve files, SEA asset and SQLite result")

        warm_env, warm_cache = fresh_env("warm-cache")
        warm_marker = mode / "warm-cache app marker"
        warm_env["THINPACK_APP_MARKER"] = str(warm_marker)
        warm_output = run(mode_cli, "warm-cache", output, *link_kit, env=warm_env, cwd=empty_path)
        if not warm_output.startswith("warmed "):
            raise ValueError(f"{name} warm-cache did not report completion: {warm_output!r}")
        if warm_marker.exists() or "from fs" in warm_output or "from SEA" in warm_output:
            raise ValueError(f"{name} warm-cache executed the packed app")
        bytecode = warm_cache / "bytecode"
        if backend == "quickjs" and (not bytecode.is_dir()
                                      or not any(path.is_file() for path in bytecode.rglob("*"))):
            raise ValueError(f"{name} cold warm-cache did not create QuickJS bytecode cache files")
        warm_runtime = verify_cached_runtime(warm_cache, suffix, backend, version, app_expected,
                                             warm_env, f"{name} warm-cache")
        all_runtime_files.append(warm_runtime)

        usage_rejection([mode_cli, "pack", "loose.cjs", *link_kit,
                         "--template", "retired-runtime", "-o", mode / f"rejected{suffix}"],
                        mode, run_env, mode / f"rejected{suffix}")
        usage_rejection([mode_cli, "run", "loose.cjs", *link_kit,
                         "--template", "retired-runtime"], mode, run_env)
        usage_rejection([mode_cli, "warm-cache", output, *link_kit,
                         "--template", "retired-runtime"], mode, warm_env)

        if name == "default":
            for removed in ("--rebuild", "--source"):
                result = sp.run([mode_cli, "pack", "app.cjs", removed], text=True,
                                capture_output=True, env=pack_env, cwd=mode)
                if result.returncode != 2 or f"unknown option `{removed}`" not in result.stderr:
                    raise ValueError(f"retired pack option still exposed: {removed}")

    runtime_files = [*all_runtime_files, explicit_cli]
    # Check the ordinary artifacts after the runtimes so Darwin examines the signed payload image.
    for name, _, _ in modes:
        runtime_files.append(workspace / name / f"app{suffix}")
    if target.endswith("-musl"):
        runtime_files.insert(0, cli.resolve().with_name("link-kit") / "bin/ld")
    if windows:
        tools = cli.with_name("link-kit") / "bin"
        runtime_files.extend([tools / "rust-lld.exe", *tools.glob("*.dll")])
    platform_checks(runtime_files, target, xtask)

    if target == "aarch64-unknown-linux-gnu":
        # Exercise the libffi closure allocator that needed the C atomic helper.
        callback = workspace / "default" / "callback.cjs"
        callback.write_text("""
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
        callback_env = {
            "PATH": str(workspace / "default" / "empty-path"),
            "HOME": str(workspace / "default"),
            "TMPDIR": str(workspace / "default"),
            "THINPACK_CACHE": str(workspace / "default" / "callback cache"),
        }
        callback_output = workspace / "default" / f"callback{suffix}"
        run(cli, "pack", callback.name, "-o", callback_output, env=callback_env,
            cwd=callback.parent)
        if run(callback_output, env=callback_env, cwd=workspace / "default" / "empty-path").strip() != "ffi callback ok":
            raise ValueError("linked runtime could not allocate and release an FFI callback")


def verify(archive, xtask, skip_install, windows_seed_size=None):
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
            accept(extracted, workspace, readobj, seed_size=windows_seed_size)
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
    parser.add_argument("--windows-seed-size", type=int)
    options = parser.parse_args()
    verify(options.archive.resolve(), options.xtask.resolve(), options.skip_install,
           options.windows_seed_size)
