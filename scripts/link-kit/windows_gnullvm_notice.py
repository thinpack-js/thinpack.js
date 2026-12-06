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
# These crate names are rustc's names after LTO. The v8x crate calls its
# QuickJS facade 'v8'; it bundles QuickJS-NG and WAMR in this build.
PROJECT_RLIBS = set("""
zstd_sys ring windows windows_core windows_strings windows_result libsqlite3_sys
libffi_sys windows_registry thinpack_cjs_lexer v8 getrandom windows_sys parking_lot_core std
""".split())
MINGW_NOTICES = (
    "COPYING", "COPYING.MinGW-w64.txt", "COPYING.MinGW-w64-runtime.txt", "COPYING.winpthreads.txt",
)
REGISTRY_NOTICES = {
    "getrandom": (),
    "libffi-sys": ("libffi/LICENSE",),
    "libsqlite3-sys": (),
    "parking_lot_core": (),
    "ring": ("third_party/fiat/LICENSE", "src/polyfill/once_cell/LICENSE-APACHE",
             "src/polyfill/once_cell/LICENSE-MIT"),
    "windows": (),
    "windows-core": (),
    "windows-registry": (),
    "windows-result": (),
    "windows-strings": (),
    "windows-sys": (),
    "windows_x86_64_gnullvm": (),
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
        return (source.parent == Path("deps") and re.fullmatch(r"thinpack_rt-.+\.rcgu\.o", source.name)
                or (source.parent.parent == Path("deps") and source.parent.name.startswith("rustc")
                    and match and match[1] in PROJECT_RLIBS))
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
                     ("lld.txt", "libcxx.txt", "libcxxabi.txt", "libunwind.txt", "compiler-rt.txt"))
        copy_notices(upstream, licenses / "v8x", ("SIMDe-COPYING",))
        copy_notices(mingw / "share/mingw32", licenses / "mingw-w64", MINGW_NOTICES)
        copy_notices(rust_docs, licenses / "rust", ("COPYRIGHT-library.html", "COPYRIGHT.html"))
        shutil.copytree(rust_docs / "licenses", licenses / "rust/licenses")
        copy_notices(root / "crates/thinpack-cjs-lexer/vendor", licenses / "cjs-module-lexer", ("LICENSE-MIT",))
        self.cargo_notices(licenses, root, env)

        text = f"""Thinpack Windows x64 QuickJS link kit
Actual target: x86_64-pc-windows-gnullvm (GNU PE and system UCRT).

LLVM-MinGW 20261117 (LLVM 23.1.6) supplies ld.lld.exe, libLLVM-23.dll,
libc++.dll, libunwind.dll, LLVM runtime objects, and the MinGW-w64 startup,
compatibility, and system DLL import archives. Its libmsvcrt.a is the byte-identical
alias for the MinGW-w64 UCRT archive. The kit carries open-source MinGW-w64
startup/compatibility code and import interfaces for Windows system DLLs.
Windows supplies the DLLs themselves. LLVM and MinGW-w64 terms are in
licenses/llvm and licenses/mingw-w64.

Rust {rust_channel} supplies std and compiler_builtins; see licenses/rust.
windows_x86_64_gnullvm 0.52.6 supplies the windows-rs GNU import archive under
the package's MIT or Apache-2.0 terms; see licenses/cargo.

The Cargo-built QuickJS facade (libv8-*.rlib) is v8x with Rusty V8 API
bindings, QuickJS-NG and WAMR (including SIMDe). See licenses/v8x,
licenses/deno, licenses/cargo and the distribution's LICENSE for the
built sources represented in the link inventory. The bundled SQLite C
amalgamation is in the public domain.

Link input inventory (file hashes are in SHA256SUMS)
"""
        lines = []
        for origin, source, staged in self.inputs:
            name = source.name if origin == "project" else source.as_posix()
            lines.append(f"{staged.as_posix()} <- {origin}/{name}")
        (kit / "NOTICE").write_text(text + "\n".join(lines) + "\n", encoding="utf-8", newline="\n")

    def cargo_notices(self, licenses, root, env):
        cargo_home = Path(env.get("CARGO_HOME", Path.home() / ".cargo"))
        [windows_rs] = [path for origin, path, _ in self.inputs if origin == "windows-rs"]
        registry = cargo_home.joinpath(*windows_rs.parts[:3])
        packages = tomllib.loads((root / "Cargo.lock").read_text(encoding="utf-8"))["package"]
        for name, extra in REGISTRY_NOTICES.items():
            found = False
            for package in packages:
                if package["name"] != name:
                    continue
                source = registry / f"{name}-{package['version']}"
                if not source.is_dir():
                    continue
                files = [path.name for path in source.iterdir() if path.is_file()
                         and path.name.lower().startswith(("license", "copying", "notice"))]
                if not files and not extra:
                    raise ValueError(f"missing license texts in {source}")
                copy_notices(source, licenses / "cargo" / source.name, [*files, *extra])
                found = True
            if not found:
                raise ValueError(f"missing Cargo source notices for {name}")

        checkouts = cargo_home / "git/checkouts"
        for name, package_name, files in (
            ("deno", "deno_core", ("LICENSE.md",)),
            ("v8x", "v8x", ("LICENSE-APACHE", "LICENSE-MIT", "vendor/quickjs-ng/LICENSE",
                             "vendor/rusty_v8/LICENSE",
                             "vendor/wamr/LICENSE", "vendor/wamr/ATTRIBUTIONS.md",
                             "vendor/temporal-polyfill/LICENSE", "vendor/temporal-polyfill/zoneinfo64.LICENSE")),
        ):
            [package] = [package for package in packages if package["name"] == package_name]
            revision = package["source"].rsplit("#", 1)[1][:7]
            [source] = checkouts.glob(f"{name}-*/{revision}")
            copy_notices(source, licenses / name, files)
