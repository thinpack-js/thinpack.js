crate::builtin_extension! {
    name: "thinpack_node_inspector",
    deps: [],
    builtins: [
        "node:inspector" => "inspector/inspector.js",
    ],
}
