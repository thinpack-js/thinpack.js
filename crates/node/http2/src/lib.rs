mod events;
mod ops;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:http2",
        thinpack_js::js!("http2.js"),
    )];

    Extension {
        name: "thinpack_node_http2",
        deps: &[
            "thinpack_node_internals",
            "thinpack_node_stream",
            "thinpack_node_net",
            "thinpack_node_tls",
        ],
        ops: Cow::Borrowed(ops::OPS),
        op_state_fn: Some(Box::new(|state| {
            state.put(std::sync::Arc::new(ops::Http2State::default()));
        })),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use thinpack_engine::{OpValue, RuntimeCore};

    const CONNECT_TEST_PRELUDE: &str = r"
        class EventEmitter {
          constructor() { this._l = new Map(); }
          on(ev, fn) { (this._l.get(ev) ?? (this._l.set(ev, []), this._l.get(ev))).push(fn); return this; }
          once(ev, fn) {
            const wrap = (...a) => { this.removeListener(ev, wrap); fn(...a); };
            return this.on(ev, wrap);
          }
          removeListener(ev, fn) {
            const arr = this._l.get(ev);
            if (arr) this._l.set(ev, arr.filter((x) => x !== fn));
            return this;
          }
          emit(ev, ...a) { for (const fn of [...(this._l.get(ev) ?? [])]) fn(...a); }
        }
        globalThis.process = { nextTick(fn, ...a) { queueMicrotask(() => fn(...a)); } };
        globalThis.URL = class URL {
          constructor(raw) {
            const m = /^(https?):\/\/(\[[^\]]+\]|[^:/]+)(?::(\d+))?(.*)$/.exec(raw);
            if (!m) throw new TypeError('Invalid URL');
            this.protocol = m[1] + ':';
            this.hostname = m[2];
            this.port = m[3] ?? '';
            this.host = this.port ? `${this.hostname}:${this.port}` : this.hostname;
          }
        };
        const tlsCalls = [];
        const netCalls = [];
        globalThis.__h2TlsConnectIds = [];
        Object.assign(globalThis.__thinpack.core.ops, {
          op_http2_connect_tls(id) { globalThis.__h2TlsConnectIds.push(id); return Promise.resolve(99); },
          op_http2_connect(id) { return Promise.resolve(100); },
          op_http2_session_event() { return new Promise(() => {}); },
          op_http2_close_session() {},
        });
        class FakeTlsSocket extends EventEmitter {
          constructor(opts) {
            super();
            this.encrypted = true;
            this.connecting = true;
            this.alpnProtocol = 'h2';
            this._thinpackTlsId = 42;
            this.releasedSync = false;
            this.destroyed = false;
            tlsCalls.push({ opts, socket: this });
          }
          _thinpackReleaseTls() { this.releasedSync = true; return Promise.resolve(); }
          destroy() { this.destroyed = true; }
        }
        class FakeNetSocket extends EventEmitter {
          constructor(opts) {
            super();
            this.connecting = true;
            this._thinpackConnectionId = 7;
            netCalls.push({ opts, socket: this });
          }
          _thinpackReleaseSocket() { return Promise.resolve(); }
          destroy() {}
        }
        const modules = {
          'node:buffer': { Buffer: Uint8Array },
          'node:events': { EventEmitter },
          'node:stream': Object.assign(class Stream extends EventEmitter {}, {
            Duplex: class extends EventEmitter {},
            Readable: class extends EventEmitter {},
          }),
          'node:net': { Socket: FakeNetSocket, connect: (opts) => new FakeNetSocket(opts) },
          'node:tls': { connect: (opts) => new FakeTlsSocket(opts) },
          'node:thinpack/internal/errors': {
            codes: {
              ERR_NOT_IMPLEMENTED: class extends Error { constructor(m) { super(m); this.code = 'ERR_NOT_IMPLEMENTED'; } },
              ERR_INVALID_ARG_TYPE: class extends Error { constructor(m) { super(m); this.code = 'ERR_INVALID_ARG_TYPE'; } },
              ERR_ILLEGAL_CONSTRUCTOR: class extends Error {},
            },
            opError: (e) => e,
            opErrorParts: () => [undefined, undefined],
            UVException: Error,
          },
          'node:thinpack/internal/net/address': { parseAddress: () => ({}) },
        };
        globalThis.require = (id) => modules[id];
        const module = { exports: {} };
    ";

    const CONNECT_TEST_ASSERTIONS: &str = r#"
        const http2 = module.exports;
        const assertEq = (a, b, msg) => {
          if (a !== b) throw new Error(`${msg}: expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
        };

        // 1. Default https:// connect uses tls.connect with ALPN ['h2'] and releases synchronously on secureConnect.
        globalThis.__connected = false;
        globalThis.__s1 = http2.connect('https://example.com:8443', { ca: 'CERT' }, () => { globalThis.__connected = true; });
        assertEq(tlsCalls.length, 1, 'tls.connect called');
        assertEq(tlsCalls[0].opts.host, 'example.com', 'host');
        assertEq(tlsCalls[0].opts.port, 8443, 'port');
        assertEq(tlsCalls[0].opts.servername, 'example.com', 'servername');
        assertEq(tlsCalls[0].opts.ca, 'CERT', 'ca forwarded');
        assertEq(JSON.stringify(tlsCalls[0].opts.ALPNProtocols), '["h2"]', 'ALPN h2');
        tlsCalls[0].socket.connecting = false;
        tlsCalls[0].socket.emit('secureConnect');
        assertEq(tlsCalls[0].socket.releasedSync, true, 'released synchronously on secureConnect');

        // 2. IPv6 URL strips brackets for host/servername while preserving authority.
        const s2 = http2.connect('https://[::1]:9443');
        assertEq(s2.authority, '[::1]:9443', 'ipv6 authority');
        assertEq(tlsCalls[1].opts.host, '::1', 'ipv6 host unbracketed');
        assertEq(tlsCalls[1].opts.servername, '::1', 'ipv6 servername unbracketed');
        s2.close();
        assertEq(tlsCalls[1].socket.destroyed, true, 'early close destroys pending socket');

        // 3. Plain http:// uses net.connect without touching tls.
        const s3 = http2.connect('http://127.0.0.1:8080');
        assertEq(netCalls.length, 1, 'net.connect called');
        assertEq(netCalls[0].opts.host, '127.0.0.1', 'http host');
        assertEq(netCalls[0].opts.port, 8080, 'http port');
        s3.close();
        true
    "#;

    #[tokio::test]
    async fn connect_https_without_create_connection_uses_tls_h2_alpn() {
        let mut core = RuntimeCore::new().expect("create RuntimeCore");
        let source = include_str!("http2.js");
        let harness = format!("{CONNECT_TEST_PRELUDE}\n{source}\n{CONNECT_TEST_ASSERTIONS}");
        let ok = core
            .evaluate(&harness)
            .unwrap_or_else(|err| panic!("http2.js unit test failed: {err:?}"));
        assert_eq!(ok, OpValue::Bool(true));
        core.run_until_idle().await.expect("drain microtasks");
        let settled = core
            .evaluate(
                "globalThis.__connected === true && globalThis.__s1.encrypted === true && globalThis.__s1.alpnProtocol === 'h2' && globalThis.__h2TlsConnectIds[0] === 42",
            )
            .expect("check settled http2 session");
        assert_eq!(settled, OpValue::Bool(true));
    }
}
