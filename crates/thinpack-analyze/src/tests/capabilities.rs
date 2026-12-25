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
        "typeof Intl;\n",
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
