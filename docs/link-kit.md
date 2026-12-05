# QuickJS link kit

The Linux x64 GNU QuickJS archive includes one link kit for all built-in module
combinations. It requires glibc 2.36 or later. Keep the release contents together
when moving an unpacked distribution. The Linux installer keeps the kit and its
matching binaries together in a hidden directory beside the installed commands.
To pack an app, run:

```sh
thinpack pack app.mjs -o app
./app
```

Thinpack analyzes the application and links a runtime for the selected capabilities.
On subsequent packs, it reuses a runtime when the kit ID and capability set match.
Packing works offline with the installed distribution. Distribute the resulting app
executable to compatible Linux x64 GNU systems.

Use `--template <thinpack-rt>` to select a prebuilt runtime or `--link-kit <dir>`
to select a matching kit explicitly. Other distributions use their prebuilt templates,
including the static QuickJS build selected by `THINPACK_STATIC=1`.

## Build the release archive

From a Thinpack checkout on a machine with Docker:

```sh
scripts/link-kit/dist.sh dist
(cd dist && sha256sum --check ./*.tar.gz.sha256)
tar -xzf dist/*.tar.gz -C dist
```

The same build command runs in Release and Size. The builder compiles the release
CLI and prebuilt template on Debian 12. It also prepares reusable QuickJS bitcode,
native objects, the bundled LLD and its link inputs. During `pack`, Thinpack generates
a small selection object and invokes the bundled linker. Linked runtimes are checked
against the expected capability set before use.

The [Linux release smoke workflow](../.github/workflows/link-kit.yml) unpacks the
archive and uses its CLI in Debian 12 and Ubuntu 24.04 with build tools off PATH.
