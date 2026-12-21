crate::builtin_extension! {
    name: "thinpack_node_repl",
    deps: [
        "thinpack_node_internals",
        "thinpack_node_console",
        "thinpack_node_events",
        "thinpack_node_readline",
        "thinpack_node_vm",
    ],
    builtins: [
        "node:repl" => "repl/repl.js",
    ],
}
