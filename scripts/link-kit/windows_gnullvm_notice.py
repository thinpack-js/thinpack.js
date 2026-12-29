"""Check the release link input inventory and ship its upstream notices."""

import hashlib
import os
from pathlib import Path
import re
import shutil
import tomllib


MINGW_LIBS = set("""
crt2.o crtbegin.o crtend.o libc++.a libunwind.a libwinpthread.a
libmingw32.a libmingwex.a libmsvcrt.a libbcrypt.a libadvapi32.a libcfgmgr32.a
libcredui.a libdbghelp.a libiphlpapi.a libkernel32.a libsecur32.a libuser32.a
libws2_32.a libntdll.a libuserenv.a
""".split())
# These crate names are rustc's names after LTO. rquickjs-sys compiles the
# bundled unmodified QuickJS-NG C sources.
PROJECT_RLIBS = set("""
zstd_sys ring windows windows_core windows_strings windows_result libsqlite3_sys
libffi_sys windows_registry thinpack_cjs_lexer rquickjs_sys libloading getrandom
windows_sys parking_lot_core jiff jiff_core jiff_static jiff_tzdb jiff_tzdb_platform
tokio std
""".split())
MINGW_NOTICES = (
    "COPYING", "COPYING.MinGW-w64.txt", "COPYING.MinGW-w64-runtime.txt", "COPYING.winpthreads.txt",
)
REGISTRY_NOTICES = {
    "getrandom": (),
    "jiff": (),
    "jiff-core": (),
    "jiff-static": (),
    "jiff-tzdb": (),
    "jiff-tzdb-platform": (),
    "libffi-sys": ("libffi/LICENSE",),
    "libloading": (),
    "libsqlite3-sys": (),
    "parking_lot_core": (),
    "rquickjs": (),
    "rquickjs-sys": ("quickjs/LICENSE",),
    "ring": ("third_party/fiat/LICENSE", "src/polyfill/once_cell/LICENSE-APACHE",
             "src/polyfill/once_cell/LICENSE-MIT"),
    "tokio": (),
    "windows": (),
    "windows-core": (),
    "windows-registry": (),
    "windows-result": (),
    "windows-strings": (),
    "windows-sys": (),
    "zstd-sys": ("zstd/LICENSE",),
}


def reviewed_input(origin, source):
    if origin == "llvm-mingw":
        return (source.parent == Path("x86_64-w64-mingw32/lib") and source.name in MINGW_LIBS
                or source.as_posix() == "lib/clang/23/lib/windows/libclang_rt.builtins-x86_64.a")
    if origin == "rust":
        return source.parent == Path(".") and re.fullmatch(r"libcompiler_builtins-[0-9a-f]+\.rlib", source.name)
    if origin == "project":
        match = re.fullmatch(r"lib(\w+)-[0-9a-f]+\.rlib", source.name)
        quickjs_archive = (source.name == "libquickjs.a" and source.parent.name == "out"
                           and source.parent.parent.name.startswith("rquickjs-sys-")
                           and source.parent.parent.parent == Path("build"))
        return (quickjs_archive
                or (source.parent == Path("deps") and re.fullmatch(r"thinpack_rt-.+\.rcgu\.o", source.name))
                or (source.parent.parent == Path("deps") and source.parent.name.startswith("rustc")
                    and match and match[1] in PROJECT_RLIBS))
    if origin == "wamr":
        return source == Path("libiwasm.a")
    # The capture driver already verifies the windows-rs path, archive type and SHA-256.
    return origin == "windows-rs"


def copy_notices(source, destination, files):
    for file in files:
        target = destination / file
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / file, target)


class Notice:
    def __init__(self):
        self.inputs = []

    def add(self, origin, source, staged):
        if not reviewed_input(origin, source):
            raise ValueError(f"unreviewed Windows release link input: {origin}/{source.as_posix()}")
        self.inputs.append((origin, source, staged))

    def write(self, kit, root, env, rust_channel):
        licenses = kit / "licenses"
        llvm = Path(env["LLVM_MINGW_BIN"]).parent
        mingw = llvm / "x86_64-w64-mingw32"
        rust_docs = Path(env["THINPACK_PROBE_RUST_LIB"]).parents[3] / "share/doc/rust"
        with (mingw / "lib/libucrt.a").open("rb") as ucrt, (mingw / "lib/libmsvcrt.a").open("rb") as alias:
            if hashlib.file_digest(ucrt, "sha256").digest() != hashlib.file_digest(alias, "sha256").digest():
                raise ValueError("LLVM-MinGW libmsvcrt.a does not match the UCRT archive")

        copy_notices(llvm, licenses / "llvm", ("LICENSE.TXT",))
        upstream = Path(env["THINPACK_UPSTREAM_NOTICES"])
        copy_notices(upstream, licenses / "llvm",
                     ("libcxx.txt", "libcxxabi.txt", "libunwind.txt", "compiler-rt.txt"))
        copy_notices(mingw / "share/mingw32", licenses / "mingw-w64", MINGW_NOTICES)
        copy_notices(rust_docs, licenses / "rust", ("COPYRIGHT-library.html", "COPYRIGHT.html"))
        shutil.copytree(rust_docs / "licenses", licenses / "rust/licenses")
        copy_notices(root / "crates/thinpack-cjs-lexer/vendor", licenses / "cjs-module-lexer", ("LICENSE-MIT",))
        self.cargo_notices(licenses, root, env)

        text = f"""Thinpack Windows x64 QuickJS link kit
Actual target: x86_64-pc-windows-gnullvm (GNU PE and system UCRT).

host/bin/lld.exe is a standalone static LTO-disabled LLD 23.1.8 driver
(Apache-2.0 WITH LLVM-exception, statically linked against LLVM-MinGW
libc++/libunwind/libwinpthread and zlib 1.3.1); see host/licenses/.

LLVM-MinGW 20261117 (LLVM 23.1.6) supplies the LLVM runtime objects and the
MinGW-w64 startup, compatibility, and system DLL import archives. Its
libmsvcrt.a is the byte-identical alias for the MinGW-w64 UCRT archive. The
kit carries open-source MinGW-w64 startup/compatibility code and import
interfaces for Windows system DLLs. Windows supplies the DLLs themselves.
LLVM and MinGW-w64 terms are in licenses/llvm and licenses/mingw-w64.

Rust {rust_channel} supplies std and compiler_builtins; see licenses/rust.

The Cargo-built JavaScript runtime (librquickjs_sys-*.rlib / libquickjs.a) is
rquickjs-sys with unmodified QuickJS-NG 0.18. See licenses/cargo (rquickjs, rquickjs-sys),
licenses/cargo/rquickjs-sys-0.15.0/quickjs/LICENSE and the distribution's
LICENSE for the built sources represented in the link inventory. libloading 0.8.9
supplies dynamic library loading for Node-API addons and WebAssembly under ISC terms;
see licenses/cargo. The bundled SQLite C amalgamation is in the public domain.
inputs/libiwasm.a is a static WAMR 2.4.6 interpreter build (with Thinpack's
memory/table patches) and SIMDe 0.8.2; see licenses/wamr and licenses/simde.
Linker archive extraction links it only when WebAssembly is selected.

Link input inventory (file hashes are in SHA256SUMS)
"""
        lines = []
        for origin, source, staged in self.inputs:
            name = source.name if origin == "project" else source.as_posix()
            lines.append(f"{staged.as_posix()} <- {origin}/{name}")
        (kit / "NOTICE").write_text(text + "\n".join(lines) + "\n", encoding="utf-8", newline="\n")

    def cargo_notices(self, licenses, root, env):
        cargo_home = Path(env.get("CARGO_HOME", Path.home() / ".cargo"))
        registries = sorted(path for path in (cargo_home / "registry" / "src").iterdir() if path.is_dir())
        packages = tomllib.loads((root / "Cargo.lock").read_text(encoding="utf-8"))["package"]
        for name, extra in REGISTRY_NOTICES.items():
            found = False
            for package in packages:
                if package["name"] != name:
                    continue
                for registry in registries:
                    source = registry / f"{name}-{package['version']}"
                    if not source.is_dir():
                        continue
                    files = [path.name for path in source.iterdir() if path.is_file()
                             and path.name.lower().startswith(("license", "copying", "notice"))]
                    if not files and not extra:
                        raise ValueError(f"missing license texts in {source}")
                    copy_notices(source, licenses / "cargo" / source.name, [*files, *extra])
                    found = True
                    break
            if not found:
                raise ValueError(f"missing Cargo source notices for {name}")
