# Node compatibility gaps

[English README](../README.md) · [简体中文 README](../README.zh-CN.md) · [Usage and runtime reference](reference.md) · [Benchmarks](benchmarks.md)

This file records observable differences from Node.js and points to the
implementations that account for them.

## Engine

- The runtime uses unmodified QuickJS-NG 0.18 through `rquickjs`. `node:http` and
  undici's client use the pure-JavaScript HTTP/1.1 parser
  (`crates/node/builtins/src/http/llhttp.js`).
- `WebAssembly` is backed by `crates/thinpack-wasm` and a dynamically loaded, unmodified
  upstream WAMR 2.4.6 shared library; no WAMR C code is linked into Thinpack runtime
  templates. `WebAssembly` global references select the `wasm` capability (`--with wasm`
  covers dynamic references). For a packed app with that capability, `thinpack pack`
  embeds the kit's WAMR shared library in the payload and the packed runtime writes it to
  a per-user cache file before `dlopen`; apps that do not select `wasm` do not pay for the
  library. `THINPACK_WAMR_LIB`, a library next to the executable, or the platform loader
  path can still override or supply it. The static musl distribution cannot load a shared
  library, so `pack` rejects apps that use `WebAssembly` there. Without a compatible
  library, WebAssembly operations throw a runtime-unavailable error; the `WebAssembly`
  object and standalone `Memory`/`Global`/`Table` still exist. Upstream WAMR wasm-c-api
  limits remain:
  host-side memory grow remains unsupported (host table grow uses the bundled
  patched WAMR library), imported memories/tables are rejected,
  imported globals are snapshotted, `v128`/`funcref` call/global marshalling is absent,
  compile errors are generic, and no trap stack frames are attached
  (`crates/thinpack-wasm/README.md`).
- Upstream QuickJS resolves function-scope declarations quadratically during parsing;
  a function with 50,000 `const` declarations takes about 5 seconds to compile in a
  debug build (`crates/thinpack-rt/tests/packed.rs` keeps the fixture with a relaxed
  startup limit).
- Upstream QuickJS has `Atomics.wait`/`notify` but no `Atomics.waitAsync`. The runtime
  bootstrap supplies a polling compatibility implementation with Node's result shape
  (`not-equal`/`timed-out`/`{ async: true, value: Promise }`) and unrefed timers; a
  cross-thread wake is observed as a shared-memory value change, so `Atomics.notify`
  without changing the watched value is not observed
  (`crates/thinpack-engine-rquickjs/src/bootstrap.js`).

## TypeScript

- Packing strips `.ts`/`.mts`/`.cts` with Node's strip-only pass, so a packed app never needs a
  TypeScript parser. The accepted syntax is Node's: `enum`, `namespace`, parameter properties,
  `import x = require()`, `export =` and `.tsx` fail at pack time, matching Node without
  `--experimental-transform-types`.
- Type-only imports are erased before dependency analysis, so a module named only by `import type`
  does not have to resolve. Node resolves static specifiers before stripping and can fail there.
- The runtime does not strip TypeScript outside the payload: a packed app that requires a host
  `.ts` file gets `ERR_UNKNOWN_FILE_EXTENSION` instead of a parse error from the engine, unless a
  `require.extensions` handler for that extension is registered (as `ts-node` does).

## Globals

- `fetch`, `Headers`, `Request`, `Response`, `FormData` and `WebSocket` come from
  Node's vendored undici bundle (`crates/node/builtins/src/fetch/vendor/undici.js`).
  A reference to any of these globals selects the `fetch` capability. Undici
  handles the absence of its optional `http2` and `sqlite` dependencies.
  - `EventSource` is exported by that bundle but absent here: Node gates the global behind
    `--experimental-eventsource` and deletes it otherwise, and this runtime has no equivalent
    switch, so the global is never installed.
  - `MessageEvent`, `CloseEvent` and `ErrorEvent` are likewise exported by the bundle and
    exposed by Node by default, but thinpack defines none of them, so `new MessageEvent('x')`
    is a `ReferenceError`.
  - `reportError` throws its argument from a microtask, which reaches the same
    uncaught-exception path; Node first dispatches a cancelable `ErrorEvent` on `globalThis`,
    and that global does not exist here
    (`crates/thinpack-rt/src/bootstrap/report_error.js`).
  - Everything undici builds on is still this runtime's implementation, so the entries below
    for `net`, `tls`, `zlib` and the streams apply to it too.
- `Blob` parts are read through a JS reader (`crates/node/builtins/src/buffer/binding_blob.js`). Node's
  reader is C++ and can answer `STATUS_BLOCK`; these parts are already in memory and always
  answer synchronously, so `setWakeup` accepts Node's callback and never invokes it.
- `EventTarget`, `CustomEvent` and `AbortSignal` share one listener table, so
  `events.getEventListeners()` sees the same listeners and `AbortSignal` dispatches real
  `Event`s. Node's max-listener warning and weak-listener cleanup are not implemented
  (`crates/thinpack-rt/src/bootstrap/event_globals.js`).

## Async hooks

- `destroy` hooks run synchronously where a resource is released:
  `AsyncResource.emitDestroy()` before it returns, and timers/immediates before
  their queued microtasks. Node defers them to a later tick; the runtime has no
  deferred destroy queue (`crates/thinpack-node-internals/src/async_hooks.js`).

## HTTP

- `server.timeout`, `headersTimeout`, `requestTimeout` and `keepAliveTimeout`
  are enforced on ordinary connections. Header and request deadlines use direct
  per-request timers rather than Node's sampled `connectionsCheckingInterval`,
  and the advisory `Keep-Alive` header and `res.setTimeout` are still absent
  (`crates/node/builtins/src/http/http.js`, tracked in #212).

## TLS

- Client TLS works over any byte-mode `Duplex` (`tls.connect({ socket })` and
  `new tls.TLSSocket(duplex)`), including an HTTP/2 CONNECT stream. A real
  `JSStreamSocket` adapter moves ciphertext, while CA, SNI and ALPN checks stay
  in the existing rustls client configuration. TLS servers still require a
  native TCP socket; serving TLS over a `Duplex` is not implemented.
- rustls performs real hostname verification, but the peer certificate never
  crosses into JavaScript: `getPeerCertificate()`, `getSession()` and
  `getCACertificates()` throw `ERR_NOT_IMPLEMENTED` instead of inventing
  objects, and a custom `checkServerIdentity` fails the connect with
  `ERR_NOT_IMPLEMENTED` rather than being skipped silently. Surfacing the
  certificate and invoking the hook is a tracked follow-up
  (`crates/node/tls/src/tls.js`).

## Streams and codecs

- `Cipheriv`/`Decipheriv` buffer all output until `final()`: the one-shot
  cipher op has no incremental state machine, so `update()` returns empty
  buffers and `final()` returns everything (`crates/node/crypto/src/crypto.js`).
- `zlib` transform streams buffer input and compress or decompress it in one
  operation at flush time (`crates/node/zlib/src/zlib.js`).

## Crypto

- Key material is handled by RustCrypto key crates, not OpenSSL.
  `generateKeyPair`/`generateKeyPairSync`, `createPrivateKey`/`createPublicKey`,
  `KeyObject.export`, JWK import/export and `diffieHellman` support RSA/RSA-PSS, EC
  (P-256/P-384/P-521/secp256k1), Ed25519 and X25519. DSA, DH, Ed448 and X448 throw
  `ERR_CRYPTO_OPERATION_FAILED` instead of being fabricated; post-quantum key types are
  unsupported. Selecting the RSA-PSS hash, MGF1 hash or salt length, or selecting a DSA
  divisor length, throws `ERR_NOT_IMPLEMENTED` (`crates/node/crypto/src/keypair.js`).
- An `rsa-pss` key is stored as RSA key material: a PSS-parameterized PKCS#8 import is
  accepted and normalized, and export writes `rsaEncryption`. Signing selects RSA-PSS
  padding from the key type; ECDSA signing covers P-256/SHA-256 and P-384/SHA-384
  (`crates/node/crypto/src/ops/keys.rs`, `crates/node/crypto/src/crypto.js`).
- EC key generation accepts `paramEncoding: 'explicit'` but always writes named-curve
  parameters, and only P-256, P-384, P-521 and secp256k1 are available (P-192 and P-224
  throw `ERR_CRYPTO_INVALID_CURVE`); `crates/node/crypto/src/ops/keys/ec.rs` carries the
  curve table.
- PKCS#8 encryption supports `aes-128-cbc`, `aes-192-cbc` and `aes-256-cbc`. Encrypting
  PKCS#1 or SEC1 PEM needs OpenSSL's `DEK-Info` scheme and fails loudly instead
  (`crates/node/crypto/src/ops/keys.rs`).

## File system

- `readdir` returns entries sorted by byte order rather than the directory
  order Node reports; deterministic, but observable
  (`crates/node/fs/src/ops.rs`).
- `fs.openAsBlob` reads the file eagerly into memory; Node keeps the blob
  file-backed and reads lazily (`crates/node/fs/src/node-fs.js`).
- A rename of a directory watched by `fs.watch` does not re-arm the watcher.
  Closing a watcher that never started because the path was missing and
  `throwIfNoEntry` was false still emits `close` (`crates/node/fs/src/fs_watchers.js`).
  The `ignore` patterns use the same matcher as `path.matchesGlob`
  (`crates/thinpack-glob/src/lib.rs`).
- `rmSync` ignores `maxRetries`/`retryDelay`; the retryable failures Node loops
  over (EBUSY, EMFILE, …) surface directly
  (`crates/node/fs/src/binding_fs.js`).

## Native addons

- Linux Node-API addons (`.node`) are loaded from a host path or from the packed
  payload. Packing carries a `.node` file as data; at run time the loader extracts its
  bytes to a private temporary file, opens it with `dlopen`, and calls
  `napi_register_module_v1` while the runtime's exported `napi_*` entry points bridge
  calls onto QuickJS (`crates/thinpack-resolve/src/lib.rs`,
  `crates/thinpack-engine-rquickjs/src/napi.rs`). The bridge covers the entry points
  used by `unrs-resolver` 1.13.0 and common scalar, property, class, class-wrap,
  callback, reference, promise, async-work, error and environment-cleanup APIs. A small
  addon tested from a host file and as a packed payload matches Node, including its
  cleanup hook and async promise result; the real `unrs-resolver` binding's sync and
  async resolution match Node in an unpacked runtime.
- Legacy V8/NAN addons, automatic native-library discovery, and Node-API families not
  exported by the bridge (`napi_get_last_error_info`, buffers/typed arrays, external
  values, threadsafe functions and module-filename lookup among them) are not supported:
  a missing imported symbol fails the shared-library load. Only the Linux ELF link kit
  currently exports the `napi_*` dynamic symbols; macOS and Windows loading is
  unverified. In a packed executable Jest still uses the loader's pure-JavaScript
  `unrs-resolver` fallback: the real binding resolves paths against the host file system
  and cannot see the virtual `/app` tree, whereas an unpacked runtime loads the real
  `.node` binding (`crates/thinpack-loader/src/module.js`).

## Module resolution

- The resolver keeps lexical paths (Node's `--preserve-symlinks` behavior) instead of
  canonicalizing symlinks. `__dirname`, `require.resolve` and a linked package's own
  dependency lookup therefore see the link location, and two specifiers that reach the
  same real file through different links remain distinct modules
  (`crates/thinpack-resolve/src/lib.rs`).
- Runtime `require` hooks and custom module-path injection are unsupported. The analyzer
  and loader use Node's standard resolution over the project tree and payload; mutations
  to `Module._resolveFilename`, `Module.wrap`, or `module.paths` are not replayed.
  `requizzle`'s `requirePaths` injection in JSDoc 4.0.5, which makes `require('jsdoc/name')`
  resolve to `lib/jsdoc/name.js`, therefore fails packing or at run time. Use a package
  build that relies on standard module resolution.

## Networking

- `dgram` implements the asynchronous socket API but not every surface Node ships around it:
  `bind({ fd })`, the synchronous `bindSync`/`connectSync` methods, `receiveBlockList`/
  `sendBlockList`, and the `udp.socket` diagnostics channel are absent rather than emulated.
  Bound UDP handles are not shared between `cluster` workers, matching the cluster
  handle-passing gap. IPv6 zone-indexed addresses are recognized for family validation but
  the scope is not carried through the lookup, so link-local destinations need a plain
  numeric address (`crates/node/dgram/src/dgram.js`, `crates/node/dgram/src/ops.rs`).
- `dns.V4MAPPED`, `dns.ADDRCONFIG` and `dns.ALL` export the platform's `AI_*` values, but
  `dns.lookup` and `dns.promises.lookup` accept and ignore `options.hints`: the resolver
  does not forward them yet (`crates/node/dns/src/ops.rs`).

## Process and platform

- Unix `process` signal listeners (`process.on('SIGTERM', …)` and other catchable
  signals) install a self-pipe handler and receive Node's `(signal, number)` event
  arguments; on Windows no console control handler is installed, so listeners remain
  plain event handlers and OS signals are not delivered
  (`crates/node/process/src/ops/signals.rs`).
- `process.memoryUsage()` reports resident set size and leaves the heap,
  external memory, and array buffer fields at zero. On Unix platforms other
  than Linux and macOS, `rss` is the high-water mark from `getrusage`
  (`crates/node/process/src/ops.rs`).
- `v8.getHeapStatistics()` returns real usage where the engine reports it, but
  `heap_size_limit` stays zero: QuickJS does not expose a limit
  (`crates/node/builtins/src/v8/v8.js`).
- `os.getPriority`/`os.setPriority` throw `ERR_NOT_IMPLEMENTED`; a real
  implementation needs the platform priority mapping plus
  `os.constants.priority` (`crates/node/os/src/os.js`).
- `process.versions.undici` reports the vendored bundle's version even in a build
  that omits the `fetch` capability
  (`crates/node/process/src/process.js`).
- `domain` implements the synchronous `create/run/bind/intercept/add/remove/enter/exit`
  subset. The active domain is not carried through timers or promises (no
  `AsyncLocalStorage`-backed store), so an async error is not routed to its domain
  (`crates/node/builtins/src/domain/domain.js`).
- Passing a native Unix-domain socket to HTTP/2 or TLS fails with
  `ERR_NOT_IMPLEMENTED` (`crates/node/http2/src/ops.rs`,
  `crates/node/tls/src/ops.rs`).

## Child processes

- `child_process.spawn` accepts `'pipe'`, `'inherit'`, `'ignore'`, `null`/`undefined`, a
  numeric parent descriptor in a standard slot, and one `'ipc'` entry in any slot; a
  stream object with an integer `fd` is treated as that descriptor. `'overlapped'` is
  treated as `'pipe'`. On unix, slots beyond stderr also support `'pipe'`, `'inherit'`
  and explicit parent descriptors: extra pipes are bidirectional Unix-domain streams
  exposed in `child.stdio[slot]` as `Duplex` objects, and `spawnSync` captures extra piped
  output in `result.output[slot]`. On Windows, extra slots may only be ignored/omitted or
  the single IPC slot; extra pipes, descriptors and inheritance throw
  `ERR_NOT_IMPLEMENTED` (`crates/node/child-process/src/child_process.js`,
  `crates/thinpack-child/src/spawn.rs`).
- The IPC channel uses Node's newline-delimited JSON on unix, so a packed parent can talk
  to a native Node child and a native Node parent can talk to a packed child.
  `serialization: 'advanced'` uses the runtime's existing v8-compatible structured
  serializer and preserves the JSON mode. Its framing follows Node's
  `lib/internal/child_process/serialization.js` (4-byte big-endian length-prefixed
  frames), while the payload uses Thinpack's QuickJS-backed serializer, so advanced IPC
  is only interoperable between Thinpack processes. Handle passing is unsupported
  (`ERR_INVALID_HANDLE_TYPE`), and explicit descriptor slots are unix-only.
  On Windows the channel is a loopback TCP connection rather than an inherited handle, so
  it connects packed processes but not a native Node peer
  (`crates/thinpack-child/src/channel.js`, `crates/thinpack-child/src/channel.rs`).
- `child_process.fork` supports JSON and `serialization: 'advanced'` IPC, the default
  inherited or `silent`/`stdio` pipes, explicit stdio stream objects with an integer `fd`,
  extra unix stdio slots, `cwd`, `env`, `argv0`, and `execArgv`. A forked packed child runs
  the resolved module path in the same executable (payload or host paths, CommonJS or
  ESM) with Node's `process.argv` shape and removes the runtime's internal environment
  variables before user code. `options.execArgv` is exposed in the child's
  `process.execArgv` but runtime flags are not interpreted
  (`crates/node/child-process/src/child_process.js`,
  `crates/thinpack-rt/src/runtime.rs`).
- A packed executable treats every OS argument as an app argument and does not interpret
  Node CLI options such as `--require`, `--import`, `--loader` or `--experimental-loader`.
  A CLI that unconditionally re-executes `process.execPath` with those options (for
  example packed `tsx`) cannot bootstrap its loader this way: `--version` and `--help`
  terminate with an error instead of printing Node's version/help, and running a script
  exits with a clear unsupported-options error. `child_process.spawn` marks self-executions
  that carry those options; one generation is allowed because it may be the app's own
  leading option, while a nested self-re-exec chain fails before the app runs instead of
  recursively spawning processes
  (`crates/node/child-process/src/child_process.js`,
  `crates/thinpack-rt/src/runtime.rs`).

## Worker threads

- Workers in a packed executable see the `/app` virtual file system, but a
  relative worker path still resolves against the host working directory, like
  the unpacked runtime; load virtual files by absolute `/app/...` path, which
  stays in the payload's path space on every platform
  (`crates/node/worker-threads/src/worker_threads.js`).
- `markAsUncloneable` marks the object in a `WeakSet` that the JS `structuredClone`
  consults, so cloning a marked value throws `DataCloneError`. `worker_threads`
  `postMessage` and `core.serialize` do not consult it: they go through the engine
  serializer, so a marked value still transfers there
  (`crates/thinpack-rt/src/bootstrap/structured_clone.js`,
  `crates/node/worker-threads/src/worker_threads.js`).
- `getEnvironmentData`/`setEnvironmentData` still throw `ERR_NOT_IMPLEMENTED`;
  real environment data needs cross-thread state
  (`crates/node/worker-threads/src/worker_threads.js`).

## Inspector

- `inspector` exposes `Session`, but `connect`/`post` throw
  `ERR_NOT_IMPLEMENTED`; there is no inspector protocol implementation
  (`crates/node/builtins/src/inspector/inspector.js`).

## REPL

- `repl.start()` runs an interactive readline loop that evaluates input in a `vm`
  context (or the global object with `useGlobal: true`) and supports the default
  `.break`, `.clear`, `.exit` and `.help` commands, custom `defineCommand` commands,
  multiline recoverable input, `prompt`, `input`/`output`, `writer`, `ignoreUndefined`,
  `replMode` and custom `eval` callbacks (`crates/node/builtins/src/repl/repl.js`).
- It is intentionally minimal: tab completion, top-level `await`, history file
  persistence (`setupHistory` only invokes its callback), `.save`/`.load`, editor mode,
  error stack filtering and syntax highlighting are not implemented.

## Test runner

- `node:test` implements registration (`test`/`it`/`describe`/`suite` with the
  `skip`/`todo`/`only` variants), hooks, nested subtests, per-test mock trackers
  with `mock.fn`/`mock.method`, TAP output on stdout and `process.exitCode` on
  failure. Everything else fails loudly rather than returning a fabricated
  value: `run()` throws `ERR_NOT_IMPLEMENTED`, because its `TestsStream` result,
  the reporters and the `--test` CLI are not implemented; a test context exposes
  no `assert`, `plan`, `snapshot`, `waitFor` or `setTimeout`; and a mock tracker
  has no `timers`, `getter`, `setter` or `property`
  (`crates/node/builtins/src/test/node-test.js`,
  `crates/node/builtins/src/test/node-test-runner.js`).
- Mocks follow Node's scoping: `t.mock` is reset when that test finishes, while
  the module-level `mock` tracker is only reset when the test calls `reset()` or
  `restoreAll()`, so a mock installed through it in `before()` survives the
  suite's tests.
- A test registered after the run has reported still runs: registrations are
  drained until stable and a later registration starts another drain, so a late
  test fails the process instead of being dropped. Root `before`/`after` hooks
  run once, around the first drain.
- Options that only make sense with the missing parts are accepted and ignored:
  a suite's `timeout` does not apply to its children (a hung child falls through
  to the caller's timeout) and `concurrency` has no effect, because tests run
  one at a time.

## vm

- `vm.createContext(sandbox)` copies the sandbox's own property descriptors into the
  new realm and synchronizes changes at `runInContext` and `compileFunction`
  boundaries rather than proxying every property access live. `vm.createContext()`
  with no sandbox still returns one realm's global proxy. Getters/setters and nested
  object identity shared across the boundary are preserved, but external changes
  made while a context script is running are not observed (`crates/node/vm/src/vm.js`).
- `vm.compileFunction` compiles in `parsingContext`'s realm, but `cachedData`,
  `produceCachedData` and `importModuleDynamically` are accepted and ignored: a
  dynamic `import()` inside the compiled function has no host callback
  (`crates/node/vm/src/ops.rs`).