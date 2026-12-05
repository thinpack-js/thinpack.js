# Release an app with GitHub Actions

Use `thinpack-js/thinpack.js` as an action in your repository. Pin it to a reviewed
commit SHA for reproducible CI. The action downloads the pinned Thinpack release, checks
the archive against `SHA256SUMS`, and runs `thinpack pack` from the extracted QuickJS
distribution. Kit-based releases use the native link kit for the runner's target. It returns the executable path as `binary` and the platform triple as `target`.

Run one job per target: the action does not cross-compile. Linux x64/arm64, macOS
Intel/arm64, and Windows x64 use their respective published archives. Build or install
your app's dependencies before packing. Users don't need Node.js to run the result.
On Windows x64, `target` keeps the published asset label `x86_64-pc-windows-msvc`.
For GNU PE releases, `thinpack-release.toml` records the build target
`x86_64-pc-windows-gnullvm`.

The action selects the GNU archive on Linux. Kit-bearing Linux GNU archives
require glibc 2.36 or later. Consult the pinned release's metadata for its exact
requirement. For older Linux systems, use the standalone installer to select the
static QuickJS release.

## Publish on a version tag

Save as `.github/workflows/release.yml` in your app repo. The example uses `@main`;
replace it with the reviewed commit SHA. Change `src/cli.js` and `my-cli` to match your
app. If it doesn't need an install step, remove `npm ci`.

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
      - uses: thinpack-js/thinpack.js@main
        id: pack
        with:
          version: v0.3.1
          entry: src/cli.js
          name: my-cli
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
Add your own smoke test before archiving, using the `binary` output. Only the final job
needs release write permission.

Use `args` for extra `thinpack pack` options. Put **one argument per line**; no shell
quoting is needed even for a path containing spaces:

```yaml
args: |
  --strict
  --include
  assets with spaces
```

The action uses the pinned QuickJS distribution. `--template` can point to a
compatible runtime you supply. `--link-kit` can point to a custom kit for the runner's target.
