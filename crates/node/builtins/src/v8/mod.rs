crate::builtin_extension! {
    name: "thinpack_node_v8",
    deps: ["thinpack_node_internals", "thinpack_node_buffer"],
    builtins: [
        "node:v8" => "v8/v8.js",
    ],
}
