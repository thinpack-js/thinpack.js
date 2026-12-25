crate::builtin_extension! {
    name: "thinpack_node_fetch",
    deps: [
        "thinpack_node_internals",
        "thinpack_node_async_hooks",
        "thinpack_node_buffer",
        "thinpack_node_diagnostics_channel",
        "thinpack_node_events",
        "thinpack_node_http",
        "thinpack_node_net",
        "thinpack_node_stream",
        "thinpack_node_tls",
        "thinpack_node_url",
        "thinpack_node_util",
        "thinpack_node_zlib",
    ],
    startup: [
        "thinpack:node/fetch-globals" => "fetch/fetch_globals.js",
    ],
    builtins: [
        "node:thinpack/internal/undici" => "fetch/vendor/undici.js",
        "node:thinpack/internal/undici/h1" => "fetch/vendor/undici_h1.js",
        "node:thinpack/internal/undici/h2" => "fetch/vendor/undici_h2.js",
        "node:thinpack/internal/event_source" => "fetch/event_source.js",
    ],
}
