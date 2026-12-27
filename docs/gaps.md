# Node compatibility gaps

[English README](../README.md) · [简体中文 README](../README.zh-CN.md) · [Usage and runtime reference](reference.md) · [Benchmarks](benchmarks.md)

This page lists observable differences from Node.js and the platform or
implementation limits behind them. Fixed gaps are removed; API coverage and
usage are documented in the [runtime reference](reference.md).

## Packaging

- Chunked packed payloads (`--compression fast` and `--compression balanced`)
  support up to 1 GiB (1,073,741,824 bytes) of uncompressed file and asset data,
  while solid Brotli payloads (`--compression max`) are limited to 256 MiB
  (268,435,456 bytes). `thinpack pack` and the direct pack APIs reject larger
  payloads before compression or output creation instead of emitting an
  artifact the runtime cannot load (`crates/thinpack-pack/src/lib.rs`).

## Engine

- Thinpack uses unmodified QuickJS-NG 0.18 as an interpreter: there is **no
  JIT**, no native source-text capture for error snippets, and a backtracking
  regex engine. Sustained CPU-bound JavaScript and regex/parser-heavy hot loops
  run substantially slower than V8 (Node.js) or JavaScriptCore (Bun) — for
  example, the `tsc` benchmark takes `4.08 s` vs `0.45 s` in Node.js `26.12.0`
  (**9.0× slower**) and `0.44 s` in Bun `1.4.4` (**9.3× slower**), and tight
  regex/parser workloads can show even larger gaps (see
  [Benchmarks](benchmarks.md)). QuickJS stack limits are configured from the
  active OS thread stack on Linux, macOS, and Windows (capped at 6 MiB with
  512 KiB headroom, `crates/thinpack-engine/src/rquickjs/mod.rs`). Default
  pack-time `--precompile` embeds precompiled QuickJS-NG bytecode while
  preserving function source text (`Function.prototype.toString()`), function
  names, and exact stack line/column locations. QuickJS
  also stores lexical scope ids in 16 bits. For functions that exceed that
  limit, the loader rewrites safe `if`/`else` blocks as arrow IIFEs; blocks
  containing `var`, `return`, `break`, `continue`, `await`, `yield`, `with`,
  direct `eval`, `function` or `class` are left intact, so a generated function
  whose unsafe blocks alone exceed the limit still fails to parse. A function
  with 50,000 `const` declarations also takes several seconds to compile in a
  debug build.
- Upstream QuickJS has `Atomics.wait`/`notify` but no `Atomics.waitAsync`. The
  engine supplies a native Rust `Atomics.waitAsync` and wrapped `Atomics.notify`
  backed by a process-global waiter queue and ref'd Tokio futures
  (`crates/thinpack-engine/src/rquickjs/sab.rs`), matching Node's result shape
  (`not-equal`/`timed-out`/`{ async: true, value: Promise }`) and keeping the
  event loop alive until notified across threads or timed out.
- `WebAssembly` is backed by `crates/thinpack-wasm` and WAMR 2.4.6 built from
  pinned upstream sources with Thinpack's four minimal host-side patches
  (`scripts/link-kit/wamr/table-grow.patch`, `memory-grow.patch`,
  `memory-import.patch`, and `silent-trap.patch`). Link-kit builds on all 7
  targets — including **static Linux musl** — build WAMR as a static archive
  (`inputs/libiwasm.a`, `static-wamr`). References to the `WebAssembly` global
  (or `--with wasm`) select the `wasm` capability; when `wasm` is unselected,
  linker section GC eliminates `libiwasm.a` completely (0 bytes added). When
  `wasm` is selected, `libiwasm.a` is statically linked directly into the packed
  executable with **no runtime `.so`/`.dylib`/`.dll` extraction** to
  `$HOME/.cache/thinpack/wasm/`, so WebAssembly works on both static musl
  targets and `noexec` mounts. Dynamic loading (`dynamic-wamr`,
  `THINPACK_WAMR_LIB`, or legacy dynamic kits extracting to `<cache>/wasm/`)
  remains as a fallback for local dev/cargo builds without `static-wamr`
  (`crates/thinpack-wasm/src/ffi.rs`).
- WAMR wasm-c-api limits: host-side `WebAssembly.Memory.grow()`, imported
  `WebAssembly.Memory` (host-created `new WebAssembly.Memory(...)` or
  re-exported linear memories), host-side `WebAssembly.Table.grow()`, silent
  trap handling (traps throw `WebAssembly.RuntimeError` without printing to
  stdout), and trap stack frames (`wasm_trap_trace` / `wasm_frame_*` attached to
  `WebAssembly.RuntimeError`) are all supported via Thinpack's four patches
  (`memory-grow.patch`, `memory-import.patch`, `table-grow.patch`,
  `silent-trap.patch`). Remaining limits are: imported `WebAssembly.Table` is
  rejected, imported globals are numeric-only and snapshotted at instantiation,
  `v128`/`funcref` call and global marshalling is absent (`funcref` table
  get/set works), and compile errors are generic (`crates/thinpack-wasm/README.md`).
- `node:http` uses the incremental, streaming Rust HTTP/1.1 parser built on
  `httparse` in `crates/node/builtins/src/http/parser.rs` (wrapped by
  `node:thinpack/internal/llhttp` via Rust ops) instead of Node's C `llhttp`
  binding, while `fetch` uses the native Rust HTTP/1.1 + `tokio-rustls` client
  (`crates/node/fetch`) with `httparse` head parsing directly. Header and
  request deadlines on `http.Server` use direct per-request timers rather than
  Node's sampled `connectionsCheckingInterval`; the option is validated and
  stored but does not control sampling
  (`crates/node/builtins/src/http/http.js`, #212).

## Internationalization

- **Optional capability (`[modules.intl]`), no full ICU data, no `Temporal`,
  and honest ECMA-402 locale resolution.** QuickJS-NG ships without ICU, and
  `Intl` (`crates/node/intl`, `thinpack-node-intl`) is linked only when `Intl`
  is referenced or locale-sensitive prototype methods (`toLocaleString`,
  `toLocaleDateString`, `toLocaleTimeString`, `localeCompare`) are called with
  arguments (or `--with intl`). When `intl` is linked, `intl_globals.js` lazily
  wires ECMA-402 prototype methods (`Number.prototype.toLocaleString`,
  `BigInt.prototype.toLocaleString`, `Date.prototype.toLocaleString`/
  `toLocaleDateString`/`toLocaleTimeString`, `String.prototype.localeCompare`,
  `Array.prototype.toLocaleString`, and `%TypedArray%.prototype.toLocaleString`)
  with zero startup cost until invoked. Constructors follow ECMA-402 §9.2
  `ResolveLocale` and `supportedLocalesOf` honestly instead of silently echoing
  unsupported non-English locale tags while formatting in English:
  - `Intl.DateTimeFormat`, `Intl.NumberFormat`, `Intl.PluralRules`,
    `Intl.RelativeTimeFormat`, and `Intl.ListFormat` filter `supportedLocalesOf`
    to their actual bundled CLDR 48.0 locales and fall back cleanly across
    preference lists (resolving to `"en-US"` when no requested locale is
    bundled).
  - `Intl.DisplayNames`, `Intl.Collator`, and `Intl.DurationFormat` accept only
    English (`en` / `en-*`) locales in `supportedLocalesOf`, and resolve
    unsupported locales to `"en-US"` (or `"en"` when `"en"` is requested) in
    `resolvedOptions().locale`.
  - Calendars and numbering systems always format as Gregorian/Latin
    (`gregory`/`latn`), even when non-Gregorian calendars or non-Latin numbering
    systems are accepted and echoed in `resolvedOptions()`.
  - `Intl.Collator` implements DUCET/UCA-aligned collation weights (`usage`,
    `sensitivity`, `numeric`, `ignorePunctuation`, `caseFirst`, and Unicode
    extension subtags) for English/Latin and general Unicode, but lacks
    non-English ICU locale tailorings (such as Swedish, German, or CJK
    collation order); `Intl.Locale` and `Intl.DurationFormat` remain
    deterministic English approximations.
- `Intl.DateTimeFormat` is implemented in `crates/node/intl/src/intl_fallback.js`
  with Jiff-backed IANA transitions/default-zone lookup
  (`crates/node/intl/src/ops.rs`) and embedded CLDR 48.0 data
  (`crates/node/intl/src/intl_cldr.js` and compact multi-locale tables for
  `en`, `en-GB`, `zh`, `zh-TW`, `zh-HK`/`zh-Hant`, `ja`, `ko`, `de`, `fr`,
  `es`, `pt`, `it`, `ru`). IANA and
  fixed-offset zones, DST/half-hour offsets, host default time zone and `TZ`,
  requested components, `formatToParts`, `resolvedOptions`, hour cycles,
  fractional seconds, date/time styles and `timeZoneName`
  `short`/`long`/`shortOffset`/`longOffset` (plus generic styles) match Node 26
  for the bundled locales. Generic zone names follow CLDR metazone data rather than
  ICU region fallback for every zone, and historical metazone changes are not
  modeled. `formatRange`/`formatRangeToParts` and the `dayPeriod` component
  option are implemented for CLDR 48.0 data.
- `Intl.DisplayNames` is backed by embedded CLDR 48.0 English display names
  (`crates/node/intl/src/intl_display_names.js`) and matches Node 26 for
  `of()`/`resolvedOptions()` and its `type`, `style`, `fallback` and
  `languageDisplay` options in English; unsupported non-English locales fall
  back honestly to `"en-US"` in `resolvedOptions().locale`.
- `Intl.NumberFormat`, `Intl.PluralRules`, `Intl.RelativeTimeFormat`,
  `Intl.Segmenter`, and `Intl.ListFormat` implement ECMA-402 semantics matching
  Node 26.13.1 / CLDR 48.0 in `crates/node/intl/src/intl_fallback.js` (filtering
  `supportedLocalesOf` honestly against each constructor's supported locale set
  and falling back to `"en-US"` for unbundled locales):
  - `Intl.NumberFormat`: decimal, percent, currency (ISO 4217 minor-unit digits,
    `symbol`/`narrowSymbol`/`code`/`name`, `currencySign`), single and compound
    units, `compact`/`scientific`/`engineering` notation, all 9 rounding modes,
    `roundingIncrement`/`roundingPriority`/`trailingZeroDisplay`/`useGrouping`/
    `signDisplay`, `BigInt` and decimal string inputs, and
    `formatToParts`/`formatRange`/`formatRangeToParts` across major locales
    (`en`, `en-GB`, `de`, `fr`, `ja`, `zh`, `zh-TW`, `es`, `pt`, `it`, `ru`,
    `ko`, `nl`, `sv`, `pl`, `tr`).
  - `Intl.PluralRules`: CLDR cardinal and ordinal rule families (Germanic,
    Romance, Slavic, Arabic, Hebrew, CJK/other, etc.), `select()`/`selectRange()`,
    compact notation, and digit options.
  - `Intl.RelativeTimeFormat`: `numeric: 'auto'`/`'always'`, `long`/`short`/
    `narrow` styles, and `format()`/`formatToParts()` across major locales
    (`en`, `zh`, `ja`, `de`, `fr`, `es`, `ko`).
  - `Intl.Segmenter`: UAX #29 grapheme (regional-indicator flag pairs, ZWJ emoji
    sequences, skin tones, keycaps, Hangul, Indic, CRLF), word (`isWordLike`,
    with UAX #29 per-ideograph Han word breaks rather than a multi-MB CJK word
    dictionary), and sentence granularities, plus `Segments.prototype.containing()`.
  - `Intl.ListFormat`: `conjunction`/`disjunction`/`unit` types, `long`/`short`/
    `narrow` styles, and `format()`/`formatToParts()` across major locales
    (`en`, `en-GB`, `zh`, `zh-TW`, `ja`, `de`, `fr`, `es`, `ko`, `pt`, `it`,
    `ru`).
- `Intl.Collator` implements DUCET/UCA-aligned collation weights (`usage`,
  `sensitivity`, `numeric`, `ignorePunctuation`, `caseFirst`) for English/Latin
  and general Unicode without non-English ICU locale tailorings; remaining
  `Intl` constructors (`Locale`, `DurationFormat`) are deterministic English
  approximations with Node's call/`new` rules and basic APIs rather than
  data-backed ICU output.
- `Intl.supportedValuesOf` supports all six ECMA-402 keys (`calendar`,
  `collation`, `currency`, `numberingSystem`, `timeZone`, `unit`) in
  `crates/node/intl/src/intl_fallback.js`, returning the exact sorted arrays
  matching Node 26.13.1 (18 calendars, 12 collations, 162 active ISO 4217
  currencies, 78 numbering systems, 418 canonical IANA location zones, and 45
  ECMA-402 sanctioned single units). `Intl.DateTimeFormat`,
  `Intl.NumberFormat`, and `Intl.Collator` accept and validate these option
  values (and reflect them in `resolvedOptions()`), while calendar/numbering
  system output stays Gregorian/Latin (`gregory`/`latn`), unbundled locales fall
  back to `"en-US"`, and collation uses DUCET/UCA-aligned weights without
  non-English ICU tailorings.

## Globals

- `URLPattern` (global and `node:url`) implements the WHATWG URL Pattern API
  (`test()`, `exec()`, `hasRegExpGroups`, component properties, and
  `ignoreCase`) in `crates/node/url/src/url_pattern.js`.
- `EventSource` is implemented over native Rust `fetch`
  (`crates/node/fetch/src/event_source.js`) and follows Node's flag gate: it is
  hidden by default and exposed when `--experimental-eventsource` is enabled in
  `NODE_OPTIONS` or `process.execArgv`
  (`crates/node/fetch/src/fetch_globals.js`).
- `navigator` exposes Node 26's `userAgent`, `platform`, `language`,
  `languages`, `hardwareConcurrency` and the Web Locks API (`navigator.locks`,
  per-isolate); the default language follows POSIX `LC_ALL`/`LC_MESSAGES`/`LANG`
  without ICU locale aliases (`crates/thinpack-rt/src/bootstrap/startup.js`,
  `crates/thinpack-rt/src/bootstrap/locks.js`).
- `fetch`, `Headers`, `Request`, `Response`, and `FormData` are backed by
  `crates/node/fetch` (`thinpack-node-fetch`): a native Rust pooled async
  HTTP/1.1 + `tokio-rustls` client (native root certs + `NODE_EXTRA_CA_CERTS`,
  keep-alive pool with stale-connection retry, strict CRLF `httparse` head
  parsing, chunked/`Content-Length`/EOF framing, streaming request upload and
  response reads, stacked `gzip`/`deflate`/`deflate-raw`/`br` decompression,
  redirect loop with cross-origin credential stripping, env proxy support,
  `AbortSignal` cancellation, and optional lazy `node:http2` fallback) behind a
  thin WHATWG Fetch JS veneer (`crates/node/fetch/src/client.rs`,
  `decompress.rs`, `fetch.js`). It does not require `node:http`, `node:net`,
  `node:tls`, `node:zlib`, `async_hooks`, or `diagnostics_channel`.
- `WebSocket` is split into its own `[modules.websocket]` capability and
  implemented as a self-contained RFC 6455 + WHATWG client over `node:net`,
  `node:tls`, and `node:crypto` (with optional `permessage-deflate` via
  `node:zlib` when linked) (`crates/node/builtins/src/websocket/websocket.js`).
  `MessageEvent`, `CloseEvent`, `ErrorEvent`, and `reportError` come from the
  shared event globals (`crates/thinpack-rt/src/bootstrap/event_globals.js`).
- `structuredClone` (and worker/`v8` `serialize`/`deserialize`) supports
  built-in `Error` subclasses (`Error`, `EvalError`, `RangeError`,
  `ReferenceError`, `SyntaxError`, `TypeError`, `URIError`, `AggregateError`)
  and `DOMException` (preserving `name`, `message`, `stack`, `cause`, `errors`,
  and cyclic references), transferable `ArrayBuffer`s, and in-process
  `SharedArrayBuffer`s; cross-process `SharedArrayBuffer`, `WebAssembly.Module`
  transfer, and host objects without caller `deserializers` remain unsupported
  (`crates/thinpack-engine/src/rquickjs/structured_clone.rs`,
  `crates/thinpack-engine/src/rquickjs/core_facade.js`).
- `Blob` parts are read through a JS reader. Memory parts answer synchronously
  and File parts use async fs reads; `setWakeup` stores and validates Node's
  callback, but pulls are delivered through the JS callback path rather than a
  native data queue (`crates/node/builtins/src/buffer/binding_blob.js`).

## TypeScript

- **Strip-only TypeScript (not a full TypeScript compiler).** Both
  `thinpack run` and `thinpack pack` support Node.js-style strip-only
  TypeScript for `.ts`, `.mts`, and `.cts` modules via OXC
  (`crates/thinpack-ts-strip`, `crates/thinpack-analyze/src/typescript.rs`,
  `crates/thinpack-loader/src/esm.rs`), erasing type annotations in place while
  preserving line numbers. `thinpack pack` strips `.ts`/`.mts`/`.cts` modules
  into JavaScript at pack time before writing the payload, so packed
  executables do not need the `ts_strip` runtime capability unless user code
  calls `node:module.stripTypeScriptTypes` or dynamically loads unstripped host
  `.ts` files.
- Matching Node.js strip-only semantics, only erasable TypeScript syntax is
  accepted:
  - Transform-only constructs (`enum`, runtime `namespace`, constructor
    parameter properties, legacy decorators) and `.tsx`/`.jsx` files are
    rejected with actionable diagnostics.
  - Imports must use explicit on-disk `.ts`/`.mts`/`.cts` extensions:
    `tsconfig.json` `paths`/`baseUrl`, `NodeNext` `.js` → `.ts` extension
    remapping, and extensionless `.ts` imports are not resolved.
  - TypeScript files under `node_modules` are refused
    (`ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING`).
  - For projects relying on any of the above, pre-compile to JavaScript with
    `tsc`, `esbuild`, or `tsdown` and pack the emitted JavaScript entry point.
- `.d.ts` declaration files are treated as plain payload data when referenced
  or included, not parsed as modules. `node:module.stripTypeScriptTypes` is
  available when the optional `ts_strip` capability is linked (static reference,
  `thinpack run` / `--full`, or `--with ts_strip`).

## TLS

- TLS works over byte-mode `Duplex` transports for clients and servers
  (`tls.connect({ socket })`, `new tls.TLSSocket(duplex)` and
  `new tls.TLSSocket(duplex, { isServer: true })`), including HTTP/2 CONNECT
  streams. Generic transports must be byte-mode `Duplex` objects.
- Unix TLS servers/clients accept Unix-domain socket paths (`listen(path)`,
  `listen({ path })`, `tls.connect({ path })`), and HTTP/2 servers and
  `http2.connect` support cleartext `http://`, TLS ALPN (`h2`) `https://`, and
  Unix sockets through `net.connect(path)` or `tls.connect({ path })`. Windows
  named-pipe listeners and non-socket descriptors still fail loudly with
  `ERR_NOT_IMPLEMENTED` (`crates/node/tls/src/ops/socket.rs`,
  `crates/node/http2/src/http2.js`, `crates/node/http2/src/ops/server.rs`).
- Peer certificates expose Node's legacy certificate shape, including
  subject/issuer attributes, SANs, key fields, fingerprints, raw DER and
  issuer chain links. `tls.getCACertificates(type)` accepts
  `default`/`system`/`bundled`/`extra` and `tls.rootCertificates` is exported;
  `extra` reads `NODE_EXTRA_CA_CERTS`, while `default`/`system`/`bundled` share
  the runtime's native root store instead of shipping a separate bundled Mozilla
  root set. Custom `checkServerIdentity` callbacks receive
  `(servername, peerCertificate)`; rustls validates the chain and the custom
  hook owns hostname matching (`crates/node/tls/src/ops/config.rs`,
  `crates/node/tls/src/tls.js`).
- `getSession()` returns the synthetic session buffer scheme Deno uses on
  rustls, since rustls owns resumption state internally and does not expose an
  OpenSSL-style `SSL_SESSION`. `getProtocol()`/`getCipher()` report negotiated
  values, `isSessionReused()` reflects rustls's handshake kind, and
  `options.session`/`setSession()` store the synthetic buffer.

## Streams and codecs

- Incremental `Cipheriv`/`Decipheriv` (CBC/CTR/GCM) and streaming
  `zlib`/Brotli/zstd transforms are implemented with chunking, backpressure,
  and distinct `flush` / `finishFlush` modes (note that `flate2` maps `Z_BLOCK`
  compression flushes to sync flushes)
  (`crates/node/crypto/src/crypto.js`, `crates/node/zlib/src/zlib.js`,
  `crates/node/zlib/src/ops.rs`).

## Crypto

- Key material is handled by RustCrypto key crates, not OpenSSL.
  `generateKeyPair`/`generateKeyPairSync`, `createPrivateKey`/`createPublicKey`,
  `KeyObject.export`, JWK import/export, `diffieHellman`, and WebCrypto
  (`crypto.subtle` / `webcrypto.subtle`) support RSA/RSA-PSS, EC
  (P-256/P-384/P-521/secp256k1, named or explicit parameters), Ed25519
  (signing/verification) and X25519 (`deriveBits`/`deriveKey`); DSA, DH, Ed448
  and X448 throw `ERR_CRYPTO_OPERATION_FAILED`, and post-quantum key types are
  unsupported (`crates/node/crypto/src/crypto.js`, `ops/keys.rs`).
- Selecting a DSA divisor length during generation throws `ERR_NOT_IMPLEMENTED`.
  RSA-PSS key generation supports `hashAlgorithm`, `mgf1HashAlgorithm` and
  `saltLength`, encoding RFC 8017 `id-RSASSA-PSS` parameters in PKCS#8/SPKI and
  enforcing imported/generated parameter restrictions during signing and
  verification.
- EC key generation supports P-256, P-384, P-521 and secp256k1 (P-192 and P-224
  throw `ERR_CRYPTO_INVALID_CURVE`; other curves fail loudly). PKCS#8 encryption
  and OpenSSL `DEK-Info` PKCS#1/SEC1 PEM encryption support AES-CBC
  (`aes-128-cbc`, `aes-192-cbc`, `aes-256-cbc`); other legacy PEM ciphers fail
  with `ERR_CRYPTO_UNKNOWN_CIPHER`
  (`crates/node/crypto/src/ops/keys.rs`, `keypair.js`, `ec.rs`, `pem.rs`).
- `createHash`/`createHmac` support MD5, SHA-1, SHA-224/256/384/512 and
  BLAKE2b-512/BLAKE2s-256 (with dashed and case-insensitive aliases). Other
  OpenSSL digests such as SHA-3, SHAKE, RIPEMD-160 and SM3 are not
  listed by `getHashes()` or accepted by `createHash`/`oaepHash`
  (`crates/node/crypto/src/ops/hash.rs`).
- `privateEncrypt`/`publicDecrypt` and `publicEncrypt`/`privateDecrypt`
  support PKCS#1 v1.5, OAEP (with `oaepHash`, `mgf1Hash` and `oaepLabel`) and
  `RSA_NO_PADDING`, using the same key formats and `KeyObject` inputs as the
  rest of the crypto key layer (`crates/node/crypto/src/ops/rsa_cipher.rs`).
- `X509Certificate` exposes Node's certificate properties (`subject`, `issuer`,
  `validFrom`/`validTo`, `validFromDate`/`validToDate`, `serialNumber`,
  `fingerprint*`, `publicKey`, `raw`, `ca`, `subjectAltName`, `infoAccess`,
  `keyUsage`, `signatureAlgorithm*`, `toString`/`toJSON`), `toLegacyObject`,
  `checkHost`/`checkEmail`/`checkIP`, `checkIssued`, `checkPrivateKey` and
  `verify`, parsing PEM or DER through a shared `thinpack-node-x509` crate used
  by TLS as well. DSA/Ed448 public keys and uncommon ECDSA hash/curve
  combinations (such as P-256/P-384 with SHA-1) are not verified
  (`crates/node/x509/src/lib.rs`, `crates/node/crypto/src/ops/x509.rs`).

## File system

- `readdir` returns entries sorted by byte order rather than the host directory
  order Node reports; this is deterministic but observable
  (`crates/node/fs/src/ops/path.rs`).
- The VFS mount `/__thinpack__` is read-only: `fs` reads it while writes return
  `EROFS`; anything outside `/__thinpack__` goes to the host file system,
  including modules the app computes at run time. Packed symbolic links (such as
  pnpm/monorepo workspace links) are preserved as virtual symlink records in
  `/__thinpack__` and exposed through `node:fs` `lstat`, `readlink`, `realpath`,
  `stat`, and `readdir(..., { withFileTypes: true })` (`isSymbolicLink()`) with
  consistent virtual `ino` values (`crates/thinpack-vfs/src/lib.rs`,
  `crates/node/fs/src/virtual_mount.rs`).

## Native addons

- Node-API addons (`.node`) load from a host path or from the packed payload.
  Packing inspects a `.node` file's ELF/Mach-O/PE symbols before carrying it as
  data: a required legacy V8/NAN addon fails the pack with a path-specific
  diagnostic, while optional/guarded legacy references warn and are omitted from
  the payload so loading one throws a catchable module error and the package can
  use its fallback. At run time the loader extracts
  `.node` bytes to a private temporary file and calls the addon's registration
  entry (`napi_register_module_v1` or the legacy `napi_module_register`
  constructor flow) while the runtime's exported `napi_*` and `node_api_*`
  entry points bridge calls onto QuickJS
  (`crates/thinpack-analyze/src/native_addon.rs`,
  `crates/thinpack-napi/src`). The bridge covers
  the common Node-API families: scalar, property, class, class-wrap, callback,
  reference, promise, async-work, error and cleanup APIs; last-error info;
  buffers, typed arrays, `ArrayBuffer`, data views and external array buffers;
  external values, type tags and finalizers; threadsafe functions; escapable
  handle scopes; dates, BigInt, symbols, UTF-16 strings and property-name
  enumeration; instance data, external-memory accounting, async contexts,
  callback scopes, `napi_make_callback`, async cleanup hooks and the
  `node_api_*` additions.
- Real Linux runtime checks cover `better-sqlite3` 13.2.0 (BigInt,
  `Uint8Array`, type tags, finalizers), the `@swc/core` 1.16.32 carrier,
  `unrs-resolver` 1.13.0 and prebuilt addons using either registration path,
  including `usb` prebuilds discovered through node-gyp-build. Packing selects
  the compatible `build/Release`/`build/Debug` addon or the winning
  `prebuilds/<platform>-<arch>` tag for the pack target, so cross-target packs
  carry the addon the target runtime selects rather than every platform binary.
- Still unsupported at runtime: legacy V8/NAN addons (required ones are
  rejected at pack time; guarded ones are omitted from the payload and fail
  with a catchable module-load error if loaded), custom native-loading paths
  outside `node-gyp-build` and `node-pre-gyp` layouts (include them with
  `--include` or `--asset`), automatic native-library
  discovery, `napi_get_uv_event_loop` (there is no libuv loop to return), and
  shared ArrayBuffer N-API helpers (`node_api_post_finalizer`,
  `node_api_create_object_with_properties` and `node_api_set_prototype` are
  implemented). Explicit `--include` entries are required and follow
  the same pack-time rejection; explicit `--asset` entries are not
  symbol-inspected. A missing imported symbol fails the shared-library load
  loudly instead of returning a stub.
- Node-API support is capability-gated behind `[modules.napi]`
  (`crates/node/builtins/src/napi/mod.rs`, `crates/thinpack-napi`): unless `.node`
  files, `process.dlopen`, dynamic addon loader packages (`node-gyp-build`,
  `node-pre-gyp`, `@mapbox/node-pre-gyp`, `bindings`, `require-addon`,
  `prebuild-install`), or `--with napi` select `napi`, **zero** dynamic `napi_*`
  / `node_api_*` symbols are exported by the packed executable. When `napi` is
  selected, `thinpack-link` passes the canonical symbol list from
  `crates/thinpack-napi/napi-symbols.txt`: Linux GNU ELF passes
  `--export-dynamic-symbol`, macOS passes `-exported_symbol`, and Windows GNU PE
  passes COFF `/export`; link-kit builders and `xtask napi-exports` validate the
  exports. Static musl executables cannot `dlopen` shared libraries, so Node-API
  addons are unsupported on that distribution. Linux runtime loading is
  exercised locally; macOS and Windows export configuration is build-validated,
  while native addon execution on those platforms still requires platform
  verification.
- Node-API async contexts and callback scopes are tracked for API validation
  but are not wired to `async_hooks`, and `napi_fatal_exception` surfaces as a
  pending exception on the next callback instead of Node's fatal-exception
  teardown.

## Modules and module resolution

- Module resolution canonicalizes symbolic links by default (matching Node.js
  without `--preserve-symlinks`), so pnpm and monorepo symlinked packages
  resolve to their canonical paths, share a single module cache entry, and
  resolve sibling/peer dependencies from their real location
  (`crates/thinpack-resolve/src/lib.rs`). Canonical targets reached outside the
  project root are mounted under `/__thinpack__/.thinpack-external/...`, while
  symbolic links are preserved as VFS symlink records in the payload
  (`crates/thinpack-analyze/src/payload.rs`, `crates/thinpack-vfs/src/lib.rs`).
  Node's `--preserve-symlinks` / `--preserve-symlinks-main` CLI flags are not
  implemented.
- Runtime `require` hooks and custom module-path injection are unsupported. The
  analyzer and loader use Node's standard resolution over the project tree and
  payload; mutations to `Module._resolveFilename`, `Module.wrap`, or
  `module.paths` are not replayed. Packages that inject extra lookup paths
  (such as `requizzle`'s `requirePaths` in JSDoc 4.0.5) fail to pack or run; use
  a build that relies on standard module resolution.
- The analyzer does not execute ESM loader hooks. It determines formats from
  the file extension, package scope and syntax on disk, so a hook cannot add a
  module to the payload; include the hook file with `pack --include`. At
  runtime, `module.register` hooks run in their own loader isolate, while
  `module.registerHooks` stays synchronous on the app's isolate and `require()`
  does not use asynchronous hooks.
- `/__thinpack__/**` comes from the payload and is read-only; modules under it
  are the bundled ones. Anything outside `/__thinpack__` is read from the host
  file system, just as under Node.
- Legacy `pkg`/`@yao-pkg/pkg` `package.json` `pkg.assets` globs are expanded
  relative to the declaring package root; other legacy `pkg` fields
  (`pkg.scripts`, targets, etc.) are not interpreted. Assets are also packed
  when static analysis can trace their paths (including `||`/`??` fallbacks
  rooted at `__dirname`) or when passed explicitly with `--include`/`--asset`.
- Cross-target packing (`thinpack pack --target <triple|alias>`) uses target kit
  data with the host linker (`host/bin/lld`), accepting canonical triples or
  short aliases (`linux-x64`, `darwin-arm64`, `windows-x64`, etc.) and
  automatically downloading missing standalone link kits into the cache unless
  `--offline`/`THINPACK_OFFLINE=1` or an explicit `--link-kit <dir>` is passed;
  native musl distributions ship only `host/bin/ld` and cannot cross-pack.
  `run`/`warm-cache` are host-only, and target-specific `.node` addons and
  optional dependencies must already be installed for the target in
  `node_modules`; the analyzer filters optional packages by target
  `os`/`cpu`/`libc` fields in `package.json`.
- Built-in `require('...')` calls inside browserify-style module table wrappers
  are followed only when the wrapper keeps its local `require` parameter and
  the inline dependency map marks the literal as `undefined`. Minified wrappers
  with renamed parameters or computed specifiers still need `--with` or
  `--include`.
- Source Maps v3 are supported for both host and packed (including default
  `--precompile`) CommonJS and ES modules via inline base64 data URLs and
  external `.map` files, exposing `module.SourceMap` (`findEntry`/`findOrigin`),
  `module.findSourceMap`, `module.setSourceMapsSupport` / `getSourceMapsSupport`,
  `process.setSourceMapsEnabled`, and `sourcesContent` uncaught-error snippets
  (`crates/thinpack-loader/src/module.js`,
  `crates/node/builtins/src/module/module.js`).
- Unsettled top-level `await` in a main ES module prints
  `Warning: Detected unsettled top-level await at <specifier>` to stderr and
  exits with code `13` (unless `process.exitCode` or `process.exit()` was set),
  matching Node.js (`crates/thinpack-rt/src/runtime.rs`).
- The private `_http_common` builtin ships with `http` as a compatibility subset
  exposing only `_checkIsHttpToken` and `_checkInvalidHeaderChar`; the other
  private `_http_*`/`_tls_*` builtins remain unsupported
  (`crates/node/builtins/src/http/http_common.js`).

## Networking

- `http.setGlobalProxyFromEnv` and `NODE_USE_ENV_PROXY=1` / `--use-env-proxy`
  route HTTP and HTTPS client requests through `HTTP_PROXY`/`HTTPS_PROXY`
  (including HTTPS `CONNECT` tunneling and `NO_PROXY` matching). `node:http`'s
  lazy `WebSocket` export is available only when the `websocket` capability
  (`[modules.websocket]`) is packed; `CloseEvent`, `MessageEvent`,
  `websocketMask` and `websocketUnmask` are always available
  (`crates/node/builtins/src/http/http.js`, `crates/node/builtins/src/https/https.js`).
- `dgram` implements the asynchronous and synchronous socket APIs, `bind({ fd })`
  on Unix, block lists and the `udp.socket` diagnostics channel. Bound UDP
  handles are not shared between `cluster` workers (matching the cluster
  handle-passing gap), and `bind({ fd })` reports `ENOTSUP` on Windows while
  socket handles are unsupported there (`crates/node/dgram/src/dgram.js`,
  `crates/node/dgram/src/ops/mod.rs`).

## Process and platform

- `process.versions` is lazily materialized and strictly capability-gated so
  absent subsystems are genuinely omitted from `Object.keys`, `in`,
  `Object.hasOwn`, spread, and `process.report.getReport().header.componentVersions`
  (`crates/node/process/src/process.js`):
  - Always present (3 identity markers): `node` (`26.13.1`), `thinpack`
    (current Thinpack release version), `modules` (`147`).
  - Capability-gated (14 fields — present only when the matching capability is
    linked): `amaro` (`ts_strip`), `ares` (`dns`), `brotli` / `zlib` / `zstd`
    (`zlib`), `libffi` (`ffi`), `llhttp` (`http` compatibility marker),
    `napi` (`napi`), `ncrypto` / `openssl` (`crypto`), `nghttp2` (`http2`),
    `sqlite` (`sqlite`), `undici` (`fetch` compatibility marker), `v8` (`v8`).
  - Omitted absent or Node-internal subsystems (15): `uv` (Thinpack uses Tokio,
    not libuv; `process.features.uv` is `false`), `icu`, `cldr`, `tz`,
    `unicode`, `uvwasi`, `nghttp3`, `ngtcp2`, `acorn`, `ada`, `lief`, `merve`,
    `nbytes`, `simdjson`, `simdutf`.
- `process.execPath` (and `process.argv[0]`) resolves via
  `std::env::current_exe()` (falling back to raw OS `argv[0]` only on error),
  while `process.argv0` preserves the original raw OS `argv[0]`
  (`crates/node/process/src/ops/mod.rs`, `crates/node/process/src/process.js`).
- `process.nextTick` drains on a dedicated engine-hooked queue strictly ahead of
  Promise microtasks (`queueMicrotask` / `.then`), drains the full pending
  microtask checkpoint atomically before re-checking `nextTick` (matching
  Node.js CJS and ESM ordering), preserves `AsyncLocalStorage` / `async_hooks`
  `TickObject` context across ticks, and re-arms remaining ticks if a callback
  throws (`crates/node/process/src/process.js`,
  `crates/thinpack-engine/src/rquickjs/mod.rs`). `AsyncLocalStorage` propagates
  across `async`/`await`, promises, timers, immediates, and `nextTick` via
  QuickJS promise hooks and a lazy spec-preserving `Promise` wrapper installed
  only when `AsyncLocalStorage` is enabled
  (`crates/thinpack-node-internals/src/async_hooks.js`,
  `crates/thinpack-engine/src/rquickjs/core/promise_hooks.rs`).
- `util.parseEnv` parses `.env` text matching Node.js semantics
  (`crates/thinpack-node-internals/src/binding_util.js`), and
  `process.loadEnvFile([path])` loads `.env` files into `process.env` without
  overwriting existing variables (`crates/node/process/src/process.js`).
- `process.features` is lazily materialized and capability-gated: `tls`,
  `tls_alpn`, and `tls_sni` reflect whether `node:tls` is linked, `typescript`
  reports `"strip"` when `ts_strip` is linked (otherwise `false`),
  `require_module` is `true`, and `uv` is `false`. `process.getBuiltinModule(id)`
  resolves linked public builtins, enforces `node:`-prefixed-only builtins
  (`sea`, `sqlite`, `test`, `test/reporters`, `ffi`), hides internal
  `node:thinpack/*` modules, and returns `undefined` for missing/unknown IDs
  without throwing (`crates/node/process/src/process.js`,
  `crates/thinpack-loader/src/ops.rs`).
- `process.stdout` / `process.stderr` and `process.stdin` lazily link
  `stream.Writable.prototype` and `stream.Readable.prototype` when `node:stream`
  loads, honor Buffer encodings (`utf8`, `hex`, `base64`, `base64url`, `latin1`,
  `ascii`, `utf16le`) without requiring the legacy `encoding` capability, and
  emit Node `EPIPE` `ErrnoException` events (terminating promptly when
  unhandled in Unix pipelines such as `cli | head`)
  (`crates/node/process/src/process.js`, `crates/thinpack-core/src/io.rs`).
- `process.report` implements `getReport()`, `writeReport()` and the
  `directory`, `filename`, `compact`, `excludeNetwork`, `excludeEnv`, `signal`,
  `reportOnFatalError`, `reportOnSignal` and `reportOnUncaughtException`
  properties. Reports summarize the QuickJS runtime: `javascriptHeap` uses a
  single synthetic `quickjs` heap space, `nativeStack`, `libuv` and `workers`
  stay empty, `sharedObjects` is populated from `/proc/self/maps` on Linux,
  `glibcVersionRuntime` is reported on glibc targets and
  `glibcVersionCompiler` is omitted. `reportOnUncaughtException` writes a report
  automatically on fatal uncaught exceptions, and `reportOnSignal` writes on the
  configured signal where process signal delivery exists; `reportOnFatalError`
  is not wired (`crates/node/process/src/process.js`,
  `crates/node/process/src/ops/report.rs`).
- `process.binding()` exposes Node's legacy compatibility surface only for
  `natives`, `constants` and the minimal `tty_wrap` handle (`TTY`, `isTTY`,
  and the terminal-mode constants used by `tty`/`readline-sync`); other native
  binding names are not emulated and throw `No such module: <name>`
  (`crates/node/process/src/process.js`).
- Unix `process` signal listeners (`process.on('SIGTERM', …)` and other
  catchable signals) install a self-pipe handler and receive Node's
  `(signal, number)` event arguments. On Windows, a console control handler
  (`SetConsoleCtrlHandler`) delivers `SIGINT` (`CTRL_C_EVENT`), `SIGBREAK`
  (`CTRL_BREAK_EVENT`) and `SIGHUP` (`CTRL_CLOSE_EVENT`); other signals remain
  plain event handlers (`crates/node/process/src/ops/signals.rs`).
- `process.memoryUsage()` reports `rss`, QuickJS heap totals/used bytes,
  `external` (QuickJS binary-object bytes plus tracked non-shared ArrayBuffer
  storage) and `arrayBuffers` (tracked ArrayBuffer and SharedArrayBuffer
  storage). QuickJS folds ArrayBuffer backing stores into `heapUsed`; the
  engine tracks buffers created through the realm's ArrayBuffer, typed-array
  and SharedArrayBuffer constructors for the separate fields. On Unix platforms
  other than Linux and macOS, `rss` is the high-water mark from `getrusage`
  (`crates/thinpack-engine/src/rquickjs/bootstrap.js`,
  `crates/node/process/src/process.js`).
- `v8.getHeapStatistics()` returns real usage where the engine reports it.
  `heap_size_limit` is the configured QuickJS memory limit when set, otherwise
  the machine's total memory because the QuickJS heap has no fixed ceiling;
  `total_available_size` is that limit minus `used_heap_size`.
  `v8.getHeapSnapshot()` returns a minimal valid V8 heap-snapshot stream with
  the QuickJS heap reported as one synthetic root, not V8's object graph
  (`crates/node/builtins/src/v8/v8.js`).
- `domain` carries the active domain through timers, promises and
  `EventEmitter` instances (intercepting unhandled `'error'` events on
  domain-bound emitters); `uncaughtExceptionCaptureCallback` integration is
  still absent (`crates/node/builtins/src/domain/domain.js`,
  `crates/node/builtins/src/events/node-events.js`).
- `async_hooks` `destroy` hooks drain on a deferred unrefed immediate turn,
  matching Node's queued destroy behavior without keeping the process alive on
  its own (`crates/thinpack-node-internals/src/async_hooks.js`).

## Child processes

- `child_process.spawn` accepts `'pipe'`, `'inherit'`, `'ignore'`,
  `null`/`undefined`, a numeric parent descriptor in a standard slot, a stream
  object with integer `fd`, and one `'ipc'` entry in any slot; `'overlapped'` is
  treated as `'pipe'`. On Unix, slots beyond stderr also support `'pipe'`,
  `'inherit'` and explicit descriptors: extra pipes are bidirectional
  Unix-domain streams in `child.stdio[slot]`, and `spawnSync` captures extra
  piped output in `result.output[slot]`. On Windows, extra slots may only be
  ignored/omitted or the single IPC slot; extra pipes, descriptors and
  inheritance throw `ERR_NOT_IMPLEMENTED`
  (`crates/node/child-process/src/child_process.js`,
  `crates/thinpack-child/src/spawn.rs`).
- The Unix IPC channel uses Node's newline-delimited JSON, so packed and native
  Node peers can interoperate. `serialization: 'advanced'` uses Node's 4-byte
  big-endian length-prefixed framing with the QuickJS-backed structured
  serializer, so it is only interoperable between Thinpack processes. Handle
  passing is unsupported (`ERR_INVALID_HANDLE_TYPE`), and explicit descriptor
  slots are Unix-only. On Windows the channel is loopback TCP rather than an
  inherited handle, so it connects packed processes but not a native Node peer
  (`crates/thinpack-child/src/channel.js`, `channel.rs`).
- `child_process.fork` supports JSON and `serialization: 'advanced'` IPC,
  inherited/`silent` pipes, explicit stdio `fd` objects, extra Unix stdio slots,
  `cwd`, `env`, `argv0` and `execArgv`. A forked packed child runs the resolved
  module path in the same executable (payload or host paths, CommonJS or ESM)
  with Node's `process.argv` shape and removes internal environment variables
  before user code. `options.execArgv` is exposed in `process.execArgv` but
  runtime flags are not interpreted
  (`crates/node/child-process/src/child_process.js`,
  `crates/thinpack-rt/src/self_exec.rs`, `crates/thinpack-rt/src/dotenv.rs`).
- A packed executable file referenced directly as the command by `spawn`,
  `spawnSync`, `execFile` or `execFileSync` (an absolute `/__thinpack__/...`
  path) is staged once to a private temporary tree with owner execute permission
  and then spawned from there, so binaries shipped in the payload such as
  `node-jq`'s `jq` or platform-specific CLI binaries work. Existing payload file
  arguments passed to that staged executable are materialized under the same
  temporary root at their payload-relative paths (`<temp>/__thinpack__/...`)
  too, since native children cannot read the virtual `/__thinpack__` tree. Along
  with each argument, existing ancestor `package.json` manifests from its parent
  directory up through `/__thinpack__` are staged at the corresponding temporary
  paths so package-root lookups see the same metadata; flags, host paths, and
  non-file arguments keep their spelling. Other relative payload files not
  passed as arguments and not ancestor manifests are not materialized, so a
  staged script that reads them by relative path does not find them. On Windows,
  `\__thinpack__\...` and drive-rooted `X:\__thinpack__\...` spellings are
  normalized to `/__thinpack__/...`, and staged files keep the payload filename
  and extension (such as `.exe`). Native binaries keep the payload path as
  `argv[0]` on Unix; script interpreters see the staged path. Payload mode bits
  are not preserved: ordinary virtual regular files report `0644`, while bundled
  executables detected by magic header (`#!`, ELF, or Mach-O) report `0755` so
  launchers that probe `stat` mode skip `chmod` on `/__thinpack__`, while
  `chmod` on payload paths still fails with `EROFS`. Shell command lines (`options.shell`, `exec` and
  `execSync`) are not rewritten and still resolve `/__thinpack__` on the host
  (`crates/thinpack-child/src/payload.rs`).
- Packed executables are isolated from host `NODE_OPTIONS` and external script
  hijacking:
  - Direct external invocations treat every OS argument as an application
    argument — even if `argv[1]` names a `/__thinpack__/...` payload file or a
    host JavaScript file, it is passed verbatim to the packed entry module and
    never dispatched as an alternate script (`crates/thinpack-rt/src/self_exec.rs`).
  - Standalone packed executables ignore host `NODE_OPTIONS` for runtime startup
    and `--env-file` / `--env-file-if-exists` loading (matching Node.js SEA
    isolation), including across self-spawned children
    (`crates/thinpack-rt/src/dotenv.rs`, `crates/thinpack-rt/src/runtime.rs`).
  - Internal self-spawns marked by `child_process` (`child_process.spawn`,
    `spawnSync`, `execFile*` targeting `process.execPath`, including commander
    external subcommand launchers) support Node's file-as-script dispatch (for
    both `/__thinpack__/...` and host scripts, including `-- script.js` and
    extensionless `.js`/`.json`/`.node` resolution) and safe runtime flags:
    `-v`/`--version`, `-e`/`--eval`, `-p`/`--print`, `--input-type`, and
    `--env-file`/`--env-file-if-exists` (`child_process.fork` `execArgv` also
    loads `--env-file`/`--env-file-if-exists`). Preload options such as
    `--require`, `--import`, `--loader`, or `--experimental-loader` are not
    interpreted; one self-exec generation carrying them is allowed, while a
    nested self-re-exec chain fails before the app runs
    (`crates/node/child-process/src/child_process.js`,
    `crates/thinpack-rt/src/self_exec.rs`, `crates/thinpack-rt/src/runtime.rs`).

## Worker threads

- Workers in a packed executable see the `/__thinpack__` virtual file system,
  but a relative worker filename resolves against the host working directory, as
  it does when unpacked; load payload files by absolute `/__thinpack__/...` path
  or file URL, which stay in the payload's path space on every platform
  (`crates/node/worker-threads/src/worker_threads.js`).
- Eval workers (`new Worker(source, { eval: true })`) parse ES modules when
  `type: 'module'` is given or when ESM syntax is detected automatically (when
  `type` is omitted); pass `{ eval: true, type: 'commonjs' }` to force CommonJS
  (`crates/node/worker-threads/src/worker_threads.js`,
  `crates/thinpack-rt/src/esm_detect.rs`).
- `BroadcastChannel` is available from `node:worker_threads` and as a global
  when the `worker_threads` capability is selected. Messages cross worker
  isolates through the worker message queue and structured clone, so payloads
  follow the engine's structured-clone limits
  (`crates/node/worker-threads/src/worker_threads.js`,
  `crates/thinpack-core/src/worker.rs`).

## Inspector

- `inspector` and `inspector/promises` expose `Session`, but `connect`/`post`
  throw or reject with `ERR_NOT_IMPLEMENTED`; there is no inspector protocol
  implementation (`crates/node/builtins/src/inspector/inspector.js`).

## REPL

- `repl.start()` runs an interactive readline loop that evaluates input in a
  `vm` context (or the global object with `useGlobal: true`) and supports the
  default `.break`, `.clear`, `.exit`, `.help`, `.save` and `.load` commands,
  custom `defineCommand` commands, multiline recoverable input, top-level
  `await`, `setupHistory` persistence, default JS/command tab completion,
  `prompt`, `input`/`output`, `writer`, `ignoreUndefined`, `replMode` and custom
  `eval` callbacks (`crates/node/builtins/src/repl/repl.js`).
- Editor mode, terminal-mode readline tab completion, error stack filtering and
  syntax highlighting are not implemented.

## Test runner

- `node:test` supports registration (`test`/`it`/`describe`/`suite` with
  `skip`/`todo`/`only`/`expectFailure`), hooks, nested subtests, mock trackers
  (`fn`/`method`/`getter`/`setter`/`property`/`timers`), test-context `assert`
  (including mock matchers and snapshots), `plan`, `waitFor`, `setTimeout`, suite
  and test `timeout`/`concurrency`, `testNamePatterns`/`testSkipPatterns`,
  `globalSetupPath` (`globalSetup`/`globalTeardown`), TAP output and
  `process.exitCode`. `run()` returns a `TestsStream` with structured events;
  `node:test/reporters` provides `tap`, `spec`, `dot` and `junit`, selectable
  with `--test-reporter`/`NODE_OPTIONS` or the `run({ reporter })` option
  (`crates/node/builtins/src/test/node-test-runner.js`,
  `node-test-reporters.js`, `node-test-mock.js`, `node-test-snapshot.js`).
- The `--test` CLI, per-file child-process isolation, watch mode, coverage
  thresholds, rerun failures and the `lcov`/`v8-serializer` reporters are not
  implemented. `run()` executes files in the current process and caches ES
  module imports, so loading the same ESM file twice in one process does not
  re-run its top-level registrations.
- `t.assert.ok` omits the source-expression line because QuickJS error stacks do
  not carry source text and `node:thinpack/internal/errors/error_source`
  returns `undefined`; Deno's fallback message is used instead. Snapshot updates
  follow `--test-update-snapshots` or `run({ updateSnapshots: true })`.

## vm

- `vm.createContext(sandbox)` copies the sandbox's own property descriptors
  into the new realm and synchronizes changes at `runInContext` and
  `compileFunction` boundaries rather than proxying every property access live.
  `vm.createContext()` with no sandbox still returns one realm's global proxy.
  Getters/setters and nested object identity shared across the boundary are
  preserved, but external changes made while a context script is running are
  not observed (`crates/node/vm/src/vm.js`).
- `vm.compileFunction` compiles in `parsingContext`'s realm and implements
  `cachedData`/`produceCachedData` with QuickJS bytecode prefixed by the
  repository bytecode cache hash and validated against compilation inputs; a
  mismatch sets `cachedDataRejected` and recompiles from source.
  `importModuleDynamically` callbacks receive
  `(specifier, referrer, attributes)` and may return a namespace-like object or
  Promise instead of a `vm.Module` (which is not implemented). Without a
  callback, `import()` rejects with
  `ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING`, matching Node.js, while
  `USE_MAIN_CONTEXT_DEFAULT_LOADER` uses the engine loader. QuickJS reports
  only the compilation filename to the dynamic import hook, so
  `vm.compileFunction` callbacks are keyed by filename; `vm.Script` restores its
  own dynamic-import route on each run and implements `cachedData` /
  `produceCachedData` / `createCachedData()` with the same QuickJS bytecode
  cache format (`crates/node/vm/src/vm.js`,
  `crates/thinpack-engine/src/rquickjs/core/`).
