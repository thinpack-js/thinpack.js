# `thinpack` (npm launcher)

Zero-dependency launcher so JavaScript / Node.js developers can run Thinpack without `curl | sh` (compile TypeScript to JavaScript with `tsc`, `esbuild`, or `tsdown` before packing):

```sh
npx thinpack pack app.js -o app
# or
npm install -g thinpack
thinpack pack app.js -o app
```

On first run, the launcher downloads the matching GitHub Release archive for your OS/CPU (automatically selecting GNU vs static musl on Linux using `thinpack-release.toml`), verifies its checksum against `SHA256SUMS`, and caches the full distribution (keeping `host/` and `link-kit/` beside `thinpack`) under `$XDG_CACHE_HOME/thinpack/launcher` (or `%LOCALAPPDATA%\thinpack\launcher` on Windows).

### Publishing

First publish (claims the package name on npm):

```sh
npm login
cd npm/thinpack
npm publish --access public
```

Subsequent releases publish automatically from `.github/workflows/release.yml` (`publish-npm` job, triggered on non-draft `v*` tags after the GitHub Release finishes). Configure either:

- **Trusted Publishing (recommended, no stored secret):** on `npmjs.com` under the `thinpack` package settings, add GitHub Actions trusted publisher `thinpack-js/thinpack.js`, workflow `release.yml`.
- **Or** add an `NPM_TOKEN` repository secret in GitHub Settings → Secrets and variables → Actions.

### Homebrew formula

Install directly from [`thinpack-js/homebrew-tap`](https://github.com/thinpack-js/homebrew-tap) (`brew install thinpack-js/tap/thinpack`). The matching template is kept at [`packaging/homebrew/thinpack.rb`](../../packaging/homebrew/thinpack.rb) (installs the full release bundle into `libexec` so `host/` and `link-kit/` stay beside the binary).

### Environment overrides

- `THINPACK_VERSION`: pin a release tag (defaults to this package's version)
- `THINPACK_STATIC=1`: force the static musl build on Linux
- `THINPACK_CACHE_DIR`: override the exact directory where the extracted release is cached (takes precedence over `THINPACK_CACHE`)
- `THINPACK_CACHE`: unified Thinpack cache root (launcher stores extracted releases under `$THINPACK_CACHE/launcher`)
- `THINPACK_BASE_URL`: mirror URL serving the release assets
