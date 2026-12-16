#!/usr/bin/env python3
"""Run the Linux Node/Thinpack/Bun comparison and write JSON and Markdown."""

import argparse
import hashlib
import json
import math
import os
import platform
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import urllib.request
from contextlib import suppress
from dataclasses import dataclass
from pathlib import Path


ROOT = Path(__file__).resolve().parent
REPO = ROOT.parents[1]
BASELINES = json.loads((ROOT / "baselines.json").read_text())
PACK_CASES = {"startup", "cjs-load", "tsc"}
TS_FILES = 24
TIMEOUT_SECONDS = 120


@dataclass(frozen=True)
class Case:
    entry: str
    expected: int | str | None
    description: str
    args: tuple[str | Path, ...] = ()


CASES = {
    "startup": Case("startup.cjs", 42, "Minimal process start and output"),
    "cjs-load": Case("cjs-load.cjs", 2016, "First load of a 63-module CJS graph"),
    "esm-load": Case("esm-load.mjs", 2016, "First load of a 63-module ESM graph"),
    "require-cache": Case("require-cache.cjs", 300000, "100,000 cached require calls"),
    "fs": Case("fs.cjs", 819200, "128 synchronous reads of a 6,400-byte UTF-8 file", (Path("fs-input.txt"),)),
    "buffer": Case("buffer.cjs", 4690979065856, "4,096 copies of a 4 KiB Buffer"),
    "json": Case("json.cjs", 16128, "512 JSON parse and stringify pairs"),
    "compression": Case("compression.cjs", 524288, "128 gzip and gunzip pairs on 4 KiB"),
    "crypto": Case(
        "crypto.cjs", "cad54f8b3b565da7fd539215209faa144718a36e984e099eca753ecca1f0482d",
        "SHA-256 over 512 chunks of 4 KiB",
    ),
    "async": Case("async.cjs", 130816, "512 setImmediate and promise turns"),
    "worker": Case("worker.cjs", 24384, "Worker startup and 128 echoed messages"),
    "http": Case("http.cjs", 32, "32 sequential HTTP loopback round trips"),
    "bun-hkdf": Case(
        "bun/bench/crypto/hkdf.mjs", "bd76e52e96c23b38f93e9a30fcdd20ff56ca4f9375680f8475197e9e5301a21c",
        "Bun fixture with fixed iterations, 16 derivations each for 14 sync and async HKDF inputs",
    ),
    "bun-response-stream": Case(
        "bun/bench/snippets/response-body-stream.mjs", "a3226bab73de039a5719703710ab266384022799e8e4bbbbdc2092014fe11cd3",
        "Bun fixture with fixed iterations, 16 in-memory Response body reads each at five sizes",
    ),
    "tsc": Case(
        "node_modules/typescript/bin/tsc", None, f"Type-check and emit {TS_FILES} TypeScript files",
        ("--pretty", "false", "--project", "ts-project/tsconfig.json"),
    ),
}


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def extract_baseline(name, destination, downloads):
    pin = BASELINES[name]
    filename = pin["url"].rsplit("/", 1)[1]
    archive = downloads / filename
    if not archive.exists():
        with tempfile.TemporaryDirectory(dir=downloads) as temporary:
            downloaded = Path(temporary) / filename
            with urllib.request.urlopen(pin["url"], timeout=30) as response, downloaded.open("wb") as target:
                shutil.copyfileobj(response, target)
            if sha256(downloaded) != pin["sha256"]:
                raise ValueError(f"SHA-256 mismatch for {filename}")
            downloaded.replace(archive)
    elif sha256(archive) != pin["sha256"]:
        raise ValueError(f"SHA-256 mismatch for {archive}")
    with tarfile.open(archive) as package:
        package.extractall(destination, filter="data")
    return destination / filename.removesuffix(".tar.xz") if name == "node" else destination / "package"


def version(command, cwd=REPO):
    return subprocess.check_output(command, cwd=cwd, text=True, timeout=30).strip()


def measure(timer, command, cwd, env):
    with tempfile.TemporaryFile() as metrics:
        with subprocess.Popen(
            [timer, str(metrics.fileno()), *command], cwd=cwd, env=env, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, pass_fds=(metrics.fileno(),), start_new_session=True,
        ) as child:
            try:
                stdout, stderr = child.communicate(timeout=TIMEOUT_SECONDS)
            except subprocess.TimeoutExpired as error:
                with suppress(ProcessLookupError):
                    os.killpg(child.pid, signal.SIGKILL)
                child.communicate()
                raise ValueError(f"timed out after {TIMEOUT_SECONDS}s") from error
        if child.returncode:
            reason = f"exit {child.returncode}"
            diagnostic = (stderr or stdout)[:1200].decode(errors="replace").strip()
            raise ValueError(f"{reason}: {diagnostic}" if diagnostic else reason)
        metrics.seek(0)
        elapsed_ns, peak_rss_kib = map(int, metrics.read().split())
        return {"wall_ms": elapsed_ns / 1_000_000, "peak_rss_kib": peak_rss_kib}, stdout


def prepare_tsc(app):
    project = app / "ts-project"
    project.mkdir()
    (project / "tsconfig.json").write_text(json.dumps({
        "compilerOptions": {"target": "ES2020", "module": "ESNext", "strict": True,
                            "newLine": "lf", "outDir": "../emitted"},
        "include": ["*.ts"],
    }))
    for index in range(TS_FILES):
        (project / f"input{index}.ts").write_text(f"export const value{index}: number = {index};\n")


def run_case(timer, name, command, app, env):
    case = CASES[name]
    emitted = app / "emitted"
    if name == "tsc" and emitted.exists():
        shutil.rmtree(emitted)
    arguments = [app / value if isinstance(value, Path) else value for value in case.args]
    sample, stdout = measure(timer, [*command, *arguments], app, env)
    if name == "tsc":
        expected = {f"input{i}.js": f"export const value{i} = {i};\n".encode() for i in range(TS_FILES)}
        actual = {path.name: path.read_bytes() for path in emitted.glob("*.js")}
        if stdout or actual != expected:
            raise ValueError("tsc did not emit the expected JavaScript")
    else:
        try:
            result = json.loads(stdout)
        except ValueError as error:
            raise ValueError(f"expected a JSON result, got {stdout[:200]!r}") from error
        if not isinstance(result, dict) or result.get("result") != case.expected:
            raise ValueError(f"expected result {case.expected!r}, got {result!r}")
        if name != "startup":
            elapsed = result.get("work_ms")
            if type(elapsed) not in (int, float) or not math.isfinite(elapsed) or elapsed < 0:
                raise ValueError(f"invalid work_ms: {elapsed!r}")
            sample["work_ms"] = elapsed
    return sample


def pack_case(timer, cli, name, app, binary, env):
    binary.unlink(missing_ok=True)
    sample, _ = measure(timer, [cli, "pack", CASES[name].entry, "-o", binary], app, env)
    if not binary.is_file() or not os.access(binary, os.X_OK) or not binary.stat().st_size:
        raise ValueError("pack did not write an executable")
    return sample


def result(status="ok", reason=None):
    return {"status": status, "reason": reason, "samples": []}


def record(row, sample, measured):
    if row["status"] != "ok":
        return
    try:
        observed = sample()
    except (OSError, ValueError) as error:
        row.update(status="failed", reason=str(error))
    else:
        if measured:
            row["samples"].append(observed)


def runtime_labels(bun):
    return ("node", "bun", "thinpack") if bun is not None else ("node", "thinpack")


def run_suite(timer, node, bun, cli, app, scratch, names, runs, warmups, pack_runs):
    binary = scratch / "packed"
    env = {"PATH": os.defpath, "HOME": str(scratch), "LANG": "C.UTF-8", "TZ": "UTC",
           "THINPACK_CACHE": str(scratch / "runtime-cache"), "THINPACK_NO_BC_CACHE": "1",
           "NODE_DISABLE_COMPILE_CACHE": "1",
           "BUN_INSTALL_CACHE_DIR": str(scratch / "bun-cache"),
           "BUN_RUNTIME_TRANSPILER_CACHE_PATH": str(scratch / "bun-runtime-cache")}
    cases = {}
    for index, name in enumerate(names):
        print(f"Benchmarking {name}", flush=True)
        rows = {label: result() for label in (*runtime_labels(bun), "pack_cold", "pack_warm")}
        cases[name] = {"description": CASES[name].description, "packed_bytes": None, **rows}
        if name == "http":
            try:
                with socket.socket() as probe:
                    probe.bind(("127.0.0.1", 0))
            except OSError as error:
                for row in rows.values():
                    row.update(status="unsupported", reason=f"IPv4 loopback is unavailable: {error}")
                continue
        thinpack_row = rows["thinpack"]
        record(thinpack_row, lambda: pack_case(timer, cli, name, app, binary, env), False)
        if thinpack_row["status"] == "ok":
            cases[name]["packed_bytes"] = binary.stat().st_size
        commands = [(rows["node"], [node, CASES[name].entry])]
        if bun is not None:
            commands.append((rows["bun"], [bun, CASES[name].entry]))
        commands.append((thinpack_row, [binary]))
        for iteration in range(warmups + runs):
            shift = (iteration + index) % len(commands)
            for row, command in commands[shift:] + commands[:shift]:
                record(row, lambda: run_case(timer, name, command, app, env), iteration >= warmups)

        cold, warm = rows["pack_cold"], rows["pack_warm"]
        if name not in PACK_CASES:
            for row in (cold, warm):
                row.update(status="not_sampled", reason="Pack timings use the startup, CJS and tsc cases")
            continue
        if thinpack_row["status"] != "ok":
            for row in (cold, warm):
                row.update(status="unavailable", reason="Packed workload did not validate")
            continue
        for iteration in range(pack_runs + bool(warmups)):
            with tempfile.TemporaryDirectory(prefix="pack-cache-", dir=scratch) as cache:
                pack_env = env | {"THINPACK_CACHE": cache}

                def sample_pack():
                    sample = pack_case(timer, cli, name, app, binary, pack_env)
                    run_case(timer, name, [binary], app, pack_env)
                    return sample

                measured = not warmups or iteration > 0
                record(cold, sample_pack, measured)
                if cold["status"] != "ok":
                    warm.update(status="unavailable", reason="Cold pack did not validate")
                    break
                record(warm, sample_pack, measured)
    return cases


def summarize(row):
    if row["status"] != "ok":
        return
    row["summary"] = {}
    for metric in row["samples"][0]:
        values = [sample[metric] for sample in row["samples"]]
        row["summary"][metric] = {"median": statistics.median(values), "min": min(values), "max": max(values)}


def cell(row, metric):
    if row["status"] != "ok":
        return row["status"].replace("_", " ")
    if metric not in row["summary"]:
        return "—"
    stats = row["summary"][metric]
    return f"{stats['median']:,.2f} [{stats['min']:,.2f}, {stats['max']:,.2f}]"


def markdown(report):
    environment = report["environment"]
    runtimes = ("node", "bun", "thinpack") if "bun_version" in environment else ("node", "thinpack")
    title = "Thinpack, Node and Bun performance" if "bun" in runtimes else "Thinpack and Node performance"
    versions = [f"Node {environment['node_version']}"]
    if "bun" in runtimes:
        versions.append(f"Bun {environment['bun_version']}")
    versions.extend([f"{environment['thinpack_version']} (QuickJS)",
                     f"TypeScript {BASELINES['typescript']['version']}"])
    lines = [f"# {title}", "", " · ".join(versions), "",
             f"{environment['os']} · {environment['kernel']} · {environment['cpu']} · "
             f"{environment['logical_cpus']} logical CPUs · runner image {environment['runner_image']}", "",
             f"Harness commit `{environment['harness_commit']}` · {environment['rust_toolchain']} · "
             f"Python {environment['python']}", "",
             f"Fresh processes, {report['runs']} samples and {report['warmups']} warmups per runtime. "
             f"Pack timings use {report['pack_runs']} cold/warm pairs. Cells show median [min, max].", "",
             "| Workload | " + " | ".join(
                 f"{runtime.title()} {metric}" for metric in ("wall ms", "work ms", "peak RSS KiB")
                 for runtime in runtimes) + " |",
             "| --- | " + " | ".join("---:" for _ in range(3 * len(runtimes))) + " |"]
    issues = []
    for name, case in report["cases"].items():
        cells = [cell(case[runtime], metric) for metric in ("wall_ms", "work_ms", "peak_rss_kib")
                 for runtime in runtimes]
        lines.append(f"| {name} | " + " | ".join(cells) + " |")
        for label in (*runtimes, "pack_cold", "pack_warm"):
            row = case[label]
            if row["status"] in {"failed", "unsupported", "unavailable"}:
                reason = " ".join(row["reason"].splitlines()).replace("`", "'")
                issues.append(f"- {name} / {label} · {row['status']} · `{reason}`")
    if any(name.startswith("bun-") for name in report["cases"]):
        lines.extend(["", "Bun fixtures use Thinpack’s fixed-iteration adapter. "
                      + ("Compare these samples between Node, Bun and Thinpack."
                         if "bun" in runtimes else
                         "Compare these samples between Node and Thinpack.")])
    lines.extend(["", "## Packaging and executable size", "",
                  f"Raw Node executable {environment['node_bytes']:,} bytes. "
                  f"Raw Thinpack CLI {environment['thinpack_cli_bytes']:,} bytes.", "",
                  "| Workload | Cold pack wall ms | Warm pack wall ms | Thinpack executable bytes |",
                  "| --- | ---: | ---: | ---: |"])
    for name, case in report["cases"].items():
        size = "—" if case["packed_bytes"] is None else f"{case['packed_bytes']:,}"
        cold = cell(case["pack_cold"], "wall_ms")
        warm = cell(case["pack_warm"], "wall_ms")
        lines.append(f"| {name} | {cold} | {warm} | {size} |")
    if issues:
        lines.extend(["", "## Cases without comparable results", "", *issues])
    return "\n".join(lines) + "\n"


def environment(node, cli, node_version, thinpack_version, bun=None):
    cpu = next(line.split(":", 1)[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
               if line.startswith("model name"))
    os_release = platform.freedesktop_os_release()
    toolchain = tomllib.loads((REPO / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
    kit_manifest = cli.with_name("link-kit") / "kit.json"
    kit = json.loads(kit_manifest.read_text())
    if kit["backend"] != "quickjs" or kit["target"] != "x86_64-unknown-linux-gnu":
        raise ValueError("expected the x86_64 Linux GNU QuickJS link kit")
    return {
        "harness_commit": version(["git", "rev-parse", "HEAD"]),
        "os": os_release["PRETTY_NAME"], "kernel": platform.release(), "arch": platform.machine(),
        "cpu": cpu, "logical_cpus": len(os.sched_getaffinity(0)), "libc": platform.libc_ver(),
        "runner_image": os.environ.get("ImageVersion", "local"), "python": platform.python_version(),
        "rust_toolchain": f"Rust {toolchain}", "measurement_compiler": version(["cc", "--version"]).splitlines()[0],
        "node_version": node_version, "node_bytes": node.stat().st_size, "node_sha256": sha256(node),
        "thinpack_version": thinpack_version, "thinpack_cli_bytes": cli.stat().st_size,
        "thinpack_cli_sha256": sha256(cli), "backend": kit["backend"], "thinpack_kit_id": kit["id"],
        "thinpack_kit_abi": kit["abi"], "thinpack_kit_linker": kit["linker"],
        "thinpack_kit_manifest_sha256": sha256(kit_manifest),
        **({"bun_version": version([bun, "--version"]), "bun_bytes": bun.stat().st_size,
            "bun_sha256": sha256(bun)} if bun is not None else {}),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--thinpack", required=True, type=Path,
                        help="Thinpack release CLI next to its QuickJS link kit")
    parser.add_argument("--output", required=True, type=Path, help="directory for results.json and results.md")
    parser.add_argument("--downloads", type=Path, help="directory for cached baseline archives")
    parser.add_argument("--bun", type=Path, help="Bun executable to include in the comparison")
    parser.add_argument("--case", action="append", choices=CASES, help="select one or more workloads")
    parser.add_argument("--runs", type=int, default=9)
    parser.add_argument("--warmups", type=int, default=2)
    parser.add_argument("--pack-runs", type=int, default=3)
    args = parser.parse_args()
    if sys.platform != "linux" or platform.machine() != "x86_64":
        parser.error("requires x86_64 Linux")
    if min(args.runs, args.pack_runs) < 1 or args.warmups < 0:
        parser.error("runs and pack-runs must be positive, warmups must be nonnegative")
    cli = args.thinpack.resolve(strict=True)
    bun = args.bun.resolve(strict=True) if args.bun else None
    names = list(dict.fromkeys(args.case or CASES))
    with tempfile.TemporaryDirectory(prefix="thinpack-bench-") as temporary:
        scratch = Path(temporary)
        timer = scratch / "measure"
        subprocess.run(["cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", ROOT / "measure.c", "-o", timer],
                       check=True)
        downloads = args.downloads.resolve() if args.downloads else scratch / "downloads"
        downloads.mkdir(parents=True, exist_ok=True)
        app = scratch / "app"
        shutil.copytree(ROOT / "fixtures", app)
        subprocess.run([sys.executable, app / "generate.py", app], check=True)
        node = extract_baseline("node", scratch, downloads) / "bin/node"
        if version([node, "--version"]) != BASELINES["node"]["version"]:
            raise ValueError("unexpected Node version")
        if "tsc" in names:
            package = extract_baseline("typescript", scratch, downloads)
            if json.loads((package / "package.json").read_text())["version"] != BASELINES["typescript"]["version"]:
                raise ValueError("unexpected TypeScript version")
            (app / "node_modules").mkdir()
            package.rename(app / "node_modules/typescript")
            prepare_tsc(app)
        report = {
            "schema_version": 1, "baselines": BASELINES,
            "environment": environment(node, cli, BASELINES["node"]["version"], version([cli, "--version"]), bun),
            "runs": args.runs, "warmups": args.warmups, "pack_runs": args.pack_runs,
            "cases": run_suite(timer, node, bun, cli, app, scratch, names, args.runs, args.warmups, args.pack_runs),
        }
    for case in report["cases"].values():
        for label in (*runtime_labels(bun), "pack_cold", "pack_warm"):
            summarize(case[label])
    args.output.mkdir(parents=True, exist_ok=True)
    (args.output / "results.json").write_text(json.dumps(report, indent=2, allow_nan=False) + "\n")
    (args.output / "results.md").write_text(markdown(report))
    return any(case[label]["status"] == "failed" for case in report["cases"].values()
               for label in (*runtime_labels(bun), "pack_cold", "pack_warm"))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
