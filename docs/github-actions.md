# Release an app with GitHub Actions

[English README](../README.md) · [简体中文 README](../README.zh-CN.md) · [Usage and runtime reference](reference.md)

Use `thinpack-js/thinpack.js` as an action in your repository. Pin it to a reviewed
commit SHA for reproducible CI. The action downloads the pinned Thinpack release, checks
the archive against `SHA256SUMS`, and runs `thinpack pack` from the extracted QuickJS
distribution. By default it uses the native link kit for the runner's target; pass the
optional `target` input (a canonical triple or short alias such as `linux-x64`,
`darwin-arm64`, or `windows-x64`) to cross-pack for another platform from one runner
(Thinpack automatically downloads and verifies the matching standalone link kit). It
returns the executable path as `binary` and the platform triple as `target`.

You can either run one native runner per target (recommended when you also want to
smoke-test every executable on its own OS) or cross-pack multiple targets from a single
Linux runner using `target`. Thinpack packs JavaScript (`.js`, `.mjs`, `.cjs`) and
Node.js-style strip-only TypeScript (`.ts`, `.mts`, `.cts`, erasable syntax with explicit
extensions) directly — if your TypeScript project uses `enum`, runtime `namespace`,
parameter properties, decorators, `.tsx`/`.jsx`, `tsconfig.json` `paths`, or `NodeNext`
`.js` → `.ts` imports, run your build step (for example `npm run build` with `tsc`,
`esbuild`, or `tsdown`) before the Thinpack action step and point `entry` at the emitted
JavaScript file (such as `dist/cli.js`). Users don't need Node.js to run the result. When `target` is omitted on
a Windows x64 runner, `target` keeps the published asset label `x86_64-pc-windows-msvc`
(when `target` is set explicitly via `windows-x64` or `x86_64-pc-windows-gnullvm`, Windows
resolves to `x86_64-pc-windows-gnullvm`). For
GNU PE releases, `thinpack-release.toml` records the build target
`x86_64-pc-windows-gnullvm`.

The action selects the GNU archive on Linux. Kit-bearing Linux GNU archives
require glibc 2.36 or later. Consult the pinned release's metadata for its exact
requirement. For older Linux systems, use the standalone installer to select the
static QuickJS release.

## Publish on a version tag

Save as `.github/workflows/release.yml` in your app repo. This example pins both the
action source and the CLI to the v0.8.13 release. Change `src/cli.js` and `my-cli`
to match your app. If it doesn't need an install step, remove `npm ci`.

```yaml
name: Release

on:
  push:
    tags: ["v*"]

permissions:
  contents: read

jobs:
  pack:
    strategy:
      fail-fast: false
      matrix:
        runner: [ubuntu-24.04, macos-latest, windows-latest]
    runs-on: ${{ matrix.runner }}
    steps:
      - uses: actions/checkout@v7
      - run: npm ci
      - uses: thinpack-js/thinpack.js@98f2a2cbc2fe260c0b9353b896106413a2123192 # v0.8.13
        id: pack
        with:
          version: v0.8.13
          entry: src/cli.js
          name: my-cli
      - name: Smoke-test the executable
        shell: bash
        env:
          BINARY: ${{ steps.pack.outputs.binary }}
        run: |
          work=$(mktemp -d)
          cd "$work"
          "$BINARY" --version
      - name: Archive the executable
        shell: bash
        env:
          BINARY: ${{ steps.pack.outputs.binary }}
          TARGET: ${{ steps.pack.outputs.target }}
        run: |
          tar -czf "my-cli-${TARGET}.tar.gz" -C "$(dirname "$BINARY")" "$(basename "$BINARY")"
      - uses: actions/upload-artifact@v7
        with:
          name: my-cli-${{ steps.pack.outputs.target }}
          path: my-cli-${{ steps.pack.outputs.target }}.tar.gz
          if-no-files-found: error

  publish:
    needs: pack
    runs-on: ubuntu-24.04
    permissions:
      contents: write
    steps:
      - uses: actions/download-artifact@v8
        with:
          path: dist
          merge-multiple: true
      - name: Publish
        working-directory: dist
        env:
          GH_TOKEN: ${{ github.token }}
          GH_REPO: ${{ github.repository }}
        run: |
          sha256sum -- *.tar.gz > SHA256SUMS
          gh release create "$GITHUB_REF_NAME" --verify-tag --generate-notes ./*.tar.gz SHA256SUMS
```

Add `ubuntu-24.04-arm` or `macos-15-intel` to the matrix if you also ship those targets.
Replace `--version` with a command that exercises your app's real behavior and check
its output. The smoke step runs outside the source checkout so a missing packaged file
is less likely to be hidden by the local installation. Only the final job needs release
write permission.

Use `args` for extra `thinpack pack` options. Pass **one argument per line**, including
option values. Write paths containing spaces as-is. Use flags supported by the
pinned Thinpack version.

```yaml
args: |
  --strict
  --include
  assets with spaces
```

## Cross-pack from a single Linux runner

Pass the optional `target` input to build binaries for any of the 7 supported targets
from one `ubuntu-24.04` runner (no macOS or Windows CI minutes required for pure-JS CLIs):

```yaml
  cross-pack:
    runs-on: ubuntu-24.04
    strategy:
      fail-fast: false
      matrix:
        target: [linux-x64, linux-arm64, linux-x64-musl, darwin-arm64, darwin-x64, windows-x64]
    steps:
      - uses: actions/checkout@v7
      - run: npm ci
      - uses: thinpack-js/thinpack.js@98f2a2cbc2fe260c0b9353b896106413a2123192 # v0.8.13
        id: pack
        with:
          version: v0.8.13
          entry: src/cli.js
          name: my-cli
          target: ${{ matrix.target }}
```

Cross-packed executables cannot be smoke-tested directly on a non-matching runner, and
platform-specific optional dependencies or `.node` native addons must already be installed
for the requested target in `node_modules`.

The action uses the pinned QuickJS distribution, its bundled link kit for the runner's
target, and automatically fetched standalone link kits when `target` selects another
platform.
