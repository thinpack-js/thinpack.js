crate::builtin_extension! {
    name: "thinpack_node_readline",
    deps: ["thinpack_node_internals", "thinpack_node_events"],
    builtins: [
        "node:readline" => "readline/readline.js",
        "node:readline/promises" => "readline/readline_promises.js",
        "node:thinpack/internal/readline/interface" => "readline/readline_interface.js",
    ],
}
