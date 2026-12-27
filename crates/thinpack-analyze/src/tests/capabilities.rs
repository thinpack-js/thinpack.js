use std::path::{Path, PathBuf};

use crate::{Analysis, Error, analyze};

use super::{MemoryFs, capabilities};

#[test]
fn text_decoder_selects_encoding_only_when_needed() {
    for source in [
        "new TextDecoder();\n",
        "new TextDecoder(undefined);\n",
        "new TextDecoder('utf-8');\n",
        "new TextDecoder('latin1');\n",
        "new TextDecoder('windows-1252');\n",
        "new TextDecoder('utf-16le');\n",
        "new TextDecoder('utf-16be');\n",
        "new globalThis.TextDecoder('  UTF-8\\n');\n",
        "typeof TextDecoder;\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            !analysis.global_modules.contains("encoding"),
            "{source} selected encoding: {:?}",
            analysis.global_modules
        );
    }

    for source in [
        "new TextDecoder('shift_jis');\n",
        "const enc = getEncoding();\nnew TextDecoder(enc);\n",
        "const D = TextDecoder;\nnew D('gbk');\n",
        "const { TextDecoder: D } = globalThis;\nnew D('utf-8');\n",
        "new TextDecoder('windo\u{212a}s-1252');\n",
        "new TextDecoder(...args);\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.global_modules.contains("encoding"),
            "{source} did not select encoding: {:?}",
            analysis.global_modules
        );
    }

    let utf8_stream = MemoryFs::new(&[("/app/main.js", "new TextDecoderStream('utf-8');\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &utf8_stream).unwrap();
    assert!(analysis.global_modules.contains("stream"));
    assert!(!analysis.global_modules.contains("encoding"));

    let legacy_stream = MemoryFs::new(&[("/app/main.js", "new TextDecoderStream('euc-jp');\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &legacy_stream).unwrap();
    assert!(analysis.global_modules.contains("stream"));
    assert!(analysis.global_modules.contains("encoding"));
}

#[test]
fn strip_typescript_types_selects_its_runtime_capability() {
    for source in [
        "import { stripTypeScriptTypes } from 'node:module';\nstripTypeScriptTypes('let x: number = 1;');\n",
        "const Module = require('node:module');\nModule.stripTypeScriptTypes('let x: number = 1;');\n",
        "const { stripTypeScriptTypes: strip } = require('node:module');\nstrip('let x: number = 1;');\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        let capabilities = capabilities(&analysis);
        assert!(
            capabilities.iter().any(|name| name == "ts_strip"),
            "{source} did not select ts_strip: {capabilities:?}"
        );
    }
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "const Module = require('node:module');\nModule._findPath('x', []);\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    let capabilities = capabilities(&analysis);
    assert!(
        !capabilities.iter().any(|name| name == "ts_strip"),
        "unrelated module use selected ts_strip: {capabilities:?}"
    );
}

#[test]
fn detects_fetch_globals() {
    let cases = [
        "fetch('http://127.0.0.1/');\n",
        "globalThis.fetch('http://127.0.0.1/');\n",
        "new Headers();\n",
        "new Request('http://127.0.0.1/');\n",
        "new Response(null);\n",
        "new FormData();\n",
        "Response.json({});\n",
        "globalThis.Response.redirect('/x');\n",
        "const request = fetch;\nrequest('http://127.0.0.1/');\n",
        "const { fetch: request } = globalThis;\nrequest('http://127.0.0.1/');\n",
    ];
    for source in cases {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        let capabilities = capabilities(&analysis);
        for name in ["fetch", "buffer", "events", "stream", "url", "util"] {
            assert!(
                capabilities.iter().any(|capability| capability == name),
                "{source} did not pull {name}: {capabilities:?}"
            );
        }
        for name in [
            "websocket",
            "crypto",
            "http",
            "net",
            "tls",
            "zlib",
            "async_hooks",
            "diagnostics_channel",
            "assert",
            "perf_hooks",
            "worker_threads",
            "path",
            "http2",
            "sqlite",
            "intl",
        ] {
            assert!(
                !capabilities.iter().any(|capability| capability == name),
                "{source} pulled {name}: {capabilities:?}"
            );
        }
    }
}

#[test]
fn detects_websocket_global_separately_from_fetch() {
    let cases = [
        "new WebSocket('ws://127.0.0.1:1');\n",
        "const Socket = WebSocket;\nconsole.log(Socket.name);\n",
        "globalThis.WebSocket;\n",
        "const { WebSocket: Socket } = globalThis;\nconsole.log(Socket);\n",
    ];
    for source in cases {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis
                .builtins
                .contains_key("thinpack/internal/undici/websocket"),
            "{source} missing websocket marker: {:?}",
            analysis.builtins
        );
        let capabilities = capabilities(&analysis);
        for name in ["websocket", "crypto", "net", "tls", "buffer", "stream"] {
            assert!(
                capabilities.iter().any(|capability| capability == name),
                "{source} did not pull {name}: {capabilities:?}"
            );
        }
        for name in [
            "fetch",
            "http",
            "zlib",
            "assert",
            "perf_hooks",
            "worker_threads",
            "path",
            "http2",
            "sqlite",
        ] {
            assert!(
                !capabilities.iter().any(|capability| capability == name),
                "{source} pulled {name}: {capabilities:?}"
            );
        }
    }
}

#[test]
fn fetch_selects_the_capability_and_its_closure() {
    let fs = MemoryFs::new(&[("/app/main.js", "fetch('http://127.0.0.1/');\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(
        analysis.builtins.contains_key("thinpack/internal/undici"),
        "missing the fetch marker: {:?}",
        analysis.builtins
    );
    // `crypto`, `http2`, `tls`, and `sqlite` stay out: fetch uses native Rust
    // HTTP/1.1 + rustls, guards SRI/http2 lazily, and WebSocket is separate.
    for builtin in [
        "crypto",
        "http2",
        "tls",
        "http",
        "net",
        "zlib",
        "sqlite",
        "thinpack/internal/undici/websocket",
    ] {
        assert!(
            !analysis.builtins.contains_key(builtin),
            "pulled {builtin}: {:?}",
            analysis.builtins
        );
    }
    let capabilities = capabilities(&analysis);
    assert_eq!(capabilities.len(), 10, "{capabilities:?}");
    assert!(capabilities.iter().any(|name| name == "fetch"));
    assert!(capabilities.iter().any(|name| name == "timers"));
    assert!(!capabilities.iter().any(|name| name == "websocket"));
    assert!(!capabilities.iter().any(|name| name == "crypto"));
    assert!(!capabilities.iter().any(|name| name == "http"));
    assert!(!capabilities.iter().any(|name| name == "net"));
    assert!(!capabilities.iter().any(|name| name == "tls"));
    assert!(!capabilities.iter().any(|name| name == "zlib"));
}

#[test]
fn an_http_only_app_does_not_pull_fetch() {
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "const http = require('node:http');\nhttp.createServer();\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    let capabilities = capabilities(&analysis);
    assert!(capabilities.iter().any(|name| name == "http"));
    assert!(!capabilities.iter().any(|name| name == "fetch"));
    assert!(
        !analysis.builtins.contains_key("thinpack/internal/undici"),
        "HTTP pulled Undici: {:?}",
        analysis.builtins
    );
}

#[test]
fn shadowed_fetch_globals_do_not_pull_fetch() {
    let cases = [
        "function fetch() { return 1; }\nfetch();\n",
        "const fetch = () => 1;\nfetch();\n",
        "function connect(WebSocket) { return new WebSocket(); }\nconnect(class {});\n",
        "class Response {};\nnew Response();\n",
        "const globalThis = { fetch() { return 1; } };\nglobalThis.fetch();\n",
        "const globalThis = { fetch: 1 };\nconst { fetch } = globalThis;\nconsole.log(fetch);\n",
    ];
    for source in cases {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        let capabilities = capabilities(&analysis);
        assert!(
            !capabilities
                .iter()
                .any(|name| name == "fetch" || name == "websocket"),
            "{source} pulled fetch or websocket: {capabilities:?}"
        );
    }
}

#[test]
fn detects_intl_global_and_locale_methods() {
    for source in [
        "new Intl.DateTimeFormat('en-US');\n",
        "Intl.NumberFormat('de-DE').format(1);\n",
        "globalThis.Intl.PluralRules;\n",
        "const { Intl: I } = globalThis;\nconsole.log(I);\n",
        "(1234).toLocaleString('de-DE');\n",
        "new Date().toLocaleDateString('en-US', { timeZone: 'UTC' });\n",
        "new Date().toLocaleTimeString('en-US');\n",
        "'a'.localeCompare('b');\n",
        "x?.toLocaleString('en-US');\n",
        "x['toLocaleString']('en-US');\n",
        "x.toLocaleString(...args);\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.global_modules.contains("intl"),
            "{source} did not select intl: {:?}",
            analysis.global_modules
        );
        let capabilities = capabilities(&analysis);
        assert!(
            capabilities.iter().any(|name| name == "intl"),
            "{source} did not include intl: {capabilities:?}"
        );
    }

    for source in [
        "console.log('hello');\n",
        "const Intl = { DateTimeFormat: class {} };\nnew Intl.DateTimeFormat();\n",
        "(1234).toLocaleString();\n",
        "new Date().toLocaleString();\n",
        "new Date().toLocaleDateString();\n",
        "new Date().toLocaleTimeString();\n",
        "x.localeCompare();\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            !analysis.global_modules.contains("intl"),
            "{source} selected intl: {:?}",
            analysis.global_modules
        );
    }
}

#[test]
fn detects_broadcast_channel_global() {
    for source in [
        "new BroadcastChannel('updates');\n",
        "globalThis.BroadcastChannel;\n",
        "const { BroadcastChannel } = globalThis;\nnew BroadcastChannel('updates');\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.global_modules.contains("worker_threads"),
            "{source} did not select worker_threads: {:?}",
            analysis.global_modules
        );
        assert!(
            analysis.builtins.contains_key("worker_threads"),
            "{source} did not include worker_threads: {:?}",
            analysis.builtins
        );
    }
    let shadowed = MemoryFs::new(&[(
        "/app/main.js",
        "function BroadcastChannel() {}\nnew BroadcastChannel();\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &shadowed).unwrap();
    assert!(!analysis.global_modules.contains("worker_threads"));
}

#[test]
fn detects_webassembly_global() {
    for source in [
        "new WebAssembly.Module(new Uint8Array());\n",
        "WebAssembly.compile(new Uint8Array());\n",
        "globalThis.WebAssembly.instantiate(new Uint8Array());\n",
        "const { WebAssembly } = globalThis;\nconsole.log(WebAssembly);\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.global_modules.contains("wasm"),
            "{source} did not select wasm: {:?}",
            analysis.global_modules
        );
        let capabilities = capabilities(&analysis);
        assert!(
            capabilities.iter().any(|name| name == "wasm"),
            "{source} did not include wasm: {capabilities:?}"
        );
    }

    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "const WebAssembly = { Module: class {} };\nnew WebAssembly.Module();\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(!analysis.global_modules.contains("wasm"));
}

#[test]
fn report_error_pulls_no_builtin() {
    let fs = MemoryFs::new(&[("/app/main.js", "reportError(new Error('x'));\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(analysis.builtins.is_empty(), "{:?}", analysis.builtins);
}

#[test]
fn detects_builtins_fetched_by_process_get_builtin_module() {
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "const sea = process.getBuiltinModule('node:sea');\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(
        analysis.builtins.contains_key("sea"),
        "{:?}",
        analysis.builtins
    );
}

#[test]
fn detects_builtins_required_by_browserify_module_wrappers() {
    let source = r#"
(function (modules) {
  function load(id) { return modules[id][0]; }
  return load(1);
})({
  1: [function (require, module, exports) {
    const childProcess = require('child_process');
    const fs = require('node:fs');
    const path = require('path');
    const local = require('./local');
    const load = require;
    const os = load('os');
    exports.deps = [childProcess, fs, path, local, os];
  }, {
    "./local": 2,
    "child_process": undefined,
    "node:fs": undefined,
    "path": undefined,
    "os": undefined
  }],
  2: [function (require, module, exports) {}, {}]
});
"#;
    let fs = MemoryFs::new(&[("/app/main.js", source)]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    for builtin in ["child_process", "fs", "path", "os"] {
        assert!(
            analysis.builtins.contains_key(builtin),
            "missing {builtin}: {:?}",
            analysis.builtins
        );
    }
    assert_eq!(analysis.files, vec![PathBuf::from("/app/main.js")]);
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn local_require_parameters_need_a_wrapper_dependency_map() {
    for source in [
        "function load(require) { return require('child_process'); }\nload((id) => id);\n",
        "(function (require) { return require('node:fs'); })((id) => id);\n",
        "const entry = [function (require, module, exports) { require('child_process'); }, { child_process: undefined }];\n",
        "const wrapper = { load(require) { return require('path'); } };\nwrapper.load((id) => id);\n",
        "const modules = { 1: [function (require) { require('fs'); }, { fs: 2 }], 2: [function () {}, {}] };\n",
        "const config = { handler: [function (require) { require('fs'); }, { fs: undefined }] };\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        for builtin in ["child_process", "fs", "path"] {
            assert!(
                !analysis.builtins.contains_key(builtin),
                "{source} pulled {builtin}: {:?}",
                analysis.builtins
            );
        }
    }
}

#[test]
fn optional_builtin_is_required_outside_try() {
    let probed = MemoryFs::new(&[("/app/main.js", "try { require('node:http2'); } catch {}\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &probed).unwrap();
    assert!(!analysis.builtins.contains_key("http2"));
    assert!(
        analysis
            .warnings
            .iter()
            .any(|warning| warning.message.contains("optional builtin"))
    );

    let required = MemoryFs::new(&[("/app/main.js", "require('node:http2');\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &required).unwrap();
    assert!(analysis.builtins.contains_key("http2"));
}

#[test]
fn rejects_unknown_builtins() {
    let fs = MemoryFs::new(&[("/app/main.js", "require('node:nope');\n")]);
    let error = analyze(Path::new("/app/main.js"), &fs).unwrap_err();
    assert!(matches!(error, Error::UnknownBuiltin { .. }));
}

#[test]
fn selects_repl_with_or_without_the_node_prefix() {
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "const repl = require('repl');\nrequire('node:repl');\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(
        analysis.builtins.contains_key("repl"),
        "{:?}",
        analysis.builtins
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn node_scheme_only_builtins_resolve_as_packages_without_the_prefix() {
    for name in ["ffi", "sea", "sqlite", "test"] {
        let main = format!("require('{name}');\n");
        let manifest = format!(r#"{{"name":"{name}","main":"index.js"}}"#);
        let package_dir = format!("/app/node_modules/{name}");
        let package_json = format!("{package_dir}/package.json");
        let index = format!("{package_dir}/index.js");
        let fs = MemoryFs::new(&[
            ("/app/package.json", "{}"),
            ("/app/main.js", main.as_str()),
            (package_json.as_str(), manifest.as_str()),
            (index.as_str(), "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            !analysis.builtins.contains_key(name),
            "bare {name} was recorded as a builtin: {:?}",
            analysis.builtins
        );
        assert!(
            analysis.files.contains(&PathBuf::from(&index)),
            "bare {name} did not resolve to its package: {:?}",
            analysis.files
        );
    }

    let fs = MemoryFs::new(&[("/app/main.js", "require('node:sqlite');\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(
        analysis.builtins.contains_key("sqlite"),
        "{:?}",
        analysis.builtins
    );
}

#[test]
fn bare_unsupported_node_builtins_are_not_reported_as_missing_packages() {
    let fs = MemoryFs::new(&[("/app/main.js", "require('wasi');\n")]);
    let error = analyze(Path::new("/app/main.js"), &fs).unwrap_err();
    assert!(
        matches!(&error, Error::UnknownBuiltin { specifier, .. } if specifier == "wasi"),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("unsupported Node.js builtin `wasi`"),
        "{message}"
    );
    assert!(!message.contains("--allow-missing"), "{message}");

    let guarded = MemoryFs::new(&[("/app/main.js", "try { require('wasi'); } catch {}\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &guarded).unwrap();
    assert!(!analysis.builtins.contains_key("wasi"));
    assert!(
        analysis.warnings.iter().any(|warning| !warning.strict
            && warning
                .message
                .contains("unsupported Node.js builtin `wasi`")),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn http_common_selects_the_http_capability() {
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "const common = require('_http_common');\nrequire('node:_http_common');\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(
        analysis.builtins.contains_key("_http_common"),
        "{:?}",
        analysis.builtins
    );
    let capabilities = capabilities(&analysis);
    assert!(capabilities.iter().any(|name| name == "http"));
    assert!(!capabilities.iter().any(|name| name == "fetch"));
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

/// Analyze `/app/main.mjs` with a worker that imports a helper.
fn analyze_worker(source: &str) -> Analysis {
    let fs = MemoryFs::new(&[
        ("/app/main.mjs", source),
        (
            "/app/worker.mjs",
            "import { helper } from './helper.mjs';\nexport const value = helper;\n",
        ),
        ("/app/helper.mjs", "export const helper = 1;\n"),
        (
            "/app/lookalike.mjs",
            "export function Worker() {}\nexport class URL {}\n",
        ),
    ]);
    analyze(Path::new("/app/main.mjs"), &fs).unwrap()
}

fn worker_followed(analysis: &Analysis) -> bool {
    ["/app/worker.mjs", "/app/helper.mjs"].iter().all(|path| {
        let path = PathBuf::from(path);
        analysis.files.contains(&path) && analysis.required.contains(&path)
    })
}

#[test]
fn a_named_worker_url_follows_the_worker_and_its_imports() {
    for source in [
        "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
        "import { Worker as W } from 'worker_threads';\nimport { URL as U } from 'url';\nnew W(new U(`./sub/../worker.mjs`, import.meta.url), { eval: false, type: 'module' });\n",
        // The minimal repro uses the untouched global URL.
        "import { Worker } from 'node:worker_threads';\nnew Worker(new URL('./worker.mjs', import.meta.url), { execArgv: [] });\n",
        // @babel/register imports the worker_threads default export.
        "import worker_threads from 'node:worker_threads';\nnew worker_threads.Worker(new URL('./worker.mjs', import.meta.url), { env: {}, execArgv: [] });\n",
        "import * as workerThreads from 'node:worker_threads';\nnew workerThreads.Worker(new URL('./worker.mjs', import.meta.url));\n",
        "const workerThreads = require('node:worker_threads');\nnew workerThreads.Worker(new URL('./worker.mjs', import.meta.url));\n",
        "import { URL } from 'node:url';\nconst { Worker } = require('worker_threads');\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
    ] {
        let analysis = analyze_worker(source);
        assert!(
            worker_followed(&analysis) && analysis.warnings.is_empty(),
            "{source}: {analysis:?}"
        );
    }
}

#[test]
fn a_writable_url_or_an_unproved_worker_is_not_followed() {
    for source in [
        // The overridden global URL returns the already packed main module,
        // not the literal path. `globalThis.URL` is writable, so a module that
        // writes it proves nothing.
        "import { Worker } from 'node:worker_threads';\nconst OriginalURL = globalThis.URL;\nglobalThis.URL = function (_, base) { return new OriginalURL(base); };\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
        "import { Worker } from 'node:worker_threads';\nURL = function (_, base) { return base; };\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
        "import { Worker } from 'node:worker_threads';\nimport { URL } from './lookalike.mjs';\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
        "import { Worker } from 'node:worker_threads';\nconst URL = class {};\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
        "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nnew Worker('./worker.mjs');\n",
        "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nnew Worker(new URL('./worker.mjs', '/app/lookalike.mjs'));\n",
        "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nnew Worker(new URL('./worker.mjs'));\n",
    ] {
        let analysis = analyze_worker(source);
        assert!(!worker_followed(&analysis), "{source}: {analysis:?}");
        assert!(
            analysis.warnings.is_empty(),
            "{source}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn a_worker_outside_the_project_root_is_rejected() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import { Worker } from 'node:worker_threads';\nnew Worker(new URL('../outside/worker.mjs', import.meta.url));\n",
        ),
        ("/outside/worker.mjs", "export const worker = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/outside/worker.mjs")),
        "{analysis:?}"
    );
    let result = analysis.payload_files(Path::new("/app"), &fs, |_| {});
    assert!(
        matches!(result, Err(Error::OutsideRoot { .. })),
        "{result:?}"
    );
}

#[test]
fn a_worker_path_returned_by_a_this_method_is_followed() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import { dirname, extname } from 'node:path';\nimport { Worker } from 'node:worker_threads';\nclass Service {\n  getWorkerPath() {\n    const actualFilePath = import.meta.url;\n    const dirPath = dirname(actualFilePath);\n    const extension = extname(actualFilePath);\n    const workerName = 'files.worker';\n    return new URL(`${dirPath}/${workerName}${extension}`);\n  }\n  start() { new Worker(this.getWorkerPath()); }\n}\nnew Service().start();\n",
        ),
        (
            "/app/files.worker.mjs",
            "import { helper } from './worker-helper.mjs';\nexport const worker = helper;\n",
        ),
        ("/app/worker-helper.mjs", "export const helper = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    for path in ["/app/files.worker.mjs", "/app/worker-helper.mjs"] {
        let path = PathBuf::from(path);
        assert!(analysis.files.contains(&path), "{analysis:?}");
        assert!(analysis.required.contains(&path), "{analysis:?}");
    }
}

#[test]
fn a_worker_path_computed_for_worker_threads_is_a_module() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('path');\nconst workerThreads = require('worker_threads');\nconst options = { workerScriptPath: path.join(__dirname, 'worker.js') };\nnew workerThreads.Worker(options.workerScriptPath, { eval: false });\n",
        ),
        (
            "/app/worker.js",
            "const helper = require('./worker-helper.js');\nconsole.log(helper);\n",
        ),
        ("/app/worker-helper.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    for path in ["/app/worker.js", "/app/worker-helper.js"] {
        let path = PathBuf::from(path);
        assert!(analysis.files.contains(&path), "{analysis:?}");
        assert!(analysis.required.contains(&path), "{analysis:?}");
    }

    let without_worker_threads = MemoryFs::new(&[(
        "/app/main.cjs",
        "const path = require('path');\nconst options = { workerScriptPath: path.join(__dirname, 'worker.js') };\nconsole.log(options);\n",
    )]);
    let analysis = analyze(Path::new("/app/main.cjs"), &without_worker_threads).unwrap();
    assert!(
        !analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/worker.js"))
    );
}

#[test]
fn a_direct_worker_path_is_a_module() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('path');\nconst workerThreads = require('worker_threads');\nnew workerThreads.Worker(path.join(__dirname, 'worker.js'));\n",
        ),
        ("/app/worker.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/worker.js")),
        "{analysis:?}"
    );
}

#[test]
fn a_destructured_worker_threads_binding_follows_a_static_worker_path() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const { join } = require('path');\nconst { Worker } = require('worker_threads');\nconst toExecute = globalThis.override || join(__dirname, 'lib', 'worker.js');\nnew Worker(toExecute, { workerData: 1 });\n",
        ),
        ("/app/lib/worker.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/lib/worker.js")),
        "{analysis:?}"
    );

    let mutated = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('path');\nlet { Worker } = require('worker_threads');\nWorker = class {};\nnew Worker(path.join(__dirname, 'worker.js'));\n",
        ),
        ("/app/worker.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &mutated).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .all(|path| path != Path::new("/app/worker.js")),
        "{analysis:?}"
    );
}

#[test]
fn a_lazy_worker_namespace_wrapper_is_followed() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('path');\nfunction _worker_threads() {\n  const data = require('worker_threads');\n  _worker_threads = function () { return data; };\n  return data;\n}\nnew (_worker_threads().Worker)(path.resolve(__dirname, './thread-child.js'));\n",
        ),
        ("/app/thread-child.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/thread-child.js")),
        "{analysis:?}"
    );
}

#[test]
fn an_unrelated_worker_class_is_not_a_worker_thread() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('path');\nrequire('worker_threads');\nclass Worker { constructor(script) { this.script = script; } }\nnew Worker(path.join(__dirname, 'not-a-worker.js'));\n",
        ),
        ("/app/not-a-worker.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .all(|path| path != Path::new("/app/not-a-worker.js")),
        "{analysis:?}"
    );
}

#[test]
fn a_global_capability_does_not_arm_the_worker_rule() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('path');\nconst options = { workerScriptPath: path.join(__dirname, 'worker.js') };\nfetch('http://127.0.0.1/');\nconsole.log(options);\n",
        ),
        ("/app/worker.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .all(|path| path != Path::new("/app/worker.js")),
        "{analysis:?}"
    );
}

#[test]
fn worker_options_must_leave_the_target_a_filename() {
    let prefix = "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nconst options = { eval: true };\n";
    for source in [
        "{ eval: true }",
        "{ type: 'module', ...options }",
        "{ ['eval']: false }",
        "{ get eval() { return false; } }",
        "{ __proto__: { eval: true } }",
        "{ eval: 0 }",
        "options",
        "true",
    ] {
        let analysis = analyze_worker(&format!(
            "{prefix}new Worker(new URL('./worker.mjs', import.meta.url), {source});\n"
        ));
        assert!(!worker_followed(&analysis), "{source}: {analysis:?}");
    }
    for source in [
        "{}",
        "{ eval: false }",
        "{ eval: false, type: 'module' }",
        "{ workerData: { count: 1 } }",
    ] {
        let analysis = analyze_worker(&format!(
            "{prefix}new Worker(new URL('./worker.mjs', import.meta.url), {source});\n"
        ));
        assert!(worker_followed(&analysis), "{source}: {analysis:?}");
    }
}

#[test]
fn a_rewritten_importer_url_leaves_no_worker_proof() {
    for source in [
        "import.meta.url = '/app/lookalike.mjs';",
        "const meta = import.meta;\nmeta.url = '/app/lookalike.mjs';",
        "const meta = import.meta;\nconst alias = meta;\nalias['url'] = '/app/lookalike.mjs';",
        "let meta;\nmeta = import.meta;\nmeta.url = '/app/lookalike.mjs';",
    ] {
        let analysis = analyze_worker(&format!(
            "import {{ Worker }} from 'node:worker_threads';\nimport {{ URL }} from 'node:url';\n{source}\nnew Worker(new URL('./worker.mjs', import.meta.url));\n"
        ));
        assert!(!worker_followed(&analysis), "{source}: {analysis:?}");
        assert!(analysis.warnings.is_empty(), "{source}: {analysis:?}");
    }
    // A copy into an argument is not a write.
    let analysis = analyze_worker(
        "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nimport { fileURLToPath } from 'node:url';\nconsole.log(fileURLToPath(import.meta.url));\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
    );
    assert!(worker_followed(&analysis), "{analysis:?}");
}

#[test]
fn threads_worker_scripts_join_the_module_graph() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "require('@matrixai/demo');\n"),
        (
            "/app/node_modules/@matrixai/demo/package.json",
            r#"{"name":"@matrixai/demo","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/@matrixai/demo/index.js",
            "module.exports = require('./dist/lib/workers/test-workers.js');\n",
        ),
        (
            "/app/node_modules/@matrixai/demo/dist/lib/workers/test-workers.js",
            r"const threads_1 = require('threads');
async function testWorkers() {
  const pool = threads_1.Pool(() => threads_1.spawn(new threads_1.Worker('./worker')), 1);
  await pool.completed();
}
module.exports = testWorkers;
",
        ),
        (
            "/app/node_modules/@matrixai/demo/dist/lib/workers/worker.js",
            r"const worker_1 = require('threads/worker');
const helper = require('./worker-helper');
worker_1.expose({ helloWorld() { return helper; } });
",
        ),
        (
            "/app/node_modules/@matrixai/demo/dist/lib/workers/worker-helper.js",
            "module.exports = 'Hello Worker!';\n",
        ),
        (
            "/app/node_modules/threads/package.json",
            r#"{"name":"threads","main":"dist/index.js"}"#,
        ),
        (
            "/app/node_modules/threads/dist/index.js",
            "exports.Pool = () => ({});\nexports.spawn = () => {};\nexports.Worker = class Worker {};\n",
        ),
        (
            "/app/node_modules/threads/worker.js",
            "exports.expose = () => {};\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    for path in [
        "/app/node_modules/@matrixai/demo/dist/lib/workers/worker.js",
        "/app/node_modules/@matrixai/demo/dist/lib/workers/worker-helper.js",
    ] {
        let path = PathBuf::from(path);
        assert!(
            analysis.files.contains(&path) && analysis.required.contains(&path),
            "missing {path:?}: {analysis:?}"
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn compression_stream_and_decompression_stream_select_zlib_without_affecting_plain_stream() {
    use crate::CapabilityReason;

    for (source, expected_reason) in [
        (
            "new CompressionStream('gzip');\n",
            CapabilityReason::Global("CompressionStream".to_owned()),
        ),
        (
            "new DecompressionStream('deflate');\n",
            CapabilityReason::Global("DecompressionStream".to_owned()),
        ),
        (
            "global.CompressionStream;\n",
            CapabilityReason::Global("CompressionStream".to_owned()),
        ),
        (
            "globalThis['DecompressionStream'];\n",
            CapabilityReason::Global("DecompressionStream".to_owned()),
        ),
        (
            "self.CompressionStream;\n",
            CapabilityReason::Global("CompressionStream".to_owned()),
        ),
        (
            "const { DecompressionStream } = global;\nnew DecompressionStream('gzip');\n",
            CapabilityReason::Global("DecompressionStream".to_owned()),
        ),
        (
            "import { CompressionStream } from 'node:stream/web';\nnew CompressionStream('gzip');\n",
            CapabilityReason::StreamWebCompression("CompressionStream"),
        ),
        (
            "import { DecompressionStream } from 'stream/web';\nnew DecompressionStream('gzip');\n",
            CapabilityReason::StreamWebCompression("DecompressionStream"),
        ),
        (
            "const { CompressionStream } = require('node:stream/web');\nnew CompressionStream('gzip');\n",
            CapabilityReason::StreamWebCompression("CompressionStream"),
        ),
        (
            "const web = require('node:stream/web');\nnew web.DecompressionStream('gzip');\n",
            CapabilityReason::StreamWebCompression("DecompressionStream"),
        ),
        (
            "const web = require('node:stream/web');\nnew web['CompressionStream']('gzip');\n",
            CapabilityReason::StreamWebCompression("CompressionStream"),
        ),
        (
            "const { CompressionStream } = await import('node:stream/web');\nnew CompressionStream('gzip');\n",
            CapabilityReason::StreamWebCompression("CompressionStream"),
        ),
    ] {
        let path = if source.contains("import ") || source.contains("await import") {
            "/app/main.mjs"
        } else {
            "/app/main.cjs"
        };
        let fs = MemoryFs::new(&[(path, source)]);
        let analysis = analyze(Path::new(path), &fs).unwrap();
        let caps = capabilities(&analysis);
        assert!(
            caps.iter().any(|name| name == "zlib"),
            "{source} did not pull zlib: {caps:?}"
        );
        assert!(
            caps.iter().any(|name| name == "stream"),
            "{source} did not pull stream: {caps:?}"
        );
        let reasons = analysis
            .capability_reasons
            .get("zlib")
            .unwrap_or_else(|| panic!("{source} missing zlib capability_reasons"));
        assert!(
            reasons
                .get(&expected_reason)
                .is_some_and(|files| files.contains(&PathBuf::from(path))),
            "{source}: expected {expected_reason:?} in {reasons:?}"
        );
    }

    for source in [
        "new ReadableStream();\n",
        "new TransformStream();\n",
        "const stream = require('node:stream');\nstream.PassThrough;\n",
        "const { ReadableStream } = require('node:stream/web');\nnew ReadableStream();\n",
        "class CompressionStream {}\nnew CompressionStream('gzip');\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.cjs", source)]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let caps = capabilities(&analysis);
        assert!(
            !caps.iter().any(|name| name == "zlib"),
            "{source} unexpectedly pulled zlib: {caps:?}"
        );
    }
}

#[test]
fn detects_global_aliases_computed_accesses_and_destructuring() {
    for (source, expected_cap) in [
        ("global.fetch('http://127.0.0.1/');\n", "fetch"),
        ("global.crypto.randomUUID();\n", "crypto"),
        ("self.fetch('http://127.0.0.1/');\n", "fetch"),
        ("self.WebSocket;\n", "websocket"),
        ("globalThis['fetch']('http://127.0.0.1/');\n", "fetch"),
        ("global['crypto'].randomUUID();\n", "crypto"),
        ("self['WebAssembly'];\n", "wasm"),
        ("global[`performance`].now();\n", "perf_hooks"),
        ("global['fet' + 'ch']('http://127.0.0.1/');\n", "fetch"),
        (
            "const key = 'crypto';\nglobalThis[key].randomUUID();\n",
            "crypto",
        ),
        (
            "const key = 'fetch';\nglobal[key]('http://127.0.0.1/');\n",
            "fetch",
        ),
        (
            "const { fetch } = global;\nfetch('http://127.0.0.1/');\n",
            "fetch",
        ),
        (
            "const { crypto: c } = globalThis;\nc.randomUUID();\n",
            "crypto",
        ),
        (
            "const { ['fetch']: f } = self;\nf('http://127.0.0.1/');\n",
            "fetch",
        ),
        (
            "let crypto;\n({ crypto } = global);\ncrypto.randomUUID();\n",
            "crypto",
        ),
        (
            "const key = 'fetch';\nlet fn;\n({ [key]: fn } = globalThis);\nfn('http://127.0.0.1/');\n",
            "fetch",
        ),
        (
            "const g = global;\ng.fetch('http://127.0.0.1/');\n",
            "fetch",
        ),
        (
            "const root = typeof globalThis !== 'undefined' ? globalThis : global;\nroot.crypto.randomUUID();\n",
            "crypto",
        ),
        ("globalThis.global.fetch('http://127.0.0.1/');\n", "fetch"),
        ("new global.TextDecoder('shift_jis');\n", "encoding"),
        ("new self['TextDecoder']('gbk');\n", "encoding"),
        ("global.process.dlopen(module, './a.node');\n", "napi"),
        ("global['process']['dlopen'](module, './a.node');\n", "napi"),
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        let caps = capabilities(&analysis);
        assert!(
            caps.iter().any(|name| name == expected_cap),
            "{source} did not pull {expected_cap}: {caps:?}"
        );
        assert!(
            analysis.warnings.is_empty(),
            "{source} emitted unexpected warnings: {:?}",
            analysis.warnings
        );
    }

    // Conditional literal key pulls both branches cleanly without warnings.
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "const fn = globalThis[process.argv[2] ? 'fetch' : 'crypto'];\nconsole.log(fn);\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    let caps = capabilities(&analysis);
    assert!(caps.iter().any(|name| name == "fetch"), "{caps:?}");
    assert!(caps.iter().any(|name| name == "crypto"), "{caps:?}");
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    // Built-in encodings through global/self/computed TextDecoder do not pull `encoding`.
    for source in [
        "new global.TextDecoder('utf-8');\n",
        "new globalThis['TextDecoder']('latin1');\n",
        "new self.TextDecoder();\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            !analysis.global_modules.contains("encoding"),
            "{source} unexpectedly pulled encoding"
        );
    }

    // Shadowed global / self bindings must not pull capabilities.
    for source in [
        "const global = { fetch() {} };\nglobal.fetch();\n",
        "const self = this;\nself.crypto;\n",
        "function run(self) { return self['fetch']; }\n",
        "const global = { crypto: 1 };\nconst { crypto } = global;\nconsole.log(crypto);\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        let caps = capabilities(&analysis);
        assert!(
            !caps.iter().any(|name| name == "fetch" || name == "crypto"),
            "{source} pulled capability despite shadowing: {caps:?}"
        );
    }
}

#[test]
fn warns_strict_for_truly_dynamic_global_indexing_without_noisy_false_positives() {
    for source in [
        "const name = process.argv[2];\nconsole.log(globalThis[name]);\n",
        "console.log(global[getName()]);\n",
        "console.log(self[prop]);\n",
        "const g = globalThis;\nconsole.log(g[process.argv[2]]);\n",
        "let fn;\n({ [dynamicKey]: fn } = globalThis);\nconsole.log(fn);\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis
                .warnings
                .iter()
                .any(|w| w.strict && w.message.contains("dynamic property access")),
            "{source} did not emit a strict dynamic global access warning: {:?}",
            analysis.warnings
        );
    }

    // Symbols, pure writes, deletes, numeric keys, namespaced templates, and
    // shadowed objects must not produce noisy warnings.
    for source in [
        "globalThis[Symbol.for('app.state')];\n",
        "const SYM = Symbol('tag');\nglobal[SYM];\n",
        "globalThis[key] = 42;\n",
        "delete global[key];\n",
        "globalThis[0];\n",
        "globalThis[`__MY_APP_${id}`];\n",
        "global['__custom_' + id];\n",
        "const key = 'notACapability';\nglobalThis[key];\n",
        "const self = this;\nself[key];\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.warnings.is_empty(),
            "{source} emitted noisy warning: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn to_locale_string_avoids_false_positives_and_tracks_accurate_intl_attribution() {
    use crate::CapabilityReason;

    // Custom objects, non-Intl built-in receivers, and non-locale arguments must NOT pull `intl`.
    for source in [
        "myObj.toLocaleString('foo');\n",
        "const myObj = { toLocaleString(x) { return x; } };\nmyObj.toLocaleString('foo');\n",
        "const myObj = { toLocaleString(x) { return x; } };\nmyObj.toLocaleString('en-US');\n",
        "({ toLocaleString(x) { return x; } }).toLocaleString('en-US');\n",
        "class Custom { toLocaleString(x) { return x; } }\nnew Custom().toLocaleString('en-US');\n",
        "'hello'.toLocaleString('en-US');\n",
        "x.toLocaleString(undefined);\n",
        "x.toLocaleString(123);\n",
        "x.toLocaleString('YYYY-MM-DD');\n",
        "x.toLocaleString('not a locale');\n",
        "x.toLocaleString('foo-bar');\n",
        "x.toLocaleString([]);\n",
        "const myObj = { localeCompare(x) { return 0; } };\nmyObj.localeCompare('b');\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            !analysis.global_modules.contains("intl"),
            "{source} falsely pulled intl: {:?}",
            analysis.capability_reasons
        );
    }

    // Genuine locale calls select `intl` with accurate method attribution + file path,
    // NOT misleading `global Intl`.
    for (source, expected_reason, expected_display) in [
        (
            "(1234).toLocaleString('de-DE');\n",
            CapabilityReason::LocaleMethod("toLocaleString"),
            "*.toLocaleString(locale)",
        ),
        (
            "(1234).toLocaleString(undefined, { style: 'currency', currency: 'USD' });\n",
            CapabilityReason::LocaleMethod("toLocaleString"),
            "*.toLocaleString(locale)",
        ),
        (
            "new Date().toLocaleDateString('en-US', { timeZone: 'UTC' });\n",
            CapabilityReason::LocaleMethod("toLocaleDateString"),
            "*.toLocaleDateString(locale)",
        ),
        (
            "new Date().toLocaleTimeString('en-US');\n",
            CapabilityReason::LocaleMethod("toLocaleTimeString"),
            "*.toLocaleTimeString(locale)",
        ),
        (
            "'a'.localeCompare('b');\n",
            CapabilityReason::LocaleMethod("localeCompare"),
            "*.localeCompare(...)",
        ),
        (
            "new Intl.DateTimeFormat('en-US');\n",
            CapabilityReason::Global("Intl".to_owned()),
            "global Intl",
        ),
    ] {
        let fs = MemoryFs::new(&[("/app/src/format.js", source)]);
        let analysis = analyze(Path::new("/app/src/format.js"), &fs).unwrap();
        assert!(analysis.global_modules.contains("intl"), "{source}");
        let reasons = analysis
            .capability_reasons
            .get("intl")
            .unwrap_or_else(|| panic!("{source} missing intl provenance"));
        assert_eq!(reasons.len(), 1, "{source}: {reasons:?}");
        assert_eq!(
            reasons.get(&expected_reason),
            Some(&std::collections::BTreeSet::from([PathBuf::from(
                "/app/src/format.js"
            )])),
            "{source}: {reasons:?}"
        );
        assert_eq!(expected_reason.to_string(), expected_display);
    }
}

#[test]
fn constant_folding_skips_unreachable_literal_branches() {
    // Literal falsy / truthy branches skip dead requires, globals, and missing modules.
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            r"
if (false) {
  require('node:sqlite');
  fetch('http://dead.invalid/');
  require('./does-not-exist.cjs');
}
if (0) { require('node:dns'); }
if (!true) { require('node:dgram'); }
if ('') { require('node:vm'); }
if (null) { require('node:tls'); }
if (undefined) { require('node:http2'); }
while (false) { require('node:cluster'); }
false && require('node:inspector');
true || require('node:repl');
'ok' ?? require('node:v8');
const live1 = true ? require('node:path') : require('node:sqlite');
const live2 = false ? require('node:dns') : require('./live.cjs');
if (true) {
  require('node:os');
} else {
  require('node:net');
  new WebSocket('ws://dead.invalid');
}
console.log(live1, live2);
",
        ),
        ("/app/live.cjs", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let caps = capabilities(&analysis);
    assert!(caps.iter().any(|c| c == "path"), "{caps:?}");
    assert!(caps.iter().any(|c| c == "os"), "{caps:?}");
    assert!(analysis.files.contains(&PathBuf::from("/app/live.cjs")));
    for dead in [
        "sqlite",
        "fetch",
        "dns",
        "dgram",
        "vm",
        "tls",
        "http2",
        "cluster",
        "inspector",
        "repl",
        "v8",
        "net",
        "websocket",
    ] {
        assert!(
            !caps.iter().any(|c| c == dead),
            "dead capability `{dead}` leaked into {caps:?}"
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    // Dead worker inside `if (false)` is not followed.
    let worker_fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import { Worker } from 'node:worker_threads';\nif (false) { new Worker(new URL('./dead-worker.mjs', import.meta.url)); }\n",
        ),
        ("/app/dead-worker.mjs", "export const x = 1;\n"),
    ]);
    let worker_analysis = analyze(Path::new("/app/main.mjs"), &worker_fs).unwrap();
    assert!(
        !worker_analysis
            .files
            .contains(&PathBuf::from("/app/dead-worker.mjs"))
    );
}

#[test]
fn target_dead_branch_elimination_skips_non_matching_platform_and_arch() {
    use crate::{AnalyzeOptions, TargetPlatform, analyze_with};

    // Target-aware `process.platform` / `process.arch` dead-branch elimination.
    let platform_fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            r"
if (process.platform === 'win32') {
  require('node:sqlite');
  require('./win.cjs');
} else {
  require('node:fs');
  require('./posix.cjs');
}
if (process.platform !== 'linux') {
  require('node:dns');
}
if (process.arch === 'arm64' && process.platform === 'linux') {
  require('node:dgram');
}
if (process.platform === 'win32' || process.arch !== 'x64') {
  require('node:vm');
}
if (!(process.platform === 'linux')) {
  require('node:tls');
}
const isWin = process.platform === 'win32';
if (isWin) {
  require('node:http2');
}
const { platform } = process;
if (platform === 'darwin') { require('node:cluster'); }
if (someFlag && process.platform === 'win32') { require('node:inspector'); }
if (someFlag || process.platform === 'linux') {} else { require('node:repl'); }
",
        ),
        ("/app/win.cjs", "module.exports = 'win';\n"),
        ("/app/posix.cjs", "module.exports = 'posix';\n"),
    ]);

    let linux_x64 =
        AnalyzeOptions::new().with_target(TargetPlatform::new("linux", "x64", Some("glibc")));
    let linux_analysis =
        analyze_with(Path::new("/app/main.cjs"), &platform_fs, &linux_x64).unwrap();
    let linux_caps = capabilities(&linux_analysis);
    assert!(linux_caps.iter().any(|c| c == "fs"), "{linux_caps:?}");
    assert!(
        linux_analysis
            .files
            .contains(&PathBuf::from("/app/posix.cjs"))
    );
    assert!(
        !linux_analysis
            .files
            .contains(&PathBuf::from("/app/win.cjs"))
    );
    for dead in [
        "sqlite",
        "dns",
        "dgram",
        "vm",
        "tls",
        "http2",
        "cluster",
        "inspector",
        "repl",
    ] {
        assert!(
            !linux_caps.iter().any(|c| c == dead),
            "linux-x64 leaked dead capability `{dead}`: {linux_caps:?}"
        );
    }

    let win_x64 = AnalyzeOptions::new().with_target(TargetPlatform::new("win32", "x64", None));
    let win_analysis = analyze_with(Path::new("/app/main.cjs"), &platform_fs, &win_x64).unwrap();
    let win_caps = capabilities(&win_analysis);
    for live in ["sqlite", "dns", "vm", "tls", "http2", "inspector", "repl"] {
        assert!(
            win_caps.iter().any(|c| c == live),
            "win32-x64 missing live capability `{live}`: {win_caps:?}"
        );
    }
    assert!(win_analysis.files.contains(&PathBuf::from("/app/win.cjs")));
    assert!(
        !win_analysis
            .files
            .contains(&PathBuf::from("/app/posix.cjs"))
    );
    assert!(!win_caps.iter().any(|c| c == "fs"), "{win_caps:?}");
    assert!(!win_caps.iter().any(|c| c == "dgram"), "{win_caps:?}");
    assert!(!win_caps.iter().any(|c| c == "cluster"), "{win_caps:?}");

    let linux_arm64 =
        AnalyzeOptions::new().with_target(TargetPlatform::new("linux", "arm64", Some("glibc")));
    let arm_analysis =
        analyze_with(Path::new("/app/main.cjs"), &platform_fs, &linux_arm64).unwrap();
    let arm_caps = capabilities(&arm_analysis);
    assert!(arm_caps.iter().any(|c| c == "dgram"), "{arm_caps:?}");
    assert!(arm_caps.iter().any(|c| c == "vm"), "{arm_caps:?}");
    assert!(!arm_caps.iter().any(|c| c == "sqlite"), "{arm_caps:?}");
}

#[test]
fn target_dead_branch_elimination_stays_conservative_for_unknown_or_shadowed_process() {
    use crate::{AnalyzeOptions, TargetPlatform, analyze_with};

    let platform_fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "if (process.platform === 'win32') { require('./win.cjs'); } else { require('./posix.cjs'); }\n",
        ),
        ("/app/win.cjs", "module.exports = 'win';\n"),
        ("/app/posix.cjs", "module.exports = 'posix';\n"),
    ]);
    let unknown =
        AnalyzeOptions::new().with_target(TargetPlatform::new("unknown", "unknown", None));
    let unknown_analysis =
        analyze_with(Path::new("/app/main.cjs"), &platform_fs, &unknown).unwrap();
    assert!(
        unknown_analysis
            .files
            .contains(&PathBuf::from("/app/win.cjs"))
    );
    assert!(
        unknown_analysis
            .files
            .contains(&PathBuf::from("/app/posix.cjs"))
    );

    let linux_x64 =
        AnalyzeOptions::new().with_target(TargetPlatform::new("linux", "x64", Some("glibc")));
    let shadowed_fs = MemoryFs::new(&[(
        "/app/main.cjs",
        "function run(process) { if (process.platform === 'win32') { require('node:sqlite'); } }\n",
    )]);
    let shadowed = analyze_with(Path::new("/app/main.cjs"), &shadowed_fs, &linux_x64).unwrap();
    assert!(shadowed.builtins.contains_key("sqlite"));
}

#[test]
fn typeof_feature_detection_does_not_pull_unused_capabilities() {
    let baseline = analyze(
        Path::new("/app/main.js"),
        &MemoryFs::new(&[("/app/main.js", "console.log('ok');\n")]),
    )
    .unwrap();
    let baseline_caps = capabilities(&baseline);

    let probe_fs = MemoryFs::new(&[(
        "/app/main.js",
        r"
typeof fetch === 'function';
typeof WebAssembly === 'object';
typeof WebSocket === 'function';
typeof Intl === 'object';
typeof BroadcastChannel === 'function';
typeof CompressionStream === 'function';
typeof TextDecoder === 'function';
typeof TextDecoderStream === 'function';
typeof globalThis.fetch;
typeof global['Intl'];
typeof self.WebAssembly;
typeof globalThis?.WebSocket;
typeof globalThis?.['fetch'];
typeof globalThis[getKey()];
console.log('ok');
",
    )]);
    let probe_analysis = analyze(Path::new("/app/main.js"), &probe_fs).unwrap();
    assert_eq!(capabilities(&probe_analysis), baseline_caps);
    assert!(
        probe_analysis.warnings.is_empty(),
        "{:?}",
        probe_analysis.warnings
    );

    // Guarded real usage and compound expressions inside `typeof` still select capabilities.
    for (source, expected) in [
        (
            "if (typeof fetch === 'function') fetch('https://example.com');\n",
            "fetch",
        ),
        (
            "typeof fetch === 'function' && fetch('https://example.com');\n",
            "fetch",
        ),
        ("typeof fetch.bind;\n", "fetch"),
        ("typeof globalThis.fetch.bind;\n", "fetch"),
        ("typeof globalThis?.fetch?.bind;\n", "fetch"),
        ("typeof fn(WebSocket);\n", "websocket"),
        ("typeof new WebSocket('ws://127.0.0.1:1');\n", "websocket"),
        (
            "typeof globalThis[require('node:path').basename('a')];\n",
            "path",
        ),
    ] {
        let fs = MemoryFs::new(&[("/app/main.cjs", source)]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let caps = capabilities(&analysis);
        assert!(
            caps.iter().any(|name| name == expected),
            "{source} did not pull {expected}: {caps:?}"
        );
    }
}

#[test]
fn typescript_inline_type_only_builtin_imports_do_not_pull_capabilities() {
    let baseline = analyze(
        Path::new("/app/main.ts"),
        &MemoryFs::new(&[("/app/main.ts", "console.log('ok');\n")]),
    )
    .unwrap();
    let baseline_caps = capabilities(&baseline);

    let type_only_fs = MemoryFs::new(&[(
        "/app/main.ts",
        "import { type Stats } from 'node:fs';\n\
         import { type IncomingMessage } from 'http';\n\
         import { type DatabaseSync } from 'node:sqlite';\n\
         export { type Dirent } from 'node:fs';\n\
         const value: Stats | IncomingMessage | DatabaseSync | Dirent | null = null;\n\
         console.log(value);\n",
    )]);
    let analysis = analyze(Path::new("/app/main.ts"), &type_only_fs).unwrap();
    assert_eq!(capabilities(&analysis), baseline_caps);
    assert!(analysis.builtins.is_empty(), "{:?}", analysis.builtins);
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    // Mixed value + type imports, bare side-effect imports, and empty specifier lists still pull `fs`.
    for source in [
        "import { type Stats, readFileSync } from 'node:fs';\nreadFileSync('x');\n",
        "import 'node:fs';\n",
        "import {} from 'node:fs';\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.ts", source)]);
        let analysis = analyze(Path::new("/app/main.ts"), &fs).unwrap();
        assert!(
            analysis.builtins.contains_key("fs"),
            "{source} did not pull fs: {:?}",
            analysis.builtins
        );
    }

    // Local modules and bare npm packages (including `sqlite` without `node:`) preserve side effects.
    let local_fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type":"module"}"#),
        (
            "/app/main.ts",
            "import { type Foo } from './side-effect.ts';\n\
             import { type Bar } from 'sqlite';\n\
             const x: Foo | Bar | null = null;\n\
             console.log(x);\n",
        ),
        (
            "/app/side-effect.ts",
            "export interface Foo { a: number }\nconsole.log('side effect');\n",
        ),
        (
            "/app/node_modules/sqlite/package.json",
            r#"{"name":"sqlite","type":"module","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/sqlite/index.js",
            "console.log('sqlite pkg side effect');\n",
        ),
    ]);
    let local_analysis = analyze(Path::new("/app/main.ts"), &local_fs).unwrap();
    assert!(
        local_analysis
            .files
            .contains(&PathBuf::from("/app/side-effect.ts")),
        "{:?}",
        local_analysis.files
    );
    assert!(
        local_analysis
            .files
            .contains(&PathBuf::from("/app/node_modules/sqlite/index.js")),
        "{:?}",
        local_analysis.files
    );
    assert!(
        !local_analysis.builtins.contains_key("sqlite"),
        "{:?}",
        local_analysis.builtins
    );
}
