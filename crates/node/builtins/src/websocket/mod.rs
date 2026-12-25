crate::builtin_extension! {
    name: "thinpack_node_websocket",
    deps: [
        "thinpack_node_internals",
        "thinpack_node_crypto",
        "thinpack_node_net",
        "thinpack_node_tls",
    ],
    startup: [
        "thinpack:node/websocket-globals" => "websocket/websocket_globals.js",
    ],
    builtins: [
        "node:thinpack/internal/undici/websocket" => "websocket/websocket.js",
    ],
}
