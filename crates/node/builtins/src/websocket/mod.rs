crate::builtin_extension! {
    name: "thinpack_node_websocket",
    deps: [
        "thinpack_node_internals",
        "thinpack_node_fetch",
        "thinpack_node_crypto",
    ],
    startup: [
        "thinpack:node/websocket-globals" => "websocket/websocket_globals.js",
    ],
    builtins: [
        "node:thinpack/internal/undici/websocket" => "websocket/vendor/undici_websocket.js",
    ],
}
