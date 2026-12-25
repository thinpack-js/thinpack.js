#!/usr/bin/env python3
"""Fast, offline microbenchmark harness for thinpack-rt and thinpack CLI hot paths."""

import argparse
import hashlib
import json
import math
import os
import platform
import shutil
import signal
import socket
import stat
import statistics
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path


MICRO_DIR = Path(__file__).resolve().parent
BENCH_DIR = MICRO_DIR.parent
REPO = BENCH_DIR.parents[1]
TIMEOUT_SECONDS = 120


@dataclass(frozen=True)
class RuntimeCase:
    script: str
    description: str
    needs_scratch_dir: bool = False
    needs_loopback: bool = False


RUNTIME_CASES: dict[str, RuntimeCase] = {
    "buffer-alloc-concat": RuntimeCase(
        "buffer-alloc-concat.cjs",
        "Buffer/Uint8Array alloc, subarray, Buffer.concat, utf8 & base64 codecs",
    ),
    "regexp-hot": RuntimeCase(
        "regexp-hot.cjs",
        "Tight RegExp exec/test/replace loops with captures",
    ),
    "async-timers": RuntimeCase(
        "async-timers.cjs",
        "nextTick burst, setImmediate/setTimeout waves, 200 concurrent async ops",
    ),
    "http-streaming": RuntimeCase(
        "http-streaming.cjs",
        "HTTP/1.1 loopback 64 KiB fixed bodies + 128 KiB chunked streaming",
        needs_loopback=True,
    ),
    "crypto-hot": RuntimeCase(
        "crypto-hot.cjs",
        "AES-256-GCM 64 KiB, SHA-256/HMAC 16 KiB, RSA-OAEP, streaming Sign/Verify",
    ),
    "fs-io": RuntimeCase(
        "fs-io.cjs",
        "sync/async read/write, readv/writev, stat burst, copyFileSync",
        needs_scratch_dir=True,
    ),
    "sqlite-hot": RuntimeCase(
        "sqlite-hot.cjs",
        "5,000 stmt.run() inserts + 80,000 multi-column rows via stmt.all()",
    ),
    "url-zlib": RuntimeCase(
        "url-zlib.cjs",
        "10,000 new URL() parses (ASCII + Unicode) + gzip/brotli streams",
    ),
}

PACK_CASES = ("cjs-load", "esm-load")
ALL_CASE_NAMES = (*RUNTIME_CASES.keys(), "pack-and-vfs")


def sha256(path: Path) -> str:
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def run_text(cmd: list[str | Path], cwd: Path = REPO) -> str:
    return subprocess.check_output([str(c) for c in cmd], cwd=cwd, text=True, timeout=30).strip()


def measure_cmd(timer: Path, cmd: list[str | Path], cwd: Path, env: dict[str, str]):
    with tempfile.TemporaryFile() as mf:
        with subprocess.Popen(
            [str(timer), str(mf.fileno()), *(str(c) for c in cmd)],
            cwd=cwd,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            pass_fds=(mf.fileno(),),
            start_new_session=True,
        ) as child:
            try:
                stdout, stderr = child.communicate(timeout=TIMEOUT_SECONDS)
            except subprocess.TimeoutExpired as exc:
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                child.communicate()
                raise RuntimeError(f"timed out after {TIMEOUT_SECONDS}s") from exc
        if child.returncode != 0:
            diag = (stderr or stdout)[:1200].decode(errors="replace").strip()
            raise RuntimeError(f"exit {child.returncode}: {diag}" if diag else f"exit {child.returncode}")
        mf.seek(0)
        elapsed_ns, peak_rss_kib = map(int, mf.read().split())
        return {
            "wall_ms": elapsed_ns / 1_000_000.0,
            "peak_rss_kib": peak_rss_kib,
        }, stdout


def summarize_samples(samples: list[dict]) -> dict:
    out: dict = {}
    for key in ("wall_ms", "work_ms", "peak_rss_kib"):
        vals = [s[key] for s in samples if key in s]
        if vals:
            out[key] = {
                "median": statistics.median(vals),
                "min": min(vals),
                "max": max(vals),
            }
    sub_keys = sorted({k for s in samples for k in s.get("sub", {})})
    if sub_keys:
        out["sub"] = {}
        for k in sub_keys:
            vals = [s["sub"][k] for s in samples if k in s.get("sub", {})]
            out["sub"][k] = {
                "median": statistics.median(vals),
                "min": min(vals),
                "max": max(vals),
            }
    return out


def parse_json_result(stdout: bytes) -> dict:
    try:
        data = json.loads(stdout)
    except ValueError as exc:
        raise RuntimeError(f"invalid JSON output: {stdout[:200]!r}") from exc
    if not isinstance(data, dict) or "result" not in data:
        raise RuntimeError(f"missing result field: {data!r}")
    work_ms = data.get("work_ms")
    if type(work_ms) not in (int, float) or not math.isfinite(work_ms) or work_ms < 0:
        raise RuntimeError(f"invalid work_ms: {work_ms!r}")
    return data


def inspect_runtime(rt: Path) -> tuple[dict[str, str], list[str]]:
    info: dict[str, str] = {}
    for line in run_text([rt, "--template-info"]).splitlines():
        if " " in line:
            k, v = line.split(" ", 1)
            info[k.strip()] = v.strip()
    caps = []
    for line in run_text([rt, "--capabilities"]).splitlines():
        if line.startswith("module "):
            caps.append(line.split(" ", 1)[1].strip())
    if not info.get("version") or not info.get("backend") or not caps:
        raise RuntimeError(f"could not inspect runtime metadata from {rt}")
    return info, caps


def setup_shim_kit(scratch: Path, cli: Path, rt: Path) -> tuple[Path, Path, list[str]]:
    """Build a minimal local link-kit staging dir pointing at the given thinpack-rt binary."""
    info, caps = inspect_runtime(rt)
    stage = scratch / "kit-stage"
    kit_dir = stage / "link-kit"
    host_bin = stage / "host" / "bin"
    kit_dir.mkdir(parents=True)
    host_bin.mkdir(parents=True)

    staged_cli = stage / "thinpack"
    shutil.copy2(cli, staged_cli)
    (kit_dir / "runtime-template").symlink_to(rt)
    (kit_dir / "link.args").write_text("", encoding="utf-8")

    if "wasm" in caps:
        lib_dir = kit_dir / "lib"
        lib_dir.mkdir()
        (lib_dir / "libiwasm.so").write_bytes(b"")

    kit_id = hashlib.sha256(f"{sha256(rt)}:{','.join(caps)}".encode()).hexdigest()
    manifest = {
        "format": 3,
        "target": "x86_64-unknown-linux-gnu",
        "abi": "glibc-2.17",
        "backend": info["backend"],
        "version": info["version"],
        "template_api": info["template-api"],
        "id": kit_id,
        "modules": caps,
        "linker": "lld",
    }
    (kit_dir / "kit.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")

    lld = host_bin / "lld"
    lld.write_text(
        "#!/bin/sh\n"
        "set -eu\n"
        "kit=$PWD\n"
        "output=\n"
        "while [ \"$#\" -gt 0 ]; do\n"
        "  case \"$1\" in\n"
        "    -o) output=$2; shift 2 ;;\n"
        "    *) shift ;;\n"
        "  esac\n"
        "done\n"
        "[ -n \"$output\" ] || exit 4\n"
        "cp -L \"$kit/runtime-template\" \"$output\"\n"
        "chmod 755 \"$output\"\n",
        encoding="utf-8",
    )
    lld.chmod(lld.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return staged_cli, kit_dir, caps


def check_loopback() -> str | None:
    try:
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
        return None
    except OSError as exc:
        return f"IPv4 loopback unavailable: {exc}"


def run_runtime_case(
    name: str,
    case: RuntimeCase,
    timer: Path,
    rt: Path,
    scratch: Path,
    env: dict[str, str],
    runs: int,
    warmups: int,
) -> dict:
    if case.needs_loopback:
        err = check_loopback()
        if err:
            return {"status": "unsupported", "reason": err, "description": case.description, "samples": []}

    script = MICRO_DIR / case.script
    samples = []
    expected_result = None
    for it in range(warmups + runs):
        extra: list[str | Path] = []
        case_tmp = None
        if case.needs_scratch_dir:
            case_tmp = Path(tempfile.mkdtemp(prefix=f"{name}-", dir=scratch))
            extra.append(case_tmp)
        try:
            metrics, stdout = measure_cmd(timer, [rt, script, *extra], MICRO_DIR, env)
            parsed = parse_json_result(stdout)
            if expected_result is None:
                expected_result = parsed["result"]
            elif parsed["result"] != expected_result:
                raise RuntimeError(f"non-deterministic result: {parsed['result']!r} != {expected_result!r}")
            sample = {
                **metrics,
                "work_ms": parsed["work_ms"],
                "sub": parsed.get("sub", {}),
            }
            if it >= warmups:
                samples.append(sample)
        finally:
            if case_tmp is not None:
                shutil.rmtree(case_tmp, ignore_errors=True)

    return {
        "status": "ok",
        "description": case.description,
        "result": expected_result,
        "samples": samples,
        "summary": summarize_samples(samples),
    }


def run_pack_and_vfs(
    timer: Path,
    cli: Path,
    rt: Path,
    explicit_kit: Path | None,
    scratch: Path,
    env: dict[str, str],
    runs: int,
    warmups: int,
) -> dict:
    fixtures_app = scratch / "fixtures-app"
    shutil.copytree(BENCH_DIR / "fixtures", fixtures_app)
    subprocess.run([sys.executable, str(fixtures_app / "generate.py"), str(fixtures_app)], check=True)

    if explicit_kit is not None:
        pack_cli = cli
        extra_pack_args: list[str | Path] = ["--link-kit", explicit_kit]
    else:
        pack_cli, kit_dir, caps = setup_shim_kit(scratch, cli, rt)
        extra_pack_args = ["--link-kit", kit_dir, "--with", ",".join(caps)]

    pack_cache = scratch / "pack-cache"
    pack_cache.mkdir(parents=True, exist_ok=True)
    os.chmod(pack_cache, 0o700)
    pack_env = env | {"THINPACK_CACHE": str(pack_cache)}

    rt_bytes = rt.stat().st_size
    out: dict = {}

    entries = {
        "cjs-load": ("cjs-load.cjs", 2016),
        "esm-load": ("esm-load.mjs", 2016),
    }

    for label, (entry, expected) in entries.items():
        binary = scratch / f"packed-{label}"
        # Prime the runtime template cache once before timing warm pack runs.
        binary.unlink(missing_ok=True)
        measure_cmd(timer, [pack_cli, "pack", entry, "-o", binary, *extra_pack_args], fixtures_app, pack_env)

        pack_samples = []
        for it in range(warmups + runs):
            binary.unlink(missing_ok=True)
            metrics, _ = measure_cmd(
                timer,
                [pack_cli, "pack", entry, "-o", binary, *extra_pack_args],
                fixtures_app,
                pack_env,
            )
            if not binary.is_file() or not os.access(binary, os.X_OK):
                raise RuntimeError(f"pack did not produce executable {binary}")
            if it >= warmups:
                pack_samples.append(metrics)

        packed_bytes = binary.stat().st_size
        payload_bytes = packed_bytes - rt_bytes

        # Measure running the packed binary (packed VFS mount + module load, caches disabled).
        vfs_samples = []
        for it in range(warmups + runs):
            metrics, stdout = measure_cmd(timer, [binary], fixtures_app, pack_env)
            parsed = parse_json_result(stdout)
            if parsed["result"] != expected:
                raise RuntimeError(f"packed {label} returned {parsed['result']!r}, expected {expected!r}")
            if it >= warmups:
                vfs_samples.append({**metrics, "work_ms": parsed["work_ms"]})

        # Also measure warm .qbc bytecode cache execution of the packed binary.
        warm_env = {k: v for k, v in pack_env.items() if k != "THINPACK_NO_BC_CACHE"}
        # Always prime the .qbc cache once so vfs_warm measures cache hits even with --warmups 0.
        measure_cmd(timer, [binary], fixtures_app, warm_env)
        vfs_warm_samples = []
        for it in range(warmups + runs):
            metrics, stdout = measure_cmd(timer, [binary], fixtures_app, warm_env)
            parsed = parse_json_result(stdout)
            if parsed["result"] != expected:
                raise RuntimeError(f"packed warm {label} returned {parsed['result']!r}")
            if it >= warmups:
                vfs_warm_samples.append({**metrics, "work_ms": parsed["work_ms"]})

        out[label] = {
            "status": "ok",
            "rt_bytes": rt_bytes,
            "packed_bytes": packed_bytes,
            "payload_bytes": payload_bytes,
            "pack": {"samples": pack_samples, "summary": summarize_samples(pack_samples)},
            "vfs_cold": {"samples": vfs_samples, "summary": summarize_samples(vfs_samples)},
            "vfs_warm": {"samples": vfs_warm_samples, "summary": summarize_samples(vfs_warm_samples)},
        }

    return out


def format_delta(new_val: float, old_val: float) -> str:
    if old_val <= 0:
        return ""
    ratio = old_val / new_val if new_val > 0 else float("inf")
    pct = (new_val - old_val) / old_val * 100.0
    return f" ({pct:+.1f}%, {ratio:.2f}x)"


def print_report(report: dict, baseline: dict | None = None) -> None:
    env = report["environment"]
    print(
        f"\nMicrobenchmarks · {env['thinpack_version']} · commit {env['git_commit'][:8]} · "
        f"{report['runs']} runs / {report['warmups']} warmup"
    )
    print(
        f"Binaries: thinpack-rt={env['rt_bytes']:,} B, thinpack={env['cli_bytes']:,} B\n"
    )
    print(f"{'Workload':22s} | {'wall ms':>9s} | {'work ms':>9s} | {'RSS MiB':>8s} | Sub-timings (median ms)")
    print("-" * 110)

    base_rt = (baseline or {}).get("runtime", {})
    for name, row in report["runtime"].items():
        if row["status"] != "ok":
            print(f"{name:22s} | {row['status']:>9s} | {'—':>9s} | {'—':>8s} | {row.get('reason', '')}")
            continue
        s = row["summary"]
        wall = s["wall_ms"]["median"]
        work = s["work_ms"]["median"]
        rss = s["peak_rss_kib"]["median"] / 1024.0
        b_sub = base_rt.get(name, {}).get("summary", {}).get("sub", {})
        subs = ", ".join(
            f"{k}={v['median']:.2f}" + (format_delta(v["median"], b_sub[k]["median"]) if k in b_sub else "")
            for k, v in s.get("sub", {}).items()
        )
        b_work = base_rt.get(name, {}).get("summary", {}).get("work_ms", {}).get("median")
        delta = format_delta(work, b_work) if b_work is not None else ""
        print(f"{name:22s} | {wall:9.2f} | {work:9.2f} | {rss:8.1f} | {subs}{(' | work' + delta) if delta else ''}")

    if report.get("pack_and_vfs"):
        print("\nPack & Packed VFS (63-module graphs):")
        print(
            f"{'Case':10s} | {'pack ms':>8s} | {'pack RSS':>8s} | {'packed B':>11s} | {'payload B':>9s} | "
            f"{'vfs cold ms':>11s} | {'vfs work ms':>11s} | {'vfs warm ms':>11s} | {'vfs RSS':>8s}"
        )
        print("-" * 112)
        base_pv = (baseline or {}).get("pack_and_vfs", {})
        for label, row in report["pack_and_vfs"].items():
            pm = row["pack"]["summary"]["wall_ms"]["median"]
            pr = row["pack"]["summary"]["peak_rss_kib"]["median"] / 1024.0
            vc = row["vfs_cold"]["summary"]["wall_ms"]["median"]
            vwk = row["vfs_cold"]["summary"]["work_ms"]["median"]
            vw = row["vfs_warm"]["summary"]["wall_ms"]["median"]
            vr = row["vfs_cold"]["summary"]["peak_rss_kib"]["median"] / 1024.0
            extra = ""
            if label in base_pv:
                bp = base_pv[label]["pack"]["summary"]["wall_ms"]["median"]
                bv = base_pv[label]["vfs_cold"]["summary"]["wall_ms"]["median"]
                extra = f"  [pack{format_delta(pm, bp)}, vfs{format_delta(vc, bv)}]"
            print(
                f"{label:10s} | {pm:8.2f} | {pr:7.1f}M | {row['packed_bytes']:11,d} | {row['payload_bytes']:9,d} | "
                f"{vc:11.2f} | {vwk:11.2f} | {vw:11.2f} | {vr:7.1f}M{extra}"
            )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--rt",
        type=Path,
        default=REPO / "target/release/thinpack-rt",
        help="Path to release thinpack-rt binary",
    )
    parser.add_argument(
        "--thinpack",
        type=Path,
        default=REPO / "target/release/thinpack",
        help="Path to release thinpack CLI binary",
    )
    parser.add_argument(
        "--link-kit",
        type=Path,
        default=None,
        help="Optional real link-kit directory (defaults to a local shim wrapping --rt)",
    )
    parser.add_argument(
        "--case",
        action="append",
        choices=ALL_CASE_NAMES,
        help="Run only selected workload(s); repeatable",
    )
    parser.add_argument("--runs", type=int, default=5, help="Measured samples per workload (default: 5)")
    parser.add_argument("--warmups", type=int, default=1, help="Warmup runs per workload (default: 1)")
    parser.add_argument("--output", type=Path, default=None, help="Write structured JSON results to this path")
    parser.add_argument("--compare", type=Path, default=None, help="Compare against a baseline JSON file")
    args = parser.parse_args()

    if args.runs < 1 or args.warmups < 0:
        parser.error("--runs must be >= 1 and --warmups >= 0")

    rt = args.rt.resolve(strict=True)
    cli = args.thinpack.resolve(strict=True)
    explicit_kit = args.link_kit.resolve(strict=True) if args.link_kit else None
    selected = list(dict.fromkeys(args.case or ALL_CASE_NAMES))
    baseline = json.loads(args.compare.read_text(encoding="utf-8")) if args.compare else None

    with tempfile.TemporaryDirectory(prefix="thinpack-micro-") as tmp_str:
        scratch = Path(tmp_str)
        timer = scratch / "measure"
        subprocess.run(
            ["cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", str(BENCH_DIR / "measure.c"), "-o", str(timer)],
            check=True,
        )

        env = {
            "PATH": os.defpath,
            "HOME": str(scratch),
            "LANG": "C.UTF-8",
            "TZ": "UTC",
            "THINPACK_CACHE": str(scratch / "rt-cache"),
            "THINPACK_NO_BC_CACHE": "1",
        }

        cpu = next(
            (line.split(":", 1)[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
             if line.startswith("model name")),
            platform.processor() or "unknown",
        )
        rt_info, rt_caps = inspect_runtime(rt)

        runtime_results: dict = {}
        for name in selected:
            if name not in RUNTIME_CASES:
                continue
            print(f"Running {name}...", flush=True)
            runtime_results[name] = run_runtime_case(
                name, RUNTIME_CASES[name], timer, rt, scratch, env, args.runs, args.warmups
            )

        pack_results: dict = {}
        if "pack-and-vfs" in selected:
            print("Running pack-and-vfs...", flush=True)
            pack_results = run_pack_and_vfs(
                timer, cli, rt, explicit_kit, scratch, env, args.runs, args.warmups
            )

        report = {
            "schema_version": 1,
            "runs": args.runs,
            "warmups": args.warmups,
            "environment": {
                "git_commit": run_text(["git", "rev-parse", "HEAD"]),
                "os": platform.platform(),
                "cpu": cpu,
                "logical_cpus": len(os.sched_getaffinity(0)),
                "thinpack_version": run_text([cli, "--version"]),
                "rt_path": str(rt),
                "rt_bytes": rt.stat().st_size,
                "rt_sha256": sha256(rt),
                "rt_info": rt_info,
                "rt_capability_count": len(rt_caps),
                "cli_path": str(cli),
                "cli_bytes": cli.stat().st_size,
                "cli_sha256": sha256(cli),
            },
            "runtime": runtime_results,
            "pack_and_vfs": pack_results,
        }

    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2, allow_nan=False) + "\n", encoding="utf-8")
        print(f"Wrote {args.output}")

    print_report(report, baseline)
    failed = any(r.get("status") == "failed" for r in report["runtime"].values())
    return 1 if failed else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
        sys.exit(f"error: {exc}")
