crate::builtin_extension! {
    name: "thinpack_node_https",
    deps: [
        "thinpack_node_internals",
        "thinpack_node_http",
        "thinpack_node_tls",
    ],
    builtins: [
        "node:https" => "https/https.js",
    ],
}
