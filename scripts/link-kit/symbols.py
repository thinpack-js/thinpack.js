"""Canonical Node-API symbols exported by the runtime bridge."""

from pathlib import Path
import subprocess as sp

ROOT = Path(__file__).resolve().parents[2]
SYMBOLS = ROOT / "crates/thinpack-engine-rquickjs/napi-symbols.txt"


def napi_symbols():
    return [line.strip() for line in SYMBOLS.read_text(encoding="utf-8").splitlines()
            if line.strip()]


def check_napi_exports(xtask, path):
    expected = set(napi_symbols())
    actual = set(sp.check_output([str(xtask), "napi-exports", str(path)], text=True).split())
    missing = expected - actual
    if missing:
        raise ValueError(f"{path} is missing Node-API exports: {sorted(missing)}")
    print(f"PASS Node-API exports present in {Path(path).name} ({len(expected)} symbols)")
