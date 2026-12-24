## What's new in 0.8.10

- **npm launcher download progress bar.** Streamed proxied `curl` downloads asynchronously with `--dump-header` `Content-Length` parsing across redirects, added a live TTY progress bar (`%`, MiB, speed, ETA, fitting within 80 columns, ASCII fallback on legacy Windows consoles) and clean `25%`/`50%`/`75%` milestones in non-TTY logs, and printed the final downloaded size and elapsed time before verifying and extracting (#686).

## Upgrading from 0.8.9

Upgrade the CLI and its adjacent link kit together. No CLI flag changes are required for existing commands. `process.versions.thinpack` reports `0.8.10`.

## Install

```sh
npx thinpack pack hello.js -o hello
# or via Homebrew (macOS & Linux)
brew install thinpack-js/tap/thinpack
# or via shell script
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.8.10/scripts/install.sh | THINPACK_VERSION=v0.8.10 sh
```

For manual downloads, verify the archive against `SHA256SUMS` and keep the extracted CLI, `host/` tool and `link-kit/` together.

[Full changelog](https://github.com/thinpack-js/thinpack.js/compare/v0.8.9...v0.8.10)
