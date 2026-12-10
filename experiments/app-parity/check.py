import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
APPS = {
    "tsc": ("input.ts", "const value: string = '你好'; console.log(value);\n",
            ["--pretty", "false", "--target", "ES2020", "--outDir", "out", "input.ts"], "out/input.js"),
    "prettier": ("input.js", 'const x={hello:"你好",arr:[1,2,3]};\n',
                 ["--parser", "babel", "--no-config", "--no-editorconfig", "input.js"], None),
    "eslint": ("input.js", "const unused = 1;\n",
               ["--no-config-lookup", "--rule", "no-unused-vars:error", "--format", "json", "input.js"], None),
    "terser": ("input.js", "function greet(name) {return 'hi '+name;} console.log(greet('world'));\n",
               ["input.js", "--compress", "--mangle"], None),
    "js-yaml": ("input.yaml", "message: 你好\ncount: 2\nitems: [alpha, beta]\n",
                ["input.yaml"], None),
    "semver": (None, None, ["-r", "^1.2.0", "2.0.0", "1.5.0", "1.1.0", "1.2.3"], None),
    "webpack": ("input.js", 'console.log(["thin", "pack"].join(""));\n',
                ["--entry", "./input.js", "--mode", "production", "--output-filename", "bundle.js"], "dist/bundle.js"),
    "pi": ("session.jsonl",
           '{"type":"session","version":3,"id":"c76d308c-081e-4e18-9847-d0573de96015","timestamp":"2026-01-01T00:00:00.000Z","cwd":"/synthetic"}\n'
           '{"type":"message","id":"abcd1234","parentId":null,"timestamp":"2026-01-01T00:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"测试消息：导出验证"}],"timestamp":1767225601000}}\n',
           ["--export", "session.jsonl", "output.html"], "output.html"),
}


def execute(name, command, cwd, logs, env=None, limit=180):
    start = time.monotonic()
    try:
        result = subprocess.run(command, cwd=cwd, env=env, capture_output=True, timeout=limit)
    except subprocess.TimeoutExpired as error:
        result = subprocess.CompletedProcess(command, 124, error.stdout or b"", error.stderr or b"")
    (logs / f"{name}.out").write_bytes(result.stdout)
    (logs / f"{name}.err").write_bytes(result.stderr)
    return result, round(time.monotonic() - start, 3)


def check(name, mode, cli, work, node, cache):
    base = work / mode / name
    fixture = base / "fixture"
    run = base / "run"
    run.mkdir(parents=True)
    fixture.mkdir()
    source = HERE / "fixtures" / name
    if not source.is_dir():
        source = REPO / "tests/apps" / name
    for file in ["package.json", "package-lock.json"]:
        shutil.copy(source / file, fixture)
    package = next(iter(json.loads((fixture / "package.json").read_text())["dependencies"]))
    filename, contents, args, produced = APPS[name]
    if filename is not None:
        (run / filename).write_text(contents)
    expected_exit = int(name == "eslint")
    record = {"app": name, "mode": mode}

    def report(stage, result=None):
        record["result"] = stage
        if result is not None:
            record["exit"] = result.returncode
            matches = [line for line in result.stderr.decode(errors="replace").splitlines()
                       if not line.startswith("warning:") and line.strip()]
            if matches:
                record["detail"] = matches[0][:350]
        return record

    result, _ = execute("npm", ["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"],
                        fixture, base)
    if result.returncode:
        return report("install-failed", result)
    package_dir = fixture / "node_modules" / package
    package_json = json.loads((package_dir / "package.json").read_text())
    record["version"] = package_json["version"]
    binary = package_json["bin"]
    entry = package_dir / (binary if isinstance(binary, str) else binary[name])
    env = {"PATH": "/nonexistent", "HOME": str(base), "LC_ALL": "C", "PI_OFFLINE": "1"}
    result, _ = execute("node", ["unshare", "-Urn", node, str(entry), *args], run, base, env={
        **env, "PATH": "/usr/bin:/bin",
    }, limit=30)
    if result.returncode != expected_exit or produced and not (run / produced).is_file():
        return report("node-control-failed", result)
    want = (run / produced).read_bytes() if produced else result.stdout
    if produced:
        (run / produced).unlink()
    if not want:
        return report("empty-node-control")

    artifact = run / "packed"
    command = [str(cli), "pack", str(entry), "-o", str(artifact)]
    if mode == "native":
        command.append("--native")
    result, record["pack_s"] = execute("pack", command, fixture, base, {
        **os.environ, "THINPACK_CACHE": str(cache),
    })
    if result.returncode or not artifact.is_file():
        return report("pack-failed", result)
    record["bytes"] = artifact.stat().st_size
    command = [
        "bwrap", "--unshare-pid", "--unshare-net", "--die-with-parent",
        "--dev", "/dev", "--proc", "/proc", "--ro-bind", "/usr/lib", "/usr/lib",
        "--symlink", "usr/lib", "/lib64", "--symlink", "usr/lib", "/lib",
        "--tmpfs", "/tmp", "--bind", str(run), str(run), "--clearenv",
        "--setenv", "HOME", "/tmp", "--setenv", "PATH", "/nonexistent",
        "--setenv", "LC_ALL", "C", "--setenv", "PI_OFFLINE", "1",
        "--chdir", str(run), str(artifact), *args,
    ]
    result, _ = execute("packed", command, run, base, limit=30)
    if result.returncode != expected_exit or produced and not (run / produced).is_file():
        return report("runtime-failed", result)
    got = (run / produced).read_bytes() if produced else result.stdout
    if got != want:
        return report("output-mismatch")
    record["exit"] = result.returncode
    record["sha256"] = hashlib.sha256(got).hexdigest()
    return report("match")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--mode", choices=["quickjs", "native"], required=True)
    parser.add_argument("--cache", type=Path)
    parser.add_argument("--only", nargs="+", choices=APPS, default=list(APPS))
    args = parser.parse_args()
    node = shutil.which("node")
    for tool in ["bwrap", "unshare", "npm", "node"]:
        if not shutil.which(tool):
            parser.error(f"missing Linux acceptance prerequisite: {tool}")
    work = Path(tempfile.mkdtemp(prefix="thinpack-app-parity."))
    print(f"logs: {work}", flush=True)
    cli = args.cli.resolve(strict=True)
    with ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(check, name, args.mode, cli, work, node, args.cache or work / "cache")
                   for name in args.only]
        rows = [future.result() for future in futures]
    for row in rows:
        print(json.dumps(row, ensure_ascii=False), flush=True)
    return int(any(row["result"] != "match" for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
