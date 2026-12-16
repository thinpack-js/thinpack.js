crate::builtin_extension! {
    name: "thinpack_node_http",
    deps: [
        "thinpack_node_internals",
        "thinpack_node_stream",
        "thinpack_node_net",
    ],
    builtins: [
        "node:http" => "http/http.js",
        "node:thinpack/internal/llhttp" => "http/llhttp.js",
    ],
}
