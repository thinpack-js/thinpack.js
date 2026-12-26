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

from symbols import napi_symbols


ROOT = Path(__file__).resolve().parents[2]
APP = """
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const { getAsset } = require('node:sea');
const { DatabaseSync } = require('node:sqlite');
if (process.env.THINPACK_APP_MARKER) {
  fs.writeFileSync(process.env.THINPACK_APP_MARKER, 'executed');
}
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


def check_host_linker(host, target):
    if (host / "lib").exists():
        raise ValueError(f"{host}: unexpected host/lib directory in standalone linker distribution")
    if target.endswith("-musl"):
        return
    lld_bin = host / "bin/lld"
    if not lld_bin.is_file():
        raise ValueError(f"{host}: missing standalone host/bin/lld")
    if target.endswith("-darwin"):
        deps = run("/usr/bin/otool", "-L", lld_bin)
        if "libLLVM" in deps or "@rpath" in deps:
            raise ValueError(f"{lld_bin}: unexpected dynamic LLVM/rpath dependency:\n{deps}")
        sp.run(["/usr/bin/codesign", "--verify", "--strict", lld_bin.resolve()], check=True)
    else:
        needed = run("readelf", "-d", lld_bin)
        if any(bad in needed for bad in ("libLLVM", "libstdc++", "libgcc_s", "libz.so")):
            raise ValueError(f"{lld_bin}: unexpected dynamic dependency:\n{needed}")


def platform_checks(runtimes, target):
    if target.endswith("-musl"):
        for runtime in runtimes:
            if "INTERP" in run("readelf", "-lW", runtime):
                raise ValueError(f"{runtime}: static distribution contains an ELF interpreter")
    elif target.endswith("-darwin"):
        for runtime in runtimes:
            sp.run(["/usr/bin/codesign", "--verify", "--strict", runtime.resolve()], check=True)
        headers = run("/usr/bin/otool", "-l", runtimes[-1])
        section = re.search(
            r"sectname __thinpack\s+segname (?:__THINPACK|__DATA_CONST)\s+addr \S+\s+size (\S+)\s+offset (\d+)",
            headers,
        )
        signature = re.search(r"cmd LC_CODE_SIGNATURE\s+cmdsize \d+\s+dataoff (\d+)\s+datasize (\d+)", headers)
        if section is None or signature is None:
            raise ValueError("missing Mach-O payload section or embedded signature")
        if (int(section[2]) + int(section[1], 16) > int(signature[1]) or
                int(signature[1]) + int(signature[2]) != runtimes[-1].stat().st_size):
            raise ValueError("Mach-O payload is outside the signed image")


def check_linked_napi_exports(path, target, *, expect_napi):
    if target.endswith("-musl"):
        return
    if target.endswith("-darwin"):
        output = sp.check_output(["/usr/bin/nm", "-gU", str(path)], text=True)
        names = {line.split()[-1].removeprefix("_") for line in output.splitlines() if line.strip()}
    else:
        output = sp.check_output(["nm", "-D", "--defined-only", str(path)], text=True)
        names = {line.split()[-1] for line in output.splitlines() if len(line.split()) >= 3}
    napi_names = {name for name in names if name.startswith(("napi_", "node_api_"))}
    if expect_napi:
        missing = set(napi_symbols()) - napi_names
        if missing:
            raise ValueError(f"{path}: missing Node-API exports {sorted(missing)}")
    elif napi_names:
        raise ValueError(f"{path}: unexpected Node-API exports without napi capability: {sorted(napi_names)[:5]}")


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


def cached_runtimes(cache):
    return list((cache / "link-kits").glob("*/*/thinpack-rt"))


def verify_cached_runtime(cache, backend, version, expected, env, purpose):
    runtimes = cached_runtimes(cache)
    if len(runtimes) != 1:
        raise ValueError(f"{purpose}: expected one freshly cached runtime, got {runtimes}")
    verify_linked_runtime(runtimes[0], backend, version, expected, env)
    return runtimes[0]


def list_capabilities(cli, entry, env, cwd):
    lines = run(cli, "pack", entry.name, "--list-capabilities", env=env, cwd=cwd).splitlines()
    return {line.split()[0] for line in lines[1:] if line.strip()}


def usage_rejection(args, flag, cwd, env, output=None):
    result = sp.run(args, cwd=cwd, text=True, capture_output=True, env=env)
    if result.returncode != 2 or f"unexpected argument '{flag}'" not in result.stderr:
        raise ValueError(f"expected {flag} rejection, got exit {result.returncode}: {result.stderr}")
    if output is not None and output.exists():
        raise ValueError(f"{flag} rejection created {output}")


def packed_regressions(cli, workspace, env):
    entry = workspace / "regression.mjs"
    output = workspace / "regression"
    cases = [
        ("export const answer = 42; console.log(answer);", "42"),
        ("console.log(performance.now() >= 0);", "true"),
        ("console.log(crypto.randomUUID().length);", "36"),
        ("console.log(new ReadableStream({start(c) { c.close(); }}).locked);", "false"),
        ("const c = new MessageChannel(); c.port1.close(); c.port2.close(); console.log('closed');",
         "closed"),
        ("console.log(Buffer.from('ok').toString());", "ok"),
    ]
    for source, expected in cases:
        entry.write_text(source, encoding="utf-8")
        run(cli, "pack", entry.name, "-o", output, env=env, cwd=workspace)
        if run(output, env=env, cwd=workspace).strip() != expected:
            raise ValueError(f"packed regression produced unexpected output: {source}")

    entry.write_text("console.log('compression-ok');", encoding="utf-8")
    for mode in ("fast", "balanced", "max"):
        run(cli, "pack", entry.name, "--compression", mode, "-o", output, env=env, cwd=workspace)
        if run(output, env=env, cwd=workspace).strip() != "compression-ok":
            raise ValueError(f"packed executable failed with --compression {mode}")


def detached(distribution, workspace, target, backend):
    cli = distribution / "thinpack"
    workspace.mkdir()
    installed_cli = cli.resolve(strict=True)
    if installed_cli.with_name("thinpack-rt").exists():
        raise ValueError("release distribution unexpectedly ships a sibling runtime")
    kit = installed_cli.with_name("link-kit")
    host = installed_cli.with_name("host")
    runtime_files = [installed_cli]
    expected_app = {"answer": 42, "greeting": "from fs", "hash": hashlib.sha256(b"from SEA").hexdigest()}
    version = json.loads((kit / "kit.json").read_text())["version"]

    empty_path = workspace / "empty-path"
    empty_path.mkdir()

    def fresh_env(label):
        root = workspace / label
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
        return env, root / "cache"

    loose = workspace / "loose.cjs"
    loose.write_text("console.log('loose')\n", encoding="utf-8")
    run_env, run_cache = fresh_env("run")
    run_expected = list_capabilities(cli, loose, run_env, workspace)
    if "console" not in run_expected:
        raise ValueError("loose run did not derive the console capability")
    if run(cli, "run", "--exact-capabilities", loose.name, env=run_env, cwd=workspace).strip() != "loose":
        raise ValueError("thinpack run did not execute the source")
    run_runtime = verify_cached_runtime(run_cache, backend, version, run_expected,
                                        run_env, "run")
    check_linked_napi_exports(run_runtime, target, expect_napi=False)
    runtime_files.append(run_runtime)

    pack_env, pack_cache = fresh_env("pack")
    (workspace / "app.cjs").write_text(APP, encoding="utf-8")
    (workspace / "message.txt").write_text("from fs", encoding="utf-8", newline="")
    (workspace / "asset.bin").write_bytes(b"from SEA")
    app_expected = list_capabilities(cli, workspace / "app.cjs", pack_env, workspace)
    if not {"fs", "sea", "sqlite"} <= app_expected or "inspector" in app_expected:
        raise ValueError(f"unexpected application capability set: {sorted(app_expected)}")
    output = workspace / "app"
    print(run(cli, "pack", "app.cjs", "--asset", "seed=asset.bin",
              "-o", output, env=pack_env, cwd=workspace), end="", flush=True)
    packed_runtime = verify_cached_runtime(pack_cache, backend, version, app_expected,
                                           pack_env, "pack")
    check_linked_napi_exports(packed_runtime, target, expect_napi=False)
    runtime_files.append(packed_runtime)

    marker = workspace / "app executed.marker"
    (workspace / "message.txt").unlink()
    (workspace / "asset.bin").unlink()
    launch_env = {**pack_env, "THINPACK_APP_MARKER": str(marker)}
    if json.loads(run(output, env=launch_env, cwd=empty_path)) != expected_app or not marker.is_file():
        raise ValueError("packed executable did not preserve files, SEA asset and SQLite result")

    warm_env, warm_cache = fresh_env("warm-cache")
    warm_marker = workspace / "warm-cache app marker"
    warm_env["THINPACK_APP_MARKER"] = str(warm_marker)
    warm_output = run(cli, "warm-cache", output, env=warm_env, cwd=empty_path)
    if not warm_output.startswith("warmed "):
        raise ValueError(f"warm-cache did not report completion: {warm_output!r}")
    if warm_marker.exists() or "from fs" in warm_output or "from SEA" in warm_output:
        raise ValueError("warm-cache executed the packed app")
    bytecode = warm_cache / "bytecode"
    if backend == "quickjs" and (not bytecode.is_dir()
                                  or not any(path.is_file() for path in bytecode.rglob("*"))):
        raise ValueError("cold warm-cache did not create QuickJS bytecode cache files")
    warm_runtime = verify_cached_runtime(warm_cache, backend, version, app_expected,
                                         warm_env, "warm-cache")
    check_linked_napi_exports(warm_runtime, target, expect_napi=False)
    runtime_files.append(warm_runtime)

    if not target.endswith("-musl"):
        napi_env, napi_cache = fresh_env("napi-pack")
        napi_output = workspace / "napi-app"
        run(cli, "pack", loose.name, "--with", "napi", "-o", napi_output, env=napi_env, cwd=workspace)
        napi_runtime = verify_cached_runtime(
            napi_cache, backend, version, run_expected | {"napi"}, napi_env, "napi",
        )
        check_linked_napi_exports(napi_runtime, target, expect_napi=True)

    rejected = workspace / "rejected"
    usage_rejection([cli, "pack", loose.name, "--template", "unused", "-o", rejected],
                    "--template", workspace, run_env, rejected)
    for unsupported in ("--link-kit", "--target"):
        usage_rejection([cli, "run", unsupported, "unused", loose.name], unsupported,
                        workspace, run_env)
        usage_rejection([cli, "warm-cache", output, unsupported, "unused"], unsupported,
                        workspace, warm_env)
    for removed in ("--rebuild", "--source"):
        usage_rejection([cli, "pack", "app.cjs", removed], removed, workspace, pack_env)

    # Darwin checks the payload and signature of the final image in this list.
    runtime_files.append(output)
    if target.endswith("-musl"):
        runtime_files.insert(0, host / "bin/ld")
    platform_checks(runtime_files, target)

    if backend == "quickjs":
        regression_env, _ = fresh_env("pack regressions")
        packed_regressions(cli, workspace, regression_env)

    if backend == "quickjs":
        wasm_entry = workspace / "wasm.cjs"
        wasm_entry.write_text(
            "const bytes = Uint8Array.from([0,97,115,109,1,0,0,0,1,5,1,96,0,1,127,"
            "3,2,1,0,7,5,1,1,102,0,0,10,6,1,4,0,65,42,11]);\n"
            "const mod = new WebAssembly.Module(bytes);\n"
            "const instance = new WebAssembly.Instance(mod, {});\n"
            "if (instance.exports.f() !== 42) throw new Error('unexpected wasm result');\n"
            "console.log('wasm-ok');\n",
            encoding="utf-8",
        )
        wasm_output = workspace / "wasm-app"
        wasm_env, _ = fresh_env("wasm-env")
        run(cli, "pack", wasm_entry.name, "-o", wasm_output, env=wasm_env, cwd=workspace)
        wasm_entry.unlink()
        if "THINPACK_WAMR_LIB" in wasm_env:
            raise ValueError("WASM smoke environment unexpectedly sets THINPACK_WAMR_LIB")
        if run(wasm_output, env=wasm_env, cwd=empty_path).strip() != "wasm-ok":
            raise ValueError("packed executable could not run statically linked WebAssembly runtime")

    if target == "aarch64-unknown-linux-gnu":
        # Exercise the libffi closure allocator that needed the C atomic helper.
        callback = workspace / "callback.cjs"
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
            "PATH": str(empty_path),
            "HOME": str(workspace),
            "TMPDIR": str(workspace),
            "THINPACK_CACHE": str(workspace / "callback cache"),
        }
        callback_output = workspace / "callback"
        run(cli, "pack", callback.name, "-o", callback_output, env=callback_env,
            cwd=callback.parent)
        if run(callback_output, env=callback_env, cwd=empty_path).strip() != "ffi callback ok":
            raise ValueError("linked runtime could not allocate and release an FFI callback")


def verify(archive, skip_install, windows_seed_size=None):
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
        if manifest.get("format") != 3:
            raise ValueError(f"unexpected link kit format {manifest.get('format')}")
        if not (extracted / "host" / "bin").is_dir():
            raise ValueError("release distribution is missing the host linker directory")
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
        check_host_linker(extracted / "host", target)
        if target.endswith("-linux-gnu") and manifest["abi"] != f"glibc-{asset['min_glibc']}":
            raise ValueError("the glibc floor differs between the release and its kit")

        detached(extracted, workspace / "archive smoke", target, backend)
        if not skip_install and os.name != "nt":
            shutil.rmtree(extracted)
            shutil.rmtree(workspace / "archive smoke")
            mirror = workspace / "mirror"
            mirror.mkdir()
            shutil.copyfile(archive, mirror / archive.name)
            shutil.copyfile(sums, mirror / "SHA256SUMS")
            shutil.copyfile(metadata, mirror / "thinpack-release.toml")
            install = workspace / "installed"
            install_data = workspace / "installed-data"
            install_env = {
                **os.environ,
                "THINPACK_VERSION": manifest["version"],
                "THINPACK_BASE_URL": mirror.as_uri(),
                "THINPACK_BACKEND": backend,
                "THINPACK_STATIC": "1" if target.endswith("-musl") else "0",
                "THINPACK_INSTALL_DIR": str(install),
                "THINPACK_DATA_DIR": str(install_data),
                "TMPDIR": str(workspace),
            }
            sp.run(["sh", ROOT / "scripts/install.sh"], env=install_env, check=True)
            bin_entries = sorted(p.name for p in install.iterdir())
            if bin_entries != ["thinpack"]:
                raise ValueError(f"installer polluted bin dir {install}: {bin_entries}")
            detached(install, workspace / "installed smoke", target, backend)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("archive", type=Path)
    parser.add_argument("--skip-install", action="store_true")
    parser.add_argument("--windows-seed-size", type=int)
    options = parser.parse_args()
    verify(options.archive.resolve(), options.skip_install, options.windows_seed_size)
