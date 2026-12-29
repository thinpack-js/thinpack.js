#!/usr/bin/env python3
"""Cross-pack one smoke executable per release target from a Linux host archive."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import os
from pathlib import Path
import shutil
import struct
import subprocess as sp
import tarfile
import tempfile
import tomllib


ROOT = Path(__file__).resolve().parents[2]
HOST_TARGET = "x86_64-unknown-linux-gnu"
TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-gnullvm",
)
IDENTITIES = {
    "x86_64-unknown-linux-gnu": ("elf", "x86_64"),
    "aarch64-unknown-linux-gnu": ("elf", "aarch64"),
    "x86_64-unknown-linux-musl": ("elf", "x86_64"),
    "aarch64-unknown-linux-musl": ("elf", "aarch64"),
    "x86_64-apple-darwin": ("macho", "x86_64"),
    "aarch64-apple-darwin": ("macho", "aarch64"),
    "x86_64-pc-windows-gnullvm": ("pe", "x86_64"),
}
ENTRY = ROOT / "examples" / "hello.js"


def verify_archive(archive):
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    sums = archive.with_name(archive.name + ".sha256")
    expected = sums.read_text(encoding="utf-8").split()
    if expected != [digest, archive.name]:
        raise ValueError(f"{archive}: checksum does not match {sums.name}")


def release_assets(directory):
    assets = {}
    for fragment in sorted(directory.glob("*.release.toml")):
        for asset in tomllib.loads(fragment.read_text(encoding="utf-8")).get("asset", []):
            target = asset["target"]
            if target not in TARGETS:
                raise ValueError(f"{fragment}: unexpected release target {target}")
            if target in assets:
                raise ValueError(f"{fragment}: duplicate release target {target}")
            if asset["backend"] != "quickjs":
                raise ValueError(f"{fragment}: unexpected backend {asset['backend']} for {target}")
            archive = directory / asset["archive"]
            verify_archive(archive)
            assets[target] = archive
    missing = [target for target in TARGETS if target not in assets]
    if missing:
        raise ValueError(f"release metadata is missing targets: {', '.join(missing)}")
    return assets


def extract(archive, destination):
    destination.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive, "r:gz") as file:
        file.extractall(destination, filter="data")
    root = destination / archive.name.removesuffix(".tar.gz")
    if not root.is_dir():
        raise ValueError(f"{archive}: extracted archive has no {root.name} directory")
    return root


def has_elf_thinpack_note(data):
    if len(data) < 64:
        return False
    e_shoff = struct.unpack_from("<Q", data, 40)[0]
    e_shentsize, e_shnum, e_shstrndx = struct.unpack_from("<HHH", data, 58)
    if (e_shoff == 0 or e_shentsize < 64 or e_shnum == 0 or e_shstrndx >= e_shnum
            or e_shoff + e_shnum * e_shentsize > len(data)):
        return False
    shstr_off, shstr_size = struct.unpack_from("<QQ", data, e_shoff + e_shstrndx * e_shentsize + 24)
    if shstr_off + shstr_size > len(data):
        return False
    shstr = data[shstr_off:shstr_off + shstr_size]
    for index in range(e_shnum):
        base = e_shoff + index * e_shentsize
        sh_name, sh_type = struct.unpack_from("<II", data, base)
        if sh_type != 7:  # SHT_NOTE
            continue
        end = shstr.find(b"\0", sh_name)
        if end < 0 or shstr[sh_name:end] != b".note.thinpack":
            continue
        sh_offset, sh_size = struct.unpack_from("<QQ", data, base + 24)
        if sh_offset + sh_size > len(data) or sh_size < 24:
            return False
        namesz, descsz, note_type = struct.unpack_from("<III", data, sh_offset)
        return (
            namesz == 9
            and note_type == 0x54504B50
            and data[sh_offset + 12:sh_offset + 21] == b"THINPACK\0"
            and descsz > 0
            and 24 + descsz <= sh_size
        )
    return False


def binary_identity(path):
    data = path.read_bytes()
    if data[:4] == b"\x7fELF":
        if len(data) < 20 or data[4] != 2 or data[5] != 1:
            raise ValueError(f"{path}: expected a little-endian ELF64 executable")
        machine = struct.unpack_from("<H", data, 18)[0]
        architecture = {62: "x86_64", 183: "aarch64"}.get(machine)
        identity = ("elf", architecture)
    elif data[:2] == b"MZ" and len(data) >= 64:
        pe = struct.unpack_from("<I", data, 0x3C)[0]
        if data[pe:pe + 4] != b"PE\0\0":
            raise ValueError(f"{path}: invalid PE header")
        machine = struct.unpack_from("<H", data, pe + 4)[0]
        identity = ("pe", {0x8664: "x86_64"}.get(machine))
    elif data[:4] == b"\xcf\xfa\xed\xfe" and len(data) >= 8:
        cputype = struct.unpack_from("<I", data, 4)[0]
        identity = ("macho", {0x01000007: "x86_64", 0x0100000C: "aarch64"}.get(cputype))
    else:
        identity = (None, None)
    if identity[1] is None:
        raise ValueError(f"{path}: unrecognized executable format {identity[0]}")
    if identity[0] == "macho":
        if b"__thinpack" not in data:
            raise ValueError(f"{path}: missing Mach-O __thinpack payload section")
    elif identity[0] == "elf":
        if not has_elf_thinpack_note(data):
            raise ValueError(f"{path}: missing ELF .note.thinpack payload section")
    elif data[-16:-8] != b"THINPACK":
        raise ValueError(f"{path}: missing appended Thinpack payload trailer")
    return identity


def pack_target(host_cli, assets, out, scratch, target):
    root = extract(assets[target], scratch / target)
    kit = root / "link-kit"
    suffix = ".exe" if target.endswith("-windows-gnullvm") else ""
    output = out / f"hello-{target}{suffix}"
    cache = scratch / "cache" / target
    env = {**os.environ, "THINPACK_CACHE": str(cache)}
    sp.run(
        [str(host_cli), "pack", str(ENTRY), "--target", target,
         "--link-kit", str(kit), "-o", str(output)],
        cwd=ROOT, env=env, check=True,
    )
    identity = binary_identity(output)
    if identity != IDENTITIES[target]:
        raise ValueError(f"{output}: identified as {identity}, expected {IDENTITIES[target]}")
    output.chmod(0o755)
    shutil.rmtree(root.parent)
    print(f"PASS cross-pack {target}: {output.stat().st_size} B", flush=True)


def pack(host_cli, assets, out, scratch):
    workers = min(len(TARGETS), os.cpu_count() or 1)
    with ThreadPoolExecutor(max_workers=workers) as executor:
        futures = [
            executor.submit(pack_target, host_cli, assets, out, scratch, target)
            for target in TARGETS
        ]
        for future in futures:
            future.result()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("dist", type=Path, help="directory containing every release archive and metadata")
    parser.add_argument("out", type=Path, help="output directory for cross-packed smoke executables")
    args = parser.parse_args()
    assets = release_assets(args.dist)
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="thinpack-cross-") as scratch_name:
        scratch = Path(scratch_name)
        host = extract(assets[HOST_TARGET], scratch / "host")
        cli = host / "thinpack"
        if not (host / "host" / "bin").is_dir():
            raise ValueError(f"{assets[HOST_TARGET]}: host distribution has no host linker directory")
        pack(cli, assets, args.out, scratch / "targets")


if __name__ == "__main__":
    main()
