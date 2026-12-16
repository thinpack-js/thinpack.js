crate::builtin_extension! {
    name: "thinpack_node_repl",
    deps: [
        "thinpack_node_internals",
        "thinpack_node_events",
        "thinpack_node_readline",
    ],
    builtins: [
        "node:repl" => "repl/repl.js",
    ],
}
