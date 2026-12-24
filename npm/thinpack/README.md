# `thinpack` (npm launcher)

Zero-dependency launcher so JS/TS developers can run Thinpack without `curl | sh`:

```sh
npx thinpack pack app.js -o app
# or
npm install -g thinpack
thinpack pack app.js -o app
```

On first run, the launcher downloads the matching GitHub Release archive for your OS/CPU (automatically selecting GNU vs static musl on Linux using `thinpack-release.toml`), verifies its checksum against `SHA256SUMS`, and caches the full distribution (keeping `host/` and `link-kit/` beside `thinpack`) under `$XDG_CACHE_HOME/thinpack/launcher` (or `%LOCALAPPDATA%\thinpack\launcher` on Windows).

### Publishing

```sh
cd npm/thinpack
npm publish --access public
```

### Homebrew formula

A matching Homebrew formula template is available at [`packaging/homebrew/thinpack.rb`](../../packaging/homebrew/thinpack.rb) (installs the full release bundle into `libexec` so `host/` and `link-kit/` stay beside the binary).

### Environment overrides

- `THINPACK_VERSION`: pin a release tag (defaults to this package's version)
- `THINPACK_STATIC=1`: force the static musl build on Linux
- `THINPACK_CACHE_DIR`: override where the extracted release is cached
- `THINPACK_BASE_URL`: mirror URL serving the release assets
