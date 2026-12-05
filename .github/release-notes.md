## What's new in 0.3.1

- Packed apps using Pino can write through `process.stdout._write`.
- The packer follows more static asset paths and Worker URLs, including assets used by Marp.
- Gzip decoding handles concatenated members. Crypto Hash and Hmac work as Transform streams, and `vm.compileFunction` honors `parsingContext`.
- QuickJS runtimes no longer carry packer-only builtin metadata. SEA assets and loader-hook code are included only when their capabilities need them.

- On Linux x64 GNU with glibc 2.36 or later, the QuickJS distribution ships a link kit. Plain `thinpack pack` links only the application's required built-ins. Other distributions use prebuilt runtimes.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.3.1/scripts/install.sh | sh
```

QuickJS is the default. Set `THINPACK_BACKEND=v8` for V8 or `THINPACK_BACKEND=jsc` on macOS. Set `THINPACK_STATIC=1` for a static Linux archive. Manual downloads can be checked against `SHA256SUMS`.
