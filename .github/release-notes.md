## What's new in 0.3.1

- Packed apps using Pino can write through `process.stdout._write`.
- The packer follows more static asset paths and Worker URLs, including assets used by Marp. Rebuilding a runtime now reports packaging progress after compilation finishes.
- Gzip decoding handles concatenated members. Crypto Hash and Hmac work as Transform streams, and `vm.compileFunction` honors `parsingContext`.
- QuickJS runtimes no longer carry packer-only builtin metadata. SEA assets and loader-hook code are included only when their capabilities need them.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/v0.3.1/scripts/install.sh | sh
```

QuickJS is the default. Set `THINPACK_BACKEND=v8` for V8 or `THINPACK_BACKEND=jsc` on macOS. Set `THINPACK_STATIC=1` for a static Linux archive. Manual downloads can be checked against `SHA256SUMS`.

### Manual downloads (archive naming)

GitHub collapses assets beyond the first 10 items behind **Show all assets** (so `x86_64` QuickJS archives appear below the fold). Pick the filename matching your target and backend:

| Filename pattern | Backend | Notes |
| --- | --- | --- |
| `thinpack-<ver>-<target>.tar.gz` | **QuickJS (default)** | Smallest prebuilt archive; includes all 43 modules (~7 MiB tarball). |
| `thinpack-<ver>-<target>-musl.tar.gz` | **QuickJS (static musl)** | Use on older Linux distros (`glibc < 2.39`) or Alpine. |
| `thinpack-<ver>-jsc-<target>.tar.gz` | **macOS JavaScriptCore** | Uses system `JavaScriptCore.framework` (smallest macOS archive). |
| `thinpack-<ver>-v8-<target>.tar.gz` | **V8** | Faster JIT/startup; ~20–22 MiB compressed archive. |
