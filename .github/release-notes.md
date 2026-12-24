## What's new in 0.8.9

- **npm launcher & Homebrew tap.** Added the zero-dependency `thinpack` npm launcher (`npx thinpack` / `npm install -g thinpack`), automatic npm publishing in the release workflow, and the Homebrew tap formula (`brew install thinpack-js/tap/thinpack`) (#681, #682). Fixed `win32:x64` release manifest matching (`x86_64-pc-windows-gnullvm`), added `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY` and `http://` mirror support, enforced `-musl` cache selection under `THINPACK_STATIC=1`, and restricted manifest fallback to HTTP `404` (#684).
- **Runtime & loader fixes.** Fixed self-exec `--env-file` offset handling and `/v` regexes in template literals (#680).
- **Refactor & cleanup.** Deduplicated helpers, dropped legacy test op paths, split large modules (#679), and pruned redundant tests, legacy harnesses, and dead code (#683).
- **Docs.** Revamped `README.md` and `README.zh-CN.md` to lead with `npx thinpack` and Homebrew tap installation (#681, #682).

## Upgrading from 0.8.8

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required for existing commands. `process.versions.thinpack` reports `0.8.9`.

## Install

```sh
npx thinpack pack hello.js -o hello
# or via Homebrew (macOS & Linux)
brew install thinpack-js/tap/thinpack
# or via shell script
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.9/scripts/install.sh | THINPACK_VERSION=v0.8.9 sh
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.8...v0.8.9)
