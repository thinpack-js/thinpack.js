# Experimental QuickJS link kit

The Linux x86_64 GNU QuickJS kit requires glibc 2.36 or later. Build one kit and
reuse it across applications. Thinpack analyzes each application, resolves its
builtin dependency closure, and invokes the kit's LLD to link the selected
runtime. Packing requires only the matching Thinpack CLI and the extracted kit.
The packed application runs with the system glibc and GCC runtime libraries,
including `libstdc++.so.6`.

```sh
./thinpack pack app.mjs --link-kit ./kit -o app
./app
```

`--with` and `--without` apply before linking. Use `--list-capabilities` to
inspect the analyzed closure. A kit must match the CLI version and template API.
Use a kit from a trusted build because Thinpack executes its linker. Thinpack
reuses linked templates under `$THINPACK_CACHE/link-kits`, keyed by kit ID and
capability hash. The linked template can also be passed to `thinpack warm-cache
--template` for a packed application.

## Build the kit

The [experimental workflow](../.github/workflows/link-kit.yml) builds and tests the kit.
It stores the CLI, archive, and archive checksum as workflow artifacts.

Run these commands from the checkout on an x86_64 Docker host.

```sh
mkdir -p target/link-kit-output
docker build --platform linux/amd64 -t thinpack-link-kit scripts/link-kit
docker run --rm --platform linux/amd64 -v "$PWD:/work" thinpack-link-kit \
  scripts/link-kit/build.sh /work/target/link-kit-output

cd target/link-kit-output
sha256sum -c thinpack-link-kit-x86_64-linux-gnu-quickjs.tar.gz.sha256
tar -xf thinpack-link-kit-x86_64-linux-gnu-quickjs.tar.gz
(cd kit && sha256sum -c SHA256SUMS)
```

The build image uses Debian 12's C headers and startup objects. Rust 1.99.1
provides LLVM 23.1.1 for the premerge and the final link. The kit contains the
premerged bitcode, native link inputs, and LLD. The CLI writes the ELF selection
object locally. LLVM and the linker discard unreferenced code and merge
equivalent functions. Function addresses and backtrace symbol names can differ
from those in a template built with `--rebuild`.
