"""Write the common manifest and checksums after the native seed runs."""

import hashlib
import json
import os
import subprocess as sp


def file_hash(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def finish(kit, modules, probe, abi, linker, libraries, *, env=None):
    settings = os.environ if env is None else env
    fields = dict(line.split(maxsplit=1) for line in
                  sp.check_output([probe, "--template-info"], text=True, env=env).splitlines())
    expected = settings["THINPACK_KIT_BACKEND"]
    if fields["backend"] != expected:
        raise ValueError(f"built {fields['backend']} kit instead of {expected}")
    capabilities = sp.check_output([probe, "--capabilities"], text=True, env=env)
    reported = {line.removeprefix("module ") for line in capabilities.splitlines()
                if line.startswith("module ")}
    if reported != set(modules):
        raise ValueError(f"seed capabilities differ from the catalog: {sorted(reported)}")
    checksums = "\n".join(f"{file_hash(path)}  {path.relative_to(kit).as_posix()}" for path in
                          sorted(kit.rglob("*")) if path.is_file()) + "\n"
    manifest = {
        "format": 2,
        "target": settings["THINPACK_KIT_TARGET"],
        "abi": abi,
        "backend": fields["backend"],
        "version": fields["version"],
        "template_api": fields["template-api"],
        "modules": sorted(modules),
        "linker": linker,
        "system_libraries": libraries,
        "id": hashlib.sha256(checksums.encode()).hexdigest(),
    }
    (kit / "kit.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    (kit / "SHA256SUMS").write_text(checksums, encoding="utf-8", newline="\n")
